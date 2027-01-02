//! Плагин говорит вслух по расписанию и просит послушать ответ. Общие запреты колонки
//! («Не беспокоить», выключенный микрофон, звонок, будильник) здесь сильнее настроек плагина.
use super::*;
use crate::settings::StationModes;
use serde_json::{Value, json};

/// Тихие часы самого плагина. Если их нет, действует ночной режим колонки.
/// Режим по умолчанию — по времени (`from`/`to`). `"mode": "brightness"` — по яркости
/// дисплея: выше порога в комнате свет или день и говорить можно, на пороге и ниже —
/// ночь, все спят. Без датчика яркости режим не блокирует: узнать темноту неоткуда.
pub(crate) fn too_late(params: &Value, night: bool, now: &jiff::Zoned, brightness: Option<u8>) -> bool {
    let Some(hours) = params.get("quiet_hours").filter(|v| v.is_object()) else {
        return params["respect_night"] != false && night;
    };
    if hours["mode"] == "brightness" {
        let threshold = hours["threshold"]
            .as_f64()
            .filter(|v| v.is_finite())
            .map(|v| v.round().clamp(0.0, 100.0) as u8)
            .unwrap_or(10);
        return brightness.is_some_and(|percent| percent <= threshold);
    }
    let at = |key: &str| hours[key].as_str().unwrap_or_default().to_owned();
    StationModes { dnd: true, from: at("from"), to: at("to"), ..Default::default() }.quiet(now)
}

/// Громкость объявления: плагин просит 1–10, но ночью не громче ночного потолка колонки.
fn volume(params: &Value, night_cap: Option<i64>) -> Option<i64> {
    let asked = params["volume"].as_i64().filter(|v| (1..=10).contains(v))?;
    Some(night_cap.map_or(asked, |cap| asked.min(cap.max(1))))
}

impl Engine {
    /// Почему голосу плагина сейчас не место. Плагин отменить эти запреты не может.
    pub(super) fn plugin_voice_blocked(&self) -> Option<&'static str> {
        if crate::speakervol::is_muted() { return Some("muted"); }
        if self.store.with(|s| s.dnd()) { return Some("do_not_disturb"); }
        (self.timers.is_ringing() || crate::multiroom::house::in_call()
            || self.recording_word.load(Ordering::Acquire) || self.saying.load(Ordering::Acquire)
            || self.alice_interaction.lock().unwrap().active(Instant::now())).then_some("busy")
    }

    /// `dialog.announce`: сказать фразу и вернуть `true`, только если она прозвучала до конца.
    /// Блокирует до конца фразы.
    pub fn announce_by_plugin(&self, params: &Value) -> Result<bool, String> {
        match self.plugin_voice_blocked() {
            Some("busy") => return Err("Колонка занята".into()),
            Some(_) => return Ok(false),
            None if self.talking() => return Err("Колонка занята".into()),
            None => {}
        }
        if too_late(params, self.store.is_night(), &self.store.now(), self.leds.brightness_percent()) { return Ok(false); }
        let cap = self.store.with(|s| s.is_night().then_some(s.night.speaker));
        let _volume = volume(params, cap).and_then(crate::speakervol::announce_vol_begin);
        let owner = params["owner"].as_str().unwrap_or_default();
        self.say_ready_text(
            params["text"].as_str().unwrap_or_default(), Duration::from_secs(30),
            params["profile"].as_str(), SayCache::Reply, None, params["id"].as_str().map(|id| (owner, id)),
        )?;
        Ok(true)
    }

    pub(crate) fn voice_input_profile(&self, plugin: &str) -> Option<String> {
        if !self.host.dialog_listen_allowed(plugin) || self.mic.is_muted()
            || !self.mic.online() || self.plugin_voice_blocked().is_some() {
            return None;
        }
        self.store.with(|s| {
            let p = s.active_profile_ref()?;
            (p.is_classic() && p.effective_stt_engine() == plugin).then(|| p.id.clone())
        })
    }

    pub(crate) fn submit_voice_input(self: &Arc<Self>, plugin: &str, profile: &str, text: String) -> Result<bool, String> {
        if self.talking() || self.voice_input_profile(plugin).as_deref() != Some(profile) {
            return Ok(false);
        }
        self.start_voice_turn(&format!("plugin:{plugin}"), self.listener.phrase(), 1.0, None,
            Some(profile.into()), None, None, Some(text)).map(|_| true).map_err(str::to_owned)
    }

    /// `dialog.listen`: послушать ответ без слова активации. Только с согласия хозяина колонки.
    pub fn listen_by_plugin(self: &Arc<Self>, plugin: &str, profile: Option<&str>) -> Result<bool, String> {
        if !self.host.dialog_listen_allowed(plugin) {
            return Err("Хозяин колонки не разрешил плагину начинать голосовой диалог".into());
        }
        if self.mic.is_muted() || !self.mic.online() || self.talking() || self.plugin_voice_blocked().is_some() {
            return Ok(false);
        }
        let source = format!("plugin:{plugin}");
        let Some(id) = profile else {
            self.trigger(&source, 1.0);
            return Ok(self.talking());
        };
        match self.start_voice_turn(&source, self.listener.phrase(), 1.0, None, Some(id.into()), None, None, None) {
            Ok(()) => Ok(true),
            Err("busy" | "muted") => Ok(false),
            Err(reason) => Err(reason.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(time: &str) -> jiff::Zoned { format!("2026-01-01T{time}:00Z[UTC]").parse().unwrap() }

    #[test]
    fn quiet_hours_of_a_plugin_cross_midnight() {
        let own = json!({"quiet_hours": {"from": "23:00", "to": "08:00"}});
        for (time, quiet) in [("22:59", false), ("23:00", true), ("00:00", true), ("07:59", true), ("08:00", false)] {
            assert_eq!(too_late(&own, false, &at(time), None), quiet, "{time}");
        }
        // Своё расписание заменяет ночной режим, но не «Не беспокоить».
        assert!(!too_late(&own, true, &at("12:00"), None));
        assert!(too_late(&json!({}), true, &at("12:00"), None));
        assert!(!too_late(&json!({"respect_night": false}), true, &at("12:00"), None));
        assert!(!too_late(&json!({}), false, &at("12:00"), None));
        assert!(too_late(&json!({"quiet_hours": null}), true, &at("12:00"), None), "null — то же, что без поля");
    }

    #[test]
    fn quiet_hours_by_brightness_use_the_threshold() {
        let by_light = json!({"quiet_hours": {"mode": "brightness", "threshold": 10}});
        // Выше порога в комнате свет — говорить можно даже ночью по расписанию.
        assert!(!too_late(&by_light, true, &at("02:00"), Some(11)));
        assert!(too_late(&by_light, false, &at("12:00"), Some(10)), "на пороге — тишина");
        assert!(too_late(&by_light, false, &at("12:00"), Some(0)));
        // Без датчика режим не блокирует, а порог по умолчанию — 10%.
        assert!(!too_late(&by_light, false, &at("12:00"), None));
        let bare = json!({"quiet_hours": {"mode": "brightness"}});
        assert!(too_late(&bare, false, &at("12:00"), Some(10)));
        assert!(!too_late(&bare, false, &at("12:00"), Some(11)));
        // Явный режим по времени работает как раньше.
        let by_time = json!({"quiet_hours": {"mode": "time", "from": "23:00", "to": "08:00"}});
        assert!(too_late(&by_time, false, &at("02:00"), Some(100)));
        assert!(!too_late(&by_time, false, &at("12:00"), Some(0)));
        // Float-порог округляется и ограничивается 0..=100, мусор откатывается на 10%.
        let float_th = json!({"quiet_hours": {"mode": "brightness", "threshold": 15.0}});
        assert!(too_late(&float_th, false, &at("12:00"), Some(15)));
        assert!(!too_late(&float_th, false, &at("12:00"), Some(16)));
        let high_th = json!({"quiet_hours": {"mode": "brightness", "threshold": 150.0}});
        assert!(too_late(&high_th, false, &at("12:00"), Some(100)));
        let low_th = json!({"quiet_hours": {"mode": "brightness", "threshold": -5.0}});
        assert!(too_late(&low_th, false, &at("12:00"), Some(0)));
        assert!(!too_late(&low_th, false, &at("12:00"), Some(1)));
        let bad_th = json!({"quiet_hours": {"mode": "brightness", "threshold": "20"}});
        assert!(too_late(&bad_th, false, &at("12:00"), Some(10)));
        assert!(!too_late(&bad_th, false, &at("12:00"), Some(11)));
    }

    #[test]
    fn night_cap_limits_the_volume_a_plugin_asks_for() {
        assert_eq!(volume(&json!({"volume": 8}), None), Some(8));
        assert_eq!(volume(&json!({"volume": 8}), Some(3)), Some(3));
        assert_eq!(volume(&json!({"volume": 2}), Some(3)), Some(2));
        assert_eq!(volume(&json!({"volume": 5}), Some(0)), Some(1));
        for bad in [json!({}), json!({"volume": 0}), json!({"volume": 11}), json!({"volume": "5"})] {
            assert_eq!(volume(&bad, None), None);
        }
    }
}
