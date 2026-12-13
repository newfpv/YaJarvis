//! Потоковое декодирование MP3 (`nanomp3`), линейный ресемплинг до 48 кГц,
//! вывод в `aplay`/`mini1-pcm` и MD5-подпись для лёгких Lua-плагинов музыки.

use futures_util::StreamExt;
use reqwest::StatusCode;
use serde_json::{Value, json};
use std::{
    io,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU32, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::io::AsyncWriteExt;
use tokio::task::JoinHandle;

const TARGET_RATE: u32 = 48_000;
const CHANNELS: usize = 2;
const BYTES_PER_SEC: f64 = (TARGET_RATE as usize * CHANNELS * 2) as f64;
const MIN_BUFFER_BYTES: usize = 24 * 1024;
const LEAD: Duration = Duration::from_millis(350);

/// Вычислить строчный hex MD5 (RFC 1321) без дополнительных зависимостей.
pub fn md5_hex(data: &[u8]) -> String {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22,
        5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20,
        4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23,
        6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613, 0xfd469501,
        0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193, 0xa679438e, 0x49b40821,
        0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d, 0x02441453, 0xd8a1e681, 0xe7d3fbc8,
        0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed, 0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a,
        0xfffa3942, 0x8771f681, 0x6d9d6122, 0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70,
        0x289b7ec6, 0xeaa127fa, 0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665,
        0xf4292244, 0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb, 0xeb86d391,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = Vec::with_capacity(((data.len() + 8) / 64 + 1) * 64);
    msg.extend_from_slice(data);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_le_bytes());

    let mut a0: u32 = 0x67452301;
    let mut b0: u32 = 0xefcdab89;
    let mut c0: u32 = 0x98badcfe;
    let mut d0: u32 = 0x10325476;

    for chunk in msg.chunks_exact(64) {
        let mut m = [0u32; 16];
        for (i, w) in m.iter_mut().enumerate() {
            *w = u32::from_le_bytes(chunk[i * 4..i * 4 + 4].try_into().unwrap());
        }
        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | ((!b) & d), i),
                16..=31 => ((d & b) | ((!d) & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | (!d)), (7 * i) % 16),
            };
            let temp = d;
            d = c;
            c = b;
            let sum = a.wrapping_add(f).wrapping_add(K[i]).wrapping_add(m[g]);
            b = b.wrapping_add(sum.rotate_left(S[i]));
            a = temp;
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }

    let mut out = String::with_capacity(32);
    for word in [a0, b0, c0, d0] {
        for byte in word.to_le_bytes() {
            use std::fmt::Write;
            let _ = write!(&mut out, "{byte:02x}");
        }
    }
    out
}

pub fn permitted_url(raw: &str, allowed: &[String]) -> Result<reqwest::Url, String> {
    let url = reqwest::Url::parse(raw).map_err(|_| "Некорректный URL аудиопотока".to_string())?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err("Недопустимый URL аудиопотока".into());
    }
    let Some(host) = url.host_str().map(str::to_ascii_lowercase) else {
        return Err("Некорректный хост аудиопотока".into());
    };
    let origin = url.origin().ascii_serialization();
    let ok = allowed.iter().any(|rule| {
        let r = rule.to_ascii_lowercase();
        r == host
            || r == origin
            || r.strip_prefix("*.")
                .is_some_and(|suffix| host.ends_with(&format!(".{suffix}")))
    });
    if !ok {
        return Err(format!("Хост «{host}» не разрешён в network_allow плагина"));
    }
    Ok(url)
}

struct Aplay(Option<tokio::process::Child>);

impl Aplay {
    async fn finish(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
            if child.id().is_some() {
                let _ = child.kill().await;
            }
        }
    }
}

impl Drop for Aplay {
    fn drop(&mut self) {
        let Some(mut child) = self.0.take() else {
            return;
        };
        if child.id().is_none() {
            return;
        }
        #[cfg(unix)]
        if let Some(pid) = child.id() {
            unsafe { libc::kill(pid as libc::pid_t, libc::SIGINT) };
        }
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                if tokio::time::timeout(Duration::from_secs(1), child.wait())
                    .await
                    .is_err()
                {
                    let _ = child.kill().await;
                }
            });
        }
    }
}

fn mini1_helper(data: &Path) -> Option<PathBuf> {
    data.join("mini1-pcm")
        .is_file()
        .then(|| data.join("mini1-pcm"))
        .or_else(|| {
            data.ancestors()
                .skip(1)
                .map(|dir| dir.join("mini1-pcm"))
                .chain([PathBuf::from("/data/opt/jarvisd/mini1-pcm")])
                .find(|path| path.is_file())
        })
}

fn downmix(stereo_pcm: &[u8], out: &mut Vec<u8>) {
    out.clear();
    for frame in stereo_pcm.chunks_exact(4) {
        let left = i16::from_le_bytes([frame[0], frame[1]]) as i32;
        let right = i16::from_le_bytes([frame[2], frame[3]]) as i32;
        out.extend_from_slice(&(((left + right) / 2) as i16).to_le_bytes());
    }
}

fn output_command(helper: Option<&Path>) -> tokio::process::Command {
    match helper {
        Some(helper) => {
            let mut command = tokio::process::Command::new(helper);
            command
                .env("YAJARVIS_MUSIC", "1")
                .env("LD_LIBRARY_PATH", "/system/vendor/quasar/libs")
                .arg("48000");
            command
        }
        None => {
            let aplay = if Path::new("/usr/bin/aplay").exists() {
                "/usr/bin/aplay"
            } else {
                "aplay"
            };
            let mut command = tokio::process::Command::new(aplay);
            command.args([
                "-q", "-D", "default", "-t", "raw", "-f", "S16_LE", "-r", "48000", "-c", "2",
            ]);
            command
        }
    }
}

async fn write_audio(stdin: &mut tokio::process::ChildStdin, data: &[u8]) -> io::Result<()> {
    tokio::time::timeout(Duration::from_secs(3), stdin.write_all(data))
        .await
        .map_err(|_| io::Error::other("ALSA не принимает звук"))?
}

/// Потоковый линейный ресемплер `src_rate -> 48000` для интерливированного стерео.
pub struct Resampler {
    prev_rate: u32,
    prev_l: f32,
    prev_r: f32,
    has_prev: bool,
    pos: f64,
}

impl Default for Resampler {
    fn default() -> Self {
        Self {
            prev_rate: 0,
            prev_l: 0.0,
            prev_r: 0.0,
            has_prev: false,
            pos: 0.0,
        }
    }
}

impl Resampler {
    pub fn push_stereo(&mut self, src_rate: u32, samples: &[(f32, f32)], out: &mut Vec<(f32, f32)>) {
        out.clear();
        if samples.is_empty() || src_rate == 0 {
            return;
        }
        if src_rate == TARGET_RATE {
            self.prev_rate = src_rate;
            out.extend_from_slice(samples);
            if let Some(&(l, r)) = samples.last() {
                self.prev_l = l;
                self.prev_r = r;
                self.has_prev = true;
            }
            self.pos = 0.0;
            return;
        }
        if self.prev_rate != src_rate {
            self.prev_rate = src_rate;
            self.pos = 0.0;
            if !self.has_prev {
                self.prev_l = samples[0].0;
                self.prev_r = samples[0].1;
                self.has_prev = true;
            }
        }
        let step = src_rate as f64 / TARGET_RATE as f64;
        let len = samples.len();
        let mut p = self.pos;
        while p < len as f64 {
            let idx = p.floor() as isize;
            let frac = (p - idx as f64) as f32;
            let (l0, r0) = if idx <= 0 {
                if self.has_prev && idx < 0 {
                    (self.prev_l, self.prev_r)
                } else {
                    samples[0]
                }
            } else {
                samples[(idx as usize).min(len - 1)]
            };
            let next_idx = idx + 1;
            let (l1, r1) = if next_idx <= 0 {
                samples[0]
            } else if (next_idx as usize) < len {
                samples[next_idx as usize]
            } else {
                break;
            };
            out.push((l0 + (l1 - l0) * frac, r0 + (r1 - r0) * frac));
            p += step;
        }
        self.pos = p - len as f64;
        if let Some(&(l, r)) = samples.last() {
            self.prev_l = l;
            self.prev_r = r;
            self.has_prev = true;
        }
    }
}

fn build_stream_client(route: &Value) -> Result<reqwest::Client, String> {
    // Без общего `.timeout(...)`: потоковый MP3 читается минуты подряд по мере воспроизведения.
    // Ограничиваем только установку TCP-соединения и паузу между входящими чанками (`read_timeout`).
    let mut builder = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .read_timeout(Duration::from_secs(20))
        .tcp_keepalive(Duration::from_secs(20));

    if let Some(socks) = route["socks"].as_str() {
        let addr: std::net::SocketAddr = socks
            .parse()
            .map_err(|_| "Неверный адрес SOCKS VPN для аудиопотока".to_string())?;
        if !addr.ip().is_loopback() || addr.port() == 0 {
            return Err("Неверный адрес SOCKS VPN для аудиопотока".into());
        }
        let user = route["user"].as_str().unwrap_or("");
        let pass = route["pass"].as_str().unwrap_or("");
        let mut proxy = reqwest::Proxy::all(format!("socks5h://{socks}"))
            .map_err(|e| format!("SOCKS прокси: {e}"))?;
        if !user.is_empty() || !pass.is_empty() {
            proxy = proxy.basic_auth(user, pass);
        }
        builder = builder.proxy(proxy);
    }

    builder
        .build()
        .map_err(|e| format!("HTTP клиент аудиопотока: {e}"))
}

async fn open_stream_response(
    http: &reqwest::Client,
    initial_url: &reqwest::Url,
    allowed: &[String],
    range_from: Option<u64>,
) -> Result<reqwest::Response, String> {
    let mut url = initial_url.clone();
    for _ in 0..=5 {
        let mut req = http.get(url.clone());
        if let Some(offset) = range_from {
            req = req.header("Range", format!("bytes={offset}-"));
        }
        let resp = req
            .send()
            .await
            .map_err(|e| format!("Аудиопоток: {}", crate::net::short(&e)))?;
        if resp.status().is_redirection() {
            let Some(loc) = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
            else {
                return Err("Аудиопоток: redirect без Location".into());
            };
            let next = url
                .join(loc)
                .map_err(|e| format!("Аудиопоток redirect: {e}"))?;
            if url.scheme() == "https" && next.scheme() != "https" {
                return Err("Аудиопоток: небезопасный redirect на HTTP".into());
            }
            url = permitted_url(next.as_str(), allowed)?;
            continue;
        }
        if !(resp.status().is_success() || resp.status() == StatusCode::PARTIAL_CONTENT) {
            return Err(format!("Аудиопоток: HTTP {}", resp.status()));
        }
        return Ok(resp);
    }
    Err("Аудиопоток: слишком много redirect".into())
}

#[derive(Clone, Debug, Default)]
struct StreamState {
    active: bool,
    playing: bool,
    buffering: bool,
    ended: bool,
    pos: f64,
    dur: f64,
    error: String,
    generation: u64,
}

/// Встроенный потоковый проигрыватель MP3 для Lua-плагинов музыки.
pub struct Mp3StreamPlayer {
    plugin_id: String,
    data_dir: PathBuf,
    allowed_hosts: Vec<String>,
    gain: Arc<AtomicU32>,
    state: Arc<Mutex<StreamState>>,
    task: Mutex<Option<JoinHandle<()>>>,
    generation: AtomicU64,
}

impl Drop for Mp3StreamPlayer {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.task.lock()
            && let Some(handle) = guard.take()
        {
            handle.abort();
        }
    }
}

impl Mp3StreamPlayer {
    pub fn new(plugin_id: String, data_dir: PathBuf, allowed_hosts: Vec<String>) -> Self {
        Self {
            plugin_id,
            data_dir,
            allowed_hosts,
            gain: Arc::new(AtomicU32::new(0.475f32.to_bits())),
            state: Arc::new(Mutex::default()),
            task: Mutex::default(),
            generation: AtomicU64::new(0),
        }
    }

    pub fn set_gain(&self, value: f32) {
        let clamped = if value.is_finite() {
            value.clamp(0.0, 1.0)
        } else {
            0.475
        };
        self.gain.store(clamped.to_bits(), Ordering::Relaxed);
    }

    pub fn stop(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        if let Some(handle) = self.task.lock().unwrap().take() {
            handle.abort();
        }
        let mut st = self.state.lock().unwrap();
        *st = StreamState {
            generation: self.generation.load(Ordering::SeqCst),
            ..Default::default()
        };
    }

    pub fn state(&self) -> Value {
        let st = self.state.lock().unwrap().clone();
        json!({
            "active": st.active,
            "playing": st.playing,
            "buffering": st.buffering,
            "ended": st.ended,
            "pos": st.pos,
            "dur": st.dur,
            "error": st.error,
            "generation": st.generation,
        })
    }

    pub fn play(
        &self,
        raw_url: &str,
        start_sec: f64,
        known_dur: f64,
        route: Value,
    ) -> Result<u64, String> {
        let url = permitted_url(raw_url, &self.allowed_hosts)?;
        let client = build_stream_client(&route)?;
        let generation = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        if let Some(prev) = self.task.lock().unwrap().take() {
            prev.abort();
        }
        {
            let mut st = self.state.lock().unwrap();
            *st = StreamState {
                active: true,
                playing: false,
                buffering: true,
                ended: false,
                pos: start_sec.max(0.0),
                dur: known_dur.max(0.0),
                error: String::new(),
                generation,
            };
        }

        let allowed = self.allowed_hosts.clone();
        let data_dir = self.data_dir.clone();
        let gain = self.gain.clone();
        let state = self.state.clone();
        let plugin_id = self.plugin_id.clone();

        let handle = tokio::spawn(async move {
            let state_cb = state.clone();
            let res = stream_mp3(
                &client,
                &url,
                &allowed,
                start_sec.max(0.0),
                known_dur.max(0.0),
                mini1_helper(&data_dir).as_deref(),
                &gain,
                |pos, dur| {
                    let mut st = state_cb.lock().unwrap();
                    if st.generation == generation {
                        st.playing = true;
                        st.buffering = false;
                        st.pos = pos;
                        if dur > 0.0 {
                            st.dur = dur;
                        }
                    }
                },
            )
            .await;

            let mut st = state.lock().unwrap();
            if st.generation != generation {
                return;
            }
            st.playing = false;
            st.buffering = false;
            st.ended = true;
            if let Err(err) = res {
                log::warn!("аудиопоток ({plugin_id}): {err}");
                st.error = err;
            }
        });
        *self.task.lock().unwrap() = Some(handle);
        Ok(generation)
    }
}

#[allow(clippy::too_many_arguments)]
async fn stream_mp3(
    http: &reqwest::Client,
    url: &reqwest::Url,
    allowed: &[String],
    start_sec: f64,
    known_dur: f64,
    helper: Option<&Path>,
    gain_atomic: &Arc<AtomicU32>,
    mut progress: impl FnMut(f64, f64),
) -> Result<(), String> {
    let mut range_start = 0u64;
    let mut initial_resp = open_stream_response(http, url, allowed, None).await?;
    let content_len = initial_resp.content_length().unwrap_or(0);
    if start_sec > 0.5 && known_dur > 1.0 && content_len > 65536 {
        let est = ((start_sec / known_dur) * content_len as f64) as u64;
        let cand = est.saturating_sub(32768).min(content_len.saturating_sub(32768));
        if cand > 0
            && let Ok(r) = open_stream_response(http, url, allowed, Some(cand)).await
        {
            if r.status() == StatusCode::PARTIAL_CONTENT {
                range_start = cand;
            }
            initial_resp = r;
        }
    }

    let mut bytes_received = range_start;
    let mut reopened = 0u8;
    let mut stream = initial_resp.bytes_stream();
    let mut buf: Vec<u8> = Vec::with_capacity(64 * 1024);
    let mut eof = false;
    let mut header_checked = range_start > 0;
    let mut id3_skip = 0usize;

    let mut decoder = Box::new(nanomp3::Decoder::new());
    let mut pcm_f32 = vec![0.0f32; nanomp3::MAX_SAMPLES_PER_FRAME];
    let mut stereo_buf: Vec<(f32, f32)> = Vec::with_capacity(1152);
    let mut resampled: Vec<(f32, f32)> = Vec::with_capacity(2048);
    let mut out_bytes: Vec<u8> = Vec::with_capacity(8192);
    let mut mono_bytes: Vec<u8> = Vec::with_capacity(4096);
    let mut resampler = Resampler::default();

    let mono = helper.is_some();
    let mut player_guard: Option<Aplay> = None;
    let mut stdin: Option<tokio::process::ChildStdin> = None;
    let mut gain = f32::from_bits(gain_atomic.load(Ordering::Relaxed)).clamp(0.0, 1.0);
    let mut next_write = Instant::now();
    let mut decoded_secs = if range_start > 0 && known_dur > 0.0 && content_len > 0 {
        (range_start as f64 / content_len as f64) * known_dur
    } else {
        0.0
    };
    let mut first_audio = true;

    loop {
        while !eof && buf.len() < MIN_BUFFER_BYTES {
            match stream.next().await {
                Some(Ok(chunk)) => {
                    bytes_received = bytes_received.saturating_add(chunk.len() as u64);
                    let mut slice = chunk.as_ref();
                    if id3_skip > 0 {
                        let cut = id3_skip.min(slice.len());
                        slice = &slice[cut..];
                        id3_skip -= cut;
                    }
                    buf.extend_from_slice(slice);
                    if !header_checked && buf.len() >= 10 {
                        header_checked = true;
                        let skip = nanomp3::id3v2_len(&buf);
                        if skip > 0 {
                            if skip <= buf.len() {
                                buf.drain(..skip);
                            } else {
                                id3_skip = skip - buf.len();
                                buf.clear();
                            }
                        }
                    }
                }
                Some(Err(e)) => {
                    if reopened < 1 && decoded_secs > 1.0 && bytes_received > 0 {
                        reopened += 1;
                        log::info!("аудиопоток: обрыв на {:.1} с, дочитываю с байта {bytes_received}", decoded_secs);
                        if let Ok(r) = open_stream_response(http, url, allowed, Some(bytes_received)).await
                            && r.status() == StatusCode::PARTIAL_CONTENT
                        {
                            stream = r.bytes_stream();
                            continue;
                        }
                    }
                    return Err(format!("обрыв потока: {e}"));
                }
                None => {
                    eof = true;
                    break;
                }
            }
        }
        if buf.is_empty() && eof {
            break;
        }
        let (consumed, res) = decoder.decode(&buf, &mut pcm_f32);
        if consumed == 0 && eof {
            break;
        }
        if consumed == 0 && !eof {
            match stream.next().await {
                Some(Ok(chunk)) => {
                    bytes_received = bytes_received.saturating_add(chunk.len() as u64);
                    buf.extend_from_slice(&chunk);
                    continue;
                }
                Some(Err(e)) => {
                    if reopened < 1 && decoded_secs > 1.0 && bytes_received > 0 {
                        reopened += 1;
                        if let Ok(r) = open_stream_response(http, url, allowed, Some(bytes_received)).await
                            && r.status() == StatusCode::PARTIAL_CONTENT
                        {
                            stream = r.bytes_stream();
                            continue;
                        }
                    }
                    return Err(format!("обрыв потока: {e}"));
                }
                None => break,
            }
        }
        buf.drain(..consumed);

        let info = match res {
            Ok(info) if info.samples_produced > 0 => info,
            Ok(_)
            | Err(nanomp3::DecodeError::ReservoirUnavailable(_))
            | Err(nanomp3::DecodeError::Corrupt(_)) => {
                if let Some(fi) = res.err().and_then(|e| e.frame_info().copied())
                    && fi.samples_produced > 0
                    && fi.sample_rate > 0
                {
                    decoded_secs += fi.samples_produced as f64 / fi.sample_rate as f64;
                }
                continue;
            }
            Err(_) => continue,
        };
        let frame_dur = info.samples_produced as f64 / info.sample_rate as f64;
        decoded_secs += frame_dur;
        if decoded_secs + 0.05 < start_sec {
            continue;
        }
        let ch = info.channels.num() as usize;
        let sample_count = info.samples_produced * ch;
        if sample_count > pcm_f32.len() {
            continue;
        }
        stereo_buf.clear();
        if ch == 1 {
            for &s in &pcm_f32[..sample_count] {
                stereo_buf.push((s, s));
            }
        } else {
            for pair in pcm_f32[..sample_count].chunks_exact(2) {
                stereo_buf.push((pair[0], pair[1]));
            }
        }
        resampler.push_stereo(info.sample_rate, &stereo_buf, &mut resampled);
        if resampled.is_empty() {
            continue;
        }
        let target_gain = f32::from_bits(gain_atomic.load(Ordering::Relaxed)).clamp(0.0, 1.0);
        gain = if target_gain < gain {
            target_gain
        } else {
            gain + (target_gain - gain) * 0.1
        };
        out_bytes.clear();
        for &(l, r) in &resampled {
            let ls = (l * gain * 32767.0).round().clamp(-32767.0, 32767.0) as i16;
            let rs = (r * gain * 32767.0).round().clamp(-32767.0, 32767.0) as i16;
            out_bytes.extend_from_slice(&ls.to_le_bytes());
            out_bytes.extend_from_slice(&rs.to_le_bytes());
        }

        if stdin.is_none() {
            let mut c = output_command(helper)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .spawn()
                .map_err(|e| format!("Не удалось запустить aplay: {e}"))?;
            let pipe = c.stdin.take().ok_or("Нет входа aplay")?;
            stdin = Some(pipe);
            player_guard = Some(Aplay(Some(c)));
            next_write = Instant::now();
        }
        let Some(ref mut writer) = stdin else { break };
        if !first_audio
            && let Some(deadline) = next_write.checked_sub(LEAD)
        {
            tokio::time::sleep_until(deadline.into()).await;
        }
        first_audio = false;
        if mono {
            downmix(&out_bytes, &mut mono_bytes);
            write_audio(writer, &mono_bytes)
                .await
                .map_err(|e| format!("Аудио вывод: {e}"))?;
        } else {
            write_audio(writer, &out_bytes)
                .await
                .map_err(|e| format!("Аудио вывод: {e}"))?;
        }
        next_write = next_write.max(Instant::now())
            + Duration::from_secs_f64(out_bytes.len() as f64 / BYTES_PER_SEC);
        let est_dur = if known_dur > 0.0 {
            known_dur
        } else {
            decoded_secs
        };
        progress(decoded_secs.min(est_dur.max(decoded_secs)), est_dur);
    }

    drop(stdin);
    if let Some(mut guard) = player_guard {
        guard.finish().await;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn md5_matches_rfc1321_and_yandex_vector() {
        assert_eq!(md5_hex(b""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(
            md5_hex(b"The quick brown fox jumps over the lazy dog"),
            "9e107d9d372bb6826bd81d3542a419d6"
        );
        let yandex_input = b"XGRlBW9FXlekgbPrRHuSiAget-mp3/dir/track.mp3secret";
        assert_eq!(md5_hex(yandex_input).len(), 32);
        assert_eq!(
            md5_hex(yandex_input),
            "a191c7396e9a2cfece4f068f3575bf51"
        );
    }

    #[test]
    fn resampler_preserves_48k_and_upsamples_44100_to_48000() {
        let mut r = Resampler::default();
        let src: Vec<(f32, f32)> = (0..1152)
            .map(|i| {
                let v = (i as f32 * 0.05).sin();
                (v, -v)
            })
            .collect();
        let mut out = Vec::new();
        r.push_stereo(48_000, &src, &mut out);
        assert_eq!(out.len(), 1152);
        assert!((out[10].0 - src[10].0).abs() < 1e-6);

        let mut r2 = Resampler::default();
        let mut total_out = 0usize;
        for _ in 0..10 {
            r2.push_stereo(44_100, &src, &mut out);
            total_out += out.len();
        }
        let expected = (11520.0_f64 * 48_000.0 / 44_100.0).round() as usize;
        assert!(
            (total_out as isize - expected as isize).abs() <= 4,
            "got {total_out}, expected ~{expected}"
        );
    }
}
