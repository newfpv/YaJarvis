use super::{Engine, INTERRUPTED, Mode, Profile, Session, Settings, voice_preview};
use serde_json::{Value, json};
use std::{
    fs,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

pub(super) const PHRASES: &[&str] = &[
    "Слушаю.",
    "Да?",
    "Я тут.",
    "Тут.",
    "Ага.",
    "Угу.",
    "Говори.",
    "На связи.",
    "Да, слушаю.",
    "Ну?",
    "Хм?",
    "М?",
];
pub(super) enum WakeCue {
    Voice(voice_preview::Sample),
    Alice,
}

/// Сколько после слова слушать перед откликом: микрофон отдаёт кадры по 80 мс, за три кадра
/// слитное «Джарвис, выключи свет» успевает показать, что фраза продолжается.
pub(super) const FOLLOW_ON_GAP: Duration = Duration::from_millis(240);
/// Неспешные голоса говорят «Да, слушаю.» полторы секунды.
const MAX_REPLY: Duration = Duration::from_millis(1900);
const CACHE_BUDGET: u64 = 4 << 20;

#[derive(Default)]
struct ManagerState {
    error: String,
    error_code: String,
    done: usize,
    total: usize,
    identity: String,
}

#[derive(Default)]
pub(super) struct WakeReplyManager {
    generation: AtomicU64,
    running: AtomicBool,
    state: Mutex<ManagerState>,
}

fn identity(profile: &Profile) -> (&str, &str, &str, &str) {
    let engine = if profile.is_classic() {
        profile.effective_tts_engine()
    } else {
        profile.engine.as_str()
    };
    let voice = if (profile.is_classic() || profile.engine == "eleven_realtime")
        && !profile.tts_voice.is_empty()
    {
        &profile.tts_voice
    } else {
        &profile.voice
    };
    // Для Gemini голос одинаков на всех Live-моделях — не привязываем кеш откликов к одной модели,
    // чтобы при переходе на запасную модель (например 2.5 Flash) отклики продолжали работать.
    let model = if engine == "gemini" {
        "gemini-live"
    } else {
        &profile.live_model
    };
    (engine, voice, model, &profile.tts_model)
}

fn profile_by_id(settings: &Settings, id: &str) -> Profile {
    let id = id.trim();
    settings
        .profiles
        .iter()
        .find(|p| !id.is_empty() && p.id == id)
        .cloned()
        .unwrap_or_else(|| settings.active_profile())
}

fn identity_key(profile: &Profile) -> String {
    let (engine, voice, _, tts_model) = identity(profile);
    let model_key = if profile.is_classic() { tts_model } else { "" };
    format!("{engine}|{voice}|{model_key}")
}

fn canonical_reply_name(profile: &Profile, phrase: &str) -> String {
    use sha2::{Digest, Sha256};
    let (engine, voice, _, tts_model) = identity(profile);
    let model_key = if profile.is_classic() { tts_model } else { "" };
    let data = serde_json::to_vec(&(engine, voice, model_key, "wake-reply/v2", phrase))
        .expect("wake reply key");
    format!("{}.pcm", hex::encode(Sha256::digest(data)))
}

fn legacy_reply_name(profile: &Profile, phrase: &str) -> String {
    let mut voice = profile.clone();
    let (_, v, model, _) = identity(profile);
    voice.voice = v.into();
    if profile.engine == "gemini" {
        voice.live_model = model.into();
    }
    voice_preview::stable_sample_name(&voice, &format!("wake-reply/v1/{phrase}"))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReplySet {
    Wake,
}

impl ReplySet {
    fn phrases(self) -> Vec<&'static str> {
        match self {
            Self::Wake => PHRASES.to_vec(),
        }
    }

    fn directory(self, data: &Path) -> std::path::PathBuf {
        let root = data.join("wake-replies");
        match self {
            Self::Wake => root,
        }
    }

    pub(super) fn name(self, profile: &Profile, phrase: &str) -> String {
        match self {
            Self::Wake => canonical_reply_name(profile, phrase),
        }
    }

    fn legacy_name(self, profile: &Profile, phrase: &str) -> String {
        match self {
            Self::Wake => legacy_reply_name(profile, phrase),
        }
    }

    fn key(self, profile: &Profile) -> String {
        match self {
            Self::Wake => identity_key(profile),
        }
    }

    fn valid(self, sample: &voice_preview::Sample) -> bool {
        match self {
            Self::Wake => short_enough(sample),
        }
    }

    fn read(self, path: &Path) -> Option<voice_preview::Sample> {
        voice_preview::Sample::read(path).filter(|s| self.valid(s))
    }

    fn read_phrase(self, directory: &Path, profile: &Profile, phrase: &str) -> Option<voice_preview::Sample> {
        self.read(&directory.join(self.name(profile, phrase)))
            .or_else(|| self.read(&directory.join(self.legacy_name(profile, phrase))))
    }

    fn count(self, directory: &Path, profile: &Profile) -> usize {
        self.phrases().iter().filter(|phrase| {
            self.read_phrase(directory, profile, phrase).is_some()
        }).count()
    }
}


/// Имена файлов откликов, которые ещё могут понадобиться: фразы профилей, чей голос на месте.
/// Остальное в `wake-replies/` недостижимо: имя файла — хэш движка, голоса и фразы, и по нему
/// нельзя понять, чей он был, поэтому мусор ищется от обратного — что не нужно ни одному профилю.
fn reply_cache_keep(
    profiles: &[Profile],
    voice_present: impl Fn(&str) -> bool,
) -> std::collections::HashSet<std::ffi::OsString> {
    let mut keep = std::collections::HashSet::new();
    for profile in profiles {
        if !voice_present(identity(profile).0) {
            continue;
        }
        for phrase in ReplySet::Wake.phrases() {
            keep.insert(ReplySet::Wake.name(profile, phrase).into());
            keep.insert(ReplySet::Wake.legacy_name(profile, phrase).into());
        }
    }
    keep
}

/// Стереть синтезированные отклики, не нужные ни одному профилю: голос удалён вместе с плагином,
/// профиль переключили на другой голос или удалили. Чужие файлы не трогаем — только наши
/// `<sha256>.pcm` и оборванные записи `<sha256>.pcm.tmp` таких же фраз.
fn sweep_reply_cache(
    directory: &Path,
    keep: &std::collections::HashSet<std::ffi::OsString>,
) -> usize {
    if !fs::symlink_metadata(directory).is_ok_and(|m| m.is_dir()) {
        return 0;
    }
    let Ok(entries) = fs::read_dir(directory) else {
        return 0;
    };
    let mut removed = 0;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let base = name.strip_suffix(".tmp").unwrap_or(name);
        let Some(stem) = base.strip_suffix(".pcm") else {
            continue;
        };
        if stem.len() != 64 || !stem.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        if keep.contains(std::ffi::OsStr::new(base)) {
            continue;
        }
        if entry.file_type().is_ok_and(|t| t.is_file()) && fs::remove_file(entry.path()).is_ok() {
            removed += 1;
        }
    }
    removed
}

fn tts_missing_for_replies(host: &crate::plugins::Host, settings: &Settings, profile: &Profile) -> String {
    if profile.is_classic() {
        match profile.effective_tts_engine() {
            "none" => return "Озвучка отключена (выбран режим «Без озвучки»)".into(),
            "alice" => return "Алиса говорит прямо на колонке и не сохраняет фразы быстрого отклика".into(),
            _ => {}
        }
    }
    crate::engine::tts_missing(host, settings, profile)
}

impl Engine {
    /// Текущий статус кеша и ручной генерации быстрых откликов для активного ассистента.
    pub fn wake_reply_status(&self) -> Value {
        self.reply_status_for("", ReplySet::Wake)
    }

    /// Статус откликов для профиля по ID (пусто или неизвестный ID — активный профиль).
    pub(crate) fn reply_status_for(&self, profile_id: &str, set: ReplySet) -> Value {
        let settings = self.store.get();
        let profile = profile_by_id(&settings, profile_id);
        let (engine, voice, model, _) = identity(&profile);
        let dir = set.directory(&self.data);
        let total = set.phrases().len();
        let missing = tts_missing_for_replies(&self.host, &settings, &profile);
        let running = self.wake_replies.running.load(Ordering::Acquire);
        let id_key = set.key(&profile);
        let st = self.wake_replies.state.lock().unwrap();
        let same_profile = st.identity == id_key;
        let done = st.done;
        let error = if same_profile { st.error.clone() } else { String::new() };
        let code = if same_profile { st.error_code.clone() } else { String::new() };
        drop(st);
        let ready = if running && same_profile { done } else { set.count(&dir, &profile) };
        json!({
            "voice_key": "",
            "busy": running && !same_profile,
            "engine": engine,
            "engine_name": crate::voice_error::provider_display(engine),
            "voice": if voice.is_empty() { "по умолчанию" } else { voice },
            "model": model,
            "ready": ready,
            "total": total,
            "running": running && same_profile,
            "done": ready,
            "error": error,
            "error_code": code,
            "can_generate": missing.is_empty(),
            "missing": missing,
            "profile": profile.id,
        })
    }

    /// Явный запуск генерации недостающих фраз по команде из панели.
    /// Без фоновых циклов и без прожига запасных ключей: при первом лимите сразу стоп.
    pub(crate) fn start_reply_generation(self: &Arc<Self>, profile_id: &str, set: ReplySet, _expected: &str) -> Result<Value, String> {
        let settings = self.store.get();
        let profile = profile_by_id(&settings, profile_id);
        let missing = tts_missing_for_replies(&self.host, &settings, &profile);
        if !missing.is_empty() {
            return Err(missing);
        }
        if self.talking() || self.player.playing() {
            return Err("Сейчас идёт разговор — дождитесь окончания".into());
        }
        if profile.engine == "gemini" {
            let keys = crate::gemini_pool::effective_keys(&settings.gemini_keys, &settings.gemini_key);
            let models = crate::gemini_pool::selected_live_models(&profile);
            let now = crate::gemini_pool::now_unix();
            if self.gemini_pool.candidates(&keys, &settings.gemini_key, &models, now).is_empty() {
                let tz = self.store.timezone();
                let f = self.gemini_pool.all_exhausted_failure(&keys, &models, now, &tz);
                return Err(format!("{}. {}", f.detail, f.action));
            }
        }
        let directory = set.directory(&self.data);
        let pending: Vec<(&'static str, std::path::PathBuf)> = set.phrases()
            .iter()
            .filter_map(|&phrase| {
                let ok = set.read_phrase(&directory, &profile, phrase).is_some();
                (!ok).then(|| (phrase, directory.join(set.name(&profile, phrase))))
            })
            .collect();
        if pending.is_empty() {
            return Ok(self.reply_status_for(&profile.id, set));
        }
        if self
            .wake_replies
            .running
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::Relaxed)
            .is_err()
        {
            return Err("Генерация фраз уже идёт".into());
        }

        let gen_id = self.wake_replies.generation.fetch_add(1, Ordering::SeqCst) + 1;
        let id_key = set.key(&profile);
        let total = set.phrases().len();
        let initial_ready = total.saturating_sub(pending.len());
        {
            let mut st = self.wake_replies.state.lock().unwrap();
            st.error.clear();
            st.error_code.clear();
            st.done = initial_ready;
            st.total = total;
            st.identity = id_key.clone();
        }

        let engine = self.clone();
        let profile_id = profile.id.clone();
        let status_id = profile.id.clone();
        std::thread::Builder::new()
            .name("wake-reply-gen".into())
            .stack_size(512 * 1024)
            .spawn(move || {
                struct RunGuard<'a>(&'a Engine);
                impl Drop for RunGuard<'_> {
                    fn drop(&mut self) {
                        self.0.wake_replies.running.store(false, Ordering::Release);
                    }
                }
                let _guard = RunGuard(&engine);
                let cancelled = || {
                    engine.wake_replies.generation.load(Ordering::SeqCst) != gen_id
                        || engine.talking()
                        || engine.player.playing()
                        || engine.store.with(|s| s.profiles.iter().find(|p| p.id == profile_id).is_none_or(|p| set.key(p) != id_key))
                };
                log::info!(
                    "Голосовые фразы: начинаю генерацию {} недостающих фраз (уже готово {initial_ready} из {}, движок={})",
                    pending.len(),
                    total,
                    profile.engine
                );
                let res = engine.record_replies(
                    set, settings,
                    &profile,
                    &directory,
                    &pending,
                    initial_ready,
                    &cancelled,
                );
                let now_ready = set.count(&directory, &profile);
                let mut st = engine.wake_replies.state.lock().unwrap();
                st.done = now_ready;
                match res {
                    Ok(recorded) => {
                        st.error.clear();
                        st.error_code.clear();
                        log::info!(
                            "Голосовые фразы: готово {now_ready} из {} (добавлено {recorded})",
                            total
                        );
                    }
                    Err((code, error)) if error == INTERRUPTED => {
                        st.error_code = code;
                        st.error = if now_ready > 0 {
                            format!("Генерация остановлена. Уже готово {now_ready} из {} фраз — они работают.", total)
                        } else {
                            "Генерация остановлена.".into()
                        };
                        log::info!("Голосовые фразы: генерация остановлена (готово {now_ready}/{})", total);
                    }
                    Err((code, error)) => {
                        st.error_code = code;
                        st.error = if now_ready > 0 {
                            format!("Остановлено на {now_ready} из {}: {error}. Уже готовые {now_ready} фраз сохранены и работают.", total)
                        } else {
                            format!("Не удалось сгенерировать фразы: {error}")
                        };
                        log::warn!("Голосовые фразы: остановил генерацию на {now_ready}/{}: {error}", total);
                    }
                }
            })
            .map_err(|e| {
                self.wake_replies.running.store(false, Ordering::Release);
                format!("не запустить поток генерации: {e}")
            })?;

        Ok(self.reply_status_for(&status_id, set))
    }

    pub fn cancel_wake_reply_generation(&self) {
        self.wake_replies.generation.fetch_add(1, Ordering::SeqCst);
    }

    pub(crate) fn cancel_reply_set(&self, profile_id: &str, set: ReplySet) {
        let key = self.store.with(|s| set.key(&profile_by_id(s, profile_id)));
        if self.wake_replies.state.lock().unwrap().identity == key {
            self.cancel_wake_reply_generation();
        }
    }

    pub(crate) fn clear_reply_cache(&self, profile_id: &str, set: ReplySet, _expected: &str) -> Result<usize, String> {
        let profile = self.store.with(|s| profile_by_id(s, profile_id));
        if self.wake_replies.running.load(Ordering::Acquire) {
            return Err("Сначала остановите генерацию фраз.".into());
        }
        let dir = set.directory(&self.data);
        let mut removed = 0;
        for phrase in set.phrases() {
            let mut hit = false;
            hit |= fs::remove_file(dir.join(set.name(&profile, phrase))).is_ok();
            hit |= fs::remove_file(dir.join(set.legacy_name(&profile, phrase))).is_ok();
            if hit {
                removed += 1;
            }
        }
        let mut st = self.wake_replies.state.lock().unwrap();
        if st.identity == set.key(&profile) {
            *st = ManagerState::default();
        }
        Ok(removed)
    }

    /// Плагин удалён: синтезированные фразы быстрого отклика чистим только если это был голосовой/TTS-плагин
    /// или он использовался профилем/текущей генерацией — иначе удаление плагина вроде «Погоды» могло бы
    /// снести оплаченные фразы других голосов.
    pub(crate) fn forget_plugin_wake_replies(&self, plugin_id: &str, plugin_was_voice: bool) -> usize {
        let prefix = format!("{plugin_id}|");
        let active_match = self.wake_replies.state.lock().unwrap().identity.starts_with(&prefix);
        if active_match {
            self.cancel_wake_reply_generation();
        }
        let settings = self.store.get();
        let used_by_profile = settings.profiles.iter().any(|p| identity(p).0 == plugin_id);
        if !plugin_was_voice && !used_by_profile && !active_match {
            return 0;
        }
        let installed: std::collections::HashSet<String> =
            self.host.inner.lock().unwrap().plugins.keys().cloned().collect();
        let keep = reply_cache_keep(&settings.profiles, |engine| {
            engine != plugin_id
                && (engine == "none"
                    || crate::plugin_voice::RESERVED.contains(&engine)
                    || installed.contains(engine))
        });
        let removed = sweep_reply_cache(&ReplySet::Wake.directory(&self.data), &keep);
        if removed > 0 {
            log::info!(
                "плагин {plugin_id}: удалил {removed} синтезированных фраз быстрого отклика без голоса"
            );
        }
        removed
    }

    fn open_wake_reply_session(
        &self,
        settings: &Settings,
        profile: &Profile,
        cancelled: &impl Fn() -> bool,
    ) -> Result<(Arc<dyn Session>, std::sync::mpsc::Receiver<Vec<i16>>), (String, String)> {
        if cancelled() {
            return Err(("cancelled".into(), INTERRUPTED.into()));
        }
        let session = self.wake_reply_session(settings.clone(), profile.clone());
        let ready = session.ready(Duration::from_secs(12));
        if cancelled() {
            session.close();
            return Err(("cancelled".into(), INTERRUPTED.into()));
        }
        if let Err(err) = ready {
            let code = session
                .last_failure()
                .map(|f| f.code().to_string())
                .unwrap_or_else(|| "connect".into());
            session.close();
            return Err((code, err));
        }
        match session.take_audio() {
            Some(output) => Ok((session, output)),
            None => {
                session.close();
                Err(("audio".into(), "Голосовой движок не открыл аудио".into()))
            }
        }
    }

    fn record_replies(
        &self,
        set: ReplySet,
        settings: Settings,
        profile: &Profile,
        directory: &Path,
        pending: &[(&str, std::path::PathBuf)],
        initial_ready: usize,
        cancelled: &impl Fn() -> bool,
    ) -> Result<usize, (String, String)> {
        fs::create_dir_all(directory).map_err(|error| ("io".into(), error.to_string()))?;
        let (mut session, mut output) =
            self.open_wake_reply_session(&settings, profile, cancelled)?;
        let mut recorded = 0usize;
        let mut skipped = 0usize;
        let mut consecutive_timeouts = 0usize;
        let mut last_skip_err = String::new();
        // Бесплатный ElevenLabs держит один ответ на разговор: следующую фразу в ту же сессию
        // он отклоняет («Conversation already has an active response»). Поэтому каждая фраза — в
        // своей сессии, а предыдущую закрываем и даём серверу её отпустить.
        let fresh_session = profile.engine.starts_with("eleven");
        let pacing = if profile.engine == "gemini" {
            Duration::from_millis(750)
        } else if fresh_session {
            Duration::from_millis(900)
        } else {
            Duration::from_millis(150)
        };
        let wait = |d: Duration| -> Result<(), (String, String)> {
            let wait_until = Instant::now() + d;
            while Instant::now() < wait_until {
                if cancelled() {
                    return Err(("cancelled".into(), INTERRUPTED.into()));
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Ok(())
        };
        let mut retried = false;
        let mut reopen = false; // сессия уже закрыта, перед фразой открыть новую
        let result = (|| {
            let mut idx = 0usize;
            while idx < pending.len() {
                let (phrase, path) = &pending[idx];
                if idx > 0 && !reopen {
                    if fresh_session {
                        session.close();
                        reopen = true;
                    }
                    wait(pacing)?;
                }
                if reopen {
                    (session, output) = self.open_wake_reply_session(&settings, profile, cancelled)?;
                    reopen = false;
                }
                let sample = match voice_preview::capture_phrase(
                    &*session,
                    &output,
                    phrase,
                    Duration::from_secs(10),
                    cancelled,
                    false,
                ) {
                    Ok(s) => s,
                    Err(err) => {
                        if err == INTERRUPTED || cancelled() {
                            return Err(("cancelled".into(), INTERRUPTED.into()));
                        }
                        if let Some(failure) = session.last_failure() {
                            let busy = failure.detail.contains("already has an active response");
                            if busy && !retried {
                                log::info!("Отклики на активацию: сервер ещё занят прошлой фразой, повторяю «{phrase}»");
                                retried = true;
                                session.close();
                                wait(Duration::from_millis(2500))?;
                                reopen = true;
                                continue;
                            }
                            return Err((failure.code().to_string(), failure.detail));
                        }
                        consecutive_timeouts += 1;
                        skipped += 1;
                        last_skip_err = err.clone();
                        log::warn!(
                            "Отклики на активацию: фраза «{phrase}» не озвучена ({err}), пропускаю"
                        );
                        session.close();
                        if consecutive_timeouts >= 3 {
                            return Err(("generate".into(), err));
                        }
                        reopen = idx + 1 < pending.len();
                        idx += 1;
                        continue;
                    }
                };
                consecutive_timeouts = 0;
                retried = false;
                if cancelled() { return Err(("cancelled".into(), INTERRUPTED.into())); }
                if set.valid(&sample) {
                    recorded += 1;
                    crate::settings::write_atomic(path, &sample.encode(), 0o600)
                        .map_err(|error| ("io".into(), error.to_string()))?;
                    let mut keep = std::collections::HashSet::new();
                    for p in &settings.profiles {
                        for phrase in set.phrases() {
                            keep.insert(std::ffi::OsString::from(set.name(p, phrase)));
                            keep.insert(std::ffi::OsString::from(set.legacy_name(p, phrase)));
                        }
                    }
                    voice_preview::prune_keeping(directory, path, &keep, CACHE_BUDGET);
                    let mut st = self.wake_replies.state.lock().unwrap();
                    st.done = initial_ready + recorded;
                } else {
                    let duration_ms = sample.pcm.len() as u128 * 1000 / sample.rate as u128;
                    log::warn!("Фраза «{phrase}» не подходит ({duration_ms} мс), пропускаю");
                    skipped += 1;
                    last_skip_err = "Запись пустая или слишком длинная".into();
                }
                idx += 1;
            }
            if recorded == 0 && skipped > 0 {
                return Err(("generate".into(), last_skip_err));
            }
            Ok(recorded)
        })();
        session.close();
        result
    }

    pub(super) fn cached_wake_reply(&self, profile: &Profile) -> Option<voice_preview::Sample> {
        let directory = self.data.join("wake-replies");
        let seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default().subsec_nanos() as usize;
        let choices = [0,0,0,1,1,1,2,2,3,4,5,6,7,8,9,10,11];
        let last = self.wake_reply_sequence.load(Ordering::Relaxed) as usize;
        let mut start = choices[seed % choices.len()];
        if start == last { start = (start + 1) % PHRASES.len(); }
        self.wake_reply_sequence.store(start as _, Ordering::Relaxed);
        (0..PHRASES.len()).find_map(|offset| {
            ReplySet::Wake.read_phrase(
                &directory,
                profile,
                PHRASES[start.wrapping_add(offset) % PHRASES.len()],
            )
        })
    }

    /// Чем откликнуться на слово: звуком Алисы (всегда есть) или фразой из кеша голоса.
    pub(super) fn wake_cue(&self, settings: &Settings, profile: &Profile) -> Option<WakeCue> {
        if settings.wake_reply_sound == "alice" {
            return Some(WakeCue::Alice);
        }
        if settings.wake_reply_sound == "factory" {
            let start = self.wake_reply_sequence.fetch_add(1, Ordering::Relaxed) as usize % 9;
            return (0..9).find_map(|offset| {
                let id = (start + offset) % 9 + 1;
                let path = format!("/system/vendor/quasar/sounds/ru-RU/seam_activation_feedback_{id}.mp3");
                let bytes = fs::read(path).ok()?;
                let audio = crate::sounds::decode_mp3(&bytes, crate::sounds::NATIVE_RATE).ok()?;
                let sample = voice_preview::Sample { pcm: audio.pcm, rate: audio.rate, boost: 1.0 };
                (!sample.pcm.is_empty() && short_enough(&sample)).then_some(WakeCue::Voice(sample))
            });
        }
        self.cached_wake_reply(profile).map(WakeCue::Voice)
    }

    pub(super) fn play_wake_cue(&self, cue: &WakeCue, engine: &str, opening_at: Instant) -> bool {
        match cue {
            WakeCue::Voice(sample) => self.play_wake_reply(sample, engine, opening_at),
            WakeCue::Alice => {
                let sound = crate::sounds::load(crate::sounds::Sound::SpotterStart, crate::sounds::NATIVE_RATE);
                if self.player.start_with_role(sound.rate, crate::bluetooth::AudioRole::SystemSound).is_err() {
                    return false;
                }
                self.player.set_direct(sound.native);
                self.leds.set(Mode::Listening);
                if self.player.write(trim_lead(&sound.pcm, sound.rate)).is_ok() {
                    log::info!("Отклик на активацию звуком Алисы за {:.2} с", opening_at.elapsed().as_secs_f64());
                    self.player.finish(MAX_REPLY + Duration::from_millis(200));
                    true
                } else {
                    self.player.stop(true);
                    false
                }
            }
        }
    }

    pub(super) fn play_wake_reply(&self, sample: &voice_preview::Sample, engine: &str, opening_at: Instant) -> bool {
        let before = opening_at.elapsed();
        if self.player.start(sample.rate).is_err() {
            return false;
        }
        let started = opening_at.elapsed();
        if started > Duration::from_millis(600) {
            log::info!("отклик: запуск звука {:.2} с (с {:.2} с после слова)", (started - before).as_secs_f64(), before.as_secs_f64());
        }
        self.player.set_boost(sample.boost * 0.65);
        self.leds.set(Mode::Listening);
        if self.player.write(trim_lead(&sample.pcm, sample.rate)).is_ok() {
            crate::lat::mark("отклик «Да?» (из кеша) готов");
            log::info!("Отклик на активацию из кеша ({engine}) за {:.2} с", opening_at.elapsed().as_secs_f64());
            self.player.finish(MAX_REPLY + Duration::from_millis(200));
            true
        } else {
            self.player.stop(true);
            false
        }
    }
}

/// Продолжил ли человек фразу сразу после слова. Одной громкости мало: хвост «…вис» и эхо
/// комнаты тоже громче фона, но они только затихают, а команда начинается с нарастания.
pub(super) fn continues(before: &[i16], after: &[i16]) -> bool {
    const FRAME: usize = super::RATE / 50;
    const NAME_FRAMES: usize = 50;
    const LOOK_BACK: usize = 12;
    let level = |f: &[i16]| f.iter().map(|v| f32::from(v.unsigned_abs())).sum::<f32>() / f.len() as f32;
    let mut levels: Vec<f32> = before.rchunks_exact(FRAME).take(NAME_FRAMES).map(level).collect();
    levels.reverse();
    let start = levels.len();
    let mut name = levels.clone();
    name.sort_by(f32::total_cmp);
    let at = |share: usize| name.get(start * share / 10).copied().unwrap_or(0.0);
    let floor = (at(1) * 1.8).max(at(9) * 0.15).max(16.0);
    levels.extend(after.chunks_exact(FRAME).map(level));
    let mut run = 0;
    for i in start.max(1)..levels.len() {
        let low = levels[i.saturating_sub(LOOK_BACK)..i].iter().copied().fold(f32::MAX, f32::min);
        run = if levels[i] > floor && levels[i] > low * 1.5 { run + 1 } else { 0 };
        if run == 2 {
            return true;
        }
    }
    false
}

/// Голоса моделей начинают запись с тишины (до 0.3 с): отрезаем её, оставляя 10 мс до звука.
fn trim_lead(pcm: &[i16], rate: usize) -> &[i16] {
    let peak = pcm.iter().map(|v| v.unsigned_abs()).max().unwrap_or(0);
    let threshold = (peak / 20).max(300);
    match pcm.iter().position(|v| v.unsigned_abs() > threshold) {
        Some(at) => &pcm[at.saturating_sub(rate / 100)..],
        None => pcm,
    }
}

fn short_enough(sample: &voice_preview::Sample) -> bool {
    sample.pcm.len() as u128 * 1000 <= sample.rate as u128 * MAX_REPLY.as_millis()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Звук по кадрам 20 мс с заданной громкостью.
    fn sound(levels: impl IntoIterator<Item = f32>) -> Vec<i16> {
        levels.into_iter().flat_map(|level| {
            (0..super::super::RATE / 50).map(move |i| if i % 2 == 0 { level as i16 } else { -(level as i16) })
        }).collect()
    }

    /// Тихая комната и «Джарвис»: слоги, в конце глухое «с».
    fn name(loud: f32) -> Vec<i16> {
        let mut levels = vec![4.0; 30];
        levels.extend([0.4, 0.9, 1.0, 0.8, 0.5, 0.3, 0.6, 0.9, 0.8, 0.5, 0.35, 0.3].map(|k| k * loud));
        sound(levels)
    }

    #[test]
    fn room_echo_after_the_name_is_not_a_command() {
        for loud in [80.0, 200.0, 600.0] {
            // За сколько секунд эхо затихает на 60 дБ: от мягкой спальни до пустой кухни.
            for echo in [0.1f32, 0.3, 0.5, 0.8, 1.2] {
                let tail = sound((1..=12).map(|i| (0.3 * loud * 10f32.powf(-3.0 * i as f32 * 0.02 / echo)).max(4.0)));
                assert!(!continues(&name(loud), &tail), "громкость {loud}, эхо {echo}");
            }
        }
        assert!(!continues(&name(200.0), &sound([4.0; 12])));
        assert!(!continues(&name(200.0), &[]));
        // Щелчок или стук короче двух кадров речью не считается.
        let mut click = [5.0; 12];
        click[6] = 300.0;
        assert!(!continues(&name(200.0), &sound(click)));
    }

    #[test]
    fn command_right_after_the_name_is_heard_through_the_echo() {
        for loud in [80.0f32, 200.0, 600.0] {
            for echo in [0.1f32, 0.3, 0.5] {
                // «Джарвис, включи…»: согласные тише эха, гласная снова громкая.
                let speech = [0.05, 0.05, 0.1, 0.15, 0.5, 0.9, 0.9, 0.7, 0.4, 0.2, 0.6, 0.8];
                let after = sound(speech.iter().enumerate().map(|(i, k)| {
                    (k * loud).max(0.3 * loud * 10f32.powf(-3.0 * (i + 1) as f32 * 0.02 / echo))
                }));
                assert!(continues(&name(loud), &after), "громкость {loud}, эхо {echo}");
            }
        }
        // Слово узнали поздно, и начало команды уже попало в звук до него.
        let mut late = name(200.0);
        late.extend(sound([12.0, 15.0, 90.0]));
        assert!(continues(&late, &sound([170.0, 180.0, 160.0, 90.0])));
    }

    #[test]
    fn wake_replies_are_separate_for_each_voice_and_model_and_stable_across_versions() {
        assert!((10..=15).contains(&PHRASES.len()));
        let mut profile = Profile {
            engine: "gemini".into(),
            voice: "Kore".into(),
            live_model: "gemini-3.8-live".into(),
            ..Default::default()
        };
        let original = legacy_reply_name(&profile, PHRASES[0]);
        // Стабильное имя не зависит от crate::version(), поэтому отличается от sample_name с версией.
        assert_ne!(original, voice_preview::sample_name(&profile, &format!("wake-reply/v1/{}", PHRASES[0])));
        assert_ne!(legacy_reply_name(&profile, PHRASES[1]), original);
        profile.voice = "Fenrir".into();
        assert_ne!(legacy_reply_name(&profile, PHRASES[0]), original);
        profile.voice = "Kore".into();
        // Для Gemini отклики переиспользуются при переключении на запасную модель.
        profile.live_model = "gemini-2.5-flash-native-audio-preview-12-2025".into();
        assert_eq!(legacy_reply_name(&profile, PHRASES[0]), original);
    }

    #[test]
    fn canonical_reply_name_ignores_live_model_and_unused_tts_model() {
        let mut live = Profile {
            engine: "openai".into(),
            voice: "alloy".into(),
            live_model: "gpt-realtime-v1".into(),
            tts_model: "tts-1".into(),
            ..Default::default()
        };
        let base = canonical_reply_name(&live, PHRASES[0]);
        live.live_model = "gpt-realtime-v2".into();
        live.tts_model = "gpt-4o-mini-tts".into();
        assert_eq!(canonical_reply_name(&live, PHRASES[0]), base);
        assert_eq!(identity_key(&live), "openai|alloy|");

        live.voice = "verse".into();
        assert_ne!(canonical_reply_name(&live, PHRASES[0]), base);
        live.voice = "alloy".into();
        live.engine = "gemini".into();
        assert_ne!(canonical_reply_name(&live, PHRASES[0]), base);

        let mut classic = Profile {
            mode: "classic".into(),
            engine: "openai".into(),
            tts_engine: "openai".into(),
            tts_voice: "alloy".into(),
            tts_model: "tts-1".into(),
            live_model: "unused-1".into(),
            ..Default::default()
        };
        let classic_base = canonical_reply_name(&classic, PHRASES[0]);
        classic.live_model = "unused-2".into();
        assert_eq!(canonical_reply_name(&classic, PHRASES[0]), classic_base);
        classic.tts_model = "gpt-4o-mini-tts".into();
        assert_ne!(canonical_reply_name(&classic, PHRASES[0]), classic_base);
    }

    #[test]
    fn reply_set_reads_legacy_cache_and_clears_both() {
        let dir = std::env::temp_dir().join(format!("wake-reply-test-{}", crate::settings::rand_hex(8)));
        fs::create_dir_all(&dir).unwrap();
        let profile = Profile {
            engine: "gemini".into(),
            voice: "Kore".into(),
            live_model: "gemini-3.8-live".into(),
            ..Default::default()
        };
        let sample = voice_preview::Sample {
            rate: 16_000,
            boost: 1.0,
            pcm: vec![100; 1600],
        };
        let legacy_path = dir.join(ReplySet::Wake.legacy_name(&profile, PHRASES[0]));
        let canon_path = dir.join(ReplySet::Wake.name(&profile, PHRASES[0]));
        fs::write(&legacy_path, sample.encode()).unwrap();
        assert!(ReplySet::Wake.read_phrase(&dir, &profile, PHRASES[0]).is_some());
        assert_eq!(ReplySet::Wake.count(&dir, &profile), 1);

        fs::write(&canon_path, sample.encode()).unwrap();
        let mut hit = false;
        hit |= fs::remove_file(&canon_path).is_ok();
        hit |= fs::remove_file(&legacy_path).is_ok();
        assert!(hit);
        assert!(!canon_path.exists());
        assert!(!legacy_path.exists());
        assert_eq!(ReplySet::Wake.count(&dir, &profile), 0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn reply_starts_without_leading_silence() {
        let mut pcm = vec![0i16; 4800]; // 200 мс тишины при 24 кГц
        pcm.extend([5000, -5000, 4000]);
        let trimmed = trim_lead(&pcm, 24_000);
        assert_eq!(trimmed.len(), 240 + 3); // 10 мс до звука
        assert_eq!(trim_lead(&[0, 0, 0], 24_000).len(), 3);
    }

    #[test]
    fn phrases_order_and_short_enough_bounds() {
        assert_eq!(PHRASES.len(), 12);
        assert_eq!(PHRASES[0], "Слушаю.");
        assert_eq!(PHRASES[PHRASES.len() - 1], "М?");

        let ok_sample = voice_preview::Sample {
            rate: 16_000,
            boost: 1.0,
            pcm: vec![0; 16_000 * 152 / 100], // «Да, слушаю.» голосом ElevenLabs (#395)
        };
        assert!(short_enough(&ok_sample));

        let too_long = voice_preview::Sample {
            rate: 16_000,
            boost: 1.0,
            pcm: vec![0; 16_000 * 2], // 2000 ms
        };
        assert!(!short_enough(&too_long));
    }

    #[test]
    fn reply_cache_sweep_removes_phrases_whose_voice_is_gone_and_keeps_the_rest() {
        let dir = std::env::temp_dir()
            .join(format!("wake-reply-sweep-{}", crate::settings::rand_hex(8)));
        fs::create_dir_all(&dir).unwrap();
        let kept = Profile {
            mode: "classic".into(),
            engine: "classic".into(),
            tts_engine: "keep-tts".into(),
            tts_voice: "v1".into(),
            ..Default::default()
        };
        // Профиль всё ещё ссылается на удалённый плагин озвучки.
        let deleted = Profile {
            mode: "classic".into(),
            engine: "classic".into(),
            tts_engine: "gone-tts".into(),
            tts_voice: "v2".into(),
            ..Default::default()
        };
        let mut files = vec![];
        for profile in [&kept, &deleted] {
            for phrase in ReplySet::Wake.phrases() {
                files.push(ReplySet::Wake.name(profile, phrase));
                files.push(ReplySet::Wake.legacy_name(profile, phrase));
            }
        }
        // Фраза голоса, который переключали ещё раньше: владельца по хэшу уже не узнать.
        files.push(format!("{}.pcm", "a".repeat(64)));
        files.push(format!("{}.pcm.tmp", "b".repeat(64)));
        // Оборванная запись живого голоса и чужой файл — не мусор.
        let kept_tmp = format!(
            "{}.pcm.tmp",
            ReplySet::Wake.name(&kept, PHRASES[0]).trim_end_matches(".pcm")
        );
        files.push(kept_tmp.clone());
        files.push("notes.txt".into());
        for name in &files {
            fs::write(dir.join(name), b"x").unwrap();
        }

        let keep = reply_cache_keep(&[kept.clone(), deleted], |engine| engine == "keep-tts");
        let removed = sweep_reply_cache(&dir, &keep);

        assert_eq!(removed, PHRASES.len() * 2 + 2);
        for phrase in ReplySet::Wake.phrases() {
            assert!(dir.join(ReplySet::Wake.name(&kept, phrase)).exists());
            assert!(dir.join(ReplySet::Wake.legacy_name(&kept, phrase)).exists());
        }
        assert!(dir.join(&kept_tmp).exists());
        assert!(dir.join("notes.txt").exists());
        assert_eq!(sweep_reply_cache(&dir, &keep), 0, "повторная уборка ничего не находит");
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn reply_cache_sweep_skips_symlinked_dir_and_files() {
        let dir = std::env::temp_dir().join(format!("wake-reply-link-{}", crate::settings::rand_hex(8)));
        let outside = std::env::temp_dir().join(format!("wake-reply-out-{}", crate::settings::rand_hex(8)));
        fs::create_dir_all(&dir).unwrap();
        fs::create_dir_all(&outside).unwrap();
        let fname = format!("{}.pcm", "c".repeat(64));
        fs::write(outside.join(&fname), b"keep").unwrap();
        let link_dir = dir.join("sym-dir");
        std::os::unix::fs::symlink(&outside, &link_dir).unwrap();
        let keep = std::collections::HashSet::new();
        assert_eq!(sweep_reply_cache(&link_dir, &keep), 0);
        assert!(outside.join(&fname).exists());
        std::os::unix::fs::symlink(outside.join(&fname), dir.join(&fname)).unwrap();
        assert_eq!(sweep_reply_cache(&dir, &keep), 0);
        assert!(outside.join(&fname).exists());
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&outside);
    }
}
