//! One local utterance after a station keyword. Ordinary assistant wake-ups skip this path.
use super::*;
use crate::{classic_voice::{Capture, wav}, plugins::wake_access::Target};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::json;

fn command_tail(text: &str, phrase: &str, includes_history: bool) -> Option<String> {
    let text = fastcmd::norm_text(text);
    let words: Vec<_> = text.split_whitespace().collect();
    let key: Vec<_> = phrase.split_whitespace().collect();
    if key.is_empty() { return None; }
    let tail = match words.windows(key.len()).rposition(|w| w == key.as_slice()) {
        Some(i) => words[i + key.len()..].join(" "),
        None if includes_history => return None,
        None => text,
    };
    (!tail.is_empty()).then_some(tail)
}

impl Engine {
    pub(super) fn plugin_wake_turn(&self, target: Target, clip: &[i16], epoch: u64) {
        let settings = self.store.get();
        let active = || self.speech_epoch.load(Ordering::Acquire) == epoch
            && self.store.wake_enabled() && !self.st.lock().unwrap().aborted;
        let deadline = Instant::now() + Duration::from_secs(12);
        let mut capture = Capture::local(settings.active_profile().effective_stt_silence_s(),
            f32::from_bits(self.input_bg_bits.load(Ordering::Relaxed)), 0);
        // The asynchronous spotter can report after the following verb has begun.
        capture.feed_chunks(&clip[clip.len().saturating_sub(RATE * 3 / 2)..]);
        let mut history = capture.in_speech();
        let mut frame = Vec::new();
        while active() && Instant::now() < deadline {
            std::mem::swap(&mut self.st.lock().unwrap().hold, &mut frame);
            let (_, turns) = capture.feed_chunks(&frame);
            frame.clear();
            for turn in turns {
                if self.host.wake_recipient(&target).is_none() { return; }
                let audio = STANDARD.encode(wav(&boost(&turn, settings.mic_boost_db)));
                let args = json!({"audio_b64":audio,"rate":16000,"format":"wav","language":settings.language});
                let response = self.rt.block_on(async {
                    tokio::time::timeout_at(deadline.into(), self.host.plugin_stt(&target.grant.stt, args)).await
                });
                if !active() { return; }
                let Ok(Ok(response)) = response else { self.earcon(false); return };
                let Some(text) = response.as_str().or_else(|| response["text"].as_str()) else {
                    self.earcon(false); return;
                };
                let Some(command) = command_tail(text, &target.grant.phrase, std::mem::take(&mut history)) else { continue };
                let Some(owner) = self.host.wake_recipient(&target) else { return };
                let reply = self.rt.block_on(owner.request("voice.command",
                    json!({"source":"keyword","phrase": &target.grant.phrase, "text":command}), Duration::from_secs(15)));
                let result = reply.as_ref().ok();
                let ok = result.is_some_and(|v| v["status"] == "handled");
                let answer = result.and_then(|v| v["answer"].as_str())
                    .unwrap_or(if ok { "Выполнено" } else { "Команда не принята" });
                if active() {
                    let id = self.journal.new_turn(&target.id, "");
                    self.journal.update(id, |turn| turn.answer = answer.chars().take(250).collect());
                    self.earcon(ok);
                }
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_dispatch_words_after_the_detected_phrase() {
        assert_eq!(command_tail("Включи лампу! Домой, включи ночник", "домой", true).as_deref(), Some("включи ночник"));
        assert_eq!(command_tail("включи лампу", "домой", true), None);
        assert_eq!(command_tail("Домой!", "домой", true), None);
        assert_eq!(command_tail("Включи песню", "играй", false).as_deref(), Some("включи песню"));
    }
}
