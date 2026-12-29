//! Быстрые фразы-активаторы. После «Джарвис» 10 секунд звук параллельно с ИИ идёт в плагин
//! «Быстрые фразы» (Vosk в домашней сети) вместе со списком фраз из сценариев Home Assistant.
//! Плагин отвечает, когда фраза узнана, и ядро запускает сценарий без ожидания облака.

use base64::Engine as _;
use serde_json::{Value, json};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::mpsc;

/// Сколько слушать после слова активации.
pub const WINDOW: Duration = Duration::from_secs(10);
/// Звук уходит в плагин пачками: меньше вызовов, задержка не больше пачки.
const BATCH: Duration = Duration::from_millis(35);
const CALL: Duration = Duration::from_secs(3);

pub type OnHit = Box<dyn FnOnce(String) + Send>;

/// Фраза в том виде, в каком её ожидает Vosk: строчные, без знаков препинания, с сохранением «ё».
pub fn clean(s: &str) -> String {
    s.to_lowercase()
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Фраза в том виде, в каком её возвращает Vosk после нормализации: строчные, «ё» → «е», без знаков.
pub fn norm(s: &str) -> String {
    clean(s).replace('ё', "е")
}

/// Звук начинается с имени («Джарвис, включи свет»), поэтому каждая фраза есть в списке и сама по себе,
/// и с именем впереди: иначе распознаватель подгоняет имя под другие слова.
pub fn with_name(phrases: &[String], name: &str) -> Vec<String> {
    let name = clean(name);
    let mut list = phrases.to_vec();
    if !name.is_empty() {
        list.extend(phrases.iter().map(|p| format!("{name} {}", clean(p))));
    }
    list
}

/// Узнанная фраза без имени впереди. Фраза, которая есть в сценариях целиком, остаётся как есть.
pub fn without_name(hit: &str, name: &str, phrases: &[String]) -> String {
    if phrases.iter().any(|p| norm(p) == norm(hit)) {
        return hit.to_owned();
    }
    let text = clean(hit);
    text.strip_prefix(&clean(name)).and_then(|t| t.strip_prefix(' ')).unwrap_or(&text).to_owned()
}

/// Что ещё просят включить и выключить. Vosk выбирает только из переданного списка, поэтому без этих слов
/// «включи блютуз» превращается в «включи пылесос», а «выключи планшет» в «выключи свет».
const OTHER_THINGS: &[&str] = &[
    "телевизор", "телек", "планшет", "телефон", "компьютер", "ноутбук", "музыку", "песню", "радио", "звук",
    "микрофон", "колонку", "будильник", "таймер", "кондиционер", "вентилятор", "обогреватель", "увлажнитель",
    "чайник", "кофеварку", "розетку", "люстру", "торшер", "ночник", "подсветку", "ленту", "гирлянду", "лампу",
    "пылесос", "ютуб", "уют", "фильм", "мультик", "плиту", "духовку", "стиралку", "роутер", "интернет",
    "проектор", "приставку", "камеру", "сигнализацию", "отопление", "вытяжку", "режим", "блютуз",
];

/// Весь список для распознавателя: свои фразы, они же с именем и в конце частые чужие команды.
/// Чужие только в конце: плагин берёт начало длинного списка.
pub fn heard_list(phrases: &[String], name: &str) -> Vec<String> {
    let mut list = with_name(phrases, name);
    for verb in ["включи", "выключи"] {
        let others = OTHER_THINGS.iter().map(|thing| format!("{verb} {thing}"));
        list.extend(others.filter(|p| !is_ours(p, phrases)));
    }
    list
}

/// Наша ли это фраза. Чужую разбирает ассистент.
pub fn is_ours(hit: &str, phrases: &[String]) -> bool {
    phrases.iter().any(|p| norm(p) == norm(hit))
}

/// Один сеанс прослушивания после слова активации.
pub struct Spot {
    tx: mpsc::Sender<Vec<i16>>,
    until: Instant,
    done: Arc<AtomicBool>,
}

impl Spot {
    pub fn pending(&self) -> bool {
        !self.done.load(Ordering::Acquire) && Instant::now() < self.until
    }

    /// Кадр микрофона. false — сеанс закончился (время вышло, совпадение или нет связи).
    pub fn feed(&self, pcm: &[i16]) -> bool {
        if self.done.load(Ordering::Relaxed) || Instant::now() >= self.until {
            return false;
        }
        // не успевает — кадр пропускаем, микрофонный поток не ждёт плагин
        !matches!(self.tx.try_send(pcm.to_vec()), Err(mpsc::error::TrySendError::Closed(_)))
    }
}

/// Плагин «Быстрые фразы»: запрос `vosk` с полем op.
pub struct Plugin {
    pub runtime: crate::plugins::Runtime,
    pub settings: Value,
    pub hints: Vec<String>,
}

impl Plugin {
    pub async fn call(&self, op: &str, mut params: Value) -> Result<Value, String> {
        params["op"] = op.into();
        params["settings"] = self.settings.clone();
        params["hints"] = json!(self.hints);
        self.runtime.request("vosk", params, CALL).await
    }
}

fn pcm_b64(pcm: &[i16]) -> String {
    let mut bytes = Vec::with_capacity(pcm.len() * 2);
    for s in pcm {
        bytes.extend_from_slice(&s.to_le_bytes());
    }
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// Запустить прослушивание. phrases — уже нормализованные (см. [`norm`]).
pub fn start(rt: &tokio::runtime::Handle, plugin: Plugin, phrases: Arc<Vec<String>>, rate: usize, on_hit: OnHit) -> Spot {
    let (tx, rx) = mpsc::channel::<Vec<i16>>(600);
    let done = Arc::new(AtomicBool::new(false));
    let spot = Spot { tx, until: Instant::now() + WINDOW, done: done.clone() };
    rt.spawn(async move {
        let started = Instant::now();
        let hit = run(&plugin, &phrases, rate, rx).await;
        match hit {
            Ok(Some(p)) => {
                log::info!("быстрые фразы: «{p}» за {:.2} с после слова", started.elapsed().as_secs_f64());
                on_hit(p);
            }
            Ok(None) => {}
            Err(e) => log::info!("быстрые фразы: {e}"),
        }
        done.store(true, Ordering::Release);
    });
    spot
}

async fn run(plugin: &Plugin, phrases: &[String], rate: usize, mut rx: mpsc::Receiver<Vec<i16>>) -> Result<Option<String>, String> {
    let started = plugin.call("start", json!({"phrases": phrases, "rate": rate})).await?;
    let session = started["session"].as_u64().ok_or("плагин не открыл сеанс")?;
    let deadline = tokio::time::Instant::now() + WINDOW;
    let mut batch: Vec<i16> = Vec::with_capacity(rate / 5);
    loop {
        let first = tokio::select! {
            pcm = rx.recv() => pcm,
            _ = tokio::time::sleep_until(deadline) => None,
        };
        let Some(first) = first else { break };
        batch.extend_from_slice(&first);
        let until = tokio::time::Instant::now() + BATCH;
        while batch.len() < rate / 25 {
            match tokio::time::timeout_at(until.min(deadline), rx.recv()).await {
                Ok(Some(pcm)) => batch.extend_from_slice(&pcm),
                _ => break,
            }
        }
        let reply = plugin.call("audio", json!({"session": session, "pcm": pcm_b64(&batch)})).await?;
        batch.clear();
        if let Some(hit) = reply["hit"].as_str() {
            return Ok(Some(hit.to_string()));
        }
        if reply["done"].as_bool() == Some(true) {
            if let Some(dbg) = reply["debug"].as_str().filter(|s| !s.is_empty()) {
                log::info!("быстрые фразы: Vosk отклонил ({dbg})");
            }
            return Ok(None);
        }
    }
    let reply = plugin.call("finish", json!({"session": session})).await?;
    let hit = reply["hit"].as_str().map(str::to_string);
    if hit.is_none()
        && let Some(dbg) = reply["debug"].as_str().filter(|s| !s.is_empty())
    {
        log::info!("быстрые фразы: Vosk отклонил ({dbg})");
    }
    Ok(hit)
}

/// Список фраз из сценариев: кешируется в ядре и обновляется в фоне.
#[derive(Default)]
pub struct Phrases {
    pub list: Mutex<Arc<Vec<String>>>,
    pub fetched: Mutex<Option<Instant>>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phrases_are_normalized_like_vosk() {
        assert_eq!(norm("Включи пылесос!"), "включи пылесос");
        assert_eq!(norm("Ёлка,  зажгись"), "елка зажгись");
        assert_eq!(pcm_b64(&[1, -1]), "AQD//w==");
    }

    #[test]
    fn phrases_are_known_with_the_name_in_front() {
        let own = vec!["включи свет".to_string(), "джарвис кино".to_string()];
        let list = with_name(&own, "Джарвис");
        assert_eq!(list, ["включи свет", "джарвис кино", "джарвис включи свет", "джарвис джарвис кино"]);
        assert_eq!(without_name("джарвис включи свет", "Джарвис", &own), "включи свет");
        assert_eq!(without_name("включи свет", "Джарвис", &own), "включи свет");
        assert_eq!(without_name("джарвис кино", "Джарвис", &own), "джарвис кино", "фраза сценария сама начинается с имени");
        assert_eq!(without_name("окей пятница включи свет", "Окей, Пятница!", &own), "включи свет");
        assert_eq!(with_name(&own, " "), own, "имени нет");
    }

    /// Слова, которых нет в сценариях, распознаватель тоже знает: иначе берёт ближайшую чужую фразу.
    #[test]
    fn common_things_are_known_but_never_ours() {
        let own = vec!["включи свет".to_string(), "Включи телевизор!".to_string()];
        let list = heard_list(&own, "Джарвис");
        assert_eq!(list[..4], with_name(&own, "Джарвис"), "свои фразы первыми: плагин берёт только начало длинного списка");
        for other in ["выключи планшет", "включи музыку", "выключи будильник", "выключи телевизор"] {
            assert!(list.iter().any(|p| p == other), "{other}");
            assert!(!is_ours(other, &own), "{other}");
        }
        assert_eq!(list.iter().filter(|p| norm(p) == "включи телевизор").count(), 1, "свою фразу не повторяем");
        assert!(is_ours("включи телевизор", &own));
        assert!(is_ours("включи свет", &own));
        assert!(list.len() < 150, "{}", list.len());
    }
}
