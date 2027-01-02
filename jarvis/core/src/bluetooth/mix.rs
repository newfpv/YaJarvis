//! Общий микшер Bluetooth-колонки. У динамика Станции он есть в ALSA, а здесь нет: BlueALSA пускает
//! к колонке одного клиента, второму отвечает «занято», и `aplay` сразу выходит. Поэтому музыка,
//! голос и щелчки складываются здесь и уходят одним потоком: музыка тихо играет под ответом.
//!
//! Каждый звук пишет в свой канал. Закрыли канал — звук доиграет, `Input::cancel` — смолкнет сразу.
//! Плагины со своим процессом отдают звук через `music.pcm`.

use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Duration;

/// Микшером играем только A2DP. У микрофонного профиля гарнитуры выход свой, музыки там не бывает.
pub(crate) fn mixes(pcm: &str) -> bool {
    pcm.ends_with("PROFILE=a2dp")
}

/// Через столько звук, отданный микшеру, слышен из колонки: наш запас, буфер ALSA и сама колонка.
/// Точного числа она не сообщает. Меньше настоящего — микрофон откроется раньше, чем стихнет ответ,
/// и модель примет его хвост за реплику человека.
pub(crate) const DELAY: Duration = Duration::from_millis(700);

/// Колонка столько не принимает звук — считаем, что её нет.
/// BlueZ ждёт ответ колонки на AVDTP Start до 6 с, поэтому запас должен быть больше этого ожидания.
const STUCK: Duration = Duration::from_secs(8);

const PLAYING: u8 = 0;
const CANCELLED: u8 = 1;
const FINISHED: u8 = 2;
const FAILED: u8 = 3;

/// Звук, отданный микшеру. Если его бросить, он смолкнет.
pub(crate) struct Input(Arc<AtomicU8>);

#[cfg(any(unix, test))]
fn render(sum: &[i32], out: &mut [u8], gain: u32) {
    for (dst, &v) in out.chunks_exact_mut(2).zip(sum) {
        let sample = v.clamp(-32768, 32767) * gain.min(32768) as i32 / 32768;
        dst.copy_from_slice(&(sample as i16).to_le_bytes());
    }
}

#[test]
fn a2dp_gain_is_applied_once_to_the_complete_mix() {
    let sum = [1000 + 100, -1000 - 100, i32::MIN, i32::MAX];
    let mut out = [0xff; 8];
    for (gain, expected) in [(0, [0; 4]), (16384, [550, -550, -16384, 16383]),
        (32768, [1100, -1100, -32768, 32767])] {
        render(&sum, &mut out, gain);
        let samples: Vec<_> = out.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
        assert_eq!(samples, expected);
    }
}

impl Input {
    pub(crate) fn cancel(&self) {
        let _ = self.0.compare_exchange(PLAYING, CANCELLED, Ordering::AcqRel, Ordering::Acquire);
    }

    /// Прозвучал до конца? None — ещё звучит.
    pub(crate) fn ended(&self) -> Option<io::Result<()>> {
        match self.0.load(Ordering::Acquire) {
            PLAYING => None,
            FINISHED => Some(Ok(())),
            CANCELLED => Some(Err(io::ErrorKind::Interrupted.into())),
            _ => Some(Err(io::Error::other("Bluetooth-колонка не приняла звук"))),
        }
    }

    /// Дождаться, пока доиграет то, что уже отдано.
    pub(crate) async fn finish(self, timeout: Duration) {
        let _ = tokio::time::timeout(timeout, async {
            while self.ended().is_none() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }).await;
    }
}

impl Drop for Input {
    fn drop(&mut self) {
        self.cancel();
    }
}

#[cfg(unix)]
pub(crate) use imp::open;

#[cfg(not(unix))]
pub(crate) fn open(_: &str, _: usize, _: i32) -> io::Result<(std::fs::File, Input)> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(unix)]
mod imp {
    use super::*;
    use std::fs::File;
    use std::io::{Read, Write};
    use std::os::fd::{AsRawFd, OwnedFd};
    use std::path::Path;
    use std::process::{Child, Command, Stdio};
    use std::sync::Mutex;
    use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, TryRecvError, channel};
    use std::time::Instant;

    const RATE: usize = 48_000;
    /// Кадров в одной порции (20 мс).
    const PERIOD: usize = RATE / 50;
    const PERIOD_TIME: Duration = Duration::from_millis(20);
    /// На сколько опережаем колонку. Меньше — риск разрывов, больше — позже слышны голос и «стоп».
    const LEAD: Duration = Duration::from_millis(120);
    /// Звук начинаем с таким запасом: данные приходят неровно.
    const CUSHION: usize = RATE * 60 / 1000;
    const CUSHION_WAIT: Duration = Duration::from_millis(60);
    /// Колонка открывается не мгновенно: первой уходит тишина, а не начало слова.
    const WAKE: Duration = Duration::from_millis(200);
    /// Столько колонка ещё доигрывает после того, как мы отдали последний отсчёт.
    const TAIL: Duration = Duration::from_millis(DELAY.as_millis() as u64 - CUSHION_WAIT.as_millis() as u64);
    /// После последнего звука держим колонку открытой: следующий начнётся без задержки.
    const LINGER: Duration = Duration::from_secs(2);
    /// Звук открыт, но столько молчит (музыка на паузе): колонку больше не держим.
    const IDLE: Duration = Duration::from_secs(15);

    struct Source {
        input: File,
        channels: usize,
        state: Arc<AtomicU8>,
        buf: Vec<u8>,
        /// Копим запас с этого момента.
        waiting: Option<Instant>,
        started: bool,
        eof: bool,
        drained: Option<Instant>,
        heard: Instant,
    }

    impl Source {
        fn new(input: File, channels: usize, state: Arc<AtomicU8>) -> Self {
            Self { input, channels, state, buf: vec![], waiting: None, started: false, eof: false, drained: None, heard: Instant::now() }
        }

        fn cancelled(&self) -> bool {
            self.state.load(Ordering::Acquire) == CANCELLED
        }

        fn idle(&self) -> bool {
            !self.eof && self.buf.is_empty() && self.heard.elapsed() >= IDLE
        }

        fn end(&self, state: u8) {
            let _ = self.state.compare_exchange(PLAYING, state, Ordering::AcqRel, Ordering::Acquire);
        }

        fn fill(&mut self) {
            let frame = self.channels * 2;
            let full = (CUSHION + PERIOD) * frame;
            let mut chunk = [0; 4096];
            while !self.eof && self.buf.len() < full {
                let room = (full - self.buf.len()).min(chunk.len());
                match self.input.read(&mut chunk[..room]) {
                    Ok(0) => self.eof = true,
                    Ok(n) => {
                        self.buf.extend_from_slice(&chunk[..n]);
                        self.heard = Instant::now();
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                    Err(_) => self.eof = true,
                }
            }
        }

        /// Прибавить свою порцию к общей.
        fn mix(&mut self, out: &mut [i32]) {
            self.fill();
            let frame = self.channels * 2;
            let ready = self.buf.len() / frame;
            if ready == 0 {
                self.started = false;
                self.waiting = None;
                if self.eof { self.drained.get_or_insert_with(Instant::now); }
                return;
            }
            if !self.started {
                let since = *self.waiting.get_or_insert_with(Instant::now);
                if ready < CUSHION && !self.eof && since.elapsed() < CUSHION_WAIT { return; }
                self.started = true;
            }
            let take = ready.min(out.len() / 2);
            for (dst, src) in out.chunks_exact_mut(2).zip(self.buf[..take * frame].chunks_exact(frame)) {
                let left = i32::from(i16::from_le_bytes([src[0], src[1]]));
                let right = if self.channels > 1 { i32::from(i16::from_le_bytes([src[2], src[3]])) } else { left };
                dst[0] += left;
                dst[1] += right;
            }
            self.buf.drain(..take * frame);
        }
    }

    struct Speaker {
        child: Child,
        /// None — закрываем: колонка доигрывает.
        input: Option<std::process::ChildStdin>,
        /// До какого момента колонке хватит отданного.
        supplied: Instant,
    }

    impl Speaker {
        fn open(pcm: &str) -> io::Result<Self> {
            use std::os::unix::process::CommandExt;
            let mut cmd = Command::new(if Path::new("/usr/bin/aplay").exists() { "/usr/bin/aplay" } else { "aplay" });
            cmd.args(["-q", "-D", pcm, "-t", "raw", "-f", "S16_LE", "-r", "48000", "-c", "2"]);
            cmd.args(["-B", "240000", "-F", "20000", "-R", "100000"]);
            // Причину отказа ALSA пишет сама, прямо в журнал.
            cmd.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::inherit());
            unsafe {
                cmd.pre_exec(|| {
                    libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
                    Ok(())
                });
            }
            let mut child = cmd.spawn()?;
            let input = child.stdin.take().ok_or(io::ErrorKind::BrokenPipe)?;
            crate::audio::pipe_size(input.as_raw_fd(), 4096);
            nonblocking(input.as_raw_fd());
            let mut speaker = Self { child, input: Some(input), supplied: Instant::now() };
            for _ in 0..WAKE.as_millis() / PERIOD_TIME.as_millis() {
                speaker.write(&[0; PERIOD * 4])?;
            }
            Ok(speaker)
        }

        fn write(&mut self, mut data: &[u8]) -> io::Result<()> {
            let deadline = Instant::now() + STUCK;
            let Some(input) = self.input.as_mut() else { return Err(io::ErrorKind::BrokenPipe.into()) };
            while !data.is_empty() {
                match input.write(data) {
                    Ok(0) => return Err(io::ErrorKind::BrokenPipe.into()),
                    Ok(n) => data = &data[n..],
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        let left = deadline.saturating_duration_since(Instant::now());
                        if left.is_zero() { return Err(io::ErrorKind::TimedOut.into()); }
                        let mut fd = libc::pollfd { fd: input.as_raw_fd(), events: libc::POLLOUT, revents: 0 };
                        unsafe { libc::poll(&mut fd, 1, left.as_millis() as i32 + 1) };
                    }
                    Err(e) => return Err(e),
                }
            }
            self.supplied = self.supplied.max(Instant::now()) + PERIOD_TIME;
            Ok(())
        }

        /// Доиграть отданное и закрыть.
        fn close(mut self) {
            self.input = None;
            let deadline = Instant::now() + Duration::from_secs(1);
            while matches!(self.child.try_wait(), Ok(None)) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }

    /// Замолчать сразу и дождаться выхода: до него колонка ещё занята.
    impl Drop for Speaker {
        fn drop(&mut self) {
            if matches!(self.child.try_wait(), Ok(None)) {
                crate::audio::interrupt(&self.child);
            }
            self.input = None;
            crate::audio::reap_interrupted(&mut self.child);
        }
    }

    fn nonblocking(fd: i32) {
        unsafe { libc::fcntl(fd, libc::F_SETFL, libc::fcntl(fd, libc::F_GETFL) | libc::O_NONBLOCK) };
    }

    /// Микшер нынешней колонки. Поток живёт, пока есть что играть, и ещё `LINGER`.
    static MIXER: Mutex<Option<(String, Sender<Source>)>> = Mutex::new(None);

    /// Новый звук для колонки `pcm`: s16le, 48 кГц, `channels` каналов; `buffer` — размер канала в байтах.
    pub(crate) fn open(pcm: &str, channels: usize, buffer: i32) -> io::Result<(File, Input)> {
        let mut fds = [0; 2];
        if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let [read, write] = fds.map(|fd| unsafe { <OwnedFd as std::os::fd::FromRawFd>::from_raw_fd(fd) });
        nonblocking(read.as_raw_fd());
        crate::audio::pipe_size(write.as_raw_fd(), buffer);
        let state = Arc::new(AtomicU8::new(PLAYING));
        let mut source = Source::new(read.into(), channels, state.clone());
        let mut mixer = MIXER.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, tx)) = mixer.as_ref().filter(|(current, _)| current == pcm) {
            match tx.send(source) {
                Ok(()) => return Ok((write.into(), Input(state))),
                Err(e) => source = e.0,
            }
        }
        let (tx, rx) = channel();
        let _ = tx.send(source);
        let name = pcm.to_owned();
        std::thread::Builder::new().name("bt-mixer".into()).stack_size(128 * 1024).spawn(move || run(&name, &rx))?;
        *mixer = Some((pcm.to_owned(), tx));
        Ok((write.into(), Input(state)))
    }

    fn run(pcm: &str, rx: &Receiver<Source>) {
        crate::speakervol::refresh_bt_gain();
        let mut sources: Vec<Source> = vec![];
        let mut speaker: Option<Speaker> = None;
        let mut quiet_since = Instant::now();
        loop {
            // Музыку и голос уже перевели на другую колонку: эту держать незачем.
            let replaced = loop {
                match rx.try_recv() {
                    Ok(source) => sources.push(source),
                    Err(e) => break e == TryRecvError::Disconnected,
                }
            };
            // Отданное целиком не обрываем: колонке осталось доиграть последние доли секунды.
            let cut = sources.iter().any(|s| s.cancelled() && s.drained.is_none());
            sources.retain(|s| !s.cancelled());
            sources.retain(|s| {
                let done = s.drained.is_some_and(|at| at.elapsed() >= TAIL);
                if done { s.end(FINISHED); }
                !done
            });
            if sources.iter().all(Source::idle) {
                if cut { speaker = None; }
                if speaker.is_none() || replaced || quiet_since.elapsed() >= LINGER {
                    if let Some(speaker) = speaker.take() { speaker.close(); }
                    if !sources.is_empty() {
                        std::thread::sleep(PERIOD_TIME);
                        for source in &mut sources { source.fill(); }
                        continue;
                    }
                    match rx.recv_timeout(LINGER) {
                        Ok(source) => sources.push(source),
                        Err(RecvTimeoutError::Disconnected) => return,
                        Err(RecvTimeoutError::Timeout) => {
                            // Новый звук мог прийти в последний момент: решаем под замком.
                            let mut mixer = MIXER.lock().unwrap_or_else(|e| e.into_inner());
                            sources.extend(rx.try_iter());
                            if sources.is_empty() {
                                if mixer.as_ref().is_some_and(|(current, _)| current == pcm) { *mixer = None; }
                                return;
                            }
                        }
                    }
                    continue;
                }
            } else {
                quiet_since = Instant::now();
            }
            let mut sum = [0i32; PERIOD * 2];
            for source in &mut sources { source.mix(&mut sum); }
            let mut out = [0u8; PERIOD * 4];
            render(&sum, &mut out, crate::speakervol::bt_output_gain());
            if speaker.is_none() {
                match Speaker::open(pcm) {
                    Ok(opened) => speaker = Some(opened),
                    Err(e) => fail(pcm, &mut sources, &e),
                }
            }
            if let Some(open) = speaker.as_mut() {
                if let Err(e) = open.write(&out) {
                    speaker = None;
                    fail(pcm, &mut sources, &e);
                    continue;
                }
                std::thread::sleep(open.supplied.saturating_duration_since(Instant::now() + LEAD));
            }
        }
    }

    /// Колонка не открылась или пропала. Каналы закрываются, и плееры узнают об этом при следующей записи.
    fn fail(pcm: &str, sources: &mut Vec<Source>, error: &io::Error) {
        log::warn!("bluetooth: звук на {pcm} не идёт: {error}");
        for source in sources.drain(..) { source.end(FAILED); }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn source(channels: usize) -> (File, Source, Input) {
            let mut fds = [0; 2];
            assert_eq!(unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) }, 0);
            let [read, write] = fds.map(|fd| unsafe { <OwnedFd as std::os::fd::FromRawFd>::from_raw_fd(fd) });
            nonblocking(read.as_raw_fd());
            let state = Arc::new(AtomicU8::new(PLAYING));
            (write.into(), Source::new(read.into(), channels, state.clone()), Input(state))
        }

        fn pcm(value: i16, samples: usize) -> Vec<u8> {
            value.to_le_bytes().repeat(samples)
        }

        fn mixed(sources: &mut [&mut Source]) -> [i32; PERIOD * 2] {
            let mut out = [0; PERIOD * 2];
            for source in sources { source.mix(&mut out); }
            out
        }

        #[test]
        fn mono_voice_is_added_to_both_channels_of_stereo_music() {
            let (mut music_in, mut music, _music) = source(2);
            let (mut voice_in, mut voice, _voice) = source(1);
            music_in.write_all(&pcm(100, CUSHION * 2 + PERIOD * 4)).unwrap();
            voice_in.write_all(&pcm(1000, CUSHION + PERIOD)).unwrap();
            assert_eq!(mixed(&mut [&mut music, &mut voice]), [1100; PERIOD * 2]);
        }

        #[test]
        fn paused_sound_stops_holding_the_speaker_until_new_data() {
            let (mut input, mut music, _handle) = source(2);
            assert!(!music.idle());
            music.heard = Instant::now().checked_sub(IDLE).unwrap();
            assert!(music.idle());
            input.write_all(&pcm(1, 4)).unwrap();
            music.fill();
            assert!(!music.idle());
        }

        #[test]
        fn sound_starts_with_a_cushion_but_a_short_click_is_not_lost() {
            let (mut input, mut click, _handle) = source(1);
            input.write_all(&pcm(500, 100)).unwrap();
            assert_eq!(mixed(&mut [&mut click]), [0; PERIOD * 2], "начал без запаса");
            drop(input);
            let out = mixed(&mut [&mut click]);
            assert_eq!((out[0], out[199], out[200]), (500, 500, 0));
            assert!(click.drained.is_none());
            mixed(&mut [&mut click]);
            assert!(click.drained.is_some());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixer_waits_longer_than_bluez_a2dp_start() {
        // BlueZ в bluetoothd обрывает AVDTP Start через 6 с. Если микшер сдаётся раньше,
        // медленная колонка ещё открывает поток, а YaJarvis уже пишет timed out.
        assert!(STUCK > Duration::from_secs(6));
    }
}
