//! Исключения из рекомендаций. Сервис с поддержкой команд хранит их сам,
//! в частности отдельно для каждого аккаунта. Для остальных есть список на колонке.
use super::*;

const FILE: &str = "music-blocklist.json";

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Item {
    id: String,
    source: String,
    name: String,
    title: String,
    author: String,
}

impl Item {
    fn label(&self) -> &str {
        if self.name.is_empty() {
            &self.title
        } else {
            &self.name
        }
    }

    fn matches(&self, source: &str, id: &str, label: &str) -> bool {
        self.source == source
            && if !self.id.is_empty() && !id.is_empty() {
                self.id == id
            } else {
                !label.is_empty() && fastcmd::norm_text(self.label()) == fastcmd::norm_text(label)
            }
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct List {
    artists: Vec<Item>,
    tracks: Vec<Item>,
}

fn author(cur: &Value) -> &str {
    cur.as_object()
        .map_or("", |o| str_field(o, &["Author", "author"]))
}

fn artists(cur: &Value) -> Vec<(String, String)> {
    let mut result = Vec::new();
    if let Some(items) = cur
        .get("Artists")
        .or_else(|| cur.get("artists"))
        .and_then(Value::as_array)
    {
        for a in items {
            let name = a
                .as_object()
                .map_or("", |o| str_field(o, &["Name", "name"]));
            if !name.is_empty() {
                result.push((track_id(a), name.to_owned()));
            }
        }
    }
    if result.is_empty() && !author(cur).is_empty() {
        result.push((String::new(), author(cur).to_owned()));
    }
    result
}

impl List {
    fn excludes(&self, source: &str, cur: &Value) -> bool {
        let id = track_id(cur);
        let title = track_title(cur);
        self.tracks.iter().any(|t| {
            t.matches(source, &id, &title)
                && (!t.id.is_empty() || t.author.is_empty() || t.author == author(cur))
        }) || artists(cur)
            .iter()
            .any(|(id, name)| self.artists.iter().any(|a| a.matches(source, id, name)))
    }

    fn change(&mut self, kind: &str, add: bool, item: Item) -> Result<(), String> {
        let entries = if kind == "artist" {
            &mut self.artists
        } else {
            &mut self.tracks
        };
        let mut matches = entries
            .iter()
            .enumerate()
            .filter(|(_, other)| other.matches(&item.source, &item.id, item.label()));
        let index = matches.next().map(|(i, _)| i);
        if matches.next().is_some() {
            return Err("Нашёл несколько совпадений. Выберите нужное в плеере.".into());
        }
        match (index, add) {
            (Some(i), false) => {
                entries.remove(i);
            }
            (None, false) => return Err("Такого исключения нет в списке.".into()),
            (None, true) => {
                if entries.len() >= 500 {
                    return Err("Список исключений заполнен.".into());
                }
                entries.insert(0, item);
            }
            _ => {}
        }
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct Exclusions {
    list: Option<List>,
    explicit: Option<(String, String)>,
    checked: Option<(String, String)>,
    recent_skips: Vec<Instant>,
}

impl Exclusions {
    fn load(&mut self, dir: &Path) -> Result<&List, String> {
        if self.list.is_none() {
            self.list = Some(match std::fs::read(dir.join(FILE)) {
                Ok(data) => {
                    serde_json::from_slice(&data).map_err(|_| "Повреждён список исключений.")?
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => List::default(),
                Err(_) => return Err("Не удалось прочитать список исключений.".into()),
            });
        }
        Ok(self.list.as_ref().unwrap())
    }

    fn update(
        &mut self,
        dir: &Path,
        kind: &str,
        add: bool,
        items: Vec<Item>,
    ) -> Result<(), String> {
        let mut list = self.load(dir)?.clone();
        for item in items {
            list.change(kind, add, item)?;
        }
        let bytes = serde_json::to_vec(&list).map_err(|e| e.to_string())?;
        crate::settings::write_atomic(&dir.join(FILE), &bytes, 0o600)
            .map_err(|_| "Не удалось сохранить исключения на колонке.")?;
        self.list = Some(list);
        self.checked = None;
        self.explicit = None;
        Ok(())
    }

    pub(super) fn note_play(&mut self, source: &str, op: &str, args: &Value, id: String) {
        let query = args["query"].as_str().unwrap_or("").trim();
        let direct = matches!(op, "play_id" | "queue_play")
            || (op == "play"
                && !query.is_empty()
                && !wave_query(query)
                && !plain_music_query(query));
        self.explicit =
            (direct && args["autoplay"] != true && !id.is_empty()).then(|| (source.to_owned(), id));
        self.checked = None;
    }

    pub(super) fn stopped(&mut self) {
        self.checked = None;
        self.explicit = None;
    }

    fn skip(&mut self, source: &str, cur: &Value) -> Option<String> {
        let list = self.list.as_ref()?;
        if list.artists.is_empty() && list.tracks.is_empty() {
            return None;
        }
        let id = track_id(cur);
        if id.is_empty()
            || self
                .checked
                .as_ref()
                .is_some_and(|(s, t)| s == source && t == &id)
        {
            return None;
        }
        let key = (source.to_owned(), id.clone());
        self.checked = Some(key.clone());
        if self.explicit.take() == Some(key) || !list.excludes(source, cur) {
            return None;
        }
        self.recent_skips
            .retain(|at| at.elapsed() < Duration::from_secs(15));
        if self.recent_skips.len() >= 5 {
            return None;
        }
        self.recent_skips.push(Instant::now());
        Some(id)
    }
}

impl Music {
    pub(super) fn load_exclusions(&self, dir: &Path) {
        let _ = self.exclusions.lock().unwrap().load(dir);
    }

    pub(super) fn add_exclusions(&self, snap: &mut Value) {
        let extra = self
            .exclusions
            .lock()
            .unwrap()
            .list
            .clone()
            .unwrap_or_default();
        let Some(obj) = snap.as_object_mut() else {
            return;
        };
        let blocked = obj.entry("blocked").or_insert_with(|| json!({}));
        if let Some(blocked) = blocked.as_object_mut() {
            for (field, items) in [("artists", extra.artists), ("tracks", extra.tracks)] {
                let rows = blocked.entry(field).or_insert_with(|| json!([]));
                if let Some(rows) = rows.as_array_mut() {
                    rows.extend(items.into_iter().map(|item| json!(item)));
                }
            }
        }
    }

    pub(super) fn skip_target(&self, source: &str) -> Option<String> {
        let st = self.state.lock().unwrap();
        if !st.playing {
            return None;
        }
        self.exclusions.lock().unwrap().skip(source, &st.cur)
    }

    pub async fn recommendation(
        &self,
        host: &Host,
        source: Option<&str>,
        op: &str,
        args: Value,
    ) -> Result<String, String> {
        check_prompt_access(source)?;
        let add = op == "dont_recommend";
        let kind = match args["kind"].as_str() {
            Some(k @ ("artist" | "track")) => k,
            _ => return Err("Выберите трек или исполнителя.".into()),
        };
        let name = args["name"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| args["title"].as_str())
            .unwrap_or("")
            .trim();
        let id = args["id"].as_str().unwrap_or("").trim();
        if name.chars().count() > 256 || id.len() > 512 {
            return Err("Слишком длинное название или идентификатор.".into());
        }
        let current = name.is_empty() && id.is_empty();
        if source == Some("alice") || (source.is_none() && self.use_alice() && current) {
            if !self.use_alice() || !add || !name.is_empty() {
                return Err(
                    "Для Алисы можно исключить только текущий трек или исполнителя.".into(),
                );
            }
            let snap = self.alice.lock().unwrap().snapshot();
            if !id.is_empty() && id != track_id(&snap["track"]) {
                return Err("Трек уже сменился.".into());
            }
            self.alice_control(op, &json!({"kind":kind})).await?;
            return Ok("Передал просьбу Алисе.".into());
        }
        let target = self.resolve_provider(host, source)?;
        check_prompt_access(Some(&target.id))?;
        let st = self.state();
        let active = self.active_provider_id().as_deref() == Some(&target.id) && st.active;
        let cur_id = track_id(&st.cur);
        if current && !active {
            return Err("Сейчас ничего не играет. Укажите название.".into());
        }
        if add && !id.is_empty() && (!active || id != cur_id) {
            return Err("Трек уже сменился.".into());
        }
        let by_name = !name.is_empty() && id.is_empty();
        let cur_artists = artists(&st.cur);
        let title = track_title(&st.cur);
        let same = active
            && (!by_name
                || if kind == "artist" {
                    cur_artists
                        .iter()
                        .any(|(_, n)| fastcmd::norm_text(n) == fastcmd::norm_text(name))
                } else {
                    fastcmd::norm_text(&title) == fastcmd::norm_text(name)
                });
        let mut rpc = json!({"kind":kind, "skip":add && same && st.playing});
        if let Some(account) = args["account"].as_str().filter(|s| !s.is_empty()) {
            rpc["account"] = json!(account);
        }
        let items = if by_name || (!add && !current) {
            rpc["id"] = json!(id);
            rpc["name"] = json!(name);
            vec![Item {
                id: id.into(),
                source: target.id.clone(),
                name: if kind == "artist" {
                    name.into()
                } else {
                    String::new()
                },
                title: if kind == "track" {
                    name.into()
                } else {
                    String::new()
                },
                ..Item::default()
            }]
        } else if kind == "artist" {
            if cur_artists.is_empty() {
                return Err("У этого трека не указан исполнитель.".into());
            }
            if !add && cur_artists.len() != 1 {
                return Err("Укажите имя исполнителя.".into());
            }
            if add {
                rpc["id"] = json!(cur_id);
                rpc["artists"] = json!(
                    cur_artists
                        .iter()
                        .map(|(id, n)| json!({"ID":id,"Name":n}))
                        .collect::<Vec<_>>()
                );
            } else {
                rpc["id"] = json!(cur_artists[0].0);
                rpc["name"] = json!(cur_artists[0].1);
            }
            cur_artists
                .into_iter()
                .map(|(id, name)| Item {
                    id,
                    name,
                    source: target.id.clone(),
                    ..Item::default()
                })
                .collect()
        } else {
            if title.is_empty() && cur_id.is_empty() {
                return Err("Сейчас ничего не играет.".into());
            }
            rpc["id"] = json!(cur_id);
            rpc["title"] = json!(title);
            rpc["author"] = json!(author(&st.cur));
            vec![Item {
                id: cur_id.clone(),
                source: target.id.clone(),
                title,
                author: author(&st.cur).into(),
                ..Item::default()
            }]
        };
        let label = items.iter().map(Item::label).collect::<Vec<_>>().join(", ");
        let local = self
            .exclusions
            .lock()
            .unwrap()
            .list
            .as_ref()
            .is_some_and(|l| {
                let rows = if kind == "artist" {
                    &l.artists
                } else {
                    &l.tracks
                };
                rows.iter().any(|r| r.source == target.id)
            });
        let result = if !add && local {
            None
        } else {
            match self
                .call_resolved_inner(host, target.clone(), op, rpc, false, add && same)
                .await
            {
                Ok(reply) if reply["ok"] == true || reply["kind"] == kind => Some(reply),
                Ok(_) => return Err("Сервис не подтвердил изменение рекомендаций.".into()),
                Err(e) if is_unsupported_op(&e) && target.id != "yandex-music" => None,
                Err(e) => return Err(e),
            }
        };
        let scope = if result.is_none() {
            let (store, dir) = (self.exclusions.clone(), host.data_dir.clone());
            let artist = kind == "artist";
            tokio::task::spawn_blocking(move || {
                store.lock().unwrap().update(
                    &dir,
                    if artist { "artist" } else { "track" },
                    add,
                    items,
                )
            })
            .await
            .map_err(|e| e.to_string())??;
            if add && same && st.playing {
                // Проверяем трек после записи на диск, чтобы не пропустить соседний.
                if let Some(tid) = self.skip_target(&target.id)
                    && tid == cur_id
                {
                    let _ = self
                        .call_resolved(host, target, "next", Value::Null, false)
                        .await;
                }
            }
            " на этой колонке"
        } else {
            ""
        };
        if add {
            crate::led::transport_event("dislike");
            Ok(format!("Исключил из рекомендаций{scope} «{label}»."))
        } else {
            Ok(format!("Вернул в рекомендации{scope} «{label}»."))
        }
    }
}

fn preserve_name_casing(raw: &str, name_norm: &str) -> String {
    let want: Vec<&str> = name_norm.split_whitespace().collect();
    if want.is_empty() {
        return String::new();
    }
    let tokens: Vec<String> = raw
        .split_whitespace()
        .map(|w| {
            w.trim_matches(|c: char| "«»\"'.,!?;:".contains(c))
                .to_owned()
        })
        .filter(|w| !w.is_empty())
        .collect();
    let norm_tokens: Vec<String> = tokens.iter().map(|w| fastcmd::norm_text(w)).collect();
    if tokens.len() >= want.len() {
        for start in 0..=tokens.len() - want.len() {
            if norm_tokens[start..start + want.len()]
                .iter()
                .zip(&want)
                .all(|(a, b)| a == *b)
            {
                return tokens[start..start + want.len()].join(" ");
            }
        }
    }
    name_norm.to_owned()
}

pub(super) fn parse_dont_recommend_command(
    raw: &str,
    t: &str,
) -> Option<(&'static str, Value, &'static str)> {
    if raw.trim_end().ends_with('?') {
        return None;
    }
    let cleaned = fastcmd::norm_text(t);
    if cleaned.is_empty() {
        return None;
    }
    let (op, mut rest) = if let Some(r) = [
        "верни в рекомендации ",
        "вернуть в рекомендации ",
        "снова рекомендуй ",
        "разреши рекомендовать ",
        "разблокируй ",
        "убери из черного списка ",
        "удали из черного списка ",
    ]
    .iter()
    .find_map(|p| cleaned.strip_prefix(p))
    {
        ("allow_recommend", r)
    } else if let Some(r) = [
        "больше не рекомендуй ",
        "больше не предлагай ",
        "больше не включай ",
        "не рекомендуй больше ",
        "не рекомендуй мне больше ",
        "не рекомендуй мне никогда ",
        "не рекомендуй никогда ",
        "не рекомендуй мне ",
        "не рекомендуй ",
        "не рекомендовать мне ",
        "не рекомендовать ",
        "не предлагай мне больше ",
        "не предлагай мне ",
        "не предлагай ",
        "не включай мне больше ",
        "не включай больше ",
        "не включай мне никогда ",
        "не включай никогда ",
        "убери из рекомендаций ",
        "исключи из рекомендаций ",
        "удали из рекомендаций ",
        "убери из волны ",
        "исключи из волны ",
        "убери ",
        "исключи ",
        "удали ",
        "заблокируй ",
        "не нравится ",
        "мне не нравится ",
    ]
    .iter()
    .find_map(|p| cleaned.strip_prefix(p))
    {
        // «убери / исключи / удали» без «из рекомендаций / из волны» не перехватываем (иначе заденем будильники/списки).
        let is_bare_remove = ["убери ", "исключи ", "удали "]
            .iter()
            .any(|p| cleaned.starts_with(p))
            && !cleaned.contains("из рекомендац")
            && !cleaned.contains("в рекомендац")
            && !cleaned.contains("из волн")
            && !cleaned.contains("в волн");
        if is_bare_remove {
            return None;
        }
        if (cleaned.starts_with("не нравится ") || cleaned.starts_with("мне не нравится "))
            && ![
                "исполнитель",
                "исполнителя",
                "артист",
                "артиста",
                "группа",
                "группу",
                "певец",
                "певца",
                "певица",
                "певицу",
                "музыкант",
                "музыканта",
                "автор",
                "автора",
                "канал",
            ]
            .iter()
            .any(|k| r.contains(k))
        {
            return None;
        }
        ("dont_recommend", r)
    } else {
        return None;
    };

    // Снимаем вводные слова, которые иногда стоят перед существительным («мне», «больше», «никогда», «вообще»).
    loop {
        let trimmed = rest.trim();
        let next = [
            "мне ",
            "нам ",
            "больше ",
            "никогда ",
            "вообще ",
            "пожалуйста ",
        ]
        .iter()
        .find_map(|p| trimmed.strip_prefix(p));
        match next {
            Some(s) => rest = s,
            None => {
                rest = trimmed;
                break;
            }
        }
    }
    // Снимаем хвостовые уточнения («из рекомендаций», «в волне», «пожалуйста», «больше», «вообще»).
    loop {
        let trimmed = rest.trim();
        let next = [
            " из рекомендаций",
            " в рекомендациях",
            " в рекомендации",
            " из моей волны",
            " из волны",
            " в волне",
            " на яндекс музыке",
            " в яндекс музыке",
            " на ютубе",
            " в ютубе",
            " пожалуйста",
            " больше",
            " никогда",
            " вообще",
        ]
        .iter()
        .find_map(|s| trimmed.strip_suffix(s));
        match next {
            Some(s) => rest = s,
            None => {
                rest = trimmed;
                break;
            }
        }
    }
    let words: Vec<&str> = rest.split_whitespace().collect();
    if words.is_empty() {
        return None;
    }
    const DEMO_WORDS: &[&str] = &[
        "этот",
        "эту",
        "этого",
        "эта",
        "это",
        "текущий",
        "текущую",
        "текущего",
        "играющий",
        "играющую",
        "играющего",
        "данный",
        "данную",
        "данного",
        "такой",
        "такую",
        "такого",
    ];
    let mut idx = 0;
    let mut had_demo = false;
    while idx < words.len() && DEMO_WORDS.contains(&words[idx]) {
        had_demo = true;
        idx += 1;
    }
    let noun = *words.get(idx)?;
    let kind = if matches!(
        noun,
        "исполнитель"
            | "исполнителя"
            | "артист"
            | "артиста"
            | "группа"
            | "группу"
            | "певец"
            | "певца"
            | "певица"
            | "певицу"
            | "музыкант"
            | "музыканта"
            | "автор"
            | "автора"
            | "канал"
            | "канала"
    ) {
        "artist"
    } else if matches!(
        noun,
        "трек"
            | "трека"
            | "песня"
            | "песню"
            | "композиция"
            | "композицию"
            | "видео"
            | "ролик"
            | "ролика"
    ) || (had_demo && noun == "музыку")
    {
        "track"
    } else {
        return None;
    };
    let tail: Vec<&str> = words[idx + 1..]
        .iter()
        .copied()
        .filter(|w| *w != "пожалуйста")
        .collect();
    if tail.is_empty() {
        return Some((op, json!({"kind": kind}), ""));
    }
    // Если после указательного слова остался только мусор вроде «сейчас» — считаем текущим треком.
    if had_demo
        && tail.iter().all(|w| {
            matches!(
                *w,
                "сейчас" | "тут" | "здесь" | "который" | "которая" | "играет"
            )
        })
    {
        return Some((op, json!({"kind": kind}), ""));
    }
    let name_norm = tail.join(" ");
    let display_name = preserve_name_casing(raw, &name_norm);
    Some((op, json!({"kind": kind, "name": display_name}), ""))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dont_recommend_voice_commands_parse_track_artist_named_and_undo() {
        assert_eq!(
            command("не рекомендуй мне этот трек").unwrap(),
            ("dont_recommend", json!({"kind": "track"}), "")
        );
        assert_eq!(
            command("Джарвис, не рекомендуй эту песню!").unwrap(),
            ("dont_recommend", json!({"kind": "track"}), "")
        );
        assert_eq!(
            command("больше не включай этот трек").unwrap(),
            ("dont_recommend", json!({"kind": "track"}), "")
        );
        assert_eq!(
            command("убери этот трек из рекомендаций").unwrap(),
            ("dont_recommend", json!({"kind": "track"}), "")
        );
        assert_eq!(
            command("не рекомендуй мне этого исполнителя").unwrap(),
            ("dont_recommend", json!({"kind": "artist"}), "")
        );
        assert_eq!(
            command("не рекомендуй этого артиста").unwrap(),
            ("dont_recommend", json!({"kind": "artist"}), "")
        );
        assert_eq!(
            command("больше не рекомендуй эту группу").unwrap(),
            ("dont_recommend", json!({"kind": "artist"}), "")
        );
        assert_eq!(
            command("не нравится этот исполнитель").unwrap(),
            ("dont_recommend", json!({"kind": "artist"}), "")
        );
        assert_eq!(
            command("не рекомендуй мне этот канал").unwrap(),
            ("dont_recommend", json!({"kind": "artist"}), "")
        );
        assert_eq!(
            command("не рекомендуй мне исполнителя Linkin Park").unwrap(),
            (
                "dont_recommend",
                json!({"kind": "artist", "name": "Linkin Park"}),
                ""
            )
        );
        assert_eq!(
            command("исключи группу Кино из рекомендаций").unwrap(),
            (
                "dont_recommend",
                json!({"kind": "artist", "name": "Кино"}),
                ""
            )
        );
        assert_eq!(
            command("не рекомендуй трек За деньги да").unwrap(),
            (
                "dont_recommend",
                json!({"kind": "track", "name": "За деньги да"}),
                ""
            )
        );
        assert_eq!(
            command("верни в рекомендации исполнителя Кино").unwrap(),
            (
                "allow_recommend",
                json!({"kind": "artist", "name": "Кино"}),
                ""
            )
        );
        assert_eq!(
            command("разблокируй трек За деньги да").unwrap(),
            (
                "allow_recommend",
                json!({"kind": "track", "name": "За деньги да"}),
                ""
            )
        );
        // Негативные проверки: вопросы и не-музыкальные цели не перехватываем.
        assert!(command("не рекомендуй мне этот фильм").is_none());
        assert!(command("не рекомендуй мне это кафе").is_none());
        assert!(command("не рекомендуй мне эту книгу").is_none());
        assert!(command("не включай свет").is_none());
        assert!(command("не включай эту песню?").is_none());
        assert_eq!(command("не нравится этот трек").unwrap().0, "dislike");
    }

    #[test]
    fn local_exclusions_are_persistent_and_scoped_and_allow_manual_play() {
        let dir = std::env::temp_dir().join(format!("jarvis-bl-{}", crate::settings::rand_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        let mut e = Exclusions::default();
        let item = Item {
            id: "111".into(),
            source: "provider".into(),
            name: "Tyler, The Creator".into(),
            ..Item::default()
        };
        e.update(&dir, "artist", true, vec![item.clone()]).unwrap();
        let cur =
            json!({"ID":"1","Title":"Track","Artists":[{"ID":111,"Name":"Tyler, The Creator"}]});
        let mut fresh = Exclusions::default();
        let list = fresh.load(&dir).unwrap();
        assert_eq!(list.artists.len(), 1);
        assert!(list.excludes("provider", &cur));
        assert!(!list.excludes("other", &cur));
        assert!(!list.excludes(
            "provider",
            &json!({"ID":"2","Artists":[{"ID":112,"Name":"Tyler, The Creator"}]})
        ));
        assert!(!list.excludes("provider", &json!({"ID":"2","Author":"Tyler"})));
        fresh.note_play("provider", "play_id", &json!({}), "1".into());
        assert_eq!(fresh.skip("provider", &cur), None);
        assert_eq!(fresh.skip("provider", &cur), None);
        assert_eq!(
            fresh.skip("provider", &json!({"ID":"2","Author":"Tyler, The Creator"})),
            Some("2".into())
        );
        assert_eq!(fresh.skip("provider", &cur), Some("1".into()));
        assert_eq!(fresh.skip("provider", &cur), None);
        fresh.update(&dir, "artist", false, vec![item]).unwrap();
        assert!(Exclusions::default().load(&dir).unwrap().artists.is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(feature = "lua")]
    #[tokio::test]
    async fn recommendation_round_trip_through_music_provider() {
        let dir =
            std::env::temp_dir().join(format!("jarvis-recs-{}", crate::settings::rand_hex(6)));
        let p = dir.join("plugins").join("fixture");
        std::fs::create_dir_all(&p).unwrap();
        std::fs::write(p.join("plugin.json"),r#"{"id":"fixture","name":"fixture","version":"0.1.0","kind":"lua","category":"media","main":"main.lua","provides":["music"]}"#).unwrap();
        std::fs::write(
            p.join("main.lua"),
            r#"
          local blocked = {}
          local track = {ID="42",Title="Fixture",Author="Band",Artists={{ID="73",Name="Band"}}}
          return { music = function(req)
            local a = req.args
            local value = {}
            if req.op == "dont_recommend" then
              assert(a.id=="42" and a.kind=="artist" and a.artists[1].ID=="73")
              blocked = {{id="73",name="Band"}}
              value = {kind="artist"}
            elseif req.op == "allow_recommend" then
              if a.account=="other" then return {error="Аккаунт сменился"} end
              assert(a.name=="Band")
              blocked = {}
              value = {ok=true}
            elseif req.op == "snapshot" then
              value = {track=track,blocked={artists=blocked}}
            end
            return {state={active=true,playing=true,cur=track},value=value}
          end }
        "#,
        )
        .unwrap();
        std::fs::write(dir.join("plugins.json"), r#"{"fixture":{"enabled":true}}"#).unwrap();
        let host = Host::new(dir.clone(), crate::plugins::Hooks::default());
        host.load().await;
        let m = Music::default();
        assert!(
            m.recommendation(&host, None, "dont_recommend", json!({}))
                .await
                .is_err()
        );
        assert!(
            m.recommendation(&host, None, "allow_recommend", json!({"kind":"artist"}))
                .await
                .is_err()
        );
        m.call_provider(&host, "fixture", "play", Value::Null)
            .await
            .unwrap();
        assert!(
            m.recommendation(
                &host,
                None,
                "dont_recommend",
                json!({"kind":"artist","id":"41"})
            )
            .await
            .is_err()
        );
        let reply = m
            .control(&host, "не рекомендуй мне этого исполнителя")
            .await
            .unwrap();
        assert!(reply.contains("Band"), "{reply}");
        assert_eq!(m.snapshot(&host).await["blocked"]["artists"][0]["id"], "73");
        assert!(!dir.join(FILE).exists());
        assert!(
            m.recommendation(
                &host,
                None,
                "allow_recommend",
                json!({"kind":"artist","name":"Band","account":"other"})
            )
            .await
            .is_err()
        );
        assert_eq!(m.snapshot(&host).await["blocked"]["artists"][0]["id"], "73");
        let reply = m
            .control(&host, "верни в рекомендации исполнителя Band")
            .await
            .unwrap();
        assert!(reply.starts_with("Вернул"), "{reply}");
        assert!(m.snapshot(&host).await["blocked"]["artists"][0].is_null());
        host.stop_all().await;
        let _ = std::fs::remove_dir_all(dir);
    }
}
