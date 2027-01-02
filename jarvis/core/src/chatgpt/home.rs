//! The transcript and GPT-Live callbacks race. Reserve a single device operation
//! per user turn, without holding the lock while the assistant is thinking.
use crate::{
    fastcmd,
    session::{Dialog, UserTurnSnapshot},
    tools::{FastHomeReply, Tools},
};
use std::{
    future::Future,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::sync::Mutex;

pub(crate) struct LiveHome {
    tools: Arc<Tools>,
    turns: Turns,
}

pub(crate) enum Outcome {
    Reply(FastHomeReply),
    Pass,
    Taken,
}

#[derive(Default)]
struct Turns {
    last: Mutex<Option<(i64, bool)>>,
    closed: AtomicBool,
}

impl Turns {
    async fn run(
        &self,
        id: i64,
        transcript: bool,
        current: impl Fn() -> bool,
        execute: impl Future<Output = Option<FastHomeReply>>,
    ) -> Outcome {
        let mut last = self.last.lock().await;
        if self.closed.load(Ordering::Acquire) || !current() {
            return Outcome::Taken;
        }
        if let Some((previous, handled)) = *last
            && previous == id
        {
            return if handled { Outcome::Taken } else { Outcome::Pass };
        }
        // Dropping this future after dispatch does not mean the device stayed off.
        *last = Some((id, true));
        let result = execute.await;
        *last = Some((id, result.is_some()));
        if self.closed.load(Ordering::Acquire) || !current() {
            return Outcome::Taken;
        }
        if transcript && result.is_some() {
            // Local readback retires the session and clears the journal turn ID.
            self.closed.store(true, Ordering::Release);
        }
        result.map_or(Outcome::Pass, Outcome::Reply)
    }
}

fn settled(turn: &UserTurnSnapshot) -> bool {
    !turn.text.is_empty()
        && (turn.user_finalized || turn.turn_complete || turn.since_last_user_chunk >= Duration::from_millis(750))
}

impl LiveHome {
    pub(super) fn new(tools: Arc<Tools>) -> Self {
        Self {
            tools,
            turns: Turns::default(),
        }
    }

    pub(super) fn close(&self) {
        self.turns.closed.store(true, Ordering::Release);
    }

    pub(crate) async fn command(&self, dialog: &Dialog, text: &str, cmd: &str, transcript: bool) -> Outcome {
        if !fastcmd::direct_home_command(cmd) {
            return Outcome::Pass;
        }
        let turn = dialog.user_turn_snapshot();
        if turn.turn_id == 0 || turn.text != text || !settled(&turn) {
            return if transcript { Outcome::Taken } else { Outcome::Pass };
        }
        self.turns
            .run(
                turn.turn_id,
                transcript,
                || {
                    let now = dialog.user_turn_snapshot();
                    !dialog.stop_requested() && now.turn_id == turn.turn_id && now.text == text
                },
                self.tools.live_home_command(cmd),
            )
            .await
    }

    pub(super) async fn delegated(&self, dialog: &Dialog, task: &str) -> Outcome {
        let mut turn = dialog.user_turn_snapshot();
        let id = turn.turn_id;
        // Dispatch the actual user transcript, never a model-generated device command.
        if fastcmd::home_request(task) || fastcmd::home_request(&turn.text) || self.tools.speaker_handles(task) {
            for _ in 0..32 {
                if settled(&turn) || self.turns.closed.load(Ordering::Acquire) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
                turn = dialog.user_turn_snapshot();
                if dialog.stop_requested() || (id != 0 && id != turn.turn_id) {
                    return Outcome::Taken;
                }
            }
        }
        if self.turns.closed.load(Ordering::Acquire) {
            return Outcome::Taken;
        }
        if turn.text.is_empty() {
            return Outcome::Pass;
        }
        let cmd = fastcmd::canon_name(&turn.text);
        if self.tools.speaker_handles(&cmd) {
            return Outcome::Taken;
        }
        self.command(dialog, &turn.text, &cmd, false).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    fn success() -> FastHomeReply {
        FastHomeReply {
            route: "Home Assistant",
            answer: "Готово.".into(),
            ok: true,
            silent: true,
        }
    }

    #[test]
    fn live_home_only_immediate_commands() {
        for cmd in [
            "Включи ёлку.",
            "Джарвис, выключи свет на кухне",
            "Установи температуру 22 градуса",
            "Сделай лампу синей",
        ] {
            assert!(fastcmd::direct_home_command(cmd), "{cmd}");
        }
        for cmd in [
            "Когда начинается школа?",
            "Почему дома холодно?",
            "Подготовь дом к отъезду",
            "Не включай свет",
            "Включи свет через час",
            "Выключи свет и проверь почту",
            "Включи свет если темно",
            "Поставь таймер на 10 минут",
            "Включи музыку",
            "Как включить ёлку?",
        ] {
            assert!(!fastcmd::direct_home_command(cmd), "{cmd}");
        }
    }

    #[tokio::test]
    async fn live_home_callback_and_transcript_race() {
        let count = AtomicUsize::new(0);
        let run = || async {
            count.fetch_add(1, Ordering::Relaxed);
            tokio::task::yield_now().await;
            Some(success())
        };
        for first in [true, false] {
            let gate = Turns::default();
            let (a, b) = tokio::join!(biased;
                gate.run(1, first, || true, run()),
                gate.run(1, !first, || true, run()));
            assert!(matches!((a, b), (Outcome::Reply(_), Outcome::Taken)));
            // A local readback can reset the turn ID before the delayed callback.
            let later = gate.run(2, false, || true, run()).await;
            assert_eq!(matches!(later, Outcome::Taken), first);
        }
        assert_eq!(count.load(Ordering::Relaxed), 3);
    }

    #[tokio::test]
    async fn live_home_miss_cancellation_and_stale_turn() {
        let gate = Turns::default();
        let never = || async { panic!("replayed device operation") };
        assert!(matches!(gate.run(1, false, || false, never()).await, Outcome::Taken));
        assert!(matches!(
            gate.run(1, true, || true, async { None }).await,
            Outcome::Pass
        ));
        assert!(matches!(gate.run(1, false, || true, never()).await, Outcome::Pass));
        assert!(
            tokio::time::timeout(
                Duration::from_millis(10),
                gate.run(2, false, || true, std::future::pending())
            )
            .await
            .is_err()
        );
        assert!(matches!(gate.run(2, true, || true, never()).await, Outcome::Taken));
        assert!(matches!(
            gate.run(3, false, || true, async { Some(success()) }).await,
            Outcome::Reply(_)
        ));
    }

    #[tokio::test]
    async fn live_home_unsettled_command_waits_for_transcript_but_passes_delegation() {
        let dir = std::env::temp_dir().join(format!("jarvis-home-unsettled-{}", crate::chatgpt::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let host = crate::plugins::Host::new(dir.clone(), crate::plugins::Hooks::default());
        let tools = Arc::new(Tools::new(host, crate::settings::Store::open(dir.join("settings.json")).unwrap()));
        let home = LiveHome::new(tools);
        let dialog = Dialog::new(Arc::new(crate::journal::Journal::default()), "chatgpt", "тест");
        dialog.on_user("Включи свет");
        assert!(matches!(home.command(&dialog, "Включи свет", "включи свет", true).await, Outcome::Taken));
        assert!(matches!(home.command(&dialog, "Включи свет", "включи свет", false).await, Outcome::Pass));
        assert!(matches!(home.command(&dialog, "Другое", "включи свет", false).await, Outcome::Pass));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(feature = "lua")]
    #[tokio::test]
    async fn live_home_delegation_keeps_questions_with_the_plugin() {
        use crate::{
            chatgpt::{Brain, ChatGptSession, Open, SESSIONS, brain_request, new_id},
            journal::Journal,
            plugins::{Hooks, Host},
            session::Session,
            settings::Store,
        };
        use serde_json::{Value, json};
        let dir = std::env::temp_dir().join(format!("jarvis-home-{}", new_id()));
        let plugin = dir.join("plugins/example-llm");
        std::fs::create_dir_all(&plugin).unwrap();
        std::fs::write(plugin.join("plugin.json"), r#"{"id":"example-llm","name":"Example","version":"1.0.0","kind":"lua","category":"assistant","main":"main.lua","api":1,"provides":["llm"]}"#).unwrap();
        std::fs::write(
            plugin.join("main.lua"),
            r#"return {chat=function(req) return "plugin:" .. req.messages[#req.messages].content end}"#,
        )
        .unwrap();
        let host = Host::new(dir.clone(), Hooks::default());
        host.load().await;
        let tools = Arc::new(Tools::new(
            host.clone(),
            Store::open(dir.join("settings.json")).unwrap(),
        ));
        let brain = Brain::plugin_with_home(host.clone(), "example-llm", tools);
        // Run only the real voice.brain callback. Never open a microphone/RTC
        // session or let a missing provider close the mock call during a yield.
        let idle = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let s = ChatGptSession::open(
            idle.handle(),
            Open {
                plugin_started: false,
                dot_id: String::new(),
                provider_managed: false,
                speaker: None,
                host,
                voice: "cove".into(),
                thread: Value::Null,
                instructions: String::new(),
                brain: Some(brain),
                timers: None,
                journal: Arc::new(Journal::default()),
                memory: None,
                proxy: None,
            },
        );
        idle.shutdown_background();
        SESSIONS.lock().unwrap().insert(s.id.clone(), Arc::downgrade(&s));
        let ask = |task: &str| brain_request(json!({"id":s.id,"task":task}));
        let question = "Почему дома холодно?";
        s.dialog.on_user_final(question);
        assert_eq!(ask(question).await.unwrap(), format!("plugin:{question}"));
        s.dialog.finish_turn("ответ");
        s.dialog.on_user_final("Включи свет");
        // An unconfigured home must not swallow the request.
        assert_eq!(ask("Включи свет").await.unwrap(), "plugin:Включи свет");
        s.dialog.finish_turn("ответ");
        s.dialog.on_user_final("Включи лампу");
        let home = s.live_home().unwrap();
        let id = s.dialog.utterance().0;
        assert!(matches!(
            home.turns.run(id, true, || true, async { Some(success()) }).await,
            Outcome::Reply(_)
        ));
        s.dialog.finish_for_readback();
        s.dialog.note_tool_call();
        assert_eq!(ask("Включи лампу").await.unwrap(), "");
        SESSIONS.lock().unwrap().remove(&s.id);
        s.cancel();
        let _ = std::fs::remove_dir_all(dir);
    }
}
