//! Opt-in BlueALSA sink for a pair of Station 3 speakers. One reader owns the
//! incoming A2DP transport. Never open a microphone or change a system service.
use super::*;

const BLOCK: usize = 480 * 4; // 10 ms of S16_LE stereo at 48 kHz

struct Capture {
    pcm: [u8; BLOCK],
    filled: usize,
    deadline: Option<tokio::time::Instant>,
}

impl Capture {
    fn new() -> Self {
        Self { pcm: [0; BLOCK], filled: 0, deadline: None }
    }

    // None means local playout is due. Keep partial reads, including split L/R
    // samples, and the original timeout while the caller services the queue.
    async fn next(
        &mut self,
        input: &mut (impl tokio::io::AsyncRead + Unpin),
        local: Option<Duration>,
    ) -> io::Result<Option<usize>> {
        let now = tokio::time::Instant::now();
        let end = *self.deadline.get_or_insert(now + Duration::from_millis(500));
        let wake = local.map_or(end, |d| (now + d).min(end));
        while self.filled < BLOCK {
            if wake < end && tokio::time::Instant::now() >= wake {
                return Ok(None);
            }
            match tokio::time::timeout_at(wake, input.read(&mut self.pcm[self.filled..])).await {
                Err(_) if wake < end => return Ok(None),
                Err(_) => return Err(io::ErrorKind::TimedOut.into()),
                Ok(Ok(0)) => break,
                Ok(n) => self.filled += n?,
            }
        }
        self.deadline = None;
        // EOF can leave up to three bytes without a complete stereo frame.
        Ok(Some(std::mem::take(&mut self.filled) / 4 * 4))
    }
}

fn ready(g: &Group, app: &App) -> bool {
    let output = *g.output.lock().unwrap();
    matches!(output, Output::Shared(Side::Left | Side::Right))
        && g.peers.load(Acquire) == 1
        && g.is_music_source()
        && !house::in_call()
        && !app.engine.music.local_playing()
        && !crate::bluetooth::is_source_mode()
}

pub(super) async fn run(g: &Arc<Group>) {
    loop {
        sleep(Duration::from_millis(250)).await;
        let Some(app) = g.app.upgrade() else { return };
        if !ready(g, &app) { continue; }
        let Some(mac) = app.engine.music.phone.stereo_input() else { continue };
        let ids = g.active_partners();
        let Some(id) = stereo_partner(false, *g.output.lock().unwrap(), &ids) else { continue };
        if !house::is_station3(id) { continue; }

        let occupied = tokio::task::spawn_blocking(|| {
            crate::bluetooth::has_running_comm(&["bluealsa-aplay"])
        }).await.unwrap_or(true);
        if occupied {
            log::debug!("Orion: вход Bluetooth занят bluealsa-aplay");
            sleep(Duration::from_secs(3)).await;
            continue;
        }
        let Some(mut lead) = Lead::connected() else { continue };
        if !Arc::ptr_eq(g, &lead.group) { continue; }
        if play(&mut lead, &app, &mac, id).await.is_err() {
            log::warn!("Orion: вход Bluetooth недоступен");
            sleep(Duration::from_secs(3)).await;
        }
    }
}

pub(super) fn same_partner(lead: &Lead, partner: &str) -> bool {
    matches!(lead.group.partners.lock().unwrap().as_slice(), [id] if id == partner)
}

// Check again after waiting. A route change cancels the rest of the queue.
pub(super) async fn drain(
    lead: &mut Lead,
    pipe: &mut (impl tokio::io::AsyncWrite + Unpin),
    active: impl Fn(&Lead) -> bool,
) -> io::Result<bool> {
    while let Some(&(at, _, _)) = lead.queue.front() {
        if !active(lead) { return Ok(false); }
        wait_until(at).await;
        if !active(lead) { return Ok(false); }
        lead.output(pipe).await?;
    }
    Ok(true)
}

async fn play(lead: &mut Lead, app: &App, mac: &str, partner: &str) -> io::Result<()> {
    let address = mac.replace(':', "_");
    let active = |lead: &Lead| {
        !lead.stale() && ready(&lead.group, app)
            && app.engine.music.phone.same_stereo_input(&address)
            && same_partner(lead, partner)
    };
    if !active(lead) { return Ok(()); }
    let device = format!("bluealsa:DEV={mac},PROFILE=a2dp");
    let mut capture = tokio::process::Command::new("arecord")
        .args(["-q", "-D", &device, "-t", "raw", "-f", "S16_LE", "-r", "48000", "-c", "2"])
        .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null())
        .kill_on_drop(true).spawn()?;
    let mut input = capture.stdout.take().ok_or_else(invalid)?;
    let mut block = Capture::new();
    let mut eq = MusicEq::new();
    let mut tap = crate::audio_tap::MusicTap::default();
    let mut output = None;
    while active(lead) {
        let local = lead.queue.front().map(|(at, _, _)| {
            Duration::from_micros((*at - us()).max(0) as u64)
        });
        let event = block.next(&mut input, local).await;
        if !active(lead) { return Ok(()); }
        let n = match event {
            Ok(None) => {
                let (pipe, _) = output.as_mut().ok_or_else(invalid)?;
                lead.output(pipe).await?;
                continue;
            }
            Ok(Some(0)) | Err(_) if output.is_some() => break,
            Ok(Some(0)) => return Err(invalid()),
            Err(e) => return Err(e),
            Ok(Some(n)) => n,
        };
        if output.is_none() {
            output = Some(crate::mp3_stream::Output::open(None, None).map_err(io::Error::other)?);
        }
        let (pipe, _) = output.as_mut().unwrap();
        lead.push(&block.pcm[..n], &mut eq, false, pipe, &mut tap).await?;
        if n < BLOCK { break; }
    }
    if let Some((mut pipe, player)) = output {
        if !drain(lead, &mut pipe, active).await? { return Ok(()); }
        drop(pipe);
        player.finish().await;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packet_has_room_for_tag_without_reallocating_pcm() {
        let frame = Frame { at: 1, side: Side::Right, bytes: Arc::from([0u8; BLOCK]) };
        let packet = frame.packet();
        assert!(packet.capacity() >= packet.len() + 16);
    }

    #[tokio::test]
    async fn tcp_pair_preserves_channel_order_timestamps_and_final_short_block() {
        timeout(Duration::from_secs(5), async {
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
            let mut client = TcpStream::connect(listener.local_addr().unwrap()).await.unwrap();
            let (mut server, _) = listener.accept().await.unwrap();
            let key = [42; 16];
            let ((mut send, _), (mut recv, _)) = tokio::try_join!(
                hello(&mut server, &key, true), hello(&mut client, &key, false)
            ).unwrap();
            for local in [Side::Left, Side::Right] {
                let mut pcm = vec![0u8; BLOCK * 2 + 8];
                pcm[0..4].copy_from_slice(&[50, 0, 0, 0]);
                pcm[BLOCK..BLOCK + 4].copy_from_slice(&[0, 0, 80, 0]);
                pcm[BLOCK * 2..].copy_from_slice(&[2, 0, 3, 0, 4, 0, 5, 0]);
                let mut input = pcm.as_slice();
                let mut capture = Capture::new();
                let mut joined = Vec::new();
                for i in 0..3 {
                    let n = capture.next(&mut input, None).await.unwrap().unwrap();
                    let at = BUFFER + i * 10_000;
                    let frame = Frame { at, side: local.other(), bytes: Arc::from(&capture.pcm[..n]) };
                    send.send(&mut server, frame.packet()).await.unwrap();
                    let packet = recv.read(&mut client).await.unwrap();
                    let (stamp, remote, raw) = Frame::decode(&packet).unwrap();
                    assert_eq!((stamp, remote), (at, local.other()));
                    let a = convert(&capture.pcm[..n], local, &mut MusicEq::new(), false);
                    let b = convert(raw, remote, &mut MusicEq::new(), false);
                    let (left, right) = if local == Side::Left { (a, b) } else { (b, a) };
                    for (l, r) in left.chunks_exact(4).zip(right.chunks_exact(4)) {
                        assert_eq!(&l[..2], &l[2..]);
                        assert_eq!(&r[..2], &r[2..]);
                        joined.extend_from_slice(&l[..2]);
                        joined.extend_from_slice(&r[..2]);
                    }
                }
                assert_eq!(joined, pcm);
            }
        }).await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn local_playout_does_not_extend_bluetooth_stall_timeout() {
        let (_tx, mut rx) = tokio::io::duplex(BLOCK);
        let mut capture = Capture::new();
        let start = tokio::time::Instant::now();
        for _ in 0..26 {
            assert_eq!(capture.next(&mut rx, Some(Duration::from_millis(10))).await.unwrap(), None);
        }
        assert_eq!(capture.next(&mut rx, None).await.unwrap_err().kind(), io::ErrorKind::TimedOut);
        assert_eq!(start.elapsed(), Duration::from_millis(500));
    }

    #[tokio::test(start_paused = true)]
    async fn local_deadline_keeps_partial_stereo_frame_across_reads() {
        let (mut tx, mut rx) = tokio::io::duplex(BLOCK);
        let mut capture = Capture::new();
        let pcm: Vec<_> = (0..BLOCK).map(|i| (i % 251) as u8).collect();
        tx.write_all(&pcm[..7]).await.unwrap();
        let start = tokio::time::Instant::now();
        let due = Duration::from_millis(10);
        assert_eq!(capture.next(&mut rx, Some(due)).await.unwrap(), None);
        assert_eq!(start.elapsed(), due);
        tx.write_all(&pcm[7..]).await.unwrap();
        assert_eq!(capture.next(&mut rx, None).await.unwrap(), Some(BLOCK));
        assert_eq!(capture.pcm.as_slice(), pcm);
    }

    #[tokio::test]
    async fn eof_preserves_only_complete_lr_frames() {
        for n in [0, 1, 3, 4, 7, 8, BLOCK - 1] {
            let data = [1u8; BLOCK];
            let mut input = &data[..n];
            let mut capture = Capture::new();
            assert_eq!(capture.next(&mut input, None).await.unwrap(), Some(n / 4 * 4));
        }
    }
}
