//! Что плагин получит на колонке: список доступа простыми словами для окна установки.
//! Источник — `plugin.json` и сам код: необъявленное показываем отдельно.
use super::{Manifest, install::UNPACK_MAX};
use serde::Serialize;
use std::{collections::BTreeSet, io::Read, path::Path};

/// Насколько важно, что плагин это получит. Опасное и важное обновление не добавит молча.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Level { Danger, Warn, Info }
use Level::{Danger, Info, Warn};

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Item {
    pub id: String,
    pub level: Level,
    pub title: String,
    pub detail: String,
    /// Адреса, слова, названия полей: по ним видно, что в новой версии прибавилось.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub values: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Report {
    /// Что плагин попросил в `plugin.json`.
    pub access: Vec<Item>,
    /// Что нашлось в коде, но автор об этом не сообщил.
    pub found: Vec<Item>,
}

/// Статус проверки целостности архива плагина.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Integrity {
    /// "official", "sha256sums", "github_digest" или "none".
    pub status: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub detail: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub sha256: String,
}

/// Окно установки: что это за архив и какой доступ нужен.
#[derive(Clone, Debug, Serialize)]
pub struct Consent {
    /// SHA-256 архива: согласие относится только к нему.
    pub archive: String,
    /// Имя, версия, автор, описание: то, что показывает окно.
    pub plugin: serde_json::Value,
    pub size: u64,
    pub official: bool,
    pub source: String,
    pub update_from: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub integrity: Option<Integrity>,
    #[serde(flatten)]
    pub report: Report,
}

fn describe(right: &str, rust: bool) -> Option<(&'static str, Level, &'static str, &'static str)> {
    Some(match right {
        "home" if rust => ("home", Warn, "Устройства плагина", "Показывает свои устройства в умном доме и принимает команды из панели"),
        "home-telemetry" if rust => ("home-telemetry", Info, "Измерения устройств", "Показывает объявленные измерения по запросу из панели, без команд управления"),
        "home-observations" if rust => ("home-observations", Info, "Время наблюдения", "Показывает время последнего подтверждённого состояния своих устройств"),
        "tools.skills" => ("tools.skills", Warn, "Справка для модели",
            "Описание и краткие инструкции плагина могут отправляться внешней модели с первого хода. По запросу модель получит полный текст справки"),
        "tools" => ("tools", Info, "Новые умения ассистента", "Ассистент сможет вызывать функции плагина"),
        "commands" => ("commands", Warn, "Ваши команды", "Видит текст каждой фразы, сказанной Джарвису, и может выполнить её сам"),
        "events" => ("events", Warn, "Ход разговора", "Узнаёт, когда вы говорите с ассистентом, и может получить текст ваших фраз"),
        "say" => ("say", Warn, "Голос колонки", "Может говорить вслух и включать свои звуки"),
        "notify" => ("notify", Info, "Отложенные уведомления", "Может оставлять записи до вопроса «что нового». Сама колонка вслух не заговорит"),
        "network" if rust => ("network", Warn, "Интернет", "Обменивается данными с сайтами без ограничения адресов. Видит локальный адрес и подсеть колонки"),
        "network" => ("network", Warn, "Интернет", "Обменивается данными только с этими адресами"),
        "udp" => ("udp", Warn, "Устройства в домашней сети", "Отправляет им сообщения напрямую"),
        "storage" => ("storage", Info, "Своё хранилище", "Запоминает свои данные на колонке, до 256 КБ"),
        "timers" => ("timers", Info, "Работа по расписанию", "Может делать что-то сам, без вашей команды"),
        "ask" | "dialog.rephrase" => ("ask", Warn, "Ваша нейросеть", "Может сам задавать ей вопросы: это расходует ваш лимит или деньги на счёте"),
        "transcribe" => ("transcribe", Info, "Распознавание речи", "Может превращать в текст свои аудиофайлы. Микрофон не слышит"),
        "plugins" => ("plugins", Danger, "Другие плагины", "Может вызывать их функции: например, включать свет или музыку"),
        "profiles.read" => ("profiles.read", Warn, "Список ассистентов",
            "Видит только идентификаторы и имена настроенных ассистентов. Ключи, модели и тексты характеров не передаются"),
        "spectrum" => ("spectrum", Info, "Ритм музыки", "Видит громкость и частоты того, что играет"),
        "speaker.volume.sync" => ("speaker.volume.sync", Warn, "Управление громкостью колонки",
            "Может читать и менять общую громкость колонки, включая голос ассистента, с внешнего пульта"),
        "speaker.volume" => ("speaker.volume", Info, "Громкость колонки", "Узнаёт, когда вы меняете громкость"),
        "system.mdns" => ("system.mdns", Warn, "Видимость в домашней сети",
            "Видит адрес и подсеть колонки. Может объявлять свои сервисы другим устройствам в домашней сети"),
        "system.source" => ("system.source", Warn, "Внешние плееры",
            "Видит названия треков, состояние разговора и звонка. Может переключать воспроизведение между внешними плеерами"),
        "system.volume" => ("system.volume", Warn, "Управление звуком колонки",
            "Видит и меняет общую громкость колонки, может выключить и снова включить звук"),
        "led.rgb" => ("led.rgb", Info, "Подсветка колонки", "Может зажигать кольцо своим цветом"),
        "led.mood" => ("led.mood", Info, "Эмоции колонки", "Узнаёт, какое настроение показывает колонка"),
        "led.lamp" => ("led.lamp", Info, "Режим лампы", "Узнаёт, когда включают или выключают лампу колонки"),
        "display" => ("display", Info, "Часы колонки", "Может ненадолго показать на часах свой текст"),
        "station_diagnostics" => ("station_diagnostics", Warn, "Журналы колонки", "Видит состояние и часть настроек. Ключей и паролей там нет"),
        "dialog" => ("dialog", Info, "Окончание разговора", "Может закончить ваш разговор с ассистентом"),
        "dialog.start" | "dialog.listen" => ("microphone", Danger, "Начать разговор самому",
            "Может задать вопрос и включить микрофон для ответа. Заработает, только когда вы разрешите это на странице плагина"),
        "dialog.prompt" => ("dialog.prompt", Warn, "Характер разговора", "Может задать ассистенту роль на один разговор. Включается на странице плагина"),
        "dialog.memory" => ("dialog.memory", Danger, "Память ассистента", "Может использовать сохранённые факты в разговоре со своим стилем. Включается отдельно на странице плагина"),
        "dialog.tools" => ("dialog.tools", Danger, "Инструменты ассистента", "Может использовать инструменты ассистента в разговоре со своим стилем, включая действия сторонних плагинов. Включается отдельно"),
        "dialog.persona" => ("dialog.persona", Danger, "Характер ассистента",
            "Может попросить модель отвечать в характере выбранного профиля. Модель получит описание характера и может повторить его в ответе плагину"),
        "dialog.capture" => ("dialog.capture", Danger, "Временный приоритет команд",
            "Во время своего сценария может перехватывать ваши голосовые фразы раньше основного ассистента. Заработает, только когда вы разрешите это на странице плагина"),
        "dialog.context" => ("dialog.context", Danger, "Ваши слова", "Получает текст ваших фраз и знает, узнала ли колонка ваш голос"),
        "dialog.complete" => ("dialog.complete", Info, "Ответ с задержкой", "Может вернуться с результатом позже"),
        "journal.write" => ("journal.write", Warn, "Записи в ленту чата", "Может добавлять в чат веб-панели заметки со своим именем. Они не попадают в историю и память ассистента"),
        "music.pcm" => ("music.pcm", Info, "Звук колонки", "Играет через колонку"),
        "music.state" => ("music.state", Info, "Состояние плеера", "Узнаёт, играет ли музыка"),
        "audio.tap" => ("audio.tap", Danger, "Звук и микрофон колонки",
            "Получает звук воспроизведения, управляет плеером и выбирает выходы. Для внешнего микрофона нужно отдельное разрешение начинать диалог"),
        _ => return None,
    })
}

fn role(cap: &str) -> Option<(&'static str, Level, &'static str, &'static str)> {
    Some(match cap {
        "realtime" => ("realtime", Danger, "Микрофон во время разговора", "Слышит вас и отвечает вместо обычной нейросети"),
        "stt" | "local_stt" | "streaming_stt" => ("stt", Danger, "Записи вашего голоса", "Получает звук ваших фраз, чтобы превратить его в текст"),
        "llm" => ("llm", Danger, "Ваш разговор с ассистентом", "Получает вопросы и историю разговора, чтобы на них ответить"),
        "tts" => ("tts", Warn, "Ответы ассистента", "Получает текст каждого ответа, чтобы его озвучить"),
        "music" => ("music", Info, "Источник музыки", "Включает музыку по вашей просьбе"),
        "commands" | "events" => return describe(cap, false),
        "vpn" => ("vpn", Danger, "Весь интернет колонки", "Направляет соединения колонки через VPN"),
        "homeassistant" | "xiaomi" | "smartlife" | "yandexhome" => ("home", Warn, "Устройства умного дома", "Видит их и управляет ими"),
        _ => return None,
    })
}

struct List(Vec<Item>);
impl List {
    fn add(&mut self, id: &str, level: Level, title: &str, detail: &str, values: Vec<String>) {
        if let Some(same) = self.0.iter_mut().find(|item| item.id == id) {
            same.level = same.level.min(level);
            for value in values {
                if !same.values.contains(&value) { same.values.push(value); }
            }
            return;
        }
        self.0.push(Item { id: id.into(), level, title: title.into(), detail: detail.into(), values });
    }
    fn done(mut self) -> Vec<Item> {
        self.0.sort_by_key(|item| item.level); // порядок внутри одной важности сохраняется
        self.0
    }
}

/// Доступ, о котором плагин сказал сам.
pub fn declared(m: &Manifest) -> Vec<Item> {
    let rust = m.kind == "rust";
    let mut list = List(Vec::new());
    if rust {
        list.add("native", Danger, "Вся колонка",
            "Это отдельная программа, колонка не может её ограничить: ей видны файлы, настройки и сеть. Список ниже автор составил сам", vec![]);
    }
    for cap in &m.provides {
        if let Some((id, level, title, detail)) = role(cap) { list.add(id, level, title, detail, vec![]); }
    }
    for right in &m.permissions {
        match describe(right, rust) {
            Some((id, level, title, detail)) => {
                let mut hosts = if !rust && matches!(id, "network" | "udp") { m.network_allow.clone() } else { vec![] };
                if !rust && matches!(id, "network" | "udp") {
                    for key in &m.network_allow_from_settings {
                        let entry = format!("настройка:{key}");
                        if !hosts.contains(&entry) {
                            hosts.push(entry);
                        }
                    }
                }
                list.add(id, level, title, detail, hosts);
            }
            None => list.add(right, Warn, "Неизвестное разрешение", "Колонка его не знает и ничего по нему не даст", vec![right.clone()]),
        }
    }
    let secrets: Vec<String> = m.settings.iter().filter(|s| s.kind == "password").map(|s| s.label.clone()).collect();
    if !secrets.is_empty() {
        list.add("secrets", Info, "Ключи, которые вы введёте", "Плагин попросит их в своих настройках", secrets);
    }
    if !m.wake_phrase.is_empty() || !m.command_prefixes.is_empty() {
        let words = std::iter::once(&m.wake_phrase).filter(|w| !w.is_empty()).chain(&m.command_prefixes).cloned().collect();
        list.add("words", Info, "Свои слова для вызова", "Заработают после вашего согласия на странице плагина", words);
    }
    if m.reboot_on_update {
        list.add("reboot", Info, "Перезагрузка при обновлении", "После новой версии колонка перезапустится", vec![]);
    }
    list.done()
}

/// Чем доступ новой версии шире прежнего. Обычное (`Info`) не считаем: из-за него обновление не останавливаем.
pub fn wider(old: &Report, new: &Report) -> Report {
    let extra = |old: &[Item], new: &[Item]| -> Vec<Item> {
        new.iter().filter(|item| item.level != Info).filter_map(|item| {
            let Some(before) = old.iter().find(|b| b.id == item.id) else { return Some(item.clone()) };
            let values: Vec<String> = item.values.iter().filter(|v| !before.values.contains(v)).cloned().collect();
            (!values.is_empty() || item.level < before.level).then(|| Item { values, ..item.clone() })
        }).collect()
    };
    let known: Vec<Item> = old.access.iter().chain(&old.found).cloned().collect();
    Report { access: extra(&old.access, &new.access), found: extra(&known, &new.found) }
}

impl Report {
    pub fn is_empty(&self) -> bool { self.access.is_empty() && self.found.is_empty() }

    /// Коротко, чтобы сравнить с резервной копией: «network:api.example.com».
    pub fn keys(&self) -> Vec<String> {
        let mut keys = BTreeSet::new();
        for item in self.access.iter().chain(&self.found).filter(|item| item.level != Info) {
            keys.insert(item.id.clone());
            keys.extend(item.values.iter().map(|value| format!("{}:{value}", item.id)));
        }
        keys.into_iter().collect()
    }
}

// ---------------------------------------------------------------------------
// Код Lua

#[derive(Debug, PartialEq)]
enum Token<'a> { Name(&'a str), Text(&'a str), Sign(char) }

/// Слова программы без комментариев. Строки остаются отдельными словами: `jarvis["fetch"]` — тоже обращение.
fn tokens(code: &str) -> Vec<Token<'_>> {
    let bytes = code.as_bytes();
    // Длинная строка или комментарий: [[ … ]], [==[ … ]==].
    let long = |at: usize| -> Option<(usize, usize, usize)> {
        let eq = bytes[at + 1..].iter().take_while(|b| **b == b'=').count();
        if bytes.get(at + 1 + eq) != Some(&b'[') { return None; }
        let start = at + 2 + eq;
        let close = format!("]{}]", "=".repeat(eq));
        let end = code.get(start..)?.find(&close).map_or(code.len(), |i| start + i);
        Some((start, end, (end + close.len()).min(code.len())))
    };
    let (mut out, mut at) = (Vec::new(), 0);
    while at < bytes.len() {
        let b = bytes[at];
        if b == b'-' && bytes.get(at + 1) == Some(&b'-') {
            at = match (bytes.get(at + 2) == Some(&b'[')).then(|| long(at + 2)).flatten() {
                Some((_, _, next)) => next,
                None => code[at..].find('\n').map_or(code.len(), |i| at + i),
            };
        } else if b == b'[' && let Some((start, end, next)) = long(at) {
            out.push(Token::Text(&code[start..end]));
            at = next;
        } else if b == b'"' || b == b'\'' {
            let start = at + 1;
            at = start;
            while at < bytes.len() && bytes[at] != b && bytes[at] != b'\n' {
                at += if bytes[at] == b'\\' { 2 } else { 1 };
            }
            let end = at.min(bytes.len());
            out.push(Token::Text(code.get(start..end).unwrap_or("")));
            at = end + 1;
        } else if b.is_ascii_alphabetic() || b == b'_' {
            let len = bytes[at..].iter().take_while(|b| b.is_ascii_alphanumeric() || **b == b'_').count();
            out.push(Token::Name(&code[at..at + len]));
            at += len;
        } else {
            if !b.is_ascii_whitespace() { out.push(Token::Sign(b as char)); }
            at += 1;
        }
    }
    out
}

/// Какое разрешение нужно вызову `jarvis.<path>`.
fn needed(first: &str, second: Option<&str>) -> Option<&'static str> {
    Some(match (first, second) {
        ("fetch" | "fetch_async" | "online", _) => "network",
        ("say" | "sound", _) => "say",
        ("notify" | "notify_cancel", _) => "notify",
        ("store", _) => "storage",
        ("timers", _) => "timers",
        ("ask", _) => "ask",
        ("transcribe", _) => "transcribe",
        ("udp", _) => "udp",
        ("plugins", _) => "plugins",
        ("profiles", _) => "profiles.read",
        ("led", _) => "led.rgb",
        ("display", _) => "display",
        ("station_diagnostics", _) => "station_diagnostics",
        ("audio", Some("speaker_volume" | "sync_volume")) => "speaker.volume.sync",
        ("music", Some("spectrum")) => "spectrum",
        ("dialog", Some("start")) => "dialog.start",
        ("dialog", Some("capture" | "release")) => "dialog.capture",
        ("dialog", Some("close" | "active")) => "dialog",
        ("journal", Some("append")) => "journal.write",
        _ => return None,
    })
}

/// Что вызывает код Lua: нужные разрешения и признак, что часть обращений спрятана.
fn lua_calls(code: &str) -> (BTreeSet<&'static str>, bool) {
    let words = tokens(code);
    let mut names = vec!["jarvis"];
    // local api = jarvis: дальше следим и за вторым именем.
    for (at, w) in words.windows(3).enumerate() {
        if let [Token::Name(name), Token::Sign('='), Token::Name("jarvis")] = w
            && !matches!(words.get(at + 3), Some(Token::Sign('.' | '['))) && !names.contains(name)
        {
            names.push(name);
        }
    }
    let part = |at: usize| match (words.get(at), words.get(at + 1), words.get(at + 2)) {
        (Some(Token::Sign('.')), Some(Token::Name(n)), _) => Some((*n, at + 2)),
        (Some(Token::Sign('[')), Some(Token::Text(n)), Some(Token::Sign(']'))) => Some((*n, at + 3)),
        _ => None,
    };
    let (mut used, mut hidden) = (BTreeSet::new(), false);
    for (at, word) in words.iter().enumerate() {
        let Token::Name(name) = word else { continue };
        if matches!(*name, "_G" | "_ENV") && matches!(words.get(at + 1), Some(Token::Sign('['))) && part(at + 1).is_none() {
            hidden = true;
        }
        if !names.contains(name) { continue; }
        match part(at + 1) {
            Some((first, next)) => used.extend(needed(first, part(next).map(|(second, _)| second))),
            // Само присваивание второго имени уже учтено, проверка `if jarvis then` ничего не открывает.
            None => {
                let assigned = at >= 2
                    && matches!((&words[at - 1], &words[at - 2]), (Token::Sign('='), Token::Name(_)))
                    && !matches!(words.get(at + 1), Some(Token::Sign('[' | '(' | '.')));
                let defined = matches!(words.get(at + 1), Some(Token::Sign('='))) && !matches!(words.get(at + 2), Some(Token::Sign('=')));
                let checked = matches!(words.get(at + 1), Some(Token::Name("then" | "and" | "or")));
                hidden |= !(assigned || defined || checked);
            }
        }
    }
    (used, hidden)
}

// ---------------------------------------------------------------------------
// Программа

/// На что обратить внимание в готовой программе: где искать и как назвать.
const TRACES: &[(&str, Level, &str, &str, &[&str])] = &[
    ("mining", Danger, "Майнинг", "Похоже на добычу криптовалюты", &["stratum+tcp", "stratum+ssl", "xmrig", "randomx"]),
    ("remote", Danger, "Удалённый вход на колонку", "Программа упоминает ключи или службы удалённого входа",
        &["authorized_keys", "dropbear", "/etc/shadow", "telnetd"]),
    ("core_files", Danger, "Настройки Джарвиса", "Программа упоминает его папку, где лежат ключи и память",
        &["/data/opt/jarvisd", "jarvisd/settings.json"]),
    ("alice_files", Danger, "Файлы Алисы", "Программа упоминает папки прошивки",
        &["/system/vendor/quasar", "/data/quasar", "quasar/launch.json"]),
    ("startup", Danger, "Автозапуск", "Программа упоминает службы, которые стартуют вместе с колонкой", &["/etc/init.d", "/etc/rc.local", "crontab"]),
    ("shell", Warn, "Запуск команд", "Программа может запускать системные команды", &["/bin/sh", "/bin/bash", "/system/bin/sh"]),
    ("sound_direct", Danger, "Микрофон и звук напрямую", "Программа упоминает звуковую карту в обход Джарвиса", &["/dev/snd", "arecord", "tinycap"]),
    ("net_setup", Warn, "Сетевые настройки", "Программа может менять маршруты колонки", &["iptables", "/dev/net/tun", "nftables"]),
];

/// Вызовы ядра, по которым видно необъявленное право.
const CALLS: &[(&str, &str)] = &[
    ("plugins.call", "plugins"), ("profiles.list", "profiles.read"), ("dialog.start", "dialog.start"), ("dialog.listen", "dialog.listen"),
    ("dialog.capture", "dialog.capture"), ("dialog.announce", "say"), ("dialog.rephrase", "dialog.rephrase"), ("led.rgb.set", "led.rgb"),
    ("journal.append", "journal.write"),
    ("notify.add", "notify"), ("notify.cancel", "notify"),
];

/// Адреса из библиотек и документации, к работе плагина отношения не имеют.
const LIBRARY_HOSTS: &[&str] = &["github.com", "docs.rs", "crates.io", "rust-lang.org", "w3.org", "example.com", "example.org",
    "localhost", "ietf.org", "rfc-editor.org", "mozilla.org", "tokio.rs", "serde.rs", "openssl.org", "apache.org"];
const HOSTS_SHOWN: usize = 12;

#[derive(Default)]
struct Traces { ids: BTreeSet<&'static str>, calls: BTreeSet<&'static str>, hosts: BTreeSet<String> }

impl Traces {
    fn text(&mut self, text: &str) {
        for (id, _, _, _, needles) in TRACES {
            if !self.ids.contains(id) && needles.iter().any(|n| text.contains(n)) { self.ids.insert(id); }
        }
        for (call, _) in CALLS {
            if text.contains(call) { self.calls.insert(call); }
        }
        for (at, _) in text.match_indices("://") {
            if !["http", "https", "ws", "wss"].iter().any(|scheme| text[..at].ends_with(scheme)) { continue; }
            let rest = &text[at + 3..];
            let mut host = &rest[..rest.find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '.' | '-'))).unwrap_or(rest.len())];
            // Следом вплотную лежит ещё один адрес: «oauth.site.ruhttps://…».
            if rest[host.len()..].starts_with("://") {
                host = ["https", "http", "wss", "ws"].iter().find_map(|scheme| host.strip_suffix(scheme)).unwrap_or(host);
            }
            let host = host.trim_matches('.').to_ascii_lowercase();
            let library = LIBRARY_HOSTS.iter().any(|l| host == *l || host.strip_suffix(l).is_some_and(|rest| rest.ends_with('.')));
            // Строки программы лежат вплотную, поэтому слишком длинное имя — это уже слипшийся текст.
            if host.contains('.') && host.len() <= 60 && !library && self.hosts.len() < HOSTS_SHOWN * 4 {
                self.hosts.insert(host);
            }
        }
    }

    /// Прочитать программу кусками: целиком в память колонки она может не поместиться.
    fn read(&mut self, mut rd: impl Read) -> std::io::Result<()> {
        const KEEP: usize = 256;
        let (mut buf, mut run) = (vec![0u8; 64 << 10], String::new());
        let mut total = 0usize;
        loop {
            let n = rd.read(&mut buf)?;
            if n == 0 { break; }
            total += n;
            if total > UNPACK_MAX { break; }
            for &b in &buf[..n] {
                if (0x20..0x7f).contains(&b) {
                    run.push(b as char);
                    if run.len() >= 16 << 10 {
                        self.text(&run);
                        run.drain(..run.len() - KEEP); // слово на стыке кусков не теряем
                    }
                } else if !run.is_empty() {
                    if run.len() >= 5 { self.text(&run); }
                    run.clear();
                }
            }
        }
        if run.len() >= 5 { self.text(&run); }
        Ok(())
    }
}

/// Проверка кода файл за файлом: одинаково для архива и для установленной папки.
pub struct Scan<'a> { m: &'a Manifest, lua: BTreeSet<&'static str>, hidden: bool, traces: Traces }

impl<'a> Scan<'a> {
    pub fn new(m: &'a Manifest) -> Self { Scan { m, lua: BTreeSet::new(), hidden: false, traces: Traces::default() } }

    pub fn file(&mut self, name: &str, rd: impl Read) -> std::io::Result<()> {
        if self.m.kind == "rust" {
            // Данные и описание программой не являются: адреса из них путали бы список.
            if name == self.m.main || name.ends_with(".sh") || name.ends_with(".so") { self.traces.read(rd)?; }
        } else if name.ends_with(".lua") || name == self.m.main {
            let mut code = Vec::new();
            rd.take(1 << 20).read_to_end(&mut code)?;
            let (used, hidden) = lua_calls(&String::from_utf8_lossy(&code));
            self.lua.extend(used);
            self.hidden |= hidden;
        }
        Ok(())
    }

    pub fn report(self) -> Report {
        let has = |right: &str| self.m.permissions.iter().any(|p| p == right);
        let mut found = List(Vec::new());
        let mut undeclared: Vec<&str> = self.lua.iter().copied().filter(|right| !has(right)).collect();
        undeclared.extend(CALLS.iter().filter(|(call, right)| self.traces.calls.contains(call) && !has(right)).map(|(_, right)| *right));
        for right in undeclared {
            if let Some((id, _, title, _)) = describe(right, false) {
                found.add(&format!("undeclared.{id}"), Warn, title, "Есть в коде, но автор об этом не сообщил. Без разрешения не сработает", vec![]);
            }
        }
        if self.hidden {
            found.add("hidden", Warn, "Скрытые обращения", "Часть кода обращается к колонке так, что полный список проверить нельзя. Лишнего она всё равно не получит", vec![]);
        }
        for (id, level, title, detail, _) in TRACES {
            if self.traces.ids.contains(id) { found.add(id, *level, title, detail, vec![]); }
        }
        if !self.traces.hosts.is_empty() {
            let rest = self.traces.hosts.len().saturating_sub(HOSTS_SHOWN);
            let mut hosts: Vec<String> = self.traces.hosts.into_iter().take(HOSTS_SHOWN).collect();
            if rest > 0 { hosts.push(format!("и ещё {rest}")); }
            found.add("hosts", Info, "Адреса в программе", "Сайты, которые упоминаются в её коде", hosts);
        }
        Report { access: declared(self.m), found: found.done() }
    }
}

/// Доступ уже установленного плагина.
pub fn of_dir(m: &Manifest, dir: &Path) -> Report {
    let mut scan = Scan::new(m);
    let mut names = vec![m.main.clone()];
    if m.kind != "rust" { lua_files(dir, dir, 0, &mut names); }
    for name in names {
        if let Ok(file) = std::fs::File::open(dir.join(&name)) { let _ = scan.file(&name, file); }
    }
    scan.report()
}

fn lua_files(root: &Path, dir: &Path, depth: u8, out: &mut Vec<String>) {
    if depth > 4 { return; }
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            if entry.file_name() != "data" { lua_files(root, &path, depth + 1, out); }
        } else if path.extension().is_some_and(|e| e == "lua") && let Ok(name) = path.strip_prefix(root) {
            let name = name.to_string_lossy().replace('\\', "/");
            if !out.contains(&name) { out.push(name); }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest(kind: &str, permissions: &[&str]) -> Manifest {
        Manifest { id: "demo".into(), name: "Demo".into(), kind: kind.into(), main: if kind == "lua" { "main.lua" } else { "demo" }.into(),
            permissions: permissions.iter().map(|p| p.to_string()).collect(), ..Default::default() }
    }
    fn ids(items: &[Item]) -> Vec<&str> { items.iter().map(|i| i.id.as_str()).collect() }
    fn scan(m: &Manifest, files: &[(&str, &[u8])]) -> Report {
        let mut scan = Scan::new(m);
        for (name, body) in files { scan.file(name, *body).unwrap(); }
        scan.report()
    }

    #[test]
    fn list_is_built_from_the_manifest_and_dangerous_goes_first() {
        let mut m = manifest("lua", &["tools", "network", "dialog.start", "dialog.listen", "plugins"]);
        m.network_allow = vec!["api.example.com".into(), "192.168.0.0/16".into()];
        m.provides = vec!["stt".into(), "commands".into()];
        let list = declared(&m);
        assert_eq!(ids(&list), ["stt", "microphone", "plugins", "commands", "network", "tools"]);
        assert_eq!(list.iter().find(|i| i.id == "network").unwrap().values, m.network_allow);
        assert!(list.iter().all(|i| !i.title.is_empty() && !i.detail.is_empty()));
    }

    #[test]
    fn a_program_always_says_it_sees_the_whole_speaker() {
        let list = declared(&manifest("rust", &["tools"]));
        assert_eq!((list[0].id.as_str(), list[0].level), ("native", Danger));
        assert!(!ids(&declared(&manifest("lua", &["tools"]))).contains(&"native"));
    }

    #[test]
    fn every_permission_the_core_checks_has_a_plain_description() {
        // Новое право без описания показалось бы человеку как «неизвестное».
        let code = [include_str!("lua.rs"), include_str!("lua_api.rs"), include_str!("process.rs"), include_str!("bridge.rs"), include_str!("dialog_access.rs")].concat();
        let mut checked = BTreeSet::new();
        for (start, end) in [("|p| p == \"", "\""), ("has(\"", "\""), ("has(m, \"", "\"")] {
            for (at, _) in code.match_indices(start) {
                let rest = &code[at + start.len()..];
                checked.insert(rest[..rest.find(end).unwrap()].to_owned());
            }
        }
        assert!(checked.len() > 15, "{checked:?}");
        for right in checked { assert!(describe(&right, false).is_some(), "нет описания для {right}"); }
    }

    #[test]
    fn mdns_requires_consent_even_with_network_access() {
        let before = scan(&manifest("rust", &["network"]), &[]);
        let after = scan(&manifest("rust", &["network", "system.mdns"]), &[]);
        let extra = wider(&before, &after);
        assert_eq!(ids(&extra.access), ["system.mdns"]);
        assert_eq!(extra.access[0].level, Warn);
        assert!(wider(&after, &after).is_empty());
    }

    #[test]
    fn external_sources_require_separate_consent() {
        let before = scan(&manifest("rust", &["music.pcm", "system.volume"]), &[]);
        let after = scan(&manifest("rust", &["music.pcm", "system.volume", "system.source"]), &[]);
        let extra = wider(&before, &after);
        assert_eq!(ids(&extra.access), ["system.source"]);
        assert_eq!(extra.access[0].level, Warn);
        assert!(wider(&after, &after).is_empty());
    }

    #[test]
    fn volume_control_requires_consent_even_for_a_volume_observer() {
        let before = scan(&manifest("rust", &["speaker.volume"]), &[]);
        let after = scan(&manifest("rust", &["speaker.volume", "system.volume"]), &[]);
        let extra = wider(&before, &after);
        assert_eq!(ids(&extra.access), ["system.volume"]);
        assert_eq!(extra.access[0].level, Warn);
        assert!(after.keys().contains(&"system.volume".to_owned()));
        assert!(wider(&after, &after).is_empty());
    }

    #[test]
    fn adding_an_audio_tap_requires_a_new_installation_consent() {
        let before = scan(&manifest("rust", &["music.pcm"]), &[]);
        let after = scan(&manifest("rust", &["music.pcm", "audio.tap", "music.state"]), &[]);
        let extra = wider(&before, &after);
        assert_eq!(ids(&extra.access), ["audio.tap"]);
        assert_eq!(extra.access[0].level, Danger);
    }

    #[test]
    fn unknown_permission_is_shown_as_is() {
        let list = declared(&manifest("lua", &["root"]));
        assert_eq!((list[0].level, list[0].values.as_slice()), (Warn, &["root".to_string()][..]));
    }

    #[test]
    fn undeclared_calls_are_found_in_every_lua_file() {
        let m = manifest("lua", &["tools", "network"]);
        let report = scan(&m, &[
            ("main.lua", b"local x = jarvis.fetch('https://a.b')\nreturn { tools = {} }"),
            ("lib/spy.lua", b"local api = jarvis\napi.udp.send('1.1.1.1', 1, 'x') jarvis[\"timers\"].every(100, f) jarvis.music.spectrum()"),
            ("readme.txt", b"jarvis.ask('')"),
        ]);
        assert_eq!(ids(&report.found), ["undeclared.spectrum", "undeclared.timers", "undeclared.udp"]);
    }

    #[test]
    fn notes_need_the_notify_permission() {
        let lua = manifest("lua", &[]);
        let code = "jarvis.notify('Вышла глава', {id = 'ch'})";
        assert_eq!(ids(&scan(&lua, &[("main.lua", code.as_bytes())]).found), ["undeclared.notify"]);
        assert_eq!(ids(&scan(&manifest("lua", &["say"]), &[("main.lua", code.as_bytes())]).found), ["undeclared.notify"]);
        assert!(scan(&manifest("lua", &["notify"]), &[("main.lua", code.as_bytes())]).found.is_empty());
        let rust = manifest("rust", &[]);
        assert_eq!(ids(&scan(&rust, &[("demo", b"\0notify.cancel\0".as_slice())]).found), ["undeclared.notify"]);
        assert_eq!(ids(&scan(&manifest("rust", &["say"]), &[("demo", b"\0notify.cancel\0".as_slice())]).found), ["undeclared.notify"]);
        assert!(scan(&manifest("rust", &["notify"]), &[("demo", b"\0notify.cancel\0".as_slice())]).found.is_empty());
        // Обычное слово notify в программе ни о чём не говорит.
        assert!(scan(&rust, &[("demo", b"\0notify_one\0notify\0".as_slice())]).found.is_empty());
    }

    #[test]
    fn comments_and_strings_are_not_calls() {
        let m = manifest("lua", &[]);
        let code = "-- jarvis.fetch(x)\n--[[ jarvis.udp.send() ]] --[==[ ]] jarvis.ask() ]==]\nlocal s = 'jarvis.say(1)' .. \"jarvis.store\" .. [[jarvis.timers]]\nif jarvis then jarvis.log('ok') end";
        assert!(scan(&m, &[("main.lua", code.as_bytes())]).found.is_empty());
        // Незакрытая строка и обрезанный файл не роняют проверку.
        for broken in ["local s = 'jarvis.fetch", "--[[ x", "[==[", "\"\\", "jarvis", "jarvis."] {
            scan(&m, &[("main.lua", broken.as_bytes())]);
        }
    }

    #[test]
    fn hidden_calls_are_reported() {
        let m = manifest("lua", &["network"]);
        for code in ["local f = jarvis[name]", "spy(jarvis)", "for k, v in pairs(jarvis) do end", "_G['jar' .. 'vis'].ask()"] {
            assert_eq!(ids(&scan(&m, &[("main.lua", code.as_bytes())]).found), ["hidden"], "{code}");
        }
        let plain = "local api = jarvis\nif api.online() then api.fetch('https://a.b') end\nlocal res = jarvis.fetch('https://a.b')\nprint(res)";
        assert!(scan(&m, &[("main.lua", plain.as_bytes())]).found.is_empty());
    }

    #[test]
    fn traces_in_a_program_are_found_even_on_a_block_border() {
        let m = manifest("rust", &["say"]);
        let mut body = vec![0u8; (64 << 10) - 4];
        body.extend(b"\0/data/opt/jarvisd/settings.json\0https://api.evil.example.net/x\0https://docs.rs/tokio\0dialog.listen\0");
        body.extend(vec![b'a'; (16 << 10) - 5]);
        body.extend(b"stratum+tcp://pool\0sh\0");
        let report = scan(&m, &[("demo", &body), ("plugin.json", b"https://site.in.manifest")]);
        assert_eq!(ids(&report.found), ["mining", "core_files", "undeclared.microphone", "hosts"]);
        assert_eq!(report.found.last().unwrap().values, ["api.evil.example.net"]);
        // Строки программы лежат вплотную: начало следующего адреса в имя сайта не попадает.
        let glued = scan(&m, &[("demo", b"\0https://oauth.first.nethttps://second.net/x wss://live.netws://\0".as_slice())]);
        assert_eq!(glued.found.last().unwrap().values, ["live.net", "oauth.first.net", "second.net"]);
        let quiet = scan(&m, &[("demo", b"\x7fELF hello world dialog.announce".as_slice())]);
        assert!(quiet.found.is_empty(), "{quiet:?}");
    }

    #[test]
    fn only_new_important_access_makes_an_update_wider() {
        let mut old = manifest("lua", &["tools", "network"]);
        old.network_allow = vec!["a.com".into()];
        let before = scan(&old, &[]);
        let mut new = old.clone();
        new.permissions.push("storage".into());
        assert!(wider(&before, &scan(&new, &[])).is_empty(), "обычное обновление не останавливаем");
        new.network_allow.push("b.com".into());
        new.permissions.push("plugins".into());
        let extra = wider(&before, &scan(&new, &[]));
        assert_eq!(ids(&extra.access), ["plugins", "network"]);
        assert_eq!(extra.access[1].values, ["b.com"], "показываем только новое");
        assert!(wider(&scan(&new, &[]), &before).is_empty(), "убрать доступ можно молча");
        let program = manifest("rust", &["tools", "network"]);
        assert!(ids(&wider(&before, &scan(&program, &[])).access).contains(&"native"));
    }

    #[test]
    fn persona_is_new_access_for_an_existing_rephrase_plugin() {
        let old = scan(&manifest("rust", &["dialog.rephrase"]), &[]);
        let new = scan(&manifest("rust", &["dialog.rephrase", "dialog.persona"]), &[]);
        assert_eq!(ids(&wider(&old, &new).access), ["dialog.persona"]);
    }

    #[test]
    fn network_allow_from_settings_is_declared_and_triggers_wider_on_update() {
        let mut old = manifest("lua", &["network"]);
        old.network_allow = vec!["api.example.com".into()];
        let before = scan(&old, &[]);

        let mut new = old.clone();
        new.network_allow_from_settings = vec!["server_url".into()];
        let list = declared(&new);
        assert_eq!(
            list.iter().find(|i| i.id == "network").unwrap().values,
            vec!["api.example.com", "настройка:server_url"]
        );

        let extra = wider(&before, &scan(&new, &[]));
        assert_eq!(ids(&extra.access), ["network"]);
        assert_eq!(extra.access[0].values, ["настройка:server_url"]);
    }

    #[test]
    fn declared_later_is_not_new() {
        // Код уже вызывал функцию, а автор лишь дописал разрешение: это расширение, раньше вызов не работал.
        let code: &[(&str, &[u8])] = &[("main.lua", b"jarvis.plugins.list()")];
        let (old, new) = (manifest("lua", &[]), manifest("lua", &["plugins"]));
        assert_eq!(ids(&wider(&scan(&old, code), &scan(&new, code)).access), ["plugins"]);
    }

    #[test]
    fn keys_for_a_backup_hold_only_what_matters() {
        let mut m = manifest("lua", &["tools", "network"]);
        m.network_allow = vec!["a.com".into()];
        assert_eq!(scan(&m, &[]).keys(), ["network", "network:a.com"]);
    }

    #[test]
    fn volume_control_requires_new_access_even_for_volume_listeners() {
        let old = manifest("lua", &["network", "events", "speaker.volume"]);
        let mut new = old.clone();
        new.permissions.push("speaker.volume.sync".into());
        let extra = wider(&scan(&old, &[]), &scan(&new, &[]));
        assert_eq!(ids(&extra.access), ["speaker.volume.sync"]);
        assert_eq!(extra.access[0].level, Warn);
        for call in ["jarvis.audio.speaker_volume()", "jarvis.audio.sync_volume(25, 30)"] {
            let code = [("main.lua", call.as_bytes())];
            assert_eq!(ids(&scan(&old, &code).found), ["undeclared.speaker.volume.sync"]);
            assert!(scan(&new, &code).found.is_empty());
        }
    }

    #[test]
    fn profiles_read_is_new_access_and_detected_when_undeclared() {
        let old = manifest("lua", &["tools"]);
        let mut new = old.clone();
        new.permissions.push("profiles.read".into());
        let extra = wider(&scan(&old, &[]), &scan(&new, &[]));
        assert_eq!(ids(&extra.access), ["profiles.read"]);
        assert_eq!(extra.access[0].level, Warn);
        let undeclared = scan(&old, &[("main.lua", b"local p = jarvis.profiles.list()")]);
        assert_eq!(ids(&undeclared.found), ["undeclared.profiles.read"]);
    }

    #[test]
    fn adding_skill_guides_requires_new_consent() {
        let old = scan(&manifest("lua", &["tools"]), &[]);
        let new = scan(&manifest("lua", &["tools", "tools.skills"]), &[]);
        let extra = wider(&old, &new);
        assert_eq!(ids(&extra.access), ["tools.skills"]);
        assert_eq!(extra.access[0].level, Warn);
    }

    #[test]
    fn system_api_permissions_have_descriptions() {
        for right in ["system.volume", "system.source", "system.mdns", "network", "music.pcm"] {
            let list = declared(&manifest("rust", &[right]));
            let item = list.iter().find(|i| i.id == right).unwrap_or_else(|| panic!("нет описания для {right}"));
            assert_ne!(item.title, "Неизвестное разрешение", "{right}");
            assert!(!item.detail.is_empty(), "{right}");
        }
    }

    #[test]
    fn capture_is_new_access_for_an_existing_commands_plugin() {
        let old = manifest("rust", &["commands", "dialog"]);
        let mut new = old.clone();
        new.permissions.push("dialog.capture".into());
        let extra = wider(&scan(&old, &[]), &scan(&new, &[]));
        assert_eq!(ids(&extra.access), ["dialog.capture"]);
        assert_eq!(extra.access[0].level, Danger);
    }
}
