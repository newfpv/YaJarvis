//! Настройки — один JSON на колонке (/data/opt/jarvisd/settings.json, права 0600).
//! Формат тот же, что у Go-версии: файл читается и пишется обеими в обе стороны.
//! Поля, которые ядро ещё не знает (их ведут модули), не теряются: лежат в `extra`.
//! Пишем атомарно: во временный файл, потом rename — выключение питания не оставит полфайла.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
    sync::{
        Arc, RwLock,
        atomic::{AtomicBool, AtomicI64, Ordering},
    },
};

pub const MAX_TRAIN_LIMIT_MB: i64 = 100;

/// Go пишет пустой список как null: читаем его как пустой.
pub fn nd<'de, D: serde::Deserializer<'de>, T: Default + Deserialize<'de>>(d: D) -> Result<T, D::Error> {
    Option::<T>::deserialize(d).map(Option::unwrap_or_default)
}

fn is_false(b: &bool) -> bool {
    !*b
}

fn default_true() -> bool {
    true
}

fn default_bt_mode() -> String {
    "sink".into()
}

fn default_bt_codec_quality() -> String {
    "auto".into()
}

fn default_widget_size() -> String {
    "md".into()
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PanelThemeSettings {
    pub active: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub overrides: BTreeMap<String, String>,
    #[serde(default)]
    pub revision: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HomeWidgetPlacement {
    pub id: String,
    pub kind: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub plugin_id: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_widget_size")]
    pub size: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub height: String,
    #[serde(default, skip_serializing_if = "is_zero_u8")]
    pub col: u8,
    #[serde(default, skip_serializing_if = "is_zero_u8")]
    pub row: u8,
    #[serde(default, skip_serializing_if = "is_zero_u8")]
    pub w: u8,
    #[serde(default, skip_serializing_if = "is_zero_u8")]
    pub h: u8,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub config: Value,
}

fn is_zero_u8(v: &u8) -> bool {
    *v == 0
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HomeLayoutSettings {
    #[serde(default)]
    pub columns: u8,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub widgets: Vec<HomeWidgetPlacement>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mobile_widgets: Vec<HomeWidgetPlacement>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PanelSettings {
    pub theme: PanelThemeSettings,
    pub home: HomeLayoutSettings,
    pub icons: PanelIconSettings,
    /// Шрифт: название из Google Fonts, `file:<id>` своего, `standard`; пусто — как в теме.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub font: String,
    pub menu: PanelMenuSettings,
}

/// Выбор иконок панели: номер набора, `standard` — стандартные, пусто — как в теме.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PanelIconSettings {
    pub active: String,
    pub revision: u64,
}

/// Порядок меню настроек. Пусто — стандартный; новые пункты панель сама ставит в их раздел.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PanelMenuSettings {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<MenuGroup>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub hidden: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MenuGroup {
    pub key: String,
    pub title: String,
    pub items: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BtSavedDevice {
    pub mac: String,
    pub name: String,
    #[serde(default = "default_true")]
    pub auto_connect: bool,
}

pub const LED_STYLES: &[&str] = &["builtin", "system", "native"];

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct LikedVoice {
    pub id: String,
    pub name: String,
    pub note: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MusicLedMode {
    CoverOne,
    Gradient,
    #[default]
    CoverTwo,
    CoverThree,
    Custom,
    Rgb,
    /// Анимации спектра штатной Алисы (пресет — `LedSettings::alice_preset`).
    Alice,
}

/// Пресет кольца «Как у Алисы» (`spectrogramAnimation` из прошивки).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AliceSpectrum {
    #[default]
    Ball,
    Disco,
    Polar,
    Blink,
}

impl MusicLedMode {
    pub fn cover_count(self) -> Option<usize> {
        match self {
            Self::CoverOne | Self::Gradient => Some(1),
            Self::CoverTwo => Some(2),
            Self::CoverThree => Some(3),
            Self::Custom | Self::Rgb | Self::Alice => None,
        }
    }
}

fn default_music_color() -> String { "#8d5cff".into() }

fn default_music_brightness() -> i64 { 100 }

fn default_music_sensitivity() -> i64 { 100 }

/// Что показывает дисплей часов во время воспроизведения музыки.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MusicDisplayStyle {
    /// Столбики снизу вверх с падающими пиками («от центра» убран — читается как столбики).
    #[default]
    #[serde(alias = "mirror")]
    Bars,
    // Отдельные значения: старый дефолт Bars на Станции 3 оставляет часы.
    OrionSpectrum,
    OrionColumns,
    OrionMirror,
    OrionPulse,
    OrionWave,
    /// Бегущая строка из названия текущего трека.
    Title,
    /// Глаза или человечек реагируют на ритм музыки.
    Eyes,
    /// Прошло от начала трека (`ММ:СС`, от часа — `Ч:ММ`).
    #[serde(alias = "total_elapsed")]
    Elapsed,
    /// Осталось до конца трека (`ММ:СС`, от часа — `Ч:ММ`).
    #[serde(alias = "total_remaining")]
    Remaining,
    /// Выключен — дисплей показывает часы.
    Off,
}

impl MusicDisplayStyle {
    pub fn supported_on(self, model: &str) -> bool {
        !self.orion_eq() || model == "station3"
    }

    pub fn orion_eq(self) -> bool {
        matches!(self, Self::OrionSpectrum | Self::OrionColumns | Self::OrionMirror | Self::OrionPulse | Self::OrionWave)
    }

}
/// Калибровка автояркости по окружению именно этой колонки: сырое показание
/// датчика в самой тёмной обстановке соответствует 1 %, в самой светлой — 100 %.
/// Точки можно сохранять по одной; шкала включается, когда заданы обе.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BrightnessCalibration {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dark: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bright: Option<f64>,
}

impl BrightnessCalibration {
    pub fn is_empty(&self) -> bool {
        self.dark.is_none() && self.bright.is_none()
    }

    /// Отдельная точка допустима как промежуточное состояние мастера калибровки.
    /// Пара должна давать широкий диапазон: иначе шум датчика превратится
    /// в скачки яркости, а светлая точка почти не отличится от тёмной.
    pub fn valid(self) -> bool {
        let point = |v: Option<f64>| v.is_none_or(|v| v.is_finite() && v >= 0.0);
        point(self.dark) && point(self.bright) && match (self.dark, self.bright) {
            (Some(dark), Some(bright)) => bright >= dark * 4.0 + 0.5,
            _ => true,
        }
    }

    pub fn complete(self) -> Option<(f64, f64)> {
        match (self.dark, self.bright) {
            (Some(dark), Some(bright)) if self.valid() => Some((dark, bright)),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct LedSettings {
    pub enabled: bool,
    pub brightness: i64,
    pub listening: String,
    pub thinking: String,
    pub speaking: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub style: String,
    #[serde(default = "default_true")]
    pub music: bool,
    pub music_mode: MusicLedMode,
    #[serde(default = "default_music_color")]
    pub music_color: String,
    /// Яркость подсветки музыки 5..100, отдельно от яркости ассистента.
    #[serde(default = "default_music_brightness")]
    pub music_brightness: i64,
    /// Чувствительность подсветки музыки 10..100: ниже — спокойнее, вспышки только на сильных ударах.
    #[serde(default = "default_music_sensitivity")]
    pub music_sensitivity: i64,
    /// Плавность подсветки музыки 0..100: выше — мягче нарастание и дольше затухание.
    #[serde(default)]
    pub music_smoothness: i64,
    pub music_display: MusicDisplayStyle,
    #[serde(default)]
    pub alice_preset: AliceSpectrum,
    /// Глазки на дисплее Миди, пока Джарвис слушает, думает и говорит.
    #[serde(default = "default_true")]
    pub eyes: bool,
    /// Какие глаза: "small" — маленький человечек с ручками, "big" — большие глаза в крайних цифрах,
    /// "wave" — волна из тирешек вместо глаз, как в 0.10.39.
    #[serde(default = "default_eye_style")]
    pub eye_style: String,
    /// Мини 2: во время разговора и для настроений на часах свои глазки Джарвиса (вид — `eye_style`)
    /// вместо анимаций Алисы из прошивки. По умолчанию выключено: как было до этой настройки.
    pub mini2_eyes: bool,
    /// Джарвис может показывать настроение подсветкой (злой, добрый, похуист…).
    #[serde(default = "default_true")]
    pub moods: bool,
    /// Яркость часов и кольца по освещённости комнаты (датчик света Миди).
    #[serde(default = "default_true")]
    pub auto_brightness: bool,
    /// Двухточечная калибровка автояркости; пустая — стандартная шкала 0–150 лк.
    #[serde(default, skip_serializing_if = "BrightnessCalibration::is_empty")]
    pub brightness_calibration: BrightnessCalibration,
    /// Пока работает Алиса, кольцо под её музыку, громкость и смену трека рисует она сама,
    /// а Джарвис показывает свой разговор и сигналы, на Миди ещё часы и эквалайзер. Иначе оба рисуют поверх друг друга.
    #[serde(default = "default_true")]
    pub alice_animations: bool,
}

impl LedSettings {
    pub fn effective_style(&self) -> &str {
        if LED_STYLES.contains(&self.style.as_str()) {
            &self.style
        } else {
            "builtin"
        }
    }
}

pub fn default_led() -> LedSettings {
    LedSettings {
        enabled: true,
        brightness: 45,
        listening: "#ffffff".into(),
        thinking: "#00b4ff".into(),
        speaking: "#5a2dff".into(),
        style: String::new(),
        music: true,
        music_mode: MusicLedMode::default(),
        music_color: default_music_color(),
        music_brightness: default_music_brightness(),
        music_sensitivity: default_music_sensitivity(),
        music_smoothness: 0,
        music_display: MusicDisplayStyle::default(),
        alice_preset: AliceSpectrum::default(),
        eyes: true,
        eye_style: default_eye_style(),
        mini2_eyes: false,
        moods: true,
        auto_brightness: true,
        brightness_calibration: BrightnessCalibration::default(),
        alice_animations: true,
    }
}

pub const EYE_STYLES: [&str; 3] = ["small", "big", "wave"];

pub fn default_eye_style() -> String {
    "small".into()
}

/// Ночной режим: по расписанию голос тише, кольцо тусклее, музыка не громче.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct StationModes {
    pub clock: bool,
    pub brightness: u8,
    pub dnd: bool,
    pub from: String,
    pub to: String,
    pub clock_in_dnd: bool,
    pub lock_buttons: bool,
    pub offline_speech: bool,
    pub alice_confirmations: bool,
}

impl Default for StationModes {
    fn default() -> Self {
        Self { clock:true, brightness:60, dnd:false, from:"23:00".into(),
            to:"08:00".into(), clock_in_dnd:true, lock_buttons:false, offline_speech:false, alice_confirmations:false }
    }
}

impl StationModes {
    pub fn quiet(&self, now: &jiff::Zoned) -> bool {
        if !self.dnd { return false; }
        let (Some(a),Some(b)) = (hhmm(&self.from),hhmm(&self.to)) else { return false; };
        let mins = i64::from(now.hour())*60 + i64::from(now.minute());
        if a < b { (a..b).contains(&mins) } else { mins >= a || mins < b }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct NightSettings {
    pub enabled: bool,
    pub from: String,
    pub to: String,
    pub voice: i64,
    pub bright: i64,
    pub speaker: i64,
}

impl Default for NightSettings {
    fn default() -> Self {
        NightSettings { enabled: false, from: "23:00".into(), to: "08:00".into(), voice: 20, bright: 10, speaker: 3 }
    }
}

impl NightSettings {
    /// Пустые поля — значениями по умолчанию.
    pub fn fill(&mut self) {
        let d = NightSettings::default();
        if hhmm(&self.from).is_none() {
            self.from = d.from;
        }
        if hhmm(&self.to).is_none() {
            self.to = d.to;
        }
        self.voice = self.voice.clamp(5, 100);
        self.bright = self.bright.clamp(0, 100);
        self.speaker = self.speaker.clamp(1, 10);
    }
}

/// Тонкая настройка звука (0.11.10+), см. `tone.rs`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SoundSettings {
    /// Девять полос эквалайзера, дБ. Пусто — ещё не меняли: звучат прежние три ползунка (`music_eq`).
    pub bands: Option<[i64; 9]>,
    /// Свои пресеты эквалайзера.
    pub presets: Vec<SoundPreset>,
    /// Тембр голоса ассистента: низ, середина, верх, дБ.
    pub voice: [i64; 3],
    /// Ровная громкость: пусто, `tracks` или `close`.
    pub level: String,
    /// Добавлять бас на тихой громкости.
    pub quiet_bass: bool,
    /// Насколько убирать бас в ночном режиме, дБ.
    pub night_bass: i64,
    /// Обрабатывать и звук для Bluetooth-колонки.
    pub bluetooth: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SoundPreset {
    pub name: String,
    pub bands: [i64; 9],
}

impl Default for SoundSettings {
    fn default() -> Self {
        Self { bands: None, presets: vec![], voice: [0; 3], level: String::new(), quiet_bass: false, night_bass: 0, bluetooth: true }
    }
}

impl SoundSettings {
    pub const MAX_PRESETS: usize = 12;

    pub fn check(&mut self) -> Result<(), &'static str> {
        if crate::tone::Level::parse(&self.level).is_none() {
            return Err("Неизвестный вид ровной громкости");
        }
        if self.presets.len() > Self::MAX_PRESETS {
            return Err("Своих пресетов может быть не больше 12");
        }
        let fit = |bands: [i64; 9]| bands.map(|db| db.clamp(-12, 12));
        self.bands = self.bands.map(fit);
        self.voice = self.voice.map(|db| db.clamp(-8, 8));
        self.night_bass = self.night_bass.clamp(0, 12);
        for i in 0..self.presets.len() {
            let name: String = self.presets[i].name.trim().chars().filter(|c| !c.is_control()).take(24).collect();
            if name.trim().is_empty() {
                return Err("У пресета нет названия");
            }
            if crate::tone::READY.iter().any(|(title, _, _)| title.to_lowercase() == name.to_lowercase())
                || self.presets[..i].iter().any(|p| p.name.to_lowercase() == name.to_lowercase())
            {
                return Err("Пресет с таким названием уже есть");
            }
            self.presets[i] = SoundPreset { name, bands: fit(self.presets[i].bands) };
        }
        Ok(())
    }
}

/// Ночник по расписанию (0.11.10+): загорается в `from`, гаснет в `to`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LampSchedule {
    pub enabled: bool,
    /// `night`, `lava` или `candle`.
    pub lamp: String,
    pub from: String,
    pub to: String,
}

impl Default for LampSchedule {
    fn default() -> Self {
        LampSchedule { enabled: false, lamp: "night".into(), from: "22:00".into(), to: "07:00".into() }
    }
}

impl LampSchedule {
    /// Внутри ли окна сейчас. None — расписание выключено или время не задано.
    pub fn inside(&self, now: &jiff::Zoned) -> Option<bool> {
        if !self.enabled { return None; }
        let (Some(a), Some(b)) = (hhmm(&self.from), hhmm(&self.to)) else { return None };
        if a == b { return None; }
        let mins = i64::from(now.hour()) * 60 + i64::from(now.minute());
        Some(if a < b { (a..b).contains(&mins) } else { mins >= a || mins < b })
    }
}

pub fn hhmm(v: &str) -> Option<i64> {
    let (h, m) = v.trim().split_once(':')?;
    let (h, m): (i64, i64) = (h.trim().parse().ok()?, m.trim().parse().ok()?);
    ((0..=23).contains(&h) && (0..=59).contains(&m)).then_some(h * 60 + m)
}

/// Время ночной смены характера по умолчанию: глубоко за ночью, до будильников.
pub fn default_character_rotation_time() -> String {
    "04:00".into()
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Profile {
    pub id: String,
    pub name: String,
    pub color: i64,
    pub mode: String,
    pub engine: String,
    /// Пустое значение сохраняет обычный GPT-Live у существующих профилей.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub chatgpt_dot_id: String,
    /// В одном звонке команды обрабатывает сам Dot, кроме остановки разговора.
    #[serde(skip_serializing_if = "is_false")]
    pub dot_continuous_dialog: bool,
    /// Обработчик задач GPT-Live по подписке. Пусто — штатная модель ChatGPT.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub live_delegate_plugin: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub gemini_agent_id: String,
    pub live_model: String,
    /// Absent on legacy profiles. An explicit empty map opts in to model and voice selection.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub realtime_options: Option<Map<String, Value>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty", deserialize_with = "nd")]
    pub gemini_models: Vec<String>,
    pub voice: String,
    /// Голос на старых моделях Gemini (3.x, 2.5), когда у Gemini 4 кончился лимит. Пусто — тот же.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub voice_fallback: String,
    /// Ассистент, который отвечает, пока у этого лимит или его сервис недоступен. Пусто: никто.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub fallback: String,
    pub backend_model: String,
    pub effort: String,
    pub priority: bool,
    pub web_search: bool,
    pub idle_s: f64,
    pub single_reply: bool,
    /// Вместе с `single_reply`: задал вопрос сам — слушает ответ без имени.
    pub listen_if_asked: bool,
    #[serde(default)]
    pub stt_silence_s: f64,
    /// Сообщения обеих сторон в открытом диалоге Classic. 0 сохраняет прежний лимит.
    #[serde(default, skip_serializing_if = "is_zero_u8")]
    pub classic_history_messages: u8,
    pub prompt: String,
    pub llm_model: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub llm_engine: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub llm_plugin: String,
    /// Уровень размышлений текстовой модели Gemini (`""` / `"minimal"` — минимум по умолчанию, `"auto"` — по умолчанию модели, `"low"`, `"medium"`, `"high"`, `"xhigh"`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub gemini_thinking_level: String,
    pub tts_voice: String,
    pub tts_model: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub tts_engine: String,
    /// В «Своём пайплайне» с Gemini TTS дробить потоковый ответ LLM по предложениям (если разрешено в настройках ключа Gemini).
    #[serde(default, skip_serializing_if = "is_false")]
    pub gemini_tts_stream: bool,
    pub stt_engine: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub stt_model: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub stt_vocabulary: String,
    pub volume: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub eleven_volume_boost: Option<bool>,
    pub city: String,
    pub timezone: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub led: Option<LedSettings>,
    /// Персональные слова активации ассистента: значения вида "jarvis", "alice", "yandex", "profile:<32-hex>".
    #[serde(default, skip_serializing_if = "Vec::is_empty", deserialize_with = "nd")]
    pub wake_words: Vec<String>,
    /// Устаревшее одиночное поле при загрузке старого JSON; переносится в `wake_words` и не пишется обратно.
    #[serde(default, skip_serializing)]
    pub wake_word: String,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

pub const BACKEND_MODELS: &[&str] = &["gpt-6-luna", "gpt-6.3-astra", "gpt-6.2-sol", "gpt-6.2-astra", "gpt-6.1-terra", "gpt-6.1-sol", "gpt-6-sol", "gpt-6-astra", "gpt-5.6-luna"];
pub const ELEVEN_DEFAULT_MODEL: &str = "eleven_flash_v2_5";
pub const GEMINI_STT_DEFAULT_MODEL: &str = "gemini-3.5-transcribe";
pub const GEMINI_TTS_DEFAULT_MODEL: &str = "gemini-3.1-flash-tts-preview";
pub const GEMINI_TTS_DEFAULT_VOICE: &str = "Kore";

impl Profile {
    pub fn normalize_wake_words(&mut self) -> bool {
        let had_legacy = !self.wake_word.is_empty();
        let before = self.wake_words.clone();
        let mut clean = Vec::with_capacity(self.wake_words.len() + usize::from(had_legacy));
        for word in std::mem::take(&mut self.wake_words)
            .into_iter()
            .chain(std::iter::once(std::mem::take(&mut self.wake_word)))
        {
            let trimmed = word.trim();
            if !trimmed.is_empty() && !clean.iter().any(|x| x == trimmed) {
                clean.push(trimmed.to_string());
            }
        }
        let changed = had_legacy || clean != before;
        self.wake_words = clean;
        changed
    }

    pub fn eleven_volume_multiplier(&self) -> i64 {
        if self.eleven_volume_boost.unwrap_or(true)
            && (self.engine == "eleven_realtime" || (self.is_classic() && self.effective_tts_engine() == "elevenlabs"))
        { 2 } else { 1 }
    }

    /// Команды выполняет только провайдер. Локально остаётся остановка разговора.
    pub fn provider_managed(&self) -> bool {
        self.dot_continuous_dialog && !self.single_reply && !self.is_classic()
            && self.engine == "chatgpt" && crate::chatgpt::valid_dot_id(&self.chatgpt_dot_id)
    }

    pub fn live_delegate(&self) -> Option<&str> {
        (self.engine == "chatgpt" && !self.is_classic() && self.chatgpt_dot_id.is_empty()
            && !self.live_delegate_plugin.is_empty()).then_some(&self.live_delegate_plugin)
    }

    pub fn is_classic(&self) -> bool {
        self.engine != "eleven_realtime"
            && (self.mode == "classic" || self.engine == "elevenlabs" || self.engine == "classic")
    }

    pub fn effective_classic_history_messages(&self) -> usize {
        match self.classic_history_messages {
            6 | 12 | 24 | 48 => self.classic_history_messages as usize,
            _ => 12,
        }
    }

    /// Пауза тишины после фразы в классическом режиме (с) перед отправкой в STT.
    pub fn effective_stt_silence_s(&self) -> f64 {
        if self.stt_silence_s <= 0.0 {
            0.7
        } else {
            self.stt_silence_s.clamp(0.4, 5.0)
        }
    }

    /// Таймаут молчания после ответа до закрытия диалога (с).
    pub fn effective_idle_s(&self) -> f64 {
        if self.idle_s < 2.0 {
            8.0
        } else {
            self.idle_s.clamp(2.0, 60.0)
        }
    }

    pub fn effective_stt_engine(&self) -> &str {
        if self.stt_engine.is_empty() {
            "elevenlabs"
        } else {
            &self.stt_engine
        }
    }

    pub fn effective_tts_engine(&self) -> &str {
        if !self.tts_engine.is_empty() {
            &self.tts_engine
        } else if self.engine == "openai" {
            "openai"
        } else {
            "elevenlabs"
        }
    }

    pub fn effective_llm_engine(&self) -> &str {
        if !self.llm_engine.is_empty() {
            &self.llm_engine
        } else if !self.llm_plugin.is_empty() {
            &self.llm_plugin
        } else {
            ""
        }
    }

    pub fn effective_llm_model(&self) -> &str {
        if !self.llm_model.is_empty() {
            &self.llm_model
        } else if matches!(self.effective_llm_engine(), "" | "openai" | "chatgpt" | "gemini" | "grok" | "local") {
            &self.backend_model
        } else {
            // Текстовая модель плагина: пусто — плагин берёт модель из своих настроек.
            ""
        }
    }

    /// Панель до 0.10.34 записывала живым профилям Gemini и Grok модель OpenAI (#81). Без своего
    /// текстового движка эта модель всё равно не используется, но в панели и журнале путает.
    pub fn drop_foreign_text_model(&mut self) {
        if self.is_classic() || !self.effective_llm_engine().is_empty() {
            return;
        }
        let own = match self.engine.as_str() {
            "gemini" => "gemini-",
            "grok" => "grok-",
            _ => return,
        };
        for model in [&mut self.llm_model, &mut self.backend_model] {
            if !model.is_empty() && !model.starts_with(own) {
                model.clear();
            }
        }
    }

    fn classic_defaults(&mut self) {
        self.mode = "classic".into();
        if self.tts_engine.is_empty() {
            self.tts_engine = if self.engine == "openai" {
                "openai"
            } else {
                "elevenlabs"
            }
            .into();
        }
        if self.engine.is_empty() || self.engine == "live" {
            self.engine = "classic".into();
        }
        if self.stt_engine.is_empty() {
            self.stt_engine = "elevenlabs".into();
        }
        if self.llm_engine.is_empty() && !self.llm_plugin.is_empty() {
            self.llm_engine = self.llm_plugin.clone();
        }
        // Модель OpenAI подставляем только встроенным движкам. Текстовому плагину пустая
        // llm_model означает «модель из настроек плагина», а не backend_model.
        let engine = self.effective_llm_engine().to_string();
        if matches!(engine.as_str(), "" | "openai" | "chatgpt") {
            if self.llm_model.is_empty() {
                self.llm_model = self.backend_model.clone();
            }
            if self.llm_model.is_empty() {
                self.llm_model = BACKEND_MODELS[0].into();
            }
            if !self.llm_model.is_empty() {
                self.backend_model = self.llm_model.clone();
            }
        }
        if self.stt_model.is_empty() && self.effective_stt_engine() == "gemini" {
            self.stt_model = GEMINI_STT_DEFAULT_MODEL.into();
        }
        if self.tts_model.is_empty() {
            self.tts_model = match self.effective_tts_engine() {
                "elevenlabs" => ELEVEN_DEFAULT_MODEL.into(),
                "openai" => "gpt-4o-mini-tts".into(),
                "gemini" => GEMINI_TTS_DEFAULT_MODEL.into(),
                _ => String::new(),
            };
        }
    }

    /// Пустые громкость, город и пояс ассистента берутся из общих настроек.
    fn fill_defaults(&mut self, volume: i64, city: &str, tz: &str, led: &LedSettings) {
        if self.is_classic() {
            self.classic_defaults();
        } else {
            self.drop_foreign_text_model();
        }
        if self.volume <= 0 {
            self.volume = if volume > 0 { volume } else { 40 };
        }
        if self.stt_silence_s <= 0.0 {
            self.stt_silence_s = 0.7;
        }
        self.city = city.into();
        self.timezone = tz.into();
        if self.led.is_none() {
            self.led = Some(led.clone());
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Prompt {
    pub id: String,
    pub name: String,
    pub text: String,
}

/// Внешний сервер инструментов (`mcp.rs`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct McpServer {
    pub id: String,
    pub name: String,
    /// В адресе у многих сервисов сидит ключ, поэтому на диске и в копии он хранится как секрет.
    #[serde(rename = "secret_url")]
    pub url: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub token: String,
    pub enabled: bool,
    /// Инструменты, которые хозяин разрешил модели.
    pub tools: Vec<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct CustomVoice {
    pub id: String,
    pub name: String,
    pub prompt: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ElevenKey {
    pub key: String,
    #[serde(skip_serializing_if = "is_zero")]
    pub until: i64,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub why: String,
}

fn is_zero(v: &i64) -> bool {
    *v == 0
}

/// По умолчанию всё выключено: нет устройств и нет сводки.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AlarmPrep {
    /// За сколько минут до будильника.
    pub minutes: u16,
    /// Свет и шторы Home Assistant.
    pub devices: Vec<String>,
    pub summary: bool,
}

impl Default for AlarmPrep {
    fn default() -> Self {
        Self { minutes: 15, devices: vec![], summary: false }
    }
}

fn is_zero_u32(v: &u32) -> bool { *v == 0 }

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ContextSettings {
    /// Сжимать системные правила (убирать дубликаты правил ожидания).
    #[serde(skip_serializing_if = "is_false")]
    pub compact_rules: bool,
    /// Выносить динамический контекст (время, снимок умного дома) в инструмент get_context для стабильного кэша промпта.
    #[serde(skip_serializing_if = "is_false")]
    pub dynamic_via_tool: bool,
    /// Включать снимок устройств и датчиков умного дома в системный промпт.
    #[serde(default = "default_true")]
    pub include_smart_home: bool,
    /// Включать текущие дату и время в системный промпт.
    #[serde(default = "default_true")]
    pub include_time: bool,
    /// Включать досье о хозяине в системный промпт.
    #[serde(default = "default_true")]
    pub include_profile: bool,
    /// Включать конспект недавних разговоров в системный промпт.
    #[serde(default = "default_true")]
    pub include_summary: bool,
    /// Включать дословные прошлые реплики в системный промпт (выкл = история только в текущем диалоге).
    #[serde(default = "default_true")]
    pub include_recent: bool,
    /// Включать подробные правила подбора видео YouTube в системный промпт.
    #[serde(default = "default_true")]
    pub include_video_rules: bool,
    /// Лимит символов памяти в системном промпте (0 = стандартный).
    #[serde(skip_serializing_if = "is_zero_u32")]
    pub memory_chars: u32,
}

impl Default for ContextSettings {
    fn default() -> Self {
        Self {
            compact_rules: false,
            dynamic_via_tool: false,
            include_smart_home: true,
            include_time: true,
            include_profile: true,
            include_summary: true,
            include_recent: true,
            include_video_rules: true,
            memory_chars: 0,
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct MemorySettings {
    #[serde(skip_serializing_if = "is_false")]
    pub separate: bool,
    /// Своя память у каждого уверенно узнанного по голосу человека (по слепку), а не по ассистенту.
    #[serde(skip_serializing_if = "is_false")]
    pub people: bool,
    /// Устаревшее поле (до переноса в профиль человека): читается только для миграции.
    #[serde(default, skip_serializing)]
    pub people_off: Vec<String>,
    #[serde(skip_serializing_if = "is_false")]
    pub off: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub provider: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub model: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct VpnSubNode {
    pub id: String,
    pub link: String,
    pub name: String,
    pub host: String,
    pub port: u16,
    pub network: String,
    pub security: String,
    pub sni: String,
    #[serde(default = "default_true")]
    pub supported: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub error: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct VpnSubscription {
    pub id: String,
    pub name: String,
    pub url: String,
    pub updated_at: i64,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub error: String,
    #[serde(default)]
    pub send_hwid: bool,
    pub fingerprint: SubscriptionFingerprint,
    #[serde(deserialize_with = "nd")]
    pub nodes: Vec<VpnSubNode>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubscriptionFingerprint {
    #[default]
    Original,
    Chrome,
    Firefox,
}

pub const DEFAULT_HA_PHRASE_VOLUME: i64 = 6;
fn default_ha_phrase_volume() -> i64 { DEFAULT_HA_PHRASE_VOLUME }

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct HaPhrase {
    pub id: String,
    pub name: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub profile_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub cache_file: String,
    #[serde(default = "default_ha_phrase_volume")]
    pub volume: i64,
    pub chime: bool,
    #[serde(default = "default_true")]
    pub respect_night: bool,
}

impl Default for HaPhrase {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            text: String::new(),
            profile_id: String::new(),
            cache_file: String::new(),
            volume: DEFAULT_HA_PHRASE_VOLUME,
            chime: false,
            respect_night: true,
        }
    }
}

/// Модель распознавания для запроса «целая фраза». Realtime-модели ElevenLabs (scribe_*_realtime,
/// scribe_*_live) так не работают и дают 400, поэтому для них берём обычную scribe_v2 (#60).
pub fn batch_stt_model<'a>(engine: &str, configured: &'a str) -> &'a str {
    let m = configured.trim();
    if engine == "elevenlabs" && (m.is_empty() || m.contains("realtime") || m.ends_with("_live")) {
        return "scribe_v2";
    }
    if engine == "gemini" && (m.is_empty() || m.contains("live")) {
        return GEMINI_STT_DEFAULT_MODEL;
    }
    if m.is_empty() {
        return match engine {
            "openai" => "gpt-4o-mini-transcribe",
            "gemini" => GEMINI_STT_DEFAULT_MODEL,
            _ => "",
        };
    }
    m
}

pub const STT_VOCAB_MAX_TERMS: usize = 100;
pub const STT_VOCAB_MAX_TERM_CHARS: usize = 50;
pub const STT_VOCAB_MAX_TOTAL_CHARS: usize = 1000;

/// Разбирает пользовательский словарь редких слов для STT (через запятую, `;` или с новой строки;
/// строки с `#` игнорируются). Очищает символы, которые отклоняет ElevenLabs (`<>{}[]\`),
/// ограничивает до 5 слов и 50 символов на термин, до 100 терминов и 1000 символов всего.
pub fn parse_stt_vocabulary(raw: &str) -> Vec<String> {
    let mut terms = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut total_chars = 0usize;

    'outer: for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        for seg in trimmed.split([',', ';']) {
            if terms.len() >= STT_VOCAB_MAX_TERMS {
                break 'outer;
            }
            let cleaned: String = seg
                .chars()
                .map(|c| {
                    if matches!(c, '<' | '>' | '{' | '}' | '[' | ']' | '\\') {
                        ' '
                    } else {
                        c
                    }
                })
                .collect();
            let normalized = cleaned
                .split_whitespace()
                .take(5)
                .collect::<Vec<_>>()
                .join(" ");
            if normalized.is_empty() {
                continue;
            }
            let clipped = normalized
                .chars()
                .take(STT_VOCAB_MAX_TERM_CHARS)
                .collect::<String>()
                .trim_end()
                .to_owned();
            if clipped.is_empty() || !seen.insert(clipped.clone()) {
                continue;
            }
            let term_chars = clipped.chars().count();
            if total_chars + term_chars > STT_VOCAB_MAX_TOTAL_CHARS {
                continue;
            }
            total_chars += term_chars;
            terms.push(clipped);
        }
    }
    terms
}

/// Потоковая облачная модель распознавания (WebSocket STT в «Своём пайплайне»).
/// Возвращает имя модели, если выбран потоковый режим, иначе `None` (идёт пакетный STT).
pub fn streaming_cloud_stt_model<'a>(engine: &str, configured: &'a str) -> Option<&'a str> {
    let m = configured.trim();
    match engine {
        "elevenlabs" if m.contains("realtime") || m.ends_with("_live") => Some(m),
        "gemini" if m.contains("live") => Some(m),
        _ => None,
    }
}

pub const DEFAULT_MUSIC_VOLUME: i64 = 50;
fn default_music_volume() -> i64 { DEFAULT_MUSIC_VOLUME }
pub const DEFAULT_ALICE_DUCK_DB: i64 = 14;
/// Допустимая глубина приглушения музыки Алисы, дБ.
pub const ALICE_DUCK_DB: (i64, i64) = (6, 30);
fn default_alice_duck() -> bool { true }
fn default_alice_duck_db() -> i64 { DEFAULT_ALICE_DUCK_DB }

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChatGptVoiceTransport {
    #[default]
    Auto,
    Tcp,
    Udp,
}

/// Раскладка карточек панели. Не входит в конфигурацию плагина и голосовой каталог.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct HaCategories {
    pub custom: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub icons: BTreeMap<String, String>,
    pub assignments: BTreeMap<String, String>,
}

impl HaCategories {
    fn is_empty(&self) -> bool {
        self.custom.is_empty() && self.icons.is_empty() && self.assignments.is_empty()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub home_assistant: Value,
    #[serde(skip_serializing_if = "HaCategories::is_empty")]
    pub ha_categories: HaCategories,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub ha_bridge_token: String,
    pub ha_sound_target: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty", deserialize_with = "nd")]
    pub ha_phrases: Vec<HaPhrase>,
    pub password_hash: String,
    pub session_key: String,

    pub openai_key: String,
    pub gemini_key: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    #[serde(deserialize_with = "nd")]
    pub gemini_keys: Vec<String>,
    pub grok_key: String,
    pub chatgpt: Value,
    pub chatgpt_accounts: Vec<crate::chatgpt_accounts::Account>,
    pub chatgpt_active: String,
    pub chatgpt_auto_switch: bool,
    pub chatgpt_voice_transport: ChatGptVoiceTransport,
    pub xiaomi: Value,
    pub tuya: Value,
    pub elevenlabs_key: String,
    pub yandex_token: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    #[serde(deserialize_with = "nd")]
    pub eleven_keys: Vec<ElevenKey>,

    pub vless: String,
    pub proxy_yandex: bool,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    #[serde(deserialize_with = "nd")]
    pub vpn: BTreeMap<String, bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty", deserialize_with = "nd")]
    pub vpn_subscriptions: Vec<VpnSubscription>,
    #[serde(skip_serializing_if = "is_false")]
    pub vpn_auto_switch: bool,

    #[serde(deserialize_with = "nd")]
    pub profiles: Vec<Profile>,
    pub active: String,
    #[serde(deserialize_with = "nd")]
    pub prompts: Vec<Prompt>,
    #[serde(deserialize_with = "nd")]
    pub live_voices: Vec<CustomVoice>,

    /// Ночная смена характера: раз в сутки в заданное время активному ассистенту назначается
    /// случайный сохранённый характер, кроме текущего. Выключено по умолчанию.
    #[serde(default, skip_serializing_if = "is_false")]
    pub character_rotation: bool,
    /// Время ночной смены, «ЧЧ:ММ» по часовому поясу профиля.
    #[serde(default = "default_character_rotation_time")]
    pub character_rotation_time: String,
    /// Дата последней смены. Сохраняется атомарно вместе с профилем.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub character_rotation_day: String,

    pub wake_enabled: bool,
    #[serde(default = "default_true")]
    pub wake_interrupt: bool,
    /// Перебивать ответ голосом: пока Джарвис говорит, в облако идёт настоящий микрофон, а не тишина.
    #[serde(default = "default_true")]
    pub voice_barge_in: bool,
    #[serde(default)]
    pub log_stt_text: bool,
    #[serde(default)]
    pub classic_native_vad: bool,
    /// Молчать, когда имя прозвучало в чужом разговоре: говорят об ассистенте, а не с ним.
    #[serde(default = "default_true")]
    pub ignore_mentions: bool,
    /// Имена других ассистентов не срабатывают, пока идёт разговор с одним из них.
    #[serde(default = "default_true")]
    pub keep_assistant: bool,
    /// На шёпот отвечать шёпотом.
    #[serde(default = "default_true")]
    pub whisper_reply: bool,
    /// Короткий нисходящий сигнал, когда Джарвис перестал слушать (тишина после ответа). По умолчанию выключен.
    #[serde(default)]
    pub end_chime: bool,
    pub wake_reply_enabled: bool,
    /// Отклик сразу вместе с кольцом, без короткой паузы на случай слитной фразы.
    pub wake_reply_instant: bool,
    /// Чем откликаться: «voice» — фразой голосом модели из кеша, «alice» — звуком активации Алисы.
    pub wake_reply_sound: String,
    #[serde(default = "default_true")]
    pub voice_error_alice: bool,
    pub wake_profile: String,
    /// Слово `wake_profile` уже назначено ассистенту (раньше оно срабатывало и без этого).
    pub wake_profile_bound: bool,
    /// Какому ассистенту его назначила колонка. Пусто — человек добавил слово сам, и смена «активной фразы» его не уберёт.
    #[serde(deserialize_with = "nd")]
    pub wake_profile_owner: String,
    pub wake_check: bool,
    /// Имя, расслышанное неуверенно, проверять у Gemini: туда уходит звук комнаты, даже если колонку не звали.
    /// Только с согласия хозяина.
    #[serde(default)]
    pub wake_cloud_check: bool,
    pub wake_sensitivity: i64,
    /// Ноль означает общую чувствительность.
    pub wake_sensitivity_music: i64,
    pub wake_sensitivity_reply: i64,
    pub mic_boost_db: i64,
    pub mic_gain_db: i64,
    /// Убирать эхо ответа по сырому микрофону, а не по каналу, который уже почистила прошивка.
    #[serde(default)]
    pub echo_raw_mic: bool,
    /// Рядом с Алисой искать имя в тех же трёх каналах, что и она.
    #[serde(default)]
    pub alice_wake_channels: bool,
    /// Алиса не получает звук микрофонов, но её службы и хаб умного дома работают.
    #[serde(default)]
    pub alice_deaf: bool,
    pub smart_volume: bool,
    /// Умная громкость колонки как у Алисы: при активации подстроить громкость под шум в комнате.
    #[serde(default)]
    pub smart_speaker_volume: bool,
    /// Прежний эквалайзер музыки: бас, середина, верха, дБ −12..12. Теперь полос девять, см. `eq_bands`.
    #[serde(default)]
    pub music_eq: [i64; 3],
    #[serde(default)]
    pub room_eq: [i64; 5],
    #[serde(default)]
    pub sound: SoundSettings,
    pub follow_up_s: f64,
    /// Режим общения: сколько минут тишины его заканчивают, 1–30.
    pub chat_quiet_min: i64,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub mcp_servers: Vec<McpServer>,
    pub memory: MemorySettings,
    #[serde(default)]
    pub context: ContextSettings,
    pub city: String,
    pub timezone: String,
    pub place_moved: bool,
    /// Gemini 4 Live уже добавлена в профили (одна миграция: если потом сняли галочку — не трогаем).
    pub gemini4_added: bool,
    pub speaker_room: String,
    /// Свет и шторы перед будильником и сводка после него.
    pub alarm_prep: AlarmPrep,
    /// Сцена Home Assistant на двойное касание «Алисы»; пусто — слушать без слова активации.
    pub double_tap_scene: String,
    pub volume: i64,
    #[serde(default = "default_music_volume")]
    pub music_volume: i64,
    /// Приглушать музыку Алисы, пока идёт разговор с Джарвисом.
    #[serde(default = "default_alice_duck")]
    pub alice_duck: bool,
    /// Насколько приглушать, дБ (ALICE_DUCK_DB).
    #[serde(default = "default_alice_duck_db")]
    pub alice_duck_db: i64,
    /// «Хватит», «замолчи», «тихо» в разговоре ставят музыку на паузу, как «стоп». Без этого они только закрывают разговор.
    #[serde(default, skip_serializing_if = "is_false")]
    pub stop_pauses_music: bool,
    pub vol_scale: i64,
    pub lan_only: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub https_only: bool,
    pub home_via: String,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    #[serde(deserialize_with = "nd")]
    pub home_use: BTreeMap<String, bool>,
    pub standalone_no_alice: bool,
    /// Встроенный Zigbee в jarvisd (не внешний probe/Z2M). Применяется после перезапуска.
    #[serde(default = "default_true")]
    pub zigbee_enabled: bool,
    /// Устаревшее поле автономного режима при загрузке старого JSON; переносится в `Profile.wake_words`.
    #[serde(default, skip_serializing)]
    pub standalone_wake: String,
    /// Перенос слов активации со старого формата (`standalone_wake` / `wake_word`) выполнен.
    #[serde(default)]
    pub wake_words_migrated: bool,
    /// Имя колонки в Bluetooth. BlueZ на колонке его не хранит, Джарвис выставляет после загрузки.
    /// Пусто — не трогаем.
    pub bt_name: String,
    #[serde(default = "default_bt_mode")]
    pub bt_mode: String,
    #[serde(default = "default_bt_codec_quality")]
    pub bt_codec_quality: String,
    #[serde(default = "default_true")]
    pub bt_auto_connect: bool,
    /// Следовать изменениям абсолютной громкости активного источника A2DP.
    #[serde(default)]
    pub bt_sync_volume: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub bt_active_mac: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bt_devices: Vec<BtSavedDevice>,
    #[serde(default)]
    pub bt_route_mic: bool,
    #[serde(default = "default_true")]
    pub bt_route_voice: bool,
    #[serde(default = "default_true")]
    pub bt_route_music: bool,
    #[serde(default = "default_true")]
    pub bt_route_sounds: bool,
    /// Локальный mDNS-домен `<имя>.local` (пусто — `yajarvis`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub local_domain: String,
    /// DNS-серверы через запятую; пусто — автоматически от сети.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub dns_servers: String,
    /// Режим DNS: auto (как в системе), dhcp (только DNS из DHCP), custom (свои серверы).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub dns_mode: String,
    #[serde(default = "default_true")]
    pub native_timers: bool,
    #[serde(default)]
    pub alarm_button_only: bool,
    /// Повторять невыключенный будильник ещё три раза; сильно опоздавший — не звонить, а сообщить.
    #[serde(default)]
    pub alarm_repeat: bool,
    /// Говорить напоминание дважды: второй раз через 5 секунд, если его не выключили.
    #[serde(default = "default_true")]
    pub reminder_repeat: bool,
    /// Ночное обслуживание: копия настроек на колонке, самопроверка, подъём упавших плагинов.
    #[serde(default)]
    pub maintenance: bool,
    /// Сторож: перезапускает jarvisd, если пропал микрофон или зависла панель. Выключен, пока хозяин не включит.
    #[serde(default)]
    pub watchdog: bool,
    /// Класть ключи и токены в резервную копию открытым текстом. По умолчанию выключено.
    #[serde(default)]
    pub backup_include_sensitive: bool,
    /// Основной источник музыки: id музыкального плагина или `"alice"` (Яндекс Музыка через Алису). Пусто — автоматически.
    #[serde(default)]
    pub music_source: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub alarm_stream_url: String,
    pub offline_home_commands: bool,
    /// Без Алисы можно не слушать короткие команды в тишине. Явная настройка дома важнее.
    #[serde(default)]
    pub standalone_idle_save: bool,
    /// Устаревшее поле (до переноса в профиль человека): читается только для миграции.
    #[serde(default, skip_serializing)]
    pub bio_enabled: bool,
    /// Устаревшее поле (до переноса в профиль человека): читается только для миграции.
    #[serde(default, skip_serializing)]
    pub bio_auto_profile: bool,
    /// Устаревшее поле (до переноса в профиль человека): читается только для миграции.
    #[serde(default, skip_serializing)]
    pub people_auto_assistant: Vec<String>,
    /// Старые настройки узнавания уже перенесены в профили людей.
    #[serde(default, skip_serializing_if = "is_false")]
    pub people_migrated: bool,
    /// Порог узнавания голоса по ассистентам, проценты. Нет записи — 81,5.
    pub bio_thresholds: std::collections::BTreeMap<String, f64>,
    pub counteractivation_enabled: bool,
    /// Голоса из каталога Gemini 4, отмеченные сердечком: показываются в выборе голоса профиля.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub gemini_voice_likes: Vec<LikedVoice>,
    /// Разрешить потоковый LLM→TTS по предложениям для Gemini TTS (увеличивает число обращений к API).
    #[serde(default, skip_serializing_if = "is_false")]
    pub gemini_tts_stream_allowed: bool,

    pub led: LedSettings,
    pub dev_mode: bool,
    pub onboarded: bool,
    pub language: String,
    pub radio_off: bool,
    pub night: NightSettings,
    pub lamp_schedule: LampSchedule,
    pub modes: StationModes,

    pub train_mode: bool,
    #[serde(default)]
    pub train_voice_review: bool,
    pub train_limit_mb: i64,

    pub update_repo: String,
    pub update_check: bool,
    /// Автообновление ядра.
    pub update_auto: bool,
    /// Автообновление официальных плагинов; None — как у ядра (старые настройки).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_auto_official: Option<bool>,
    pub no_stats: bool,
    pub auto_once: i64,

    #[serde(default, deserialize_with = "by_tree")]
    pub panel: PanelSettings,

    /// Поля модулей и будущих версий: ядро их не трогает, но и не теряет.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

pub const DEFAULT_PROMPT: &str = "Ты — Джарвис, голосовой помощник в умной колонке. Говоришь по-русски, коротко и по делу, с лёгкой иронией, как дворецкий из фильма. Обращаешься к хозяину на «ты».";
const BRO_PROMPT: &str = "Ты — Джарвис, но общаешься с хозяином как близкий кореш: «братишка», «бро», на «ты», с юмором и подколами, можешь крепко выразиться к месту. Говоришь коротко, живо, по-пацански, но по делу и честно. Если чего-то не знаешь — так и говоришь.";

impl Default for Settings {
    fn default() -> Self {
        let mut extra = Map::new();
        extra.insert("bg_to".into(), Value::from("gdrive"));
        Settings {
            home_assistant: Value::Object(Map::new()),
            ha_categories: HaCategories::default(),
            ha_bridge_token: String::new(),
            ha_sound_target: String::new(),
            ha_phrases: vec![],
            password_hash: String::new(),
            session_key: rand_hex(32),
            openai_key: String::new(),
            gemini_key: String::new(),
            gemini_keys: vec![],
            grok_key: String::new(),
            chatgpt: Value::Object(Map::new()),
            chatgpt_accounts: vec![], chatgpt_active: String::new(), chatgpt_auto_switch: false,
            chatgpt_voice_transport: ChatGptVoiceTransport::Auto,
            xiaomi: Value::Object(Map::new()),
            tuya: Value::Object(Map::new()),
            elevenlabs_key: String::new(),
            yandex_token: String::new(),
            eleven_keys: vec![],
            vless: String::new(),
            proxy_yandex: false,
            vpn: BTreeMap::new(),
            vpn_subscriptions: vec![],
            vpn_auto_switch: false,
            profiles: vec![Profile {
                id: "p1".into(),
                name: "Джарвис".into(),
                color: 1,
                mode: "live".into(),
                effort: "low".into(),
                priority: true,
                web_search: true,
                idle_s: 8.0,
                single_reply: false,
                stt_silence_s: 0.7,
                prompt: "jarvis".into(),
                wake_words: vec!["jarvis".into()],
                ..Default::default()
            }],
            active: "p1".into(),
            prompts: vec![
                Prompt { id: "jarvis".into(), name: "Джарвис".into(), text: DEFAULT_PROMPT.into() },
                Prompt { id: "bro".into(), name: "Братишка".into(), text: BRO_PROMPT.into() },
            ],
            live_voices: vec![],
            character_rotation: false,
            character_rotation_time: default_character_rotation_time(),
            character_rotation_day: String::new(),
            wake_enabled: true,
            wake_interrupt: true,
            voice_barge_in: true,
            log_stt_text: false,
            classic_native_vad: false,
            ignore_mentions: true,
            keep_assistant: true,
            whisper_reply: true,
            end_chime: false,
            wake_reply_enabled: true,
            wake_reply_instant: false,
            wake_reply_sound: "voice".into(),
            voice_error_alice: true,
            wake_profile: String::new(),
            wake_profile_bound: false,
            wake_profile_owner: String::new(),
            wake_check: false,
            wake_cloud_check: false,
            wake_sensitivity: 5,
            wake_sensitivity_music: 0,
            wake_sensitivity_reply: 0,
            mic_boost_db: MIC_BOOST_DB.0,
            echo_raw_mic: false,
            alice_wake_channels: false,
            alice_deaf: false,
            mic_gain_db: 0,
            smart_volume: true,
            smart_speaker_volume: false,
            music_eq: [0; 3],
            sound: SoundSettings::default(),
            room_eq: [0; 5],
            follow_up_s: 6.0,
            chat_quiet_min: 5,
            mcp_servers: vec![],
            memory: MemorySettings::default(),
            context: ContextSettings::default(),
            city: String::new(),
            timezone: "UTC".into(),
            place_moved: false,
            gemini4_added: false,
            speaker_room: String::new(),
            double_tap_scene: String::new(),
            alarm_prep: AlarmPrep::default(),
            volume: 40,
            music_volume: DEFAULT_MUSIC_VOLUME,
            alice_duck: true,
            stop_pauses_music: false,
            alice_duck_db: DEFAULT_ALICE_DUCK_DB,
            vol_scale: 0,
            lan_only: true,
            https_only: false,
            home_via: "alice".into(),
            home_use: BTreeMap::new(),
            standalone_no_alice: false,
            zigbee_enabled: true,
            standalone_wake: String::new(),
            wake_words_migrated: true,
            bt_name: String::new(),
            bt_mode: default_bt_mode(),
            bt_codec_quality: default_bt_codec_quality(),
            bt_auto_connect: true,
            bt_sync_volume: false,
            bt_active_mac: String::new(),
            bt_devices: Vec::new(),
            bt_route_mic: false,
            bt_route_voice: true,
            bt_route_music: true,
            bt_route_sounds: true,
            local_domain: String::new(),
            dns_servers: String::new(),
            dns_mode: String::new(),
            native_timers: true,
            alarm_button_only: false,
            alarm_repeat: false,
            reminder_repeat: true,
            maintenance: false,
            watchdog: false,
            backup_include_sensitive: false,
            music_source: String::new(),
            alarm_stream_url: String::new(),
            offline_home_commands: false,
            standalone_idle_save: false,
            bio_enabled: false,
            bio_auto_profile: false,
            people_auto_assistant: Vec::new(),
            people_migrated: false,
            bio_thresholds: Default::default(),
            counteractivation_enabled: false,
            gemini_voice_likes: Vec::new(),
            gemini_tts_stream_allowed: false,
            led: default_led(),
            dev_mode: false,
            onboarded: false,
            language: "ru".into(),
            radio_off: false,
            night: NightSettings::default(),
            lamp_schedule: LampSchedule::default(),
            modes: StationModes::default(),
            train_mode: false,
            train_voice_review: false,
            train_limit_mb: 2,
            update_repo: String::new(),
            update_check: true,
            update_auto: true,
            update_auto_official: None,
            no_stats: false,
            auto_once: 1,
            panel: PanelSettings::default(),
            extra,
        }
    }
}

pub fn rand_hex(n: usize) -> String {
    let mut b = vec![0u8; n];
    getrandom::fill(&mut b).expect("случайные числа");
    hex::encode(b)
}

/// Домашние каналы: через что Джарвис может управлять домом.
pub const HOME_CHANNELS: &[&str] = &["alice", "yandexmusic", "yandex", "smartlife", "xiaomi", "homeassistant"];

/// Все перечисленные поля заданы (вход в Xiaomi, Tuya, ChatGPT — правила те же, что в Go).
pub fn has_all(v: &Value, keys: &[&str]) -> bool {
    keys.iter().all(|k| v.get(k).and_then(Value::as_str).is_some_and(|s| !s.is_empty()))
}

impl Settings {
    /// Один и тот же идентификатор карточки может означать разные приборы в двух домах.
    pub fn set_home_assistant(&mut self, config: Value) {
        if self.home_assistant.get("url") != config.get("url") {
            self.ha_categories = HaCategories::default();
        }
        self.home_assistant = config;
    }

    /// Ночью ставить новые версии официальных плагинов.
    pub fn auto_official_plugins(&self) -> bool {
        self.update_auto_official.unwrap_or(self.update_auto)
    }

}

impl Settings {
    pub fn active_profile_ref(&self) -> Option<&Profile> {
        self.profiles
            .iter()
            .find(|p| p.id == self.active)
            .or_else(|| self.profiles.first())
    }

    pub fn active_profile(&self) -> Profile {
        self.active_profile_ref()
            .cloned()
            .unwrap_or_else(|| Settings::default().profiles.remove(0))
    }

    /// В RPC плагина устаревший ID не должен совпасть с именем другого ассистента.
    pub fn require_profile(&self, id: &str) -> Result<&Profile, &'static str> {
        self.profiles.iter().find(|p| p.id == id).ok_or("Профиль ассистента не найден")
    }

    /// Найти профиль по ID или названию (без учёта регистра); пустой запрос = активный профиль.
    pub fn find_profile(&self, query: &str) -> Option<Profile> {
        let q = query.trim();
        if q.is_empty() {
            return Some(self.active_profile());
        }
        if let Some(p) = self.profiles.iter().find(|p| p.id == q) {
            return Some(p.clone());
        }
        let q_low = q.to_lowercase();
        self.profiles.iter().find(|p| p.name.to_lowercase() == q_low).cloned()
    }

    /// Если у активного профиля ещё не выбран голосовой движок, выбрать только что подключённый.
    pub fn auto_select_engine(&mut self, service: &str) {
        let engine = match service {
            "chatgpt" | "openai" | "gemini" | "grok" => service,
            "elevenlabs" => "eleven_realtime",
            _ => return,
        };
        let idx = self.profiles.iter().position(|p| p.id == self.active).unwrap_or(0);
        if let Some(p) = self.profiles.get_mut(idx) && p.engine.trim().is_empty() {
            p.engine = engine.into();
            if p.mode.trim().is_empty() {
                p.mode = "live".into();
            }
        }
    }

    pub fn prompt_text(&self, id: &str) -> String {
        self.prompts.iter().find(|p| p.id == id).map(|p| p.text.clone()).unwrap_or_else(|| DEFAULT_PROMPT.into())
    }

    /// Время в часовом поясе хозяина: часы колонки идут по Гринвичу.
    pub fn now(&self) -> jiff::Zoned {
        let tz = jiff::tz::TimeZone::get(&self.timezone).unwrap_or(jiff::tz::TimeZone::UTC);
        jiff::Timestamp::now().to_zoned(tz)
    }

    pub fn dnd_at(&self, ts: jiff::Timestamp, tz: &jiff::tz::TimeZone) -> bool {
        crate::clock_sync::is_timestamp_set(ts) && self.modes.dnd && self.modes.quiet(&ts.to_zoned(tz.clone()))
    }

    /// Режим общения: тишина до конца разговора, секунды.
    pub fn chat_quiet_s(&self) -> f64 { self.chat_quiet_min.clamp(1, 30) as f64 * 60.0 }

    /// Полосы эквалайзера музыки, как они звучат сейчас.
    pub fn eq_bands(&self) -> [i64; 9] {
        self.sound.bands.unwrap_or_else(|| crate::tone::from_three(self.music_eq))
    }

    pub fn dnd(&self) -> bool {
        let tz = jiff::tz::TimeZone::get(&self.timezone).unwrap_or(jiff::tz::TimeZone::UTC);
        self.dnd_at(jiff::Timestamp::now(), &tz)
    }

    pub fn is_night_at(&self, ts: jiff::Timestamp, tz: &jiff::tz::TimeZone) -> bool {
        if !self.night.enabled || !crate::clock_sync::is_timestamp_set(ts) {
            return false;
        }
        let (Some(from), Some(to)) = (hhmm(&self.night.from), hhmm(&self.night.to)) else { return false };
        if from == to {
            return false;
        }
        let t = ts.to_zoned(tz.clone());
        let now = t.hour() as i64 * 60 + t.minute() as i64;
        if from < to { now >= from && now < to } else { now >= from || now < to }
    }

    pub fn is_night_in(&self, tz: &jiff::tz::TimeZone) -> bool {
        self.is_night_at(jiff::Timestamp::now(), tz)
    }

    /// Сейчас ночь по расписанию (интервал может переходить через полночь).
    pub fn is_night(&self) -> bool {
        let tz = jiff::tz::TimeZone::get(&self.timezone).unwrap_or(jiff::tz::TimeZone::UTC);
        self.is_night_in(&tz)
    }

    pub fn profile_for_wake(&self, wake_key: &str) -> Option<Profile> {
        let key = wake_key.trim();
        if key.is_empty() {
            return None;
        }
        self.profiles
            .iter()
            .find(|p| p.wake_words.iter().any(|w| w == key))
            .cloned()
    }

    /// Кто на что отзывается, одним словом для панели. Свой набор слов — `custom`.
    pub fn names_mode(&self) -> &'static str {
        let has = |word| self.has_profile_wake(word);
        let named = has("jarvis") || self.has_own_wake_word();
        match (self.alice_deaf, has("yandex"), has("alice")) {
            _ if !named => "custom",
            (false, true, _) => "together",
            (false, false, _) => "separate",
            (true, false, false) => "jarvis",
            (true, ..) => "custom",
        }
    }

    fn has_own_wake_word(&self) -> bool {
        self.profiles.iter().any(|p| p.wake_words.iter().any(|w| w.starts_with("profile:")))
    }

    /// Раздать имена: `separate` — «Алиса» у Алисы, «Джарвис» у Джарвиса; `together` — у Джарвиса ещё
    /// и «Яндекс»; `jarvis` — только «Джарвис», а Алиса не слышит.
    pub fn set_names_mode(&mut self, mode: &str) -> bool {
        if !["separate", "together", "jarvis"].contains(&mode) {
            return false;
        }
        self.alice_deaf = mode == "jarvis";
        let active = self.active_profile_ref().map(|p| p.id.clone()).unwrap_or_default();
        if !self.has_profile_wake("jarvis") && !self.has_own_wake_word() {
            self.give_wake_word(&active, "jarvis");
        }
        let owner = self.profile_for_wake("jarvis").map_or(active, |p| p.id);
        for p in &mut self.profiles {
            p.wake_words.retain(|w| w != "alice" && (mode == "together" || w != "yandex"));
        }
        if mode == "together" {
            self.give_wake_word(&owner, "yandex");
        }
        true
    }

    fn give_wake_word(&mut self, id: &str, word: &str) {
        if !self.has_profile_wake(word)
            && let Some(p) = self.profiles.iter_mut().find(|p| p.id == id)
        {
            p.wake_words.push(word.into());
        }
    }

    pub fn has_profile_wake(&self, wake_key: &str) -> bool {
        let key = wake_key.trim();
        !key.is_empty()
            && self
                .profiles
                .iter()
                .any(|p| p.wake_words.iter().any(|w| w == key))
    }

    /// Подсветка указанного ассистента с общим выключателем и ночным режимом.
    pub fn led_for_profile_in(&self, p: Option<&Profile>, tz: &jiff::tz::TimeZone) -> LedSettings {
        let mut l = self.led.clone();
        if let Some(p) = p.and_then(|p| p.led.as_ref()) {
            // Яркость кольца общая для колонки, у ассистента — только цвет.
            l.listening = p.listening.clone();
            l.thinking = p.thinking.clone();
            l.speaking = p.speaking.clone();
            if l.style.is_empty() && !p.style.is_empty() {
                l.style = p.style.clone();
            }
        }
        if l.style.is_empty() {
            l.style = "builtin".into();
        }
        if self.is_night_in(tz) {
            l.brightness = l.brightness.min(self.night.bright);
            l.music_brightness = l.music_brightness.min(self.night.bright);
        }
        l
    }

    /// Кольцо, громкость и смену трека показывает Алиса, когда она запущена.
    pub fn alice_draws(&self) -> bool {
        self.led.alice_animations && !self.standalone_no_alice
    }

    /// Подсветка активного ассистента с общим выключателем.
    pub fn led_for(&self) -> LedSettings {
        let tz = jiff::tz::TimeZone::get(&self.timezone).unwrap_or(jiff::tz::TimeZone::UTC);
        self.led_for_profile_in(self.active_profile_ref(), &tz)
    }

    /// Настройка голоса до ночного ограничения и усиления конкретного движка.
    /// Если у ассистента нет своего уровня, меняем общий, сохраняя наследование.
    pub fn voice_volume_target(&self, dialog: Option<&str>) -> (&str, i64) {
        let profile = dialog.and_then(|id| self.profiles.iter().find(|p| p.id == id))
            .or_else(|| self.active_profile_ref());
        let level = profile.filter(|p| p.volume > 0).map_or(self.volume, |p| p.volume);
        (profile.map_or("", |p| p.id.as_str()), level)
    }

    pub fn change_voice_volume(&mut self, dialog: Option<&str>, expected: Option<&str>,
                               change: impl FnOnce(i64) -> i64) -> io::Result<i64> {
        let (id, current) = self.voice_volume_target(dialog);
        if expected.is_some_and(|shown| shown != id) {
            return Err(io::Error::other("Профиль сменился. Повторите настройку громкости."));
        }
        let idx = self.profiles.iter().position(|p| p.id == id && p.volume > 0);
        let value = change(current).clamp(10, 100);
        match idx {
            Some(i) => self.profiles[i].volume = value,
            None => self.volume = value,
        }
        Ok(value)
    }

    pub fn voice_volume_for_in(&self, p: Option<&Profile>, tz: &jiff::tz::TimeZone) -> i64 {
        let mut v = self.volume;
        let pv = p.map_or(0, |p| p.volume);
        if pv > 0 {
            v = pv;
        }
        v *= p.map_or(1, Profile::eleven_volume_multiplier);
        if self.is_night_in(tz) {
            v = v.min(self.night.voice);
        }
        v
    }

    pub fn voice_volume_in(&self, tz: &jiff::tz::TimeZone) -> i64 {
        self.voice_volume_for_in(self.active_profile_ref(), tz)
    }

    /// Громкость голоса активного ассистента.
    pub fn voice_volume(&self) -> i64 {
        let tz = jiff::tz::TimeZone::get(&self.timezone).unwrap_or(jiff::tz::TimeZone::UTC);
        self.voice_volume_in(&tz)
    }

    pub fn home_connected(&self, ch: &str) -> bool {
        match ch {
            "yandex" => !self.yandex_token.is_empty(),
            "smartlife" => has_all(&self.tuya, &["endpoint", "refresh_token"]),
            "xiaomi" => has_all(&self.xiaomi, &["user_id", "ssecurity", "service_token"]),
            "homeassistant" => has_all(&self.home_assistant, &["url", "token"]),
            _ => true, // Алиса и Яндекс Музыка — всегда есть
        }
    }

    pub fn use_home(&self, ch: &str) -> bool {
        if ch == "alice" && self.standalone_no_alice {
            return false;
        }
        if !self.home_connected(ch) {
            return false;
        }
        if let Some(v) = self.home_use.get(ch) {
            return *v;
        }
        if ch == "alice" {
            return self.home_via != "jarvis";
        }
        true
    }

    pub fn alice_music_enabled(&self) -> bool {
        if self.standalone_no_alice {
            return false;
        }
        match self.music_source.trim() {
            "alice" => true,
            "" => self.use_home("yandexmusic"),
            _ => false,
        }
    }

    pub fn home_use_state(&self) -> BTreeMap<String, bool> {
        HOME_CHANNELS.iter().map(|ch| (ch.to_string(), self.use_home(ch))).collect()
    }

    fn normalize_music_display(&mut self, model: &str) -> bool {
        if self.led.music_display.supported_on(model) { return false; }
        self.led.music_display = MusicDisplayStyle::default();
        true
    }

    pub fn normalize(&mut self) {
        self.normalize_music_display(crate::hardware::station_model().id);
        self.migrate_wake_words();
        self.migrate_gemini_agent();
    }

    fn migrate_gemini_agent(&mut self) -> bool {
        let mut changed = false;
        for p in &mut self.profiles {
            let trimmed = p.gemini_agent_id.trim();
            if let Some(rest) = trimmed.strip_prefix("agent:") {
                p.gemini_agent_id = rest.trim().to_string();
                changed = true;
            }
            if p.gemini_agent_id.trim() == "deep-research-pro-preview-12-2025" {
                p.gemini_agent_id = "gemini-3.8-flash".into();
                changed = true;
            }
        }
        changed
    }

    fn migrate_wake_words(&mut self) -> bool {
        let mut changed = false;
        for p in &mut self.profiles {
            changed |= p.normalize_wake_words();
        }
        let mut seen = std::collections::BTreeSet::new();
        for p in &mut self.profiles {
            let before_len = p.wake_words.len();
            p.wake_words.retain(|w| seen.insert(w.clone()));
            changed |= p.wake_words.len() != before_len;
        }
        if !self.wake_words_migrated {
            let sw = self.standalone_wake.trim().to_ascii_lowercase();
            let want_jarvis = !self.standalone_no_alice || sw != "alice";
            let want_alice = self.standalone_no_alice && matches!(sw.as_str(), "alice" | "both");
            if let Some(idx) = self
                .profiles
                .iter()
                .position(|p| p.id == self.active)
                .or_else(|| (!self.profiles.is_empty()).then_some(0))
            {
                if want_jarvis && !self.has_profile_wake("jarvis") {
                    self.profiles[idx].wake_words.push("jarvis".into());
                }
                if want_alice && !self.has_profile_wake("alice") {
                    self.profiles[idx].wake_words.push("alice".into());
                }
            }
            self.standalone_wake.clear();
            self.wake_words_migrated = true;
            changed = true;
        } else if !self.standalone_wake.is_empty() {
            self.standalone_wake.clear();
            changed = true;
        }
        changed
    }

    /// ElevenLabsKey = первый ключ с квотой; если отдыхают все — тот, что освободится раньше.
    fn pick_eleven(&mut self) {
        if self.eleven_keys.is_empty() {
            self.elevenlabs_key.clear();
            return;
        }
        let now = jiff::Timestamp::now().as_second();
        let mut best = 0;
        for (i, k) in self.eleven_keys.iter().enumerate() {
            if !(k.until != 0 && now < k.until) {
                self.elevenlabs_key = k.key.clone();
                return;
            }
            if k.until < self.eleven_keys[best].until {
                best = i;
            }
        }
        self.elevenlabs_key = self.eleven_keys[best].key.clone();
    }

    fn add_eleven_key(&mut self, key: &str) {
        if self.eleven_keys.iter().any(|k| k.key == key) {
            return;
        }
        self.eleven_keys.push(ElevenKey { key: key.into(), ..Default::default() });
        self.pick_eleven();
    }
}

struct Hot {
    wake_enabled: AtomicBool,
    wake_interrupt: AtomicBool,
    voice_barge_in: AtomicBool,
    whisper_reply: AtomicBool,
    echo_raw_mic: AtomicBool,
    alice_wake_channels: AtomicBool,
    alice_deaf: AtomicBool,
    mic_boost_db: AtomicI64,
    mic_gain_db: AtomicI64,
    wake_sensitivity: AtomicI64,
    wake_sensitivity_music: AtomicI64,
    wake_sensitivity_reply: AtomicI64,
    train_mode: AtomicBool,
    train_voice_review: AtomicBool,
    train_limit_mb: AtomicI64,
    tz: RwLock<jiff::tz::TimeZone>,
    dialog_profile: RwLock<Option<String>>,
    /// Кто сейчас говорит в этом разговоре (по голосу), для личной памяти и подсказок модели.
    dialog_speaker: RwLock<Option<crate::bio::SpeakerMatch>>,
    /// Характер человека, который действует в открытом разговоре (id), или пусто.
    dialog_character: RwLock<String>,
    /// Идёт голосовой разговор по слову активации: в режиме «по людям» неузнанный голос = гость без памяти.
    dialog_voice_active: AtomicBool,
}

impl Hot {
    fn parse_tz(name: &str) -> jiff::tz::TimeZone {
        jiff::tz::TimeZone::get(name).unwrap_or(jiff::tz::TimeZone::UTC)
    }

    fn new(s: &Settings) -> Self {
        Self {
            wake_enabled: AtomicBool::new(s.wake_enabled),
            wake_interrupt: AtomicBool::new(s.wake_interrupt),
            voice_barge_in: AtomicBool::new(s.voice_barge_in),
            whisper_reply: AtomicBool::new(s.whisper_reply),
            echo_raw_mic: AtomicBool::new(s.echo_raw_mic),
            alice_wake_channels: AtomicBool::new(s.alice_wake_channels),
            alice_deaf: AtomicBool::new(s.alice_deaf),
            mic_boost_db: AtomicI64::new(s.mic_boost_db),
            mic_gain_db: AtomicI64::new(s.mic_gain_db),
            wake_sensitivity: AtomicI64::new(s.wake_sensitivity),
            wake_sensitivity_music: AtomicI64::new(s.wake_sensitivity_music),
            wake_sensitivity_reply: AtomicI64::new(s.wake_sensitivity_reply),
            train_mode: AtomicBool::new(s.train_mode),
            train_voice_review: AtomicBool::new(s.train_voice_review),
            train_limit_mb: AtomicI64::new(s.train_limit_mb),
            tz: RwLock::new(Self::parse_tz(&s.timezone)),
            dialog_profile: RwLock::new(None),
            dialog_speaker: RwLock::new(None),
            dialog_character: RwLock::new(String::new()),
            dialog_voice_active: AtomicBool::new(false),
        }
    }

    fn sync(&self, s: &Settings) {
        self.wake_enabled.store(s.wake_enabled, Ordering::Relaxed);
        self.wake_interrupt.store(s.wake_interrupt, Ordering::Relaxed);
        self.voice_barge_in.store(s.voice_barge_in, Ordering::Relaxed);
        self.whisper_reply.store(s.whisper_reply, Ordering::Relaxed);
        self.echo_raw_mic.store(s.echo_raw_mic, Ordering::Relaxed);
        self.alice_wake_channels.store(s.alice_wake_channels, Ordering::Relaxed);
        self.alice_deaf.store(s.alice_deaf, Ordering::Relaxed);
        self.mic_boost_db.store(s.mic_boost_db, Ordering::Relaxed);
        self.mic_gain_db.store(s.mic_gain_db, Ordering::Relaxed);
        self.wake_sensitivity.store(s.wake_sensitivity, Ordering::Relaxed);
        self.wake_sensitivity_music.store(s.wake_sensitivity_music, Ordering::Relaxed);
        self.wake_sensitivity_reply.store(s.wake_sensitivity_reply, Ordering::Relaxed);
        self.train_mode.store(s.train_mode, Ordering::Relaxed);
        self.train_voice_review.store(s.train_voice_review, Ordering::Relaxed);
        self.train_limit_mb.store(s.train_limit_mb, Ordering::Relaxed);
        *self.tz.write().unwrap() = Self::parse_tz(&s.timezone);
    }
}

/// Хранилище настроек: читать можно без гонок (копия), менять — через update().
#[derive(Clone)]
pub struct Store {
    inner: Arc<RwLock<Settings>>,
    path: Arc<PathBuf>,
    hot: Arc<Hot>,
    secrets: crate::secrets::SecretBox,
}

impl Store {
    pub fn open(path: impl AsRef<Path>) -> io::Result<Store> {
        let path = path.as_ref().to_path_buf();
        let data_dir = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
        let secrets = crate::secrets::SecretBox::open(data_dir)?;
        let data = match fs::read(&path) {
            Ok(d) => Some(d),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        let Some(data) = data else {
            let s = Settings { vol_scale: 2, ..Default::default() }; // новая установка — сразу в новой шкале громкости
            let hot = Arc::new(Hot::new(&s));
            let st = Store { inner: Arc::new(RwLock::new(s)), path: Arc::new(path), hot, secrets };
            st.save(&st.inner.read().unwrap())?;
            st.apply_seed()?;
            return Ok(st);
        };
        let mut raw: serde_json::Value = serde_json::from_slice(&data).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let mut dirty = crate::secrets::to_seal(data_dir, &raw);
        let failed = secrets.decrypt_json(&mut raw);
        if failed > 0 {
            log::warn!("секреты: {failed} значений не расшифровано в {}, их придётся ввести заново", path.display());
            dirty = true;
        }
        let mut s: Settings = serde_json::from_value(raw).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        dirty |= migrate(&mut s);
        if s.auto_once < 1 || !contains(&data, b"\"auto_once\"") {
            // автообновление теперь по умолчанию: один раз включаем и тем, кто ставил раньше
            s.update_check = true;
            s.update_auto = true;
            s.auto_once = 1;
            dirty = true;
        }
        let hot = Arc::new(Hot::new(&s));
        let st = Store { inner: Arc::new(RwLock::new(s)), path: Arc::new(path), hot, secrets };
        if dirty {
            st.save(&st.inner.read().unwrap())?;
        }
        st.apply_seed()?;
        Ok(st)
    }

    pub fn wake_enabled(&self) -> bool { self.hot.wake_enabled.load(Ordering::Relaxed) }
    pub fn wake_interrupt(&self) -> bool { self.hot.wake_interrupt.load(Ordering::Relaxed) }
    pub fn voice_barge_in(&self) -> bool { self.hot.voice_barge_in.load(Ordering::Relaxed) }
    pub fn whisper_reply(&self) -> bool { self.hot.whisper_reply.load(Ordering::Relaxed) }
    pub fn echo_raw_mic(&self) -> bool { self.hot.echo_raw_mic.load(Ordering::Relaxed) }
    pub fn alice_wake_channels(&self) -> bool { self.hot.alice_wake_channels.load(Ordering::Relaxed) }
    pub fn alice_deaf(&self) -> bool { self.hot.alice_deaf.load(Ordering::Relaxed) }
    pub fn mic_boost_db(&self) -> i64 { self.hot.mic_boost_db.load(Ordering::Relaxed) }
    pub fn mic_gain_db(&self) -> i64 { self.hot.mic_gain_db.load(Ordering::Relaxed) }
    /// Стандартная тема панели — ответ голосом. Свои темы остаются в списке.
    pub fn reset_panel_theme(&self) -> &'static str {
        if self.with(|s| matches!(s.panel.theme.active.as_str(), "" | "default") && s.panel.theme.overrides.is_empty()) {
            return "У панели и так стандартная тема.";
        }
        let saved = self.update(|s| {
            s.panel.theme.active = "default".into();
            s.panel.theme.overrides.clear();
            s.panel.theme.revision = s.panel.theme.revision.saturating_add(1);
            Ok::<(), std::io::Error>(())
        });
        if saved.is_ok() { "Вернул панели стандартную тему." } else { "Не получилось сохранить тему." }
    }
    pub fn wake_sensitivity(&self) -> i64 { self.hot.wake_sensitivity.load(Ordering::Relaxed) }
    pub fn wake_sensitivity_music(&self) -> i64 { self.hot.wake_sensitivity_music.load(Ordering::Relaxed) }
    pub fn wake_sensitivity_reply(&self) -> i64 { self.hot.wake_sensitivity_reply.load(Ordering::Relaxed) }
    pub fn train_mode(&self) -> bool { self.hot.train_mode.load(Ordering::Relaxed) }
    pub fn train_voice_review(&self) -> bool { self.hot.train_voice_review.load(Ordering::Relaxed) }
    pub fn train_limit_mb(&self) -> i64 { self.hot.train_limit_mb.load(Ordering::Relaxed) }
    pub fn timezone(&self) -> jiff::tz::TimeZone { self.hot.tz.read().unwrap().clone() }
    pub fn now(&self) -> jiff::Zoned { jiff::Timestamp::now().to_zoned(self.timezone()) }
    pub fn is_night(&self) -> bool {
        let tz = self.timezone();
        self.with(|s| s.is_night_in(&tz))
    }
    pub fn set_dialog_profile(&self, id: Option<String>) {
        if id.is_none() {
            *self.hot.dialog_speaker.write().unwrap() = None;
            self.hot.dialog_character.write().unwrap().clear();
            self.hot.dialog_voice_active.store(false, Ordering::Release);
        }
        *self.hot.dialog_profile.write().unwrap() = id;
    }

    pub fn set_dialog_voice_active(&self, active: bool) {
        self.hot.dialog_voice_active.store(active, Ordering::Release);
    }

    pub fn dialog_voice_active(&self) -> bool {
        self.hot.dialog_voice_active.load(Ordering::Acquire)
    }

    pub fn dialog_profile_id(&self) -> Option<String> {
        self.hot.dialog_profile.read().unwrap().clone()
    }

    pub fn set_dialog_speaker(&self, speaker: Option<crate::bio::SpeakerMatch>) {
        *self.hot.dialog_speaker.write().unwrap() = speaker;
    }

    pub fn dialog_speaker(&self) -> Option<crate::bio::SpeakerMatch> {
        self.hot.dialog_speaker.read().unwrap().clone()
    }

    pub fn set_dialog_character(&self, character: String) {
        *self.hot.dialog_character.write().unwrap() = character;
    }

    pub fn dialog_character(&self) -> String {
        self.hot.dialog_character.read().unwrap().clone()
    }

    pub fn voice_volume(&self) -> i64 {
        let tz = self.timezone();
        let dialog_id = self.dialog_profile_id();
        self.with(|s| {
            let prof = dialog_id
                .as_deref()
                .and_then(|id| s.profiles.iter().find(|p| p.id == id))
                .or_else(|| s.active_profile_ref());
            s.voice_volume_for_in(prof, &tz)
        })
    }
    pub fn led_for(&self) -> LedSettings {
        let tz = self.timezone();
        let dialog_id = self.dialog_profile_id();
        self.with(|s| {
            let prof = dialog_id
                .as_deref()
                .and_then(|id| s.profiles.iter().find(|p| p.id == id))
                .or_else(|| s.active_profile_ref());
            s.led_for_profile_in(prof, &tz)
        })
    }

    /// Копия настроек.
    pub fn get(&self) -> Settings {
        self.inner.read().unwrap().clone()
    }

    /// Прочитать часть настроек без копии всего (то, что нужно часто: каждый кадр микрофона).
    pub fn with<R>(&self, f: impl FnOnce(&Settings) -> R) -> R {
        f(&self.inner.read().unwrap())
    }

    /// Изменить и сохранить. Ошибка в f — изменения откатываются.
    pub fn update<E: From<io::Error>>(&self, f: impl FnOnce(&mut Settings) -> Result<(), E>) -> Result<(), E> {
        let mut g = self.inner.write().unwrap();
        let mut next = g.clone();
        f(&mut next)?;
        self.save(&next)?;
        self.hot.sync(&next);
        *g = next;
        Ok(())
    }

    /// Записать те же настройки ещё раз: на диске ключи станут открытыми или зашифрованными, смотря что сейчас нужно.
    pub fn resave(&self) {
        if let Err(e) = self.save(&self.inner.write().unwrap()) {
            log::warn!("настройки: {e}");
        }
    }

    fn save(&self, s: &Settings) -> io::Result<()> {
        let mut value = serde_json::to_value(s).map_err(io::Error::other)?;
        self.secrets.encrypt_json(&mut value);
        let data = serde_json::to_vec_pretty(&value).map_err(io::Error::other)?;
        if let Some(dir) = self.path.parent() {
            fs::create_dir_all(dir)?;
        }
        write_atomic(&self.path, &data, 0o600)
    }

    /// Начальные настройки от установщика (seed.json рядом с settings.json): один раз, потом файл удаляется.
    fn apply_seed(&self) -> io::Result<()> {
        let path = self.path.with_file_name("seed.json");
        let data = match fs::read(&path) {
            Ok(data) => data,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
        };
        #[derive(Deserialize, Default)]
        #[serde(default)]
        struct Seed {
            password_hash: String,
            openai_key: String,
            vless: String,
            timezone: String,
            yandex_token: String,
            elevenlabs_key: String,
            city: String,
            prompts: Vec<Prompt>,
            active_prompt: String,
            profile: Option<Profile>,
        }
        let seed: Seed = serde_json::from_slice(&data)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "Некорректный seed.json"))?;
        self.update(|s| {
            if !seed.password_hash.is_empty() && seed.password_hash != s.password_hash {
                s.password_hash = seed.password_hash.clone();
                s.session_key = rand_hex(32);
            }
            let set = |dst: &mut String, v: &str| {
                if !v.is_empty() {
                    *dst = v.into()
                }
            };
            set(&mut s.openai_key, &seed.openai_key);
            set(&mut s.vless, &seed.vless);
            set(&mut s.timezone, &seed.timezone);
            set(&mut s.yandex_token, &seed.yandex_token);
            set(&mut s.city, &seed.city);
            if !seed.elevenlabs_key.is_empty() {
                s.add_eleven_key(&seed.elevenlabs_key);
            }
            for np in &seed.prompts {
                let mut found = false;
                for p in s.prompts.iter_mut().filter(|p| p.name == np.name) {
                    p.text = np.text.clone();
                    found = true;
                }
                if !found && !np.name.is_empty() && !np.text.is_empty() {
                    s.prompts.push(Prompt { id: format!("c{}", rand_hex(4)), name: np.name.clone(), text: np.text.clone() });
                }
            }
            let active = s.active.clone();
            if let Some(sp) = &seed.profile {
                for p in s.profiles.iter_mut().filter(|p| p.id == active) {
                    let mut np = sp.clone();
                    np.id = p.id.clone();
                    np.color = np.color.max(1);
                    if np.prompt.is_empty() {
                        np.prompt = p.prompt.clone();
                    }
                    *p = np;
                }
            }
            if !seed.active_prompt.is_empty() {
                if let Some(c) = s.prompts.iter().find(|c| c.name == seed.active_prompt).map(|c| c.id.clone()) {
                    for p in s.profiles.iter_mut().filter(|p| p.id == active) {
                        p.prompt = c.clone();
                    }
                }
            }
            Ok::<(), io::Error>(())
        })?;
        jarvis_station::sync_dir(path.parent().unwrap_or(Path::new(".")))?;
        fs::remove_file(path)
    }
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

/// Переносы старых форматов. true — файл надо переписать.
/// Пределы усиления микрофона в дБ: для ИИ тихую речь без +5 дБ распознаёт хуже,
/// общее усиление выше +42 дБ уже только шумит.
pub const MIC_BOOST_DB: (i64, i64) = (5, 24);
pub const MIC_GAIN_DB: (i64, i64) = (0, 42);

fn migrate(s: &mut Settings) -> bool {
    let mut dirty = crate::chatgpt_accounts::ensure(s);
    // Восстановление из архива и ручная правка файла не проходят через API панели.
    let saved_sound = s.sound.clone();
    if let Err(why) = s.sound.check() {
        log::warn!("неверные настройки звука при загрузке: {why}");
        s.sound = SoundSettings::default();
    }
    dirty |= s.sound != saved_sound;
    dirty |= s.normalize_music_display(crate::hardware::station_model().id);
    let boost = s.mic_boost_db.clamp(MIC_BOOST_DB.0, MIC_BOOST_DB.1);
    if boost != s.mic_boost_db {
        s.mic_boost_db = boost;
        dirty = true;
    }
    if s.session_key.is_empty() {
        s.session_key = rand_hex(32);
    }
    if !s.place_moved {
        // город и пояс общие — у колонки; берём те, что были у активного ассистента
        if let Some(p) = s.profiles.iter().find(|p| p.id == s.active) {
            if !p.timezone.is_empty() {
                s.timezone = p.timezone.clone();
            }
            if !p.city.is_empty() {
                s.city = p.city.clone();
            }
        }
        s.place_moved = true;
        dirty = true;
    }
    if s.eleven_keys.is_empty() && !s.elevenlabs_key.is_empty() {
        s.eleven_keys = vec![ElevenKey { key: s.elevenlabs_key.clone(), ..Default::default() }];
        dirty = true;
    }
    s.pick_eleven();
    if s.gemini_keys.is_empty() && !s.gemini_key.is_empty() {
        s.gemini_keys = vec![s.gemini_key.clone()];
    }
    let (vol, city, tz, led) = (s.volume, s.city.clone(), s.timezone.clone(), s.led.clone());
    for p in &mut s.profiles {
        p.fill_defaults(vol, &city, &tz, &led);
    }
    if !s.gemini4_added {
        for p in &mut s.profiles {
            add_gemini4(p);
        }
        s.gemini4_added = true;
        dirty = true;
    }
    if s.vol_scale < 2 {
        // новая шкала громкости голоса: прежние 100% стали 50%, звучит так же, а выше — запас ×2
        s.volume = (s.volume / 2).max(5);
        for p in &mut s.profiles {
            p.volume = (p.volume / 2).max(5);
        }
        s.night.voice = (s.night.voice / 2).max(5);
        s.vol_scale = 2;
        dirty = true;
    }
    if s.migrate_wake_words() {
        dirty = true;
    }
    if s.migrate_gemini_agent() {
        dirty = true;
    }
    dirty
}

/// Поставить Gemini 4 Live первой среди моделей Gemini профиля (прежние остаются запасными).
fn add_gemini4(p: &mut Profile) {
    const V4: &str = crate::gemini_pool::DEFAULT_LIVE_MODEL;
    let gemini = p.engine == "gemini" && !p.is_classic();
    if p.gemini_models.is_empty() {
        if !gemini {
            return;
        }
        let old = p.live_model.trim();
        p.gemini_models = if old.is_empty() || old == V4 { vec![V4.into()] } else { vec![V4.into(), old.into()] };
    } else if !p.gemini_models.iter().any(|m| m == V4) {
        p.gemini_models.insert(0, V4.into());
    }
    if gemini {
        p.live_model = V4.into();
    }
}

/// Тип из файла через общее дерево JSON. Напрямую serde собирает разбор каждого типа отдельно для файла,
/// тела запроса и `Value`, а так на всё хватает одной копии: ядро меньше на десятки килобайт.
pub(crate) fn read_tree<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Option<T> {
    serde_json::from_slice::<Value>(bytes).ok().and_then(|v| serde_json::from_value(v).ok())
}

/// То же для поля: `#[serde(deserialize_with = "by_tree")]`.
pub(crate) fn by_tree<'de, D: serde::Deserializer<'de>, T: serde::de::DeserializeOwned>(d: D) -> Result<T, D::Error> {
    serde_json::from_value(Value::deserialize(d)?).map_err(serde::de::Error::custom)
}

/// Записать файл атомарно: временный файл рядом, потом rename.
pub fn write_atomic(path: &Path, data: &[u8], mode: u32) -> io::Result<()> {
    let tmp = path.with_extension(format!(
        "{}tmp",
        path.extension().map(|e| format!("{}.", e.to_string_lossy())).unwrap_or_default()
    ));
    {
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(mode);
        }
        #[cfg(not(unix))]
        let _ = mode;
        use io::Write;
        let mut f = opts.open(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
    }
    fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn brightness_calibration_settings_roundtrip() {
        let mut led = default_led();
        // Без калибровки поле не пишется: старые настройки не меняются.
        assert!(!serde_json::to_string(&led).unwrap().contains("brightness_calibration"));
        led.brightness_calibration = BrightnessCalibration { dark: Some(0.0), bright: Some(1.7) };
        let json = serde_json::to_string(&led).unwrap();
        let back: LedSettings = serde_json::from_str(&json).unwrap();
        assert_eq!(back.brightness_calibration, led.brightness_calibration);
        // Одна точка сохраняется как промежуточное состояние.
        let partial: LedSettings = serde_json::from_str(
            r#"{"brightness_calibration":{"dark":0.5}}"#,
        ).unwrap();
        assert_eq!(partial.brightness_calibration.dark, Some(0.5));
        assert_eq!(partial.brightness_calibration.bright, None);
    }

    #[test]
    fn seed_survives_parse_and_write_errors_and_replays_idempotently() {
        let dir = std::env::temp_dir().join(format!("jarvis-seed-{}", rand_hex(6)));
        let settings = dir.join("settings.json");
        let seed = dir.join("seed.json");
        let store = Store::open(&settings).unwrap();
        fs::write(&seed, b"{").unwrap();
        assert_eq!(store.apply_seed().unwrap_err().kind(), io::ErrorKind::InvalidData);
        assert_eq!(fs::read(&seed).unwrap(), b"{");

        let bytes = br#"{"city":"Test City","password_hash":"test-hash"}"#;
        fs::write(&seed, bytes).unwrap();
        let blocked = dir.join("settings.json.tmp");
        fs::create_dir(&blocked).unwrap();
        assert!(store.apply_seed().is_err());
        assert_eq!(fs::read(&seed).unwrap(), bytes);
        fs::remove_dir(blocked).unwrap();
        store.apply_seed().unwrap();
        assert!(!seed.exists());
        let key = store.get().session_key;
        fs::write(&seed, bytes).unwrap();
        let restored = Store::open(settings).unwrap().get();
        assert_eq!(restored.city, "Test City");
        assert_eq!(restored.session_key, key);
        assert!(!seed.exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn keeps_unknown_fields() {
        let dir = std::env::temp_dir().join(format!("jarvis-st-{}", rand_hex(4)));
        fs::create_dir_all(&dir).unwrap();
        let p = dir.join("settings.json");
        fs::write(&p, r#"{"auto_once":1,"place_moved":true,"vol_scale":2,"live_voices":null,"vpn":null,"youtube_refresh":"x","chatgpt":{"plan":"plus"},"profiles":[{"id":"p1","name":"Д","volume":30,"future":1}],"active":"p1"}"#).unwrap();
        let st = Store::open(&p).unwrap();
        st.update(|s| {
            s.volume = 33;
            Ok::<(), io::Error>(())
        })
        .unwrap();
        let raw = fs::read_to_string(&p).unwrap();
        assert!(!raw.contains("\"plus\""), "аккаунт chatgpt зашифрован на диске");
        let v = crate::secrets::read_decrypted(&dir, &p).unwrap();
        assert_eq!(v["youtube_refresh"], "x");
        assert_eq!(v["chatgpt"]["plan"], "plus");
        assert_eq!(v["profiles"][0]["future"], 1);
        assert_eq!(v["volume"], 33);
        assert_eq!(v["profiles"][0]["volume"], 30);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn legacy_plaintext_secrets_migrate_on_open() {
        let dir = std::env::temp_dir().join(format!("jarvis-st-{}", rand_hex(4)));
        fs::create_dir_all(&dir).unwrap();
        let p = dir.join("settings.json");
        fs::write(&p, r#"{"openai_key":"sk-legacy","session_key":"sess-legacy","chatgpt":{"access":"tok-legacy"}}"#).unwrap();
        let first = Store::open(&p).unwrap();
        assert_eq!(first.get().openai_key, "sk-legacy");
        assert_eq!(first.get().session_key, "sess-legacy");
        let raw = fs::read_to_string(&p).unwrap();
        for secret in ["sk-legacy", "sess-legacy", "tok-legacy"] {
            assert!(!raw.contains(secret), "секрет остался открытым: {secret}");
        }
        let reopened = Store::open(&p).unwrap().get();
        assert_eq!(reopened.openai_key, "sk-legacy");
        assert_eq!(reopened.session_key, "sess-legacy");
        assert_eq!(reopened.chatgpt["access"], "tok-legacy");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn gemini4_added_once_in_front() {
        let mut s = Settings::default();
        s.profiles = vec![
            Profile { engine: "gemini".into(), mode: "live".into(), live_model: "gemini-3.8-live".into(),
                gemini_models: vec!["gemini-3.8-live".into(), "gemini-3.1-flash-live-preview".into()], ..Default::default() },
            Profile { engine: "gemini".into(), mode: "live".into(), live_model: "gemini-3.8-live".into(), ..Default::default() },
            Profile { engine: "chatgpt".into(), mode: "live".into(), ..Default::default() },
        ];
        assert!(migrate(&mut s));
        assert_eq!(s.profiles[0].gemini_models, ["gemini-4-live", "gemini-3.8-live", "gemini-3.1-flash-live-preview"]);
        assert_eq!(s.profiles[0].live_model, "gemini-4-live");
        assert_eq!(s.profiles[1].gemini_models, ["gemini-4-live", "gemini-3.8-live"]);
        assert!(s.profiles[2].gemini_models.is_empty());
        // сняли галочку — повторно не добавляем
        s.profiles[0].gemini_models.remove(0);
        migrate(&mut s);
        assert_eq!(s.profiles[0].gemini_models, ["gemini-3.8-live", "gemini-3.1-flash-live-preview"]);
    }

    #[test]
    fn orion_tuning_import_respects_model() {
        use MusicDisplayStyle::*;
        let mut s = Settings::default();
        for model in ["midi", "mini3pro", "station2", "unknown"] {
            for style in [OrionSpectrum, OrionColumns, OrionMirror, OrionPulse, OrionWave] {
                s.led.music_display = style;
                assert!(!s.normalize_music_display("station3"));
                assert_eq!(s.led.music_display, style);
                assert!(s.normalize_music_display(model));
                assert_eq!(s.led.music_display, Bars);
                assert!(!s.normalize_music_display(model));
            }
            for style in [Off, Bars, Eyes, Title, Elapsed, Remaining] {
                s.led.music_display = style;
                assert!(!s.normalize_music_display(model));
                assert_eq!(s.led.music_display, style);
            }
        }
    }

    #[test]
    fn migrates_volume_scale() {
        let mut s: Settings = serde_json::from_str(r#"{"volume":80,"profiles":[{"id":"p1","volume":60}],"active":"p1","night":{"voice":20}}"#).unwrap();
        assert!(migrate(&mut s));
        assert_eq!((s.volume, s.profiles[0].volume, s.night.voice, s.vol_scale, s.music_volume), (40, 30, 10, 2, 50));
    }

    #[test]
    fn reminders_repeat_until_switched_off() {
        let old: Settings = serde_json::from_str("{}").unwrap();
        assert!(old.reminder_repeat && Settings::default().reminder_repeat, "в старых настройках всё как раньше");
        assert!(!serde_json::from_str::<Settings>(r#"{"reminder_repeat":false}"#).unwrap().reminder_repeat);
    }

    #[test]
    fn alice_duck_defaults_for_old_settings() {
        let s: Settings = serde_json::from_str(r#"{"volume":40,"music_volume":30}"#).unwrap();
        assert!(s.alice_duck);
        assert_eq!(s.alice_duck_db, 14);
        let s: Settings = serde_json::from_str(r#"{"alice_duck":false,"alice_duck_db":20}"#).unwrap();
        assert!(!s.alice_duck);
        assert_eq!(s.alice_duck_db, 20);
        let d = Settings::default();
        assert!(d.alice_duck && d.alice_duck_db == DEFAULT_ALICE_DUCK_DB);
    }

    #[test]
    fn raises_ai_mic_boost_to_minimum() {
        let mut s: Settings = serde_json::from_str(r#"{"mic_boost_db":0}"#).unwrap();
        assert!(migrate(&mut s));
        assert_eq!(s.mic_boost_db, 5);
        assert_eq!(Settings::default().mic_boost_db, 5);
    }

    #[test]
    fn sound_limits_apply_when_loading_saved_settings() {
        let mut s = Settings::default();
        s.sound.bands = Some([500; 9]);
        s.sound.night_bass = -300;
        s.sound.voice = [-90, 90, 1];
        migrate(&mut s);
        assert_eq!(s.eq_bands(), [12; 9]);
        assert_eq!(s.sound.night_bass, 0);
        assert_eq!(s.sound.voice, [-8, 8, 1]);
        s.sound.level = "unknown".into();
        migrate(&mut s);
        assert_eq!(s.sound, SoundSettings::default());
    }

    #[test]
    fn night_window() {
        assert_eq!(hhmm("23:05"), Some(23 * 60 + 5));
        assert_eq!(hhmm("24:00"), None);
    }

    #[test]
    fn lamp_schedule_window_crosses_midnight() {
        let at = |h, m| jiff::civil::date(2026, 12, 29).at(h, m, 0, 0).to_zoned(jiff::tz::TimeZone::UTC).unwrap();
        let mut l = LampSchedule::default();
        assert_eq!(l.inside(&at(23, 0)), None);
        l.enabled = true;
        assert_eq!([at(21, 59), at(22, 0), at(3, 0), at(6, 59), at(7, 0)].map(|t| l.inside(&t)),
            [Some(false), Some(true), Some(true), Some(true), Some(false)]);
        l.to = "22:00".into();
        assert_eq!(l.inside(&at(23, 0)), None);
    }

    #[test]
    fn gemini_and_grok_live_profiles_drop_openai_text_model() {
        let mut s: Settings = serde_json::from_str(
            r#"{"profiles":[
                {"id":"g","mode":"live","engine":"gemini","live_model":"gemini-4-live","llm_model":"gpt-6-luna","backend_model":"gpt-6-luna"},
                {"id":"x","mode":"live","engine":"grok","llm_model":"gpt-6-luna"},
                {"id":"o","mode":"live","engine":"openai","llm_model":"gpt-6-luna","backend_model":"gpt-6-luna"},
                {"id":"t","mode":"live","engine":"gemini","llm_model":"gemini-3.5-flash"},
                {"id":"p","mode":"live","engine":"gemini","llm_plugin":"openrouter-lua","llm_model":"gpt-6-luna"}
            ]}"#,
        )
        .unwrap();
        migrate(&mut s);
        let model = |id: &str| s.profiles.iter().find(|p| p.id == id).unwrap().effective_llm_model().to_string();
        assert_eq!(model("g"), "");
        assert_eq!(model("x"), "");
        assert_eq!(model("o"), "gpt-6-luna");
        assert_eq!(model("t"), "gemini-3.5-flash");
        assert_eq!(model("p"), "gpt-6-luna");
    }

    #[test]
    fn classic_profile_migration_and_custom_pipeline_preservation() {
        let mut legacy: Settings = serde_json::from_str(
            r#"{"profiles":[{"id":"p1","mode":"classic","engine":"elevenlabs","backend_model":"gpt-6-sol","llm_plugin":"openrouter-lua"}]}"#,
        )
        .unwrap();
        migrate(&mut legacy);
        let lp = &legacy.profiles[0];
        assert!(lp.is_classic());
        assert_eq!(lp.effective_stt_engine(), "elevenlabs");
        assert_eq!(lp.effective_tts_engine(), "elevenlabs");
        assert_eq!(lp.effective_llm_engine(), "openrouter-lua");
        // Плагин сам выбирает модель: backend_model (OpenAI) ему не подставляется.
        assert_eq!(lp.effective_llm_model(), "");
        assert_eq!(lp.tts_model, ELEVEN_DEFAULT_MODEL);

        let mut custom: Settings = serde_json::from_str(
            r#"{"profiles":[{"id":"p2","mode":"classic","engine":"classic","stt_engine":"openai","llm_engine":"gemini","llm_model":"gemini-3.8-flash","tts_engine":"my-tts","tts_model":""}]}"#,
        )
        .unwrap();
        migrate(&mut custom);
        let cp = &custom.profiles[0];
        assert!(cp.is_classic());
        assert_eq!(cp.effective_stt_engine(), "openai");
        assert_eq!(cp.effective_llm_engine(), "gemini");
        assert_eq!(cp.effective_llm_model(), "gemini-3.8-flash");
        assert_eq!(cp.effective_tts_engine(), "my-tts");
        assert_eq!(cp.tts_model, "");
    }

    #[test]
    fn ha_phrase_defaults_to_volume_6_and_find_profile_works() {
        let ph = HaPhrase::default();
        assert_eq!(ph.volume, DEFAULT_HA_PHRASE_VOLUME);
        assert_eq!(ph.volume, 6);
        assert!(ph.respect_night);
        assert!(!ph.chime);

        let mut s = Settings::default();
        s.profiles.push(Profile {
            id: "pc1d".into(),
            name: "ElevenLabs".into(),
            ..Default::default()
        });
        assert_eq!(s.find_profile("").unwrap().id, "p1");
        assert_eq!(s.find_profile("pc1d").unwrap().name, "ElevenLabs");
        assert_eq!(s.find_profile("elevenlabs").unwrap().id, "pc1d");
        assert!(s.find_profile("missing").is_none());
    }

    #[test]
    fn wake_words_migration_preserves_legacy_standalone_and_profile_wakes() {
        let mut s: Settings = serde_json::from_str(
            r#"{"standalone_no_alice":true,"standalone_wake":"both","active":"p1","profiles":[{"id":"p1","name":"Джарвис"},{"id":"p2","name":"Доп","wake_word":"yandex"}]}"#,
        )
        .unwrap();
        assert!(migrate(&mut s));
        assert!(s.wake_words_migrated);
        assert!(s.standalone_wake.is_empty());
        assert_eq!(s.profiles[0].wake_words, ["jarvis", "alice"]);
        assert_eq!(s.profiles[1].wake_words, ["yandex"]);
        assert!(s.profiles[1].wake_word.is_empty());
        assert!(!migrate(&mut s));

        // Если пользователь позже снял все слова, повторная миграция не возвращает "jarvis"
        s.profiles[0].wake_words.clear();
        assert!(!migrate(&mut s));
        assert!(s.profiles[0].wake_words.is_empty());

        // В режиме только Алисы старыйstandalone_wake="alice" не включает "jarvis"
        let mut alice_only: Settings = serde_json::from_str(
            r#"{"standalone_no_alice":true,"standalone_wake":"alice","active":"p1","profiles":[{"id":"p1","name":"Д"}]}"#,
        )
        .unwrap();
        assert!(migrate(&mut alice_only));
        assert_eq!(alice_only.profiles[0].wake_words, ["alice"]);
    }

    #[test]
    fn profile_wake_word_and_dialog_profile_override() {
        let dir = std::env::temp_dir().join(format!("jarvis-dialog-prof-{}", rand_hex(6)));
        fs::create_dir_all(&dir).unwrap();
        let store = Store::open(dir.join("settings.json")).unwrap();
        store.update(|s| {
            s.profiles[0].volume = 35;
            s.profiles[0].led = Some(LedSettings {
                enabled: true,
                brightness: 40,
                listening: "#111111".into(),
                thinking: "#222222".into(),
                speaking: "#333333".into(),
                style: String::new(),
                music: true,
                ..default_led()
            });
            s.profiles[0].wake_words = vec!["jarvis".into()];
            s.profiles.push(Profile {
                id: "p2".into(),
                name: "Алиса GPT".into(),
                volume: 65,
                wake_words: vec!["alice".into()],
                led: Some(LedSettings {
                    enabled: true,
                    brightness: 90,
                    listening: "#aaaaaa".into(),
                    thinking: "#bbbbbb".into(),
                    speaking: "#cccccc".into(),
                    style: String::new(),
                    music: true,
                    ..default_led()
                }),
                ..Default::default()
            });
            Ok::<(), io::Error>(())
        }).unwrap();

        let snap = store.get();
        assert!(snap.has_profile_wake("jarvis"));
        assert!(snap.has_profile_wake("alice"));
        assert!(!snap.has_profile_wake(""));
        assert_eq!(snap.profile_for_wake("alice").unwrap().id, "p2");

        assert_eq!(store.voice_volume(), 35);
        assert_eq!(store.led_for().listening, "#111111");

        store.set_dialog_profile(Some("p2".into()));
        store.set_dialog_character("c0000kid1".into());
        assert_eq!(store.dialog_profile_id().as_deref(), Some("p2"));
        assert_eq!(store.dialog_character(), "c0000kid1");
        assert_eq!(store.voice_volume(), 65);
        assert_eq!(store.led_for().listening, "#aaaaaa");
        assert_eq!(store.led_for().brightness, store.get().led.brightness, "яркость кольца общая, не из ассистента");

        store.set_dialog_profile(None);
        assert_eq!(store.dialog_character(), "");
        assert_eq!(store.voice_volume(), 35);
        assert_eq!(store.led_for().listening, "#111111");

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn alarm_stream_url_defaults_empty_and_roundtrips() {
        let dir = std::env::temp_dir().join(format!("jarvis-alarm-url-{}", rand_hex(6)));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        let store = Store::open(path.clone()).unwrap();
        assert_eq!(store.get().alarm_stream_url, "");

        store
            .update(|s| {
                s.alarm_stream_url = "https://www.youtube.com/watch?v=dQw4w9WgXcQ".into();
                Ok::<(), io::Error>(())
            })
            .unwrap();
        assert_eq!(
            store.get().alarm_stream_url,
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ"
        );

        let reopened = Store::open(path).unwrap();
        assert_eq!(
            reopened.get().alarm_stream_url,
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ"
        );

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn gemini_agent_legacy_id_migrates() {
        let mut s = Settings::default();
        s.profiles[0].gemini_agent_id = "deep-research-pro-preview-12-2025".into();
        s.normalize();
        assert_eq!(s.profiles[0].gemini_agent_id, "gemini-3.8-flash");
    }

    #[test]
    fn zigbee_enabled_defaults_true_and_persists() {
        assert!(Settings::default().zigbee_enabled);
        let old: Settings = serde_json::from_str(r#"{"volume":40}"#).unwrap();
        assert!(old.zigbee_enabled);
        let off: Settings = serde_json::from_str(r#"{"zigbee_enabled":false}"#).unwrap();
        assert!(!off.zigbee_enabled);

        let dir = std::env::temp_dir().join(format!("jarvis-zigbee-{}", rand_hex(6)));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        let store = Store::open(&path).unwrap();
        assert!(store.get().zigbee_enabled);
        let v: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(v["zigbee_enabled"], true);
        store
            .update(|s| {
                s.zigbee_enabled = false;
                Ok::<(), io::Error>(())
            })
            .unwrap();
        assert!(!Store::open(&path).unwrap().get().zigbee_enabled);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn alice_music_enabled_follows_music_source_and_standalone() {
        let mut s = Settings::default();
        assert!(s.alice_music_enabled());
        s.home_use.insert("yandexmusic".into(), false);
        assert!(!s.alice_music_enabled());
        s.music_source = "alice".into();
        assert!(s.alice_music_enabled());
        s.standalone_no_alice = true;
        assert!(!s.alice_music_enabled());
        s.standalone_no_alice = false;
        s.home_use.insert("yandexmusic".into(), true);
        s.music_source = "youtube".into();
        assert!(!s.alice_music_enabled());
        s.music_source.clear();
        assert!(s.alice_music_enabled());
    }

    /// Так поле записывала неофициальная сборка 0.11.8.6: с ошибкой здесь ядро не запустится.
    #[test]
    fn null_wake_profile_owner_is_read_as_empty() {
        let s: Settings = serde_json::from_str(r#"{"wake_profile_owner": null}"#).unwrap();
        assert_eq!(s.wake_profile_owner, "");
    }

    #[test]
    fn classic_gemini_defaults_fill_stt_and_tts_models() {
        let mut s: Settings = serde_json::from_str(
            r#"{"profiles":[{"id":"g","mode":"classic","engine":"classic","stt_engine":"gemini","llm_engine":"gemini","tts_engine":"gemini"}]}"#,
        )
        .unwrap();
        migrate(&mut s);
        let p = &s.profiles[0];
        assert_eq!(p.effective_stt_engine(), "gemini");
        assert_eq!(p.effective_tts_engine(), "gemini");
        assert_eq!(p.stt_model, GEMINI_STT_DEFAULT_MODEL);
        assert_eq!(p.tts_model, GEMINI_TTS_DEFAULT_MODEL);
    }

    #[test]
    fn night_and_dnd_stay_off_when_clock_is_unsynced() {
        let mut s = Settings::default();
        s.timezone = "Europe/Moscow".into();
        s.night.enabled = true;
        s.night.from = "23:00".into();
        s.night.to = "08:00".into();
        s.modes.dnd = true;
        s.modes.from = "23:00".into();
        s.modes.to = "08:00".into();
        let tz = jiff::tz::TimeZone::get("Europe/Moscow").unwrap();
        let parse = |raw: &str| raw.parse::<jiff::Timestamp>().unwrap();

        let boot_1970 = parse("1970-01-01T00:00:11Z"); // 03:00 MSK
        assert!(!s.is_night_at(boot_1970, &tz));
        assert!(!s.dnd_at(boot_1970, &tz));

        let real_night = parse("2026-12-29T21:00:00Z"); // 00:00 MSK
        assert!(s.is_night_at(real_night, &tz));
        assert!(s.dnd_at(real_night, &tz));

        let real_evening = parse("2026-12-29T19:09:07Z"); // 22:09 MSK
        assert!(!s.is_night_at(real_evening, &tz));
        assert!(!s.dnd_at(real_evening, &tz));
    }
}

#[cfg(test)]
mod stt_model_tests {
    #[test]
    fn realtime_scribe_models_fall_back_to_batch_model() {
        use super::batch_stt_model as m;
        assert_eq!(m("elevenlabs", "scribe_v2_realtime"), "scribe_v2");
        assert_eq!(m("elevenlabs", "scribe_v3_live"), "scribe_v2");
        assert_eq!(m("elevenlabs", ""), "scribe_v2");
        assert_eq!(m("elevenlabs", "scribe_v3"), "scribe_v3");
        assert_eq!(m("openai", ""), "gpt-4o-mini-transcribe");
        assert_eq!(m("openai", " whisper-1 "), "whisper-1");
        assert_eq!(m("gemini", ""), "gemini-3.5-transcribe");
        assert_eq!(m("gemini", "gemini-3.5-transcribe-live"), "gemini-3.5-transcribe");
        assert_eq!(m("gemini", " gemini-transcribe-1 "), "gemini-transcribe-1");
    }

    #[test]
    fn streaming_cloud_stt_model_matches_supported_models() {
        use super::streaming_cloud_stt_model as s;
        assert_eq!(s("elevenlabs", "scribe_v2_realtime"), Some("scribe_v2_realtime"));
        assert_eq!(s("elevenlabs", " scribe_v3_live "), Some("scribe_v3_live"));
        assert_eq!(s("elevenlabs", "scribe_v2"), None);
        assert_eq!(s("elevenlabs", "scribe_v3"), None);
        assert_eq!(s("elevenlabs", ""), None);
        assert_eq!(s("gemini", "gemini-transcribe-live-1"), Some("gemini-transcribe-live-1"));
        assert_eq!(s("gemini", "gemini-3.5-transcribe-live"), Some("gemini-3.5-transcribe-live"));
        assert_eq!(s("gemini", "gemini-3.5-transcribe"), None);
        assert_eq!(s("gemini", "gemini-transcribe-1"), None);
        assert_eq!(s("gemini", ""), None);
        assert_eq!(s("openai", "gpt-4o-mini-transcribe"), None);
    }

    #[test]
    fn parse_stt_vocabulary_cleans_dedups_and_caps() {
        use super::{
            Profile, STT_VOCAB_MAX_TERM_CHARS, STT_VOCAB_MAX_TERMS,
            STT_VOCAB_MAX_TOTAL_CHARS, parse_stt_vocabulary,
        };
        assert!(parse_stt_vocabulary("  \n# comment\n , ; ").is_empty());
        let parsed = parse_stt_vocabulary(
            "# артисты\nWLED, Теппо;  WLED\n<My> {Mix} [v2] \\ one two three\nа, б, в",
        );
        assert_eq!(
            parsed,
            vec!["WLED", "Теппо", "My Mix v2 one two", "а", "б", "в"]
        );

        let long_term = "a".repeat(80);
        let clipped = parse_stt_vocabulary(&long_term);
        assert_eq!(clipped.len(), 1);
        assert_eq!(clipped[0].chars().count(), STT_VOCAB_MAX_TERM_CHARS);

        let many = (0..120)
            .map(|i| format!("w{i}"))
            .collect::<Vec<_>>()
            .join(", ");
        assert_eq!(parse_stt_vocabulary(&many).len(), STT_VOCAB_MAX_TERMS);

        let total_cap_input = (0..30)
            .map(|i| format!("{:02}{}", i, "x".repeat(43)))
            .collect::<Vec<_>>()
            .join("\n");
        let capped = parse_stt_vocabulary(&total_cap_input);
        assert_eq!(capped.len(), 22);
        assert_eq!(capped.iter().map(|s| s.chars().count()).sum::<usize>(), 990);
        assert!(
            capped.iter().map(|s| s.chars().count()).sum::<usize>() <= STT_VOCAB_MAX_TOTAL_CHARS
        );

        let empty_profile = Profile::default();
        assert!(!serde_json::to_string(&empty_profile).unwrap().contains("stt_vocabulary"));
    }
}
