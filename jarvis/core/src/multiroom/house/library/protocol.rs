//! SyncV2. Согласуем разделы до чтения личных данных. Один блок на плагин:
//! несовместимая версия или повреждённый файл не мешает остальным.
use super::{
    versions::{self, Journal, MAX_FRAME, Rows, Values},
    *,
};
use serde::de::DeserializeOwned;

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Offer {
    core: String,
    legacy: Flags,
    people: bool,
    voices: bool,
    personal: bool,
    #[serde(rename = "plugin_preferences")]
    plugins: BTreeMap<String, String>,
}

fn known(v: &str) -> bool {
    !v.is_empty()
        && v.len() <= 128
        && v.trim() == v
        && v.bytes().any(|b| b.is_ascii_digit())
        && !matches!(
            v.to_ascii_lowercase().as_str(),
            "unknown" | "dev" | "latest"
        )
}

impl Offer {
    fn new(app: &App, local: &Replica) -> Self {
        let s = &local.share;
        let catalog = app.plugins.sync_catalog();
        let mut offer = Self {
            core: crate::version().to_owned(),
            legacy: local.allowed(),
            people: s.people,
            voices: s.people && s.voices,
            personal: s.people
                && s.personal
                && app
                    .engine
                    .tools
                    .memory
                    .as_ref()
                    .is_some_and(|m| m.enabled())
                && app.store.with(|s| !s.memory.off),
            plugins: Default::default(),
        };
        if s.plugins {
            for id in &s.selected {
                offer.plugins.insert(
                    id.clone(),
                    catalog.get(id).map(|p| p.1.clone()).unwrap_or_default(),
                );
            }
        }
        offer
    }

    fn agree(&self, other: &Self, status: &mut Status) -> Vec<Part> {
        let legacy = self.legacy.intersection(other.legacy);
        let mut parts = Vec::new();
        if legacy.facts {
            parts.push(Part::Facts);
        }
        if legacy.characters {
            parts.push(Part::Characters);
        }
        let compatible = known(&self.core) && self.core == other.core;
        let mismatch = "Версии ядра различаются или не определены";
        if self.people {
            if !compatible {
                status.people = mismatch.into();
            } else if !other.people {
                status.people = "Ожидание разрешения на второй колонке".into();
            } else {
                parts.push(Part::People {
                    voices: self.voices && other.voices,
                    personal: self.personal && other.personal,
                });
            }
        }
        for (id, v) in &self.plugins {
            let msg = match other.plugins.get(id) {
                _ if !compatible => mismatch,
                _ if v.is_empty() => "Плагин отсутствует или версия не указана",
                None => "Ожидание выбора на второй колонке",
                Some(t) if t.is_empty() => "На второй колонке нет плагина или не указана версия",
                Some(t) if t != v || !known(v) => "Версии плагина различаются или не определены",
                _ => {
                    parts.push(Part::Plugin(id.clone(), v.clone()));
                    continue;
                }
            };
            status.plugins.insert(id.clone(), msg.into());
        }
        parts
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Part {
    Facts,
    Characters,
    People { voices: bool, personal: bool },
    Plugin(String, String),
}

impl Part {
    fn namespace(&self) -> String {
        match self {
            Self::Facts => "facts".into(),
            Self::Characters => "characters".into(),
            Self::People { .. } => "people".into(),
            Self::Plugin(id, _) => format!("plugin/{id}"),
        }
    }
    fn flags(&self) -> Flags {
        Flags {
            facts: matches!(self, Self::Facts),
            characters: matches!(self, Self::Characters),
        }
    }
    fn includes(&self, k: &str) -> bool {
        if k.is_empty() || k.len() > 512 || k.chars().any(char::is_control) {
            return false;
        }
        match self {
            Self::People { voices, personal } => {
                k.starts_with("person/")
                    || (*voices && k.starts_with("voice/"))
                    || (*personal && k.starts_with("fact/"))
            }
            Self::Plugin(id, _) => k
                .strip_prefix("setting/")
                .is_some_and(|key| crate::plugins::sync::setting_kind(id, key).is_some()),
            Self::Facts => k.len() == 32 && k.bytes().all(|b| b.is_ascii_hexdigit()),
            Self::Characters => {
                k.len() == 9 && k.starts_with('c') && k[1..].bytes().all(|b| b.is_ascii_hexdigit())
            }
        }
    }
    fn allowed(&self, app: &App, local: &Replica) -> bool {
        match self {
            Self::Plugin(id, v) => app
                .plugins
                .sync_catalog()
                .get(id)
                .is_some_and(|t| t.1 == *v),
            Self::People { personal, .. } => !*personal || Offer::new(app, local).personal,
            _ => local.allowed().intersection(self.flags()) == self.flags(),
        }
    }
    fn capture(&self, app: &App, local: &Replica, me: &str) -> io::Result<(Journal, Rows)> {
        let mut name = self.namespace();
        let values = match self {
            Self::People { voices, personal } => people::capture(app, *voices, *personal)?,
            Self::Plugin(id, v) => app.plugins.sync_capture(id, v)?,
            _ => {
                if self == &Self::Facts {
                    name.push_str(&format!(
                        "/{}",
                        local.share.scope.as_deref().ok_or_else(invalid)?
                    ));
                }
                local.values(self.flags())?
            }
        };
        let mut journal = Journal::open(&app.data_dir, &name)?;
        let rows = journal.observe(me, values, |k| self.includes(k))?;
        Ok((journal, rows))
    }
    async fn apply(
        &self,
        app: &App,
        local: &Replica,
        before: Values,
        next: Values,
    ) -> io::Result<()> {
        if before == next {
            return Ok(());
        }
        match self {
            Self::Plugin(id, v) => app.plugins.sync_apply(id, v, &before, &next).await,
            Self::People { voices, personal } => {
                let (app, a, b) = (app.clone(), *voices, *personal);
                tokio::task::spawn_blocking(move || people::apply(&app, a, b, &before, &next))
                    .await?
            }
            _ => {
                let (rep, flags) = (local.clone(), self.flags());
                tokio::task::spawn_blocking(move || rep.commit_values(flags, before, next)).await?
            }
        }
    }
}

const WAIT: Duration = Duration::from_secs(12);

async fn read<T: DeserializeOwned>(link: &mut Link) -> io::Result<T> {
    Ok(serde_json::from_slice(&timeout(WAIT, link.read()).await??)?)
}

async fn swap<T: Serialize + DeserializeOwned>(link: &mut Link, item: &T) -> io::Result<T> {
    let bytes = serde_json::to_vec(item)?;
    if bytes.len() > LIMIT {
        return Err(invalid());
    }
    timeout(WAIT, link.send(bytes)).await??;
    read(link).await
}

async fn payload(
    link: &mut Link,
    first: bool,
    bytes: &[u8],
    expected: &[u8],
    check: impl Fn() -> io::Result<()>,
) -> io::Result<Rows> {
    if first {
        send_data(link, bytes, &check).await?;
    }
    let raw = read_bytes(link, MAX_FRAME).await?;
    if Sha256::digest(&raw).as_slice() != expected {
        return Err(invalid());
    }
    if !first {
        send_data(link, bytes, &check).await?;
    }
    Ok(serde_json::from_slice(&raw)?)
}

struct Session<'a> {
    app: &'a App,
    local: Replica,
    home: &'a Home,
    ip: Ipv4Addr,
    old: Status,
}

impl Session<'_> {
    fn check(&self) -> io::Result<()> {
        check(self.home, &self.local.share.peer.id, self.ip, None)
    }

    async fn transfer(
        &self,
        link: &mut Link,
        part: &Part,
        status: &mut Status,
    ) -> io::Result<&'static str> {
        let (app, rep, section, me) = (
            self.app.clone(),
            self.local.clone(),
            part.clone(),
            self.home.me.id.clone(),
        );
        let snapshot = tokio::task::spawn_blocking(move || {
            let (journal, rows) = section.capture(&app, &rep, &me)?;
            let bytes = serde_json::to_vec(&rows)?;
            Ok::<_, io::Error>((journal, rows, bytes))
        })
        .await?;
        let verify = || {
            self.check()?;
            if !part.allowed(self.app, &self.local) {
                return Err(invalid());
            }
            Ok(())
        };
        verify()?;
        let digest: Option<[u8; 32]> = snapshot
            .as_ref()
            .ok()
            .map(|(_, _, b)| Sha256::digest(b).into());
        let other = swap(link, &digest).await?;
        let (Ok((mut journal, here, bytes)), Some(remote)) = (snapshot, other) else {
            return Ok("Не удалось прочитать данные на одной из колонок");
        };
        if Some(remote) == digest {
            return Ok("Синхронизировано");
        }
        let there = timeout(
            WAIT,
            payload(link, self.local.side == 0, &bytes, &remote, verify),
        )
        .await??;
        let start = status.conflicts.len();
        let outcome = async {
            if there.keys().any(|k| !part.includes(k)) {
                return Err(invalid());
            }
            let merged = versions::merge(
                &self.home.me.id,
                &part.namespace(),
                &here,
                there,
                &self.old.conflicts,
                &mut status.conflicts,
            )?;
            let _guard = EDIT.lock().await;
            verify()?;
            if merged != here {
                part.apply(
                    self.app,
                    &self.local,
                    versions::live(&here),
                    versions::live(&merged),
                )
                .await?;
                tokio::task::spawn_blocking(move || journal.save(&merged)).await??;
            }
            Ok::<_, io::Error>(())
        }
        .await;
        let result = match outcome {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => 3u8,
            Err(_) => 2,
            Ok(()) if status.conflicts.len() > start => 1,
            Ok(()) => 0,
        };
        let reply = swap(link, &result).await?;
        Ok(match result.max(reply) {
            0 => "Синхронизировано",
            1 => "Конфликт версий. Выберите данные на одной колонке",
            3 => "Проверьте дубликаты людей и лимит голосовых образцов",
            _ => "Не удалось применить данные. Повторим автоматически",
        })
    }
}

async fn exchange(app: &App, h: &Home, ip: Ipv4Addr, mut link: Link) -> io::Result<()> {
    let id = link.peer.id.clone();
    check(h, &id, ip, None)?;
    let local = replica(app, h, &id)?;
    let old = NET
        .lock()
        .unwrap()
        .as_ref()
        .and_then(|n| n.last_sync.get(&id))
        .cloned()
        .unwrap_or_default();
    let session = Session {
        app,
        home: h,
        ip,
        local,
        old,
    };
    let ours = Offer::new(app, &session.local);
    let theirs = swap(&mut link, &ours).await?;
    if theirs.plugins.len() > 64 {
        return Err(invalid());
    }
    let mut status = Status::default();
    for part in ours.agree(&theirs, &mut status) {
        session.check()?;
        let msg = session.transfer(&mut link, &part, &mut status).await?;
        let success = msg == "Синхронизировано";
        match part {
            Part::Facts => status.flags.facts = success,
            Part::Characters => status.flags.characters = success,
            Part::People { voices, personal } => {
                status.people = msg.into();
                if success && session.local.share.voices && !voices {
                    status.people.push_str(". Слепки не согласованы");
                }
                if success && session.local.share.personal && !personal {
                    status
                        .people
                        .push_str(". Личные факты не согласованы или память выключена");
                }
            }
            Part::Plugin(key, _) => {
                status.plugins.insert(key, msg.into());
            }
        }
    }
    let mut net = NET.lock().unwrap();
    let n = net
        .as_mut()
        .filter(|n| approved(n, h, &id, ip))
        .ok_or_else(invalid)?;
    status.at = Some(Instant::now());
    // Пользователь мог подтвердить выбор, пока шёл обмен.
    if let Some(old) = n.last_sync.get(&id) {
        for c in &mut status.conflicts {
            c.remote = old
                .conflicts
                .iter()
                .find(|r| r.token == c.token)
                .and_then(|r| r.remote);
        }
    }
    n.last_sync.insert(id, status);
    Ok(())
}

pub(in crate::multiroom::house) async fn receive_v2(
    app: &App,
    h: Home,
    ip: Ipv4Addr,
    link: Link,
) -> io::Result<()> {
    if link.peer.id >= h.me.id {
        return Err(invalid());
    }
    let _guard = timeout(Duration::from_secs(5), SESSION.lock())
        .await
        .map_err(|_| invalid())?;
    exchange(app, &h, ip, link).await
}

pub(super) async fn push_v2(app: &App, h: &Home, p: &Peer) -> io::Result<()> {
    let _guard = SESSION.lock().await;
    check(h, &p.who.id, p.ip, None)?;
    let link = timeout(Duration::from_secs(5), open(p, Request::SyncV2)).await??;
    exchange(app, h, p.ip, link).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn offer(core: &str, plugin: &str) -> Offer {
        Offer {
            core: core.into(),
            legacy: Flags {
                facts: true,
                characters: false,
            },
            people: true,
            voices: true,
            plugins: BTreeMap::from([("demo".into(), plugin.into())]),
            ..Default::default()
        }
    }

    #[test]
    fn settings_only_protocol_rejects_legacy_account_exchange() {
        let part = Part::Plugin("weather".into(), "1.0".into());
        assert!(part.includes("setting/fast"));
        for k in [
            "account",
            "setting/token",
            "setting/quality",
            "setting/new",
            "file",
        ] {
            assert!(!part.includes(k));
        }
        let mut old = serde_json::to_value(offer("1.0", "1.2")).unwrap();
        old["plugins"] = old
            .as_object_mut()
            .unwrap()
            .remove("plugin_preferences")
            .unwrap();
        assert!(serde_json::from_value::<Offer>(old).is_err());
    }

    #[test]
    fn private_categories_require_both_sides_and_can_be_revoked() {
        let mut a = offer("1.0", "1.2");
        let mut b = offer("1.0", "1.2");
        a.personal = true;
        for (voices, personal) in [(true, true), (true, false), (false, true), (false, false)] {
            b.voices = voices;
            b.personal = personal;
            for (left, right) in [(&a, &b), (&b, &a)] {
                let parts = left.agree(right, &mut Status::default());
                let p = parts
                    .iter()
                    .find(|p| matches!(p, Part::People { .. }))
                    .unwrap();
                assert_eq!(p.includes("voice/a/b"), voices);
                assert_eq!(p.includes("fact/a/b"), personal);
                assert!(!p.includes("profiles"));
                assert!(!parts.iter().any(|p| p.includes("account")));
            }
        }
        b.people = false;
        assert!(
            !a.agree(&b, &mut Status::default())
                .iter()
                .any(|p| matches!(p, Part::People { .. }))
        );
    }

    #[test]
    fn exact_core_and_plugin_versions_gate_only_the_new_sections() {
        let mut status = Status::default();
        let parts = offer("0.11.9", "1.2.3").agree(&offer("0.11.9", "1.2.3"), &mut status);
        assert!(parts.contains(&Part::Facts));
        assert!(parts.contains(&Part::People {
            voices: true,
            personal: false
        }));
        assert!(parts.contains(&Part::Plugin("demo".into(), "1.2.3".into())));

        let mut status = Status::default();
        let parts = offer("0.11.9", "1.2.3").agree(&offer("0.11.8", "1.2.3"), &mut status);
        assert_eq!(parts, vec![Part::Facts]);
        assert_eq!(status.people, "Версии ядра различаются или не определены");
        assert_eq!(status.plugins["demo"], status.people);

        let mut status = Status::default();
        let parts = offer("0.11.9", "1.2.3").agree(&offer("0.11.9", "1.2.4"), &mut status);
        assert!(!parts.iter().any(|part| matches!(part, Part::Plugin(..))));
        assert!(parts.iter().any(|part| matches!(part, Part::People { .. })));
        assert_eq!(
            status.plugins["demo"],
            "Версии плагина различаются или не определены"
        );
    }
}
