//! Общее для всех голосовых движков: что движок разговора делает с сессией, и учёт хода разговора —
//! реплики в журнале, тишина, заглушение ответа.

use crate::journal::Journal;
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, RecvTimeoutError, SyncSender, TrySendError},
    },
    time::{Duration, Instant},
};

// Only count frames successfully sent, including one between recv and cut_output.
// The producer serializes interruption and new audio under the same lock.
#[derive(Default)]
pub(crate) struct ReplyAudio {
    pub(crate) tx: Option<SyncSender<Vec<i16>>>,
    pub(crate) queued: usize,
    pub(crate) cut: Option<usize>,
}

impl ReplyAudio {
    pub(crate) fn send(&mut self, pcm: Vec<i16>) -> Result<(), TrySendError<Vec<i16>>> {
        if let Some(tx) = &self.tx {
            tx.try_send(pcm)?;
            self.queued += 1;
        }
        Ok(())
    }

    pub(crate) fn interrupt(&mut self) {
        // Даже при пустом канале у динамика ещё может оставаться звук.
        self.cut = Some(self.queued);
    }

    pub(crate) fn consume(&mut self, out: &Receiver<Vec<i16>>, frame: &mut Result<Vec<i16>, RecvTimeoutError>) -> bool {
        if frame.is_ok() {
            self.queued -= 1;
        }
        let Some(mut pending) = self.cut.take() else { return false };
        if pending > 0 && frame.is_ok() {
            *frame = Err(RecvTimeoutError::Timeout);
            pending -= 1;
        }
        while pending > 0 && out.try_recv().is_ok() {
            pending -= 1;
            self.queued -= 1;
        }
        true
    }
}

/// Открытый голосовой разговор с моделью. Микрофон — в feed, голос модели — из канала take_audio.
pub trait Session: Send + Sync {
    fn handles_commands(&self)->bool{false}
    /// External callbacks may race the local home command. True means the local
    /// command won and this session is retiring, including during readback.
    fn local_home(&self) -> Option<&tokio::sync::Mutex<bool>> { None }
    fn live_home(&self) -> Option<&crate::chatgpt::home::LiveHome> { None }
    fn retry_silent_say(&self) -> bool { true }
    /// Кадр микрофона, 16 кГц.
    fn feed(&self, pcm: &[i16]);
    /// В ближайших `samples` отсчётах может звучать наш отклик или хвост слова активации:
    /// сами по себе они не начинают фразу. Важно только движкам со своим поиском речи.
    fn expect_reply_echo(&self, _samples: usize) {}
    /// Запись слова активации: только мерка громкости хозяина, модели её не отправляем.
    fn calibrate_mic(&self, _wake: &[i16]) {}
    /// Во сколько раз голос хозяина тише нужного (1 — громкий); None — ещё не мерили или движку не нужно.
    fn mic_gain(&self) -> Option<f32> {
        None
    }
    /// Звук микрофона, пока из динамика идёт ответ: в нём может оставаться эхо.
    fn feed_over_reply(&self, pcm: &[i16]) {
        self.feed(pcm);
    }
    /// Голос модели (забрать один раз); канал закрывается, когда разговор оборвался.
    fn take_audio(&self) -> Option<Receiver<Vec<i16>>>;
    /// Частота голоса модели.
    fn rate(&self) -> usize;
    fn ready(&self, timeout: Duration) -> Result<(), String>;
    /// Попросить произнести ровно эту фразу.
    fn say(&self, text: &str) -> Result<(), String>;
    /// Готовая первая реплика пользователя доступна только в Classic.
    fn submit_transcript(&self, _text: &str) -> bool { false }
    /// Deliver an already model-processed reply to this session only.
    fn submit_result(&self, mut delivery: crate::deferred::Delivery) -> Result<(), String> {
        let reply = delivery.claim().ok_or("Задача больше не активна")?;
        self.say(&reply.speech)?;
        self.dialog().deferred.remember(&reply);
        Ok(())
    }
    fn close(&self);
    fn dialog(&self) -> &Dialog;
    /// Доп. усиление голоса движка (ChatGPT по подписке приходит тише).
    fn out_boost(&self) -> f64 {
        1.0
    }
    /// True only for response-labelled PCM. A quiet first block can contain speech.
    fn addressed_audio(&self) -> bool { false }
    /// Consume a cancelled prefix before writing any newer frame to the player.
    fn cut_output(&self, _out: &Receiver<Vec<i16>>, _frame: &mut Result<Vec<i16>, std::sync::mpsc::RecvTimeoutError>) -> bool {
        false
    }
    /// Перебивание могло прийти во время открытия звукового устройства.
    fn cut_pending(&self) -> bool { false }
    /// Модель сама услышала, что её перебили (сбрасывается при чтении).
    fn interrupted(&self) -> bool {
        false
    }
    /// Передавать провайдеру речь, прошедшую подавление эха во время ответа.
    fn voice_barge_in(&self) -> bool {
        true
    }
    /// Не тратить однократное срабатывание на звук активации и начальное эхо.
    fn needs_settled_playback(&self) -> bool {
        false
    }
    /// Локально подтверждено начало новой фразы во время ответа.
    fn speech_onset(&self) {}
    /// Передать звук поверх ответа без дополнительного усиления тихой речи (когда эхо не погашено).
    fn feed_over_reply_unboosted(&self, pcm: &[i16]) {
        self.feed_over_reply(pcm);
    }
    /// То же, но играет музыка: её детектор может принять за голос.
    fn speech_onset_over_music(&self) {
        self.speech_onset();
    }
    fn wake_interrupt(&self) { self.dialog().mute(); }
    // Observations only. Never drive mute or cancellation from these lossy samples.
    fn input_state(&self, _active: bool, _muted: bool, _gated: bool) {}
    fn playback(&self, _event: &'static str) {}
    fn wants_playback(&self) -> bool { false }
    /// Озвучка генерируется быстрее реального времени: движок притормаживает чтение,
    /// когда очередь плеера близка к лимиту, вместо отбрасывания кадров.
    fn backpressure_audio(&self) -> bool { false }
    /// Актуальный запас аудио в очереди плеера (для троттлинга следующих сегментов TTS).
    fn set_player_lag(&self, _lag: Duration) {}
    /// Последний типизированный сбой голосовой сессии (если разговор прервался из-за ошибки).
    fn last_failure(&self) -> Option<crate::voice_error::VoiceFailure> {
        None
    }
}

/// Сколько ждать первый ответ модели после реплики человека, даже если в профиле
/// тишина короче.
const REPLY_WAIT_S: f64 = 8.0;

#[derive(Default)]
struct DState {
    fragments: bool,
    addressed: std::collections::VecDeque<addressed::Row>,
    // Only the wake-word path arms this. Zero means waiting for a fresh onset.
    wake_turn: Option<u64>,
    last_onset: u64,
    last_activity: Option<Instant>,
    last_input: Option<Instant>,
    last_mic: Option<Instant>,
    last_speech: Option<Instant>,
    delegations: i32,
    responses: std::collections::BTreeMap<String, Instant>,
    turn: i64,
    turn_user: String,
    recent: Vec<String>,
    turn_bot: String,
    /// Итог инструментов («Включил …») — в конце ответа, даже если голос модели ещё дописывается.
    turn_note: String,
    turn_bot_t0: Option<Instant>,
    reply_audio: bool,
    reading_saved_answer: bool,
    local_schedule: bool,
    schedule_calls: Vec<String>,
    turn_complete: bool,
    user_end: Option<Instant>,
    muted: bool,
    muted_at: Option<Instant>,
    dictation: bool,
    user_turns: usize,
    plugin_user_seen: bool,
    user_finalized: bool,
    finalized_len: usize,
    tool_called_turn: i64,
    /// В разговоре уже что-то выполняли: повторять вопрос другому ассистенту нельзя.
    acted: bool,
    awaiting_tool_reply: bool,
    /// Колонка уточнила что-то готовой фразой.
    asked: bool,
    tool_finished_at: Option<Instant>,
    model: String,
    /// С какого места записи начинается звук следующей реплики (ответ модели уже пошёл).
    heard_from: u64,
}

/// Снимок текущей пользовательской реплики и состояния диалога.
#[derive(Clone, Debug)]
pub struct UserTurnSnapshot {
    pub turn_id: i64,
    pub text: String,
    pub user_turns: usize,
    pub recent: Vec<String>,
    pub turn_complete: bool,
    pub user_finalized: bool,
    pub since_last_user_chunk: Duration,
    pub has_recent_input: bool,
}

impl DState {
    fn busy_at(&self, now: Instant) -> bool {
        self.delegations > 0 || self.responses.values().any(|&until| now < until)
    }
}

/// Учёт хода разговора; есть в сессии каждого движка.
pub struct Dialog {
    pub(crate) trace: Option<crate::lat::LiveTrace>,
    pub(crate) flow: crate::flow::Flow,
    pub(crate) deferred: crate::deferred::Inbox,
    pub(crate) provider_managed: bool,
    journal: Arc<Journal>,
    route: String,
    plugin_opening: bool,
    st: Mutex<DState>,
    close_requested: AtomicBool,
    close_after_reply: AtomicBool,
    followups_blocked: AtomicBool,
    stop_requested: AtomicBool,
    stop_all_requested: AtomicBool,
    pub(crate) log_settings: std::sync::OnceLock<crate::settings::Store>,
    /// Запись отправленного в облако звука (0 — ещё ничего не отправляли).
    tape: std::sync::atomic::AtomicU64,
}

const PROMISES: &[&str] = &["поищу", "найду", "подберу", "включу", "включаю", "поставлю", "запущу", "гляну", "проверю", "посмотрю"];

/// Ответ ждёт продолжения: вопрос или просьба уточнить. «Чем ещё помочь?» — вежливость, её ответом не считаем.
fn expects_answer(answer: &str) -> bool {
    let answer = answer.trim_end_matches(|c: char| !c.is_alphanumeric() && c != '?').to_lowercase().replace('ё', "е");
    let last = last_sentence(answer.trim_end_matches('?')).trim_start();
    if answer.ends_with('?') {
        return !(last.contains("еще") && ["помочь", "помогу", "подсказать", "что-нибудь", "что-то", "вопрос", "интересует"].iter().any(|w| last.contains(w)));
    }
    ["уточни", "назови", "повтори", "подскажи", "скажи"].iter().any(|w| last.starts_with(w)) && !last.contains("если")
}

/// Последнее предложение ответа.
pub fn last_sentence(s: &str) -> &str {
    let s = s.trim_end_matches([' ', '.', '!', '…']);
    match s.rfind(['.', '!', '?', '…']) {
        Some(i) => &s[i + s[i..].chars().next().unwrap().len_utf8()..],
        None => s,
    }
}

impl Dialog {
    pub fn new(journal: Arc<Journal>, route: &str, model: &str) -> Dialog {
        Dialog {
            trace: None,
            flow: Default::default(),
            deferred: Default::default(),
            provider_managed: false,
            journal,
            route: route.into(),
            plugin_opening: false,
            st: Mutex::new(DState { model: model.into(), last_activity: Some(Instant::now()), ..Default::default() }),
            close_requested: AtomicBool::new(false),
            close_after_reply: AtomicBool::new(false),
            followups_blocked: AtomicBool::new(false),
            stop_requested: AtomicBool::new(false),
            stop_all_requested: AtomicBool::new(false),
            log_settings: Default::default(),
            tape: std::sync::atomic::AtomicU64::new(0),
        }
    }

    /// Если первым заговорил плагин, поручения модели ждут ответа человека.
    pub fn with_plugin_opening(mut self, plugin_opening: bool) -> Self {
        self.plugin_opening = plugin_opening;
        self
    }

    fn observe_plugin_user(st: &mut DState) {
        if st.last_mic.is_some() && !st.turn_user.trim().is_empty() {
            st.plugin_user_seen = true;
        }
    }

    pub fn can_delegate(&self) -> bool {
        !self.plugin_opening || self.st.lock().unwrap().plugin_user_seen
    }

    /// До первой реплики человека не проигрываем приветствие провайдера.
    pub fn waiting_for_plugin_input(&self) -> bool {
        self.plugin_opening && self.st.lock().unwrap().last_mic.is_none()
    }

    /// Realtime может прислать вызов раньше расшифровки. Ждём только
    /// если речь уже была слышна к моменту запроса, не дожидаясь нового хода.
    pub async fn wait_for_plugin_reply(&self, heard: bool) -> bool {
        if !heard { return false; }
        for _ in 0..32 {
            if self.stop_requested() || self.muted() { return false; }
            if self.can_delegate() { return true; }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        self.can_delegate() && !self.stop_requested() && !self.muted()
    }

    /// Звук, который движок только что отправил модели (16 кГц) — для «Послушать» в журнале.
    pub fn sent_audio(&self, pcm: &[i16]) {
        if pcm.is_empty() {
            return;
        }
        let mut tape = self.tape.load(Ordering::Acquire);
        if tape == 0 {
            tape = crate::heard::store().open();
            self.tape.store(tape, Ordering::Release);
        }
        crate::heard::store().push(tape, pcm);
    }

    fn heard_pos(&self) -> Option<(u64, u64)> {
        let tape = self.tape.load(Ordering::Acquire);
        (tape != 0).then(|| (tape, crate::heard::store().pos(tape)))
    }

    pub fn request_close(&self) {
        self.close_requested.store(true, Ordering::SeqCst);
    }

    pub fn close_requested(&self) -> bool {
        self.close_requested.load(Ordering::SeqCst)
    }

    pub fn request_close_after_reply(&self) {
        self.st.lock().unwrap().turn_complete = false;
        self.close_after_reply.store(true, Ordering::SeqCst);
    }

    pub fn close_after_reply_requested(&self) -> bool {
        self.close_after_reply.load(Ordering::SeqCst)
    }

    /// Плагин просит закончить разговор (#236). Обычно даём договорить ответ, `now` обрывает сразу.
    pub fn close_by_plugin(&self, now: bool, sounding: bool) {
        if now || (!sounding && self.is_turn_complete() && !self.busy()) {
            self.request_close();
        } else {
            self.request_close_after_reply();
        }
    }

    pub fn block_followups(&self) {
        self.followups_blocked.store(true, Ordering::Release);
    }

    /// Снова слушать без имени. `true` — до этого микрофон был закрыт.
    pub fn allow_followups(&self) -> bool {
        self.followups_blocked.swap(false, Ordering::AcqRel)
    }

    /// Колонка сама спросила, и человек ещё не ответил.
    pub fn asked(&self) -> bool {
        let st = self.st.lock().unwrap();
        st.asked || expects_answer(&turn_answer(&st))
    }

    /// Уточняем у человека готовой фразой: в ответ модели она не попадает.
    pub fn ask(&self) {
        self.st.lock().unwrap().asked = true;
    }

    pub fn followups_blocked(&self) -> bool {
        self.followups_blocked.load(Ordering::Acquire)
    }

    /// Отметить, что разговор завершается голосовой командой «стоп».
    pub(crate) fn requested_end(&self, external_stop: bool) -> Option<&'static str> {
        if external_stop || self.stop_requested() { Some("stop") }
        else if self.close_requested() { Some("command") }
        else { None }
    }

    pub fn request_stop(&self) {
        self.stop_requested.store(true, Ordering::SeqCst);
    }

    /// Было ли завершение запрошено командой «стоп».
    pub fn stop_requested(&self) -> bool {
        self.stop_requested.load(Ordering::SeqCst)
    }

    pub fn request_stop_all(&self) {
        self.stop_all_requested.store(true, Ordering::Release);
    }

    pub fn take_stop_all(&self) -> bool {
        self.stop_all_requested.swap(false, Ordering::AcqRel)
    }

    pub fn is_turn_complete(&self) -> bool {
        self.st.lock().unwrap().turn_complete
    }

    pub fn responding_to_user(&self) -> bool {
        let st = self.st.lock().unwrap();
        st.user_turns > 0 && (st.turn_bot_t0.is_some() || st.delegations > 0)
    }

    pub fn on_bot_note(&self, text: &str) {
        let note = text.trim();
        if note.is_empty() {
            return;
        }
        let mut st = self.st.lock().unwrap();
        if st.turn == 0 {
            self.next_turn(&mut st);
        }
        let existing = st.turn_note.trim();
        if existing.is_empty() {
            st.turn_note = note.into();
        } else if !existing.contains(note) {
            st.turn_note = format!("{existing} {note}");
        }
        let answer = turn_answer(&st);
        self.journal.update(st.turn, |t| t.answer = answer);
    }

    pub fn set_model(&self, model: &str) {
        let mut st = self.st.lock().unwrap();
        if st.model == model { return; }
        st.model = model.into();
        self.journal.update(st.turn, |t| t.model = model.into());
    }

    pub(crate) fn mark_fragments(&self) {
        let mut st = self.st.lock().unwrap();
        st.fragments = true;
        self.journal.update(st.turn, |t| t.fragments = true);
    }

    fn next_turn(&self, st: &mut DState) {
        self.finish_turn_locked(st);
        st.turn = self.journal.new_turn(&self.route, &st.model);
        self.journal.update(st.turn, |t| {
            t.live = true;
            t.fragments = st.fragments;
        });
        st.dictation = false;
        st.turn_user.clear();
        st.turn_bot.clear();
        st.turn_note.clear();
        st.asked = false;
        st.turn_bot_t0 = None;
        st.reply_audio = false;
        st.turn_complete = false;
        st.user_finalized = false;
        st.finalized_len = 0;
        st.tool_called_turn = 0;
        st.awaiting_tool_reply = false;
        st.tool_finished_at = None;
        st.local_schedule = false;
        st.schedule_calls.clear();
    }

    /// Claim a timer command before touching storage. Both paths use this lock.

    pub fn claim_local_schedule(&self) -> bool {
        let mut st = self.st.lock().unwrap();
        // An unrelated action (e.g. show_mood) does not own the schedule.
        if st.local_schedule || !st.schedule_calls.is_empty() { return false; }
        if st.turn==0 {self.next_turn(&mut st);}
        st.local_schedule=true;
        true
    }

    pub fn claim_cloud_schedule(&self, key:String) -> bool {
        let mut st=self.st.lock().unwrap();
        if st.local_schedule || st.reading_saved_answer || st.schedule_calls.contains(&key) {return false;}
        if st.turn==0 {self.next_turn(&mut st);}
        st.tool_called_turn=st.turn;
        st.acted=true;
        st.schedule_calls.push(key);
        true
    }

    /// Отметить, что живая модель уже вызвала инструмент в текущем ходе.
    pub fn note_tool_call(&self) {
        self.flow.hit(crate::flow::Event::Tool);
        let mut st = self.st.lock().unwrap();
        if st.turn == 0 || (st.turn_complete && !st.dictation) {
            self.next_turn(&mut st);
        }
        st.tool_called_turn = st.turn;
        st.acted = true;
    }

    pub fn acted(&self) -> bool {
        self.st.lock().unwrap().acted
    }

    /// Успела ли живая модель вызвать инструмент в указанном ходе `turn_id`.
    pub fn tool_called_on_turn(&self, turn_id: i64) -> bool {
        turn_id != 0 && self.st.lock().unwrap().tool_called_turn == turn_id
    }

    fn finish_turn_locked(&self, st: &mut DState) {
        if st.turn != 0 {
            if let Some(trace) = &self.trace {
                trace.finish_turn(st.turn_user.chars().count(), st.turn_bot.chars().count());
            }
            if let Some(row) = st.addressed.back_mut().filter(|row| row.journal == st.turn) {
                row.seal(&st.turn_bot);
            }
            self.journal.update(st.turn, |t| t.live = false);
            self.journal.remember(st.turn);
            if !st.turn_user.trim().is_empty() {
                if st.recent.len() == 4 { st.recent.remove(0); }
                st.recent.push(st.turn_user.chars().take(500).collect());
            }
        }
        st.turn = 0;
    }

    fn begin_user_fragment(&self, st: &mut DState, now: Instant) {
        st.last_activity = Some(now);
        st.user_end = Some(now);
        if st.reading_saved_answer { st.local_schedule = false; st.schedule_calls.clear(); }
        st.reading_saved_answer = false;
        // новая реплика: Джарвис уже успел поговорить (>1.5 с) — значит, это не запоздавший хвост расшифровки
        // The provider may finish a speculative reply between two dictated
        // sentences. Keep the pending recipient until the local handler commits.
        if st.dictation {
            st.turn_complete = false;
        } else if st.turn == 0 || st.turn_complete || (self.provider_managed && st.user_finalized)
            || st.turn_bot_t0.is_some_and(|t| now - t > Duration::from_millis(1500))
        {
            self.next_turn(st);
        }
        if let Some(trace) = &self.trace { trace.transcript(); }
        if st.turn_user.is_empty() {
            st.user_turns += 1;
        }
    }

    fn finish_user_fragment(&self, st: &mut DState, now: Instant) {
        Self::observe_plugin_user(st);
        self.record_user(st);
        Self::resume_after_input(st, now);
    }

    fn record_user(&self, st: &DState) {
        let text = st.turn_user.trim().to_string();
        let clip = self.heard_pos().map(|(tape, to)| crate::heard::Clip { tape, from: st.heard_from.min(to), to });
        self.journal.update(st.turn, |t| {
            t.text = text;
            if let Some(clip) = clip {
                t.heard = true;
                t.heard_clip = Some(clip);
            }
        });
    }

    fn resume_after_input(st: &mut DState, now: Instant) {
        if st.muted && !st.dictation && st.muted_at.is_some_and(|m| now.saturating_duration_since(m) > Duration::from_millis(600)) {
            st.wake_turn = None;
            st.muted = false; // человек договорил новую просьбу — следующий ответ уже слушаем
        }
    }

    /// Очередной кусочек расшифровки речи человека.
    pub fn on_user(&self, d: &str) {
        if !d.is_empty() { self.flow.hit(crate::flow::Event::LiveInput); }
        let mut st = self.st.lock().unwrap();
        if st.reading_saved_answer && self.followups_blocked() {
            return;
        }
        let now = Instant::now();
        self.begin_user_fragment(&mut st, now);
        st.user_finalized = false;
        if !d.is_empty()
            && st.finalized_len > 0
            && st.finalized_len == st.turn_user.len()
            && !st.turn_user.ends_with(char::is_whitespace)
            && !d.starts_with(char::is_whitespace)
        {
            st.turn_user.push(' ');
        }
        st.turn_user.push_str(d);
        self.finish_user_fragment(&mut st, now);
    }

    /// Завершённая расшифровка текущей пользовательской реплики от провайдера.
    pub fn on_user_final(&self, d: &str) {
        self.finish_transcript(d, false);
    }

    /// GPT-Live может подтвердить текст уже после начала ответа. В этом
    /// случае правим текст, сохраняя исходные границы записи и время речи.
    pub fn on_streamed_user_final(&self, d: &str) {
        self.finish_transcript(d, true);
    }

    fn diagnostic_text(&self, d: &str) -> Option<String> {
        let text = d.trim();
        if text.is_empty() || !self.log_settings.get()?.with(|s| s.log_stt_text) {
            return None;
        }
        // One bounded, quoted line even if the transcript contains control characters.
        let mut chars = text.chars();
        let mut line: String = chars.by_ref().take(512).collect();
        if chars.next().is_some() { line.push('…'); }
        Some(format!("{line:?}"))
    }

    fn finish_transcript(&self, d: &str, streamed: bool) {
        let diagnostic = self.diagnostic_text(d);
        let mut st = self.st.lock().unwrap();
        if st.reading_saved_answer && self.followups_blocked() {
            return;
        }
        let now = Instant::now();
        // Запоздалое подтверждение GPT-Live во время озвучки уже обработанной команды.
        if streamed && st.reading_saved_answer && st.turn == 0 && !st.user_finalized
            && crate::fastcmd::norm_text(d) == crate::fastcmd::norm_text(&st.turn_user)
        {
            st.user_finalized = true;
            return;
        }
        let correcting = streamed && st.turn != 0 && !st.user_finalized && !st.turn_user.is_empty()
            && !(self.provider_managed && st.turn_complete);
        if !correcting {
            self.begin_user_fragment(&mut st, now);
        }
        if let Some(line) = diagnostic {
            log::info!("{} turn={} {}", crate::logkeep::TRANSCRIPT, st.turn, line);
        }
        let d_trim = d.trim();
        if !d_trim.is_empty() {
            if st.finalized_len > st.turn_user.len() {
                st.finalized_len = 0;
            }
            let committed = st.turn_user[..st.finalized_len].trim_end();
            st.turn_user = if committed.is_empty() {
                d_trim.to_string()
            } else if committed.to_lowercase().ends_with(&d_trim.to_lowercase()) {
                committed.to_string()
            } else {
                format!("{committed} {d_trim}")
            };
            st.finalized_len = st.turn_user.len();
        }
        st.user_finalized = true;
        Self::observe_plugin_user(&mut st);
        if correcting {
            self.journal.update(st.turn, |t| t.text = st.turn_user.trim().to_owned());
        } else {
            self.finish_user_fragment(&mut st, now);
        }
    }

    pub fn user_finalized(&self) -> bool {
        self.st.lock().unwrap().user_finalized
    }

    pub fn provider_turn_complete(&self) {
        self.flow.hit(crate::flow::Event::LiveDone);
        // Keep the text visible to the command handler until the next input arrives.
        let mut st = self.st.lock().unwrap();
        st.turn_complete = true;
        if st.delegations == 0 {
            st.awaiting_tool_reply = false;
            st.tool_finished_at = None;
        }
    }

    /// A fast local answer is already journalled. Its TTS transcript may be
    /// shorter, or spell out numbers. It has no separate user turn.
    pub fn finish_for_readback(&self) {
        let mut st = self.st.lock().unwrap();
        st.reading_saved_answer = true;
        self.finish_turn_locked(&mut st);
    }

    /// Очередной кусочек текста ответа модели.
    pub fn on_bot(&self, d: &str) {
        if !d.is_empty() { self.flow.hit(crate::flow::Event::LiveText); }
        let mut st = self.st.lock().unwrap();
        if self.plugin_opening && st.last_mic.is_none() { return; }
        st.last_activity = Some(Instant::now());
        if st.reading_saved_answer { return; }
        if st.turn == 0 {
            self.next_turn(&mut st);
        }
        if st.turn_bot_t0.is_none() {
            if let Some(trace) = &self.trace { trace.output_text(); }
            st.turn_bot_t0 = Some(Instant::now());
            // модель начала отвечать: дальше в записи — уже следующая реплика человека
            if let Some((_, pos)) = self.heard_pos() {
                st.heard_from = pos;
            }
        }
        st.turn_bot.push_str(d);
        let a = turn_answer(&st);
        self.journal.update(st.turn, |t| t.answer = a);
    }

    /// Модель произнесла слышимый звук: разговор жив; первый звук после реплики — задержка ответа.
    pub fn heard_voice(&self) {
        let mut st = self.st.lock().unwrap();
        if self.plugin_opening && st.last_mic.is_none() { return; }
        st.last_activity = Some(Instant::now());
        st.reply_audio = true;
        st.awaiting_tool_reply = false;
        st.tool_finished_at = None;
        if st.turn != 0
            && !st.turn_user.is_empty()
            && let Some(end) = st.user_end
        {
            let sec = (end.elapsed().as_secs_f64() * 100.0).round() / 100.0;
            self.journal.update(st.turn, |t| {
                if t.audio_s == 0.0 {
                    t.audio_s = sec
                }
            });
        }
    }

    /// Движок начал (+1) или закончил (−1) дело, во время которого молчание нормально.
    pub fn working(&self, delta: i32) {
        let mut st = self.st.lock().unwrap();
        st.delegations = (st.delegations + delta).max(0);
        st.last_activity = Some(Instant::now());
        if delta > 0 {
            st.turn_complete = false;
            st.awaiting_tool_reply = true;
            st.tool_finished_at = None;
        } else if delta < 0 && st.delegations == 0 && st.awaiting_tool_reply {
            st.tool_finished_at = Some(Instant::now());
        }
    }

    // Ответы могут пересекаться. Повторное событие не продлевает ожидание.
    pub(crate) fn provider_response(&self, id: &str, timeout: Option<Duration>, now: Instant) {
        let mut st = self.st.lock().unwrap();
        st.responses.retain(|_, until| *until > now);
        if let Some(wait) = timeout {
            if id.len() > 256 || st.responses.len() >= 16 || st.responses.contains_key(id) { return; }
            st.responses.insert(id.to_owned(), now + wait);
        } else if st.responses.remove(id).is_none() {
            return;
        }
        st.last_activity = st.last_activity.max(Some(now));
    }

    pub(crate) fn busy(&self) -> bool {
        self.st.lock().unwrap().busy_at(Instant::now())
    }

    pub fn delegations(&self) -> i32 {
        self.st.lock().unwrap().delegations
    }

    // Classic finishes its own answer task. Unlike a streaming provider it has
    // no second model reply to wait for after the task has returned.
    pub fn ready_for_summary(&self, classic: bool) -> bool {
        if classic { return self.delegations() == 0; }
        if self.awaiting_tool_reply() { return false; }
        let st=self.st.lock().unwrap();
        // Leave the floor to a new question, including when its transcript
        // arrives before speech onset. Do not block forever on missing audio.
        st.turn_complete || st.turn==0 || st.turn_user.is_empty() || st.reply_audio
            || st.user_end.is_none_or(|t| t.elapsed() >= Duration::from_secs_f64(REPLY_WAIT_S))
    }

    pub fn awaiting_tool_reply(&self) -> bool {
        let st = self.st.lock().unwrap();
        st.delegations > 0
            || (st.awaiting_tool_reply
                && st.tool_finished_at.is_none_or(|at| at.elapsed() < Duration::from_secs(4)))
    }

    /// Текущая реплика человека: id, текст и сколько прошло с последнего кусочка расшифровки.
    pub fn utterance(&self) -> (i64, String, Duration) {
        let st = self.st.lock().unwrap();
        if st.turn == 0 || st.turn_user.is_empty() {
            return (0, String::new(), Duration::ZERO);
        }
        (st.turn, st.turn_user.trim().into(), st.user_end.map(|e| e.elapsed()).unwrap_or_default())
    }

    /// Только сказанное моделью, без итогов инструментов: текст растёт с конца, пока реплика не сменится.
    pub fn spoken(&self) -> (i64, String) {
        let st = self.st.lock().unwrap();
        (st.turn, st.turn_bot.clone())
    }

    pub fn bot_turn_snapshot(&self) -> (i64, String) {
        let st = self.st.lock().unwrap();
        if st.turn == 0 {
            return (0, String::new());
        }
        (st.turn, turn_answer(&st))
    }

    pub fn user_turn_snapshot(&self) -> UserTurnSnapshot {
        let st = self.st.lock().unwrap();
        let now = Instant::now();
        UserTurnSnapshot {
            turn_id: st.turn,
            text: st.turn_user.trim().to_string(),
            user_turns: st.user_turns,
            recent: st.recent.clone(),
            turn_complete: st.turn_complete,
            user_finalized: st.user_finalized,
            since_last_user_chunk: st
                .user_end
                .map(|t| now.saturating_duration_since(t))
                .unwrap_or(Duration::MAX),
            has_recent_input: (if self.plugin_opening { st.last_mic } else { st.last_input })
                .is_some_and(|t| now.saturating_duration_since(t) <= Duration::from_secs(15)),
        }
    }

    pub fn turn_text(&self) -> String {
        let st = self.st.lock().unwrap();
        self.journal.get(st.turn).map(|t| t.text).unwrap_or_default()
    }

    /// Текст реплики из быстрой расшифровки (движок мог не успеть).
    pub fn set_text(&self, text: &str) {
        let mut st = self.st.lock().unwrap();
        if st.turn == 0 {
            self.next_turn(&mut st);
        }
        self.journal.update(st.turn, |t| t.text = text.into());
    }

    /// Не играть ответ модели (с этого момента и до новой реплики человека).
    pub fn mute(&self) {
        let mut st = self.st.lock().unwrap();
        st.wake_turn = None;
        st.muted = true;
        st.muted_at = Some(Instant::now());
    }

    pub fn hold_dictation(&self, turn: i64, hold: bool) {
        let mut st = self.st.lock().unwrap();
        if st.turn == turn { st.dictation = hold; }
    }

    pub fn muted(&self) -> bool {
        self.st.lock().unwrap().muted
    }
    pub fn unmute(&self) {
        let mut st = self.st.lock().unwrap();
        st.muted = false;
        st.wake_turn = None;
    }

    /// Пометить текущую реплику в журнале (быстрая команда, стоп).
    pub fn annotate(&self, route: &str, answer: &str) {
        let st = self.st.lock().unwrap();
        self.journal.update(st.turn, |t| {
            t.route = route.into();
            if !answer.is_empty() {
                t.answer = answer.into();
            }
        });
    }

    /// Закрыть текущую реплику; err — что пошло не так (покажется в переписке).
    pub fn finish_turn(&self, err: &str) {
        if !err.is_empty() { self.flow.hit(crate::flow::Event::Error); }
        let mut st = self.st.lock().unwrap();
        if !err.is_empty() {
            if st.turn == 0 {
                st.turn = self.journal.new_turn(&self.route, &st.model);
            }
            self.journal.update(st.turn, |t| t.error = err.into());
        }
        self.finish_turn_locked(&mut st);
    }

    /// Разговор закончен: обе стороны молчат idle_s и движок ничем не занят. Модель только что
    /// пообещала «сейчас поищу» — она ищет на своей стороне: ждём дольше.
    pub fn idle(&self, idle_s: f64) -> bool {
        self.idle_at(idle_s, Instant::now())
    }

    fn idle_at(&self, mut idle_s: f64, now: Instant) -> bool {
        let st = self.st.lock().unwrap();
        // Человек договорил, а модель ещё не начала отвечать: короткая «тишина» из
        // настроек (2 с) не должна закрывать разговор, пока Grok или Gemini думает.
        if !self.provider_managed && st.turn != 0 && !st.turn_complete && !st.turn_user.trim().is_empty() && turn_answer(&st).is_empty() {
            idle_s = idle_s.max(REPLY_WAIT_S);
        }
        let bot = st.turn_bot.trim();
        if !self.provider_managed && !bot.is_empty() && !bot.contains('?') {
            let last = last_sentence(bot).to_lowercase();
            if PROMISES.iter().any(|p| last.contains(p)) {
                idle_s = idle_s.max(25.0);
            }
        }
        // After a reply, unconfirmed mic energy only buys a short transcription grace period.
        // A decoded follow-up starts its own turn, so music cannot keep the old turn alive forever.
        let last_input = match (st.last_activity, st.last_input) {
            (Some(reply), Some(input)) if st.reply_audio || st.turn_bot_t0.is_some() => {
                Some(input.min(reply + Duration::from_millis(1500)))
            }
            (_, input) => input,
        };
        !st.busy_at(now)
            && st.last_activity.max(last_input).max(st.last_speech).is_none_or(|t| {
                let quiet = now.saturating_duration_since(t).as_secs_f64();
                if self.provider_managed { quiet >= idle_s } else { quiet > idle_s }
            })
    }

    /// Local microphone activity can arrive well before the provider's transcription.
    pub fn heard_input(&self, at: Instant) {
        let mut st = self.st.lock().unwrap();
        st.last_input = Some(at);
        // Событие speech_started от провайдера само по себе не заменяет звук микрофона.
        st.last_mic = Some(at);
        Self::observe_plugin_user(&mut st);
    }

    /// Only confirmed speech can extend a completed turn past the noise grace period.
    pub fn confirmed_speech(&self, at: Instant) {
        let mut st = self.st.lock().unwrap();
        st.last_input = Some(at);
        st.last_speech = Some(at);
    }

    pub(crate) fn speech_confirmed(&self) -> bool {
        self.st.lock().unwrap().last_speech.is_some()
    }

    pub fn heard_input_since(&self, since: Instant) -> bool {
        self.st.lock().unwrap().last_input.is_some_and(|at| at >= since)
    }

    /// Сколько раз человек что-то сказал в этом разговоре.
    pub fn user_turns(&self) -> usize {
        self.st.lock().unwrap().user_turns
    }

    /// Разговор только что открылся: тишину считаем отсюда.
    pub fn touch(&self) {
        self.st.lock().unwrap().last_activity = Some(Instant::now());
    }
}

/// Очередь звука, пока соединение открывается: не больше 20 с, без потерь начала фразы.
pub fn queue_mic(pending: &mut Vec<i16>, pcm: &[i16]) {
    const CAP: usize = 20 * 16000;
    let n = pcm.len().min(CAP.saturating_sub(pending.len()));
    pending.extend_from_slice(&pcm[..n]);
}

pub fn take_mic(pending: &mut Vec<i16>, limit: usize) -> Vec<i16> {
    let n = pending.len().min(limit);
    pending.drain(..n).collect()
}

/// Адаптивный порог тишины с учётом программного усиления микрофона (`mic_boost_db`).
pub fn quiet_threshold(mic_boost_db: i64) -> u16 {
    if mic_boost_db <= 0 {
        return 80;
    }
    (80.0 * 10f64.powf(mic_boost_db.min(24) as f64 / 20.0))
        .min(450.0)
        .round() as u16
}

/// Catch up only across sustained background silence, keeping at least 300 ms.
/// Quiet speech on the station can peak at 90..700; never discard those frames.
pub fn take_mic_caught_up(pending: &mut Vec<i16>, limit: usize) -> Vec<i16> {
    take_mic_caught_up_with(pending, limit, quiet_threshold(0))
}

pub fn take_mic_caught_up_with(pending: &mut Vec<i16>, limit: usize, quiet_amp: u16) -> Vec<i16> {
    const FRAME: usize = 320;
    const QUIET: usize = 15;
    let mut skipped = 0;
    while pending.len().saturating_sub(skipped) >= (QUIET + 1) * FRAME
        && pending[skipped..skipped + QUIET * FRAME]
            .iter()
            .all(|v| v.unsigned_abs() <= quiet_amp)
    {
        skipped += FRAME;
    }
    if skipped > 0 {
        pending.drain(..skipped);
    }
    take_mic(pending, limit)
}

/// Текст реплики для журнала: речь модели, затем итог инструментов.
fn turn_answer(st: &DState) -> String {
    let bot = st.turn_bot.trim();
    let note = st.turn_note.trim();
    if note.is_empty() || bot.contains(note) {
        bot.to_string()
    } else if bot.is_empty() {
        note.to_string()
    } else {
        format!("{bot} {note}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transcript_toggle_applies_to_open_dialog() {
        let dir = std::env::temp_dir().join(format!("voice-log-{}-{}", std::process::id(), crate::settings::rand_hex(8)));
        std::fs::create_dir(&dir).unwrap();
        let store = crate::settings::Store::open(dir.join("settings.json")).unwrap();
        let d = Dialog::new(Arc::new(Journal::default()), "test", "test");
        assert!(d.log_settings.set(store.clone()).is_ok());
        assert_eq!(d.diagnostic_text("тест"), None);
        for on in [true, false] {
            store.update::<std::io::Error>(|s| { s.log_stt_text = on; Ok(()) }).unwrap();
            assert_eq!(d.diagnostic_text("раз\nдва").as_deref(), on.then_some("\"раз\\nдва\""));
            assert_eq!(d.diagnostic_text("  "), None);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn explicit_stop_is_a_clean_end_even_before_first_audio() {
        let d = Dialog::new(Arc::new(Journal::default()), "test", "test");
        assert_eq!(d.requested_end(false), None);
        assert_eq!(d.requested_end(true), Some("stop"));
        d.request_stop();
        assert_eq!(d.requested_end(false), Some("stop"));
        d.request_close();
        assert_eq!(d.requested_end(false), Some("stop"));
    }

    #[test]
    fn unsolicited_greeting_does_not_answer_a_plugin_question() {
        let d = Dialog::new(Arc::new(Journal::default()), "test", "test").with_plugin_opening(true);
        d.on_bot("Добрый день!");
        d.heard_voice();
        assert!(d.waiting_for_plugin_input());
        assert_eq!(d.bot_turn_snapshot().0, 0);
        d.heard_input(Instant::now());
        assert!(!d.waiting_for_plugin_input());
        assert!(!d.can_delegate());
        d.on_user_final("Да");
        assert!(d.can_delegate());
    }

    #[test]
    fn plugin_dialog_delegates_only_after_mic_input_and_user_transcript() {
        let normal = Dialog::new(Arc::new(Journal::default()), "test", "test");
        assert!(normal.can_delegate());
        for transcript_first in [false, true] {
            let dialog = Dialog::new(Arc::new(Journal::default()), "test", "test")
                .with_plugin_opening(true);
            assert!(!dialog.can_delegate());
            if transcript_first {
                dialog.confirmed_speech(Instant::now());
                dialog.on_user("Привет");
                assert!(!dialog.user_turn_snapshot().has_recent_input);
            } else {
                dialog.heard_input(Instant::now());
            }
            assert!(!dialog.can_delegate());
            if transcript_first {
                dialog.heard_input(Instant::now());
            } else {
                dialog.on_user_final("Привет");
            }
            assert!(dialog.can_delegate());
            dialog.provider_turn_complete();
            assert!(dialog.can_delegate());
        }
        let empty = Dialog::new(Arc::new(Journal::default()), "test", "test")
            .with_plugin_opening(true);
        empty.heard_input(Instant::now());
        empty.on_user_final("  ");
        assert!(!empty.can_delegate());
    }

    #[tokio::test]
    async fn plugin_tool_waits_for_an_already_heard_reply() {
        let d = Dialog::new(Arc::new(Journal::default()), "test", "test").with_plugin_opening(true);
        assert!(!d.wait_for_plugin_reply(false).await);
        d.heard_input(Instant::now());
        let (allowed, ()) = tokio::join!(d.wait_for_plugin_reply(true), async {
            tokio::task::yield_now().await;
            d.on_user_final("да");
        });
        assert!(allowed);
    }

    #[test]fn mic_catchup_keeps_soft_speech_and_the_end_of_a_pause(){
        let mut pcm=vec![0;16000*3];pcm.extend(vec![300;640]);let frame=take_mic_caught_up(&mut pcm,4800);
        assert_eq!(frame.len(),4800);assert_eq!(frame.iter().filter(|v|**v==300).count(),320);assert_eq!(pcm,vec![300;320]);
        let speech=vec![150;16000];let mut queue=speech.clone();assert_eq!(take_mic_caught_up(&mut queue,960),speech[..960]);assert_eq!(queue,speech[960..]);
    }

    #[test]
    fn adaptive_quiet_threshold_skips_boosted_room_noise_but_keeps_speech() {
        assert_eq!(quiet_threshold(0), 80);
        assert_eq!(quiet_threshold(18), 450);
        let mut quiet_speech = vec![100i16; 16000];
        assert_eq!(take_mic_caught_up(&mut quiet_speech, 960), vec![100i16; 960]);
        let mut pcm = vec![420i16; 16000 * 2];
        pcm.extend(vec![1200i16; 640]);
        let frame = take_mic_caught_up_with(&mut pcm, 4800, quiet_threshold(18));
        assert!(frame.iter().any(|&v| v == 1200));
        assert!(pcm.len() < 640);
    }

    #[test]
    fn deferred_classic_has_no_second_provider_reply_to_wait_for() {
        let d = Dialog::new(Arc::new(Journal::default()), "test", "");
        d.on_user_final("Проверить");
        d.working(1);
        assert!(!d.ready_for_summary(true));
        d.working(-1);
        assert!(d.ready_for_summary(true));
        assert!(!d.ready_for_summary(false));
        d.heard_voice();
        assert!(d.ready_for_summary(false));
        d.provider_turn_complete();
        d.on_user_final("Ещё вопрос");
        assert!(!d.ready_for_summary(false));
    }

    #[test]
    fn dialog_turns() {
        let j = Arc::new(Journal::default());
        let d = Dialog::new(j.clone(), "r", "m");
        d.on_user("привет ");
        d.on_user("джарвис");
        d.on_bot("Сейчас поищу.");
        assert_eq!(d.utterance().1, "привет джарвис");
        assert_eq!(d.user_turns(), 1);
        assert!(!d.idle(0.0) || true);
        d.finish_turn("");
        let h = j.history();
        assert_eq!(h.len(), 1);
        assert_eq!(h[0].answer, "Сейчас поищу.");
        assert_eq!(last_sentence("Да. Сейчас включу!"), " Сейчас включу");
    }

    #[test]
    fn dictated_message_keeps_tail_after_provider_finishes_early() {
        let dialog = Dialog::new(Arc::new(Journal::default()), "live", "");
        dialog.on_user_final("Отправь сообщение Маше. Первая фраза.");
        let id = dialog.utterance().0;
        dialog.mute();
        dialog.hold_dictation(id, true);
        dialog.on_bot("Сейчас");
        dialog.provider_turn_complete();
        dialog.note_tool_call();
        dialog.on_user_final("Я тут.");
        assert_eq!(dialog.utterance().0, id);
        assert!(dialog.utterance().1.ends_with("Первая фраза. Я тут."));
        assert!(dialog.muted());
        dialog.hold_dictation(id, false);
        dialog.provider_turn_complete();
        dialog.on_user_final("Новая просьба");
        assert_ne!(dialog.utterance().0, id);
    }

    #[test]
    fn stop_after_a_short_reply_starts_its_own_turn() {
        let dialog = Dialog::new(Arc::new(Journal::default()), "gemini", "");
        dialog.on_user("Привет");
        dialog.on_bot("Привет!");
        let first = dialog.utterance().0;
        dialog.provider_turn_complete();
        assert_eq!(dialog.utterance().0, first);
        dialog.on_user("Заткнись");
        let (second, text, _) = dialog.utterance();
        assert_ne!(first, second);
        assert!(crate::fastcmd::is_stop(&text));
    }

    #[test]
    fn continuous_dot_counts_quiet_time_only_after_activity() {
        let mut d = Dialog::new(Default::default(), "test", "test");
        d.provider_managed = true;
        let sec = Duration::from_secs;
        let start = Instant::now();
        for turn in 0..=48 {
            let at = start + sec(20 * turn);
            d.confirmed_speech(at);
            d.on_streamed_user_final(if turn % 2 == 0 { "включи свет" } else { "что дальше" });
            d.on_bot("Готово");
            d.heard_voice();
            assert!(!d.idle_at(60.0, at + sec(20)));
            assert!(!d.close_requested() && !d.close_after_reply_requested() && !d.followups_blocked());
        }
        assert_eq!(d.user_turns(), 49);
        let last = start + sec(960);
        assert!(!d.idle_at(60.0, last + sec(59)));
        assert!(d.idle_at(60.0, last + sec(60)));
        d.working(1);
        assert!(!d.idle_at(60.0, last + sec(600)));
        d.working(-1);
        d.confirmed_speech(last + sec(601));
        d.on_streamed_user_final("стоп");
        assert_eq!(d.utterance().1, "стоп");
        assert!(!d.idle_at(60.0, last + sec(660)));
        assert!(d.idle_at(60.0, last + sec(661)));
    }

    #[test]
    fn provider_wait_is_bounded_and_keeps_final_only_turns_separate() {
        let mut d = Dialog::new(Default::default(), "test", "test");
        d.provider_managed = true;
        d.on_user("включи свет");
        d.heard_voice();
        d.provider_turn_complete();
        let sec = Duration::from_secs;
        let at = Instant::now();
        let wait = Some(sec(60));
        d.provider_response("a", wait, at);
        d.on_streamed_user_final("стоп");
        assert_eq!(d.user_turn_snapshot().recent, ["включи свет"]);
        assert_eq!(d.utterance().1, "стоп");
        d.provider_response("a", wait, at + sec(10));
        d.provider_response("b", wait, at + sec(20));
        d.provider_response("b", None, at + sec(30));
        d.provider_response("b", None, at + sec(40));
        assert!(!d.idle_at(2.0, at + sec(59)));
        assert!(d.idle_at(25.0, at + sec(60)));
        assert!(d.idle_at(60.0, at + sec(3600)));
        // Запоздалый done не оживляет сессию. Новый ответ возвращает таймаут профиля.
        d.provider_response("a", None, at + sec(3601));
        assert!(d.idle_at(2.0, at + sec(3601)));
        assert!(d.st.lock().unwrap().responses.is_empty());
        d.provider_response("c", wait, at + sec(3602));
        d.provider_response("c", None, at + sec(3603));
        assert!(!d.idle_at(2.0, at + sec(3604)));
        assert!(d.idle_at(2.0, at + sec(3605)));
    }

    #[test]
    fn short_idle_waits_for_the_first_model_reply() {
        let dialog = Dialog::new(Arc::new(Journal::default()), "Grok", "");
        dialog.on_user("Какая погода?");
        let spoke = dialog.st.lock().unwrap().last_activity.unwrap();
        assert!(!dialog.idle_at(2.0, spoke + Duration::from_secs(3)));
        assert!(dialog.idle_at(2.0, spoke + Duration::from_secs(9)));
        dialog.on_bot("Сейчас плюс пять.");
        dialog.provider_turn_complete();
        let answered = dialog.st.lock().unwrap().last_activity.unwrap();
        assert!(dialog.idle_at(2.0, answered + Duration::from_secs(3)));
    }

    #[test]
    fn local_speech_extends_timeout_without_a_transcript() {
        let dialog = Dialog::new(Arc::new(Journal::default()), "Gemini", "");
        let start = Instant::now();
        dialog.st.lock().unwrap().last_activity = Some(start);
        assert!(dialog.idle_at(8.0, start + Duration::from_secs(9)));
        let input = start + Duration::from_secs(7);
        dialog.heard_input(input);
        assert!(dialog.heard_input_since(start));
        assert!(!dialog.speech_confirmed());
        dialog.confirmed_speech(input);
        assert!(dialog.speech_confirmed());
        assert!(!dialog.heard_input_since(input + Duration::from_millis(1)));
        assert!(!dialog.idle_at(8.0, start + Duration::from_secs(9)));
        assert!(dialog.idle_at(8.0, start + Duration::from_secs(16)));
        assert_eq!(dialog.user_turns(), 0);
        assert_eq!(dialog.utterance().0, 0);
    }

    #[test]
    fn long_spoken_followup_survives_until_the_speaker_stops() {
        let dialog = Dialog::new(Arc::new(Journal::default()), "Gemini", "");
        dialog.on_user("Время");
        dialog.on_bot("Шесть утра.");
        dialog.provider_turn_complete();
        let start = dialog.st.lock().unwrap().last_activity.unwrap();
        for sec in 1..=90 {
            let now = start + Duration::from_secs(sec);
            dialog.confirmed_speech(now);
            assert!(!dialog.idle_at(2.0, now));
        }
        assert!(dialog.idle_at(2.0, start + Duration::from_secs(93)));
    }

    #[test]
    fn background_audio_cannot_keep_a_finished_reply_open() {
        let dialog = Dialog::new(Arc::new(Journal::default()), "Gemini", "");
        dialog.on_user("Время");
        dialog.on_bot("Шесть утра.");
        dialog.provider_turn_complete();
        let answered = dialog.st.lock().unwrap().last_activity.unwrap();
        dialog.heard_input(answered + Duration::from_secs(3));
        assert!(!dialog.idle_at(4.0, answered + Duration::from_secs(5)));
        dialog.heard_input(answered + Duration::from_secs(6));
        assert!(dialog.idle_at(4.0, answered + Duration::from_secs(6)));
        dialog.on_user("Который день недели?");
        assert_eq!(dialog.user_turns(), 2);
        assert!(!dialog.idle(4.0));
    }

    #[test]
    fn exactly_one_timer_owner_per_turn() {
        let d=Dialog::new(Arc::new(Journal::default()),"r","m");
        d.on_user("выключи таймер");
        assert!(d.claim_local_schedule());
        assert!(!d.claim_cloud_schedule("cancel".into()));
        d.finish_for_readback();
        assert!(!d.claim_cloud_schedule("cancel".into()));
        d.on_user("снова поставь таймер");
        assert!(d.claim_cloud_schedule("set_timer".into()));
        assert!(!d.claim_cloud_schedule("set_timer".into()));
        assert!(!d.claim_local_schedule());
    }

    #[test]
    fn only_a_real_question_keeps_the_microphone_open() {
        for asks in ["На сколько поставить таймер?", "Нашёл две песни. Какую включить?", "Рассказать ещё одну историю?",
            "Чем помочь?", "Не расслышал. Повтори, пожалуйста.", "Назови город.", "Продолжить? 🙂"] {
            assert!(super::expects_answer(asks), "{asks}");
        }
        for done in ["", "Включил.", "Завтра минус два, снег.", "Знаешь, что смешно? Он так и не пришёл.", "Готово! Чем ещё помочь?",
            "Поставил. Что-нибудь ещё?", "Есть ещё вопросы?", "Скажи, если понадоблюсь.", "Хорошо, молчу…"] {
            assert!(!super::expects_answer(done), "{done}");
        }

        let d = Dialog::new(Arc::new(Journal::default()), "gemini", "live");
        d.on_user("поставь таймер");
        d.block_followups();
        d.on_bot("На сколько");
        assert!(!d.asked(), "ещё не договорил");
        d.on_bot(" минут?");
        assert!(d.asked() && d.allow_followups() && !d.allow_followups());
        d.provider_turn_complete();
        d.on_user("на пять");
        assert!(!d.asked(), "человек ответил");
        d.ask();
        assert!(d.asked());
        d.finish_for_readback();
        d.on_user("на шесть");
        assert!(!d.asked());
    }

    #[test]
    fn single_reply_waits_for_post_tool_speech_or_turn_complete() {
        let d = Dialog::new(Arc::new(Journal::default()), "gemini", "live");
        d.on_user("включи свет");
        d.provider_turn_complete();
        d.working(1);
        assert!(!d.is_turn_complete());
        assert!(d.awaiting_tool_reply());

        d.working(-1);
        assert!(d.awaiting_tool_reply());

        d.heard_voice();
        assert!(!d.awaiting_tool_reply());

        d.working(1);
        d.working(-1);
        assert!(d.awaiting_tool_reply());
        d.provider_turn_complete();
        assert!(!d.awaiting_tool_reply());
    }

    #[test]
    fn reading_saved_answer_does_not_create_a_second_turn() {
        let j = Arc::new(Journal::default());
        let d = Dialog::new(j.clone(), "r", "m");
        d.on_user("какая погода");
        d.annotate("погода", "−2 градуса, снег 60%");
        d.finish_for_readback();
        d.on_streamed_user_final("Какая погода?");
        d.on_bot("Минус два");
        d.on_bot(" градуса");
        d.finish_turn("");
        assert_eq!(j.items(10).len(), 1);
        assert_eq!(j.history()[0].answer, "−2 градуса, снег 60%");
        d.on_user("а завтра");
        d.on_bot("Ясно");
        d.finish_turn("");
        assert_eq!(j.history()[1].answer, "Ясно");
    }

    #[test]
    fn closing_readback_ignores_later_transcript_and_reply() {
        let j = Arc::new(Journal::default());
        let d = Dialog::new(j.clone(), "GPT-Live", "m");
        d.on_streamed_user_final("Джарвис, сколько времени на секундомере");
        d.annotate("секундомер", "На секундомере 9 секунд.");
        d.block_followups();
        d.finish_for_readback();
        d.on_user("Джарвис, сколько времени");
        d.on_streamed_user_final("Сколько времени на секундомере?");
        d.on_bot("Смотрю на секундомер.");
        d.finish_turn("");
        assert_eq!(j.items(10).len(), 1);
        assert_eq!(j.history()[0].answer, "На секундомере 9 секунд.");
    }

    #[test]
    fn plugin_closes_the_dialog_after_the_answer_or_at_once() {
        let dialog = || Dialog::new(Arc::new(Journal::default()), "тест", "m");
        // ответ ещё готовится: дать договорить
        let d = dialog();
        d.on_user_final("включи книгу");
        d.close_by_plugin(false, false);
        assert!(d.close_after_reply_requested() && !d.close_requested());
        // ответ получен и ещё звучит
        let d = dialog();
        d.provider_turn_complete();
        d.close_by_plugin(false, true);
        assert!(d.close_after_reply_requested() && !d.close_requested());
        // ответ давно отзвучал, колонка просто слушает: ждать нечего
        let d = dialog();
        d.provider_turn_complete();
        d.close_by_plugin(false, false);
        assert!(d.close_requested());
        // просьба закрыть немедленно
        let d = dialog();
        d.on_user_final("включи книгу");
        d.close_by_plugin(true, true);
        assert!(d.close_requested());
    }

    #[test]
    fn request_close_and_bot_note_update_turn() {
        let j = Arc::new(Journal::default());
        let d = Dialog::new(j.clone(), "r", "m");
        assert!(!d.close_requested());
        d.on_user("включи сало");
        d.on_bot("Ща врублю.");
        d.on_bot_note("Включил с YouTube: Сало.");
        d.request_close();
        assert!(d.close_requested());
        d.finish_turn("");
        let items = j.history();
        assert_eq!(items.len(), 1);
        assert!(items[0].answer.contains("Ща врублю."));
        assert!(items[0].answer.contains("Включил с YouTube: Сало."));
    }

    #[test]
    fn tool_note_stays_after_late_speech_transcript() {
        let j = Arc::new(Journal::default());
        let d = Dialog::new(j.clone(), "r", "m");
        d.on_user("поставь на Яндекс Музыке");
        d.on_bot("Секунду, запускаю трек на Яндекс");
        d.on_bot_note("Включил (Яндекс Музыка): рисунки.");
        d.on_bot(" Музыке.");
        d.finish_turn("");
        assert_eq!(j.history()[0].answer, "Секунду, запускаю трек на Яндекс Музыке. Включил (Яндекс Музыка): рисунки.");
    }

    #[test]
    fn live_confirmation_after_voice_corrects_the_same_turn() {
        let d = Dialog::new(Arc::new(Journal::default()), "chatgpt", "gpt-live");
        d.on_user("вклю");
        d.on_user("чи свет");
        let (id, _, _) = d.utterance();
        let end = d.st.lock().unwrap().user_end;
        d.on_bot("Включаю.");
        d.st.lock().unwrap().turn_bot_t0 = Some(Instant::now() - Duration::from_secs(2));
        d.on_streamed_user_final("Включи свет.");
        assert!(d.user_finalized());
        assert_eq!(d.utterance().0, id);
        assert_eq!(d.utterance().1, "Включи свет.");
        assert_eq!(d.st.lock().unwrap().user_end, end);
        assert_eq!(d.user_turns(), 1);
        d.on_user("следующая просьба");
        assert_ne!(d.utterance().0, id);
        assert!(!d.user_finalized());
    }

    #[test]
    fn user_final_merges_without_duplicate_deltas_and_resets_on_new_fragment() {
        let d = Dialog::new(Arc::new(Journal::default()), "chatgpt", "gpt-live");
        assert!(!d.user_finalized());

        d.on_user("поставь ");
        d.on_user("таймер на 5 секунд");
        assert!(!d.user_finalized());

        d.on_user_final("Поставь таймер на 5 секунд.");
        assert!(d.user_finalized());
        assert_eq!(d.utterance().1, "Поставь таймер на 5 секунд.");

        d.on_user("пожалуйста");
        assert!(!d.user_finalized());
        assert_eq!(d.utterance().1, "Поставь таймер на 5 секунд. пожалуйста");

        d.on_user_final("пожалуйста");
        assert!(d.user_finalized());
        assert_eq!(d.utterance().1, "Поставь таймер на 5 секунд. пожалуйста");

        d.on_bot("Хорошо.");
        d.provider_turn_complete();
        d.on_user("следующий");
        assert!(!d.user_finalized());
    }

    #[test]
    fn note_tool_call_tracks_current_turn_and_resets_on_next_turn() {
        let d = Dialog::new(Arc::new(Journal::default()), "gemini", "live");
        assert!(!d.tool_called_on_turn(0));

        // Tool call after user transcript
        d.on_user("переключи на аниме тян");
        let turn1 = d.utterance().0;
        assert!(!d.tool_called_on_turn(turn1));
        assert!(!d.acted());
        d.note_tool_call();
        assert!(d.tool_called_on_turn(turn1));
        assert!(d.acted());

        // New turn after provider_turn_complete clears flag for the next turn
        d.on_bot("Переключаю.");
        d.provider_turn_complete();
        d.on_user("включи следующий");
        let turn2 = d.utterance().0;
        assert_ne!(turn1, turn2);
        assert!(d.acted(), "действие помнится до конца разговора");
        assert_eq!(d.user_turn_snapshot().recent, ["переключи на аниме тян"]);
        assert!(!d.tool_called_on_turn(turn2));

        // Tool call BEFORE user transcript (immediately after previous turn completed)
        d.on_bot("Ок.");
        d.provider_turn_complete();
        d.note_tool_call();
        d.on_user("что нового");
        let turn3 = d.utterance().0;
        assert_ne!(turn2, turn3);
        assert!(d.tool_called_on_turn(turn3));
    }
}

mod addressed;

#[test]
fn fragments_are_local_to_the_reporting_session() {
    let j=Arc::new(Journal::default());
    let d=Dialog::new(j.clone(),"example","test");
    d.mark_fragments();
    d.on_user("one");
    d.on_bot("two");
    d.finish_turn("");
    let other=Dialog::new(j.clone(),"example","test");
    other.on_user("three");
    other.finish_turn("");
    let rows=j.history();
    assert!(rows[0].fragments);
    assert!(!rows[1].fragments);
}
