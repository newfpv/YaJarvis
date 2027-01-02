//! Local commands for the speaker and the paired home. Only explicitly named
//! destinations are forwarded. A reminder's body is never sent as a command.
use super::*;
use crate::timers::{TimerCmd, parse_voice_command};

pub(super) fn clean(text: &str) -> String {
    let n = crate::fastcmd::strip_lead(&norm_text(text));
    let n = [
        "джарвис ",
        "jarvis ",
        "алиса ",
        "яндекс ",
        "сервис ",
        "service ",
        "gratis ",
        "джервис ",
        "джарвес ",
        "пожалуйста ",
    ]
    .iter()
    .find_map(|prefix| n.strip_prefix(prefix))
    .unwrap_or(&n);
    n.strip_suffix(" пожалуйста")
        .unwrap_or(n)
        .replace("стерео пару", "стереопару")
}

fn starts_schedule(words: &[&str]) -> bool {
    matches!(
        words,
        [
            "напомни" | "засеки" | "разбуди" | "таймер" | "будильник" | "напоминание",
            ..
        ] | [
            "поставь" | "заведи" | "запусти" | "создай" | "добавь" | "установи",
            "таймер" | "будильник" | "напоминание",
            ..
        ]
    )
}

// Only a request prefix, a time expression or an explicit device may precede
// a recipient. "Напомни мне через час забрать у Паши ключи" stays local.
fn time_part(words: &[&str]) -> bool {
    words.iter().all(|w| {
        matches!(
            *w,
            "мне"
                | "меня"
                | "через"
                | "спустя"
                | "в"
                | "к"
                | "на"
                | "и"
                | "сегодня"
                | "завтра"
                | "послезавтра"
                | "утра"
                | "вечера"
                | "дня"
                | "ночи"
                | "полчаса"
                | "полторы"
                | "пару"
                | "один"
                | "одну"
                | "два"
                | "две"
                | "три"
                | "четыре"
                | "пять"
                | "шесть"
                | "семь"
                | "восемь"
                | "девять"
                | "десять"
                | "пятнадцать"
                | "двадцать"
                | "тридцать"
                | "сорок"
                | "пятьдесят"
        ) || w.starts_with("минут")
            || w.starts_with("секунд")
            || w.starts_with("час")
            || w.parse::<u32>().is_ok()
    })
}

pub(super) fn schedule_for(cmd: &str, name: &str) -> Option<String> {
    let mut words: Vec<_> = cmd.split_whitespace().collect();
    if matches!(words.as_slice(), ["поставь" | "заведи" | "установи" | "создай", "мне", "таймер" | "будильник" | "напоминание", ..]) {
        words.remove(1);
    }
    if !matches!(
        words.first().copied()?,
        "поставь"
            | "заведи"
            | "запусти"
            | "создай"
            | "добавь"
            | "установи"
            | "засеки"
            | "разбуди"
            | "напомни"
            | "таймер"
            | "напоминание"
            | "будильник"
            | "у"
            | "на"
    ) {
        return None;
    }
    if !words.iter().any(|w| {
        matches!(
            *w,
            "напомни" | "засеки" | "разбуди" | "напоминание" | "таймер" | "будильник"
        )
    }) {
        return None;
    }
    let count = name.split_whitespace().count().max(1);
    let mut names = forms(name);
    names.sort_by_key(|form| std::cmp::Reverse(form.len()));
    let start = if matches!(
        words.get(1),
        Some(&"таймер" | &"напоминание" | &"будильник")
    ) {
        2
    } else {
        1
    };
    for i in 0..words.len() {
        let marker = matches!(words[i], "у" | "для" | "к" | "на");
        if !marker && i < start && i != 1 {
            continue;
        }
        let first = i + usize::from(marker);
        for len in [count + 1, count] {
            let Some(dest) = words.get(first..first + len) else {
                continue;
            };
            let target = dest.join(" ");
            let device = speaker_noun(&target);
            if !(if device {
                target_speaker(&target, name)
            } else {
                names.contains(&target)
            }) {
                continue;
            }
            if !device
                && i > start
                && (!time_part(&words[start..i]) || words[start..i].contains(&"мне"))
            {
                continue;
            }
            if !marker
                && !device
                && i == start
                && words[i] == norm_text(name)
                && words[0] == "напомни"
                && words.len() > i + 1
                && !matches!(
                    words[i + 1],
                    "через" | "в" | "завтра" | "сегодня" | "на" | "спустя" | "послезавтра"
                )
            {
                continue;
            }
            let mut out = [&words[..i], &words[first + len..]].concat();
            if !starts_schedule(&out) {
                continue;
            }
            if out.get(1) == Some(&"таймер") && out[0] != "поставь" {
                out[0] = "поставь";
            }
            if out.get(1) == Some(&"напоминание") {
                out.drain(..2);
                out.insert(0, "напомни");
            }
            return Some(out.join(" "));
        }
    }
    None
}

pub(super) fn explicit_schedule(cmd: &str) -> bool {
    let w: Vec<_> = cmd.split_whitespace().collect();
    (starts_schedule(&w)
        && (speaker_noun(cmd)
            || matches!(
                w.as_slice(),
                [
                    "напомни" | "таймер" | "разбуди" | "напоминание" | "будильник",
                    "у" | "для",
                    ..
                ] | [_, "таймер" | "будильник" | "напоминание", "у" | "для", ..]
            )))
        || (w
            .iter()
            .any(|w| matches!(*w, "таймер" | "будильник" | "напоминание"))
            && (matches!(
                w.as_slice(),
                ["поставь" | "создай" | "заведи", "у", ..]
                    | ["у", _, "поставь" | "создай" | "заведи", ..]
            ) || cmd.contains("таймер на ") && cmd.contains(" у ")))
}

// Remember a single, incomplete addressed request, never a global default destination.
struct Prompt {
    id: String,
    cmd: String,
    at: Instant,
}
static PROMPT: Mutex<Option<Prompt>> = Mutex::new(None);
pub(super) fn ask(p: &Peer, cmd: &str, now: &jiff::Zoned) -> Option<String> {
    let question = match parse_voice_command(cmd, now) {
        Some(TimerCmd::Clarify(q)) => q,
        Some(TimerCmd::SetReminder { ref label, .. }) if label.is_empty() => "О чём напомнить?",
        None if cmd.starts_with("напомни") => "Когда и о чём напомнить?",
        None if cmd.contains("таймер") => "На сколько поставить таймер?",
        None if cmd.contains("будильник") => "На какое время поставить будильник?",
        _ => return None,
    };
    *PROMPT.lock().unwrap() = Some(Prompt {
        id: p.who.id.clone(),
        cmd: cmd.into(),
        at: Instant::now(),
    });
    Some(format!("Колонка «{}». {question}", p.who.name))
}
pub(super) fn resume(cmd: &str, peers: &[Peer]) -> Option<(Peer, &'static str, String)> {
    let lock = PROMPT.lock().unwrap();
    let pending = lock.as_ref()?;
    if pending.at.elapsed() > Duration::from_secs(60) {
        return None;
    }
    let p = peers.iter().find(|p| p.who.id == pending.id)?;
    let first = cmd.split_whitespace().next()?;
    let now = jiff::Zoned::now();
    let need_subject = matches!(parse_voice_command(&pending.cmd, &now),
        Some(TimerCmd::SetReminder { label, .. }) if label.is_empty());
    if need_subject {
        // Only accept a short answer to the current question. Do not send a
        // new imperative, stop command or a private chat request to the peer.
        if pending.at.elapsed() > Duration::from_secs(20)
            || crate::fastcmd::is_stop(cmd)
            || matches!(first, "не" | "нет" | "неважно" | "отмени" | "отмена" | "спасибо"
                | "включи" | "выключи" | "позвони" | "передай" | "скажи" | "поставь" | "создай"
                | "заведи" | "напомни" | "отправь" | "покажи" | "расскажи" | "как" | "когда" | "что")
            || !(first.ends_with("ть") || first.ends_with("ться") || first.ends_with("ти")
                || matches!(first, "про" | "о" | "об" | "чтобы" | "надо" | "нужно"))
        {
            return None;
        }
    } else if !matches!(
        first,
        "на" | "в" | "через" | "завтра" | "сегодня" | "послезавтра" | "спустя"
    ) && !time_part(&[first])
    {
        return None;
    }
    let glue = if pending.cmd == "напомни" && time_part(&[first]) &&
        !matches!(first, "через" | "в" | "на" | "к" | "завтра" | "сегодня" | "послезавтра" | "спустя") {
        " через "
    } else if pending.cmd.contains("таймер") && !matches!(first, "на" | "через") {
        " на "
    } else {
        " "
    };
    let full = format!("{}{glue}{cmd}", pending.cmd);
    if !matches!(
        parse_voice_command(&full, &now),
        Some(TimerCmd::SetTimer { .. } | TimerCmd::SetAlarm { .. } | TimerCmd::SetReminder { .. })
    ) {
        return None;
    }
    Some((p.clone(), "schedule", full))
}
pub(super) fn clear_prompt() {
    *PROMPT.lock().unwrap() = None;
}

#[derive(PartialEq, Debug)]
pub(super) enum Local {
    Rename(String),
    Unpair,
    Toggle(&'static str, bool),
    Brightness(u8),
    Status,
    Equalizer(crate::tone::Ask),
}

pub(super) fn local(cmd: &str) -> Option<Local> {
    use Local::*;
    if let Some(ask) = crate::tone::asked(cmd) {
        return Some(Equalizer(ask));
    }
    for lead in [
        "назови эту колонку ",
        "назови колонку ",
        "назови эту станцию ",
        "переименуй колонку в ",
        "переименуй эту колонку в ",
        "переименуй станцию в ",
        "поменяй имя колонки на ",
    ] {
        if let Some(name) = cmd.strip_prefix(lead) {
            let name = name.strip_prefix("как ").unwrap_or(name);
            let mut chars = name.chars();
            return Some(Rename(
                chars.next()?.to_uppercase().collect::<String>() + chars.as_str(),
            ));
        }
    }
    if matches!(
        cmd,
        "как называется эта колонка"
            | "как называется колонка"
            | "название колонки"
            | "как зовут колонку"
            | "какие колонки дома"
            | "какие колонки подключены"
    ) {
        return Some(Status);
    }
    if matches!(
        cmd,
        "разъедини стереопару"
            | "раздели стереопару"
            | "отключи стереопару"
            | "выключи стереопару"
            | "распусти стереопару"
            | "разорви стереопару"
            | "отключи совместное воспроизведение"
    ) {
        return Some(Unpair);
    }
    for prefix in [
        "установи яркость часов ",
        "поставь яркость часов ",
        "яркость дисплея ",
        "яркость часов ",
        "сделай яркость часов ",
        "яркость экрана ",
    ] {
        if let Some(tail) = cmd.strip_prefix(prefix) {
            let n = tail.strip_prefix("на ").unwrap_or(tail);
            let n = n
                .split_once(' ')
                .filter(|(_, end)| matches!(*end, "процент" | "процента" | "процентов"))
                .map_or(n, |(n, _)| n);
            return n
                .parse::<u8>()
                .ok()
                .filter(|v| (1..=100).contains(v))
                .map(Brightness);
        }
    }
    let (enable, what) = [
        ("включи ", true),
        ("покажи ", true),
        ("выключи ", false),
        ("отключи ", false),
        ("скрой ", false),
    ]
    .iter()
    .find_map(|(prefix, on)| cmd.strip_prefix(prefix).map(|t| (*on, t)))?;
    let key = match what {
        "часы" | "часы на колонке" | "дисплей часов" => "часы",
        "режим не беспокоить" | "не беспокоить" => {
            "режим «Не беспокоить»"
        }
        "ночной режим" => "ночной режим",
        "блокировку кнопок" | "блокировку кнопок колонки" => {
            "блокировку кнопок"
        }
        "локальные таймеры" | "локальные таймеры и будильники" => {
            "локальные таймеры"
        }
        "автогромкость" | "автоматическую громкость" => {
            "автогромкость"
        }
        "перебивание голосом" | "перебивание по имени" => {
            "перебивание по имени"
        }
        "режим без алисы" => "режим без Алисы",
        "режим алисы" | "штатную алису" => {
            return Some(Toggle("режим без Алисы", !enable));
        }
        _ => return None,
    };
    Some(Toggle(key, enable))
}

pub(super) async fn apply(app: &App, cmd: Local) -> ResultMsg<String> {
    use Local::*;
    match cmd {
        Unpair => disconnect(app).await,
        Equalizer(ask) => crate::tone::answer(&app.store, &ask),
        Rename(name) => {
            let _guard = EDIT.lock().await;
            let mut net = NET.lock().unwrap();
            let n = net.as_mut().ok_or(LOST)?;
            let mut new = n.home.clone();
            new.me.name = name.clone();
            if !valid(&new.me) {
                return Err("Нужно имя до 32 символов, с буквами.".into());
            }
            if n.peers
                .values()
                .any(|p| norm_text(&p.who.name) == norm_text(&name))
            {
                return Err("В доме уже есть колонка с таким именем.".into());
            }
            save(app, &new).map_err(|_| "Не удалось сохранить имя.")?;
            n.home = new;
            Ok(format!("Теперь эта колонка называется «{name}»."))
        }
        Status => {
            let name = home().ok_or(LOST)?.me.name;
            let others = peers()
                .into_iter()
                .filter(|p| p.seen.elapsed().as_secs() < 20)
                .map(|p| p.who.name)
                .collect::<Vec<_>>();
            Ok(if others.is_empty() {
                format!("Эта колонка — «{name}».")
            } else {
                format!(
                    "Эта колонка — «{name}». На связи ещё {}.",
                    others.join(", ")
                )
            })
        }
        Toggle("режим без Алисы", enable) => {
            let (_, reboot) = crate::web::set_no_alice(app, enable).await?;
            Ok(no_alice_reply(enable, reboot))
        }
        _ => {
            let mut result = String::new();
            app.store
                .update(|s| -> io::Result<()> {
                    result = match cmd {
                        Brightness(value) => {
                            s.modes.brightness = value;
                            format!("Яркость часов {value} процентов.")
                        }
                        Toggle(key, on) => {
                            match key {
                                "часы" => s.modes.clock = on,
                                "режим «Не беспокоить»" => s.modes.dnd = on,
                                "ночной режим" => s.night.enabled = on,
                                "блокировку кнопок" => s.modes.lock_buttons = on,
                                "локальные таймеры" if !on && s.standalone_no_alice => {
                                    return Err(io::Error::other(
                                        "Без Алисы таймеры работают только на колонке.",
                                    ));
                                }
                                "локальные таймеры" => s.native_timers = on,
                                "автогромкость" => s.smart_volume = on,
                                "перебивание по имени" => s.wake_interrupt = on,
                                _ => return Err(invalid()),
                            }
                            let mut answer = format!(
                                "{} {key}",
                                if on {
                                    "Включил"
                                } else {
                                    "Выключил"
                                }
                            );
                            if on && key == "ночной режим" {
                                answer +=
                                    &format!(" по расписанию с {} до {}", s.night.from, s.night.to);
                            }
                            if on && key == "режим «Не беспокоить»" {
                                answer +=
                                    &format!(" по расписанию с {} до {}", s.modes.from, s.modes.to);
                            }
                            answer + "."
                        }
                        _ => return Err(invalid()),
                    };
                    Ok(())
                })
                .map_err(|e| e.to_string())?;
            if matches!(cmd, Toggle("ночной режим", _)) {
                let store = app.store.clone();
                tokio::task::spawn_blocking(move || crate::speakervol::night_cap(&store));
            }
            Ok(result)
        }
    }
}

/// Ответ на «включи режим без Алисы». Режим обычно применяется сразу; о хабе умного дома
/// предупреждаем, потому что вместе с Алисой останавливаются все службы прошивки (#477).
fn no_alice_reply(enable: bool, reboot: bool) -> String {
    let mut reply = format!("Режим без Алисы {}.", if enable { "включён" } else { "выключен" });
    if enable {
        reply.push_str(" Хаб умного дома Яндекса на этой колонке тоже выключен.");
    }
    if reboot {
        reply.push_str(" Чтобы применить изменение, перезагрузите колонку.");
    }
    reply
}

#[cfg(test)]
mod tests {
    #[test]
    fn no_alice_reply_warns_about_the_hub_and_asks_to_reboot_only_when_needed() {
        assert_eq!(super::no_alice_reply(false, false), "Режим без Алисы выключен.");
        let on = super::no_alice_reply(true, false);
        assert!(on.contains("Хаб умного дома") && !on.contains("перезагрузите"), "{on}");
        assert!(super::no_alice_reply(true, true).ends_with("перезагрузите колонку."));
    }

    use super::*;
    #[test]
    fn spoken_destinations() {
        for (request, body) in [
            (
                "Jarvis, поставь таймер у Паши на 5 минут.",
                "поставь таймер на 5 минут",
            ),
            (
                "поставь у Паши таймер на 5 минут",
                "поставь таймер на 5 минут",
            ),
            (
                "Поставь таймер на пять минут на колонке Паши",
                "поставь таймер на пять минут",
            ),
            (
                "поставь таймер на 5 минут Паше",
                "поставь таймер на 5 минут",
            ),
            ("поставь напоминание у Паши", "напомни"),
            ("поставь мне таймер Паше на 5 минут", "поставь таймер на 5 минут"),
            ("gratis поставь таймер на 20 секунд Паше", "поставь таймер на 20 секунд"),
            (
                "Напомни Паше через 10 минут выпить чай",
                "напомни через 10 минут выпить чай",
            ),
            (
                "поставь напоминание на Пашиной колонке в 10 позвонить",
                "напомни в 10 позвонить",
            ),
            (
                "Заведи будильник у Паши на 7 утра",
                "заведи будильник на 7 утра",
            ),
        ] {
            assert_eq!(
                schedule_for(&clean(request), "Паша").as_deref(),
                Some(body),
                "{request}"
            );
        }
        for cmd in [
            "напомни мне через час забрать у паши ключи",
            "таймер на 5 минут",
            "не ставь таймер паше",
            "скажи паше привет",
            "напомни мне позвонить паше в 8",
        ] {
            assert_eq!(schedule_for(cmd, "Паша"), None, "{cmd}");
        }
        for cmd in [
            "перенеси музыку на колонку паши",
            "перенеси музыку паше",
            "перенеси трек к паше",
        ] {
            assert_eq!(parse(cmd, "Паша"), Some(("move", String::new())));
        }
    }
    #[test]
    fn short_settings() {
        assert_eq!(
            local(&clean("Джарвис, назови эту колонку Кухня.")),
            Some(Local::Rename("Кухня".into()))
        );
        assert_eq!(
            local("выключи режим алисы"),
            Some(Local::Toggle("режим без Алисы", true))
        );
        assert_eq!(
            local("поставь яркость часов на 35 процентов"),
            Some(Local::Brightness(35))
        );
        assert!(local("не отключай режим без алисы").is_none());
        assert!(local("почему выключи режим алисы").is_none());
        assert!(local("назови колонку").is_none());
        assert!(local("яркость часов 110").is_none());
    }
}
