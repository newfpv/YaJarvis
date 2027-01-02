//! Системные звуки Алисы из прошивки колонки (Ogg Opus) с резервным синтезом.
//! Сами `.opus`-файлы в репозиторий не входят: читаются на колонке динамически при запуске.

pub mod system;
pub(crate) mod cues;
use std::ffi::c_int;
use std::io::{Cursor, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

pub const NATIVE_RATE: usize = 48_000;

const SOUND_DIRS: &[&str] = &[
    "/data/quasar/data/sounds/common",
    "/system/vendor/quasar/sounds/common",
    "/system/vendor/quasar/sounds/ru-RU",
    "/system/vendor/quasar/sounds/ru",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Sound {
    TurnOn,
    TurnOff,
    Error,
    Volume,
    VolumeDown,
    Timer,
    /// Звук уведомления Алисы: им начинается напоминание.
    Notification,
    /// Звук активации Алисы («тудун»): им можно откликаться на слово.
    SpotterStart,
    SpotterCancel,
    BtOn,
    BtOff,
}

impl Sound {
    pub fn volume_step(direction: i64) -> Self {
        if direction < 0 { Self::VolumeDown } else { Self::Volume }
    }

    pub fn for_volume_action(action: crate::speakervol::VolumeAction) -> Self {
        use crate::speakervol::VolumeAction::*;
        Self::volume_step(match action {
            Step(delta) | StationStep(delta) | Channel(crate::speakervol::ChannelVolume::Step(_, delta)) => delta,
            Channel(crate::speakervol::ChannelVolume::Set(..)) => 0,
            Set(level) => level - crate::speakervol::speaker_volume().unwrap_or(level),
            Mute(true) => -1,
            Mute(false) => 1,
        })
    }

    fn filenames(self) -> &'static [&'static str] {
        match self {
            Sound::TurnOn => &["alice-iot-sounds-turn-on.opus", "alice_iot_sounds_turn_on.opus"],
            Sound::TurnOff => &["alice-iot-sounds-turn-off.opus", "alice_iot_sounds_turn_off.opus"],
            Sound::Error => &["alice-iot-sounds-on-off-unknown-state.opus", "alice_iot_sounds_on_off_unknown_state.opus"],
            Sound::Volume => &["volume_up.opus", "volume_up.mp3", "volume_sound.opus", "volume_sound.mp3"],
            Sound::VolumeDown => &["volume_down.opus", "volume_down.mp3", "volume_sound.opus", "volume_sound.mp3"],
            Sound::Timer => &["timer.opus", "timer.wav"],
            Sound::Notification => &["notification_sound.opus", "notification_sound.mp3"],
            Sound::SpotterCancel => &["spotter_cancel.opus", "spotter_cancel.mp3"],
            Sound::SpotterStart => &["spotter_start.opus", "spotter_start.mp3"],
            Sound::BtOn => &["bluetooth_turning_on_jingle.opus"],
            Sound::BtOff => &["bluetooth_turning_off_jingle.opus"],
        }
    }
}

const SCENARIO_SOUNDS: &[(&str, &str, Sound)] = &[
    ("on", "Включение", Sound::TurnOn),
    ("off", "Выключение", Sound::TurnOff),
    ("notification", "Уведомление", Sound::Notification),
    ("timer", "Таймер", Sound::Timer),
    ("volume", "Громкость", Sound::Volume),
    ("bluetooth_on", "Подключение Bluetooth", Sound::BtOn),
    ("bluetooth_off", "Отключение Bluetooth", Sound::BtOff),
    ("error", "Ошибка", Sound::Error),
];
pub const UPLOAD_MAX: usize = 128 * 1024;

pub fn scenario_volume(input: &Value) -> u8 {
    if input["use_current_volume"] == true { 100 }
    else { input["volume"].as_u64().unwrap_or(100).min(100) as u8 }
}
const MAX_CUSTOM_SOUNDS: usize = 12;
static SOUND_UPLOAD: Mutex<()> = Mutex::new(());

fn custom_id(id: &str) -> bool {
    id.len() == 19 && id.starts_with("custom_") && id[7..].bytes().all(|b| b.is_ascii_hexdigit())
}

pub fn scenario_sounds(data: &Path) -> Vec<Value> {
    let mut list: Vec<_> = SCENARIO_SOUNDS.iter().map(|(id, name, _)| {
        json!({"id": id, "name": name, "custom": false})
    }).collect();
    if let Ok(files) = std::fs::read_dir(data.join("scenario-sounds")) {
        let mut custom: Vec<_> = files.flatten().filter_map(|file| {
            let fname = file.file_name();
            let id = fname.to_str()?.strip_suffix(".opus")?;
            if !custom_id(id) { return None; }
            let name = std::fs::read_to_string(file.path().with_extension("name")).ok()?;
            Some((name, id.to_string()))
        }).collect();
        custom.sort();
        list.extend(custom.into_iter().map(|(name, id)| json!({"id": id,"name": name,"custom": true})));
    }
    list
}

fn decode_custom(bytes: &[u8]) -> Result<DecodedSound, String> {
    let decoded = decode_opus(bytes, NATIVE_RATE, Some(5))
        .map_err(|why| format!("Нужен файл Ogg Opus до 5 секунд: {why}"))?;
    if decoded.pcm.len() > NATIVE_RATE * 5 {
        return Err("Сигнал должен длиться не более 5 секунд.".into());
    }
    Ok(decoded)
}

pub fn save_scenario_sound(data: &Path, name: &str, bytes: &[u8]) -> Result<Value, String> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 80 || name.chars().any(char::is_control) {
        return Err("Введите название звука до 80 символов.".into());
    }
    if bytes.is_empty() || bytes.len() > UPLOAD_MAX { return Err("Размер звука до 128 КиБ.".into()); }
    decode_custom(bytes)?;
    let _guard = SOUND_UPLOAD.lock().unwrap();
    let dir = data.join("scenario-sounds");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    if std::fs::read_dir(&dir).map_err(|e| e.to_string())?.flatten()
        .filter(|e| e.path().extension().is_some_and(|ext| ext == "opus")).count() >= MAX_CUSTOM_SOUNDS
    { return Err("Можно хранить до 12 своих сигналов.".into()); }
    let id = format!("custom_{}", crate::settings::rand_hex(6));
    let path = dir.join(format!("{id}.opus"));
    crate::settings::write_atomic(&path, bytes, 0o600).map_err(|e| e.to_string())?;
    if let Err(e) = crate::settings::write_atomic(&path.with_extension("name"), name.as_bytes(), 0o600) {
        let _ = std::fs::remove_file(&path);
        return Err(e.to_string());
    }
    Ok(json!({"id": id, "name": name, "custom": true}))
}

pub fn delete_scenario_sound(data: &Path, id: &str) -> Result<(), String> {
    if !custom_id(id) { return Err("Можно удалить только загруженный сигнал.".into()); }
    let _guard = SOUND_UPLOAD.lock().unwrap();
    let path = data.join("scenario-sounds").join(format!("{id}.opus"));
    std::fs::remove_file(&path).map_err(|e| e.to_string())?;
    let _ = std::fs::remove_file(path.with_extension("name"));
    Ok(())
}

pub fn scenario_sound(data: &Path, id: &str) -> Result<Arc<DecodedSound>, String> {
    if let Some((_, _, kind)) = SCENARIO_SOUNDS.iter().find(|(key, _, _)| *key == id) {
        return Ok(load(*kind, NATIVE_RATE));
    }
    if !custom_id(id) { return Err("Звук не найден.".into()); }
    let bytes = std::fs::read(data.join("scenario-sounds").join(format!("{id}.opus")))
        .map_err(|_| "Загруженный звук не найден.")?;
    Ok(Arc::new(decode_custom(&bytes)?))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum WifiPrompt {
    NoConn,
    ApReady,
    Connecting,
    Ok,
    Fail,
}

impl WifiPrompt {
    pub fn bytes(self) -> &'static [u8] {
        match self {
            WifiPrompt::NoConn => include_bytes!("../assets/wifi/wifi_no_conn.opus"),
            WifiPrompt::ApReady => include_bytes!("../assets/wifi/wifi_ap_ready.opus"),
            WifiPrompt::Connecting => include_bytes!("../assets/wifi/wifi_connecting.opus"),
            WifiPrompt::Ok => include_bytes!("../assets/wifi/wifi_ok.opus"),
            WifiPrompt::Fail => include_bytes!("../assets/wifi/wifi_fail.opus"),
        }
    }
}

pub fn load_wifi_prompt(kind: WifiPrompt, target_rate: usize) -> Result<DecodedSound, String> {
    decode_ogg_opus(kind.bytes(), target_rate)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum IpPrompt {
    Intro,
    Repeat,
    Dot,
    Port,
    D0,
    D1,
    D2,
    D3,
    D4,
    D5,
    D6,
    D7,
    D8,
    D9,
}

impl IpPrompt {
    #[cfg(test)]
    pub const fn all() -> [IpPrompt; 14] {
        [
            IpPrompt::Intro,
            IpPrompt::Repeat,
            IpPrompt::Dot,
            IpPrompt::Port,
            IpPrompt::D0,
            IpPrompt::D1,
            IpPrompt::D2,
            IpPrompt::D3,
            IpPrompt::D4,
            IpPrompt::D5,
            IpPrompt::D6,
            IpPrompt::D7,
            IpPrompt::D8,
            IpPrompt::D9,
        ]
    }

    pub const fn from_digit(b: u8) -> Option<Self> {
        match b {
            b'0' => Some(IpPrompt::D0),
            b'1' => Some(IpPrompt::D1),
            b'2' => Some(IpPrompt::D2),
            b'3' => Some(IpPrompt::D3),
            b'4' => Some(IpPrompt::D4),
            b'5' => Some(IpPrompt::D5),
            b'6' => Some(IpPrompt::D6),
            b'7' => Some(IpPrompt::D7),
            b'8' => Some(IpPrompt::D8),
            b'9' => Some(IpPrompt::D9),
            _ => None,
        }
    }

    pub fn bytes(self) -> &'static [u8] {
        match self {
            IpPrompt::Intro => include_bytes!("../assets/wifi/ip_intro.opus"),
            IpPrompt::Repeat => include_bytes!("../assets/wifi/ip_repeat.opus"),
            IpPrompt::Dot => include_bytes!("../assets/wifi/ip_dot.opus"),
            IpPrompt::Port => include_bytes!("../assets/wifi/ip_port.opus"),
            IpPrompt::D0 => include_bytes!("../assets/wifi/ip_0.opus"),
            IpPrompt::D1 => include_bytes!("../assets/wifi/ip_1.opus"),
            IpPrompt::D2 => include_bytes!("../assets/wifi/ip_2.opus"),
            IpPrompt::D3 => include_bytes!("../assets/wifi/ip_3.opus"),
            IpPrompt::D4 => include_bytes!("../assets/wifi/ip_4.opus"),
            IpPrompt::D5 => include_bytes!("../assets/wifi/ip_5.opus"),
            IpPrompt::D6 => include_bytes!("../assets/wifi/ip_6.opus"),
            IpPrompt::D7 => include_bytes!("../assets/wifi/ip_7.opus"),
            IpPrompt::D8 => include_bytes!("../assets/wifi/ip_8.opus"),
            IpPrompt::D9 => include_bytes!("../assets/wifi/ip_9.opus"),
        }
    }
}

pub fn load_ip_prompt(kind: IpPrompt, target_rate: usize) -> Result<DecodedSound, String> {
    decode_ogg_opus(kind.bytes(), target_rate)
}

/// Собирает единый PCM-буфер: подтверждение Wi-Fi + «Мой ай-пи адрес» + цифры с точками + порт + «Повторяю» + повтор.
pub fn compose_wifi_connected_ip(
    ip: std::net::Ipv4Addr,
    port: u16,
    target_rate: usize,
) -> Result<DecodedSound, String> {
    let rate = normalize_opus_rate(target_rate);
    let ok = load_wifi_prompt(WifiPrompt::Ok, rate)?;
    let intro = load_ip_prompt(IpPrompt::Intro, rate)?;
    let repeat = load_ip_prompt(IpPrompt::Repeat, rate)?;
    let dot = load_ip_prompt(IpPrompt::Dot, rate)?;
    let port_clip = (port > 0)
        .then(|| load_ip_prompt(IpPrompt::Port, rate))
        .transpose()?;

    let ip_str = ip.to_string();
    let port_str = if port > 0 { port.to_string() } else { String::new() };
    let mut digits: [Option<Vec<i16>>; 10] = std::array::from_fn(|_| None);
    for b in ip_str.bytes().chain(port_str.bytes()) {
        if let Some(d) = IpPrompt::from_digit(b) {
            let idx = (b - b'0') as usize;
            if digits[idx].is_none() {
                digits[idx] = Some(load_ip_prompt(d, rate)?.pcm);
            }
        }
    }

    let push_silence = |pcm: &mut Vec<i16>, ms: usize| {
        let count = (rate * ms) / 1000;
        if count > 0 {
            pcm.resize(pcm.len() + count, 0);
        }
    };
    let push_ip_and_port = |pcm: &mut Vec<i16>| {
        let mut prev_digit = false;
        for b in ip_str.bytes() {
            if b == b'.' {
                if prev_digit {
                    push_silence(pcm, 110);
                }
                pcm.extend_from_slice(&dot.pcm);
                push_silence(pcm, 150);
                prev_digit = false;
            } else if b.is_ascii_digit() {
                if prev_digit {
                    push_silence(pcm, 65);
                }
                if let Some(ref clip) = digits[(b - b'0') as usize] {
                    pcm.extend_from_slice(clip);
                }
                prev_digit = true;
            }
        }
        if let Some(ref pclip) = port_clip {
            push_silence(pcm, 240);
            pcm.extend_from_slice(&pclip.pcm);
            push_silence(pcm, 160);
            let mut prev = false;
            for b in port_str.bytes() {
                if b.is_ascii_digit() {
                    if prev {
                        push_silence(pcm, 65);
                    }
                    if let Some(ref clip) = digits[(b - b'0') as usize] {
                        pcm.extend_from_slice(clip);
                    }
                    prev = true;
                }
            }
        }
    };

    let mut pcm = Vec::with_capacity(rate * 22);
    pcm.extend_from_slice(&ok.pcm);
    push_silence(&mut pcm, 350);
    pcm.extend_from_slice(&intro.pcm);
    push_silence(&mut pcm, 220);
    push_ip_and_port(&mut pcm);
    push_silence(&mut pcm, 550);
    pcm.extend_from_slice(&repeat.pcm);
    push_silence(&mut pcm, 220);
    push_ip_and_port(&mut pcm);
    push_silence(&mut pcm, 100);

    Ok(DecodedSound { pcm, rate, native: true })
}

#[derive(Clone, Debug)]
pub struct DecodedSound {
    pub pcm: Vec<i16>,
    pub rate: usize,
    /// Загруженный файл играет с собственным уровнем, без усиления речевого тракта.
    pub native: bool,
}

// Only use built-in Russian recordings on devices that ship them.
// They contain spoken confirmations, not arbitrary text-to-speech.
const ALICE_DONE: &str = "/system/vendor/quasar/sounds/ru-RU/alice-iot-sounds-done.wav";
const ALICE_GOOD: &str = "/system/vendor/quasar/sounds/ru-RU/alice-iot-sounds-good.wav";

pub fn has_alice_confirmation() -> bool {
    Path::new(ALICE_DONE).is_file() || Path::new(ALICE_GOOD).is_file()
}

fn read_confirmation(path: &Path) -> Option<DecodedSound> {
    let file = std::fs::File::open(path).ok()?;
    if file.metadata().ok()?.len() > 256 * 1024 { return None; }
    let mut pcm = Vec::new();
    let complete = stream_wav_reader(file, |part| {
        if pcm.len() + part.len() > NATIVE_RATE * 2 { return Ok(false); }
        pcm.extend_from_slice(part);
        Ok(true)
    }).ok()?;
    if !complete || pcm.len() < NATIVE_RATE / 10 { return None; }
    let peak = pcm.iter().map(|v| v.unsigned_abs()).max()?;
    if peak < 100 { return None; }
    if peak > 12000 {
        for v in &mut pcm { *v = (i32::from(*v) * 12000 / i32::from(peak)) as i16; }
    }
    Some(DecodedSound { pcm, rate: NATIVE_RATE, native: false })
}

pub fn alice_confirmation(schedule: bool) -> Option<DecodedSound> {
    let paths = if schedule { [ALICE_GOOD, ALICE_DONE] } else { [ALICE_DONE, ALICE_GOOD] };
    paths.into_iter().find_map(|p| read_confirmation(Path::new(p)))
}

/// Определяет звук подтверждения умного дома по тексту команды (включение / выключение).
pub fn iot_sound_for(cmd: &str) -> Sound {
    let norm = crate::fastcmd::norm_text(cmd);
    let off_stems = [
        "выключ", "выруб", "отключ", "отруб", "погас", "потуш", "притуш", "гаси", "туши", "закрой", "закры",
    ];
    for w in norm.split_whitespace() {
        if w == "off" || off_stems.iter().any(|p| w.starts_with(p)) {
            return Sound::TurnOff;
        }
    }
    Sound::TurnOn
}

/// Загружает звук из кэша, пытаясь прочитать системный `.opus` с колонки на `target_rate`;
/// при его отсутствии или ошибке декодирования возвращает синтезированный звук 16 кГц.
pub fn load(kind: Sound, target_rate: usize) -> Arc<DecodedSound> {
    system::bank().load(kind, target_rate)
}

fn load_from_disk(data: &Path, kind: Sound, target_rate: usize) -> Option<DecodedSound> {
    let names = kind.filenames();
    if names.is_empty() {
        return None;
    }
    let local = data.join("sounds");
    // User uploads are checked by Bank first. Prefer the actual firmware to legacy data files.
    for dir in SOUND_DIRS.iter().map(Path::new).chain(std::iter::once(local.as_path())) {
        for name in names {
            if kind == Sound::VolumeDown && dir == local && name.starts_with("volume_sound.") {
                continue; // The old local override belonged to volume up only.
            }
            let path = dir.join(name);
            let Ok(bytes) = std::fs::read(&path) else {
                continue;
            };
            match decode_audio(&bytes, target_rate) {
                Ok(sound) => return Some(sound),
                Err(err) => log::warn!("sounds: не удалось декодировать {}: {err}", path.display()),
            }
        }
    }
    None
}

fn fallback(kind: Sound) -> DecodedSound {
    let (pcm, rate) = match kind {
        Sound::Volume | Sound::VolumeDown => {
            let dir = if kind == Sound::VolumeDown { -1 } else { 1 };
            (crate::engine::volume_tick(5., dir, 16_000), 16_000)
        }
        Sound::Timer => (crate::timers::chime(), 16_000),
        Sound::Error | Sound::SpotterCancel | Sound::BtOff => (crate::fastcmd::earcon(false), 16_000),
        _ => (crate::fastcmd::earcon(true), 16_000),
    };
    DecodedSound { pcm, rate, native: false }
}

fn normalize_opus_rate(rate: usize) -> usize {
    match rate {
        8_000 | 12_000 | 16_000 | 24_000 | 48_000 => rate,
        _ => NATIVE_RATE,
    }
}

struct OpusDec(*mut libopus_sys::OpusDecoder);

impl OpusDec {
    fn new(rate: usize, channels: usize) -> Result<Self, String> {
        let mut err: c_int = 0;
        let ptr = unsafe {
            libopus_sys::opus_decoder_create(
                rate as libopus_sys::opus_int32,
                channels as c_int,
                &mut err,
            )
        };
        if ptr.is_null() || err != libopus_sys::OPUS_OK as c_int {
            if !ptr.is_null() {
                unsafe { libopus_sys::opus_decoder_destroy(ptr) };
            }
            return Err(format!("opus_decoder_create вернул {err}"));
        }
        Ok(Self(ptr))
    }

    fn decode(&mut self, pkt: &[u8], out: &mut [i16], max_frame: usize) -> Result<usize, String> {
        let n = unsafe {
            libopus_sys::opus_decode(
                self.0,
                pkt.as_ptr(),
                pkt.len() as libopus_sys::opus_int32,
                out.as_mut_ptr(),
                max_frame as c_int,
                0,
            )
        };
        if n < 0 {
            return Err(format!("opus_decode вернул {n}"));
        }
        Ok(n as usize)
    }
}

impl Drop for OpusDec {
    fn drop(&mut self) {
        unsafe { libopus_sys::opus_decoder_destroy(self.0) };
    }
}

struct OpusHead {
    channels: usize,
    pre_skip: u16,
    gain_q78: i16,
}

fn parse_opus_head(pkt: &[u8]) -> Result<OpusHead, String> {
    if pkt.len() < 19 || &pkt[..8] != b"OpusHead" {
        return Err("отсутствует заголовок OpusHead".into());
    }
    if (pkt[8] & 0xF0) != 0 {
        return Err(format!("неподдерживаемая версия OpusHead: {}", pkt[8]));
    }
    let channels = pkt[9] as usize;
    if !(1..=2).contains(&channels) || pkt[18] != 0 {
        return Err(format!("неподдерживаемая конфигурация каналов: ch={}, family={}", channels, pkt[18]));
    }
    let pre_skip = u16::from_le_bytes([pkt[10], pkt[11]]);
    let gain_q78 = i16::from_le_bytes([pkt[16], pkt[17]]);
    Ok(OpusHead { channels, pre_skip, gain_q78 })
}

/// Декодирует контейнер Ogg Opus (RFC 7845) в моно `i16` на частоте `target_rate`
/// (поддерживаются стандартные частоты Opus: 8000/12000/16000/24000/48000, иначе 48000).
pub fn decode_ogg_opus(data: &[u8], target_rate: usize) -> Result<DecodedSound, String> {
    decode_opus(data, target_rate, None)
}

fn decode_opus(data: &[u8], target_rate: usize, max_seconds: Option<usize>) -> Result<DecodedSound, String> {
    let rate = normalize_opus_rate(target_rate);
    let mut pos = 0usize;
    let mut target_serial: Option<u32> = None;
    let mut pkt_buf: Vec<u8> = Vec::new();
    let mut head: Option<OpusHead> = None;
    let mut saw_tags = false;
    let mut dec: Option<OpusDec> = None;
    let mut frame_buf: Vec<i16> = Vec::new();
    let mut pcm: Vec<i16> = Vec::new();
    let mut last_granule: Option<i64> = None;
    const MAX_FRAME_PER_CH: usize = 5760;

    while pos < data.len() {
        let hdr = data.get(pos..pos + 27).ok_or("обрезанный заголовок Ogg")?;
        if &hdr[0..4] != b"OggS" {
            return Err("нет сигнатуры OggS".into());
        }
        if hdr[4] != 0 {
            return Err(format!("неподдерживаемая версия Ogg: {}", hdr[4]));
        }
        let flags = hdr[5];
        let granule = i64::from_le_bytes(hdr[6..14].try_into().unwrap());
        let serial = u32::from_le_bytes(hdr[14..18].try_into().unwrap());
        let n_segs = hdr[26] as usize;

        let seg_start = pos + 27;
        let seg_end = seg_start + n_segs;
        let lacing = data.get(seg_start..seg_end).ok_or("обрезана таблица сегментов Ogg")?;
        let body_len: usize = lacing.iter().map(|&b| b as usize).sum();
        let body_end = seg_end + body_len;
        let body = data.get(seg_end..body_end).ok_or("обрезано тело страницы Ogg")?;
        pos = body_end;

        if target_serial.is_none() {
            if (flags & 0x02) != 0 && body.starts_with(b"OpusHead") {
                target_serial = Some(serial);
            } else {
                continue;
            }
        }
        if target_serial != Some(serial) {
            continue;
        }

        let mut off = 0usize;
        for &seg in lacing {
            let len = seg as usize;
            pkt_buf.extend_from_slice(&body[off..off + len]);
            off += len;
            if seg < 255 {
                let pkt = std::mem::take(&mut pkt_buf);
                if head.is_none() {
                    let h = parse_opus_head(&pkt)?;
                    frame_buf.resize(MAX_FRAME_PER_CH * h.channels, 0);
                    dec = Some(OpusDec::new(rate, h.channels)?);
                    head = Some(h);
                } else if !saw_tags {
                    if pkt.len() < 8 || &pkt[..8] != b"OpusTags" {
                        return Err("отсутствует заголовок OpusTags".into());
                    }
                    saw_tags = true;
                } else if !pkt.is_empty() {
                    let ch = head.as_ref().unwrap().channels;
                    let n = dec.as_mut().unwrap().decode(&pkt, &mut frame_buf, MAX_FRAME_PER_CH)?;
                    if max_seconds.is_some_and(|seconds| pcm.len() + n > rate * seconds + MAX_FRAME_PER_CH) {
                        return Err("Сигнал должен длиться не более 5 секунд.".into());
                    }
                    if ch == 1 {
                        pcm.extend_from_slice(&frame_buf[..n]);
                    } else {
                        for i in 0..n {
                            let mix = (frame_buf[2 * i] as i32 + frame_buf[2 * i + 1] as i32) / 2;
                            pcm.push(mix as i16);
                        }
                    }
                }
            }
        }

        if saw_tags && granule >= 0 {
            last_granule = Some(granule);
        }
        if (flags & 0x04) != 0 {
            break;
        }
    }

    let head = head.ok_or("OpusHead не найден")?;
    if let Some(g) = last_granule
        && g > 0
    {
        let max_samples = ((g as u128 * rate as u128) / NATIVE_RATE as u128) as usize;
        if pcm.len() > max_samples {
            pcm.truncate(max_samples);
        }
    }
    let skip = ((head.pre_skip as u128 * rate as u128) / NATIVE_RATE as u128) as usize;
    pcm.drain(..skip.min(pcm.len()));

    if pcm.is_empty() {
        return Err("в Opus-потоке нет аудиосэмплов".into());
    }

    if head.gain_q78 != 0 {
        let gain = 10f64.powf(head.gain_q78 as f64 / (256.0 * 20.0));
        for s in &mut pcm {
            *s = ((*s as f64) * gain).round().clamp(-32768.0, 32767.0) as i16;
        }
    }

    Ok(DecodedSound { pcm, rate, native: true })
}

fn resample_linear(pcm: &[i16], from_rate: usize, to_rate: usize) -> Vec<i16> {
    if pcm.is_empty() || from_rate == 0 || to_rate == 0 || from_rate == to_rate {
        return pcm.to_vec();
    }
    let out_len = ((pcm.len() as u128 * to_rate as u128) / from_rate as u128).max(1) as usize;
    let last = pcm.len() - 1;
    (0..out_len)
        .map(|i| {
            let pos = i as f64 * from_rate as f64 / to_rate as f64;
            let idx = (pos as usize).min(last);
            let next = (idx + 1).min(last);
            let frac = pos - idx as f64;
            (pcm[idx] as f64 * (1.0 - frac) + pcm[next] as f64 * frac)
                .round()
                .clamp(-32768.0, 32767.0) as i16
        })
        .collect()
}

/// Декодирует MP3 в моно `i16` на частоте `target_rate` через чистый Rust (`nanomp3`).
pub fn decode_mp3(data: &[u8], target_rate: usize) -> Result<DecodedSound, String> {
    let rate = normalize_opus_rate(target_rate);
    let dec = nanomp3::decode_all::<i16>(data);
    let Some(ch) = dec.channels else {
        return Err("не удалось декодировать MP3".into());
    };
    if dec.sample_rate == 0 || dec.samples.is_empty() {
        return Err("не удалось декодировать MP3".into());
    }
    let mono: Vec<i16> = match ch {
        nanomp3::Channels::Mono => dec.samples,
        nanomp3::Channels::Stereo => dec
            .samples
            .chunks_exact(2)
            .map(|c| ((c[0] as i32 + c[1] as i32) / 2) as i16)
            .collect(),
    };
    let pcm = resample_linear(&mono, dec.sample_rate as usize, rate);
    if pcm.is_empty() {
        return Err("в MP3 нет аудиосэмплов".into());
    }
    Ok(DecodedSound { pcm, rate, native: true })
}

/// Декодирует Ogg Opus (по заголовку `OggS`) или MP3 (часть системных `.opus`-ассетов Яндекса).
pub fn decode_audio(data: &[u8], target_rate: usize) -> Result<DecodedSound, String> {
    if data.starts_with(b"RIFF") {
        let mut pcm = Vec::new();
        stream_wav_reader(data, |chunk| { pcm.extend_from_slice(chunk); Ok(true) })?;
        let rate = normalize_opus_rate(target_rate);
        return Ok(DecodedSound { pcm:resample_linear(&pcm,NATIVE_RATE,rate), rate, native:true });
    }
    if data.starts_with(b"OggS") {
        decode_ogg_opus(data, target_rate)
    } else {
        decode_mp3(data, target_rate)
    }
}

pub const ALARM_SOUND_MAX: usize = 8 * 1024 * 1024;
const ALARM_SOUND_FILE: &str = "alarm-sound.bin";
const ALARM_SOUND_META: &str = "alarm-sound.json";
const ALARM_SOUNDS_DIR: &str = "alarm-sounds";
const ALARM_SOUNDS_TOTAL_MAX: usize = 24 * 1024 * 1024;
const ALARM_CHUNK_SAMPLES: usize = NATIVE_RATE / 20;
static ALARM_SOUND_IO: Mutex<()> = Mutex::new(());

fn valid_alarm_sound_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 32
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn alarm_sound_paths(data: &Path, alarm_id: Option<&str>) -> Result<(PathBuf, PathBuf), String> {
    match alarm_id {
        None => Ok((data.join(ALARM_SOUND_FILE), data.join(ALARM_SOUND_META))),
        Some(id) => {
            if !valid_alarm_sound_id(id) {
                return Err("Некорректный идентификатор будильника.".into());
            }
            let dir = data.join(ALARM_SOUNDS_DIR);
            Ok((dir.join(format!("{id}.bin")), dir.join(format!("{id}.json"))))
        }
    }
}

fn alarm_sounds_other_bytes(dir: &Path, exclude_bin: &Path) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            if p == exclude_bin || p.extension().and_then(|s| s.to_str()) != Some("bin") {
                return None;
            }
            e.metadata().ok().map(|m| m.len() as usize)
        })
        .sum()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AlarmFormat {
    Mp3,
    Wav,
    OggOpus,
}

impl AlarmFormat {
    fn as_str(self) -> &'static str {
        match self {
            AlarmFormat::Mp3 => "mp3",
            AlarmFormat::Wav => "wav",
            AlarmFormat::OggOpus => "ogg",
        }
    }
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct AlarmSoundMeta {
    name: String,
    format: String,
    size_bytes: usize,
}

fn detect_alarm_format(header: &[u8]) -> AlarmFormat {
    if header.len() >= 12 && &header[0..4] == b"RIFF" && &header[8..12] == b"WAVE" {
        AlarmFormat::Wav
    } else if header.starts_with(b"OggS") {
        AlarmFormat::OggOpus
    } else {
        AlarmFormat::Mp3
    }
}

fn clean_alarm_name(raw: &str) -> String {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or(raw).trim();
    let cleaned: String = base
        .chars()
        .filter(|c| !c.is_control())
        .take(80)
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        "Мелодия будильника".into()
    } else {
        trimmed.to_string()
    }
}

struct ChunkEmitter<F> {
    buf: Vec<i16>,
    emit: F,
    stopped: bool,
    emitted_any: bool,
}

impl<F: FnMut(&[i16]) -> Result<bool, String>> ChunkEmitter<F> {
    fn new(emit: F) -> Self {
        Self {
            buf: Vec::with_capacity(ALARM_CHUNK_SAMPLES * 2),
            emit,
            stopped: false,
            emitted_any: false,
        }
    }

    fn push(&mut self, samples: &[i16]) -> Result<bool, String> {
        if self.stopped || samples.is_empty() {
            return Ok(!self.stopped);
        }
        self.buf.extend_from_slice(samples);
        while self.buf.len() >= ALARM_CHUNK_SAMPLES {
            self.emitted_any = true;
            let keep = (self.emit)(&self.buf[..ALARM_CHUNK_SAMPLES])?;
            self.buf.drain(..ALARM_CHUNK_SAMPLES);
            if !keep {
                self.stopped = true;
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn finish_or(mut self, empty_err: &str) -> Result<bool, String> {
        if !self.emitted_any && self.buf.is_empty() {
            return Err(empty_err.into());
        }
        if !self.stopped && !self.buf.is_empty() {
            self.emitted_any = true;
            let keep = (self.emit)(&self.buf)?;
            self.buf.clear();
            if !keep {
                self.stopped = true;
            }
        }
        Ok(!self.stopped)
    }
}

struct MonoResampler {
    in_rate: usize,
    pos: f64,
    pending: Vec<i16>,
    out: Vec<i16>,
}

impl MonoResampler {
    fn new(in_rate: usize) -> Self {
        Self {
            in_rate,
            pos: 0.0,
            pending: Vec::with_capacity(2048),
            out: Vec::with_capacity(2048),
        }
    }

    fn push<F: FnMut(&[i16]) -> Result<bool, String>>(
        &mut self,
        input: &[i16],
        emitter: &mut ChunkEmitter<F>,
    ) -> Result<bool, String> {
        if input.is_empty() {
            return Ok(!emitter.stopped);
        }
        if self.in_rate == NATIVE_RATE {
            return emitter.push(input);
        }
        self.pending.extend_from_slice(input);
        let step = self.in_rate as f64 / NATIVE_RATE as f64;
        self.out.clear();
        while self.pos + 1.0 < self.pending.len() as f64 {
            let idx = self.pos as usize;
            let frac = self.pos - idx as f64;
            let s = self.pending[idx] as f64 * (1.0 - frac) + self.pending[idx + 1] as f64 * frac;
            self.out.push(s.round().clamp(-32768.0, 32767.0) as i16);
            self.pos += step;
        }
        let drop_n = (self.pos as usize).min(self.pending.len().saturating_sub(1));
        if drop_n > 0 {
            self.pending.drain(..drop_n);
            self.pos -= drop_n as f64;
        }
        if !self.out.is_empty() {
            return emitter.push(&self.out);
        }
        Ok(!emitter.stopped)
    }

    fn flush<F: FnMut(&[i16]) -> Result<bool, String>>(
        self,
        emitter: &mut ChunkEmitter<F>,
    ) -> Result<(), String> {
        if !emitter.stopped && self.in_rate != NATIVE_RATE && !self.pending.is_empty() {
            let idx = (self.pos as usize).min(self.pending.len() - 1);
            let _ = emitter.push(&self.pending[idx..=idx])?;
        }
        Ok(())
    }
}

fn read_exact_or_eof(r: &mut impl Read, buf: &mut [u8]) -> Result<bool, String> {
    let mut off = 0usize;
    while off < buf.len() {
        match r.read(&mut buf[off..]) {
            Ok(0) => {
                return if off == 0 {
                    Ok(false)
                } else {
                    Err("обрезанные аудиоданные".into())
                };
            }
            Ok(n) => off += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(format!("ошибка чтения аудио: {e}")),
        }
    }
    Ok(true)
}

fn read_exact_req(r: &mut impl Read, buf: &mut [u8], label: &str) -> Result<(), String> {
    if read_exact_or_eof(r, buf)? {
        Ok(())
    } else {
        Err(label.into())
    }
}

fn skip_bytes(r: &mut impl Read, mut n: usize) -> Result<(), String> {
    let mut scratch = [0u8; 2048];
    while n > 0 {
        let take = n.min(scratch.len());
        read_exact_req(r, &mut scratch[..take], "обрезанный контейнер аудио")?;
        n -= take;
    }
    Ok(())
}

fn stream_wav_reader<R: Read, F: FnMut(&[i16]) -> Result<bool, String>>(
    mut r: R,
    emit: F,
) -> Result<bool, String> {
    let mut riff = [0u8; 12];
    read_exact_req(&mut r, &mut riff, "обрезанный заголовок WAV")?;
    if &riff[0..4] != b"RIFF" || &riff[8..12] != b"WAVE" {
        return Err("неверный заголовок WAV".into());
    }

    let mut fmt: Option<(u16, usize, u16)> = None;
    let mut emitter = ChunkEmitter::new(emit);
    loop {
        let mut ch_hdr = [0u8; 8];
        if !read_exact_or_eof(&mut r, &mut ch_hdr)? {
            return Err("в WAV не найдены аудиоданные".into());
        }
        let id = &ch_hdr[0..4];
        let size = u32::from_le_bytes([ch_hdr[4], ch_hdr[5], ch_hdr[6], ch_hdr[7]]) as usize;
        let pad = size & 1;

        if id == b"fmt " {
            if size < 16 || size > 4096 {
                return Err("неподдерживаемый заголовок fmt в WAV".into());
            }
            let mut body = vec![0u8; size];
            read_exact_req(&mut r, &mut body, "обрезанный блок fmt в WAV")?;
            if pad > 0 {
                skip_bytes(&mut r, pad)?;
            }
            let tag = u16::from_le_bytes([body[0], body[1]]);
            let is_pcm = tag == 1
                || (tag == 0xFFFE
                    && body.len() >= 40
                    && u16::from_le_bytes([body[24], body[25]]) == 1);
            if !is_pcm {
                return Err("поддерживается только несжатый PCM WAV".into());
            }
            let channels = u16::from_le_bytes([body[2], body[3]]) as usize;
            let sample_rate = u32::from_le_bytes([body[4], body[5], body[6], body[7]]) as usize;
            let bits = u16::from_le_bytes([body[14], body[15]]);
            if !(1..=2).contains(&channels)
                || !(8_000..=192_000).contains(&sample_rate)
                || !matches!(bits, 8 | 16 | 24)
            {
                return Err("неподдерживаемый формат WAV (нужен PCM 8/16/24-bit, моно/стерео, 8–192 кГц)".into());
            }
            fmt = Some((channels as u16, sample_rate, bits));
        } else if id == b"data" {
            let Some((ch, in_rate, bits)) = fmt else {
                return Err("в WAV отсутствует блок fmt".into());
            };
            let ch = ch as usize;
            let bytes_per_sample = (bits / 8) as usize;
            let frame_bytes = ch * bytes_per_sample;
            let mut rem = size;
            let mut resampler = MonoResampler::new(in_rate);
            let mut raw = vec![0u8; frame_bytes * 512];
            let mut carry = Vec::<u8>::with_capacity(frame_bytes);
            let mut mono = Vec::<i16>::with_capacity(512);
            while rem > 0 {
                let want = rem.min(raw.len());
                let n = match r.read(&mut raw[..want]) {
                    Ok(0) => break,
                    Ok(n) => n,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(e) => return Err(format!("ошибка чтения WAV: {e}")),
                };
                rem -= n;
                let mut slice = &raw[..n];
                mono.clear();
                let decode_frame = |f: &[u8]| -> i16 {
                    let read_ch = |off: usize| -> i32 {
                        match bits {
                            8 => (i32::from(f[off]) - 128) << 8,
                            16 => i32::from(i16::from_le_bytes([f[off], f[off + 1]])),
                            _ => i32::from(i16::from_le_bytes([f[off + 1], f[off + 2]])),
                        }
                    };
                    if ch == 1 {
                        read_ch(0) as i16
                    } else {
                        ((read_ch(0) + read_ch(bytes_per_sample)) / 2) as i16
                    }
                };
                if !carry.is_empty() {
                    let need = frame_bytes - carry.len();
                    let take = need.min(slice.len());
                    carry.extend_from_slice(&slice[..take]);
                    slice = &slice[take..];
                    if carry.len() == frame_bytes {
                        mono.push(decode_frame(&carry));
                        carry.clear();
                    }
                }
                for frame in slice.chunks_exact(frame_bytes) {
                    mono.push(decode_frame(frame));
                }
                let rem_tail = slice.len() % frame_bytes;
                if rem_tail > 0 {
                    carry.extend_from_slice(&slice[slice.len() - rem_tail..]);
                }
                if !resampler.push(&mono, &mut emitter)? {
                    return Ok(false);
                }
            }
            resampler.flush(&mut emitter)?;
            return emitter.finish_or("в WAV нет аудиосэмплов");
        } else {
            skip_bytes(&mut r, size + pad)?;
        }
    }
}

fn stream_ogg_opus_reader<R: Read, F: FnMut(&[i16]) -> Result<bool, String>>(
    mut r: R,
    emit: F,
) -> Result<bool, String> {
    let mut target_serial: Option<u32> = None;
    let mut pkt_buf: Vec<u8> = Vec::new();
    let mut head: Option<OpusHead> = None;
    let mut saw_tags = false;
    let mut dec: Option<OpusDec> = None;
    let mut frame_buf: Vec<i16> = Vec::new();
    let mut pre_skip_rem = 0usize;
    let mut gain = 1.0f64;
    let mut mono = Vec::<i16>::new();
    let mut emitter = ChunkEmitter::new(emit);
    const MAX_FRAME_PER_CH: usize = 5760;

    let mut hdr = [0u8; 27];
    while read_exact_or_eof(&mut r, &mut hdr)? {
        if &hdr[0..4] != b"OggS" {
            return Err("нет сигнатуры OggS".into());
        }
        if hdr[4] != 0 {
            return Err(format!("неподдерживаемая версия Ogg: {}", hdr[4]));
        }
        let flags = hdr[5];
        let serial = u32::from_le_bytes(hdr[14..18].try_into().unwrap());
        let n_segs = hdr[26] as usize;
        let mut lacing = vec![0u8; n_segs];
        read_exact_req(&mut r, &mut lacing, "обрезана таблица сегментов Ogg")?;
        let body_len: usize = lacing.iter().map(|&b| b as usize).sum();
        let mut body = vec![0u8; body_len];
        read_exact_req(&mut r, &mut body, "обрезано тело страницы Ogg")?;

        if target_serial.is_none() {
            if (flags & 0x02) != 0 && body.starts_with(b"OpusHead") {
                target_serial = Some(serial);
            } else {
                continue;
            }
        }
        if target_serial != Some(serial) {
            continue;
        }

        let mut off = 0usize;
        for &seg in &lacing {
            let len = seg as usize;
            pkt_buf.extend_from_slice(&body[off..off + len]);
            off += len;
            if seg < 255 {
                let pkt = std::mem::take(&mut pkt_buf);
                if head.is_none() {
                    let h = parse_opus_head(&pkt)?;
                    frame_buf.resize(MAX_FRAME_PER_CH * h.channels, 0);
                    pre_skip_rem = h.pre_skip as usize;
                    if h.gain_q78 != 0 {
                        gain = 10f64.powf(h.gain_q78 as f64 / (256.0 * 20.0));
                    }
                    dec = Some(OpusDec::new(NATIVE_RATE, h.channels)?);
                    head = Some(h);
                } else if !saw_tags {
                    if pkt.len() < 8 || &pkt[..8] != b"OpusTags" {
                        return Err("отсутствует заголовок OpusTags".into());
                    }
                    saw_tags = true;
                } else if !pkt.is_empty() {
                    let ch = head.as_ref().unwrap().channels;
                    let n = dec.as_mut().unwrap().decode(&pkt, &mut frame_buf, MAX_FRAME_PER_CH)?;
                    let skip = pre_skip_rem.min(n);
                    pre_skip_rem -= skip;
                    if skip < n {
                        mono.clear();
                        if ch == 1 {
                            for &s in &frame_buf[skip..n] {
                                let scaled = if (gain - 1.0).abs() > 1e-6 {
                                    (f64::from(s) * gain).round().clamp(-32768.0, 32767.0) as i16
                                } else {
                                    s
                                };
                                mono.push(scaled);
                            }
                        } else {
                            for i in skip..n {
                                let mix = (i32::from(frame_buf[2 * i]) + i32::from(frame_buf[2 * i + 1])) / 2;
                                let scaled = if (gain - 1.0).abs() > 1e-6 {
                                    (mix as f64 * gain).round().clamp(-32768.0, 32767.0) as i16
                                } else {
                                    mix as i16
                                };
                                mono.push(scaled);
                            }
                        }
                        if !emitter.push(&mono)? {
                            return Ok(false);
                        }
                    }
                }
            }
        }
        if (flags & 0x04) != 0 {
            break;
        }
    }

    if head.is_none() {
        return Err("OpusHead не найден".into());
    }
    emitter.finish_or("в Opus-потоке нет аудиосэмплов")
}

fn stream_mp3_reader<R: Read, F: FnMut(&[i16]) -> Result<bool, String>>(
    mut r: R,
    emit: F,
) -> Result<bool, String> {
    let mut decoder = Box::new(nanomp3::Decoder::new());
    let mut pcm_f32 = vec![0.0f32; nanomp3::MAX_SAMPLES_PER_FRAME];
    let mut buf: Vec<u8> = Vec::with_capacity(32 * 1024);
    let mut scratch = [0u8; 8192];
    let mut eof = false;
    let mut header_checked = false;
    let mut id3_skip = 0usize;
    let mut emitter = ChunkEmitter::new(emit);
    let mut resampler: Option<MonoResampler> = None;
    let mut mono = Vec::<i16>::with_capacity(nanomp3::MAX_SAMPLES_PER_FRAME);

    loop {
        while !eof && buf.len() < 16 * 1024 {
            match r.read(&mut scratch) {
                Ok(0) => {
                    eof = true;
                    break;
                }
                Ok(n) => {
                    let mut slice = &scratch[..n];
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
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(format!("ошибка чтения MP3: {e}")),
            }
        }
        if buf.is_empty() && eof {
            break;
        }
        let (consumed, res) = decoder.decode(&buf, &mut pcm_f32);
        if consumed == 0 {
            if eof {
                break;
            }
            match r.read(&mut scratch) {
                Ok(0) => eof = true,
                Ok(n) => buf.extend_from_slice(&scratch[..n]),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(format!("ошибка чтения MP3: {e}")),
            }
            continue;
        }
        buf.drain(..consumed);

        let info = match res {
            Ok(info) if info.samples_produced > 0 => info,
            Ok(_) | Err(_) => continue,
        };
        let in_rate = info.sample_rate as usize;
        let ch = info.channels.num() as usize;
        let sample_count = info.samples_produced * ch;
        if !(8_000..=96_000).contains(&in_rate) || sample_count > pcm_f32.len() {
            continue;
        }
        mono.clear();
        if ch == 1 {
            for &s in &pcm_f32[..sample_count] {
                mono.push((f64::from(s) * 32767.0).round().clamp(-32768.0, 32767.0) as i16);
            }
        } else {
            for pair in pcm_f32[..sample_count].chunks_exact(2) {
                let mix = (f64::from(pair[0]) + f64::from(pair[1])) * 0.5;
                mono.push((mix * 32767.0).round().clamp(-32768.0, 32767.0) as i16);
            }
        }
        let need_new = resampler.as_ref().is_none_or(|rs| rs.in_rate != in_rate);
        if need_new {
            if let Some(old) = resampler.take() {
                old.flush(&mut emitter)?;
            }
            resampler = Some(MonoResampler::new(in_rate));
        }
        if !resampler.as_mut().unwrap().push(&mono, &mut emitter)? {
            return Ok(false);
        }
    }

    if let Some(old) = resampler.take() {
        old.flush(&mut emitter)?;
    }
    emitter.finish_or("не удалось декодировать MP3")
}

fn stream_audio_reader<R: Read + Seek, F: FnMut(&[i16]) -> Result<bool, String>>(
    mut r: R,
    emit: F,
) -> Result<(AlarmFormat, bool), String> {
    let mut header = [0u8; 12];
    let n = r.read(&mut header).map_err(|e| format!("ошибка чтения аудио: {e}"))?;
    r.seek(SeekFrom::Start(0)).map_err(|e| format!("ошибка чтения аудио: {e}"))?;
    let fmt = detect_alarm_format(&header[..n]);
    let completed = match fmt {
        AlarmFormat::Wav => stream_wav_reader(r, emit)?,
        AlarmFormat::OggOpus => stream_ogg_opus_reader(r, emit)?,
        AlarmFormat::Mp3 => stream_mp3_reader(r, emit)?,
    };
    Ok((fmt, completed))
}

pub fn has_custom_alarm_sound_for(data: &Path, alarm_id: Option<&str>) -> bool {
    alarm_sound_paths(data, alarm_id)
        .map(|(bin, _)| bin.is_file())
        .unwrap_or(false)
}

#[cfg_attr(not(test), allow(dead_code))]
pub fn has_custom_alarm_sound(data: &Path) -> bool {
    has_custom_alarm_sound_for(data, None)
}

pub fn resolve_alarm_sound_file(data: &Path, alarm_id: Option<&str>) -> Option<PathBuf> {
    if let Some(id) = alarm_id
        && let Ok((bin, _)) = alarm_sound_paths(data, Some(id))
        && bin.is_file()
    {
        return Some(bin);
    }
    let global = data.join(ALARM_SOUND_FILE);
    global.is_file().then_some(global)
}

pub fn alarm_sound_info_for(data: &Path, alarm_id: Option<&str>) -> Value {
    let Ok((bin, meta_path)) = alarm_sound_paths(data, alarm_id) else {
        return json!({"custom": false});
    };
    let Ok(file_meta) = std::fs::metadata(&bin) else {
        return json!({"custom": false});
    };
    if !file_meta.is_file() {
        return json!({"custom": false});
    }
    if let Ok(raw) = std::fs::read(&meta_path)
        && let Ok(meta) = serde_json::from_slice::<AlarmSoundMeta>(&raw)
    {
        return json!({
            "custom": true,
            "name": meta.name,
            "format": meta.format,
            "size_bytes": meta.size_bytes,
        });
    }
    json!({
        "custom": true,
        "name": "Своя мелодия",
        "format": "audio",
        "size_bytes": file_meta.len(),
    })
}

pub fn alarm_sound_info(data: &Path) -> Value {
    alarm_sound_info_for(data, None)
}

pub fn save_alarm_sound_for(
    data: &Path,
    alarm_id: Option<&str>,
    raw_name: &str,
    bytes: &[u8],
) -> Result<Value, String> {
    if bytes.is_empty() {
        return Err("Файл будильника пустой.".into());
    }
    if bytes.len() > ALARM_SOUND_MAX {
        return Err("Размер файла будильника — до 8 МБ.".into());
    }
    let (bin_path, meta_path) = alarm_sound_paths(data, alarm_id)?;
    let name = clean_alarm_name(raw_name);
    let mut probe_samples = 0usize;
    let fmt = match stream_audio_reader(Cursor::new(bytes), |chunk| {
        probe_samples += chunk.len();
        Ok(probe_samples < NATIVE_RATE / 10)
    }) {
        Ok((fmt, _)) if probe_samples > 0 => fmt,
        _ => {
            return Err("Не удалось распознать аудио. Поддерживаются MP3, WAV (PCM) и Ogg Opus.".into());
        }
    };

    let meta = AlarmSoundMeta {
        name,
        format: fmt.as_str().into(),
        size_bytes: bytes.len(),
    };
    let meta_bytes = serde_json::to_vec_pretty(&meta).map_err(|e| e.to_string())?;
    let _guard = ALARM_SOUND_IO.lock().unwrap();
    if alarm_id.is_some()
        && alarm_sounds_other_bytes(&data.join(ALARM_SOUNDS_DIR), &bin_path).saturating_add(bytes.len())
            > ALARM_SOUNDS_TOTAL_MAX
    {
        return Err("Суммарный размер мелодий будильников — до 24 МБ. Удалите лишние треки.".into());
    }
    if let Some(parent) = bin_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    crate::settings::write_atomic(&bin_path, bytes, 0o600).map_err(|e| e.to_string())?;
    if let Err(e) = crate::settings::write_atomic(&meta_path, &meta_bytes, 0o600) {
        let _ = std::fs::remove_file(&bin_path);
        return Err(e.to_string());
    }
    Ok(alarm_sound_info_for(data, alarm_id))
}

pub fn save_alarm_sound(data: &Path, raw_name: &str, bytes: &[u8]) -> Result<Value, String> {
    save_alarm_sound_for(data, None, raw_name, bytes)
}

pub fn delete_alarm_sound_for(data: &Path, alarm_id: Option<&str>) -> Result<(), String> {
    let (bin_path, meta_path) = alarm_sound_paths(data, alarm_id)?;
    let _guard = ALARM_SOUND_IO.lock().unwrap();
    for path in [bin_path, meta_path] {
        if let Err(e) = std::fs::remove_file(path)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            return Err(e.to_string());
        }
    }
    Ok(())
}

pub fn delete_alarm_sound(data: &Path) -> Result<(), String> {
    delete_alarm_sound_for(data, None)
}

pub fn stream_alarm_file<F>(path: &Path, emit: F) -> Result<bool, String>
where
    F: FnMut(&[i16]) -> Result<bool, String>,
{
    let file = std::fs::File::open(path)
        .map_err(|e| format!("не удалось открыть мелодию будильника: {e}"))?;
    let reader = std::io::BufReader::new(file);
    let (_, completed) = stream_audio_reader(reader, emit)?;
    Ok(completed)
}

#[cfg_attr(not(test), allow(dead_code))]
pub fn stream_alarm_sound<F>(data: &Path, emit: F) -> Result<bool, String>
where
    F: FnMut(&[i16]) -> Result<bool, String>,
{
    stream_alarm_file(&data.join(ALARM_SOUND_FILE), emit)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ogg_crc(data: &[u8]) -> u32 {
        let mut crc = 0u32;
        for &b in data {
            crc ^= (b as u32) << 24;
            for _ in 0..8 {
                crc = if (crc & 0x8000_0000) != 0 {
                    (crc << 1) ^ 0x04C1_1DB7
                } else {
                    crc << 1
                };
            }
        }
        crc
    }

    fn push_ogg_page(out: &mut Vec<u8>, flags: u8, granule: i64, serial: u32, seq: u32, packets: &[&[u8]]) {
        let mut lacing = Vec::new();
        let mut body = Vec::new();
        for p in packets {
            let mut rem = p.len();
            while rem >= 255 {
                lacing.push(255u8);
                rem -= 255;
            }
            lacing.push(rem as u8);
            body.extend_from_slice(p);
        }
        let start = out.len();
        out.extend_from_slice(b"OggS");
        out.push(0);
        out.push(flags);
        out.extend_from_slice(&granule.to_le_bytes());
        out.extend_from_slice(&serial.to_le_bytes());
        out.extend_from_slice(&seq.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.push(lacing.len() as u8);
        out.extend_from_slice(&lacing);
        out.extend_from_slice(&body);
        let crc = ogg_crc(&out[start..]);
        out[start + 22..start + 26].copy_from_slice(&crc.to_le_bytes());
    }

    pub(super) fn build_test_ogg_opus(pre_skip: u16, target_samples_48k: usize) -> Vec<u8> {
        let mut err: c_int = 0;
        let enc = unsafe {
            libopus_sys::opus_encoder_create(
                48_000,
                1,
                libopus_sys::OPUS_APPLICATION_AUDIO as c_int,
                &mut err,
            )
        };
        assert_eq!(err, libopus_sys::OPUS_OK as c_int);
        assert!(!enc.is_null());

        let mut head = Vec::with_capacity(19);
        head.extend_from_slice(b"OpusHead");
        head.push(1);
        head.push(1);
        head.extend_from_slice(&pre_skip.to_le_bytes());
        head.extend_from_slice(&48_000u32.to_le_bytes());
        head.extend_from_slice(&0i16.to_le_bytes());
        head.push(0);

        let mut tags = Vec::new();
        tags.extend_from_slice(b"OpusTags");
        tags.extend_from_slice(&6u32.to_le_bytes());
        tags.extend_from_slice(b"jarvis");
        tags.extend_from_slice(&0u32.to_le_bytes());

        let total_in = pre_skip as usize + target_samples_48k;
        let frame_len = 960usize;
        let mut pkt_data = Vec::new();
        let mut out_buf = [0u8; 4000];
        let mut idx = 0usize;
        while idx < total_in + frame_len {
            let mut pcm_frame = [0i16; 960];
            for (j, sample) in pcm_frame.iter_mut().enumerate() {
                let n = idx + j;
                *sample = (12_000.0 * (2.0 * std::f64::consts::PI * 440.0 * n as f64 / 48_000.0).sin()) as i16;
            }
            let nbytes = unsafe {
                libopus_sys::opus_encode(
                    enc,
                    pcm_frame.as_ptr(),
                    frame_len as c_int,
                    out_buf.as_mut_ptr(),
                    out_buf.len() as libopus_sys::opus_int32,
                )
            };
            assert!(nbytes > 0);
            pkt_data.push(out_buf[..nbytes as usize].to_vec());
            idx += frame_len;
        }
        unsafe { libopus_sys::opus_encoder_destroy(enc) };

        let mut ogg = Vec::new();
        let serial = 0x1234_5678u32;
        push_ogg_page(&mut ogg, 0x02, 0, serial, 0, &[&head]);
        push_ogg_page(&mut ogg, 0x00, 0, serial, 1, &[&tags]);
        let slices: Vec<&[u8]> = pkt_data.iter().map(|v| v.as_slice()).collect();
        push_ogg_page(
            &mut ogg,
            0x04,
            (pre_skip as usize + target_samples_48k) as i64,
            serial,
            2,
            &slices,
        );
        ogg
    }

    #[test]
    fn iot_sound_for_classifies_turn_on_and_turn_off() {
        assert_eq!(iot_sound_for("включи свет"), Sound::TurnOn);
        assert_eq!(iot_sound_for("включи свет в туалете"), Sound::TurnOn);
        assert_eq!(iot_sound_for("Включи свет в спальне!"), Sound::TurnOn);
        assert_eq!(iot_sound_for("зажги торшер"), Sound::TurnOn);
        assert_eq!(iot_sound_for("открой шторы"), Sound::TurnOn);
        assert_eq!(iot_sound_for("яркость 50"), Sound::TurnOn);

        assert_eq!(iot_sound_for("выключи свет"), Sound::TurnOff);
        assert_eq!(iot_sound_for("выключи свет в туалете"), Sound::TurnOff);
        assert_eq!(iot_sound_for("Выключи розетку в зале"), Sound::TurnOff);
        assert_eq!(iot_sound_for("погаси на кухне"), Sound::TurnOff);
        assert_eq!(iot_sound_for("отруби компьютер"), Sound::TurnOff);
        assert_eq!(iot_sound_for("закрой шторы"), Sound::TurnOff);
        assert_eq!(iot_sound_for("switch off"), Sound::TurnOff);
    }

    #[test]
    fn decodes_ogg_opus_at_48k_and_24k() {
        let ogg = build_test_ogg_opus(312, 24_000);
        let d48 = decode_ogg_opus(&ogg, 48_000).unwrap();
        assert!(d48.native);
        assert_eq!(d48.rate, 48_000);
        assert_eq!(d48.pcm.len(), 24_000);
        assert!(d48.pcm.iter().map(|v| v.abs()).max().unwrap_or(0) > 1_000);

        let d24 = decode_ogg_opus(&ogg, 24_000).unwrap();
        assert!(d24.native);
        assert_eq!(d24.rate, 24_000);
        assert_eq!(d24.pcm.len(), 12_000);
        assert!(d24.pcm.iter().map(|v| v.abs()).max().unwrap_or(0) > 1_000);
    }

    #[test]
    fn scenario_upload_keeps_compressed_opus_and_can_remove_it() {
        let dir = std::env::temp_dir().join(format!("jarvis-sounds-{}", crate::settings::rand_hex(6)));
        let ogg = build_test_ogg_opus(312, 24_000);
        assert!(save_scenario_sound(&dir, "Bad format", b"wav").is_err());
        let sound = save_scenario_sound(&dir, "Дверь", &ogg).unwrap();
        let id = sound["id"].as_str().unwrap();
        assert_eq!(scenario_sound(&dir, id).unwrap().pcm.len(), 24_000);
        assert_eq!(std::fs::read(dir.join("scenario-sounds").join(format!("{id}.opus"))).unwrap(), ogg);
        assert!(scenario_sounds(&dir).iter().any(|entry| entry == &sound));
        delete_scenario_sound(&dir, id).unwrap();
        assert!(scenario_sound(&dir, id).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn fallback_sounds_work_without_device_files() {
        for kind in [Sound::TurnOn, Sound::TurnOff, Sound::Error, Sound::Volume, Sound::Timer] {
            let s = fallback(kind);
            assert!(!s.native);
            assert_eq!(s.rate, 16_000);
            assert!(!s.pcm.is_empty());
        }
    }

    #[test]
    fn decodes_real_device_opus_if_env_set() {
        let Ok(raw) = std::env::var("JARVIS_TEST_OPUS") else {
            return;
        };
        for path in raw.split([';', '|']).filter(|s| !s.trim().is_empty()) {
            let bytes = std::fs::read(path.trim()).unwrap_or_else(|e| panic!("read {path}: {e}"));
            let d48 = decode_audio(&bytes, 48_000).unwrap_or_else(|e| panic!("decode48 {path}: {e}"));
            let d24 = decode_audio(&bytes, 24_000).unwrap_or_else(|e| panic!("decode24 {path}: {e}"));
            let peak48 = d48.pcm.iter().map(|v| v.abs()).max().unwrap_or(0);
            let peak24 = d24.pcm.iter().map(|v| v.abs()).max().unwrap_or(0);
            assert!(!d48.pcm.is_empty());
            assert_eq!(d48.rate, 48_000);
            assert!(peak48 > 500, "{path} 48k peak too low: {peak48}");
            assert!(!d24.pcm.is_empty());
            assert_eq!(d24.rate, 24_000);
            assert!(peak24 > 500, "{path} 24k peak too low: {peak24}");
            println!(
                "OK {path}: 48k={} samples ({:.3}s, peak={peak48}), 24k={} samples ({:.3}s, peak={peak24})",
                d48.pcm.len(),
                d48.pcm.len() as f64 / 48_000.0,
                d24.pcm.len(),
                d24.pcm.len() as f64 / 24_000.0
            );
        }
    }

    #[test]
    fn embedded_wifi_prompts_decode_and_are_compact() {
        let all = [
            WifiPrompt::NoConn,
            WifiPrompt::ApReady,
            WifiPrompt::Connecting,
            WifiPrompt::Ok,
            WifiPrompt::Fail,
        ];
        let total_bytes: usize = all.iter().map(|p| p.bytes().len()).sum();
        assert!(total_bytes <= 96 * 1024, "Wi-Fi prompts total too big: {total_bytes} bytes");
        for kind in all {
            assert!(kind.bytes().starts_with(b"OggS"), "{kind:?} is not OggS");
            for rate in [48_000usize, 16_000usize] {
                let d = load_wifi_prompt(kind, rate).unwrap_or_else(|e| panic!("decode {kind:?}@{rate}: {e}"));
                assert!(d.native);
                assert_eq!(d.rate, rate);
                let dur = d.pcm.len() as f64 / rate as f64;
                assert!((0.8..=20.0).contains(&dur), "{kind:?}@{rate} unexpected duration: {dur:.2}s");
                let peak = d.pcm.iter().map(|v| v.abs()).max().unwrap_or(0);
                assert!(peak > 500, "{kind:?}@{rate} peak too low: {peak}");
            }
        }
    }

    #[test]
    fn embedded_ip_prompts_decode_and_are_compact() {
        let wifi_all = [
            WifiPrompt::NoConn,
            WifiPrompt::ApReady,
            WifiPrompt::Connecting,
            WifiPrompt::Ok,
            WifiPrompt::Fail,
        ];
        let total_bytes: usize = wifi_all.iter().map(|p| p.bytes().len()).sum::<usize>()
            + IpPrompt::all().iter().map(|p| p.bytes().len()).sum::<usize>();
        assert!(total_bytes <= 128 * 1024, "Wi-Fi + IP prompts total too big: {total_bytes} bytes");
        for kind in IpPrompt::all() {
            assert!(kind.bytes().starts_with(b"OggS"), "{kind:?} is not OggS");
            for rate in [48_000usize, 16_000usize] {
                let d = load_ip_prompt(kind, rate).unwrap_or_else(|e| panic!("decode {kind:?}@{rate}: {e}"));
                assert!(d.native);
                assert_eq!(d.rate, rate);
                let dur = d.pcm.len() as f64 / rate as f64;
                assert!((0.2..=4.0).contains(&dur), "{kind:?}@{rate} unexpected duration: {dur:.2}s");
                let peak = d.pcm.iter().map(|v| v.abs()).max().unwrap_or(0);
                assert!(peak > 500, "{kind:?}@{rate} peak too low: {peak}");
            }
        }
    }

    #[test]
    fn compose_wifi_connected_ip_repeats_address_cleanly() {
        let ok = load_wifi_prompt(WifiPrompt::Ok, NATIVE_RATE).unwrap();
        let intro = load_ip_prompt(IpPrompt::Intro, NATIVE_RATE).unwrap();
        let repeat = load_ip_prompt(IpPrompt::Repeat, NATIVE_RATE).unwrap();
        for addr in [
            std::net::Ipv4Addr::new(192, 168, 2, 72),
            std::net::Ipv4Addr::new(10, 0, 0, 1),
        ] {
            let no_port = compose_wifi_connected_ip(addr, 0, NATIVE_RATE).unwrap();
            let full = compose_wifi_connected_ip(addr, 8080, NATIVE_RATE).unwrap();
            assert!(full.native);
            assert_eq!(full.rate, NATIVE_RATE);
            assert!(full.pcm.len() > ok.pcm.len() + intro.pcm.len() + repeat.pcm.len() + NATIVE_RATE * 5);
            assert!(full.pcm.len() > no_port.pcm.len() + NATIVE_RATE * 2);
            let peak = full.pcm.iter().map(|v| v.abs()).max().unwrap_or(0);
            assert!(peak > 1_000, "{addr} peak too low: {peak}");
        }
    }

    pub(super) fn build_test_wav(channels: u16, sample_rate: u32, frames: usize) -> Vec<u8> {
        let bits_per_sample: u16 = 16;
        let block_align = channels * (bits_per_sample / 8);
        let byte_rate = sample_rate * u32::from(block_align);
        let data_size = (frames * usize::from(block_align)) as u32;
        let mut wav = Vec::with_capacity(44 + data_size as usize);
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data_size).to_le_bytes());
        wav.extend_from_slice(b"WAVE");
        wav.extend_from_slice(b"fmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&channels.to_le_bytes());
        wav.extend_from_slice(&sample_rate.to_le_bytes());
        wav.extend_from_slice(&byte_rate.to_le_bytes());
        wav.extend_from_slice(&block_align.to_le_bytes());
        wav.extend_from_slice(&bits_per_sample.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_size.to_le_bytes());
        for i in 0..frames {
            let s = (10_000.0 * (2.0 * std::f64::consts::PI * 440.0 * i as f64 / f64::from(sample_rate)).sin()) as i16;
            for _ in 0..channels {
                wav.extend_from_slice(&s.to_le_bytes());
            }
        }
        wav
    }

    #[test]
    fn alice_confirmation_is_opt_in_and_rejects_bad_audio() {
        let mut modes: crate::settings::StationModes =
            serde_json::from_str(r#"{"offline_speech":true}"#).unwrap();
        assert!(!modes.alice_confirmations);
        modes.alice_confirmations = true;
        let saved = serde_json::to_string(&modes).unwrap();
        let restored: crate::settings::StationModes = serde_json::from_str(&saved).unwrap();
        assert!(restored.alice_confirmations && restored.offline_speech);

        let file = std::env::temp_dir().join(format!("jarvis-{}.wav", crate::settings::rand_hex(8)));
        assert!(read_confirmation(&file).is_none());
        for data in [vec![0; 128], build_test_wav(1, 48000, 256), build_test_wav(1, 48000, 110000)] {
            std::fs::write(&file, data).unwrap();
            assert!(read_confirmation(&file).is_none());
        }
        let mut wav = build_test_wav(1, 48000, 24000);
        wav[44..46].copy_from_slice(&i16::MIN.to_le_bytes());
        std::fs::write(&file, wav).unwrap();
        let decoded = read_confirmation(&file).unwrap();
        std::fs::remove_file(file).unwrap();
        assert_eq!(decoded.rate, 48000);
        assert_eq!(decoded.pcm.len(), 24000);
        assert_eq!(decoded.pcm[0], -12000);
        if let Some(root) = std::env::var_os("JARVIS_TEST_MIDI_ROOTFS") {
            for path in [ALICE_DONE, ALICE_GOOD] {
                assert!(read_confirmation(&Path::new(&root).join(&path[1..])).is_some());
            }
        }
    }

    #[test]
    fn custom_alarm_sound_validates_streams_and_deletes_wav_and_opus() {
        let dir = std::env::temp_dir().join(format!("jarvis-alarm-sound-{}", crate::settings::rand_hex(6)));
        assert_eq!(alarm_sound_info(&dir)["custom"], false);
        assert!(!has_custom_alarm_sound(&dir));

        assert!(save_alarm_sound(&dir, "bad.mp3", b"not audio at all").is_err());
        assert!(!has_custom_alarm_sound(&dir));

        let too_big = vec![0u8; ALARM_SOUND_MAX + 1];
        assert!(save_alarm_sound(&dir, "huge.wav", &too_big).is_err());
        assert!(!has_custom_alarm_sound(&dir));

        let wav = build_test_wav(2, 22_050, 11_025); // 0.5s stereo 22.05 kHz
        let info = save_alarm_sound(&dir, "C:\\fakepath\\morning.wav", &wav).unwrap();
        assert_eq!(info["custom"], true);
        assert_eq!(info["name"], "morning.wav");
        assert_eq!(info["format"], "wav");
        assert_eq!(info["size_bytes"], wav.len());
        assert!(has_custom_alarm_sound(&dir));

        let mut total_samples = 0usize;
        let completed = stream_alarm_sound(&dir, |chunk| {
            total_samples += chunk.len();
            Ok(true)
        })
        .unwrap();
        assert!(completed);
        assert!((23_000..=25_000).contains(&total_samples), "unexpected resampled WAV length: {total_samples}");

        // Early stop stops cleanly and returns Ok(false)
        let mut early_samples = 0usize;
        let completed_early = stream_alarm_sound(&dir, |chunk| {
            early_samples += chunk.len();
            Ok(false)
        })
        .unwrap();
        assert!(!completed_early);
        assert!(early_samples > 0 && early_samples < total_samples);

        // Replacing with Ogg Opus works seamlessly
        let ogg = build_test_ogg_opus(312, 24_000);
        let ogg_info = save_alarm_sound(&dir, "wake.ogg", &ogg).unwrap();
        assert_eq!(ogg_info["format"], "ogg");
        let mut ogg_samples = 0usize;
        assert!(stream_alarm_sound(&dir, |chunk| {
            ogg_samples += chunk.len();
            Ok(true)
        }).unwrap());
        assert!((24_000..=26_500).contains(&ogg_samples), "unexpected Ogg Opus length: {ogg_samples}");

        delete_alarm_sound(&dir).unwrap();
        assert!(!has_custom_alarm_sound(&dir));
        assert_eq!(alarm_sound_info(&dir)["custom"], false);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn per_alarm_sound_overrides_global_and_falls_back() {
        let dir = std::env::temp_dir().join(format!("jarvis-alarm-per-id-{}", crate::settings::rand_hex(6)));
        let wav_global = build_test_wav(1, 16_000, 3_200);
        let wav_one = build_test_wav(1, 16_000, 4_800);

        assert!(save_alarm_sound_for(&dir, Some("../bad"), "x.wav", &wav_one).is_err());
        assert!(resolve_alarm_sound_file(&dir, Some("a1")).is_none());

        save_alarm_sound(&dir, "global.wav", &wav_global).unwrap();
        assert_eq!(
            resolve_alarm_sound_file(&dir, Some("a1")).unwrap(),
            dir.join(ALARM_SOUND_FILE)
        );
        assert_eq!(alarm_sound_info_for(&dir, Some("a1"))["custom"], false);

        let info = save_alarm_sound_for(&dir, Some("a1"), "rooster.wav", &wav_one).unwrap();
        assert_eq!(info["custom"], true);
        assert_eq!(info["name"], "rooster.wav");
        assert!(has_custom_alarm_sound_for(&dir, Some("a1")));
        assert_eq!(
            resolve_alarm_sound_file(&dir, Some("a1")).unwrap(),
            dir.join(ALARM_SOUNDS_DIR).join("a1.bin")
        );

        delete_alarm_sound_for(&dir, Some("a1")).unwrap();
        assert!(!has_custom_alarm_sound_for(&dir, Some("a1")));
        assert_eq!(
            resolve_alarm_sound_file(&dir, Some("a1")).unwrap(),
            dir.join(ALARM_SOUND_FILE)
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}
