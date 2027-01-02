//! Быстрые команды без модели: «стоп», команды Алисе (таймеры, будильники, музыка), короткие команды
//! умного дома. Распознаются по расшифровке речи и выполняются сразу.

use regex_lite::Regex;
use std::sync::LazyLock;

const LEAD: &str = r"^(?:(?:эй|слушай|так|ну)\s+)?(?:(?:джарвис|jarvis|алиса)\s+)?";
const L: &str = "[а-яa-z]";

macro_rules! re {
    ($name:ident, $e:expr) => {
        static $name: LazyLock<Regex> = LazyLock::new(|| Regex::new(&$e).unwrap());
    };
}

re!(FAST_CMD, format!(r"{LEAD}(включи|выключи|погаси|отключи|зажги|запусти сценарий|запусти|останови)\s+(.+?)(?:\s+пожалуйста)?$"));
re!(COLOR, format!(
    r"{LEAD}(?:сделай|поставь|включи|переключи|измени|смени)\s+(?:цвет\s+)?(.+?)\s+(?:на\s+)?(красн|оранжев|желт|зелен|голуб|син|фиолетов|розов|бел|тепл|холодн|нейтральн){L}*(?:\s+(?:цвет|свет){L}*)?$"
));
re!(LEAD_RE, LEAD);
// Короткая команда завершения разговора. Просьба остановить музыку распознаётся отдельно.
const STOP_WAKES: &str = r"джарвис|jarvis|сервис|service|джарис|чарлис|дарвис|жарвис|алиса|алис|элис|лиса|лиза|alisa|alice|lisa|яндекс|yandex";
const STOP_FILLERS: &str = r"эй|ну|так|да|ой|все|ладно|короче|блин|бля|блядь|блять|сука|нахуй|на хуй|ебаный|ты|уже|спасибо|пожалуйста|давай";
const STOP_CORE: &str = concat!(
    r"стоп|stop|замолчи|замолкни|замолчите|замолкните|заткнись|заткнитесь|остановись|остановитесь|",
    r"прекрати|прекратите|отбой|умолкни|умолкните|выключись|выключитесь|отключись|отключитесь|",
    r"вырубись|вырубитесь|хватит|тихо|достаточно|пока|молчи|помолчи|выключи меня|завали ебало|",
    r"завали рот|закрой рот|перестань говорить|хватит говорить|хватит болтать|не говори|",
    r"(?:закрой|закончи|заверши|выключи|останови|прекрати)\s+(?:чат|разговор|диалог|сессию|беседу)|",
    r"на этом все|можешь идти|свободен|свободна|стоп говорить|стоп разговор"
);
re!(STOP, format!(
    r"^(?:(?:{STOP_WAKES}|{STOP_FILLERS})\s+)*(?:{STOP_CORE})(?:\s+(?:{STOP_CORE}|{STOP_FILLERS}|{STOP_WAKES}))*$"
));
re!(STOP_ALL, r"(?:^|\s)(?:стоп|stop|остановись|прекрати)(?:\s|$)");
re!(URGENT_STOP_DIALOG, concat!(
    r"(?:^|\s)(?:замолч|замолкн|заткн|завали ебало|завали рот|закрой рот|остановис|отбой|умолкн|",
    r"хватит говорить|перестань говорить|закрой чат|закончи разговор|заверши разговор|выключись|отключись)"
));
re!(HOME_WORDS, r"(свет|ламп|люстр|лент|торшер|пылесос|пылик|робот|кондиц|кондей|кондер|розетк|увлажнит|очистит|чайник|телевизор|яркост|сценари|штор|занавес|обогрев|вентилятор|температур)");
re!(HOME_VERBS, format!(
    r"{LEAD}(?:включи|выключи|погаси|отключи|зажги|запусти|останови|сделай|поставь|убавь|прибавь|увеличь|уменьши|открой|закрой|отправь|верни)\s"
));
// «таймер на минуту», «будильник на семь» — без глагола тоже просьба к Алисе
re!(ALICE_VERBS, r"^(?:включи|выключи|поставь|заведи|запусти|отмени|убери|удали|останови|сделай|прибавь|убавь|продолжи|напомни|разбуди|засеки|сколько осталось|какие|что (?:сейчас )?играет|громче|потише|тише|пауза|дальше|следующ|таймер|будильник)");
re!(ALICE_THINGS, r"(таймер|будильник|напомни|напоминани|разбуди|засеки|музык|песн|трек|плейлист|радио|подкаст|сказк|звуки|громкост|громче|потише|тише|на паузу|пауза|играет|блютуз|bluetooth)");
re!(MUSIC_PLAY, r"^(?:включи|поставь|заведи|запусти|проиграй)(?:\s|$)");
re!(MUSIC_WORDS, r"(музык|песн|трек|плейлист|радио|подкаст|альбом)");
re!(NOT_MUSIC, r"(таймер|будильник|напомни|напоминани|разбуди|засеки|громкост|громче|потише|тише|пауз|блютуз|bluetooth)");
re!(YOUTUBE, r"(?:^|\s)(?:ютуб(?:е|а)?|ютьюб(?:е|а)?|youtube|youtu be)(?:\s|$)");
re!(ALICE_SCHEDULE, r"^(?:(?:разбуди|напомни|засеки)(?:\s|$)|(?:(?:поставь|заведи|запусти|включи|установи|создай)\s+)?(?:будильник|таймер|напоминание)(?:\s|$))");
re!(DURATION_WORD, r"^(?:(?:секунд|минут|час|день|дня|дней|недел|месяц|полминут|полчас)[а-я]*|сутки|суток|мин|сек|ч)$");

pub const ALICE_TIME_QUESTION: &str = "Повтори команду целиком и укажи, когда или через сколько.";
pub const YOUTUBE_QUESTION: &str = "Что включить на YouTube? Назови трек или исполнителя.";
pub const PLAYLIST_QUESTION: &str = "Какой плейлист включить? Назови его название.";

pub fn youtube_request(text: &str) -> bool {
    let bare = strip_lead(&norm_text(text));
    MUSIC_PLAY.is_match(bare.strip_prefix("пожалуйста ").unwrap_or(&bare)) && YOUTUBE.is_match(&bare)
}

pub fn clarification(text: &str) -> Option<&'static str> {
    let bare = strip_lead(&norm_text(text));
    if classify_schedule(&bare) == AliceSchedule::Pending {
        return Some(ALICE_TIME_QUESTION);
    }
    let bare = bare.strip_prefix("пожалуйста ").unwrap_or(&bare);
    let bare = bare.strip_suffix(" пожалуйста").unwrap_or(bare);
    if MUSIC_PLAY.is_match(bare) && YOUTUBE.is_match(bare)
        && bare.split_whitespace().skip(1).all(|word| matches!(word,
            "на" | "в" | "с" | "из" | "ютуб" | "ютубе" | "ютуба" | "ютьюб" | "ютьюбе" | "ютьюба" | "youtube" |
            "трек" | "песню" | "музыку" | "ролик" | "видео" | "клип" | "плейлист" | "альбом" | "подкаст"))
    {
        return Some(YOUTUBE_QUESTION);
    }
    if MUSIC_PLAY.is_match(bare) {
        let rest: Vec<&str> = bare
            .split_whitespace()
            .skip(1)
            .filter(|w| {
                !matches!(
                    *w,
                    "мой"
                        | "свой"
                        | "сохраненный"
                        | "личный"
                        | "на"
                        | "в"
                        | "с"
                        | "из"
                        | "ютуб"
                        | "ютубе"
                        | "ютуба"
                        | "youtube"
                )
            })
            .collect();
        if !rest.is_empty() && rest.iter().all(|w| matches!(*w, "плейлист" | "плейлисты")) {
            return Some(PLAYLIST_QUESTION);
        }
    }
    let mut words = bare.split_whitespace();
    let verb = words.next()?;
    if ALICE_VERBS.is_match(bare) && matches!(words.next_back(), Some("на" | "в" | "с" | "из" | "для" | "через" | "до")) {
        return Some("Договори, пожалуйста. Что нужно сделать?");
    }
    (verb == bare && MUSIC_PLAY.is_match(bare)).then_some("Что включить?")
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AliceSchedule {
    None,
    Pending,
    Ready,
}

/// Фраза явно не договорена: кончается предлогом, союзом, «кто/что», «моё» или голым глаголом
/// с хвостом («перемотай», «включи»). Распознавание на этом месте часто просто отстаёт (#62),
/// поэтому быстрые команды ядра и плагинов ждут продолжения, как недоговорённый таймер.
pub fn unfinished(text: &str) -> bool {
    let bare = strip_lead(&norm_text(text));
    let Some(last) = bare.split_whitespace().next_back() else { return false };
    // «выключи свет через 30» — ещё не сказано, минут или секунд.
    if matches!(bare.split_whitespace().rev().nth(1), Some("через" | "спустя")) && last.parse::<u32>().is_ok() {
        return true;
    }
    matches!(
        last,
        "на" | "в" | "во" | "с" | "со" | "к" | "ко" | "по" | "из" | "от" | "до" | "за" | "для" | "про" | "через"
            | "под" | "над" | "о" | "об" | "у" | "при" | "без" | "и" | "а" | "но" | "или" | "кто" | "что" | "чего"
            | "какой" | "какую" | "какое" | "мое" | "мой" | "моя" | "мою" | "мои" | "моих" | "свою" | "свой" | "эту" | "этот"
    ) || matches!(
        bare.as_str(),
        "включи" | "поставь" | "найди" | "перемотай" | "перемотай вперед" | "перемотай назад" | "промотай" | "отмотай"
    )
}

pub fn alice_schedule(text: &str) -> AliceSchedule {
    let bare = strip_lead(&norm_text(text));
    classify_schedule(&bare)
}

fn classify_schedule(bare: &str) -> AliceSchedule {
    if !ALICE_SCHEDULE.is_match(bare) {
        return AliceSchedule::None;
    }
    let bare = bare.strip_suffix(" пожалуйста").unwrap_or(bare);
    let last = bare.split_whitespace().next_back().unwrap_or_default();
    if matches!(last, "через" | "спустя" | "на" | "в" | "к" | "до" | "после" | "перед" | "около" | "и")
        || matches!(bare, "разбуди" | "разбуди меня" | "напомни" | "напомни мне" | "поставь таймер" | "поставь будильник" | "таймер" | "будильник")
    {
        return AliceSchedule::Pending;
    }
    let timer = bare.split_whitespace().take(2).any(|word| word == "таймер");
    if timer && bare.split_whitespace().any(|w| matches!(w, "паузу" | "паузе" | "паузы")) {
        return AliceSchedule::Ready;
    }
    let mut words = bare.split_whitespace();
    let relative = words.any(|word| matches!(word, "через" | "спустя") || (timer && word == "на"));
    if relative && !words.any(|word| DURATION_WORD.is_match(word)) {
        return AliceSchedule::Pending;
    }
    AliceSchedule::Ready
}

/// Нижний регистр, ё → е, без знаков препинания, одиночные пробелы.
pub fn norm_text(s: &str) -> String {
    let s = s.to_lowercase().replace('ё', "е");
    let cleaned: String = s.chars().map(|c| if c.is_alphanumeric() || c.is_whitespace() { c } else { ' ' }).collect();
    cleaned.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn is_stop_filler_or_wake(w: &str) -> bool {
    matches!(
        w,
        "джарвис" | "jarvis" | "сервис" | "service" | "джарис" | "чарлис" | "дарвис" | "жарвис"
            | "алиса" | "алис" | "элис" | "лиса" | "лиза" | "alisa" | "alice" | "lisa"
            | "яндекс" | "yandex"
            | "эй" | "ну" | "так" | "да" | "ой" | "все" | "ладно" | "короче" | "блин"
            | "бля" | "блядь" | "блять" | "сука" | "нахуй" | "ебаный" | "ты" | "уже"
            | "спасибо" | "пожалуйста" | "давай"
    )
}

fn is_stop_strong_word(w: &str) -> bool {
    matches!(
        w,
        "стоп" | "stop" | "замолчи" | "замолкни" | "замолчите" | "замолкните"
            | "заткнись" | "заткнитесь" | "остановись" | "остановитесь"
            | "прекрати" | "прекратите" | "отбой"
    )
}

fn is_stop_count_word(w: &str) -> bool {
    is_stop_strong_word(w) || matches!(w, "хватит" | "умолкни" | "умолкните")
}

fn ends_with_repeated_stop(n: &str) -> bool {
    let bare = strip_lead(n);
    if bare.split_whitespace().next().is_some_and(|w| {
        matches!(w, "включи" | "поставь" | "заведи" | "запусти" | "проиграй" | "найди")
    }) {
        return false;
    }
    let words: Vec<&str> = n.split_whitespace().collect();
    let mut i = words.len();
    let mut count = 0usize;
    let mut has_strong = false;
    let mut seen_stop = false;
    while i > 0 {
        i -= 1;
        let w = words[i];
        if is_stop_strong_word(w) {
            count += 1;
            has_strong = true;
            seen_stop = true;
            continue;
        }
        if w == "хватит" {
            count += 1;
            seen_stop = true;
            continue;
        }
        if w == "хуй" && i > 0 && words[i - 1] == "на" {
            i -= 1;
            continue;
        }
        if is_stop_filler_or_wake(w) {
            continue;
        }
        if seen_stop {
            break;
        }
        return false;
    }
    count >= 2 && has_strong
}

fn has_standalone_stop_word(n: &str) -> bool {
    let bare = strip_lead(n);
    if bare.split_whitespace().next().is_some_and(|w| {
        matches!(w, "включи" | "поставь" | "заведи" | "запусти" | "проиграй" | "найди")
    }) {
        return false;
    }
    let words: Vec<&str> = n.split_whitespace().collect();
    for (i, &w) in words.iter().enumerate() {
        if !matches!(w, "стоп" | "stop") {
            continue;
        }
        if i > 0
            && matches!(
                words[i - 1],
                "пит" | "pit" | "нон" | "non" | "авто" | "auto" | "полный"
                    | "песню" | "песня" | "трек" | "слово" | "знак" | "про" | "не"
            )
        {
            continue;
        }
        if i + 1 < words.len() {
            let nx = words[i + 1];
            if [
                "кран", "сигнал", "слов", "кадр", "лист", "машин", "лини", "тайм",
                "музык", "трек", "песн", "радио", "плеер", "таймер", "будильник",
                "пылесос", "свет", "ламп",
            ]
            .iter()
            .any(|p| nx.starts_with(p))
            {
                continue;
            }
        }
        let mut j = i + 1;
        let mut tail_ok = true;
        while j < words.len() {
            let t = words[j];
            if t == "на" && j + 1 < words.len() && words[j + 1] == "хуй" {
                j += 2;
                continue;
            }
            if is_stop_count_word(t) || is_stop_filler_or_wake(t) {
                j += 1;
                continue;
            }
            tail_ok = false;
            break;
        }
        if tail_ok {
            return true;
        }
    }
    false
}

pub fn is_stop(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.ends_with('?') || has_stop_negation(trimmed) {
        return false;
    }
    let n = norm_text(trimmed);
    if n.is_empty() || STOP_INTENT_META.is_match(&format!(" {n} ")) {
        return false;
    }
    STOP.is_match(&n) || ends_with_repeated_stop(&n)
}

/// Повторённый или однозначно диалоговый «стоп», который не нужно задерживать на ожидание тишины.
pub fn is_urgent_stop(text: &str) -> bool {
    if !is_stop(text) {
        return false;
    }
    let n = norm_text(text);
    let count = n.split_whitespace().filter(|w| is_stop_count_word(w)).count();
    count >= 2 || URGENT_STOP_DIALOG.is_match(&n)
}

re!(STOP_NEGATION, concat!(
    r" (?:не замолкай|не замолкайте|не замолчи|не замолчите|не молчи|не молчите|",
    r"не затыкайся|не затыкайтесь|не останавливай(?:ся|тесь|те)?|",
    r"не отключай(?:ся|тесь)?|не выключай(?:ся|тесь)?|не закрывай(?:ся|тесь)?|",
    r"не завершай|не заканчивай|не уходи|не уходите|не прекращай|не бросай|не сбрасывай|не прерывай|",
    r"не (?:надо|нужно|смей) (?:молчать|останавливаться|замолкать|отключаться|выключаться|уходить|прекращать|закрывать)|",
    r"(?:хватит|перестань|перестаньте|прекрати) молчать|",
    r"останься|оставайся|оставайтесь|продолжай|продолжайте|давай продолжим|говори дальше|рассказывай дальше|",
    r"don t stop|dont stop|do not stop|keep talking|don t shut up|dont shut up|stay with me|don t hang up|dont hang up) "
));

re!(STOP_INTENT_META, concat!(
    r" (?:как сказать|как будет|как переводится|переведи|что значит|что означает|",
    r"он сказал|она сказала|они сказали|сказал мне|сказала мне|пишет мне|кто сказал|",
    r"почему он|почему она|в фильме|в песне|в книге|в сериале|объясни|расскажи про) "
));

re!(STOP_INTENT_PHRASES, concat!(
    r" (?:замолчи|замолкни|замолчите|замолкните|помолчи|помолчите|умолкни|умолкните|",
    r"заткнись|заткнитесь|заглохни|заглохните|притихни|притихните|стихни|стихните|",
    r"отвали|отвалите|отстань|отстаньте|отъебись|отьебись|отъебитесь|съебись|сьебись|",
    r"отвянь|отвяньте|отвяжись|отвяжитесь|проваливай|проваливайте|исчезни|исчезните|",
    r"свали отсюда|сваливай|сваливайте|выключись|выключитесь|отключись|отключитесь|",
    r"вырубись|вырубитесь|сворачивайся|сворачивайтесь|закругляйся|закругляйтесь|",
    r"(?:завали|заваливай|закрой|закрывай|прикрой|захлопни|захлопывай|заткни|прихлопни|забей) (?:\S+ ){0,2}(?:рот|ротик|роток|пасть|ебало|ебальник|ебло|хлебало|варежку|варежка|хлеборезку|клюв|хавало|морду|рыло|фонтан)|",
    r"(?:рот|ротик|роток|пасть|ебало|ебальник|ебло|хлебало|варежку|варежка|хлеборезку|клюв|хавало|морду|рыло|фонтан) (?:\S+ ){0,2}(?:завали|заваливай|закрой|закрывай|прикрой|захлопни|захлопывай|заткни|прихлопни|забей)|",
    r"прикуси (?:\S+ )?язык|язык (?:\S+ )?прикуси|",
    r"(?:хватит|перестань|прекрати|завязывай|кончай|хорош|будет|довольно) (?:уже |мне |нам )?(?:говорить|болтать|трепаться|пиздеть|пиздить|базарить|тарахтеть|душнить|трындеть|разговаривать|отвечать|нести бред|нести чушь|чушь нести)|",
    r"не (?:болтай|пизди|тарахти|душни|разговаривай)|",
    r"(?:больше )?не говори(?: больше| ничего| со мной| мне)?|",
    r"молчи(?: уже| пожалуйста| блин| бля)?|молчать|будь тише|сиди тихо|тихо (?:уже|блин|бля|пожалуйста|будь|сиди)|пожалуйста тихо|",
    r"(?:закрой|закончи|заверши|останови|прекрати|выключи|отключи|сверни|выруби) (?:этот |наш |текущий |свой )?(?:чат|разговор|диалог|сессию|беседу|микрофон)|",
    r"(?:закончим|завершим|закроем|свернем) (?:на этом|разговор|диалог|беседу|общаться|болтать|говорить)|",
    r"все (?:спасибо|хватит|достаточно|пока|свободен|отбой|молчи|замолчи|хорош)|",
    r"спасибо (?:все|пока|до свидания|свободен|хватит|достаточно|на этом все)|",
    r"на этом все|можешь (?:быть свободен|идти|отдыхать|замолчать|замолкнуть|отключаться|выключаться)|",
    r"(?:ты )?(?:свободен|свободна)|",
    r"остановись|остановитесь|прекрати(?: уже| пожалуйста| блин| бля| блядь)?|отбой|хватит уже|",
    r"иди (?:отдыхай|спать|нахуй|на хуй|нафиг|в жопу|отсюда|лесом)|",
    r"пошел (?:нахуй|на хуй|нафиг|в жопу|вон|отсюда)|катись|",
    r"до свидания|до встречи|до завтра|спокойной ночи|доброй ночи|(?:давай|ладно|ну) пока|я пошел|я ухожу|мне пора|",
    r"(?:больше ничего|ничего больше) не надо|",
    r"shut up|be quiet|stop talking|quiet please|go away|fuck off|leave me alone|end (?:the )?(?:conversation|chat|session)|goodbye|good night|talk to you later|bye bye) "
));

/// Явная просьба не прерывать разговор («не замолкай», «продолжай»).
pub fn has_stop_negation(text: &str) -> bool {
    let n = norm_text(text);
    if n.is_empty() {
        return false;
    }
    let padded = format!(" {n} ");
    STOP_NEGATION.is_match(&padded)
}

/// Быстрая проверка явной просьбы пользователя замолчать, остановиться или завершить разговор
/// (включая сленг и разговорные формулировки). Неоднозначные и вопросительные фразы оставляет
/// нейтральному текстовому классификатору.
pub fn has_user_stop_intent(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.ends_with('?') || has_stop_negation(trimmed) {
        return false;
    }
    if is_stop(trimmed) {
        return true;
    }
    let n = norm_text(trimmed);
    if n.is_empty() {
        return false;
    }
    let padded = format!(" {n} ");
    if STOP_INTENT_META.is_match(&padded) {
        return false;
    }
    STOP_INTENT_PHRASES.is_match(&padded) || has_standalone_stop_word(&n)
}

/// Фразы, которые могут остановить музыку, если разговор не идёт.
pub fn is_stop_all(text: &str) -> bool {
    let n = norm_text(text);
    is_stop(text) && STOP_ALL.is_match(&n)
}

re!(STOP_FAREWELL, concat!(
    r"(?:^|\s)(?:пока|можешь идти|свободен|свободна|на этом все|",
    r"(?:закрой|закончи|заверши|выключи|останови|прекрати)\s+(?:чат|разговор|диалог|сессию|беседу))(?:\s|$)"
));

/// Ставить ли музыку на паузу вместе с концом разговора. «Стоп», «остановись» и «прекрати» — всегда.
/// С настройкой `any_stop_word` — и любое слово, которым просят замолчать («хватит», «заткнись», «тихо»).
/// Прощание («пока», «закончи разговор») музыку не трогает.
pub fn stop_pauses_music(text: &str, any_stop_word: bool) -> bool {
    is_stop_all(text) || any_stop_word && is_stop(text) && !STOP_FAREWELL.is_match(&norm_text(text))
}

/// Короткая просьба только о музыке: «останови музыку», «поставь на паузу». После неё разговор закрывают.
pub fn only_music_stop(text: &str) -> bool {
    let n = norm_text(text);
    (1..=5).contains(&n.split_whitespace().count())
        && ["пауз", "останов", "выключ", "выруб", "стоп"].iter().any(|w| n.contains(w))
}

/// Чистая команда умного дома («выключи свет», «сделай лампу синей»).
pub fn home_like(n: &str) -> bool {
    FAST_CMD.is_match(n) || COLOR.is_match(n)
}

/// Похоже на просьбу к умному дому: есть действие или домашняя вещь. Остальное — просто разговор.
pub fn home_request(text: &str) -> bool {
    let n = norm_text(text);
    home_like(&n) || HOME_WORDS.is_match(&n) || n.split_whitespace().any(crate::delayed::is_verb)
}

/// A single immediate device command. Keep questions, media, delayed or mixed
/// requests with the selected assistant or the speaker's scheduler.
pub(crate) fn direct_home_command(text: &str) -> bool {
    let n = norm_text(text);
    let bare = strip_lead(&n);
    if bare.split_whitespace().count() > 9 || ALICE_THINGS.is_match(&bare)
        || bare.split_whitespace().any(|w| matches!(w,
            "и" | "или" | "а" | "если" | "когда" | "потом" | "не" | "через" | "завтра" | "позже" | "после" | "пока" | "перед"))
    {
        return false;
    }
    home_command_local(text).is_some()
        || (bare.starts_with("установи ") && HOME_WORDS.is_match(&bare))
}

pub fn strip_lead(n: &str) -> String {
    LEAD_RE.replace(n, "").into_owned()
}

/// Короткий звук «готово» / «не вышло», 16 кГц.
pub fn earcon(ok: bool) -> Vec<i16> {
    use std::f64::consts::PI;
    let tones: &[(f64, f64)] = if ok { &[(880.0, 0.07), (1320.0, 0.09)] } else { &[(660.0, 0.09), (440.0, 0.14)] };
    let rate = 16000.0;
    let mut out = vec![];
    for &(f, d) in tones {
        let n = (d * rate) as usize;
        for i in 0..n {
            let env = (i.min(n - i) as f64 / (0.008 * rate)).min(1.0);
            out.push((9000.0 * env * (2.0 * PI * f * i as f64 / rate).sin()) as i16);
        }
        out.extend(std::iter::repeat_n(0, 16000 / 50));
    }
    out.extend(std::iter::repeat_n(0, 16000 / 10));
    out
}

/// Просьба включить музыку (её Алиса включает из Яндекс Музыки), а не таймер или громкость.
pub fn alice_music_request(bare: &str) -> bool {
    MUSIC_PLAY.is_match(bare) && MUSIC_WORDS.is_match(bare) && !NOT_MUSIC.is_match(bare)
}

/// Запуск музыки и управление плеером должны учитывать один и тот же выбор источника.
pub(crate) fn music_intent(bare: &str) -> bool {
    alice_music_request(bare) || crate::music::command(bare).is_some()
}

/// Просьба из тех, что выполняет только Алиса: вернуть её без имени, чтобы отдать Алисе.
pub fn alice_skill(text: &str) -> Option<String> {
    let bare = strip_lead(&norm_text(text));
    let n = bare.split_whitespace().count();
    if n == 0 || n > 12 {
        return None;
    }
    match classify_schedule(&bare) {
        AliceSchedule::Pending => None,
        AliceSchedule::Ready => Some(bare),
        AliceSchedule::None => (bare == "дальше" || (ALICE_VERBS.is_match(&bare) && ALICE_THINGS.is_match(&bare))).then_some(bare),
    }
}

/// Как alice_skill, но если Яндекс Музыка выключена, музыку Алисе не отдаём: Джарвис включит с YouTube.
pub fn alice_skill_for(text: &str, yandex_music: bool) -> Option<String> {
    alice_skill_for_opts(text, yandex_music, true)
}

/// Как alice_skill_for, но позволяет отключить передачу таймеров/будильников/напоминаний в Алису при `native_timers`.
pub fn alice_skill_for_opts(text: &str, yandex_music: bool, allow_schedule: bool) -> Option<String> {
    if youtube_request(text) || clarification(text).is_some() || crate::music::is_set_current_track_as_alarm(text) {
        return None;
    }
    if !allow_schedule && alice_schedule(text) != AliceSchedule::None {
        return None;
    }
    alice_skill(text).filter(|b| yandex_music || !music_intent(b))
}

/// Короткая команда умного дома без обращения к каталогу устройств — её можно отдать Алисе целиком.
pub fn home_command_local(text: &str) -> Option<String> {
    if youtube_request(text) || clarification(text).is_some() {
        return None;
    }
    let n = norm_text(text);
    let bare = strip_lead(&n);
    if bare.is_empty() || bare.split_whitespace().count() > 9 {
        return None;
    }
    (home_like(&n) || (HOME_VERBS.is_match(&format!("{n} ")) && HOME_WORDS.is_match(&n))).then_some(bare)
}

// ---- имя в расшифровке ----
// Проверочная расшифровка часто слышит «Джарвис» иначе: «Джарис», «Чарлис», «Жарови», «Дарвис».

/// Куски, которые бывают только в самом имени: ищем их в любом месте фразы.
pub(crate) const NAME_SURE: &[&str] = &["арвис", "арвес", "джарв", "жарв", "чарв", "дарв", "ярвис", "джерв", "jarv"];

pub fn edit_distance(a: &str, b: &str) -> usize {
    let (ra, rb): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let mut prev: Vec<usize> = (0..=rb.len()).collect();
    for i in 1..=ra.len() {
        let mut cur = vec![i; rb.len() + 1];
        for j in 1..=rb.len() {
            let cost = usize::from(ra[i - 1] != rb[j - 1]);
            cur[j] = (prev[j] + 1).min(cur[j - 1] + 1).min(prev[j - 1] + cost);
        }
        prev = cur;
    }
    prev[rb.len()]
}

/// Слово похоже на «Джарвис» (для первых слов фразы, где имя и должно стоять).
pub fn name_like(w: &str) -> bool {
    let w = w.to_lowercase().replace('ž', "zh").replace('š', "sh");
    if ["jarvis", "jervis", "zharvis", "charvis", "djarvis", "dzharvis", "zarvis"].contains(&w.as_str()) {
        return true;
    }
    if (w.starts_with("jar") || w.starts_with("djar") || w.starts_with("zhar")) && edit_distance(&w, "jarvis") <= 2 {
        return true;
    }
    if NAME_SURE.iter().any(|s| w.contains(s)) {
        return true;
    }
    if ["джар", "жар", "чарлис", "джер", "жерв"].iter().any(|p| w.starts_with(p)) {
        return true;
    }
    let n = w.chars().count();
    (5..=9).contains(&n) && edit_distance(&w, "джарвис") <= 2
}

/// Номер слова-имени во фразе: точные куски имени — где угодно, похожие слова — только в первых двух.
pub fn name_pos(words: &[&str]) -> Option<usize> {
    words.iter().position(|w| NAME_SURE.iter().any(|s| w.contains(s))).or_else(|| words.iter().take(2).position(|w| name_like(w)))
}

pub fn has_name(text: &str) -> bool {
    let n = norm_text(text);
    name_pos(&n.split_whitespace().collect::<Vec<_>>()).is_some()
}

/// Есть ли имя в расшифровке, пусть и с ошибкой: «насть», «на стя», «Nastya». Спорное считаем именем:
/// ответить телевизору не так обидно, как промолчать хозяину.
pub fn heard_name(text: &str, phrase: &str) -> bool {
    let (text, name) = (norm_text(text), norm_text(phrase));
    let mut words: Vec<&str> = text.split_whitespace().collect();
    if name == norm_text(crate::wake_profiles::DEFAULT_PHRASE) {
        // Прогноз погоды по телевизору — частая причина срабатывания.
        words.retain(|w| !matches!(*w, "жара" | "жары" | "жаре" | "жару" | "жарой")
            && !["жарк", "жарит", "жарю", "жарен"].iter().any(|hot| w.starts_with(hot))
            && (*w == "дарвин" || !w.starts_with("дарвин")));
        let call = after_lead(&words);
        // «Чар вис»: встроенная модель пишет имя и двумя словами.
        let split = call.windows(2).take(2)
            .any(|w| matches!(w[1], "вис" | "вес" | "виз" | "бис" | "vis" | "wis") && name_like(&w.concat()));
        return split || has_name(&words.join(" ")) || has_name(&call.join(" "));
    }
    let parts = name.split_whitespace().count();
    let whole = name.replace(' ', "");
    // Ошибки считаем по самому имени, без «окей»: иначе «новый компьютер» сойдёт за «Окей, компьютер».
    let names: Vec<&str> = name.split_whitespace().collect();
    let bare = after_lead(&names);
    let bare_name = if bare.is_empty() { whole.clone() } else { bare.concat() };
    let slack = match bare_name.chars().count() {
        0..=3 => 0,
        4..=6 => 1,
        7..=9 => 2,
        _ => 3,
    };
    // Имя могли записать другими буквами: «Фрайдей» и «Friday». Тогда сравниваем звучание и согласные.
    let letters = |s: &str| (s.chars().any(|c| ('а'..='я').contains(&c)), s.chars().any(|c| c.is_ascii_alphabetic()));
    let (sounds, bones) = (latin(&whole), consonants(&latin(&whole)));
    let like = |said: &str| {
        if letters(said) == letters(&whole) {
            return edit_distance(said, &whole) <= slack;
        }
        let said = latin(said);
        edit_distance(&said, &sounds) <= slack + 1 || bones.len() > 1 && consonants(&said) == bones
    };
    // «Эй» и «окей» из имени расшифровка часто теряет. Остаток ищем только в начале: «друг» бывает и в разговоре.
    if !bare.is_empty() && bare.len() < parts {
        let call = after_lead(&words);
        let slack = bare_name.chars().count().saturating_sub(4) / 3;
        if call.get(..bare.len()).is_some_and(|said| edit_distance(&said.concat(), &bare_name) <= slack) {
            return true;
        }
    }
    (parts.saturating_sub(1).max(1)..=parts + 1).any(|size| {
        words.windows(size).map(<[&str]>::concat).any(|said| {
            // Разорванное имя («на стя») должно сойтись целиком, иначе именем станет «на сто».
            if size > parts { said == whole || latin(&said) == sounds } else { like(&said) }
        })
    })
}

/// Слова после «эй», «слушай», «окей».
fn after_lead<'a, 'b>(words: &'a [&'b str]) -> &'a [&'b str] {
    let lead = |w: &&str| matches!(*w, "эй" | "ей" | "хей" | "хай" | "слушай" | "послушай" | "ну" | "так" | "а" | "и" | "ой"
        | "привет" | "ок" | "окей" | "hey" | "hi" | "ok" | "okay");
    &words[words.iter().take_while(|w| lead(w)).count()..]
}

fn consonants(sounds: &str) -> String {
    sounds.chars().filter(|c| !"aeiouy".contains(*c)).collect()
}

/// Как слово звучит, латиницей.
fn latin(word: &str) -> String {
    const LETTERS: [&str; 32] = [
        "a", "b", "v", "g", "d", "e", "zh", "z", "i", "y", "k", "l", "m", "n", "o", "p", "r", "s", "t", "u", "f", "h", "ts",
        "ch", "sh", "sh", "", "y", "", "e", "yu", "ya",
    ];
    let word = word.replace("дж", "j").replace("ch", "ч").replace("ph", "f")
        .replace("ce", "se").replace("ci", "si").replace("cy", "sy");
    word.chars().fold(String::new(), |mut out, c| {
        match (c as usize).checked_sub('а' as usize).and_then(|i| LETTERS.get(i)) {
            Some(sound) => out.push_str(sound),
            None => match c {
                'c' | 'q' => out.push('k'),
                'x' => out.push_str("ks"),
                'w' => out.push('v'),
                _ => out.push(c),
            },
        }
        out
    })
}

/// Та же фраза, но имя записано как «джарвис»: быстрые команды знают только правильное написание.
pub fn canon_name(text: &str) -> String {
    let n = norm_text(text);
    let mut words: Vec<&str> = n.split_whitespace().collect();
    if let Some(i) = name_pos(&words) {
        words[i] = "джарвис";
    }
    words.join(" ")
}

/// Детектор уверен, а расшифровка вместо имени услышала другое слово («Сейчас отключи свет»):
/// если остаток фразы — чистая команда или «стоп», считаем, что звали.
pub fn command_for_phrase(text: &str, phrase: &str) -> String {
    let normal = norm_text(text);
    let name = norm_text(phrase);
    if name == norm_text(crate::wake_profiles::DEFAULT_PHRASE) {
        return canon_name(text);
    }
    if name.is_empty() {
        return text.into();
    }
    let lead = ["эй ", "слушай ", "так ", "ну "].iter()
        .find_map(|lead| normal.strip_prefix(lead)).unwrap_or(&normal);
    if lead == name {
        return String::new();
    }
    if let Some(rest) = lead.strip_prefix(&name).and_then(|s| s.strip_prefix(' ')) {
        return rest.into();
    }
    if let Some(rest) = normal.strip_suffix(&name).and_then(|s| s.strip_suffix(' ')) {
        if is_stop(rest) {
            return rest.into();
        }
    }
    text.into()
}
/// Команда из расшифровки встроенной модели, без имени. Имя в слитной фразе она пишет как попало
/// («чарвис», «jarbie», «жар бес»): если за одним-двумя такими словами идёт готовая команда, берём её.
pub fn local_command(text: &str, phrase: &str) -> String {
    let cmd = strip_lead(&norm_text(&command_for_phrase(text, phrase)));
    let ready = |s: &str| home_like(s) || is_stop(s);
    if ready(&cmd) {
        return cmd;
    }
    let mut rest = cmd.as_str();
    for _ in 0..2 {
        let Some((word, tail)) = rest.split_once(' ') else { break };
        if word == "не" { break; }
        if ready(tail) { return tail.to_owned(); }
        rest = tail;
    }
    if cmd == "джарвис" { String::new() } else { cmd }
}

/// При неуверенном срабатывании пропускаем только известные обрывки имени.
/// Само по себе удаление обращения («мама, включи свет») не подтверждает имя.
pub fn misheard_name(text: &str, phrase: &str) -> bool {
    if norm_text(phrase) != norm_text(crate::wake_profiles::DEFAULT_PHRASE) {
        return false;
    }
    let cmd = strip_lead(&norm_text(&command_for_phrase(text, phrase)));
    let ready = local_command(text, phrase);
    let shard = |word: &str| matches!(word, "вис" | "вес" | "виз" | "бис" | "бес" | "без" | "алис" | "з");
    !ready.is_empty() && cmd.strip_suffix(&ready).and_then(|s| s.strip_suffix(' '))
        .is_some_and(|prefix| prefix.split_whitespace().all(shard))
}

pub fn command_after_lost_name(text: &str) -> Option<String> {
    let n = norm_text(text);
    let words: Vec<&str> = n.split_whitespace().collect();
    if words.len() < 2 {
        return None;
    }
    let rest = words[1..].join(" ");
    (home_like(&rest) || is_stop(&rest)).then(|| format!("джарвис {rest}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timer_pause_needs_no_duration() {
        assert_eq!(clarification("поставь таймер на паузу"), None);
        assert_eq!(alice_schedule("таймер на паузу"), AliceSchedule::Ready);
    }

    #[test]
    fn stops_and_alice() {
        assert!(is_stop("Джарвис, стоп!"));
        assert!(is_stop("Сервис, стоп, стоп!"));
        assert!(is_stop_all("стоп"));
        assert!(is_stop("хватит") && !is_stop_all("хватит"));
        // Музыку вместе с разговором останавливают «стоп» и «остановись»; остальные — только с настройкой.
        for text in ["стоп", "Джарвис, остановись", "стоп стоп", "прекрати"] {
            assert!(stop_pauses_music(text, false) && stop_pauses_music(text, true), "{text}");
        }
        for text in ["хватит", "заткнись", "Джарвис, замолчи", "тихо", "отбой"] {
            assert!(!stop_pauses_music(text, false) && stop_pauses_music(text, true), "{text}");
        }
        for text in ["пока", "спасибо, пока", "закончи разговор", "на этом всё", "не останавливайся", "стоп?", "включи свет"] {
            assert!(!stop_pauses_music(text, true), "{text}");
        }
        for text in ["останови музыку", "Джарвис, поставь на паузу", "выключи музыку пожалуйста", "пауза"] {
            assert!(only_music_stop(text), "{text}");
        }
        for text in ["останови музыку и расскажи анекдот про кота", "какая погода", ""] {
            assert!(!only_music_stop(text), "{text}");
        }
        assert!(is_stop("закрой чат"));
        assert!(is_stop("Выключи меня."));
        assert!(!is_stop("Выключи меня из списка."));
        assert!(is_stop(&command_for_phrase("Jarvis, stop!", "Джарвис")));
        assert!(is_stop(&command_for_phrase("ГЛаДОС, заткнись уже", "ГЛаДОС")));
        assert!(is_stop("Джарвис, пожалуйста, замолчи"));
        assert!(is_stop("Алиса, замолчи"));
        assert!(is_stop("замолчи, Алиса"));
        assert!(is_stop("Алиса, хватит"));
        assert!(!is_stop("стоп музыку"));
        assert!(!is_stop("не замолчи, продолжай"));
        assert!(!is_stop("стоп-кран это что"));
        assert_eq!(alice_skill("Джарвис, поставь таймер на 5 минут").as_deref(), Some("поставь таймер на 5 минут"));
        assert_eq!(alice_skill_for("включи музыку", false), None);
        assert!(alice_skill_for("включи музыку", true).is_some());
        assert_eq!(alice_skill_for_opts("напомни через 5 минут подключиться к дейлику", true, false), None);
        assert!(alice_skill_for_opts("напомни через 5 минут подключиться к дейлику", true, true).is_some());
        assert!(alice_skill("расскажи анекдот").is_none());
        assert_eq!(home_command_local("Джарвис, выключи свет на кухне").as_deref(), Some("выключи свет на кухне"));
        assert!(home_command_local("сделай лампу синей").is_some());
    }

    #[test]
    fn alice_only_gets_the_complete_relative_time() {
        for partial in [
            "Джарвис, разбуди меня через", "разбуди меня через пять",
            "поставь таймер на 5", "напомни через два", "будильник на",
        ] {
            assert_eq!(alice_schedule(partial), AliceSchedule::Pending, "{partial}");
            assert!(!unfinished("стоп") && !unfinished("включи кто там на саундклауд"));
            assert!(unfinished("Джарвис, включи кто") && unfinished("включи моё") && unfinished("перемотай"));
            assert!(unfinished("включи русский рэп на"));
            assert!(alice_skill(partial).is_none(), "{partial}");
        }
        for complete in [
            "разбуди меня через 5 минут", "разбуди меня через полчаса",
            "напомни через пять минут проверить духовку", "поставь таймер на 5 минут",
            "будильник на семь утра", "отмени будильник",
        ] {
            assert_eq!(alice_skill(complete).as_deref(), Some(complete));
        }
    }

    #[test]
    fn incomplete_commands_and_explicit_youtube_do_not_go_to_alice() {
        assert!(clarification("Джарвис, включи на").is_some());
        for text in ["Включи на ютубе трек", "включи трек с YouTube", "поставь на ютубе видео"] {
            assert_eq!(clarification(text), Some(YOUTUBE_QUESTION), "{text}");
            assert!(home_command_local(text).is_none(), "{text}");
            assert!(alice_skill_for(text, true).is_none(), "{text}");
        }
        for text in ["включи на ютубе трек Кукушка", "поставь Queen с YouTube", "включи на ютубе что-нибудь", "проиграй частушки на ютубе"] {
            assert!(youtube_request(text), "{text}");
            assert!(clarification(text).is_none(), "{text}");
            assert!(home_command_local(text).is_none(), "{text}");
            assert!(alice_skill_for(text, true).is_none(), "{text}");
        }
        assert!(home_command_local("включи на кухне свет").is_some());
        assert!(alice_skill_for("включи музыку", true).is_some());
        for text in ["Включи плейлист", "Джарвис, поставь мой плейлист"] {
            assert_eq!(clarification(text), Some(PLAYLIST_QUESTION), "{text}");
            assert!(alice_skill_for(text, true).is_none(), "{text}");
            assert!(home_command_local(text).is_none(), "{text}");
        }
        assert!(clarification("Включи плейлист Макробер музыка").is_none());
    }

    #[test]
    fn custom_phrase_is_stripped_only_at_command_boundary() {
        assert_eq!(command_for_phrase("Эй, Привет Орион, выключи свет", "Привет Орион"), "выключи свет");
        assert_eq!(command_for_phrase("Расскажи про Орион", "Орион"), "Расскажи про Орион");
        assert_eq!(command_for_phrase("Стоп, Орион", "Орион"), "стоп");
        assert_eq!(command_for_phrase("Ориончики с Марса", "Орион"), "Ориончики с Марса");
        assert_eq!(command_for_phrase("Чарлис, выключи свет", "Джарвис"), "джарвис выключи свет");
    }

    #[test]
    fn unrelated_address_is_not_a_wake_word_for_a_local_command() {
        for phrase in ["Джарвис", "Пятница"] {
            for text in ["мама, включи свет", "папа без включи свет", "сейчас выключи лампу", "папа стоп"] {
                assert!(!heard_name(text, phrase) && !misheard_name(text, phrase), "{phrase}: {text}");
            }
        }
        assert!(!misheard_name("вис включи свет", "Пятница"));
        assert!(heard_name("пятниц включи свет", "Пятница"));
    }

    /// Записано на Миди: так встроенная модель пишет имя в слитной фразе «Джарвис, выключи лампу».
    #[test]
    fn local_command_survives_a_misheard_name() {
        for name in ["джарвис", "Джарвис,", "жарвис", "чарвис", "jarbie", "jarwis", "jarwiz", "жармикс", "вис", "алис", "без", "з", "жар бес"] {
            assert_eq!(local_command(&format!("{name} выключи лампу"), "Джарвис"), "выключи лампу", "{name}");
            assert_eq!(local_command(&format!("{name} включи свет"), "Джарвис"), "включи свет", "{name}");
            let text = format!("{name} включи свет");
            assert!(misheard_name(&text, "Джарвис") || heard_name(&text, "Джарвис"), "{name}");
        }
        for text in ["включи свет", "не включи свет", "какая сегодня погода", "в эфире новости", "джарвис", ""] {
            assert!(!misheard_name(text, "Джарвис"), "{text}");
        }
        for (text, wake, want) in [
            ("включи свет", "Джарвис", "включи свет"),
            ("джарвис стоп", "Джарвис", "стоп"),
            ("пятница выключи свет", "Пятница", "выключи свет"),
            ("пятниц выключи свет", "Пятница", "выключи свет"),
            ("джарвис", "Джарвис", ""),
            // лишнее слово выбрасываем только перед готовой командой и никогда не теряем «не»
            ("какая сегодня погода", "Джарвис", "какая сегодня погода"),
            ("не включи свет", "Джарвис", "не включи свет"),
            ("джарвис не включи свет", "Джарвис", "не включи свет"),
            ("жарбез не выключи лампу", "Джарвис", "не выключи лампу"),
            ("бес не выключи лампу", "Джарвис", "бес не выключи лампу"),
        ] {
            assert_eq!(local_command(text, wake), want, "{text}");
        }
    }

    #[test]
    fn names() {
        assert!(has_name("Чарлис, выключи лампу"));
        assert_eq!(canon_name("Чарлис, выключи лампу"), "джарвис выключи лампу");
        assert!(!has_name("на улице сегодня жарко"));
        assert_eq!(command_after_lost_name("Сейчас отключи свет").as_deref(), Some("джарвис отключи свет"));
        assert_eq!(earcon(true).len(), 1120 + 1440 + 640 + 1600);
    }

    #[test]
    fn detects_user_stop_intent_and_blocks_non_stop_or_negated() {
        for phrase in [
            "Старайся молчать.", "Джарвис, молчать!",
            "Бля, ебало завали своё.",
            "Закрой свой рот уже",
            "Джарвис, пасть захлопни",
            "Отвали от меня",
            "Хватит болтать",
            "Перестань душнить, замолчи",
            "Всё, спасибо, свободен",
            "Заверши наш разговор",
            "Можешь идти отдыхать",
            "Спокойной ночи, Джарвис",
            "Пошёл нахуй",
            "Shut up already",
        ] {
            assert!(has_user_stop_intent(phrase), "expected stop intent for: {phrase}");
        }

        for negated in [
            "не надо молчать", "хватит молчать",
            "не замолкай",
            "Джарвис, не останавливайся",
            "хватит молчать, ответь",
            "останься и продолжай",
        ] {
            assert!(has_stop_negation(negated), "expected stop negation for: {negated}");
            assert!(!has_user_stop_intent(negated), "must reject negated stop: {negated}");
        }

        for non_stop in [
            "правша",
            "ты тупой",
            "чё за бред ты несёшь",
            "выключи свет в зале",
            "останови пылесос",
            "выключи музыку",
            "почему ты не замолчал, блядь?",
            "как сказать по-английски закрой рот",
            "он сказал мне отвали",
            "не умничай, ответь нормально",
        ] {
            assert!(!has_user_stop_intent(non_stop), "must NOT treat as stop intent: {non_stop}");
        }
    }

    #[test]
    fn stop_handles_misheard_wake_curses_and_repeats() {
        for phrase in [
            "Lisa. Stop. Stop.",
            "Лиса, стоп!",
            "Яндекс, стоп",
            "Блядь, стоп!",
            "Алиса, стоп, стоп, блядь",
            "стоп блядь стоп",
            "да стоп ты уже",
            "стоп хватит",
            "хватит стоп",
            "что, стоп, стоп",
            "вот активировался блядь стоп стоп",
            "остановись уже",
            "Джарис, стоп",
        ] {
            assert!(is_stop(phrase), "expected is_stop=true for: {phrase}");
            assert!(is_stop_all(phrase), "expected is_stop_all=true for: {phrase}");
        }

        for non_stop in [
            "стоп музыку",
            "стоп-кран это что",
            "пит-стоп",
            "нон-стоп",
            "включи песню стоп стоп стоп",
            "поставь трек стоп стоп",
            "не замолкай",
            "не останавливайся",
            "не хватит",
            "не достаточно",
            "почему ты не остановился?",
            "как сказать стоп",
            "он сказал стоп стоп",
            "останови пылесос",
            "выключи музыку",
            "выключи свет в зале",
            "ну ладно давай",
            "Выключи меня из списка.",
        ] {
            assert!(!is_stop(non_stop), "expected is_stop=false for: {non_stop}");
        }
    }

    #[test]
    fn urgent_stop_distinguishes_repeated_and_dialog_only_stops() {
        for phrase in [
            "стоп стоп",
            "Lisa. Stop. Stop.",
            "Алиса, стоп, стоп",
            "стоп хватит",
            "замолчи",
            "заткнись",
            "завали ебало",
            "остановись",
            "отбой",
            "хватит говорить",
            "закрой чат",
        ] {
            assert!(is_urgent_stop(phrase), "expected is_urgent_stop=true for: {phrase}");
        }

        for phrase in [
            "стоп",
            "Алиса, стоп",
            "хватит",
            "тихо",
            "стоп музыку",
            "не замолкай",
        ] {
            assert!(!is_urgent_stop(phrase), "expected is_urgent_stop=false for: {phrase}");
        }
    }

    #[test]
    fn user_stop_intent_accepts_stop_words_and_blocks_compounds() {
        for phrase in [
            "Lisa. Stop. Stop.",
            "да стоп ты уже",
            "случайно позвал, стоп",
            "ой я случайно, стоп пожалуйста",
            "Яндекс, стоп",
            "остановись уже",
            "прекрати уже",
            "отбой",
            "да хватит уже",
            "что, стоп, стоп",
        ] {
            assert!(has_user_stop_intent(phrase), "expected stop intent=true for: {phrase}");
        }

        for non_stop in [
            "стоп-кран",
            "пит-стоп",
            "нон-стоп",
            "стоп-сигнал",
            "стоп-слово",
            "стоп-кадр",
            "стоп музыку",
            "поставь песню стоп",
            "как сказать стоп",
            "он сказал стоп",
            "почему ты не остановился?",
            "не останавливайся",
            "останови пылесос",
            "ну ладно давай",
            "правша",
            "ты тупой",
        ] {
            assert!(!has_user_stop_intent(non_stop), "expected stop intent=false for: {non_stop}");
        }
    }
}

/// The bundled weather plugin matches word order literally. Preserve an
/// explicit place, date or follow-up ("а там?") for the normal parser.
pub fn home_weather(text: &str) -> Option<&'static str> {
    let n = strip_lead(&norm_text(text));
    let n = n.trim_start_matches("скажи ").trim_end_matches(" пожалуйста");
    match n {
        "погода" | "какая погода" | "какая сейчас погода" | "какая погода сейчас" |
        "погода сейчас" | "сейчас какая погода" | "что сейчас с погодой" |
        "какая погода на улице" | "какая сейчас погода на улице" | "погода на улице" |
        "какая погода у нас" | "какая у нас погода" | "какая погода в моем городе" => Some("погода сейчас"),
        "погода сегодня" | "какая сегодня погода" | "какая погода сегодня" => Some("погода сегодня"),
        "погода завтра" | "какая завтра погода" | "какая погода завтра" | "какая завтра будет погода" => Some("погода завтра"),
        "погода послезавтра" | "какая послезавтра погода" | "какая погода послезавтра" => Some("погода послезавтра"),
        _ => None,
    }
}

pub fn no_schedule_action(text: &str) -> bool {
    let n = norm_text(text);
    let words: Vec<&str> = n.split_whitespace().collect();
    // «Не надо мне будильник ставить» (#598). «Мне больше не нужен будильник» — просьба убрать его, она не сюда.
    let unwanted = words.windows(2).enumerate().any(|(i, w)| matches!(w, ["не", "надо" | "нужно"]) && {
        let next = &words[i + 2..words.len().min(i + 6)];
        next.iter().any(|w| w.starts_with("таймер") || w.starts_with("будильник") || w.starts_with("напоминан"))
            && next.iter().any(|w| matches!(*w, "ставить" | "заводить" | "создавать" | "устанавливать" | "включать"))
    });
    unwanted || (n.contains("таймер") || n.contains("будильник") || n.contains("напомин"))
        && ["не ставь", "не поставь", "не устанавливай", "не заводи", "не запускай",
            "не отменяй", "не выключай", "не удаляй", "не трогай", "не нужно ставить",
            "не надо ставить", "не надо отменять", "не создавай", "не включай"]
            .iter().any(|phrase| format!(" {n} ").contains(&format!(" {phrase} ")))
}

re!(RESET_THEME, concat!(r"^(?:пожалуйста )?(?:сбрось (?:тему|оформление)|(?:верни|поставь|включи) ",
    r"(?:(?:обычную|стандартную) тему|(?:обычное|стандартное) оформление))(?: панели)?(?: пожалуйста)?$"));

/// «Сбрось тему»: вернуть панели стандартный вид. Только целая фраза: тему разговора это не трогает.
pub fn resets_theme(text: &str) -> bool {
    RESET_THEME.is_match(&norm_text(text))
}

/// Есть ли во фразе одно из слов без «не» перед ним.
fn asks_any(text: &str, verbs: &[&str]) -> bool {
    let n = norm_text(text);
    let words: Vec<&str> = n.split_whitespace().collect();
    words.iter().enumerate().any(|(i, w)| verbs.contains(w) && (i == 0 || words[i - 1] != "не"))
}

/// Расписание просят не трогать. В «не ставь таймер, поставь будильник на 7» есть и просьба о нём.
pub fn keeps_schedule(text: &str) -> bool {
    no_schedule_action(text) && !asks_any(text, &["поставь", "заведи", "установи", "создай", "запусти", "разбуди",
        "напомни", "засеки", "отмени", "удали", "убери", "сбрось", "перенеси", "продли"])
}

/// Просят только этого. В «не надо ставить будильник, включи музыку» есть и другая просьба: решает модель.
pub fn only_no_schedule_action(text: &str) -> bool {
    keeps_schedule(text) && !asks_any(text, &["включи", "выключи", "сделай", "найди", "расскажи", "открой", "закрой", "покажи"])
}

pub fn wake_confusion(text: &str) -> bool {
    let n = norm_text(text);
    matches!(n.split_whitespace().next(), Some("жара" | "жарюсь" | "жарится" | "жарю"))
        && !n.split_whitespace().any(|w| matches!(w, "джарвис" | "jarvis"))
}

re!(RESTART_SELF, concat!(r"^(?:пожалуйста )?(?:перезапустись|перезагрузись|(?:перезапусти|перезагрузи) (?:себя|джарвиса?))",
    r"(?: пожалуйста)?$"));

/// «Перезагрузись» (#607): перезапустить самого Джарвиса. Только целая фраза: колонку, роутер и лампу это не трогает.
pub fn restarts_self(text: &str) -> bool {
    RESTART_SELF.is_match(&norm_text(text))
}

#[test]
fn only_jarvis_himself_is_restarted_by_voice() {
    for text in ["Перезагрузись", "перезапустись, пожалуйста", "Перезагрузи себя", "перезапусти Джарвиса"] {
        assert!(restarts_self(text), "{text}");
    }
    for text in ["перезагрузи роутер", "перезагрузи колонку", "перезапусти таймер", "он сказал перезагрузись", "как перезагрузить Джарвиса", "перезапусти песню"] {
        assert!(!restarts_self(text), "{text}");
    }
}

#[test]
fn theme_is_reset_only_by_a_whole_phrase() {
    for text in ["Сбрось тему", "сбрось тему панели, пожалуйста", "Верни обычную тему", "поставь стандартное оформление панели"] {
        assert!(resets_theme(text), "{text}");
    }
    for text in ["сбрось тему разговора", "смени тему", "верни тему", "включи тему из «Игры престолов»", "сбрось таймер"] {
        assert!(!resets_theme(text), "{text}");
    }
}

#[test]
fn misspelled_name_is_still_the_name() {
    for (text, phrase) in [
        ("Настя, включи свет", "Настя"), ("Насть, а сколько времени?", "Настя"), ("На стя, включи свет", "Настя"),
        ("Включи свет, Настя", "Настя"), ("Nastya, turn on the light", "Настя"), ("Alexa, привет", "Алекса"),
        ("Joy, погода", "Джой"), ("Фрайдей, включи свет", "Friday"), ("Чарлис, включи свет", "Джарвис"),
        ("Jarvis, turn on the light", "Джарвис"), ("Дарвис.", "Джарвис"), ("Эй, друг, привет", "Эй друг"),
        ("Окей, компьютор, привет", "Окей компьютер"), ("Пятницу позови", "Пятница"),
        ("OK, компьютер, включи свет", "Окей компьютер"), ("Hey, друг", "Эй друг"), ("Фридей, погода", "Friday"),
        ("Кортана, привет", "Cortana"), ("Cortana", "Кортана"), ("Макс, свет", "Max"), ("Чаппи, привет", "Chappie"),
        ("Вейдер, выключи", "Vader"), ("Майк, включи свет", "Mike"), ("Джо, привет", "Joe"), ("Элис, погода", "Alice"),
        ("Жарови, включи свет", "Джарвис"), ("Джарвис, жарко сегодня?", "Джарвис"),
        ("Чар вис, включи свет", "Джарвис"), ("Ну так, Джарис, включи свет", "Джарвис"), ("Дарвин, включи свет", "Джарвис"),
        ("Компьютер, включи свет", "Окей компьютер"), ("Друг, включи свет", "Эй друг"), ("Ну, друг, привет", "Эй друг"),
    ] {
        assert!(heard_name(text, phrase), "{text} / {phrase}");
    }
    for (text, phrase) in [
        ("Часть вторая, на стене висит портрет", "Настя"), ("Он пришёл домой в восемь вечера", "Настя"),
        ("Настоящий детектив", "Настя"), ("Наступило утро", "Настя"), ("The next morning", "Настя"),
        ("Добрый вечер, в эфире новости", "Джарвис"), ("Сервис закрыт", "Алекса"), ("Он ушёл домой", "Friday"),
        ("Старый друг лучше новых двух", "Эй друг"), ("", "Настя"), ("...", "Настя"), ("", ""),
        ("Это на сто процентов правда", "Настя"), ("Нас ты не обманешь", "Настя"), ("Алексей пришёл домой", "Алекса"),
        ("Он придёт завтра", "Friday"), ("Приди домой", "Friday"), ("Фредди любит фрукты", "Friday"),
        ("Мама мыла раму", "Max"), ("Да", "Я"), ("Жара в Москве продлится до выходных", "Джарвис"),
        ("Сегодня жарко", "Джарвис"), ("Теория Дарвина", "Джарвис"), ("Удар в штангу", "Джарвис"),
        ("Дар вашей семье", "Джарвис"), ("Вдруг пошёл дождь", "Эй друг"), ("Купили новый компьютер", "Окей компьютер"),
    ] {
        assert!(!heard_name(text, phrase), "{text} / {phrase}");
    }
}

#[test]
fn context_does_not_change_home_or_timer_intent() {
    assert_eq!(home_weather("Джарвис, какая сейчас погода?"), Some("погода сейчас"));
    assert_eq!(home_weather("какая погода в Казани?"), None);
    assert_eq!(home_weather("какая сегодня погода"), Some("погода сегодня"));
    assert!(no_schedule_action("Джарвис, не ставь таймер на пять минут"));
    assert!(!no_schedule_action("Отмени таймер на пять минут"));
    assert!(no_schedule_action("не надо мне будильник ставить") && only_no_schedule_action("не надо мне будильник ставить"));
    assert!(only_no_schedule_action("Джарвис, не ставь таймер на пять минут") && only_no_schedule_action("не поставь случайно таймер, не включай будильник"));
    let both = "не надо будильник ставить, включи музыку";
    assert!(keeps_schedule(both) && !only_no_schedule_action(both), "музыку просили, а расписание не трогаем");
    for text in ["не ставь таймер, поставь будильник на 7", "не надо ставить будильник, разбуди меня в 8", "не ставь новый таймер, удали старый"] {
        assert!(!keeps_schedule(text) && !only_no_schedule_action(text), "{text}");
    }
    for text in ["мне больше не нужен будильник", "не нужен будильник на завтра", "не нужно напоминание о встрече, удали его"] {
        assert!(!no_schedule_action(text), "просят убрать: {text}");
    }
    assert!(wake_confusion("Жарюсь на солнце. Жара сегодня сильная."));
    assert!(!wake_confusion("Джарвис, жара сегодня сильная?"));
}
