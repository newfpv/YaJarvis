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

#[derive(Default)]
struct St {
    items: VecDeque<Turn>, // новые — в начале
    next: i64,
    history: VecDeque<Turn>,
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
}
