const WINDOW_CHARS: usize = 180;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Expression {
    #[default]
    Neutral,
    Joy,
    Surprise,
    Empathy,
    Anger,
}

use Expression::*;

impl Expression {
    pub(crate) fn from_request(text: &str) -> Self {
        let text = normalize(text);
        let words: Vec<_> = words(&text).collect();
        if words
            .iter()
            .any(|word| starts_with(word, &["анекдот", "пошути", "рассмеши"]))
        {
            return Joy;
        }
        if !words
            .iter()
            .any(|word| starts_with(word, &["расскаж", "придума", "истори", "сказк"]))
        {
            return Neutral;
        }
        for (roots, expression) in [
            (&["злую", "злая", "разозл", "гнев", "ярост", "возмут", "бешенств"][..], Anger),
            (
                &[
                    "грустн",
                    "печальн",
                    "трагичн",
                    "мерзк",
                    "отвратительн",
                    "страшн",
                ][..],
                Empathy,
            ),
            (
                &[
                    "смешн",
                    "весел",
                    "забавн",
                    "шуточн",
                    "шутк",
                    "милую",
                    "умилительн",
                    "добрую",
                    "трогательн",
                ][..],
                Joy,
            ),
            (&["удивительн", "неожидан", "поразительн"][..], Surprise),
        ] {
            if words.iter().any(|word| starts_with(word, roots)) {
                return expression;
            }
        }
        Neutral
    }

    fn from_reply(text: &str) -> Self {
        let text = normalize(text);
        for (cues, expression) in [
            (&["как же это бесит", "да как они посмели", "как же я зол", "какая наглость"][..], Anger),
            (
                &[
                    "мне жаль",
                    "как тебе тяжело",
                    "как тяжело",
                    "стало очень жаль",
                ][..],
                Empathy,
            ),
            (&["ничего себе", "вот это да", "не ожидал"][..], Surprise),
            (
                &[
                    "отличная новость",
                    "рад за тебя",
                    "рада за тебя",
                    "здорово!",
                    "ура!",
                    "какая прелесть",
                    "как мило",
                ][..],
                Joy,
            ),
        ] {
            if cues.iter().any(|cue| text.contains(cue)) {
                return expression;
            }
        }
        let (mut joy, mut surprise, mut empathy, mut anger) = (0, 0, 0, 0);
        let mut previous = "";
        for word in words(&text) {
            if previous != "не" {
                if matches!(word, "зол" | "зла")
                    || starts_with(word, &["разозл", "злился", "злилась", "злость", "злюсь", "гнев", "разгне", "ярост", "возмущ", "взбес", "бешенств", "рассвиреп"])
                {
                    anger += 2;
                }
                if starts_with(
                    word,
                    &[
                        "хохот",
                        "расхохот",
                        "смеял",
                        "смеять",
                        "засме",
                        "рассме",
                        "хихик",
                        "обрадова",
                        "радост",
                        "поздрав",
                        "забавн",
                        "умилил",
                        "умилительн",
                        "восхищ",
                    ],
                ) {
                    joy += 2;
                } else if starts_with(word, &["улыб", "весел", "смешн", "шутк"]) {
                    joy += 1;
                }
                if starts_with(
                    word,
                    &[
                        "опеш",
                        "изум",
                        "потряс",
                        "удив",
                        "ошелом",
                        "ошараш",
                        "оцепен",
                    ],
                ) {
                    surprise += 2;
                } else if starts_with(word, &["неожидан"]) {
                    surprise += 1;
                }
                if word == "умер"
                    || starts_with(
                        word,
                        &[
                            "сочувств",
                            "груст",
                            "печал",
                            "плак",
                            "заплак",
                            "слез",
                            "рыда",
                            "скорб",
                            "погиб",
                            "умерл",
                            "умерш",
                            "оплакива",
                            "отвращен",
                            "отвратительн",
                            "мерзк",
                        ],
                    )
                {
                    empathy += 2;
                } else if starts_with(word, &["утрат", "одинок", "тоск", "расстро"])
                {
                    empathy += 1;
                }
            }
            previous = word;
        }
        let mut scores = [(joy, Joy), (surprise, Surprise), (empathy, Empathy), (anger, Anger)];
        scores.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
        if scores[0].0 >= 2 && scores[0].0 > scores[1].0 {
            scores[0].1
        } else {
            Neutral
        }
    }
}

fn normalize(text: &str) -> String {
    text.to_lowercase().replace('ё', "е")
}

fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !c.is_alphabetic())
        .filter(|word| !word.is_empty())
}

fn starts_with(word: &str, roots: &[&str]) -> bool {
    roots.iter().any(|root| word.starts_with(root))
}

#[derive(Default)]
pub(crate) struct ExpressionStream {
    tail: String,
    sentence_is_preamble: Option<bool>,
    content_started: bool,
}

impl ExpressionStream {
    pub(crate) fn observe(&mut self, text: &str, hint: Expression) -> Expression {
        // The last incomplete word may continue in the next transcript delta.
        let mut expression = Neutral;
        for part in text.split_inclusive(['.', '!', '?', '\n']) {
            self.tail.push_str(part);
            if let Some((start, _)) = self.tail.char_indices().rev().nth(WINDOW_CHARS - 1) {
                self.tail.drain(..start);
            }
            let complete_sentence = part.ends_with(['.', '!', '?', '\n']);
            let complete_text = if complete_sentence {
                &self.tail
            } else if let Some((end, separator)) = self
                .tail
                .char_indices()
                .rev()
                .find(|(_, ch)| !ch.is_alphabetic())
            {
                &self.tail[..end + separator.len_utf8()]
            } else {
                ""
            };
            if self.sentence_is_preamble.is_none()
                && (complete_sentence || words(complete_text).take(3).count() == 3)
            {
                let normalized = normalize(complete_text);
                let prefix = normalized.trim_start_matches(|c: char| !c.is_alphabetic());
                self.sentence_is_preamble = Some(
                    [
                        "сейчас поищ",
                        "сейчас подбер",
                        "сейчас расскаж",
                        "сейчас придума",
                        "я сейчас",
                        "я поищу",
                        "я расскажу",
                        "дай подумать",
                        "секунду",
                        "секундочк",
                        "подожди",
                        "вот тебе",
                        "вот история",
                        "хорошо",
                        "конечно",
                        "давай я",
                    ]
                    .iter()
                    .any(|intro| prefix.starts_with(intro)),
                );
            }
            if self.sentence_is_preamble == Some(false) && !complete_text.trim().is_empty() {
                let candidate = Expression::from_reply(complete_text);
                if candidate != Neutral {
                    expression = candidate;
                } else if !self.content_started && expression == Neutral {
                    expression = hint;
                }
                self.content_started = true;
            }
            if complete_sentence {
                self.tail.clear();
                self.sentence_is_preamble = None;
            }
        }
        expression
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anger_appears_in_content_and_skips_negation() {
        let hint = Expression::from_request("Расскажи яростную историю");
        assert_eq!(hint, Anger);
        assert_eq!(Expression::from_reply("Я не злюсь."), Neutral);
        let mut reply = ExpressionStream::default();
        assert_eq!(reply.observe("Сейчас расскажу историю. ", hint), Neutral);
        assert_eq!(reply.observe("Капитан разозлился и ударил кулаком по столу.", hint), Anger);
    }

    #[test]
    fn ordinary_story_requests_set_the_initial_expression() {
        assert_eq!(Expression::from_request("Расскажи смешную историю"), Joy);
        assert_eq!(
            Expression::from_request("Придумай печальную сказку"),
            Empathy
        );
        assert_eq!(Expression::from_request("Расскажи анекдот"), Joy);
        assert_eq!(
            Expression::from_request("Расскажи, как устроен Bluetooth"),
            Neutral
        );
    }

    #[test]
    fn a_story_can_change_expression_without_test_phrases() {
        let mut stream = ExpressionStream::default();
        assert_eq!(
            stream.observe("На лестнице стоял пустой чемодан. ", Neutral),
            Neutral
        );
        assert_eq!(
            stream.observe("У неё на глазах выступили слё", Neutral),
            Neutral
        );
        assert_eq!(stream.observe("зы, и она отвернулась. ", Neutral), Empathy);
        assert_eq!(
            stream.observe("Щенок надел носок на хвост, и все расхохотались.", Neutral),
            Joy
        );
        assert_eq!(stream.observe("Хозяин опешил.", Neutral), Surprise);
    }

    #[test]
    fn long_replies_keep_using_the_recent_text() {
        let mut stream = ExpressionStream::default();
        stream.observe(&"обычные слова ".repeat(120), Neutral);
        assert_eq!(stream.observe("и дети засмеялись.", Neutral), Joy);
        assert!(stream.tail.is_empty());
        assert_eq!(stream.observe("Никто не плакал.", Neutral), Neutral);
        assert_eq!(stream.observe("На улице умеренно тепло.", Neutral), Neutral);
    }

    #[test]
    fn story_tone_waits_until_after_the_intro() {
        let mut stream = ExpressionStream::default();
        assert_eq!(stream.observe("Сейчас пои", Empathy), Neutral);
        assert_eq!(stream.observe("щу что-нибудь грустное. ", Empathy), Neutral);
        assert_eq!(stream.observe("У старика был пёс.", Empathy), Empathy);
        assert_eq!(stream.observe("Какая прелесть!", Empathy), Joy);
        assert_eq!(
            stream.observe("Они почувствовали отвращение.", Empathy),
            Empathy
        );
    }
}
