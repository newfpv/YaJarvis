//! Обмен между выбранными колонками одного дома. Старым ядрам доступен только SyncV1.
//! Consent is independent for each direction/category and is reset on rekey.
use super::*;
use crate::settings::{Settings, Store};
use replica::{Data, MAX_BYTES, Replica};
use sha2::{Digest, Sha256};

mod people;
mod protocol;
mod replica;
mod versions;
pub(super) use protocol::receive_v2;
use std::collections::BTreeSet;

#[derive(Clone, Debug, Default, PartialEq, Eq, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Flags {
    facts: bool,
    characters: bool,
}

impl Flags {
    fn intersection(self, other: Self) -> Self {
        Self {
            facts: self.facts && other.facts,
            characters: self.characters && other.characters,
        }
    }

    fn any(self) -> bool {
        self.facts || self.characters
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Share {
    peer: Identity,
    // None means disabled. An empty id is the common dossier. A selected
    // assistant stays pinned even if someone else activates another assistant.
    scope: Option<String>,
    characters: bool,
    #[serde(default)]
    people: bool,
    #[serde(default, rename = "share_voiceprints")]
    voices: bool,
    #[serde(default, rename = "share_personal_facts")]
    personal: bool,
    #[serde(default)]
    plugins: bool,
    #[serde(default)]
    selected: BTreeSet<String>,
}

impl Share {
    fn set_people(&mut self, enable: bool, v: &Value) -> Result<(), &'static str> {
        // Отсутствие выбора при любом повторном включении означает отказ.
        let opt_in = |key: &str| match v.get(key) {
            None => Ok(false),
            Some(flag) => flag.as_bool().ok_or("Некорректное разрешение"),
        };
        let voices = enable && opt_in("voices")?;
        let personal = enable && opt_in("personal")?;
        self.people = enable;
        self.voices = voices;
        self.personal = personal;
        Ok(())
    }
}

/// Старый speaker-home.json содержал одну пару в поле share.
pub(super) fn read_links<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<Share>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Links {
        List(Vec<Share>),
        Legacy(Option<Share>),
    }
    Ok(match Links::deserialize(d)? {
        Links::List(list) => list,
        Links::Legacy(old) => old.into_iter().collect(),
    })
}

impl Home {
    fn link(&self, id: &str) -> Option<&Share> {
        self.links.iter().find(|s| s.peer.id == id)
    }
}

#[derive(Clone, Default)]
pub(super) struct Status {
    at: Option<Instant>,
    flags: Flags,
    people: String,
    plugins: BTreeMap<String, String>,
    conflicts: Vec<versions::Conflict>,
}

fn current_scope(s: &Settings) -> Option<String> {
    if s.memory.off {
        None
    } else if s.memory.separate {
        s.active_profile_ref().map(|p| p.id.clone()).filter(|id| !id.is_empty())
    } else {
        Some(String::new())
    }
}

fn label(s: &Settings, scope: &str) -> Option<String> {
    if s.memory.off || s.memory.separate == scope.is_empty() {
        return None;
    }
    if scope.is_empty() {
        Some("Общее досье".to_owned())
    } else {
        s.profiles.iter().find(|p| p.id == scope).map(|p| p.name.clone())
    }
}

impl Share {
    fn allowed(&self, store: &Store) -> Flags {
        Flags {
            facts: self.scope.as_ref().is_some_and(|id| store.with(|s| label(s, id).is_some())),
            characters: self.characters,
        }
    }
}

pub(super) fn configure(
    app: &App,
    n: &Network,
    h: &mut Home,
    v: &Value,
    op: &str,
    text: &str,
) -> Result<(), &'static str> {
    if h.key.is_none() {
        return Err("Сначала объедините колонки");
    }
    let id = v["id"].as_str().ok_or("Выберите колонку")?;
    let enable = match text {
        "on" => true,
        "off" => false,
        _ => return Err("Укажите, включить или выключить синхронизацию"),
    };
    if h.link(id).is_none() {
        if !enable {
            return Ok(());
        }
        if h.links.len() >= 32 {
            return Err("Достигнут лимит колонок");
        }
        let p = n
            .peers
            .get(id)
            .filter(|p| p.seen.elapsed() < Duration::from_secs(20))
            .ok_or("Для первой настройки дождитесь второй колонки в сети")?;
        h.links.push(Share {
            peer: p.who.clone(),
            scope: None,
            characters: false,
            people: false,
            voices: false,
            personal: false,
            plugins: false,
            selected: BTreeSet::new(),
        });
    }
    let share = h
        .links
        .iter_mut()
        .find(|s| s.peer.id == id)
        .ok_or("Выберите колонку")?;
    match op {
        "sync_facts" if enable => {
            let scope = app
                .store
                .with(current_scope)
                .ok_or("Сначала включите память")?;
            if v["scope"].as_str() != Some(&scope) {
                return Err("Активное досье изменилось. Проверьте выбор.");
            }
            share.scope = Some(scope);
        }
        "sync_facts" => share.scope = None,
        "sync_characters" => share.characters = enable,
        "sync_people" => share.set_people(enable, v)?,
        "sync_voices" if share.people => share.voices = enable,
        "sync_personal" if share.people => share.personal = enable,
        "sync_plugins" => share.plugins = enable,
        "sync_plugin" if share.plugins => {
            let key = v["plugin"].as_str().ok_or("Выберите плагин")?;
            if enable {
                if !app.plugins.sync_catalog().contains_key(key) {
                    return Err("Плагин не установлен");
                }
                if share.selected.len() >= 64 {
                    return Err("Можно выбрать до 64 плагинов");
                }
                share.selected.insert(key.into());
            } else {
                share.selected.remove(key);
            }
        }
        _ => return Err("Сначала включите раздел синхронизации"),
    }
    h.links.retain(|s| {
        s.scope.is_some() || s.characters || s.people || s.plugins || !s.selected.is_empty()
    });
    Ok(())
}

pub(super) fn resolve(v: &Value, text: &str) -> Result<(), &'static str> {
    let remote = match text {
        "local" => false,
        "remote" => true,
        _ => return Err("Выберите версию"),
    };
    let mut net = NET.lock().unwrap();
    let conflict = net
        .as_mut()
        .and_then(|n| n.last_sync.get_mut(v["id"].as_str()?))
        .and_then(|s| s.conflicts.iter_mut().find(|c| v["token"] == c.token))
        .ok_or("Данные изменились. Обновите страницу.")?;
    conflict.remote = Some(remote);
    Ok(())
}

pub(super) fn status(app: &App, h: &Home) -> Value {
    let current = app.store.with(current_scope);
    let name = current
        .as_ref()
        .and_then(|id| app.store.with(|s| label(s, id)));
    let recent = NET
        .lock()
        .unwrap()
        .as_ref()
        .filter(|n| n.home.links == h.links)
        .map(|n| n.last_sync.clone())
        .unwrap_or_default();
    let links: Vec<_> = h
        .links
        .iter()
        .map(|s| {
            let scope = s.scope.as_ref().or(current.as_ref());
            let title = scope.and_then(|id| app.store.with(|st| label(st, id)));
            let last = recent
                .get(&s.peer.id)
                .filter(|r| r.at.is_some_and(|t| t.elapsed() < Duration::from_secs(45)))
                .cloned()
                .unwrap_or_default();
            let conflicts: Vec<_> = last
                .conflicts
                .iter()
                .filter(|c| c.remote.is_none())
                .collect();
            json!({
                "peer":s.peer,"facts":s.scope.is_some(),"scope":scope,"name":title,
                "characters":s.characters,"synced":last.flags,
                "people":s.people,"voices":s.voices,"personal":s.personal,
                "plugins":s.plugins,"selected":s.selected,
                "status":{"people":last.people,"plugins":last.plugins},"conflicts":conflicts
            })
        })
        .collect();
    let available: Vec<_> = app
        .plugins
        .sync_catalog()
        .into_iter()
        .map(|(id, (name, version))| json!({"id":id,"name":name,"version":version}))
        .collect();
    let mut view = links.first().cloned().unwrap_or_else(|| json!({
        "peer":null,"facts":false,"characters":false,"scope":current,"name":name,"synced":Flags::default()
    }));
    view["links"] = Value::Array(links);
    view["available"] = Value::Array(available);
    view["current"] = json!({"scope":current,"name":name});
    view["version"] = json!(crate::version());
    view
}

fn approved(n: &Network, h: &Home, id: &str, ip: Ipv4Addr) -> bool {
    n.home.key.is_some()
        && n.home.key == h.key
        && n.home.link(id) == h.link(id)
        && h.link(id).is_some()
        && n.peers
            .get(id)
            .is_some_and(|p| p.ip == ip && p.seen.elapsed() < Duration::from_secs(20))
}

fn replica(app: &App, h: &Home, id: &str) -> io::Result<Replica> {
    let share = h.link(id).cloned().ok_or_else(invalid)?;
    Ok(Replica {
        store: app.store.clone(),
        people: app.bio.clone(),
        memory: app.engine.tools.memory.clone(),
        dir: app.data_dir.clone(),
        side: usize::from(h.me.id.as_str() > id),
        share,
    })
}

fn check(h: &Home, id: &str, ip: Ipv4Addr, done: Option<Flags>) -> io::Result<()> {
    let mut net = NET.lock().unwrap();
    let n = net.as_mut().filter(|n| approved(n, h, id, ip)).ok_or_else(invalid)?;
    if let Some(flags) = done {
        n.last_sync.insert(
            id.to_owned(),
            Status {
                at: Some(Instant::now()),
                flags,
                ..Status::default()
            },
        );
    }
    Ok(())
}

async fn send_data(link: &mut Link, bytes: &[u8], check: &impl Fn() -> io::Result<()>) -> io::Result<()> {
    check()?;
    link.send((bytes.len() as u32).to_be_bytes().to_vec()).await?;
    for chunk in bytes.chunks(24000) {
        // Между отправками пользователь может отключить обмен или сменить ключ дома.
        check()?;
        link.send(chunk.to_vec()).await?;
    }
    Ok(())
}

async fn read_data(link: &mut Link) -> io::Result<Data> {
    Ok(serde_json::from_slice(&read_bytes(link, MAX_BYTES).await?)?)
}

async fn read_bytes(link: &mut Link, limit: usize) -> io::Result<Vec<u8>> {
    let len = u32::from_be_bytes(link.read().await?.try_into().map_err(|_| invalid())?) as usize;
    if !(1..=limit).contains(&len) {
        return Err(invalid());
    }
    let mut bytes = Vec::with_capacity(len);
    while bytes.len() < len {
        let part = link.read().await?;
        if part.is_empty() || part.len() > len - bytes.len() {
            return Err(invalid());
        }
        bytes.extend(part);
    }
    Ok(bytes)
}

// Digest and payload use the same snapshot. No personal content is sent before
// both sides have selected each other and agreed on the common set of fields.
async fn exchange(
    link: &mut Link, local: &Replica, allow: Flags,
    authorize: impl Fn() -> io::Result<()>,
) -> io::Result<()> {
    if !allow.any() {
        return Ok(());
    }
    let replica = local.clone();
    let (here, bytes) = tokio::task::spawn_blocking(move || {
        let data = replica.capture(allow)?;
        let bytes = serde_json::to_vec(&data)?;
        if bytes.len() > MAX_BYTES {
            return Err(invalid());
        }
        Ok::<_, io::Error>((data, bytes))
    }).await??;
    let validate = || {
        authorize()?;
        if local.allowed().intersection(allow) != allow { return Err(invalid()); }
        Ok(())
    };
    validate()?;
    let digest = Sha256::digest(&bytes);
    link.send(digest.to_vec()).await?;
    let remote = link.read().await?;
    if remote.len() != digest.len() {
        return Err(invalid());
    }
    if remote == digest.as_slice() {
        return Ok(());
    }
    let there = if local.side == 0 {
        send_data(link, &bytes, &validate).await?;
        read_data(link).await?
    } else {
        let there = read_data(link).await?;
        send_data(link, &bytes, &validate).await?;
        there
    };
    {
        let _guard = EDIT.lock().await;
        validate()?;
        let replica = local.clone();
        tokio::task::spawn_blocking(move || replica.apply(allow, here, there)).await??;
    }
    link.send(vec![1]).await?;
    if link.read().await? != [1] {
        return Err(invalid());
    }
    Ok(())
}

static SESSION: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub(super) async fn receive(
    app: &App, h: Home, ip: Ipv4Addr, mut link: Link, offer: Flags,
) -> io::Result<()> {
    let _guard = SESSION.try_lock().map_err(|_| invalid())?;
    let id = link.peer.id.clone();
    if id >= h.me.id {
        return Err(invalid());
    }
    check(&h, &id, ip, None)?;
    let local = replica(app, &h, &id)?;
    let allow = local.allowed().intersection(offer);
    link.send(serde_json::to_vec(&allow)?).await?;
    exchange(&mut link, &local, allow, || check(&h, &id, ip, None)).await?;
    check(&h, &id, ip, Some(allow))
}

async fn push(app: &App, h: &Home, peer: &Peer) -> io::Result<()> {
    let _guard = SESSION.try_lock().map_err(|_| invalid())?;
    let id = &peer.who.id;
    check(h, id, peer.ip, None)?;
    let local = replica(app, h, id)?;
    let offer = local.allowed();
    if !offer.any() {
        return Ok(());
    }
    let mut link = open(peer, Request::SyncV1(offer)).await?;
    let allow: Flags = serde_json::from_slice(&link.read().await?)?;
    if allow.intersection(offer) != allow {
        return Err(invalid());
    }
    exchange(&mut link, &local, allow, || check(h, id, peer.ip, None)).await?;
    check(h, id, peer.ip, Some(allow))
}

pub(super) async fn run() {
    loop {
        sleep(Duration::from_secs(6)).await;
        let Some(app) = app() else { return };
        let Some(h) = home() else { return };
        for peer in peers()
            .into_iter()
            .filter(|p| p.seen.elapsed() < Duration::from_secs(20))
        {
            let Some(s) = h.link(&peer.who.id) else {
                continue;
            };
            if h.me.id >= peer.who.id {
                continue;
            }
            if peer.who.sync_v2 {
                let _ = protocol::push_v2(&app, &h, &peer).await;
            } else if s.allowed(&app.store).any() {
                let _ = timeout(Duration::from_secs(10), push(&app, &h, &peer)).await;
            }
        }
    }
}

#[cfg(test)]
mod consent_tests {
    use super::*;
    #[tokio::test]
    async fn revoked_link_does_not_send_the_next_chunk() {
        let home = |id: u8| -> Home {
            serde_json::from_value(json!({"name":"Стенд", "id":hex::encode([id;16]), "key":vec![7u8;16]})).unwrap()
        };
        let sock = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let addr = sock.local_addr().unwrap();
        let receiver = async {
            let stream = sock.accept().await.unwrap().0;
            let mut link = Link::connect(stream, &home(1), true).await.unwrap();
            assert_eq!(link.read().await.unwrap(), 48000u32.to_be_bytes());
            assert_eq!(link.read().await.unwrap(), vec![1;24000]);
            assert!(link.read().await.is_err(), "после отзыва пришла вторая часть");
        };
        let sender = async {
            let stream = TcpStream::connect(addr).await.unwrap();
            let mut link = Link::connect(stream, &home(2), false).await.unwrap();
            let calls = std::cell::Cell::new(0);
            let result = send_data(&mut link, &vec![1;48000], &|| {
                calls.set(calls.get() + 1);
                if calls.get() > 2 { Err(invalid()) } else { Ok(()) }
            }).await;
            assert!(result.is_err());
            assert_eq!(calls.get(), 3);
        };
        timeout(Duration::from_secs(5), async { tokio::join!(sender, receiver); }).await.unwrap();
    }

    #[test]
    fn legacy_links_and_reenabling_people_do_not_grant_private_categories() {
        let mut link: Share = serde_json::from_value(json!({
            "peer":{"id":"a".repeat(32),"name":"Стенд"}, "scope":null, "characters":true, "voices":true,"personal":true
        }))
        .unwrap();
        assert!(!link.voices && !link.personal && !link.people);
        link.set_people(true, &json!({"voices":true,"personal":true}))
            .unwrap();
        assert!(link.people && link.voices && link.personal);
        let saved: Share = serde_json::from_value(serde_json::to_value(&link).unwrap()).unwrap();
        assert!(saved.people && saved.voices && saved.personal);
        link.set_people(false, &Value::Null).unwrap();
        assert!(!link.people && !link.voices && !link.personal);
        link.set_people(true, &json!({})).unwrap();
        assert!(link.people && !link.voices && !link.personal);
        link.set_people(true, &json!({"personal":true})).unwrap();
        assert!(!link.voices && link.personal);
        assert!(
            link.set_people(true, &json!({"voices":true,"personal":1}))
                .is_err()
        );
        assert!(!link.voices && link.personal);
        link.set_people(true, &json!({"voices":true})).unwrap();
        assert!(link.voices && !link.personal);
    }
}
