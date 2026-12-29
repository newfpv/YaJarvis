//! Optional local catalogues for API 2. Only explicitly selected public fields
//! cross the profile boundary. The connection (including credentials) stays put.
use super::{Manifest, Setting, matches_all, validate_candidate, validate_setting_value};
use crate::settings::Profile;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Catalogue {
    pub default_model: String,
    #[serde(default)]
    pub model_setting: String,
    pub models: Vec<Model>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Model {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub voices: String,
    #[serde(default)]
    pub fields: Vec<String>,
    #[serde(default)]
    pub web_search: String,
    #[serde(default)]
    pub requires: Vec<String>,
    /// Version of the fixed sample (phrase, language, speed and format).
    #[serde(default)]
    pub sample: String,
    /// Optional select with stable language codes, "auto" or "inherit".
    #[serde(default)]
    pub language: String,
}

fn valid_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        && !matches!(id, "__proto__" | "constructor" | "prototype")
}

fn codes(s: &Setting) -> &[String] {
    if s.option_ids.is_empty() {
        &s.options
    } else {
        &s.option_ids
    }
}

fn selected<'a>(s: &'a Setting, values: &Map<String, Value>) -> Option<&'a str> {
    let v = values.get(&s.key).or(s.default.as_ref())?.as_str()?;
    let index = s.options.iter().position(|o| o == v)?;
    codes(s).get(index).map(String::as_str)
}

fn check_option(s: &Setting, v: &Value) -> Result<(), String> {
    validate_setting_value(s, v, 0)?;
    let bad_number = s.kind == "number"
        && v.as_i64().is_none_or(|n| {
            s.min.is_some_and(|min| (n as f64) < min) || s.max.is_some_and(|max| n as f64 > max)
        });
    if bad_number || v.is_null() || v.as_str().is_some_and(|v| v.len() > 512) {
        return Err(format!("Проверьте поле «{}»", s.label));
    }
    Ok(())
}

impl Manifest {
    fn field(&self, key: &str) -> Result<&Setting, String> {
        self.settings
            .iter()
            .find(|f| f.key == key)
            .ok_or_else(|| "Неизвестный параметр Realtime".into())
    }

    fn choices(&self, key: &str) -> Result<&Setting, String> {
        let s = self.field(key)?;
        let ids = codes(s);
        if s.kind != "select"
            || !(1..=512).contains(&ids.len())
            || ids.len() != s.options.len()
            || ids.iter().enumerate().any(|(i, id)| {
                !valid_id(id)
                    || ids[..i].contains(id)
                    || s.options[i].is_empty()
                    || s.options[i].len() > 256
                    || s.options[..i].contains(&s.options[i])
            })
            || selected(s, &Map::new()).is_none()
        {
            return Err("Некорректный список моделей или голосов".into());
        }
        Ok(s)
    }

    pub(super) fn validate_realtime(&self) -> Result<(), String> {
        let Some(c) = &self.realtime else {
            if self.settings.iter().any(|s| !s.model_hints.is_empty()) {
                return Err("Для model_hints нужен каталог Realtime".into());
            }
            return Ok(());
        };
        if !self.provides("realtime")
            || !(1..=32).contains(&c.models.len())
            || !c.models.iter().any(|m| m.id == c.default_model)
        {
            return Err("Проверьте каталог Realtime и основную модель".into());
        }
        for s in &self.settings {
            for (id, hint) in &s.model_hints {
                if hint.trim().is_empty()
                    || hint.len() > 1024
                    || !c.models.iter().any(|m| &m.id == id && m.fields.contains(&s.key))
                {
                    return Err(format!("Проверьте model_hints для поля «{}»", s.key));
                }
            }
            if !c.owns(&s.key)
                && s.visible_if
                    .iter()
                    .chain(&s.required_if)
                    .any(|rule| c.owns(&rule.key))
            {
                return Err("Поле подключения не может зависеть от ассистента".into());
            }
        }
        if !c.model_setting.is_empty() {
            let field = self.choices(&c.model_setting)?;
            if selected(field, &Map::new()) != Some(c.default_model.as_str()) {
                return Err("Не совпадают модели по умолчанию".into());
            }
            let ids = codes(field);
            if ids.len() != c.models.len() || c.models.iter().any(|m| !ids.contains(&m.id)) {
                return Err("Каталог не соответствует выбору модели".into());
            }
        }
        for (i, m) in c.models.iter().enumerate() {
            if !valid_id(&m.id)
                || m.name.trim().is_empty()
                || m.name.len() > 160
                || m.description.len() > 1024
                || c.models[..i].iter().any(|x| x.id == m.id)
                || m.fields.len() > 24
                || m.requires.len() > 4
                || (!m.sample.is_empty() && (!valid_id(&m.sample) || m.voices.is_empty()))
                || (!m.language.is_empty() && !m.fields.contains(&m.language))
            {
                return Err("Некорректная модель Realtime".into());
            }
            if !m.language.is_empty() {
                let s = self.choices(&m.language)?;
                if !s.visible_if.is_empty()
                    || codes(s).iter().any(|id| {
                        !(matches!(id.as_str(), "auto" | "inherit")
                            || id.len() == 2 && id.bytes().all(|b| b.is_ascii_lowercase()))
                    })
                {
                    return Err("Проверьте поле языка Realtime".into());
                }
            }
            if !m.voices.is_empty() {
                if m.voices == c.model_setting || !valid_id(&m.voices) {
                    return Err("Проверьте поле голосов".into());
                }
                self.choices(&m.voices)?;
            }
            if !m.web_search.is_empty() && self.field(&m.web_search)?.kind != "bool" {
                return Err("Поиск должен быть переключателем".into());
            }
            for k in &m.requires {
                if self.field(k)?.kind != "text" || c.owns(k) {
                    return Err("Ожидается текстовое поле подключения".into());
                }
            }
            for (j, key) in m.fields.iter().enumerate() {
                let s = self.field(key)?;
                if !valid_id(key)
                    || !matches!(s.kind.as_str(), "number" | "bool" | "select" | "text")
                    || m.fields[..j].contains(key)
                    || key == &c.model_setting
                    || c.models
                        .iter()
                        .any(|x| &x.voices == key || &x.web_search == key)
                    || (s.kind == "select" && (s.options.is_empty() || s.options.len() > 128))
                    || s.visible_if
                        .iter()
                        .chain(&s.required_if)
                        .any(|r| r.key != c.model_setting && !m.fields[..j].contains(&r.key))
                    || s.min.zip(s.max).is_some_and(|(lo, hi)| lo > hi)
                {
                    return Err("Некорректное поле профиля Realtime".into());
                }
                check_option(
                    s,
                    s.default
                        .as_ref()
                        .ok_or("Укажите default параметра профиля")?,
                )?;
            }
        }
        Ok(())
    }

    pub(super) fn catalogue(&self, saved: &Map<String, Value>) -> Option<Value> {
        let c = self.realtime.as_ref()?;
        let mut voices = BTreeMap::new();
        let mut fields = BTreeMap::new();
        let mut defaults = Map::new();
        let mut search = Map::new();
        let mut missing = Vec::new();
        let mut model = c.default_model.as_str();
        let mut selector = Map::new();
        if !c.model_setting.is_empty() {
            let s = self.field(&c.model_setting).ok()?;
            model = selected(s, saved).unwrap_or("");
            for (id, value) in codes(s).iter().zip(&s.options) {
                selector.insert(id.clone(), json!(value));
            }
        }
        for m in &c.models {
            if !m.voices.is_empty() && !voices.contains_key(&m.voices) {
                let s = self.field(&m.voices).ok()?;
                let items: Vec<_> = codes(s)
                    .iter()
                    .zip(&s.options)
                    .map(|(id, name)| json!({"id":id,"name":name}))
                    .collect();
                voices.insert(&m.voices,json!({"items":items,"hint":s.hint,"selected":selected(s,saved),"default":selected(s,&Map::new())}));
            }
            for k in &m.fields {
                let s = self.field(k).ok()?;
                fields.insert(k, s);
                let value = saved
                    .get(k)
                    .filter(|v| s.kind != "text" && check_option(s, v).is_ok())
                    .or(s.default.as_ref())?;
                defaults.insert(k.clone(), value.clone());
            }
            if !m.web_search.is_empty() {
                let s = self.field(&m.web_search).ok()?;
                fields.insert(&m.web_search, s);
                search.insert(
                    m.id.clone(),
                    json!(
                        saved
                            .get(&m.web_search)
                            .or(s.default.as_ref())
                            .and_then(Value::as_bool)
                            .unwrap_or(false)
                    ),
                );
            }
            if !self.connected(m, saved) {
                missing.push(&m.id);
            }
        }
        Some(
            json!({"models":c.models,"model":model,"selector":selector,"model_setting":c.model_setting,
            "voices":voices,"fields":fields,"defaults":defaults,"search":search,"missing":missing}),
        )
    }

    fn connected(&self, m: &Model, saved: &Map<String, Value>) -> bool {
        m.requires.iter().all(|k| {
            saved
                .get(k)
                .or_else(|| self.field(k).ok()?.default.as_ref())
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty())
        })
    }

    fn language(&self, p: &Profile, opts: &Map<String, Value>) -> Option<&str> {
        let m = self.model_voice(&p.live_model, &p.voice).ok()?;
        selected(self.field(&m.language).ok()?, opts).filter(|id| *id != "inherit")
    }

    fn model_voice(&self, model: &str, voice: &str) -> Result<&Model, String> {
        let m = self
            .realtime
            .as_ref()
            .and_then(|c| c.models.iter().find(|m| m.id == model))
            .ok_or("Выберите доступную модель на вкладке «Модель»")?;
        if if m.voices.is_empty() {
            !voice.is_empty()
        } else {
            !codes(self.field(&m.voices)?).iter().any(|id| id == voice)
        } {
            return Err("Выберите совместимый голос".into());
        }
        Ok(m)
    }

    // Keep valid dormant values in Profile, but pass only active options to the process.
    fn options(
        &self,
        model: &str,
        voice: &str,
        opts: &Map<String, Value>,
    ) -> Result<Map<String, Value>, String> {
        let m = self.model_voice(model, voice)?;
        if opts.keys().any(|k| !m.fields.contains(k)) {
            return Err("Параметр недоступен для этой модели".into());
        }
        let mut values = Map::new();
        if let Some(c) = &self.realtime
            && !c.model_setting.is_empty()
        {
            let s = self.field(&c.model_setting)?;
            let pos = codes(s)
                .iter()
                .position(|id| id == model)
                .ok_or("Неизвестная модель")?;
            values.insert(c.model_setting.clone(), json!(s.options[pos]));
        }
        let mut active = Map::new();
        for key in &m.fields {
            let s = self.field(key)?;
            let v = opts
                .get(key)
                .or(s.default.as_ref())
                .ok_or("Нет значения параметра")?;
            check_option(s, v)?;
            values.insert(key.clone(), v.clone());
            if matches_all(&s.visible_if, &values) {
                validate_candidate(std::slice::from_ref(s), &values)?;
                if s.required && v.as_str().is_some_and(|t| t.trim().is_empty()) {
                    return Err(format!("Заполните поле «{}»", s.label));
                }
                active.insert(key.clone(), v.clone());
            }
        }
        Ok(active)
    }
}

impl Catalogue {
    pub(super) fn owns(&self, k: &str) -> bool {
        k == self.model_setting
            || self
                .models
                .iter()
                .any(|m| m.voices == k || m.web_search == k || m.fields.iter().any(|f| f == k))
    }
}

impl super::Host {
    pub(crate) fn profile_options(
        &self,
        p: &Profile,
    ) -> Result<Option<Map<String, Value>>, String> {
        let Some(opts) = &p.realtime_options else {
            return Ok(None);
        };
        let g = self.inner.lock().unwrap();
        let plugin = g
            .plugins
            .get(&p.engine)
            .ok_or("Realtime-провайдер не установлен")?;
        let m = plugin.manifest.model_voice(&p.live_model, &p.voice)?;
        if m.web_search.is_empty() && p.web_search {
            return Err("Модель не поддерживает поиск".into());
        }
        if !plugin.manifest.connected(
            m,
            &g.state.get(&p.engine).ok_or("Нет подключения")?.settings,
        ) {
            return Err("Заполните обязательные поля подключения провайдера".into());
        }
        plugin
            .manifest
            .options(&p.live_model, &p.voice, opts)
            .map(Some)
    }

    pub(crate) fn profile_connection(
        &self,
        id: &str,
        model: &str,
        voice: &str,
    ) -> Result<(), String> {
        let g = self.inner.lock().unwrap();
        let manifest = &g.plugins.get(id).ok_or("Провайдер не установлен")?.manifest;
        let m = manifest.model_voice(model, voice)?;
        if !manifest.connected(m, &g.state.get(id).ok_or("Нет подключения")?.settings)
        {
            return Err("Заполните обязательные поля подключения провайдера".into());
        }
        Ok(())
    }

    pub(crate) fn sample_version(
        &self,
        id: &str,
        model: &str,
        voice: &str,
    ) -> Result<String, String> {
        let g = self.inner.lock().unwrap();
        let plugin = g.plugins.get(id).ok_or("Провайдер не установлен")?;
        let m = plugin.manifest.model_voice(model, voice)?;
        if m.sample.is_empty() || !plugin.rt.as_ref().is_some_and(super::Runtime::running) {
            return Err("Прослушивание недоступно".into());
        }
        Ok(m.sample.clone())
    }

    /// Legacy providers have always received "ru". Explicit profiles inherit
    /// the device language unless the selected model declares an override.
    pub(crate) fn profile_language(&self, p: &Profile, default: &str) -> String {
        let Some(opts) = &p.realtime_options else {
            return "ru".into();
        };
        let g = self.inner.lock().unwrap();
        g.plugins
            .get(&p.engine)
            .and_then(|plugin| plugin.manifest.language(p, opts))
            .unwrap_or(default)
            .to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn example() -> Manifest {
        serde_json::from_value(json!({
            "provides":["realtime"],
            "realtime":{"default_model":"solo","models":[
                {"id":"solo","name":"Solo","fields":["mode","note"]},
                {"id":"duo","name":"Duo","voices":"speaker","sample":"en-v1"}]},
            "settings":[
                {"type":"password","key":"token"},
                {"type":"select","key":"speaker","options":["A","B"],"default":"B"},
                {"type":"select","key":"mode","options":["auto","manual"],"default":"auto"},
                {"type":"text","key":"note","default":"",
                    "visible_if":[{"key":"mode","one_of":["manual"]}],
                    "required_if":[{"key":"mode","one_of":["manual"]}]}]
        }))
        .unwrap()
    }

    #[test]
    fn model_without_voice_and_conditional_text() {
        let manifest = example();
        manifest.validate_realtime().unwrap();
        let data = manifest
            .catalogue(
                json!({"token":"private","note":"not public"})
                    .as_object()
                    .unwrap(),
            )
            .unwrap();
        assert_eq!(data["model"], "solo");
        assert_eq!(data["voices"]["speaker"]["selected"], "B");
        assert_eq!(data["defaults"]["note"], "");
        assert!(data["fields"]["token"].is_null());
        let options = |v: Value| manifest.options("solo", "", v.as_object().unwrap());
        assert_eq!(
            options(json!({"note":"saved"})).unwrap(),
            json!({"mode":"auto"}).as_object().unwrap().clone()
        );
        assert!(options(json!({"mode":"manual"})).is_err());
        assert!(options(json!({"mode":"manual","note":"ok"})).is_ok());
        assert!(options(json!({"token":"blocked"})).is_err());
        assert!(manifest.model_voice("solo", "A").is_err());
        assert!(manifest.model_voice("duo", "B").is_ok());
        assert!(manifest.model_voice("removed", "B").is_err());
        let mut no_voice = manifest;
        no_voice.realtime.as_mut().unwrap().models[0].sample = "v1".into();
        assert!(no_voice.validate_realtime().is_err());
    }

    #[test]
    fn hints_only_apply_to_models_using_the_field() {
        let mut m = example();
        m.settings[2].hint = "General".into();
        m.settings[2].model_hints.insert("solo".into(), "Specific".into());
        m.validate_realtime().unwrap();
        let data = m.catalogue(&Map::new()).unwrap();
        assert_eq!(data["fields"]["mode"]["model_hints"]["solo"], "Specific");
        assert_eq!(data["fields"]["mode"]["hint"], "General");
        for (id, hint) in [("duo", "Text"), ("unknown", "Text"), ("solo", "  ")] {
            m.settings[2].model_hints.insert(id.into(), hint.into());
            assert!(m.validate_realtime().is_err());
            m.settings[2].model_hints.remove(id);
        }
    }

    #[test]
    fn language_uses_stable_codes_without_parsing_labels() {
        let mut m = example();
        let model = &mut m.realtime.as_mut().unwrap().models[0];
        model.language = "mode".into();
        m.settings[2].option_ids = vec!["inherit".into(), "en".into()];
        m.validate_realtime().unwrap();
        let p = Profile {
            live_model: "solo".into(),
            ..Default::default()
        };
        assert_eq!(m.language(&p, &Map::new()), None);
        let opts = json!({"mode":"manual"});
        assert_eq!(m.language(&p, opts.as_object().unwrap()), Some("en"));
        m.settings[2].option_ids[1] = "label".into();
        assert!(m.validate_realtime().is_err());
    }

    #[test]
    fn reject_invalid_catalogue_before_exposing_fields() {
        for key in ["token", "speaker", "unknown", "mode"] {
            let mut m = example();
            m.realtime.as_mut().unwrap().models[0]
                .fields
                .push(key.into());
            assert!(m.validate_realtime().is_err());
        }
        let mut m = example();
        m.settings[1].option_ids = vec!["same".into(), "same".into()];
        assert!(m.validate_realtime().is_err());
    }
}
