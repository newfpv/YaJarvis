//! Playback state reported by the station's own music player.
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Track {
    #[serde(default)]
    title: String,
    #[serde(default)]
    duration_ms: u64,
    #[serde(default)]
    cover_uri: String,
    #[serde(default)]
    artists: Vec<Name>,
    #[serde(default)]
    albums: Vec<Album>,
}

impl Track {
    pub fn from_meta(title: String, artist: String, cover_uri: String, duration_ms: u64) -> Self {
        Self {
            title,
            duration_ms,
            cover_uri,
            artists: if artist.is_empty() { vec![] } else { vec![Name { name: artist }] },
            albums: vec![],
        }
    }
}

#[derive(Deserialize)]
struct Name {
    name: String,
}

#[derive(Deserialize)]
struct Album {
    title: String,
}

#[derive(Clone, Copy)]
enum Playback {
    Playing(Instant),
    Paused(Instant),
}

#[derive(Default)]
pub struct AliceMusic {
    id: String,
    radio: bool,
    track: Track,
    pos: f64,
    playback: Option<Playback>,
}

fn track_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 48
        && id
            .split(':')
            .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
}

impl AliceMusic {
    pub fn main_log(&mut self, line: &str) -> (bool, Option<String>) {
        #[derive(Deserialize)]
        struct Event {
            id: String,
            #[serde(default, rename = "analyticsContextName")]
            context: Option<String>,
            #[serde(default)]
            reason: String,
        }
        let Some((event, payload)) = line
            .rsplit_once("event=")
            .and_then(|(_, part)| part.split_once(", payload="))
        else {
            return (false, None);
        };
        if !matches!(event, "track_start" | "track_finished") {
            return (false, None);
        }
        let Ok(ev) = serde_json::from_str::<Event>(payload.trim()) else {
            return (false, None);
        };
        // Radio uses station slugs, not Yandex Music track IDs.
        let radio = ev.context.as_deref() == Some("radio");
        if radio {
            if ev.id.is_empty() || ev.id.len() > 128
                || !ev.id.bytes().all(|c| c.is_ascii_alphanumeric() || b"_-.".contains(&c))
            {
                return (false, None);
            }
        } else if !track_id(&ev.id) {
            return (false, None);
        }
        let now = Instant::now();
        if event == "track_finished" {
            if ev.id == self.id && radio == self.radio {
                if radio { log::info!("Алиса: радио остановлено"); }
                if ev.reason == "cancel" {
                    self.pause();
                } else {
                    self.playback = None;
                    self.pos = 0.0;
                }
            }
            return (false, None);
        }
        let changed = self.id != ev.id || radio != self.radio;
        let started = changed || !self.playing();
        if changed {
            self.id = ev.id;
            self.radio = radio;
            self.track = Track::default();
            if radio {
                self.track.title = format!("Радио · {}", self.id.replace('_', " "));
            }
            self.pos = 0.0;
        } else if matches!(self.playback, Some(Playback::Paused(at)) if at.elapsed() >= Duration::from_secs(7200))
        {
            self.pos = 0.0;
        }
        if started {
            self.playback = Some(Playback::Playing(now));
        }
        if started && radio { log::info!("Алиса: включено радио"); }
        (started, (changed && !radio).then(|| self.id.clone()))
    }

    pub fn media_log(&mut self, line: &str) -> bool {
        let Some((_, stream)) = line.split_once("[audio stream=") else {
            return false;
        };
        let id = stream
            .split(|c: char| {
                if self.radio { c.is_ascii_whitespace() || c == ']' }
                else { !(c.is_ascii_digit() || c == ':') }
            })
            .next()
            .unwrap_or("");
        if id.is_empty() || id != self.id || self.playback.is_none() {
            return false;
        }
        if let Some((_, pos)) = stream.split_once("] pause (position ") {
            if let Some(ms) = pos
                .split(|c: char| !c.is_ascii_digit())
                .next()
                .and_then(|n| n.parse::<u64>().ok())
            {
                self.pause();
                self.pos = ms as f64 / 1000.0;
            }
        } else if let Some((_, status)) = line.split_once("Notification: ") {
            match status.split(|c: char| !c.is_ascii_alphabetic()).next() {
                Some("Paused") => self.pause(),
                Some("Start" | "Resumed" | "Playing") if !self.playing() => {
                    self.playback = Some(Playback::Playing(Instant::now()));
                    return true;
                }
                _ => {}
            }
        }
        false
    }

    /// О паузе журнал сообщает не один раз: временем паузы остаётся первое сообщение.
    fn pause(&mut self) {
        if matches!(self.playback, Some(Playback::Paused(_))) {
            return;
        }
        self.pos = self.position();
        self.playback = Some(Playback::Paused(Instant::now()));
    }

    fn played(&self) -> f64 {
        if let Some(Playback::Playing(at)) = self.playback {
            self.pos + at.elapsed().as_secs_f64()
        } else {
            self.pos
        }
    }

    fn duration(&self) -> f64 {
        self.track.duration_ms as f64 / 1000.0
    }

    fn position(&self) -> f64 {
        let (pos, dur) = (self.played(), self.duration());
        if dur > 0.0 { pos.min(dur) } else { pos }
    }

    pub fn radio_playing(&self) -> bool {
        self.radio && self.playing()
    }

    pub fn playing(&self) -> bool {
        matches!(self.playback, Some(Playback::Playing(_)))
    }

    pub fn paused_since(&self) -> Option<Instant> {
        match self.playback {
            Some(Playback::Paused(at)) if at.elapsed() < Duration::from_secs(1800) => Some(at),
            _ => None,
        }
    }

    pub fn active(&self) -> bool {
        self.playing() || self.paused_since().is_some()
    }

    pub fn title(&self) -> &str {
        &self.track.title
    }

    /// Время трека для часов. None — конец трека давно прошёл, а строки об остановке в журнале не было.
    pub(crate) fn progress(&self) -> Option<(f64, f64)> {
        const MISSED_END: f64 = 20.0;
        let dur = self.duration();
        (dur <= 0.0 || self.played() <= dur + MISSED_END).then(|| (self.position(), dur))
    }

    pub(crate) fn cover(&self) -> String {
        let cover = self.track.cover_uri.trim_start_matches("https://");
        if cover.is_empty() {
            String::new()
        } else {
            format!("https://{}", cover.replace("%%", "400x400"))
        }
    }

    pub(crate) fn panel_track(&self) -> (&str, &str, String, f64, f64) {
        let title = if self.track.title.is_empty() { "Яндекс Музыка" } else { &self.track.title };
        let author = self.track.artists.iter().map(|a| a.name.as_str()).collect::<Vec<_>>().join(", ");
        (&self.id, title, author, self.position(), self.duration())
    }

    pub fn snapshot(&self) -> Value {
        let cover = self.cover();
        let title = if self.track.title.is_empty() {
            "Яндекс Музыка"
        } else {
            &self.track.title
        };
        let link = if self.radio {
            String::new()
        } else {
            format!("https://music.yandex.ru/track/{}",self.id.split(':').next().unwrap_or(""))
        };
        json!({"source":"yandex", "playing":self.playing(), "paused":!self.playing(),
            "track":{"ID":self.id,"Title":title,"Author":self.track.artists.iter().map(|a| a.name.as_str()).collect::<Vec<_>>().join(", ")},
            "pos":self.position(), "dur":self.duration(), "cover":cover,
            "album":self.track.albums.first().map(|a| a.title.as_str()).unwrap_or(""),
            "link":link})
    }

    pub fn description(&self) -> String {
        let action = if self.playing() {
            "Играет"
        } else {
            "На паузе"
        };
        if self.track.title.is_empty() {
            format!("{action} Яндекс Музыка.")
        } else {
            let artists = self.track.artists.iter().map(|a| a.name.as_str()).collect::<Vec<_>>().join(", ");
            let album = self.track.albums.first().map(|a| a.title.as_str()).unwrap_or("");
            crate::music::with_artist(&format!("{action} «{}»", self.track.title), &artists, album)
        }
    }

    pub fn command(&self, op: &str, args: &Value) -> Result<String, String> {
        let cmd = match op {
            "pause" => "пауза",
            "resume" => "продолжи",
            "next" => "следующий трек",
            "related" => "включи похожее",
            "prev" => "предыдущий трек",
            "stop" => "стоп",
            "like" if args["liked"].as_bool() == Some(false) => "убери лайк",
            "like" => "поставь лайк",
            "dislike" => "поставь дизлайк",
            "dont_recommend" if args["kind"].as_str() == Some("artist") => "не рекомендуй этого исполнителя",
            "dont_recommend" => "не рекомендуй этот трек",
            "seek" => {
                let delta = args["delta"]
                    .as_f64()
                    .filter(|x| x.is_finite())
                    .ok_or("Неверная позиция")?;
                let relative = if args["abs"].as_bool() == Some(true) {
                    delta - self.position()
                } else {
                    delta
                };
                let seconds = relative.round() as i64;
                if seconds == 0 {
                    return Ok(String::new());
                }
                let direction = if seconds < 0 {
                    "назад"
                } else {
                    "вперёд"
                };
                return Ok(format!(
                    "перемотай {direction} на {} секунд",
                    seconds.unsigned_abs()
                ));
            }
            _ => return Err("Эта команда не поддерживается Яндекс Музыкой".into()),
        };
        Ok(cmd.into())
    }

    pub fn set_track(&mut self, id: &str, track: Track) {
        if !self.radio && self.id == id {
            self.track = track;
        }
    }

    pub fn has_track(&self, id: &str) -> bool {
        self.id == id && !self.track.title.is_empty()
    }

    pub fn apply_iohub_meta(&mut self, id: &str, meta: Track) {
        if self.radio || !track_id(id) || meta.title.is_empty() {
            return;
        }
        if self.id.is_empty() {
            self.id = id.to_string();
        }
        if self.id != id {
            return;
        }
        if self.track.title.is_empty() {
            self.track.title = meta.title;
        }
        if self.track.artists.is_empty() && !meta.artists.is_empty() {
            self.track.artists = meta.artists;
        }
        if self.track.cover_uri.is_empty() && !meta.cover_uri.is_empty() {
            self.track.cover_uri = meta.cover_uri;
        }
        if self.track.duration_ms == 0 && meta.duration_ms > 0 {
            self.track.duration_ms = meta.duration_ms;
        }
    }
}

pub async fn lookup(id: &str) -> Option<Track> {
    #[derive(Deserialize)]
    struct Response {
        result: Vec<Track>,
    }
    if !track_id(id) {
        return None;
    }
    let mut response = crate::net::direct()
        .get(format!("https://api.music.yandex.net/tracks/{id}"))
        .timeout(Duration::from_secs(8))
        .send()
        .await
        .ok()?
        .error_for_status()
        .ok()?;
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if bytes.len() + chunk.len() > 1 << 20 {
            return None;
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice::<Response>(&bytes)
        .ok()?
        .result
        .into_iter()
        .next()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn radio_streams_follow_alice_without_music_lookup() {
        let mut music = AliceMusic::default();
        let start = r#"event=track_start, payload={"analyticsContextName":"radio","id":"new_radio"}"#;
        assert_eq!(music.main_log(start), (true, None));
        assert!(music.radio_playing());
        assert!(music.description().contains("new radio"));
        assert_eq!(music.snapshot()["link"], "");
        music.media_log("[audio stream=new_radio mark=abc live] Notification: Paused");
        assert!(!music.playing());
        assert!(music.media_log("[audio stream=new_radio live] Notification: Resumed"));
        music.main_log(r#"event=track_finished, payload={"id":"other","analyticsContextName":"radio"}"#);
        assert!(music.playing());
        music.main_log(r#"event=track_finished, payload={"id":"new_radio","analyticsContextName":"radio","reason":"cancel"}"#);
        assert!(!music.playing());
        assert_eq!(music.main_log(r#"event=track_start, payload={"id":"unknown"}"#), (false, None));
        assert_eq!(music.main_log(r#"event=track_start, payload={"id":"42"}"#), (true, Some("42".into())));
        assert!(!music.radio_playing());
    }

    #[test]
    fn now_playing_names_the_artist() {
        let track = |title: &str, artist: &str| Track::from_meta(title.into(), artist.into(), String::new(), 0);
        let mut alice = AliceMusic { track: track("Кукла", "Кино"), ..Default::default() };
        assert_eq!(alice.description(), "На паузе «Кукла», исполнитель Кино.");
        alice.track.albums = vec![Album { title: "Звезда по имени Солнце".into() }];
        assert_eq!(alice.description(), "На паузе «Кукла», исполнитель Кино, альбом «Звезда по имени Солнце».");
        alice.track = track("Шум дождя", "");
        assert_eq!(alice.description(), "На паузе «Шум дождя».");
    }

    #[test]
    fn track_time_disappears_when_the_end_of_the_track_was_missed() {
        let mut music = AliceMusic::default();
        music.main_log(r#"[maind] event=track_start, payload={"id":"42"}"#);
        music.track.duration_ms = 23_000;
        let mut played = |secs| {
            music.playback = Some(Playback::Playing(Instant::now().checked_sub(Duration::from_secs(secs)).unwrap()));
            music.progress()
        };
        assert!(played(20).is_some());
        assert_eq!(played(30).unwrap().0, 23.0);
        // Строки об остановке не было: 0:23 не висит на часах вечно.
        assert_eq!(played(44), None);
    }

    #[test]
    fn like_goes_to_alice_as_voice_command() {
        let music = AliceMusic::default();
        assert_eq!(music.command("like", &serde_json::json!({"liked": true})).unwrap(), "поставь лайк");
        assert_eq!(music.command("like", &serde_json::json!({"liked": false})).unwrap(), "убери лайк");
        assert_eq!(music.command("dislike", &Value::Null).unwrap(), "поставь дизлайк");
        assert_eq!(
            music.command("dont_recommend", &json!({"kind": "artist"})).unwrap(),
            "не рекомендуй этого исполнителя"
        );
        assert_eq!(
            music.command("dont_recommend", &json!({"kind": "track"})).unwrap(),
            "не рекомендуй этот трек"
        );
    }

    #[test]
    fn station_logs_preserve_pause_position_and_ignore_unrelated_streams() {
        let mut music = AliceMusic::default();
        assert_eq!(
            music.main_log(r#"[maind] event=track_start, payload={"id":"42"}"#),
            (true, Some("42".into()))
        );
        assert!(music.playing());
        music.media_log("[audio stream=41] pause (position 6000)");
        assert!(music.playing());
        music.media_log("[audio stream=42] pause (position 12000)");
        assert!(music.active());
        assert_eq!(music.snapshot()["pos"], 12.0);
        assert_eq!(
            music
                .command("seek", &json!({"delta":15,"abs":true}))
                .unwrap(),
            "перемотай вперёд на 3 секунд"
        );
        assert_eq!(
            music.main_log(r#"event=track_start, payload={"id":"42"}"#),
            (true, None)
        );
        assert!(music.position() >= 12.0);
        music.main_log(r#"event=track_finished, payload={"id":"42","reason":"eof"}"#);
        assert!(!music.active());
    }
}
