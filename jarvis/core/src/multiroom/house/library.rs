//! Optional, pair-specific exchange over the existing authenticated house link.
//! Consent is independent for each direction/category and is reset on rekey.
use super::*;
use crate::settings::{Settings, Store};
use replica::{Data, MAX_BYTES, Replica};
use sha2::{Digest, Sha256};

mod replica;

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
}

pub(super) struct Status {
    at: Instant,
    flags: Flags,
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
    store: &Store, n: &Network, v: &Value, op: &str, text: &str,
) -> Result<Option<Share>, &'static str> {
    if n.home.key.is_none() {
        return Err("Сначала объедините колонки");
    }
    let id = v["id"].as_str().ok_or("Выберите колонку")?;
    let enable = match text {
        "on" => true,
        "off" => false,
        _ => return Err("Укажите, включить или выключить синхронизацию"),
    };
    let mut share = match n.home.share.clone() {
        Some(share) if share.peer.id == id => share,
        Some(_) => return Err("Сначала отключите обмен с другой колонкой"),
        None if !enable => return Ok(None),
        None => {
            let p = n.peers.get(id).filter(|p| p.seen.elapsed() < Duration::from_secs(20))
                .ok_or("Для первой настройки дождитесь второй колонки в сети")?;
            Share { peer: p.who.clone(), scope: None, characters: false }
        }
    };
    if op == "sync_facts" {
        share.scope = if enable {
            let scope = store.with(current_scope).ok_or("Сначала включите память")?;
            if v["scope"].as_str() != Some(&scope) {
                return Err("Активное досье изменилось. Проверьте выбор.");
            }
            Some(scope)
        } else {
            None
        };
    } else {
        share.characters = enable;
    }
    Ok((share.scope.is_some() || share.characters).then_some(share))
}

pub(super) fn status(app: &App, h: &Home) -> Value {
    let share = h.share.as_ref();
    let scope = share.and_then(|s| s.scope.clone()).or_else(|| app.store.with(current_scope));
    let name = scope.as_ref().and_then(|id| app.store.with(|s| label(s, id)));
    let last = NET.lock().unwrap().as_ref().and_then(|n| {
        let recent = n.last_sync.as_ref()?;
        (recent.at.elapsed() < Duration::from_secs(24) && n.home.share == h.share)
            .then_some(recent.flags)
    });
    json!({
        "peer":share.map(|s| &s.peer),
        "facts":share.is_some_and(|s| s.scope.is_some()),
        "characters":share.is_some_and(|s| s.characters),
        "scope":scope, "name":name,
        "synced":last.unwrap_or_default()
    })
}

fn approved(n: &Network, h: &Home, id: &str, ip: Ipv4Addr) -> bool {
    n.home.key.is_some() && n.home.key == h.key && n.home.share == h.share
        && h.share.as_ref().is_some_and(|share| share.peer.id == id)
        && n.peers.get(id).is_some_and(|p| p.ip == ip && p.seen.elapsed() < Duration::from_secs(20))
}

fn replica(app: &App, h: &Home, id: &str) -> io::Result<Replica> {
    let share = h.share.clone().filter(|s| s.peer.id == id).ok_or_else(invalid)?;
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
        n.last_sync = Some(Status { at: Instant::now(), flags });
    }
    Ok(())
}

async fn send_data(link: &mut Link, bytes: &[u8]) -> io::Result<()> {
    link.send((bytes.len() as u32).to_be_bytes().to_vec()).await?;
    for chunk in bytes.chunks(24000) {
        link.send(chunk.to_vec()).await?;
    }
    Ok(())
}

async fn read_data(link: &mut Link) -> io::Result<Data> {
    let len = u32::from_be_bytes(link.read().await?.try_into().map_err(|_| invalid())?) as usize;
    if !(1..=MAX_BYTES).contains(&len) {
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
    Ok(serde_json::from_slice(&bytes)?)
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
        validate()?;
        send_data(link, &bytes).await?;
        read_data(link).await?
    } else {
        let there = read_data(link).await?;
        validate()?;
        send_data(link, &bytes).await?;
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
        let Some(share) = &h.share else { continue };
        // One initiator per pair. Its session exchanges changes both ways.
        if h.me.id < share.peer.id
            && let Some(p) = peers().into_iter().find(|p| p.who.id == share.peer.id)
        {
            let _ = timeout(Duration::from_secs(10), push(&app, &h, &p)).await;
        }
    }
}
