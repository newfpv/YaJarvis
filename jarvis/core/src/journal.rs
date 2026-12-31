//! Журнал последних реплик (в памяти) и короткая история диалога для контекста следующего разговора.

use serde::Serialize;
use std::{
    collections::VecDeque,
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Debug, Default, Serialize)]
pub struct Turn {
    #[serde(skip)]
    pub memory_scope: Option<String>,
    pub id: i64,
    /// Ассистент, который отвечал на реплику (по слову активации или по умолчанию).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub profile: String,
    pub ts: f64,
    pub text: String,
    pub answer: String,
    #[serde(skip_serializing_if = "is_zero")]
    pub audio_s: f64,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub live: bool,
    /// Transcript fragments without a provider-guaranteed turn boundary.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub fragments: bool,
    pub route: String,
    pub model: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub error: String,
    /// Есть запись того, что ушло в облако на этой реплике («Послушать» в журнале).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub heard: bool,
    /// Плагин, добавивший запись в ленту чата (не попадает в историю и память LLM).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub plugin: String,
    #[serde(skip)]
    pub heard_clip: Option<crate::heard::Clip>,
}

fn is_zero(v: &f64) -> bool {
    *v == 0.0
}

pub fn now_s() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as f64 / 1000.0).unwrap_or(0.0)
}

const JOURNAL_LIMIT: usize = 200;
const PLUGIN_TEXT_LIMIT: usize = 500;
const PLUGIN_LABEL_LIMIT: usize = 64;
const PLUGIN_RATE_LIMIT: usize = 20;
const PLUGIN_RATE_WINDOW_S: f64 = 10.0;

fn clean_text(raw: &str, max_chars: usize, keep_newlines: bool) -> String {
    let mut out = String::new();
    let mut chars = 0usize;
    let mut last_space = false;
    for ch in raw.trim().chars() {
        let mapped = match ch {
            '\n' if keep_newlines => '\n',
            '\r' | '\t' | '\n' => ' ',
            c if c.is_control() => continue,
            c => c,
        };
        if mapped == ' ' {
            if last_space || out.is_empty() {
                continue;
            }
            last_space = true;
        } else {
            last_space = false;
        }
        if chars >= max_chars {
            break;
        }
        out.push(mapped);
        chars += 1;
    }
    out.trim().to_string()
}

#[derive(Default)]
struct St {
    items: VecDeque<Turn>, // новые — в начале
    next: i64,
    history: VecDeque<Turn>,
    plugin_rate: std::collections::HashMap<String, VecDeque<f64>>,
}

#[derive(Default)]
pub struct Journal {
    pub scope: Mutex<Option<Box<dyn Fn() -> Option<String> + Send + Sync>>>,
    /// Чей это разговор: ассистент, вызванный словом активации, иначе выбранный по умолчанию.
    pub speaker: Mutex<Option<Box<dyn Fn() -> String + Send + Sync>>>,
    st: Mutex<St>,
    /// Реплика закончилась (общий чат ChatGPT, память).
    pub on_remember: Mutex<Option<Box<dyn Fn(Turn) + Send + Sync>>>,
}

impl Journal {
    pub fn new_turn(&self, route: &str, model: &str) -> i64 {
        let memory_scope = self.scope.lock().unwrap().as_ref().and_then(|f| f());
        let profile = self.speaker.lock().unwrap().as_ref().map(|f| f()).unwrap_or_default();
        let mut st = self.st.lock().unwrap();
        st.next += 1;
        let id = st.next;
        st.items.push_front(Turn { id, memory_scope, profile, ts: now_s(), route: route.into(), model: model.into(), ..Default::default() });
        st.items.truncate(JOURNAL_LIMIT);
        id
    }

    pub fn update(&self, id: i64, f: impl FnOnce(&mut Turn)) {
        if id == 0 {
            return;
        }
        let mut st = self.st.lock().unwrap();
        if let Some(t) = st.items.iter_mut().find(|t| t.id == id) {
            f(t);
        }
    }

    // Amend a retained row and its short-term history copy together.
    // Never call external memory hooks twice for a late correction.
    pub(crate) fn amend(&self, id: i64, patch: impl FnOnce(&mut Turn)) {
        let mut st = self.st.lock().unwrap();
        let St { items, history, .. } = &mut *st;
        let Some(item) = items.iter_mut().find(|t| t.id == id) else { return };
        patch(item);
        if let Some(copy) = history.iter_mut().find(|t| t.id == id) {
            copy.text.clone_from(&item.text);
            copy.answer.clone_from(&item.answer);
        }
    }

    pub fn get(&self, id: i64) -> Option<Turn> {
        self.st.lock().unwrap().items.iter().find(|t| t.id == id).cloned()
    }

    pub fn remember(&self, id: i64) {
        let done = {
            let mut st = self.st.lock().unwrap();
            let Some(t) = st.items.iter().find(|t| t.id == id).cloned() else { return };
            if t.text.is_empty() && t.answer.is_empty() {
                return;
            }
            st.history.push_back(t.clone());
            while st.history.len() > 12 {
                st.history.pop_front();
            }
            t
        };
        if let Some(h) = self.on_remember.lock().unwrap().as_ref() {
            h(done);
        }
    }

    /// Реплики за последние 30 минут.
    pub fn history(&self) -> Vec<Turn> {
        let now = now_s();
        self.st.lock().unwrap().history.iter().filter(|t| now - t.ts < 1800.0).cloned().collect()
    }

    pub fn items(&self, limit: usize) -> Vec<Turn> {
        self.st.lock().unwrap().items.iter().take(limit).cloned().collect()
    }

    /// Page older turns by ID so a new reply cannot shift the next page.
    pub fn page(&self, before: Option<i64>) -> (Vec<Turn>, bool) {
        const PAGE: usize = 50;
        let st = self.st.lock().unwrap();
        let mut turns = st.items.iter().filter(|turn| before.is_none_or(|id| turn.id < id));
        let page = turns.by_ref().take(PAGE).cloned().collect();
        (page, turns.next().is_some())
    }

    /// Реплика, выполненная без разговора с моделью (стоп, команда Алисе, умный дом).
    pub fn note(&self, route: &str, text: &str, answer: &str) {
        let id = self.new_turn(route, "");
        self.update(id, |t| {
            t.text = text.into();
            t.answer = answer.into();
        });
        self.remember(id);
    }

    /// Ошибка без разговора (нет ключа и т. п.).
    pub fn fail(&self, msg: &str) {
        let id = self.new_turn("Джарвис", "");
        self.update(id, |t| t.error = msg.into());
        log::info!("{msg}");
    }

    /// Запись от плагина в ленту чата: подпись ставит ядро, в историю и память LLM не попадает.
    pub fn append_plugin(&self, plugin_id: &str, plugin_name: &str, label: &str, text: &str) -> Result<i64, String> {
        let body = clean_text(text, PLUGIN_TEXT_LIMIT, true);
        if body.is_empty() {
            return Err("Нужен непустой текст записи".into());
        }
        let author = {
            let clean = clean_text(plugin_name, PLUGIN_LABEL_LIMIT, false);
            if clean.is_empty() { clean_text(plugin_id, PLUGIN_LABEL_LIMIT, false) } else { clean }
        };
        if author.is_empty() {
            return Err("Не указан плагин".into());
        }
        let label = clean_text(label, PLUGIN_LABEL_LIMIT, false);
        let now = now_s();
        let mut st = self.st.lock().unwrap();
        let bucket = st.plugin_rate.entry(plugin_id.to_string()).or_default();
        while bucket.front().is_some_and(|ts| now - *ts >= PLUGIN_RATE_WINDOW_S) {
            bucket.pop_front();
        }
        if bucket.len() >= PLUGIN_RATE_LIMIT {
            return Err("Слишком частые записи в чат — попробуйте позже".into());
        }
        bucket.push_back(now);
        st.next += 1;
        let id = st.next;
        st.items.push_front(Turn {
            id,
            ts: now,
            route: "плагин".into(),
            plugin: author,
            model: label,
            answer: body,
            ..Default::default()
        });
        st.items.truncate(JOURNAL_LIMIT);
        Ok(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn journal_pages_do_not_shift_when_new_turns_arrive() {
        let journal = Journal::default();
        for _ in 0..JOURNAL_LIMIT + 10 { journal.new_turn("", ""); }
        let (first, more) = journal.page(None);
        assert!(more);
        assert_eq!(first.len(), 50);
        let cursor = first.last().unwrap().id;
        journal.new_turn("", "");
        let (second, more) = journal.page(Some(cursor));
        assert!(more);
        assert_eq!(second[0].id, cursor - 1);
        let (last, more) = journal.page(Some(20));
        assert!(!more);
        assert_eq!(last.last().unwrap().id, 12);
        assert!(journal.page(Some(12)).0.is_empty());
    }

    #[test]
    fn plugin_journal_entries_stay_isolated_and_rate_limited() {
        let journal = Journal::default();
        let remembered = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = remembered.clone();
        *journal.on_remember.lock().unwrap() = Some(Box::new(move |_| {
            count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }));

        let long = "а".repeat(PLUGIN_TEXT_LIMIT + 40);
        let id = journal.append_plugin("demo", "  Демо\nплагин  ", "Алиса\t1", &format!("  {long}\u{0007}  ")).unwrap();
        let items = journal.items(5);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].id, id);
        assert_eq!(items[0].plugin, "Демо плагин");
        assert_eq!(items[0].model, "Алиса 1");
        assert_eq!(items[0].route, "плагин");
        assert!(items[0].text.is_empty());
        assert_eq!(items[0].answer.chars().count(), PLUGIN_TEXT_LIMIT);
        assert!(journal.history().is_empty());
        assert_eq!(remembered.load(std::sync::atomic::Ordering::SeqCst), 0);

        assert!(journal.append_plugin("demo", "Демо", "", "   \n\u{0007} ").is_err());

        for _ in 1..PLUGIN_RATE_LIMIT {
            assert!(journal.append_plugin("demo", "Демо", "", "ok").is_ok());
        }
        assert!(journal.append_plugin("demo", "Демо", "", "too fast").is_err());
        assert!(journal.append_plugin("other", "", "", "fallback id").is_ok());
        assert_eq!(journal.items(1)[0].plugin, "other");
    }
}
