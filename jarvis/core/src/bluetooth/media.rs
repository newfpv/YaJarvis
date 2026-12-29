//! Входящий звук телефона. Состояние читается одним снимком BlueZ, без
//! обращений к D-Bus на потоке микрофона и без зависимости от плагинов.
use std::sync::Mutex;
use std::time::{Duration, Instant};

const RESUME: Duration = Duration::from_secs(120);
const STALE: Duration = Duration::from_secs(8);

#[cfg(test)]
mod tests;

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Remote {
    device: String,
    player: Option<String>,
    control: bool,
    playing: bool,
    paused: bool,
    stream: bool,
    transport_volume: Option<(String, u8)>,
}

impl Remote {
    fn active(&self) -> bool {
        // Некоторые телефоны оставляют транспорт открытым после Pause.
        self.playing || (self.stream && !self.paused)
    }
}

// В GetManagedObjects есть и ссылки на объекты внутри variant. Разбираем
// только ключи объектов и свойства соответствующего интерфейса.
#[cfg(any(unix, test))]
pub(super) fn read_remote(raw: &str, preferred: Option<&str>) -> Option<Remote> {
    let mut phones = std::collections::BTreeMap::<&str, Remote>::new();
    let mut path = "";
    let mut iface = "";
    let mut key = "";
    let mut sink = false;
    let mut active = false;
    let mut volume = None;
    let mut selected = std::collections::BTreeSet::new();
    for line in raw.lines().map(str::trim) {
        if let Some(new) = line
            .strip_prefix("object path \"")
            .and_then(|v| v.strip_suffix('"'))
        {
            path = new;
            iface = "";
            key = "";
            continue;
        }
        let Some((_, tail)) = path
            .strip_prefix("/org/bluez/hci")
            .and_then(|p| p.split_once("/dev_"))
        else {
            continue;
        };
        let (addr, suffix) = tail.split_once('/').unwrap_or((tail, ""));
        if addr.len() != 17 || !addr.bytes().all(|c| c.is_ascii_hexdigit() || c == b'_') {
            continue;
        }
        let device = &path[..path.len() - tail.len() + addr.len()];
        if let Some(s) = line
            .strip_prefix("string \"")
            .and_then(|s| s.strip_suffix('"'))
        {
            if s.starts_with("org.bluez.") {
                iface = s;
                key = "";
                sink = false;
                active = false;
                volume = None;
            } else {
                key = s;
            }
        } else if let Some(val) = line.strip_prefix("variant") {
            let val = val.trim();
            let text = val
                .strip_prefix("string \"")
                .and_then(|s| s.strip_suffix('"'))
                .unwrap_or("");
            if !matches!(
                iface,
                "org.bluez.MediaPlayer1" | "org.bluez.MediaControl1" | "org.bluez.MediaTransport1"
            ) {
                continue;
            }
            let r = phones.entry(device).or_insert_with(|| Remote {
                device: device.into(),
                ..Default::default()
            });
            match (iface, key) {
                ("org.bluez.MediaControl1", "Connected") => r.control = val == "boolean true",
                ("org.bluez.MediaControl1", "Player") => {
                    if let Some(p) = val
                        .strip_prefix("object path \"")
                        .and_then(|s| s.strip_suffix('"'))
                    {
                        selected.insert(p);
                    }
                }
                ("org.bluez.MediaPlayer1", "Status" | "Name" | "Type")
                    if suffix.starts_with("player") && !suffix.contains('/') =>
                {
                    let playing = matches!(text, "playing" | "forward-seek" | "reverse-seek");
                    if key != "Status" && r.player.is_some() {
                        continue;
                    }
                    if r.player.is_none()
                        || r.player.as_deref() == Some(path)
                        || playing
                        || (!r.playing
                            && (selected.contains(path) || (text == "paused" && !r.paused)))
                    {
                        r.player = Some(path.to_owned());
                        r.playing = playing;
                        r.paused = text == "paused";
                    }
                }
                ("org.bluez.MediaTransport1", "UUID") => {
                    sink = text.to_ascii_lowercase().starts_with("0000110b")
                }
                ("org.bluez.MediaTransport1", "State") => active = text == "active",
                ("org.bluez.MediaTransport1", "Volume") => {
                    volume = val.strip_prefix("uint16 ").and_then(|v| v.parse::<u8>().ok()).filter(|v| *v <= 127);
                }
                _ => {}
            }
            if sink && active {
                r.stream = true;
                if let Some(level) = volume { r.transport_volume = Some((path.to_owned(), level)); }
            }
            key = "";
        }
    }
    phones
        .into_values()
        .filter(|r| r.player.is_some() || r.control || r.stream)
        .max_by_key(|r| {
            (
                r.active(),
                r.stream,
                preferred == Some(r.device.as_str()),
                r.paused,
                r.player.is_some(),
            )
        })
}

#[derive(Default)]
struct Focus {
    remote: Option<Remote>,
    seen: Option<Instant>,
    paused_at: Option<Instant>,
    // После выбора локальной музыки ждём, пока телефон подтвердит паузу.
    yielding: Option<Instant>,
}

#[derive(Default)]
pub(crate) struct Phone(Mutex<Focus>, tokio::sync::Mutex<()>);

/// Older phones accept a relative key but do not report an absolute level.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum PhoneStep {
    Absolute(i64),
    Relative,
    /// Наушники или колонка, которым Станция отдаёт звук.
    Headphones(i64),
}

impl PhoneStep {
    pub(crate) fn flash(&self, leds: &crate::led::Leds) {
        if let Self::Absolute(level) | Self::Headphones(level) = self {
            leds.flash_volume(*level);
        }
    }

    pub(crate) fn reply(&self) -> String {
        match self {
            Self::Absolute(level) => format!("Громкость телефона {level} из 10."),
            Self::Relative => "Передал команду громкости телефону.".into(),
            Self::Headphones(level) => format!("Громкость Bluetooth {level} из 10."),
        }
    }
}

fn phone_level(raw: u8) -> i64 {
    (i64::from(raw) * 10 + 63) / 127
}

fn next_phone_volume(old: u8, delta: i64) -> u8 {
    (i64::from(old) + delta.signum() * 12).clamp(0, 127) as u8
}

impl Focus {
    fn current(&self, now: Instant) -> Option<&Remote> {
        self.seen.filter(|at| now.duration_since(*at) < STALE)?;
        self.remote.as_ref()
    }

    fn update(&mut self, next: Option<Remote>, now: Instant) {
        let same = self
            .current(now)
            .is_some_and(|p| next.as_ref().is_some_and(|n| n.device == p.device));
        if !same {
            self.paused_at = None;
            self.yielding = None;
        }
        if next.as_ref().is_some_and(Remote::active) {
            self.paused_at = None;
        } else {
            if same && self.yielding.is_none() && self.remote.as_ref().is_some_and(Remote::active) {
                self.paused_at = Some(now);
            }
            self.yielding = None;
        }
        self.seen = Some(now);
        self.remote = next;
    }

    fn playing(&self, now: Instant) -> bool {
        self.current(now).is_some_and(Remote::active)
            && !self
                .yielding
                .is_some_and(|at| now.duration_since(at) < Duration::from_secs(2))
    }

    fn recent(&self, now: Instant) -> bool {
        self.current(now).is_some()
            && self
                .paused_at
                .is_some_and(|at| now.duration_since(at) < RESUME)
    }

    fn target(&self, op: &str, local_busy: bool, now: Instant) -> Option<(&Remote, &'static str)> {
        let r = self.current(now)?;
        let playing = self.playing(now);
        let resume = self.paused_at.is_some()
            || (!local_busy
                && self.yielding.is_none()
                && (r.paused || r.control || r.player.is_some()));
        let method = match op {
            "pause" | "stop" if playing || self.recent(now) => "Pause",
            "resume" if playing || resume => "Play",
            "toggle" if playing => "Pause",
            "toggle" if resume => "Play",
            "next" | "related" if playing || self.recent(now) => "Next",
            "prev" if playing || self.recent(now) => "Previous",
            _ => return None,
        };
        Some((r, method))
    }
}

impl Phone {
    pub(crate) fn playing(&self) -> bool {
        self.0.lock().unwrap().playing(Instant::now()) && !super::is_source_mode()
    }

    pub(crate) fn paused_recently(&self) -> bool {
        self.0.lock().unwrap().recent(Instant::now()) && !super::is_source_mode()
    }

    pub(crate) fn selected(&self) -> bool {
        self.playing() || self.paused_recently()
    }

    pub(crate) fn volume_percent(&self) -> Option<i64> {
        if !self.playing() { return None; }
        let (_, level) = self.0.lock().unwrap().remote.as_ref()?.transport_volume.clone()?;
        Some((i64::from(level) * 100 + 63) / 127)
    }

    /// Only fall back to the station when the phone cannot take the command.
    /// At either end of the phone's range keep the independent mixer intact.
    pub(crate) async fn volume_step(&self, delta: i64) -> Option<PhoneStep> {
        #[cfg(unix)]
        if delta != 0 && headphones() {
            // Два быстрых нажатия — два шага: иначе оба прочитали бы одну и ту же громкость.
            let _guard = self.1.lock().await;
            return headphones_step(delta).await;
        }
        #[cfg(unix)]
        if delta != 0 && self.playing() {
            let _guard = self.1.lock().await;
            let remote = {
                let focus = self.0.lock().unwrap();
                if !focus.playing(Instant::now()) || super::is_source_mode() { return None; }
                focus.remote.clone()?
            };
            if let Some((path, old)) = remote.transport_volume {
                let next = next_phone_volume(old, delta);
                if next == old { return Some(PhoneStep::Absolute(phone_level(old))); }
                let value = format!("variant:uint16:{next}");
                let result = query(&[&path, "org.freedesktop.DBus.Properties.Set",
                    "string:org.bluez.MediaTransport1", "string:Volume", &value]).await?;
                if result.status.success() {
                    let mut focus = self.0.lock().unwrap();
                    if let Some((current, level)) = focus.remote.as_mut().and_then(|r| r.transport_volume.as_mut())
                        && *current == path && *level == old { *level = next; }
                    return Some(PhoneStep::Absolute(phone_level(next)));
                }
                let err = String::from_utf8_lossy(&result.stderr);
                if !["NotSupported", "PropertyReadOnly", "UnknownProperty", "UnknownMethod"]
                    .iter().any(|e| err.contains(e)) { return None; }
            }
            // Some firmware exposes only the older MediaControl1 AVRCP keys.
            if remote.control {
                let method = if delta > 0 { "VolumeUp" } else { "VolumeDown" };
                let result = query(&[&remote.device, &format!("org.bluez.MediaControl1.{method}")]).await?;
                if result.status.success() { return Some(PhoneStep::Relative); }
            }
        }
        let _ = delta;
        None
    }

    pub(crate) async fn control(
        &self,
        op: &str,
        local_busy: bool,
    ) -> Option<Result<&'static str, String>> {
        let (remote, method) = {
            let focus = self.0.lock().unwrap();
            let (r, method) = focus.target(op, local_busy, Instant::now())?;
            (r.clone(), method)
        };
        if super::is_source_mode() {
            return None;
        }
        let result = send(&remote, method).await;
        Some(result.map(|_| {
            let event = match method {
                "Play" => "resume",
                "Pause" => "pause",
                "Next" => "next",
                _ => "prev",
            };
            crate::led::transport_event(event);
            match method {
                "Play" => "Продолжаю.",
                "Pause" => "Пауза.",
                "Next" => "Переключаю вперёд.",
                _ => "Переключаю назад.",
            }
        }))
    }

    // Пользователь явно начал воспроизведение на колонке. Проигрыватель
    // телефона теперь не должен перехватывать последующее «продолжи».
    pub(crate) async fn yield_to_local(&self) -> Result<(), String> {
        let remote = {
            let mut f = self.0.lock().unwrap();
            f.paused_at = None;
            if !f.playing(Instant::now()) || super::is_source_mode() {
                return Ok(());
            }
            f.yielding = Some(Instant::now());
            f.remote.clone().unwrap()
        };
        let result = send(&remote, "Pause").await;
        if result.is_err() {
            self.0.lock().unwrap().yielding = None;
        }
        result
    }
}

/// Музыка идёт в наушники («Передача»): «громче» и «тише» меняют их громкость, а не молчащий
/// динамик Станции (#460). Без абсолютной громкости у наушников шагает Станция, как раньше.
pub(crate) fn headphones() -> bool {
    super::is_source_mode()
        && super::output_pcm_for(super::AudioRole::Music).is_some_and(|pcm| super::mix::mixes(&pcm))
}

#[cfg(unix)]
async fn headphones_step(delta: i64) -> Option<PhoneStep> {
    let mac = super::RUNTIME.read().unwrap().connected_mac.clone()?;
    let reply = query(&["/", "org.freedesktop.DBus.ObjectManager.GetManagedObjects"]).await?;
    if !reply.status.success() { return None; }
    let (path, read) = source_volume(&String::from_utf8_lossy(&reply.stdout), &mac)?;
    // BlueZ покажет новую громкость, только когда ответят наушники, а нажимают быстрее.
    static LAST: Mutex<Option<(String, u8, Instant)>> = Mutex::new(None);
    let old = LAST.lock().unwrap().as_ref()
        .filter(|(p, _, at)| *p == path && at.elapsed() < Duration::from_secs(2))
        .map_or(read, |(_, level, _)| *level);
    let next = next_phone_volume(old, delta);
    if next != old {
        let value = format!("variant:uint16:{next}");
        let result = query(&[&path, "org.freedesktop.DBus.Properties.Set",
            "string:org.bluez.MediaTransport1", "string:Volume", &value]).await?;
        if !result.status.success() {
            log::info!("Bluetooth: наушники не приняли громкость: {}", String::from_utf8_lossy(&result.stderr).trim());
            return None;
        }
        *LAST.lock().unwrap() = Some((path, next, Instant::now()));
    }
    Some(PhoneStep::Headphones(phone_level(next)))
}

/// Транспорт A2DP, которым Станция отдаёт звук устройству `mac` (UUID 110a), и его громкость 0–127.
/// Volume есть только у устройств с абсолютной громкостью AVRCP.
#[cfg(any(unix, test))]
fn source_volume(raw: &str, mac: &str) -> Option<(String, u8)> {
    let dev = format!("/dev_{}/", mac.to_ascii_uppercase().replace(':', "_"));
    let (mut path, mut iface, mut key) = ("", "", "");
    let (mut source, mut volume) = (false, None);
    let mut found = None;
    for line in raw.lines().map(str::trim) {
        if let Some(new) = line.strip_prefix("object path \"").and_then(|v| v.strip_suffix('"')) {
            (path, iface, key) = (new, "", "");
            (source, volume) = (false, None);
            continue;
        }
        if !path.contains(&dev) {
            continue;
        }
        if let Some(s) = line.strip_prefix("string \"").and_then(|s| s.strip_suffix('"')) {
            if s.starts_with("org.bluez.") { (iface, key) = (s, ""); } else { key = s; }
        } else if let Some(val) = line.strip_prefix("variant") {
            let val = val.trim();
            if iface == "org.bluez.MediaTransport1" {
                match key {
                    "UUID" => source = val.strip_prefix("string \"")
                        .is_some_and(|u| u.to_ascii_lowercase().starts_with("0000110a")),
                    "Volume" => volume = val.strip_prefix("uint16 ")
                        .and_then(|v| v.parse::<u8>().ok()).filter(|v| *v <= 127),
                    _ => {}
                }
                if source && let Some(level) = volume {
                    found = Some((path.to_owned(), level));
                }
            }
            key = "";
        }
    }
    found
}

async fn send(remote: &Remote, method: &str) -> Result<(), String> {
    #[cfg(unix)]
    {
        let mut calls = Vec::new();
        if let Some(path) = &remote.player {
            calls.push((path, "org.bluez.MediaPlayer1"));
        }
        if remote.control {
            calls.push((&remote.device, "org.bluez.MediaControl1"));
        }
        for (path, interface) in calls {
            let Some(output) = query(&[path, &format!("{interface}.{method}")]).await else {
                break;
            };
            if output.status.success() {
                return Ok(());
            }
            // Не повторяем Next при таймауте, иначе можно пропустить два трека.
            let error = String::from_utf8_lossy(&output.stderr);
            if ![
                "NotSupported",
                "UnknownMethod",
                "UnknownObject",
                "UnknownInterface",
            ]
            .iter()
            .any(|e| error.contains(e))
            {
                break;
            }
        }
    }
    #[cfg(not(unix))]
    let _ = (remote, method);
    Err("Плеер телефона не принял команду по Bluetooth.".into())
}

#[cfg(unix)]
async fn query(args: &[&str]) -> Option<std::process::Output> {
    let mut cmd = tokio::process::Command::new("dbus-send");
    cmd.kill_on_drop(true)
        .args([
            "--system",
            "--print-reply",
            "--reply-timeout=900",
            "--dest=org.bluez",
        ])
        .args(args);
    tokio::time::timeout(Duration::from_millis(1300), cmd.output())
        .await
        .ok()?
        .ok()
}

#[cfg(unix)]
fn signals() -> Option<(
    tokio::process::Child,
    tokio::io::Lines<tokio::io::BufReader<tokio::process::ChildStdout>>,
)> {
    use std::process::Stdio;
    use tokio::io::AsyncBufReadExt;
    let mut cmd = tokio::process::Command::new("dbus-monitor");
    // Не оставляем наблюдателя после замены ядра супервизором.
    #[cfg(target_os = "linux")]
    unsafe {
        cmd.pre_exec(|| {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    cmd.args(["--system", "--profile"]);
    for iface in [
        "Adapter1",
        "Device1",
        "MediaPlayer1",
        "MediaTransport1",
        "MediaControl1",
    ] {
        cmd.arg(format!(
            "type='signal',sender='org.bluez',member='PropertiesChanged',arg0='org.bluez.{iface}'"
        ));
    }
    cmd.arg("type='signal',sender='org.bluez',interface='org.freedesktop.DBus.ObjectManager'");
    let mut child = cmd
        .kill_on_drop(true)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let lines = tokio::io::BufReader::new(child.stdout.take()?).lines();
    Some((child, lines))
}

#[cfg(unix)]
pub(crate) async fn watch(engine: std::sync::Weak<crate::engine::Engine>) {
    let Some(mut local) = engine.upgrade().map(|e| e.music.playback_changes()) else {
        return;
    };
    let mut monitor = signals();
    let mut last = None;
    let mut last_pause = None;
    let mut last_link = None;
    let mut last_monitor_poll: Option<Instant> = None;
    let mut idle = super::adapter::IdleTimer::default();
    loop {
        let Some(e) = engine.upgrade() else { break };
        let standalone = e.store.with(|s| s.standalone_no_alice);
        let mut idle_sink = false;
        let next = if super::is_source_mode() {
            last_link = None;
            Some(None)
        } else if let Some(reply) =
            query(&["/", "org.freedesktop.DBus.ObjectManager.GetManagedObjects"]).await
            && reply.status.success()
        {
            let raw = String::from_utf8_lossy(&reply.stdout);
            let st = super::adapter::snapshot(&raw);
            let preferred = e
                .music
                .phone
                .0
                .lock()
                .unwrap()
                .remote
                .as_ref()
                .map(|r| r.device.clone());
            let remote = if st.supported && !st.powered {
                None
            } else {
                read_remote(&raw, preferred.as_deref())
            };
            if st.supported {
                let link = (st.powered, !st.connected.is_empty());
                if last_link.replace(link).is_some_and(|prev| prev != link) {
                    // D-Bus may report a link change in the middle of a word.
                    // Arm the capture watchdog without resetting either detector.
                    e.mic.bluetooth_changed();
                }
            }
            idle_sink = super::adapter::idle(&st, remote.is_some());
            Some(remote)
        } else {
            None // transient D-Bus failure, not a disconnect
        };
        if let Some(next) = next {
            let connected = next.is_some();
            let playing = next.as_ref().is_some_and(Remote::active);
            e.music.phone.0.lock().unwrap().update(next, Instant::now());
            let previous = last.replace((connected, playing));
            if playing && !previous.is_some_and(|(_, p)| p) {
                e.music.cancel_voice_resume();
            }
            if previous.is_some_and(|(c, _)| c != connected) {
                e.mic.bluetooth_changed();
            }
            if let Some((was_connected, was_playing)) = previous
                && standalone
                && !super::is_source_mode()
                && !e.talking()
                && !e.player.playing()
                && !e.timers.is_ringing()
            {
                if connected != was_connected {
                    crate::led::station_event(if connected {
                        "bluetooth_connected"
                    } else {
                        "bluetooth_disconnected"
                    });
                    if !playing && !e.music.playing() {
                        e.system_cue(if connected {
                            crate::sounds::Sound::BtOn
                        } else {
                            crate::sounds::Sound::BtOff
                        });
                    }
                } else if playing && !was_playing {
                    crate::led::station_event("bluetooth_playing");
                }
            }
        }
        super::adapter::check_idle(
            &mut idle,
            idle_sink && standalone,
            &e.store,
        )
        .await;
        let conflict = e.music.phone.playing() && e.music.local_playing();
        if !conflict {
            last_pause = None;
        } else if !e.timers.is_ringing()
            && !e.is_alarm_streaming()
            && last_pause.is_none_or(|at: Instant| at.elapsed() >= Duration::from_secs(2))
        {
            last_pause = Some(Instant::now());
            e.music.pause_for_phone(&e.host).await;
        }
        let local_playing = e.music.local_playing();
        let phone_connected = last.is_some_and(|(c, _)| c);
        let delay = if conflict || (monitor.is_none() && (e.music.playing() || phone_connected)) {
            Duration::from_millis(350)
        } else if local_playing {
            Duration::from_secs(1)
        } else if monitor.is_some() && !standalone && !phone_connected {
            Duration::from_secs(5)
        } else {
            Duration::from_secs(3)
        };
        drop(e);
        // Старые прошивки без dbus-monitor опрашиваем чаще при воспроизведении.
        tokio::select! {
            _ = tokio::time::sleep(delay) => {},
            changed = local.changed() => if changed.is_err() { break; },
            live = async {
                let Some((_, lines)) = &mut monitor else { return std::future::pending().await };
                while let Ok(Some(line)) = lines.next_line().await {
                    if line.contains("PropertiesChanged") || line.contains("InterfacesAdded") || line.contains("InterfacesRemoved") {
                        return true;
                    }
                }
                false
            } => {
                if !live {
                    monitor = None;
                    continue;
                }
                // Coalesce bursts of BlueZ signals and enforce a minimum 500 ms interval
                // between monitor-triggered GetManagedObjects forks.
                let min_wait = Duration::from_millis(100).max(
                    last_monitor_poll
                        .map_or(Duration::ZERO, |at| Duration::from_millis(500).saturating_sub(at.elapsed())),
                );
                tokio::time::sleep(min_wait).await;
                if let Some((_, lines)) = &mut monitor {
                    for _ in 0..64 {
                        match tokio::time::timeout(Duration::from_millis(20), lines.next_line()).await {
                            Ok(Ok(Some(_))) => continue,
                            Ok(Ok(None)) => {
                                monitor = None;
                                break;
                            }
                            _ => break,
                        }
                    }
                }
                last_monitor_poll = Some(Instant::now());
            }
        }
    }
}
