//! Компактное состояние плеера. Чтение только из памяти, без RPC и истории.
use super::*;
use std::hash::{DefaultHasher, Hash, Hasher};

#[derive(Default)]
pub(super) struct Updates {
    // Охватывает и выбор источника, и установку Remote. Не держим на время RPC.
    pub revision: u64,
    pub command: u64,
    pub seek: u64,
    queue_rev: u64,
    queue_source: String,
    queue_hash: Queue,
}

impl Updates {
    pub fn begin_command(&mut self) -> u64 {
        self.revision += 1;
        self.command += 1;
        self.command
    }

    pub fn queue(&mut self, source: &str, observed: Queue, edited: bool) -> bool {
        if self.queue_source != source || edited {
            self.queue_source = source.to_owned();
            self.queue_hash = Queue::default();
        }
        let changed = edited || self.queue_hash.differs(&observed);
        self.queue_hash.merge(observed);
        if changed {
            self.queue_rev += 1;
        }
        changed
    }
}

// У state и snapshot разная полнота. Не сравниваем длину из state с хешем
// списка из snapshot, иначе клиент зациклится на запросах подробностей.
#[derive(Default)]
pub(super) struct Queue {
    order: Option<u64>,
    count: Option<u64>,
    revision: Option<u64>,
}

impl Queue {
    pub fn read(data: &Value) -> Self {
        let items = data["next"].as_array().or_else(|| data["queue"].as_array());
        let order = items.map(|items| {
            let mut hash = DefaultHasher::new();
            for item in items {
                let id = track_id(item);
                if id.is_empty() {
                    item.as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| track_title(item))
                        .hash(&mut hash);
                } else {
                    id.hash(&mut hash);
                }
            }
            hash.finish()
        });
        Self {
            order,
            count: data["queue"].as_u64(),
            revision: data["queue_rev"].as_u64(),
        }
    }

    fn differs(&self, new: &Self) -> bool {
        [
            (self.order, new.order),
            (self.count, new.count),
            (self.revision, new.revision),
        ]
        .into_iter()
        .any(|(a, b)| a.zip(b).is_some_and(|(a, b)| a != b))
    }

    pub fn merge(&mut self, new: Self) {
        self.order = new.order.or(self.order);
        self.count = new.count.or(self.count);
        self.revision = new.revision.or(self.revision);
    }
}

#[derive(Debug, Serialize, PartialEq)]
pub(crate) struct Track {
    #[serde(rename = "ID")]
    id: String,
    #[serde(rename = "Title")]
    title: String,
    #[serde(rename = "Author")]
    author: String,
}

// Некоторые радиоплееры используют адрес потока вместо идентификатора.
fn label(value: &str) -> String {
    if value.contains("://") || value.starts_with("data:") || value.starts_with("//") {
        return String::new();
    }
    value.chars().take(256).collect()
}

impl Track {
    fn read(value: &Value) -> Option<Self> {
        let obj = value.as_object()?;
        let id = label(&track_id(value));
        let title = label(str_field(obj, &["Title", "title", "Name", "name"]));
        let author = label(str_field(obj, &["Author", "author", "Artist", "artist"]));
        (!id.is_empty() || !title.is_empty() || !author.is_empty()).then_some(Self { id, title, author })
    }
}

#[derive(Debug, Serialize)]
pub(crate) struct State {
    pub source: String,
    pub source_name: String,
    pub track: Option<Track>,
    pub playing: bool,
    pub paused: bool,
    pub loading: bool,
    pub pos: f64,
    pub dur: f64,
    pub queue_rev: u64,
    #[serde(skip)]
    pub seek: u64,
}

impl Music {
    pub(crate) fn remember_provider(&self, id: &str, name: &str) {
        if !name.trim().is_empty() {
            let mut names = self.provider_names.lock().unwrap();
            if names.get(id).is_none_or(|old| old != name) {
                names.insert(id.to_owned(), name.to_owned());
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn panel_subscribers(&self) -> usize {
        self.panel_tx.receiver_count()
    }

    pub(crate) fn panel_changes(&self) -> tokio::sync::watch::Receiver<()> {
        self.panel_tx.subscribe()
    }

    pub(crate) fn panel_changed(&self) {
        self.panel_tx.send_replace(());
    }

    pub(crate) fn panel_state(&self) -> Option<State> {
        let updates = self.updates.lock().unwrap();
        if self.use_alice() {
            let alice = self.alice.lock().unwrap();
            let (id, title, author, pos, dur) = alice.panel_track();
            return Some(State {
                source: "yandex".into(),
                source_name: "Яндекс Музыка".into(),
                track: Some(Track {
                    id: label(id),
                    title: label(title),
                    author: label(&author),
                }),
                playing: alice.playing(),
                paused: !alice.playing(),
                loading: false,
                pos,
                dur,
                queue_rev: updates.queue_rev,
                seek: updates.seek,
            });
        }
        let source = self.active_provider_id()?;
        let state = self.state.lock().unwrap();
        if !state.active && !state.playing && !state.paused && !state.loading {
            return None;
        }
        let dur = state.duration();
        let age = self
            .remote_at
            .lock()
            .unwrap()
            .map_or(0.0, |at| at.elapsed().as_secs_f64());
        let loading = state.loading || (state.active && !state.playing && !state.paused && !state.proposal);
        let pos = state.pos.max(0.0)
            + if state.playing && !loading {
                age.min(PROGRESS_STALE)
            } else {
                0.0
            };
        Some(State {
            source_name: label(&self.resolve_source_name(&source)),
            source: label(&source),
            track: Track::read(&state.cur),
            playing: state.playing,
            paused: state.paused,
            loading,
            pos: if dur > 0.0 { pos.min(dur) } else { pos },
            dur,
            queue_rev: updates.queue_rev,
            seek: updates.seek,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queue_order_survives_partial_updates_and_edits_count_once() {
        let mut updates = Updates::default();
        let state = json!({"queue":2});
        let first = json!({"next":[{"ID":"a"},{"ID":"b"}]});
        let moved = json!({"next":[{"ID":"b"},{"ID":"a"}]});
        for data in [&state, &first, &state, &first] {
            assert!(!updates.queue("demo", Queue::read(data), false));
        }
        assert!(updates.queue("demo", Queue::read(&moved), false));
        assert!(updates.queue("demo", Queue::default(), true));
        assert!(!updates.queue("demo", Queue::read(&first), false));
        assert_eq!(updates.queue_rev, 2);
    }

    #[test]
    fn old_poll_cannot_undo_stream_hint_push_or_stop() {
        let music = Music::default();
        let old = json!({"active":true,"playing":true,"cur":{"ID":"old"}});
        music.event_from("one", "music.state", old.clone());
        let ticket = music.updates.lock().unwrap().revision;
        music.event_from("one", "music.stream_changed", Value::Null);
        music.apply_event("one", "music.state", json!({"active":false}), Some(ticket));
        assert!(music.plugin_playing());
        let ticket = music.updates.lock().unwrap().revision;
        music.event_from("two", "music.state", json!({"playing":true,"cur":{"ID":"new"}}));
        music.apply_event("one", "music.state", old.clone(), Some(ticket));
        assert_eq!(music.panel_state().unwrap().source, "two");
        let ticket = music.updates.lock().unwrap().revision;
        music.event_from("two", "exit", Value::Null);
        music.apply_event("two", "music.state", old, Some(ticket));
        assert!(music.panel_state().is_none());
    }

    #[test]
    fn only_public_track_fields_and_no_stream_ids() {
        let music = Music::default();
        music.event_from(
            "radio",
            "music.state",
            json!({
                "loading":true,
                "cur":{"ID":"https://example.invalid/stream","url":"private","art":"private"}
            }),
        );
        let panel = music.panel_state().unwrap();
        assert!(panel.loading);
        assert!(panel.track.is_none());
        assert_eq!(
            serde_json::to_value(panel).unwrap(),
            json!({
                "source":"radio","source_name":"radio","track":null,"playing":false,
                "paused":false,"loading":true,"pos":0.0,"dur":0.0,"queue_rev":0
            })
        );
    }

    #[cfg(feature = "lua")]
    #[tokio::test]
    async fn stream_signal_wakes_single_reader_and_commands_update_before_snapshot() {
        let root = std::env::temp_dir().join(format!("music-events-{}", crate::settings::rand_hex(6)));
        let dir = root.join("plugins/demo");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(root.join("plugins.json"), r#"{"demo":{"enabled":true}}"#).unwrap();
        std::fs::write(
            dir.join("plugin.json"),
            json!({
                "id":"demo","name":"Demo","version":"0.1.0","kind":"lua",
                "category":"media","main":"main.lua","provides":["music"]
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            dir.join("main.lua"),
            r#"
            local s = {active=true, playing=true, cur={ID="a"}, pos=0}
            return {music=function(req)
                if req.op=="state" then s.cur.ID="b"
                elseif req.op=="seek" then s.pos=req.args.delta
                elseif req.op=="pause" then s.paused=true; s.playing=false
                elseif req.op=="queue_move" then return {}
                elseif req.op=="snapshot" then return {state=s,value={next={{ID="c"},{ID="d"}}}}
                end
                return {state=s}
            end}
        "#,
        )
        .unwrap();
        let host = Host::new(root.clone(), crate::plugins::Hooks::default());
        host.load().await;
        let music = Arc::new(Music::default());
        music.call(&host, "play", Value::Null).await.unwrap();
        let mut reader = std::pin::pin!(music.state_loop(&host));
        assert!(futures_util::poll!(&mut reader).is_pending());
        let mut events = music.panel_changes();
        assert_eq!(track_id(&music.state().cur), "a");
        let start = Instant::now();
        music.event_from("demo", "music.play", Value::Null);
        tokio::select! {
            _ = &mut reader => panic!("state loop stopped"),
            result = tokio::time::timeout(Duration::from_millis(500),events.changed()) => result.unwrap().unwrap(),
        }
        eprintln!("Lua stream hint -> state: {:?}", start.elapsed());
        assert_eq!(track_id(&music.state().cur), "b");
        music
            .transport(&host, "queue_move", json!({"index":0,"to":1}))
            .await
            .unwrap();
        assert_eq!(music.panel_state().unwrap().queue_rev, 1);
        music
            .transport(&host, "seek", json!({"delta":0.5,"abs":true}))
            .await
            .unwrap();
        let panel = music.panel_state().unwrap();
        assert_eq!(panel.seek, 1);
        assert!(panel.pos >= 0.5);
        music.control(&host, "пауза").await.unwrap();
        assert!(music.panel_state().unwrap().paused);

        // Запрос уже в почтовом ящике, но ответ ещё не обработан ядром.
        let mut snapshot = std::pin::pin!(music.call(&host, "snapshot", Value::Null));
        assert!(futures_util::poll!(&mut snapshot).is_pending());
        music.event_from("demo", "music.state", json!({"playing":true,"cur":{"ID":"c"}}));
        snapshot.await.unwrap();
        assert_eq!(track_id(&music.state().cur), "c");
        host.stop_all().await;
        let _ = std::fs::remove_dir_all(root);
    }
}
