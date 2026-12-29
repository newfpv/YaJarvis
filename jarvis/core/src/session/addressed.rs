//! Monotonic turn numbers are local to one provider session. Keep identifiers
//! and revisions only, never a second transcript buffer.
use super::{Dialog, Instant, turn_answer};

#[derive(Default)]
pub(super) struct Row {
    key: u64,
    pub(super) journal: i64,
    user_rev: u64,
    // Snapshot when output starts. A late transcript still needs the old start.
    next_clip: Option<u64>,
    parts: Vec<Part>,
}

struct Part {
    id: u64,
    rev: u64,
    range: std::ops::Range<usize>,
}

impl Row {
    // At retirement turn_answer trims the model text and can append a tool
    // note. Retain byte ranges only, leaving the suffix outside every part.
    pub(super) fn seal(&mut self, body: &str) {
        let start = body.len() - body.trim_start().len();
        let len = body.trim().len();
        for part in &mut self.parts {
            let shift = |n: usize| n.saturating_sub(start).min(len);
            part.range = shift(part.range.start)..shift(part.range.end);
        }
    }

    fn patch(
        &mut self,
        body: &mut String,
        id: u64,
        rev: u64,
        text: &str,
        replace: bool,
        old: bool,
    ) -> bool {
        let len = body.len();
        let index = match self.parts.iter().position(|p| p.id == id) {
            Some(i) => i,
            None => {
                if old
                    || self.parts.len() == 32
                    || self.parts.last().is_some_and(|p| id < p.id)
                    || len + text.len() > 65536
                {
                    return false;
                }
                self.parts.push(Part {
                    id,
                    rev: 0,
                    range: len..len,
                });
                self.parts.len() - 1
            }
        };
        let (head, tail) = self.parts.split_at_mut(index + 1);
        let part = &mut head[index];
        if rev <= part.rev || (!replace && !tail.is_empty()) {
            return false;
        }
        let mut range = part.range.clone();
        if !replace {
            range.start = range.end;
        }
        if body.get(range.clone()).is_none() || len - range.len() + text.len() > 65536 {
            return false;
        }
        let new_end = range.start + text.len();
        body.replace_range(range.clone(), text);
        part.rev = rev;
        part.range.end = new_end;
        for next in tail {
            next.range.start = next.range.start - range.end + new_end;
            next.range.end = next.range.end - range.end + new_end;
        }
        true
    }
}

impl Dialog {
    pub(crate) fn mute_for_wake(&self) {
        let mut st = self.st.lock().unwrap();
        if (st.muted && st.wake_turn.is_none()) || st.dictation {
            st.wake_turn = None;
        } else {
            st.wake_turn = Some(0);
        }
        st.muted = true;
        st.muted_at = Some(Instant::now());
    }

    pub(crate) fn addressed_onset(&self, key: Option<u64>) -> bool {
        let Some(key) = key else { return false };
        let mut st = self.st.lock().unwrap();
        if key <= st.last_onset || st.addressed.back().is_some_and(|r| r.key >= key) {
            return false;
        }
        st.last_onset = key;
        let now = Instant::now();
        st.last_input = Some(now);
        st.last_speech = Some(now);
        if st.wake_turn.is_some() {
            st.wake_turn = Some(key);
        }
        true
    }

    pub(crate) fn addressed(&self, kind: &str, data: &serde_json::Value) {
        let Some(key @ 1..) = data["turn"].as_u64() else {
            return;
        };
        let user = kind == "user_part";
        let begin = kind == "turn_begin";
        let rev = data["rev"].as_u64().unwrap_or_default();
        let response = data["response"].as_u64().unwrap_or_default();
        let text = data["text"].as_str().unwrap_or("");
        let replace = data["replace"] == true;
        if !begin && (rev == 0 || text.is_empty() || text.len() > 65536 || (!user && response == 0))
        {
            return;
        }
        let mut st = self.st.lock().unwrap();
        // Плагин задал вопрос, человек ещё молчит: приветствие провайдера ответом не считаем.
        if self.plugin_opening && !user && !begin && st.last_mic.is_none() {
            return;
        }
        if st.reading_saved_answer || self.stop_requested() || self.close_requested() {
            return;
        }
        if st.dictation {
            // Keep the native pending recipient and do not start a new row.
            if user && st.addressed.back().is_none_or(|r| r.key <= key) {
                drop(st);
                if replace {
                    self.on_streamed_user_final(text);
                } else {
                    self.on_user(text);
                }
            }
            return;
        }
        if st.addressed.back().is_none_or(|r| r.key < key) {
            if let Some(pos) = st.addressed.back().and_then(|r| r.next_clip) {
                st.heard_from = pos;
            }
            self.next_turn(&mut st);
            st.user_end = None;
            let journal = st.turn;
            if st.addressed.len() == 12 {
                st.addressed.pop_front();
            }
            st.addressed.push_back(Row {
                key,
                journal,
                ..Row::default()
            });
        }
        if begin {
            // Only a new committed input after a wake interrupt can precede ASR.
            if st.wake_turn == Some(key)
                && st.addressed.back().is_some_and(|r| r.key == key)
                && !self.close_requested()
                && !self.stop_requested()
            {
                Self::resume_after_input(&mut st, Instant::now());
            }
            return;
        }
        let super::DState {
            addressed,
            turn,
            turn_bot,
            turn_user,
            ..
        } = &mut *st;
        let Some(row) = addressed.iter_mut().find(|r| r.key == key) else {
            return;
        };
        let id = row.journal;
        let old = id != *turn;
        if old && !replace {
            return;
        }
        if user {
            if rev <= row.user_rev {
                return;
            }
            if old {
                row.user_rev = rev;
                self.journal
                    .amend(id, |item| item.text = text.trim().into());
                return;
            }
            if !replace && turn_user.len() + text.len() > 65536 {
                return;
            }
            row.user_rev = rev;
            let correcting = replace && !st.turn_user.is_empty();
            if st.turn_user.is_empty() {
                st.user_turns += 1;
            }
            if replace {
                st.turn_user.clear();
            }
            st.turn_user.push_str(text);
            st.user_finalized = replace;
            st.finalized_len = if replace { st.turn_user.len() } else { 0 };
            Self::observe_plugin_user(&mut st);
            if correcting {
                self.journal
                    .update(id, |item| item.text = text.trim().into());
                return;
            }
            let now = Instant::now();
            st.last_activity = Some(now);
            st.user_end = Some(now);
            self.record_user(&st);
            if st.wake_turn.is_none_or(|n| n == key) {
                Self::resume_after_input(&mut st, now);
            }
        } else if old {
            self.journal.amend(id, |item| {
                row.patch(&mut item.answer, response, rev, text, true, true);
            });
        } else if row.patch(turn_bot, response, rev, text, replace, false) {
            if row.next_clip.is_none() {
                row.next_clip = self.heard_pos().map(|(_, pos)| pos);
            }
            st.last_activity = Some(Instant::now());
            st.turn_bot_t0.get_or_insert_with(Instant::now);
            let answer = turn_answer(&st);
            self.journal.update(id, |r| r.answer = answer);
        }
    }
}

#[test]
fn late_user_and_revision() {
    use crate::journal::Journal;
    use serde_json::json;
    use std::sync::Arc;
    let j = Arc::new(Journal::default());
    let d = Dialog::new(j.clone(), "fixture", "m");
    let put = |k, t, r, v, replace| {
        d.addressed(
            k,
            &json!({"turn":t,"response":t,"rev":r,"text":v,"replace":replace}),
        )
    };
    put("user_part", 1, 1, "Q", false);
    put("bot_part", 1, 1, "A1", false);
    put("bot_part", 2, 1, "A", false);
    put("bot_part", 2, 2, "A2", true);
    put("user_part", 2, 1, "Q2", true);
    put("user_part", 1, 2, "Q1", true);
    put("user_part", 1, 1, "old", true);
    put("bot_part", 1, 2, "A1", true);
    d.finish_turn("");
    let rows = j.history();
    assert_eq!(rows.len(), 2);
    assert_eq!((&*rows[0].text, &*rows[0].answer), ("Q1", "A1"));
    assert_eq!((&*rows[1].text, &*rows[1].answer), ("Q2", "A2"));
    for key in 3..1000 {
        put("user_part", key, 1, "x", true);
    }
    put("user_part", 1, 3, "late", true);
    assert_eq!(d.st.lock().unwrap().addressed.len(), 12);
}

#[test]
fn wake_committed_before_pcm_and_late_asr() {
    use serde_json::json;
    use std::{sync::Arc, time::Duration};
    let d = Dialog::new(Arc::default(), "fixture", "m");
    let begin = |n| d.addressed("turn_begin", &json!({"turn":n}));
    begin(1);
    d.mute_for_wake();
    // Fresh onset, commit, quiet PCM, then ASR. Age the native guard without sleeping.
    d.st.lock().unwrap().muted_at = Some(Instant::now() - Duration::from_secs(6));
    begin(1);
    assert!(d.muted());
    d.addressed_onset(Some(3));
    assert!(d.muted());
    begin(3);
    assert!(!d.muted(), "the new PCM must be playable before the text");
    d.addressed(
        "user_part",
        &json!({"turn":3,"rev":1,"replace":true,"text":"Q"}),
    );
    assert_eq!(d.utterance().1, "Q");
    d.mute();
    d.st.lock().unwrap().muted_at = Some(Instant::now() - Duration::from_secs(6));
    d.addressed_onset(Some(4));
    begin(4);
    assert!(d.muted(), "other mute reasons are not wake interruptions");
    d.unmute();
    d.mute_for_wake();
    d.addressed_onset(Some(5));
    begin(5);
    assert!(d.muted(), "native guard is still active");
    let turn = d.st.lock().unwrap().turn;
    d.hold_dictation(turn, true);
    d.st.lock().unwrap().muted_at = Some(Instant::now() - Duration::from_secs(6));
    d.addressed_onset(Some(6));
    begin(6);
    assert!(d.muted());
    assert_eq!(d.st.lock().unwrap().turn, turn);
}

#[test]
fn late_corrections_preserve_the_other_generation_and_tool_note() {
    use serde_json::json;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    let j = Arc::new(crate::journal::Journal::default());
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    *j.on_remember.lock().unwrap() = Some(Box::new(move |_| {
        seen.fetch_add(1, Ordering::Relaxed);
    }));
    let d = Dialog::new(j.clone(), "fixture", "m");
    let bot = |response, rev, text, replace| {
        d.addressed(
            "bot_part",
            &json!({
                "turn":1,"response":response,"rev":rev,"text":text,"replace":replace
            }),
        )
    };
    d.addressed("turn_begin", &json!({"turn":1}));
    bot(1, 1, "  Минуту. ", false);
    d.note_tool_call();
    d.on_bot_note("Итог");
    bot(2, 1, "Два", false);
    d.addressed("turn_begin", &json!({"turn":2}));
    d.addressed(
        "user_part",
        &json!({"turn":2,"rev":1,"text":"Дальше","replace":true}),
    );
    bot(1, 2, "Проверил. ", true);
    bot(2, 2, "Три.", true);
    bot(1, 2, "Повтор", true);
    bot(2, 1, "Старое", true);
    d.addressed(
        "user_part",
        &json!({"turn":1,"rev":2,"text":"Вопрос","replace":true}),
    );
    d.finish_turn("");
    let rows = j.history();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].answer, "Проверил. Три. Итог");
    assert_eq!(rows[0].text, "Вопрос");
    assert_eq!(rows[1].text, "Дальше");
    assert_eq!(calls.load(Ordering::Relaxed), 2);
}

#[test]
fn old_final_does_not_clear_a_wake_mute() {
    use serde_json::json;
    use std::time::Duration;
    let d = Dialog::new(Default::default(), "fixture", "m");
    d.addressed("turn_begin", &json!({"turn":1}));
    d.mute_for_wake();
    d.st.lock().unwrap().muted_at = Some(Instant::now() - Duration::from_secs(2));
    d.addressed(
        "user_part",
        &json!({"turn":1,"rev":1,"text":"Поздно","replace":true}),
    );
    assert!(d.muted());
}
