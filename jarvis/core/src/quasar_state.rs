//! Локальный пассивный подписчик состояния Quasar (iohub_clients + stereo_pair).
//! Strict Clean-Room: читаются только не-секретные метаданные трека (252.34.8.6.3)
//! и громкость/mute (252.1.11.{3,6}); любые поля учётных записей/токенов (34.19 и т.п.)
//! пропускаются без декодирования и логирования.

use crate::{alice_music::Track, music::Music};
use serde_json::Value;
use std::sync::Arc;
#[cfg(unix)]
use std::{io::Read, net::TcpStream, time::Duration};

fn read_varint(buf: &[u8], i: &mut usize) -> Option<u64> {
    let (mut val, mut shift) = (0u64, 0u32);
    while *i < buf.len() {
        let b = buf[*i];
        *i += 1;
        val |= u64::from(b & 0x7f) << shift;
        if b & 0x80 == 0 {
            return Some(val);
        }
        shift += 7;
        if shift > 63 {
            return None;
        }
    }
    None
}

fn next_field<'a>(buf: &'a [u8], i: &mut usize) -> Option<(u64, u64, &'a [u8], u64)> {
    let tag = read_varint(buf, i)?;
    let field = tag >> 3;
    let wt = tag & 7;
    if field == 0 {
        return None;
    }
    match wt {
        0 => {
            let v = read_varint(buf, i)?;
            Some((field, wt, &[], v))
        }
        1 => {
            if *i + 8 > buf.len() {
                return None;
            }
            *i += 8;
            Some((field, wt, &[], 0))
        }
        2 => {
            let len = usize::try_from(read_varint(buf, i)?).ok()?;
            if *i + len > buf.len() {
                return None;
            }
            let slice = &buf[*i..*i + len];
            *i += len;
            Some((field, wt, slice, 0))
        }
        5 => {
            if *i + 4 > buf.len() {
                return None;
            }
            *i += 4;
            Some((field, wt, &[], 0))
        }
        _ => None,
    }
}

/// Читает порты `(iohub_clients, stereo_pair)` из quasar.cfg (по умолчанию `(9910, 9921)`).
pub fn ports_from_cfg(cfg_json: &str) -> (u16, u16) {
    let Ok(v) = serde_json::from_str::<Value>(cfg_json) else {
        return (9910, 9921);
    };
    let port = |key: &str, default: u16| -> u16 {
        v.get(key)
            .and_then(|s| s.get("port"))
            .and_then(Value::as_u64)
            .and_then(|p| u16::try_from(p).ok())
            .filter(|&p| p > 0)
            .unwrap_or(default)
    };
    (port("iohub_clients", 9910), port("stereo_pair", 9921))
}

fn parse_track_info(buf: &[u8]) -> Option<(String, Track)> {
    let (mut i, mut id, mut title, mut artist, mut cover, mut dur_s, mut dur_ms) =
        (0, String::new(), String::new(), String::new(), String::new(), 0u64, 0u64);
    while i < buf.len() {
        let (f, wt, bytes, val) = next_field(buf, &mut i)?;
        match (f, wt) {
            (1, 2) => id = String::from_utf8_lossy(bytes).into_owned(),
            (12, 0) => dur_s = val,
            (28, 0) => dur_ms = val,
            (9, 2) => {
                let mut j = 0;
                while j < bytes.len() {
                    let (sf, swt, sb, _) = next_field(bytes, &mut j)?;
                    if swt == 2 {
                        match sf {
                            1 => title = String::from_utf8_lossy(sb).into_owned(),
                            2 => artist = String::from_utf8_lossy(sb).into_owned(),
                            3 => cover = String::from_utf8_lossy(sb).into_owned(),
                            _ => {}
                        }
                    }
                }
            }
            _ => {}
        }
    }
    if id.is_empty() || title.is_empty() {
        return None;
    }
    let duration_ms = if dur_ms > 0 { dur_ms } else { dur_s.saturating_mul(1000) };
    Some((id, Track::from_meta(title, artist, cover, duration_ms)))
}

/// Разбор кадра `iohub_clients` (252.34.8.6.3): метаданные текущего трека Алисы.
pub fn parse_iohub_frame(frame: &[u8]) -> Option<(String, Track)> {
    let mut i = 0;
    while i < frame.len() {
        let (f, wt, b252, _) = next_field(frame, &mut i)?;
        if f != 252 || wt != 2 {
            continue;
        }
        let mut j = 0;
        while j < b252.len() {
            let (f2, wt2, b34, _) = next_field(b252, &mut j)?;
            if f2 != 34 || wt2 != 2 {
                continue;
            }
            let mut k = 0;
            while k < b34.len() {
                let (f3, wt3, b8, _) = next_field(b34, &mut k)?;
                if f3 == 19 || f3 != 8 || wt3 != 2 {
                    continue; // поле 19 (auth/account) никогда не разбирается
                }
                let mut m = 0;
                while m < b8.len() {
                    let (f4, wt4, b6, _) = next_field(b8, &mut m)?;
                    if f4 != 6 || wt4 != 2 {
                        continue;
                    }
                    let mut n = 0;
                    while n < b6.len() {
                        let (f5, wt5, b3, _) = next_field(b6, &mut n)?;
                        if f5 == 3 && wt5 == 2
                            && let Some(meta) = parse_track_info(b3)
                        {
                            return Some(meta);
                        }
                    }
                }
            }
        }
    }
    None
}

/// Разбор кадра `stereo_pair` (252.1.11): `(громкость 0..10, muted)`.
pub fn parse_stereo_volume_frame(frame: &[u8]) -> Option<(f64, bool)> {
    let mut i = 0;
    while i < frame.len() {
        let (f, wt, b252, _) = next_field(frame, &mut i)?;
        if f != 252 || wt != 2 {
            continue;
        }
        let mut j = 0;
        while j < b252.len() {
            let (f2, wt2, b1, _) = next_field(b252, &mut j)?;
            if f2 != 1 || wt2 != 2 {
                continue;
            }
            let mut k = 0;
            while k < b1.len() {
                let (f3, wt3, b11, _) = next_field(b1, &mut k)?;
                if f3 == 1 || f3 != 11 || wt3 != 2 {
                    continue; // поле 1 (serial/device_id) пропускаем
                }
                let (mut m, mut muted, mut vol_pct) = (0, false, None);
                while m < b11.len() {
                    let (sf, swt, _, sval) = next_field(b11, &mut m)?;
                    if swt == 0 {
                        match sf {
                            3 => muted = sval != 0,
                            6 if sval <= 100 => vol_pct = Some(sval),
                            _ => {}
                        }
                    }
                }
                if let Some(pct) = vol_pct {
                    return Some((pct as f64 / 10.0, muted));
                }
            }
        }
    }
    None
}

#[cfg(unix)]
fn watch_port(name: &'static str, port: u16, on_frame: impl Fn(&[u8]) + Send + 'static) {
    const MAX_FRAME: usize = 256 << 10;
    std::thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            let addr: std::net::SocketAddr = ([127, 0, 0, 1], port).into();
            loop {
                let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_secs(2)) else {
                    std::thread::sleep(Duration::from_secs(5));
                    continue;
                };
                let _ = stream.set_read_timeout(Some(Duration::from_secs(60)));
                let mut len_buf = [0u8; 4];
                loop {
                    match stream.read_exact(&mut len_buf) {
                        Ok(()) => {}
                        Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {
                            continue;
                        }
                        Err(_) => break,
                    }
                    let len = u32::from_le_bytes(len_buf) as usize;
                    if len == 0 || len > MAX_FRAME {
                        break;
                    }
                    let mut buf = vec![0u8; len];
                    if stream.read_exact(&mut buf).is_err() {
                        break;
                    }
                    on_frame(&buf);
                }
                std::thread::sleep(Duration::from_secs(3));
            }
        })
        .ok();
}

pub fn spawn(music: Arc<Music>) {
    #[cfg(unix)]
    {
        let cfg = std::fs::read_to_string("/system/vendor/quasar/quasar.cfg").unwrap_or_default();
        let (iohub_port, stereo_port) = ports_from_cfg(&cfg);
        watch_port("quasar-iohub", iohub_port, move |frame| {
            if let Some((id, track)) = parse_iohub_frame(frame) {
                music.alice.lock().unwrap().apply_iohub_meta(&id, track);
                music.panel_changed();
            }
        });
        watch_port("quasar-vol", stereo_port, |frame| {
            if let Some((lvl, _muted)) = parse_stereo_volume_frame(frame) {
                crate::speakervol::update_live_volume(lvl);
            }
        });
    }
    #[cfg(not(unix))]
    let _ = music;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn varint(mut v: u64, b: &mut Vec<u8>) {
        while v >= 0x80 {
            b.push(v as u8 | 0x80);
            v >>= 7;
        }
        b.push(v as u8);
    }

    fn pb_int(field: u64, v: u64, b: &mut Vec<u8>) {
        varint(field << 3, b);
        varint(v, b);
    }

    fn pb_bytes(field: u64, v: &[u8], b: &mut Vec<u8>) {
        varint((field << 3) | 2, b);
        varint(v.len() as u64, b);
        b.extend_from_slice(v);
    }

    #[test]
    fn parses_quasar_cfg_ports_with_fallback() {
        let cfg = r#"{"iohub_clients":{"port":19910},"stereo_pair":{"port":19921}}"#;
        assert_eq!(ports_from_cfg(cfg), (19910, 19921));
        assert_eq!(ports_from_cfg("{broken"), (9910, 9921));
    }

    #[test]
    fn parses_iohub_track_meta_and_skips_auth_field() {
        let mut meta = vec![];
        pb_bytes(1, b"Sample Artist", &mut meta);
        // keep 1=title, 2=artist, 3=cover
        meta.clear();
        pb_bytes(1, b"Test Track", &mut meta);
        pb_bytes(2, b"Sample Artist", &mut meta);
        pb_bytes(3, b"example.invalid/cover/%%", &mut meta);

        let mut track_info = vec![];
        pb_bytes(1, b"123456", &mut track_info);
        pb_bytes(9, &meta, &mut track_info);
        pb_int(12, 83, &mut track_info);
        pb_int(28, 83_854, &mut track_info);

        let mut f6 = vec![];
        pb_bytes(3, &track_info, &mut f6);
        let mut f8 = vec![];
        pb_bytes(6, &f6, &mut f8);
        let mut f34 = vec![];
        pb_bytes(8, &f8, &mut f34);
        pb_bytes(19, b"dummy_ignored_payload", &mut f34);

        let mut f252 = vec![];
        pb_bytes(34, &f34, &mut f252);
        let mut frame = vec![];
        pb_bytes(252, &f252, &mut frame);

        let (id, track) = parse_iohub_frame(&frame).unwrap();
        assert_eq!(id, "123456");

        let mut alice = crate::alice_music::AliceMusic::default();
        alice.main_log(r#"event=track_start, payload={"id":"123456"}"#);
        assert!(!alice.has_track("123456"));
        alice.apply_iohub_meta(&id, track);
        assert!(alice.has_track("123456"));
        let snap = alice.snapshot();
        assert_eq!(snap["track"]["Title"], "Test Track");
        assert_eq!(snap["track"]["Author"], "Sample Artist");
        assert_eq!(snap["dur"], 83.854);
    }

    #[test]
    fn parses_stereo_pair_volume_and_mute() {
        let mut f11 = vec![];
        pb_int(3, 0, &mut f11);
        pb_int(6, 80, &mut f11);
        let mut f1 = vec![];
        pb_bytes(1, b"ANON_SERIAL", &mut f1);
        pb_bytes(11, &f11, &mut f1);
        let mut f252 = vec![];
        pb_bytes(1, &f1, &mut f252);
        let mut frame = vec![];
        pb_bytes(252, &f252, &mut frame);

        assert_eq!(parse_stereo_volume_frame(&frame), Some((8.0, false)));
    }
}
