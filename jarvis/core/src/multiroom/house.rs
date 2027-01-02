//! Trusted home speakers. Discovery carries an authenticated identity, never an
//! invite. Each request uses a fresh connection with independent directional keys.
use super::*;
mod library;
mod voice;
use crate::fastcmd::norm_text;
use std::collections::BTreeMap;
use tokio::net::UdpSocket;

const HOME_PORT: u16 = 42781;
const HOME_FILE: &str = "speaker-home.json";
const LOST: &str = "Нет связи с колонкой. Проверьте домашнюю сеть.";
const BUSY: &str = "Колонка занята или включён режим «Не беспокоить».";
type ResultMsg<T> = Result<T, String>;
#[derive(Clone, Serialize, Deserialize, Eq, PartialEq)]
struct Identity {
    id: String,
    name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    model: Option<String>,
    /// Порт панели — для ссылки «Открыть панель» в «Доме». Заполняется только в маяке и при связи,
    /// в speaker-home.json не пишется; старые колонки его не присылают.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    panel_port: Option<u16>,
}
#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum NoteVoice {
    #[default]
    Auto,
    Sender,
}
#[derive(Clone, Serialize, Deserialize)]
struct Home {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    share: Option<library::Share>,
    #[serde(default)]
    note_voice: NoteVoice,
    #[serde(flatten)]
    me: Identity,
    key: Option<[u8; 16]>,
    #[serde(default)]
    hints: Vec<Ipv4Addr>,
    /// Ключ выведен из пароля панели (а не введён кодом): при смене пароля меняется вместе с ним.
    #[serde(default)]
    auto: bool,
    /// Колонку явно отключили от дома — по входу в панель обратно не подключаем.
    #[serde(default)]
    left: bool,
    /// Синхронизировать громкость между физическими колонками стереопары/дома.
    #[serde(default)]
    sync_volume: bool,
    /// На слово активации отвечает одна колонка дома — услышавшая громче (ближайшая).
    #[serde(default)]
    wake_arb: bool,
    /// Пользовательский порядок колонок в меню вывода (физические, виртуальные и Bluetooth).
    #[serde(default)]
    output_order: Vec<String>,
}
#[derive(Clone)]
struct Peer {
    who: Identity,
    ip: Ipv4Addr,
    seen: Instant,
    text_notes: bool,
    wake_arb: bool,
}
struct Network {
    home: Home,
    app: Weak<crate::web::Web>,
    peers: BTreeMap<String, Peer>,
    last_sync: Option<library::Status>,
}
static NET: Mutex<Option<Network>> = Mutex::new(None);
fn home() -> Option<Home> {
    NET.lock().unwrap().as_ref().map(|n| n.home.clone())
}
fn app() -> Option<App> {
    NET.lock().unwrap().as_ref()?.app.upgrade()
}
pub(super) fn address(id: &str) -> Option<Ipv4Addr> {
    NET.lock().unwrap().as_ref()?.peers.get(id).map(|p| p.ip)
}
fn peers() -> Vec<Peer> {
    NET.lock()
        .unwrap()
        .as_ref()
        .map(|n| n.peers.values().cloned().collect())
        .unwrap_or_default()
}
fn valid(who: &Identity) -> bool {
    who.id.len() == 32
        && who.id.bytes().all(|c| c.is_ascii_hexdigit())
        && (1..=32).contains(&who.name.chars().count())
        && who.name.chars().any(|c| c.is_alphabetic())
        && who
            .name
            .chars()
            .all(|c| c.is_alphanumeric() || " -".contains(c))
}
fn save(app: &App, h: &Home) -> io::Result<()> {
    crate::settings::write_atomic(
        &app.data_dir.join(HOME_FILE),
        &serde_json::to_vec(h)?,
        0o600,
    )
}
pub(crate) fn local_name() -> String {
    home()
        .map(|h| h.me.name)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Колонка".into())
}

static REMOTE_VOL: Mutex<Option<(i64, Instant)>> = Mutex::new(None);
static PENDING_VOL: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(-1);
static VOL_SYNC_BUSY: AtomicBool = AtomicBool::new(false);

fn note_remote_volume(pct: i64) {
    *REMOTE_VOL.lock().unwrap() = Some((pct.clamp(0, 100), Instant::now()));
}

fn is_recent_remote_volume(pct: i64) -> bool {
    REMOTE_VOL
        .lock()
        .unwrap()
        .is_some_and(|(r_pct, at)| at.elapsed() < Duration::from_millis(2500) && (r_pct - pct).abs() <= 10)
}

fn should_sync_volume_for_output(
    is_follower: bool,
    detached: bool,
    output: Output,
    sync_volume: bool,
    peers: usize,
) -> bool {
    if !sync_volume || peers == 0 {
        return false;
    }
    if is_follower {
        !detached
    } else {
        matches!(output, Output::Shared(_))
    }
}

fn is_volume_sync_active(g: &Group) -> bool {
    let output = *g.output.lock().unwrap();
    should_sync_volume_for_output(
        g.cfg.host.is_some(),
        g.is_detached(),
        output,
        g.sync_volume.load(Acquire),
        g.peers.load(Acquire),
    )
}

pub(crate) fn on_local_volume_changed(percent: i64) {
    let Some(g) = current() else { return };
    if !is_volume_sync_active(&g) {
        return;
    }
    if crate::speakervol::is_alarm_vol_active() || crate::speakervol::is_announce_vol_active() || crate::speakervol::is_ducked() {
        return;
    }
    let pct = percent.clamp(0, 100);
    if is_recent_remote_volume(pct) {
        return;
    }
    PENDING_VOL.store(pct, Release);
    if VOL_SYNC_BUSY.compare_exchange(false, true, AcqRel, Acquire).is_err() {
        return;
    }
    let Some(app) = app() else {
        VOL_SYNC_BUSY.store(false, Release);
        return;
    };
    app.engine.rt.spawn(async move {
        loop {
            sleep(Duration::from_millis(120)).await;
            let target = PENDING_VOL.swap(-1, AcqRel);
            if target < 0 {
                VOL_SYNC_BUSY.store(false, Release);
                if PENDING_VOL.load(Acquire) < 0 {
                    break;
                }
                if VOL_SYNC_BUSY.swap(true, AcqRel) {
                    break;
                }
                continue;
            }
            let Some(g) = current().filter(|g| is_volume_sync_active(g)) else {
                continue;
            };
            let live = peers();
            let ids = g.active_partners();
            for pid in ids {
                if let Some(p) = live.iter().find(|x| x.who.id == pid && x.seen.elapsed() < Duration::from_secs(20)) {
                    let _ = timeout(
                        Duration::from_secs(3),
                        request(p, Request::SetVolume { key: g.cfg.key, percent: target }, &[]),
                    )
                    .await;
                }
            }
        }
    });
}

pub(crate) async fn apply_sync_volume_setting(app: &App, enabled: bool) -> ResultMsg<()> {
    let _guard = EDIT.lock().await;
    {
        let mut net = NET.lock().unwrap();
        let Some(n) = net.as_mut() else {
            return Err("Сеть недоступна".into());
        };
        let mut h = n.home.clone();
        h.sync_volume = enabled;
        if save(app, &h).is_err() {
            return Err("Ошибка записи".into());
        }
        n.home = h;
    }
    let Some(g) = current() else {
        return Ok(());
    };
    let _ = g.set_sync_volume(app, enabled);
    let live = peers();
    for pid in g.active_partners() {
        if let Some(p) = live.iter().find(|x| x.who.id == pid && x.seen.elapsed() < Duration::from_secs(20)) {
            let _ = timeout(
                Duration::from_secs(3),
                request(p, Request::SetSyncVolume { key: g.cfg.key, enabled }, &[]),
            )
            .await;
        }
    }
    Ok(())
}

const WAKE_ARB_CAPABILITY: &str = "wake-arb-v1";
/// Окно сбора ответов пиров окно перекрывается захватом команды, задержка ответа не растёт.
const WAKE_ARB_WINDOW_MS: u64 = 400;
/// Сколько помним своё срабатывание для встречного Wake от пира.
const WAKE_ARB_RECENT_MS: u64 = 700;
static LAST_WAKE: Mutex<Option<(Instant, f32, f32, u64)>> = Mutex::new(None);

#[derive(Clone, Debug, PartialEq)]
struct WakeScore {
    prob: f32,
    /// RMS хвоста слова в дБ (тот же буфер, что слушает детектор); микрофоны разных моделей не калибруем.
    level: f32,
    id: String,
}

/// `a` сильнее `b`: уровень округлён до децибела; в том же децибеле решает уверенность, дальше — меньший id.
/// Квантование вместо попарного окна ±1 дБ: порядок остаётся полным, и ровно одна колонка побеждает.
fn beats(a: &WakeScore, b: &WakeScore) -> bool {
    let bucket = |level: f32| (level + 0.5).floor();
    let (ba, bb) = (bucket(a.level), bucket(b.level));
    if ba != bb {
        ba > bb
    } else if a.prob != b.prob {
        a.prob > b.prob
    } else {
        a.id < b.id
    }
}

fn wake_loser(mine: &WakeScore, peers: &[WakeScore]) -> bool {
    peers.iter().any(|p| beats(p, mine))
}

/// Ответ на встречный Wake: свои (prob, level) либо нейтральное `ok`; второй флаг — сдаться самому.
fn wake_reply_for(
    mine: Option<(f32, f32)>,
    my_id: &str,
    peer_id: &str,
    prob: f32,
    level: f32,
) -> (String, bool) {
    let Some((my_prob, my_level)) = mine else {
        return ("ok".into(), false);
    };
    let me = WakeScore { prob: my_prob, level: my_level, id: my_id.to_string() };
    let peer = WakeScore { prob, level, id: peer_id.to_string() };
    (format!("prob={my_prob};level={my_level}"), beats(&peer, &me))
}

fn parse_wake_reply(s: &str) -> Option<(f32, f32)> {
    let mut it = s.split(';');
    let prob = it.next()?.strip_prefix("prob=")?.parse().ok()?;
    let level = it.next()?.strip_prefix("level=")?.parse().ok()?;
    Some((prob, level))
}

fn recent_local_wake() -> Option<(f32, f32, u64)> {
    LAST_WAKE
        .lock()
        .unwrap()
        .filter(|(at, _, _, _)| at.elapsed() <= Duration::from_millis(WAKE_ARB_RECENT_MS))
        .map(|(_, p, l, epoch)| (p, l, epoch))
}

fn wake_incoming_decision(
    mine: Option<(f32, f32, u64)>,
    wake_arb_enabled: bool,
    my_id: &str,
    peer_id: &str,
    prob: f32,
    level: f32,
) -> (String, Option<u64>) {
    // Всегда отвечаем собственным замером, чтобы сосед с включённым арбитражем уступил громкой этой колонке.
    let (reply, surrender) = wake_reply_for(mine.map(|(p, l, _)| (p, l)), my_id, peer_id, prob, level);
    let epoch = (surrender && wake_arb_enabled).then(|| mine.map(|(_, _, e)| e)).flatten();
    (reply, epoch)
}

/// Срабатывание слова записано движком: рассылаем Wake пирам с capability, проигравшая сдаётся молча.
pub(crate) fn on_wake(prob: f32, level: f32, epoch: u64) {
    *LAST_WAKE.lock().unwrap() = Some((Instant::now(), prob, level, epoch));
    let Some(h) = home().filter(|h| h.wake_arb) else { return };
    let Some(app) = app() else { return };
    let rt = app.engine.rt.clone();
    rt.spawn(async move {
        let mut set = JoinSet::new();
        for p in peers()
            .into_iter()
            .filter(|p| p.wake_arb && p.seen.elapsed() < Duration::from_secs(20))
        {
            let id = p.who.id.clone();
            set.spawn(async move {
                request(&p, Request::Wake { prob, level }, &[])
                    .await
                    .ok()
                    .and_then(|s| parse_wake_reply(&s))
                    .map(|(pr, lv)| WakeScore { prob: pr, level: lv, id })
            });
        }
        if set.is_empty() {
            return;
        }
        let mut scores = Vec::new();
        let deadline = tokio::time::Instant::now() + Duration::from_millis(WAKE_ARB_WINDOW_MS);
        while !set.is_empty() {
            match tokio::time::timeout_at(deadline, set.join_next()).await {
                Ok(Some(Ok(Some(s)))) => scores.push(s),
                Ok(Some(Ok(None) | Err(_))) | Ok(None) => {}
                Err(_) => break,
            }
        }
        drop(set);
        let mine = WakeScore { prob, level, id: h.me.id };
        if wake_loser(&mine, &scores) {
            app.engine.surrender_wake_arb(epoch);
        }
    });
}

fn set_wake_arb(app: &App, enabled: bool) -> ResultMsg<()> {
    let mut net = NET.lock().unwrap();
    let Some(n) = net.as_mut() else {
        return Err("Сеть недоступна".into());
    };
    let mut h = n.home.clone();
    h.wake_arb = enabled;
    if save(app, &h).is_err() {
        return Err("Ошибка записи".into());
    }
    n.home = h;
    Ok(())
}


// Coalesce rapid presses. The sender always reads the latest state, never replays toggles.
static BACKLIGHT: tokio::sync::Notify = tokio::sync::Notify::const_new();

pub(crate) fn backlight_changed() {
    BACKLIGHT.notify_one();
}

async fn sync_backlight() {
    loop {
        BACKLIGHT.notified().await;
        let Some(g) = current() else { continue };
        let ids = g.active_partners();
        let Some(id) = stereo_partner(g.cfg.host.is_some(), *g.output.lock().unwrap(), &ids) else { continue };
        let Some(peer) = peers().into_iter().find(|p| {
            p.who.id == id && p.who.model.as_deref() == Some("station3")
                && p.seen.elapsed() < Duration::from_secs(20)
        }) else { continue };
        let Some(app) = g.app.upgrade() else { return };
        let msg = Request::SetBacklight { key: g.cfg.key, enabled: app.engine.leds.backlight() };
        if !matches!(timeout(Duration::from_secs(3), request(&peer, msg, &[])).await, Ok(Ok(_))) {
            log::debug!("Orion: ведомая колонка не подтвердила подсветку");
        }
    }

}
pub fn start(app: &App) {
    let path = app.data_dir.join(HOME_FILE);
    let h = match std::fs::read(path) {
        Ok(b) => match serde_json::from_slice::<Home>(&b) {
            Ok(h) if valid(&h.me) => h,
            _ => return,
        },
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let Ok(id) = random() else { return };
            let h = Home {
                share: None,
                me: Identity {
                    id: hex::encode(id),
                    name: "Колонка".into(),
                    model: None,
                    panel_port: None,
                },
                key: None,
                hints: vec![],
                note_voice: NoteVoice::Auto,
                auto: false,
                left: false,
                sync_volume: false,
                wake_arb: false,
                output_order: vec![],
            };
            if save(app, &h).is_err() {
                return;
            }
            h
        }
        _ => return,
    };
    *NET.lock().unwrap() = Some(Network {
        home: h,
        app: Arc::downgrade(app),
        peers: Default::default(),
        last_sync: None,
    });
    if crate::hardware::station_model().id == "station3" {
        tokio::spawn(sync_backlight());
    }
    tokio::spawn(library::run());
    tokio::spawn(async {
        loop {
            if home().is_some_and(|h| h.key.is_some()) {
                tokio::select! {_=discover()=>{},_=listen()=>{}}
            }
            sleep(Duration::from_secs(2)).await;
        }
    });
}

/// Ключ дома из пароля панели: колонки с одинаковым паролем находят друг друга без кодов.
/// Много шагов PBKDF2 — чтобы подбирать пароль по перехваченному в сети маяку было дорого.
fn password_key(password: &str) -> [u8; 16] {
    let mut out = [0; 16];
    ring::pbkdf2::derive(
        ring::pbkdf2::PBKDF2_HMAC_SHA256,
        std::num::NonZeroU32::new(100_000).unwrap(),
        b"YaJarvis home key v1",
        password.as_bytes(),
        &mut out,
    );
    out
}

/// Сменить ключ дома: старые связи, звонок и общая музыка больше не действуют.
fn rekey(app: &App, n: &mut Network, h: Home) {
    if n.home.key != h.key || n.home.share != h.share {
        n.last_sync = None;
    }
    if n.home.key != h.key {
        n.peers.clear();
        if let Some(c) = call() {
            c.phase.store(END, Release)
        }
        let _ = install(app, None, true);
    }
    n.home = h;
}

/// Вход в панель, первый или новый пароль: дом из пароля. Дом, собранный кодом, и колонку,
/// которую явно отключили, не трогаем — кроме `force` (сами нажали «Объединить»).
pub async fn adopt_password(app: &App, password: String, force: bool) -> bool {
    let Ok(key) = tokio::task::spawn_blocking(move || password_key(&password)).await else { return false };
    let _guard = EDIT.lock().await;
    let mut net = NET.lock().unwrap();
    let Some(n) = net.as_mut() else { return false };
    if !force && (n.home.left || (n.home.key.is_some() && !n.home.auto)) {
        return false;
    }
    if n.home.key == Some(key) && n.home.auto {
        return true;
    }
    let mut h = n.home.clone();
    if h.key != Some(key) {
        h.share = None;
    }
    h.key = Some(key);
    h.auto = true;
    h.left = false;
    h.hints.clear();
    if save(app, &h).is_err() {
        return false;
    }
    rekey(app, n, h);
    log::info!("ЯДОМ: колонки с этим паролем панели найдут друг друга сами");
    true
}

fn beacon_key(key: &[u8; 16]) -> aead::LessSafeKey {
    let derived = hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, key), b"YJH1 discovery");
    aead::LessSafeKey::new(
        aead::UnboundKey::new(&aead::CHACHA20_POLY1305, derived.as_ref()).unwrap(),
    )
}
fn local_identity_with_model(me: &Identity) -> Identity {
    let mut id = me.clone();
    id.model = Some(crate::hardware::station_model().id.to_string());
    id.panel_port = app().map(|app| app.mdns.panel_port());
    id
}
/// Адрес панели соседней колонки. Порт не угадываем: без него (старое ядро) ссылки нет.
fn panel_url(ip: Ipv4Addr, port: Option<u16>) -> Option<String> {
    match port? {
        0 => None,
        80 => Some(format!("http://{ip}")),
        port => Some(format!("http://{ip}:{port}")),
    }
}

fn sanitize_output_order(raw: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for item in raw {
        let s = item.trim();
        let valid_id = s == "station"
            || (s.starts_with("house:") && s.len() > 6)
            || (s.starts_with("node:") && s.len() > 5)
            || s.strip_prefix("bt:").and_then(crate::bluetooth::normalize_mac).is_some();
        if valid_id && s.len() <= 80 && !out.iter().any(|x: &String| x == s) {
            out.push(s.to_string());
            if out.len() >= 64 {
                break;
            }
        }
    }
    out
}

fn beacon(h: &Home) -> io::Result<Vec<u8>> {
    let key = beacon_key(&h.key.ok_or_else(invalid)?);
    let nonce: [u8; 12] = random()?[..12].try_into().unwrap();
    let mut body = serde_json::to_vec(&local_identity_with_model(&h.me))?;
    key.seal_in_place_append_tag(
        aead::Nonce::assume_unique_for_key(nonce),
        aead::Aad::empty(),
        &mut body,
    )
    .map_err(|_| invalid())?;
    let mut packet = b"YJH1".to_vec();
    packet.extend(nonce);
    packet.extend(body);
    Ok(packet)
}
fn parse_beacon(b: &[u8], h: &Home) -> Option<Identity> {
    if b.len() < 32 || !b.starts_with(b"YJH1") {
        return None;
    }
    let mut data = b[16..].to_vec();
    let nonce = aead::Nonce::assume_unique_for_key(b[4..16].try_into().ok()?);
    let msg = beacon_key(&h.key?)
        .open_in_place(nonce, aead::Aad::empty(), &mut data)
        .ok()?;
    let who: Identity = serde_json::from_slice(msg).ok()?;
    (valid(&who) && who.id != h.me.id).then_some(who)
}
async fn discover() -> io::Result<()> {
    let udp = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, HOME_PORT)).await?;
    udp.set_broadcast(true)?;
    let mut buf = [0; 512];
    let mut beat = tokio::time::interval(Duration::from_secs(5));
    let mut pending = JoinSet::new();
    loop {
        tokio::select! {
            _=beat.tick()=>{
                let h=home().ok_or_else(invalid)?;
                let packet=beacon(&h)?;
                for ip in std::iter::once(Ipv4Addr::BROADCAST).chain(h.hints.iter().copied().filter(|a|local(*a)).take(8)){
                    let _=udp.send_to(&packet,(ip,HOME_PORT)).await;
                }
            }
            msg=udp.recv_from(&mut buf)=>{
                let (len,src)=msg?;
                let std::net::IpAddr::V4(ip)=src.ip() else{continue};
                if !local(ip) || src.port()!=HOME_PORT{continue}
                let mut net=NET.lock().unwrap();
                let n=net.as_mut().ok_or_else(invalid)?;
                if let Some(who)=parse_beacon(&buf[..len],&n.home){
                    if n.peers.len()>=32 && !n.peers.contains_key(&who.id){continue}
                    if let Some(peer)=n.peers.get_mut(&who.id)
                        && peer.ip==ip && peer.seen.elapsed()<Duration::from_secs(20){
                        peer.who=who;peer.seen=Instant::now();continue
                    }
                    while pending.try_join_next().is_some(){}
                    if pending.len()>=8{continue}
                    let expected=n.home.key;
                    pending.spawn(async move{
                        let mut p=Peer{who,ip,seen:Instant::now(),text_notes:false,wake_arb:false};
                        if let Ok(capability)=request(&p,Request::Ping,&[]).await{
                                p.text_notes = capability == NOTE_CAPABILITY;
                                // Старая колонка на неизвестный Caps молча закрывает одноразовый линк.
                                p.wake_arb = matches!(request(&p,Request::Caps,&[]).await,Ok(c) if c==WAKE_ARB_CAPABILITY);
                                if let Some(n)=NET.lock().unwrap().as_mut() && n.home.key==expected{
                                    let before=n.peers.insert(p.who.id.clone(),p);
                                    if before.as_ref().is_none_or(|old| old.seen.elapsed() >= Duration::from_secs(20)) {
                                        backlight_changed();
                                    }
                                    // Маяки по Wi-Fi теряются, и соседа проверяем заново почти каждую минуту: в журнал
                                    // только новый или пропадавший, иначе строка занимает его половину.
                                    if before.is_none_or(|old|old.seen.elapsed()>Duration::from_secs(600)){
                                        log::info!("ЯДОМ: защищённое соединение с колонкой установлено");
                                    }
                                }
                        }
                    });
                }
            }
        }
    }
}

struct Link {
    socket: TcpStream,
    tx: Cipher,
    rx: Cipher,
    peer: Identity,
}
impl Link {
    async fn connect(mut s: TcpStream, h: &Home, server: bool) -> io::Result<Self> {
        s.set_nodelay(true)?;
        let key = h.key.ok_or_else(invalid)?;
        let mut challenge = [0; 32];
        let (a, b) = challenge.split_at_mut(16);
        if server {
            a.copy_from_slice(&random()?);
            s.write_all(a).await?;
            s.read_exact(b).await?;
        } else {
            s.read_exact(a).await?;
            b.copy_from_slice(&random()?);
            s.write_all(b).await?;
        }
        let derive = |side: bool| {
            let label = if side {
                b"YJ-home-v1-out"
            } else {
                b"YJ-home-v1-in!"
            };
            let sub = hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, &key), label);
            Cipher::new(sub.as_ref()[..16].try_into().unwrap(), &challenge)
        };
        let (mut tx, mut rx) = (derive(server), derive(!server));
        tx.send(&mut s, serde_json::to_vec(&local_identity_with_model(&h.me))?).await?;
        let peer: Identity = serde_json::from_slice(&rx.read(&mut s).await?)?;
        if !valid(&peer) || peer.id == h.me.id {
            return Err(invalid());
        }
        Ok(Self {
            socket: s,
            tx,
            rx,
            peer,
        })
    }
    async fn send(&mut self, b: Vec<u8>) -> io::Result<()> {
        self.tx.send(&mut self.socket, b).await
    }
    async fn read(&mut self) -> io::Result<Vec<u8>> {
        self.rx.read(&mut self.socket).await
    }
    async fn answer(&mut self, result: ResultMsg<String>) -> io::Result<()> {
        self.send(serde_json::to_vec(&result)?).await
    }
}
#[derive(Clone, Copy, Serialize, Deserialize, Debug, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Destination {
    Source,
    Listener,
    Together,
    Current,
}

impl Destination {
    fn output(self, previous: Output) -> Output {
        match self {
            Self::Source => Output::Local,
            Self::Listener => Output::Remote,
            Self::Together => Output::Shared(Side::Both),
            Self::Current => previous,
        }
    }

    fn from_request(here: bool, on_listener: bool, together: bool) -> Self {
        if together { Self::Together }
        else if here == on_listener { Self::Listener }
        else { Self::Source }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Request {
    Ping,
    SyncV1(library::Flags),
    AudioStatus,
    Schedule(String),
    MoveOutput { to_listener: bool },
    ReleaseListener,
    PrepareListener,
    Play { destination: Destination, query: String },
    Note(usize),
    SpeakNote(String),
    Call,
    Listen([u8; 16]),
    Leave([u8; 16]),
    SetBacklight { key: [u8; 16], enabled: bool },
    SetVolume { key: [u8; 16], percent: i64 },
    SetSyncVolume { key: [u8; 16], enabled: bool },
    Media { key: [u8; 16], op: String },
    Caps,
    Wake { prob: f32, level: f32 },
}
async fn listen() -> io::Result<()> {
    let socket = TcpListener::bind((Ipv4Addr::UNSPECIFIED, HOME_PORT)).await?;
    let mut clients = JoinSet::new();
    loop {
        let (s, src) = socket.accept().await?;
        while clients.try_join_next().is_some() {}
        if !matches!(src.ip(),std::net::IpAddr::V4(ip) if local(ip)) || clients.len() >= 5 {
            continue;
        }
        let h = home().ok_or_else(invalid)?;
        clients.spawn(async move {
            let _ = timeout(Duration::from_secs(670), incoming(s, h)).await;
        });
    }
}
async fn incoming(s: TcpStream, h: Home) -> io::Result<()> {
    let mut link = timeout(Duration::from_secs(3), Link::connect(s, &h, true)).await??;
    let req: Request =
        serde_json::from_slice(&timeout(Duration::from_secs(3), link.read()).await??)?;
    if home().and_then(|v| v.key) != h.key {
        return Err(invalid());
    }
    let app = app().ok_or_else(invalid)?;
    let std::net::IpAddr::V4(ip) = link.socket.peer_addr()?.ip() else {
        return Err(invalid());
    };
    let res = match req {
        Request::Ping => Ok(NOTE_CAPABILITY.into()),
        Request::Caps => Ok(WAKE_ARB_CAPABILITY.into()),
        Request::Wake { prob, level } => {
            let mine = recent_local_wake();
            let arb_on = home().is_some_and(|h| h.wake_arb);
            let (reply, surrender_epoch) = wake_incoming_decision(mine, arb_on, &h.me.id, &link.peer.id, prob, level);
            if let Some(epoch) = surrender_epoch {
                app.engine.surrender_wake_arb(epoch);
            }
            Ok(reply)
        }
        Request::SyncV1(offer) => {
            return timeout(Duration::from_secs(10), library::receive(&app, h, ip, link, offer)).await?;
        }
        Request::AudioStatus => {
            if receiving() && current().is_some_and(|g| g.cfg.partner.as_ref() == Some(&link.peer.id)) {
                Ok("playing".into())
            } else {
                Ok("idle".into())
            }
        }
        Request::Schedule(cmd) => create_schedule(&app, &cmd),
        Request::Play { destination, query } => {
            if app.store.with(|s| s.dnd()) { Err(BUSY.into()) }
            else { play_paired(&app, &link.peer.id, destination, &query).await }
        }
        Request::PrepareListener => {
            if !current().is_some_and(|g| g.cfg.host.is_some()
                && g.cfg.partner.as_ref() == Some(&link.peer.id)) {
                Err(LOST.into())
            } else if app.store.with(|s| s.dnd()) || call().is_some()
                || app.timers.is_ringing() || app.engine.is_alarm_streaming() {
                Err(BUSY.into())
            } else {
                // A local song otherwise masks every incoming frame on this speaker.
                if app.engine.music_playing() {
                    app.engine.music.pause_all(&app.plugins).await;
                }
                Ok("Готово".into())
            }
        }
        Request::ReleaseListener => {
            let _guard = EDIT.lock().await;
            if let Some(g) = current().filter(|g| g.cfg.host.is_none()
                && g.active_partners().iter().any(|id| id == &link.peer.id)) {
                let (partners, output, pause) = after_release(g.active_partners(), &link.peer.id, *g.output.lock().unwrap());
                if pause {
                    // Do not unmute the other room when the receiver starts its own player.
                    app.engine.music.pause_all(&app.plugins).await;
                }
                let alone = partners.is_empty();
                g.set_output(&app, output)?;
                g.set_partners(&app, partners)?;
                if alone {
                    g.sticky.store(false, Release);
                }
                Ok("Готово".into())
            } else {
                Err(LOST.into())
            }
        }
        Request::MoveOutput { to_listener } => {
            // A listener can only change its own live pair, never a third speaker.
            let _guard = EDIT.lock().await;
            if let Some(g) = current().filter(|g| g.can_share()
                && g.cfg.partner.as_ref() == Some(&link.peer.id)) {
                if app.engine.music.state().playing && !on_call() {
                    let output = if to_listener { Output::Remote } else { Output::Local };
                    g.set_output(&app, output)?;
                    Ok("Звук перенесён.".into())
                } else {
                    Err(NO_TRACK.into())
                }
            } else {
                Err(LOST.into())
            }
        }
        Request::SpeakNote(text) => {
            if text.trim().is_empty() || text.chars().count() > 220 {
                return Err(invalid());
            }
            if app.engine.note_busy() {
                return link.answer(Err(BUSY.into())).await;
            }
            let _slot = match NOTE_RENDER.try_lock() {
                Ok(slot) => slot,
                Err(_) => return link.answer(Err(BUSY.into())).await,
            };
            if !home().is_some_and(|v| v.key == h.key) {
                return link.answer(Err(LOST.into())).await;
            }
            // Говорим потоком: раньше вся фраза сначала записывалась целиком и только
            // потом звучала — это несколько секунд тишины на каждое сообщение.
            let phrase = note_phrase(&link.peer.name, &text);
            let speaker = app.clone();
            let (started, ready) = tokio::sync::oneshot::channel();
            let spoken = tokio::task::spawn_blocking(move || {
                let _slot = _slot;
                speaker.engine.speak_note(&phrase, started)
            });
            match ready.await {
                Ok(()) => Ok("Воспроизведение начато".into()),
                Err(_) => match spoken.await {
                    Ok(Ok(())) => Ok("Сообщение воспроизведено".into()),
                    Ok(Err(e)) if e == "Колонка занята" => Err(BUSY.into()),
                    // Only this explicit pre-playback refusal permits a second attempt.
                    Ok(Err(_)) => Err(NEED_AUDIO.into()),
                    Err(_) => Err(BUSY.into()),
                },
            }
        }
        Request::Note(size) => {
            if !(14..=1_920_012).contains(&size) {
                return Err(invalid());
            }
            let bytes = timeout(Duration::from_secs(8), async {
                let mut data = Vec::new();
                while data.len() < size {
                    let b = link.read().await?;
                    if b.is_empty() || b.len() > size - data.len() {
                        return Err(invalid());
                    }
                    data.extend(b);
                }
                Ok::<_, io::Error>(data)
            })
            .await??;
            play_note(app, bytes).await
        }
        Request::Call => return incoming_call(app, link).await,
        Request::Listen(key) => {
            let Ok(_guard) = EDIT.try_lock() else {
                return link.answer(Err(BUSY.into())).await;
            };
            if app.engine.music_playing()
                || app.engine.talking()
                || app.timers.is_ringing()
                || on_call()
                || app.store.with(|s| s.dnd())
            {
                Err(BUSY.into())
            } else if current().is_some_and(|g| {
                !g.is_detached()
                    && g.cfg.partner.as_ref() != Some(&link.peer.id)
                    && g.cfg.host != Some(ip)
                    && g.peers.load(Acquire) > 0
            }) {
                Err("Колонка уже в другой группе".into())
            } else {
                install(
                    &app,
                    Some(Config {
                        key,
                        host: Some(ip),
                        side: Side::Both,
                        delay: current().map_or(0, |g| g.cfg.delay),
                        remote_only: false,
                        local_only: false,
                        partner: Some(link.peer.id.clone()),
                        partners: Vec::new(),
                        sticky: false,
                        sync_volume: home().is_some_and(|h| h.sync_volume),
                    }),
                    true,
                )?;
                Ok("Подключаюсь".into())
            }
        }
        Request::Leave(key) => {
            let _guard = EDIT.lock().await;
            if current().is_some_and(|g| {
                (g.cfg.partner.as_ref() == Some(&link.peer.id) || g.cfg.host == Some(ip))
                    && g.cfg.key == key
            }) {
                install(&app, None, true)?;
            }
            Ok("Отключено".into())
        }
        Request::SetSyncVolume { key, enabled } => {
            let _guard = EDIT.lock().await;
            let Some(g) = current().filter(|g| g.cfg.key == key) else {
                return link.answer(Err(LOST.into())).await;
            };
            let _ = g.set_sync_volume(&app, enabled);
            let mut updated = None;
            {
                let mut net = NET.lock().unwrap();
                if let Some(n) = net.as_mut() {
                    let mut h = n.home.clone();
                    h.sync_volume = enabled;
                    n.home = h.clone();
                    updated = Some(h);
                }
            }
            if let Some(h) = updated {
                let _ = save(&app, &h);
            }
            Ok("Готово".into())
        }
        Request::SetBacklight { key, enabled } => {
            let _guard = EDIT.lock().await;
            if crate::hardware::station_model().id != "station3"
                || link.peer.model.as_deref() != Some("station3")
                || !current().is_some_and(|g| {
                    g.cfg.host.is_some() && g.cfg.key == key && !g.is_detached()
                        && g.cfg.partner.as_ref() == Some(&link.peer.id)
                })
            {
                return link.answer(Err(LOST.into())).await;
            }
            app.engine.leds.update_backlight(Some(enabled));
            Ok("Готово".into())
        }
        Request::SetVolume { key, percent } => {
            let Some(g) = current().filter(|g| g.cfg.key == key && is_volume_sync_active(g)) else {
                return link.answer(Err(LOST.into())).await;
            };
            if app.timers.is_ringing() || crate::speakervol::is_alarm_vol_active() || crate::speakervol::is_announce_vol_active() {
                return link.answer(Ok("Занято".into())).await;
            }
            let pct = percent.clamp(0, 100);
            note_remote_volume(pct);
            let _ = tokio::task::spawn_blocking(move || crate::speakervol::set_volume_percent_from_sync(pct)).await;
            if g.cfg.host.is_none() {
                let from_id = link.peer.id.clone();
                let others: Vec<Peer> = {
                    let ids = g.active_partners();
                    peers()
                        .into_iter()
                        .filter(|p| p.who.id != from_id && ids.iter().any(|id| id == &p.who.id) && p.seen.elapsed() < Duration::from_secs(20))
                        .collect()
                };
                if !others.is_empty() {
                    tokio::spawn(async move {
                        for p in others {
                            let _ = timeout(
                                Duration::from_secs(3),
                                request(&p, Request::SetVolume { key, percent: pct }, &[]),
                            )
                            .await;
                        }
                    });
                }
            }
            Ok("Готово".into())
        }
        Request::Media { key, op } => {
            let Some(g) = current().filter(|g| g.cfg.host.is_none() && g.cfg.key == key) else {
                return link.answer(Err(LOST.into())).await;
            };
            let partners = g.active_partners();
            if !partners.is_empty() && !partners.iter().any(|id| id == &link.peer.id) {
                return link.answer(Err(LOST.into())).await;
            }
            if !matches!(op.as_str(), "toggle" | "pause" | "resume" | "next" | "prev") {
                return link.answer(Err("Неизвестная команда".into())).await;
            }
            if app.timers.is_ringing() || call().is_some() {
                return link.answer(Err(BUSY.into())).await;
            }
            ADDRESSED_PLAY
                .scope((), async {
                    match op.as_str() {
                        "toggle" => app.engine.music.remote_toggle(&app.plugins).await.map(|_| "Готово".into()),
                        "next" | "prev" => app
                            .engine
                            .music
                            .transport(&app.plugins, &op, Value::Null)
                            .await
                            .map(|()| "Готово".into()),
                        "pause" | "resume" => app
                            .engine
                            .music
                            .call(&app.plugins, &op, Value::Null)
                            .await
                            .map(|_| "Готово".into()),
                        _ => Err("Неизвестная команда".into()),
                    }
                })
                .await
        }
    };
    link.answer(res).await
}
fn create_schedule(app: &App, cmd:&str) -> ResultMsg<String> {
    let (now, button) = app.store.with(|s| (s.now(),s.alarm_button_only));
    schedule(&app.timers, &now, cmd, button)
}
fn schedule(t: &crate::timers::Timers, now: &jiff::Zoned, cmd: &str, button:bool) -> ResultMsg<String> {
    use crate::timers::DismissMode;
    if cmd.chars().count()>350 { return Err("Слишком длинная команда".into()); }
    t.create_voice(cmd,now,if button { DismissMode::Button } else { DismissMode::Both })
}
async fn open(p: &Peer, req: Request) -> io::Result<Link> {
    let s = TcpStream::connect((p.ip, HOME_PORT)).await?;
    let mut l = Link::connect(s, &home().ok_or_else(invalid)?, false).await?;
    if l.peer.id != p.who.id {
        return Err(invalid());
    }
    l.send(serde_json::to_vec(&req)?).await?;
    Ok(l)
}
async fn request(p: &Peer, req: Request, pcm: &[u8]) -> ResultMsg<String> {
    timeout(
        Duration::from_secs(if matches!(&req, Request::SpeakNote(_)) { 45 } else if !pcm.is_empty() || matches!(&req, Request::Play { .. }) { 35 } else { 6 }),
        async {
            let mut link = open(p, req).await?;
            for b in pcm.chunks(24000) {
                link.send(b.to_vec()).await?;
            }
            Ok::<ResultMsg<String>, io::Error>(serde_json::from_slice(&link.read().await?)?)
        },
    )
    .await
    .ok()
    .and_then(Result::ok)
    .unwrap_or_else(|| Err(LOST.into()))
}

const RING: u8 = 0;
const WAIT: u8 = 1;
const ACCEPT: u8 = 2;
const LIVE: u8 = 3;
const END: u8 = 4;
const CONFIRM: u8 = 5;
struct Call {
    name: String,
    phase: std::sync::atomic::AtomicU8,
    announcing: AtomicBool,
    listening: AtomicBool,
}
static CALL: Mutex<Option<Arc<Call>>> = Mutex::new(None);
fn call() -> Option<Arc<Call>> {
    CALL.lock().unwrap().clone()
}
pub fn in_call() -> bool {
    call().is_some()
}
pub fn on_call() -> bool {
    call().is_some_and(|c| c.phase.load(Acquire) == LIVE)
}
pub fn call_button() -> bool {
    let Some(c) = call() else { return false };
    match c.phase.compare_exchange(RING, ACCEPT, AcqRel, Acquire) {
        Ok(_) | Err(ACCEPT | CONFIRM) => {}
        Err(_) => c.phase.store(END, Release),
    }
    true
}
struct Line(Arc<Call>);
impl Line {
    fn take(name: &str, phase: u8) -> Option<Self> {
        let mut slot = CALL.lock().unwrap();
        if slot.is_some() {
            return None;
        }
        let c = Arc::new(Call {
            name: name.into(),
            phase: phase.into(),
            announcing: false.into(),
            listening: false.into(),
        });
        *slot = Some(c.clone());
        Some(Self(c))
    }
    fn phase(&self) -> u8 {
        self.0.phase.load(Acquire)
    }
}
impl Drop for Line {
    fn drop(&mut self) {
        self.0.phase.store(END, Release);
        *CALL.lock().unwrap() = None;
        if let Some(app) = app()
            && !app.timers.is_ringing()
            && !app.engine.talking()
            && app.engine.leds.phase() == crate::led::Mode::Alarm
        {
            app.engine.leds.set(crate::led::Mode::Off);
        }
    }
}
fn busy(app: &App) -> bool {
    app.engine.talking()
        || app.timers.is_ringing()
        || app.engine.music_playing()
        || receiving()
        || app.engine.player.playing()
        || app.store.with(|s| s.dnd())
}
fn signal_pcm(tones: &[(f32, usize)]) -> Vec<i16> {
    let mut pcm = Vec::new();
    for &(hz, ms) in tones {
        let n = ms * 16;
        for i in 0..n {
            let fade = (i.min(n - 1 - i) as f32 / 160.).min(1.);
            let wave = (std::f32::consts::TAU * hz * i as f32 / 16000.).sin();
            pcm.push((fade * wave * 5100.) as i16);
        }
    }
    pcm
}
const CONNECTED: &[(f32, usize)] = &[(660., 75), (0., 30), (990., 115)];
const RINGBACK: &[(f32, usize)] = &[(425., 620)];
const RINGTONE: &[(f32, usize)] = &[(740., 135), (988., 165), (0., 90), (740., 135), (988., 165)];

async fn chime(app: &App, line: &Line, tones: &'static [(f32, usize)]) {
    let app = app.clone();
    let phase = line.phase();
    let c = line.0.clone();
    let _ = tokio::task::spawn_blocking(move || {
        let e = &app.engine;
        if e.talking()
            || e.player.playing()
            || e.timers.is_ringing()
            || c.phase.load(Acquire) != phase
        {
            return;
        }
        if e.player.start(16000).is_err() {
            return;
        }
        let pcm = signal_pcm(tones);
        for b in pcm.chunks(320) {
            if e.timers.is_ringing() {
                return;
            }
            if c.phase.load(Acquire) != phase || e.talking() {
                e.player.interrupt_now();
                return;
            }
            if e.player.write(b).is_err() {
                break;
            }
            std::thread::sleep(Duration::from_millis(19));
        }
        e.player.finish(Duration::from_millis(700));
    })
    .await;
}
fn call_wake(app: &App) -> String {
    if !app.store.wake_enabled() || app.engine.mic.is_muted() {
        return String::new();
    }
    let words = app.store.with(|s| s.active_profile().wake_words);
    words
        .iter()
        .find_map(|w| crate::wake_profiles::phrase_for_wake_word(&app.data_dir, w))
        .unwrap_or_else(|| app.engine.listener.phrase())
}
fn invitation(name: &str, wake: &str) -> String {
    let name = if name == "Паша" {
        "Павел"
    } else {
        name
    };
    let hint = if !wake.trim().is_empty()
        && wake.chars().count() <= 40
        && wake
            .chars()
            .all(|c| c.is_alphanumeric() || " -".contains(c))
    {
        format!("скажите «{wake}, ответь»")
    } else {
        "нажмите кнопку паузы".into()
    };
    format!("Вам звонит {name}. Чтобы принять звонок, {hint}.")
}
fn voice_decision(text: &str, wake: &str) -> Option<u8> {
    let cmd = crate::fastcmd::command_for_phrase(text, wake);
    let spoken = norm_text(&cmd);
    let rest = ["джарвис ", "сервис ", "service ", "алиса ", "яндекс "]
        .iter()
        .find_map(|prefix| spoken.strip_prefix(prefix))
        .unwrap_or(&spoken);
    match rest.strip_suffix(" пожалуйста").unwrap_or(rest) {
        "ответь" | "ответить" | "ответь на звонок" | "ответь на вызов" | "прими вызов" | "прими звонок" => {
            Some(ACCEPT)
        }
        "отклони" | "отклонить" | "сбрось" | "не отвечай" | "отклони звонок" | "отклони вызов"
        | "сбрось звонок" | "сбрось вызов" | "заверши звонок" | "заверши вызов"
        | "закончи звонок" | "положи трубку" | "отбой" => {
            Some(END)
        }
        _ => None,
    }
}
fn call_decision(phase: u8, text: &str, wake: &str) -> Option<u8> {
    match (phase, voice_decision(text, wake)?) {
        (RING, ACCEPT) => Some(CONFIRM),
        (RING | LIVE | WAIT, END) => Some(END),
        _ => None,
    }
}

// Run only on an ordinary wake-word event. Never open a turn just because
// a remote peer called, or while our own spoken invitation contains the word.
pub fn wake_answer(wake: &str, tail: Vec<i16>) {
    let (Some(app), Some(c)) = (app(), call()) else {
        return;
    };
    let phase = c.phase.load(Acquire);
    if !matches!(phase, RING | WAIT | LIVE)
        || c.announcing.load(Acquire)
        || app.engine.mic.is_muted()
        || c.listening.swap(true, AcqRel)
    {
        return;
    }
    let wake = wake.to_string();
    let rt = app.engine.rt.clone();
    rt.spawn(async move {
        listen_answer(app, c.clone(), phase, wake, tail).await;
        c.listening.store(false, Release);
    });
}
async fn listen_answer(app: App, c: Arc<Call>, phase: u8, wake: String, tail: Vec<i16>) {
    let e = &app.engine;
    let active = || {
        c.phase.load(Acquire) == phase
            && !e.mic.is_muted()
            && !e.timers.is_ringing()
            && !e.actively_talking()
    };
    if !active() || c.announcing.load(Acquire) {
        return;
    }
    // Keep a short pause between the name and the verb in one utterance.
    // A delayed detector may already have the complete command in pre-roll.
    let mut vad = crate::classic_voice::Capture::local(0.70, 0., app.store.mic_boost_db());
    let (sub, rx) = e.mic.subscribe(40);
    let start = Instant::now();
    let mut said = vad.feed_chunks(&tail).1.into_iter().last();
    while said.is_none() && active() && start.elapsed() < Duration::from_secs(4) {
        if let Ok(frame) = rx.try_recv() {
            if let Some(pcm) = vad.feed_chunks(&frame).1.into_iter().next() {
                said = Some(pcm);
                break;
            }
        } else {
            sleep(Duration::from_millis(8)).await;
        }
    }
    e.mic.unsubscribe(sub);
    let Some(pcm) = said.filter(|b| active() && b.len() <= 16_000 * 3) else {
        return;
    };
    let text = if crate::rnnt::available() && (phase == LIVE || app.store.with(|s| s.modes.offline_speech)) {
        crate::rnnt::recognize(&app.data_dir, &pcm).await
    } else {
        use base64::Engine;
        let wav = base64::engine::general_purpose::STANDARD.encode(crate::classic_voice::wav(&pcm));
        timeout(
            Duration::from_secs(5),
            e.transcribe_audio(&wav, "wav", Some("ru")),
        )
        .await
        .ok()
        .and_then(Result::ok)
    };
    if active()
        && let Some(decision) = text.as_deref().and_then(|t| call_decision(phase, t, &wake))
        // Do not let a delayed transcription answer or cancel a different phase.
        && c.phase.compare_exchange(phase, decision, AcqRel, Acquire).is_ok()
        && decision == CONFIRM
    {
        let owner = app.clone();
        let guard = c.clone();
        let _ = tokio::task::spawn_blocking(move || {
            if guard.phase.load(Acquire) == CONFIRM {
                let audio = owner.engine.cached_assistant_phrase(CONFIRM_PHRASE);
                if let Some(audio) = audio {
                    owner.engine.call_announcement(audio, || guard.phase.load(Acquire) == CONFIRM);
                }
            }
        })
        .await;
        let _ = c.phase.compare_exchange(CONFIRM, ACCEPT, AcqRel, Acquire);
    }
}
const CONFIRM_PHRASE: &str = "Хорошо.";

/// Объявление звонка голосом своего ассистента: из кеша сразу, иначе синтез в фоне.
/// Не задерживаем объявление, пока синтезируется «Хорошо».
fn voice_invitation(app: &App, text: &str) -> (Option<Prompt>, Option<JoinHandle<Option<Vec<u8>>>>) {
    let cached = app.engine.cached_assistant_phrase(text);
    let confirm_ready = app.engine.cached_assistant_phrase(CONFIRM_PHRASE).is_some();
    let task = cached.is_none().then(|| {
        let owner = app.clone();
        let text = text.to_owned();
        tokio::task::spawn_blocking(move || owner.engine.assistant_phrase(&text).ok())
    });
    if !confirm_ready {
        let owner = app.clone();
        tokio::task::spawn_blocking(move || { let _ = owner.engine.assistant_phrase(CONFIRM_PHRASE); });
    }
    (cached, task)
}

type Prompt = Vec<u8>;

fn announce(target: App, c: Arc<Call>, audio: Prompt) -> JoinHandle<()> {
    c.announcing.store(true, Release);
    tokio::spawn(async move {
        let guard = c.clone();
        let played = tokio::task::spawn_blocking(move || {
            target.engine.call_announcement(audio, || {
                guard.phase.load(Acquire) == RING && !guard.listening.load(Acquire)
            })
        }).await.unwrap_or(false);
        if played {
            log::info!("Колонки: объявление звонка воспроизведено");
            sleep(Duration::from_millis(450)).await;
        } else if c.phase.load(Acquire) == RING {
            log::warn!("Колонки: не удалось воспроизвести объявление звонка");
        }
        c.announcing.store(false, Release);
    })
}

async fn incoming_call(app: App, mut link: Link) -> io::Result<()> {
    let Some(line) = Line::take(&link.peer.name, RING).filter(|_| !busy(&app)) else {
        return link.send(b"busy".to_vec()).await;
    };
    let start = Instant::now();
    app.engine.leds.set(crate::led::Mode::Alarm);
    let mut next_ring = start;
    let wake = call_wake(&app);
    let (mut local, mut voiced) = voice_invitation(&app, &invitation(&link.peer.name, &wake));
    let mut asked_caller = false;
    let mut received = false;
    let mut prompt = None::<JoinHandle<()>>;
    while start.elapsed() < Duration::from_secs(30) {
        if line.phase() == END || app.timers.is_ringing() || app.store.with(|s| s.dnd()) {
            return Ok(());
        }
        let msg = timeout(Duration::from_secs(4), link.read()).await??;
        if msg == b"prompt" && !received {
            received = true;
            let data = timeout(Duration::from_secs(4), async {
                let mut bytes = Vec::new();
                loop {
                    let b = link.read().await?;
                    if b.is_empty() {
                        break;
                    }
                    if bytes.len() + b.len() > 960012 {
                        return Err(invalid());
                    }
                    bytes.extend(b);
                }
                Ok::<_, io::Error>(bytes)
            })
            .await??;
            if prompt.is_none() && line.phase() == RING && !line.0.listening.load(Acquire) {
                prompt = Some(announce(app.clone(), line.0.clone(), data));
            }
        } else if msg != b"ring" {
            return Err(invalid());
        }
        if line.phase() == ACCEPT {
            if app.timers.is_ringing() || app.engine.music_playing() {
                return Ok(());
            }
            link.send(b"ok".to_vec()).await?;
            return duplex(app, link, line).await;
        }
        // Give the receiving speaker's own assistant priority. If synthesis
        // fails or stalls, ask the caller's assistant while ringing continues.
        if local.is_none() && prompt.is_none() && !asked_caller
            && (voiced.is_none() || start.elapsed() >= Duration::from_secs(8))
        {
            asked_caller = true;
            link.send(format!("wait:{wake}").into_bytes()).await?;
        } else {
            link.send(b"wait".to_vec()).await?;
        }
        if Instant::now() >= next_ring
            && !line.0.listening.load(Acquire)
            && prompt.as_ref().is_none_or(|p| p.is_finished())
            && line.phase() == RING
        {
            if busy(&app) {
                return Ok(());
            }
            app.engine.leds.set(crate::led::Mode::Alarm);
            chime(&app, &line, RINGTONE).await;
            next_ring = Instant::now() + Duration::from_millis(3100);
        }
        if prompt.is_none() && line.phase() == RING && !line.0.listening.load(Acquire) {
            if local.is_none()
                && voiced.as_ref().is_some_and(|t| t.is_finished())
                && let Some(task) = voiced.take()
                && let Ok(Some(bytes)) = task.await
            {
                local = Some(bytes);
            }
            if let Some(audio) = local.take() {
                prompt = Some(announce(app.clone(), line.0.clone(), audio));
            }
        }
    }
    Ok(())
}
async fn dial(app: App, p: Peer, line: Line) -> io::Result<()> {
    let mut link = timeout(Duration::from_secs(4), open(&p, Request::Call)).await??;
    let mut prompt: Option<JoinHandle<ResultMsg<Vec<u8>>>> = None;
    let mut requested = false;
    let mut next_tone = Instant::now();
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(32) {
        if line.phase() == END || app.timers.is_ringing() {
            return Ok(());
        }
        if prompt.as_ref().is_some_and(|p| p.is_finished())
            && let Some(task) = prompt.take()
            && let Ok(Ok(bytes)) = task.await
            && bytes.len() <= 960012
        {
            link.send(b"prompt".to_vec()).await?;
            for b in bytes.chunks(24000) {
                link.send(b.to_vec()).await?;
            }
            link.send(Vec::new()).await?;
        } else {
            link.send(b"ring".to_vec()).await?;
        }
        match timeout(Duration::from_secs(6), link.read())
            .await??
            .as_slice()
        {
            b"ok" => return duplex(app, link, line).await,
            reply if reply == b"wait" || reply.starts_with(b"wait:") => {
                if !requested && reply.starts_with(b"wait:") {
                    requested = true;
                    let wake = reply
                        .strip_prefix(b"wait:")
                        .and_then(|x| std::str::from_utf8(x).ok())
                        .unwrap_or("");
                    let text = invitation(&home().ok_or_else(invalid)?.me.name, wake);
                    let source = app.clone();
                    prompt = Some(tokio::task::spawn_blocking(move || {
                        source.engine.outgoing_note(&text)
                    }));
                }
                if Instant::now() >= next_tone
                    && !app.engine.talking()
                    && !app.engine.player.playing()
                {
                    chime(&app, &line, RINGBACK).await;
                    next_tone = Instant::now() + Duration::from_millis(2900);
                }
                sleep(Duration::from_millis(155)).await;
            }
            _ => return Err(invalid()),
        }
    }
    Ok(())
}
struct CallAudio(App, u64);
impl Drop for CallAudio {
    fn drop(&mut self) {
        let e = &self.0.engine;
        e.mic.unsubscribe(self.1);
        if !e.timers.is_ringing() {
            e.player.interrupt_now();
            e.leds.set(crate::led::Mode::Off);
        }
    }
}
/// Голос в звонок: как в живом разговоре с ассистентом — эхо динамика (голос собеседника)
/// вычитается AEC3 по референсу плеера, фон убирает шумодав, затем речь подтягивается
/// к ровной громкости. Работает в своём потоке, чтобы не тормозить сеть.
fn call_voice(app: App, mic: std::sync::mpsc::Receiver<crate::audio::Frame>) -> std::sync::mpsc::Receiver<Vec<i16>> {
    let (tx, rx) = std::sync::mpsc::sync_channel::<Vec<i16>>(24);
    let spawned = std::thread::Builder::new()
        .name("call-voice".into())
        .stack_size(256 * 1024)
        .spawn(move || {
            let e = &app.engine;
            let mut vp = jarvis_dsp::echo::VoiceProcessor::new();
            let mut agc = jarvis_dsp::agc::Agc::new();
            let mut render = Vec::with_capacity(1024);
            let mut clean = Vec::with_capacity(320);
            let mut out = Vec::with_capacity(320);
            let mut last_gen = 0;
            let mut stats = (0u32, 0.0f32, 0.0f32);
            // старый хвост референса (сигналы вызова) к звонку не относится
            let _ = e.player.take_render(&mut render);
            loop {
                let frame = match mic.recv_timeout(Duration::from_millis(300)) {
                    Ok(f) => f,
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                        if tx.try_send(Vec::new()).is_err_and(|e| matches!(e, std::sync::mpsc::TrySendError::Disconnected(_))) {
                            break;
                        }
                        continue;
                    }
                    Err(_) => break,
                };
                let (generation, playing) = e.player.take_render(&mut render);
                if generation != last_gen {
                    vp.reset_playback();
                    last_gen = generation;
                }
                if !render.is_empty() {
                    vp.feed_render(&render);
                }
                let st = vp.process_capture(&frame, &mut clean, playing);
                agc.process(&clean, &mut out);
                stats.0 += 1;
                stats.1 += st.erle_db;
                stats.2 += agc.gain();
                match tx.try_send(std::mem::take(&mut out)) {
                    Ok(()) | Err(std::sync::mpsc::TrySendError::Full(_)) => {}
                    Err(std::sync::mpsc::TrySendError::Disconnected(_)) => break,
                }
            }
            if stats.0 > 0 {
                let n = stats.0 as f32;
                log::info!(
                    "Колонки: звонок — эхоподавление ERLE ~{:.1} дБ, усиление речи ~{:.1} дБ",
                    stats.1 / n,
                    20.0 * (stats.2 / n).max(1.0).log10()
                );
            }
        });
    if let Err(err) = spawned {
        log::warn!("Колонки: обработка голоса звонка не запустилась: {err}");
    }
    rx
}
async fn duplex(app: App, mut link: Link, line: Line) -> io::Result<()> {
    // Allow a short spoken confirmation of a voice-initiated call to finish.
    for _ in 0..60 {
        if line.phase() == END {
            return Ok(());
        }
        if !app.engine.talking() && !app.engine.player.playing() {
            break;
        }
        sleep(Duration::from_millis(80)).await;
    }
    if busy(&app) {
        return Err(invalid());
    }
    let phase = line.phase();
    if !matches!(phase, ACCEPT | WAIT)
        || line
            .0
            .phase
            .compare_exchange(phase, LIVE, AcqRel, Acquire)
            .is_err()
    {
        return Ok(());
    }
    let e = &app.engine;
    let _source_call = app.plugins.source_interruption(None);
    chime(&app, &line, CONNECTED).await;
    if line.phase() != LIVE || e.timers.is_ringing() {
        return Ok(());
    }
    e.player.start(16000)?;
    // голос собеседника чуть громче обычной речи ассистента (дальше лимитер плеера)
    e.player.set_boost(1.25);
    e.leds.set(crate::led::Mode::Listening);
    let (sub, mic_rx) = e.mic.subscribe(12);
    let _audio = CallAudio(app.clone(), sub);
    let rx = call_voice(app.clone(), mic_rx);
    let (mut r, mut w) = link.socket.split();
    let send = async move {
        let mut last = Instant::now();
        loop {
            if line.phase() != LIVE || e.timers.is_ringing() || e.actively_talking() {
                return Ok::<(), io::Error>(());
            }
            let data = match rx.try_recv() {
                Ok(frame) if !e.mic.is_muted() && !frame.is_empty() => {
                    frame.iter().flat_map(|x| x.to_le_bytes()).collect()
                }
                Ok(_) => vec![],
                Err(_) if last.elapsed() > Duration::from_millis(300) => vec![],
                Err(_) => {
                    sleep(Duration::from_millis(6)).await;
                    continue;
                }
            };
            timeout(Duration::from_secs(1), link.tx.send(&mut w, data)).await??;
            last = Instant::now();
        }
    };
    let recv = async {
        loop {
            let b = timeout(Duration::from_secs(7), link.rx.read(&mut r)).await??;
            if b.is_empty() {
                continue;
            }
            if b.len() % 2 != 0 || e.timers.is_ringing() {
                return Err::<(), _>(invalid());
            }
            let pcm: Vec<_> = b
                .chunks_exact(2)
                .map(|x| i16::from_le_bytes([x[0], x[1]]))
                .collect();
            e.player.write_live(&pcm).map_err(|_| invalid())?;
        }
    };
    tokio::select! {r=send=>r,r=recv=>r,_=sleep(Duration::from_secs(600))=>Ok(())}
}

// A group chosen explicitly stays together across pause/resume. A one-off
// transfer to another speaker must not become the next local destination.
fn pair_output(op: &str) -> (Output, bool) {
    let output = match op {
        "move" => Output::Remote,
        "left" => Output::Shared(Side::Left),
        "right" => Output::Shared(Side::Right),
        _ => Output::Shared(Side::Both),
    };
    (output, matches!(output, Output::Shared(_)))
}

async fn route(app: &App, p: &Peer, op: &str) -> ResultMsg<String> {
    let _guard = EDIT.lock().await;
    if call().is_some() || app.timers.is_ringing() {
        return Err(BUSY.into());
    }
    if current().is_some_and(|g| g.cfg.host.is_some() && g.peers.load(Acquire) > 0
        && !(op == "move" && app.engine.music.state().playing && g.cfg.partner.as_ref() == Some(&p.who.id))) {
        return Err("Сначала выйдите из группы".into());
    }
    let (output, sticky) = pair_output(op);
    if let Some(g) = current().filter(|g| {
        g.cfg.host.is_none() && g.active_partners().iter().any(|id| id == &p.who.id)
            && g.active_partners().len() == 1
            && g.peers.load(Acquire) > 0
    }) {
        if sticky {
            g.sticky.store(true, Release);
        }
        g.set_output(app, output).map_err(|_| LOST)?;
        return Ok(match op {
            "move" => "Звук перенесён",
            "both" => "Обе колонки подключены",
            _ => "Стереопара подключена",
        }.into());
    }
    let key = random().map_err(|_| LOST)?;
    let old = current().map(|g| g.config());
    let cfg = Config {
        host: None,
        key,
        side: output.side(),
        delay: old.as_ref().map_or(0, |g| g.delay),
        remote_only: output == Output::Remote,
        local_only: false,
        partner: Some(p.who.id.clone()),
        partners: Vec::new(),
        sticky,
        sync_volume: home().is_some_and(|h| h.sync_volume),
    };
    request(p, Request::Ping, &[]).await?;
    install(app, Some(cfg), true).map_err(|_| LOST)?;
    let result = request(p, Request::Listen(key), &[]).await;
    if result.is_ok() {
        for _ in 0..45 {
            if current().is_some_and(|g| g.peers.load(Acquire) > 0) {
                if home().is_some_and(|h| h.sync_volume) {
                    let _ = timeout(
                        Duration::from_secs(3),
                        request(p, Request::SetSyncVolume { key, enabled: true }, &[]),
                    )
                    .await;
                }
                return Ok(match op {
                    "move" => "Звук перенесён",
                    "both" => "Обе колонки подключены",
                    _ => "Стереопара подключена",
                }
                .into());
            }
            sleep(Duration::from_millis(100)).await;
        }
        let _ = request(p, Request::Leave(key), &[]).await;
    }
    let _ = install(app, old.clone(), true);
    if let Some(prev) = old.filter(|g| g.host.is_none() && g.all_partners().iter().any(|id| id == &p.who.id)) {
        let _ = request(p, Request::Listen(prev.key), &[]).await;
    }
    Err(result.err().unwrap_or_else(|| LOST.into()))
}
// Scoped to this request only. Concurrent local player actions must never
// inherit an explicit destination through a global "last speaker" flag.
tokio::task_local! { static ADDRESSED_PLAY: (); }

async fn start_music(app: &App, text: &str) -> ResultMsg<String> {
    ADDRESSED_PLAY.scope((), start_at_destination(app, text)).await
}

async fn start_at_destination(app: &App, text: &str) -> ResultMsg<String> {
    let music = &app.engine.music;
    let host = &app.engine.host;
    let query = music_query(text);
    if query.is_empty() {
        if !music.state().playing { music.start_default(host).await?; }
        return Ok(MUSIC_ON.into());
    }
    let source = (query == "моя волна").then_some("yandex-music");
    let reply = music.play_with_source(host, query, source, false).await;
    if reply.starts_with("Не получилось") { Err(reply) } else { Ok(reply) }
}

async fn play_paired(app: &App, partner: &str, destination: Destination, query: &str) -> ResultMsg<String> {
    if query.chars().count() > 300 || query.chars().any(char::is_control) { return Err("Слишком длинная команда.".into()); }
    let _guard = EDIT.try_lock().map_err(|_| BUSY)?;
    let group = current().filter(|g| g.cfg.host.is_none()
        && g.cfg.partner.as_deref() == Some(partner)).ok_or(LOST)?;
    if call().is_some() || app.timers.is_ringing() || app.engine.is_alarm_streaming() {
        return Err(BUSY.into());
    }
    let previous = *group.output.lock().unwrap();
    let output = destination.output(previous);
    if output != Output::Local {
        if !group.can_share() { return Err(LOST.into()); }
        let peer = paired_lead(&group)?;
        request(&peer, Request::PrepareListener, &[]).await?;
    }
    if output != previous { group.set_output(app, output).map_err(|_| LOST)?; }
    let result = start_music(app, query).await;
    if result.is_err() && output != previous {
        group.set_output(app, previous).map_err(|_| LOST)?;
    }
    result
}

fn paired_lead(group: &Group) -> ResultMsg<Peer> {
    peers().into_iter().find(|p| group.cfg.partner.as_ref() == Some(&p.who.id)
        && p.seen.elapsed() < Duration::from_secs(20)).ok_or_else(|| LOST.into())
}

fn starts_local_session(op: &str, queued: bool) -> bool {
    !queued && ADDRESSED_PLAY.try_with(|_| ()).is_err() && matches!(op,
        "play" | "play_id" | "play_liked" | "play_playlist" | "play_album" |
        "resume_saved" | "propose" | "queue_play" | "resume" | "start")
}

/// Колонка вышла из группы ради своей музыки. Её убираем из списка: слушать она уже перестала,
/// и вернуть её может только новое приглашение, а не смена вывода на ведущей.
fn after_release(partners: Vec<String>, id: &str, output: Output) -> (Vec<String>, Output, bool) {
    let left: Vec<String> = partners.into_iter().filter(|x| x != id).collect();
    if left.is_empty() {
        (left, Output::Local, output == Output::Remote)
    } else {
        (left, output, false)
    }
}

fn should_return_local(output: Output, sticky: bool) -> bool {
    output == Output::Remote || (!sticky && output != Output::Local)
}

pub(crate) async fn local_start(op: &str, queued: bool) -> ResultMsg<()> {
    if !starts_local_session(op, queued) { return Ok(()); }
    let Some(group) = current().filter(|g| !g.active_partners().is_empty()) else { return Ok(()) };
    if group.cfg.host.is_none() {
        let _guard = EDIT.lock().await;
        if let Some(active) = current().filter(|g| g.cfg.host.is_none() && !g.active_partners().is_empty()) {
            let mut out = active.output.lock().unwrap();
            if should_return_local(*out, active.sticky.load(Acquire)) {
                *out = Output::Local;
                drop(out);
                active.sticky.store(false, Release);
            }
        }
    } else if follower_active() || receiving() {
        let _ = detach_follower_to_local().await;
    }
    Ok(())
}

pub(crate) async fn detach_follower_to_local() -> bool {
    let Some(group) = current().filter(|g| g.cfg.host.is_some() && !g.is_detached()) else {
        return false;
    };
    detach_follower_local();
    let lead = paired_lead(&group).ok().or_else(|| {
        let host_ip = group.cfg.host?;
        peers()
            .into_iter()
            .find(|p| p.ip == host_ip && p.seen.elapsed() < Duration::from_secs(20))
    });
    if let Some(lead) = lead {
        // Best-effort release: even if the lead went offline, this speaker stays independent locally.
        let _ = timeout(Duration::from_secs(2), request(&lead, Request::ReleaseListener, &[])).await;
    }
    true
}

pub(crate) async fn start_from_panel(app: &App) -> ResultMsg<()> {
    app.engine.music.start_default(&app.plugins).await
}

const MUSIC_ON: &str = "Музыка включена.";

/// Пометка в журнале и ответ в переписке, когда просьба ушла Алисе.
pub const ASKED_ALICE: &str = "Попросил Алису включить музыку.";

/// «Включи музыку». Если музыку включает Алиса, на просьбу голосом ответ пустой: Алиса слышит её как
/// свою команду и отвечает сама. Разговор на это время не держим, а если музыка так и не заиграла,
/// говорим об этом отдельно (#159).
async fn start_by_request(app: &App, aloud: bool) -> ResultMsg<String> {
    if !app.engine.music.start_default_as(&app.plugins, aloud).await? {
        return Ok(MUSIC_ON.into());
    }
    if !aloud {
        return Ok(ASKED_ALICE.into());
    }
    tokio::spawn(app.engine.clone().watch_alice_start());
    Ok(String::new())
}

async fn play_at(app: &App, p: &Peer, together: bool, query: &str) -> ResultMsg<String> {
    let here = home().is_some_and(|h| h.me.id == p.who.id);
    let group = current();
    let listener = group.as_ref().is_some_and(|g| g.cfg.host.is_some());
    let destination = Destination::from_request(here, listener, together);
    log::info!("Колонки: адрес воспроизведения {destination:?}, команда с приёмника: {listener}");
    if let Some(group) = group.as_ref().filter(|g| g.cfg.partner.is_some() &&
        (here || g.cfg.partner.as_ref() == Some(&p.who.id))) {
        if listener {
            let lead = paired_lead(group)?;
            return request(&lead, Request::Play { destination, query: query.into() }, &[]).await;
        }
        let partner = group.cfg.partner.as_deref().ok_or(LOST)?;
        return play_paired(app, partner, destination, query).await;
    }
    if here {
        if let Some(g) = group.filter(|g| g.cfg.host.is_none()) {
            g.set_output(app, Output::Local).map_err(|_| LOST)?;
        }
    } else {
        route(app, p, if together { "both" } else { "move" }).await?;
    }
    start_music(app, query).await
}

const NOTE_CAPABILITY: &str = "note-text-v1";
const NEED_AUDIO: &str = "note-audio-required";
static NOTE_RENDER: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn note_phrase(sender: &str, text: &str) -> String {
    format!("Вам сообщение от {}. {}", sender_from(sender), text.trim())
}

async fn play_note(app: App, bytes: Vec<u8>) -> ResultMsg<String> {
    let (started, rx) = tokio::sync::oneshot::channel();
    let playback = tokio::task::spawn_blocking(move || app.engine.incoming_note(&bytes, started));
    match rx.await {
        Ok(()) => Ok("Воспроизведение начато".into()),
        Err(_) => playback.await.map_err(|_| BUSY.to_string())?.map(|_| "Сообщение воспроизведено".into()),
    }
}

async fn send_note<SendFuture, RenderFuture>(
    mode: NoteVoice, capability: &str, text: &str,
    send: impl Fn(Request, Vec<u8>) -> SendFuture,
    render: impl FnOnce() -> RenderFuture,
) -> ResultMsg<()>
where
    SendFuture: std::future::Future<Output = ResultMsg<String>>,
    RenderFuture: std::future::Future<Output = ResultMsg<Vec<u8>>>,
{
    if mode == NoteVoice::Auto && capability == NOTE_CAPABILITY {
        match send(Request::SpeakNote(text.trim().into()), vec![]).await {
            Err(e) if e == NEED_AUDIO => {}
            other => return other.map(|_| ()),
        }
    }
    let bytes = render().await?;
    send(Request::Note(bytes.len()), bytes).await.map(|_| ())
}

/// Объявление на все колонки дома, кроме этой. Колонки слушают его одновременно.
/// Запись для колонок без озвучки текста делается один раз и уходит всем таким колонкам.
async fn message_all(app: App, text: &str) -> ResultMsg<String> {
    let text = text.trim();
    if text.is_empty() {
        return Err("Повторите команду с текстом объявления.".into());
    }
    if text.chars().count() > 220 {
        return Err("Введите до 220 символов".into());
    }
    let h = home().ok_or(LOST)?;
    let (targets, extra) = broadcast_targets(&h.me.id, peers());
    if targets.is_empty() {
        return Err(NOBODY.into());
    }
    let record: Arc<tokio::sync::Mutex<Option<ResultMsg<Vec<u8>>>>> = Arc::default();
    let mut tasks = Vec::with_capacity(targets.len());
    for p in targets {
        let name = p.who.name.clone();
        let (app, record, voice) = (app.clone(), record.clone(), h.note_voice);
        let (text, phrase) = (text.to_owned(), note_phrase(&h.me.name, text));
        let task = tokio::spawn(async move {
            let capability = if p.text_notes { NOTE_CAPABILITY } else { "" };
            send_note(voice, capability, &text, |req, bytes| {
                let target = &p;
                async move { request(target, req, &bytes).await }
            }, move || async move {
                let mut slot = record.lock().await;
                if slot.is_none() {
                    let made = tokio::task::spawn_blocking(move || app.engine.outgoing_note(&phrase))
                        .await
                        .map_err(|_| "Ошибка синтеза".to_string())
                        .and_then(|r| r.map_err(|_| {
                            "Не удалось озвучить сообщение. Проверьте голос ассистента.".to_string()
                        }));
                    *slot = Some(made);
                }
                (*slot).clone().unwrap_or_else(|| Err("Ошибка синтеза".into()))
            }).await
        });
        tasks.push((name, task));
    }
    // Каждая колонка сама ограничена по времени; общий срок не даёт ответу зависнуть.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    let mut results = Vec::with_capacity(tasks.len());
    for (name, mut task) in tasks {
        let result = match tokio::time::timeout_at(deadline, &mut task).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(LOST.to_string()),
            Err(_) => {
                task.abort();
                Err(LOST.to_string())
            }
        };
        results.push((name, result));
    }
    results.extend(extra.into_iter().map(|name| (name, Err(TOO_MANY.to_string()))));
    let done = results.iter().filter(|(_, r)| r.is_ok()).count();
    log::info!("ЯДОМ: объявление для всех колонок, передано {done} из {}", results.len());
    let answer = broadcast_summary(text, &results);
    if done > 0 { Ok(answer) } else { Err(answer) }
}

async fn execute(app: App, p: Peer, op: &str, text: &str) -> ResultMsg<String> {
    if p.seen.elapsed() > Duration::from_secs(20) {
        return Err(LOST.into());
    }
    match op {
        "ping" => request(&p, Request::Ping, &[]).await.map(|_| "На связи".into()),
        "check_audio" => {
            let _guard = EDIT.try_lock().map_err(|_| BUSY)?;
            let Some(group) = current().filter(|g| !busy(&app)
                && g.cfg.partner.as_ref() == Some(&p.who.id) && g.can_share()) else {
                return Err("Для проверки остановите музыку и выберите подключённую колонку".into());
            };
            let side = match text {
                "left" => Side::Left,
                "right" => Side::Right,
                _ => group.output.lock().unwrap().side(),
            };
            let check = async {
                sleep(Duration::from_millis(1500)).await;
                request(&p, Request::AudioStatus, &[]).await
            };
            let (played, status) = tokio::join!(
                CHANNEL_CHECK.scope(side, crate::mp3_stream::check_channels(&app.data_dir)), check);
            played?;
            if status?.as_str() != "playing" {
                return Err("Вторая колонка не подтвердила вывод звука".into());
            }
            Ok("Вторая колонка подтвердила вывод звука".into())
        }
        "schedule" => {
            voice::clear_prompt();
            if let Some(q)=voice::ask(&p,text,&app.store.now()){ return Ok(q); }
            let answer=if home().is_some_and(|h|h.me.id==p.who.id) {
                create_schedule(&app,text)?
            } else {
                request(&p,Request::Schedule(text.into()),&[]).await?
            };
            Ok(format!("На колонке «{}». {answer}",p.who.name))
        }
        "message" => {
            if text.trim().is_empty() {
                return Err(format!("Повторите команду с текстом сообщения для колонки «{}».", p.who.name));
            }
            if text.chars().count() > 220 {
                return Err("Введите до 220 символов".into());
            }
            let h = home().ok_or(LOST)?;
            // The authenticated discovery ping already negotiated text support.
            let capability = if p.text_notes { NOTE_CAPABILITY } else { "" };
            send_note(h.note_voice, capability, text, |req, bytes| {
                let target = &p;
                async move { request(target, req, &bytes).await }
            }, || async {
                let phrase = note_phrase(&h.me.name, text);
                tokio::task::spawn_blocking(move || app.engine.outgoing_note(&phrase))
                    .await.map_err(|_| "Ошибка синтеза")?
                    .map_err(|_| "Не удалось озвучить сообщение. Проверьте голос ассистента.".to_string())
            }).await?;
            Ok(delivered(text))
        }
        "message_all" => message_all(app, text).await,
        "call" => {
            if app.timers.is_ringing() || app.engine.music_playing() || receiving() {
                return Err("Остановите музыку или сигнал".into());
            }
            request(&p, Request::Ping, &[]).await?;
            let line = Line::take(&p.who.name, WAIT).ok_or(BUSY)?;
            tokio::spawn(async move {
                let _ = timeout(Duration::from_secs(650), dial(app, p, line)).await;
            });
            Ok("Звоню".into())
        }
        "unpair" => {
            let Some(g) = current() else {
                return Ok("Стереопара сейчас не включена.".into());
            };
            let msg = if g.cfg.host.is_some() {
                detach_follower_to_local().await;
                "Стереопара отключена.".into()
            } else {
                disconnect(&app).await?
            };
            Ok(msg)
        }
        "both_only" => {
            let snap = crate::web::apply_bridge_output_command(
                &app.store,
                &app.plugins,
                &serde_json::json!({ "target": "all" }),
            )
            .await?;
            let label = snap["active_label"].as_str().unwrap_or("Все колонки");
            Ok(format!("Звук теперь играет на: {label}."))
        }
        "left" | "right" | "move" => route(&app, &p, op).await,
        "both" | "play" | "play_there" => play_at(&app, &p, op != "play_there", text).await,
        _ => Err("Неизвестная команда".into()),
    }
}

pub(crate) async fn forward_media(op: &str) -> bool {
    let Some(g) = current().filter(|g| g.cfg.host.is_some() && g.peers.load(Acquire) > 0) else {
        return false;
    };
    let lead = paired_lead(&g).ok().or_else(|| {
        let host_ip = g.cfg.host?;
        peers()
            .into_iter()
            .find(|p| p.ip == host_ip && p.seen.elapsed() < Duration::from_secs(20))
    });
    if let Some(lead) = lead {
        match timeout(
            Duration::from_secs(3),
            request(&lead, Request::Media { key: g.cfg.key, op: op.to_string() }, &[]),
        )
        .await
        {
            Ok(Ok(_)) => log::info!("Стереопара: команда {op} передана ведущей колонке «{}»", lead.who.name),
            Ok(Err(e)) => log::info!("Стереопара: команда {op} не принята ведущей колонкой: {e}"),
            Err(_) => log::info!("Стереопара: тайм-аут передачи команды {op} ведущей колонке"),
        }
    } else {
        log::info!("Стереопара: ведущая колонка недоступна для команды {op}");
    }
    true
}

pub(crate) fn physical_snapshot() -> Value {
    let local_name = home()
        .map(|h| h.me.name)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Колонка".into());
    let g = current();
    let live_peers = peers();
    let is_follower = g
        .as_ref()
        .is_some_and(|g| g.cfg.host.is_some() && !g.is_detached() && g.peers.load(Acquire) > 0);
    let lead_name: Option<String> = if is_follower {
        g.as_ref().and_then(|g| {
            g.cfg
                .partner
                .as_deref()
                .and_then(|pid| live_peers.iter().find(|p| p.who.id == pid))
                .or_else(|| g.cfg.host.and_then(|ip| live_peers.iter().find(|p| p.ip == ip)))
                .map(|p| p.who.name.clone())
                .or_else(|| Some("Ведущая колонка".into()))
        })
    } else {
        None
    };
    let (local_active, active_ids, stereo_side, stereo_partner_id): (bool, Vec<String>, &str, Option<String>) =
        match g.as_ref() {
            Some(g) if g.cfg.host.is_none() => {
                let out = *g.output.lock().unwrap();
                let active_peers = if out != Output::Local && g.peers.load(Acquire) > 0 {
                    g.active_partners()
                } else {
                    Vec::new()
                };
                let (side, partner_id) = if out == Output::Remote || out == Output::Local || active_peers.is_empty() {
                    ("off", None)
                } else if active_peers.len() == 1 {
                    let s = match out {
                        Output::Shared(Side::Left) => "left",
                        Output::Shared(Side::Right) => "right",
                        _ => "both",
                    };
                    (s, Some(active_peers[0].clone()))
                } else {
                    ("both", None)
                };
                (out != Output::Remote, active_peers, side, partner_id)
            }
            _ => (true, Vec::new(), "off", None),
        };
    let mut has_online_peer = false;
    let peer_rows: Vec<Value> = live_peers
        .into_iter()
        .map(|p| {
            let online = p.seen.elapsed().as_secs() < 20;
            if online {
                has_online_peer = true;
            }
            let active = online && active_ids.iter().any(|id| id == &p.who.id);
            json!({
                "id": p.who.id,
                "name": p.who.name,
                "model": p.who.model,
                "online": online,
                "active": active,
            })
        })
        .collect();
    let (sync_volume, output_order) = home()
        .map(|h| (h.sync_volume, h.output_order))
        .unwrap_or_default();
    let local_model = crate::hardware::station_model().id;
    json!({
        "local_name": local_name,
        "model": local_model,
        "local_active": local_active,
        "is_follower": is_follower,
        "lead_name": lead_name,
        "stereo_side": stereo_side,
        "stereo_partner_id": stereo_partner_id,
        "sync_volume": sync_volume,
        "output_order": output_order,
        "can_stereo": !is_follower && has_online_peer,
        "active_peers": active_ids,
        "peers": peer_rows,
    })
}

/// Плагин сам управляет виртуальными узлами. Обратный RPC к нему здесь
/// заблокировал бы клиента, который ждёт ответа на outputs.set.
pub(crate) async fn set_plugin_outputs(params: &Value) -> ResultMsg<Value> {
    let app = app().ok_or_else(|| LOST.to_string())?;
    crate::web::apply_output_command(&app.store, None, params).await?;
    Ok(physical_snapshot())
}

pub(crate) async fn set_output_order(raw: &[String]) -> ResultMsg<Value> {
    let app = app().ok_or_else(|| LOST.to_string())?;
    let order = sanitize_output_order(raw);
    let _guard = EDIT.lock().await;
    let mut h = home().ok_or_else(|| LOST.to_string())?;
    h.output_order = order;
    save(&app, &h).map_err(|_| LOST.to_string())?;
    if let Some(n) = NET.lock().unwrap().as_mut() {
        n.home.output_order = h.output_order;
    }
    Ok(physical_snapshot())
}

pub(crate) async fn disconnect_group(app: &App) -> ResultMsg<String> {
    disconnect(app).await
}

pub(crate) async fn disconnect_current() -> ResultMsg<String> {
    let app = app().ok_or_else(|| LOST.to_string())?;
    disconnect(&app).await
}

pub(crate) async fn apply_sync_volume_current(enabled: bool) -> ResultMsg<()> {
    let app = app().ok_or_else(|| LOST.to_string())?;
    apply_sync_volume_setting(&app, enabled).await
}

pub(crate) async fn set_stereo_mode(partner_id: &str, mode: &str) -> ResultMsg<Value> {
    let app = app().ok_or_else(|| LOST.to_string())?;
    if mode == "off" {
        if current().is_some_and(|g| g.cfg.host.is_some()) {
            disconnect(&app).await?;
            return Ok(physical_snapshot());
        }
        return set_physical_outputs(true, &[]).await;
    }
    let side = match mode {
        "left" => Side::Left,
        "right" => Side::Right,
        "both" => Side::Both,
        _ => return Err("Выберите режим стереопары.".into()),
    };
    let online_peers: Vec<Peer> = peers()
        .into_iter()
        .filter(|p| p.seen.elapsed() < Duration::from_secs(20))
        .collect();
    let pid = partner_id.trim();
    let partner = if !pid.is_empty() {
        online_peers
            .into_iter()
            .find(|p| p.who.id == pid)
            .ok_or_else(|| "Эта колонка сейчас не в сети.".to_string())?
    } else if online_peers.len() == 1 {
        online_peers.into_iter().next().unwrap()
    } else {
        return Err("Выберите вторую колонку для стереопары.".into());
    };

    let _guard = EDIT.lock().await;
    if call().is_some() || app.timers.is_ringing() {
        return Err(BUSY.into());
    }
    if current().is_some_and(|g| g.cfg.host.is_some() && g.peers.load(Acquire) > 0) {
        return Err("Сначала отключите ведомый режим.".into());
    }
    if let Some(g) = current().filter(|g| {
        g.cfg.host.is_none()
            && g.peers.load(Acquire) > 0
            && g.active_partners().iter().any(|id| id == &partner.who.id)
    }) {
        let prev_ids = g.active_partners();
        let known = peers();
        for rid in prev_ids.into_iter().filter(|id| id != &partner.who.id) {
            if let Some(p) = known.iter().find(|x| x.who.id == rid) {
                let _ = request(p, Request::Leave(g.cfg.key), &[]).await;
            }
        }
        g.set_partners(&app, vec![partner.who.id.clone()])
            .map_err(|_| LOST.to_string())?;
        g.set_output(&app, Output::Shared(side))
            .map_err(|_| LOST.to_string())?;
        return Ok(physical_snapshot());
    }

    request(&partner, Request::Ping, &[]).await?;
    let key = random().map_err(|_| LOST.to_string())?;
    let old = current().map(|g| g.config());
    let sync_vol = home().is_some_and(|h| h.sync_volume);
    let cfg = Config {
        host: None,
        key,
        side,
        delay: old.as_ref().map_or(0, |g| g.delay),
        remote_only: false,
        local_only: false,
        partner: Some(partner.who.id.clone()),
        partners: Vec::new(),
        sticky: true,
        sync_volume: sync_vol,
    };
    install(&app, Some(cfg), true).map_err(|_| LOST.to_string())?;
    let result = request(&partner, Request::Listen(key), &[]).await;
    if result.is_ok() {
        let mut connected = false;
        for _ in 0..45 {
            if current().is_some_and(|g| g.peers.load(Acquire) >= 1) {
                connected = true;
                break;
            }
            sleep(Duration::from_millis(100)).await;
        }
        if connected {
            if let Some(prev) = old.filter(|g| g.host.is_none()) {
                let known = peers();
                for rid in prev.all_partners().into_iter().filter(|id| id != &partner.who.id) {
                    if let Some(p) = known.iter().find(|x| x.who.id == rid) {
                        let _ = request(p, Request::Leave(prev.key), &[]).await;
                    }
                }
            }
            if sync_vol {
                let _ = timeout(
                    Duration::from_secs(3),
                    request(&partner, Request::SetSyncVolume { key, enabled: true }, &[]),
                )
                .await;
            }
            return Ok(physical_snapshot());
        }
        let _ = request(&partner, Request::Leave(key), &[]).await;
    }
    let _ = install(&app, old, true);
    Err(result.err().unwrap_or_else(|| LOST.into()))
}

pub(crate) async fn set_physical_outputs(play_local: bool, peer_ids: &[String]) -> ResultMsg<Value> {
    let app = app().ok_or_else(|| LOST.to_string())?;
    let _guard = EDIT.lock().await;
    let mut next_ids: Vec<String> = Vec::new();
    for raw in peer_ids {
        let id = raw.trim();
        if !id.is_empty() && !next_ids.iter().any(|x| x == id) {
            next_ids.push(id.to_string());
        }
    }
    if next_ids.len() > 8 {
        return Err("Одновременно можно подключить до 8 колонок в доме.".into());
    }
    if call().is_some() || app.timers.is_ringing() {
        return Err(BUSY.into());
    }
    if next_ids.is_empty() {
        let old = current().filter(|g| g.cfg.host.is_none());
        if let Some(g) = old {
            let old_key = g.cfg.key;
            let old_partners = g.active_partners();
            if !old_partners.is_empty() {
                install(&app, None, true).map_err(|_| LOST.to_string())?;
                let live_peers = peers();
                for pid in old_partners {
                    if let Some(p) = live_peers.iter().find(|x| x.who.id == pid) {
                        let _ = request(p, Request::Leave(old_key), &[]).await;
                    }
                }
            } else {
                g.set_output(&app, Output::Local).map_err(|_| LOST.to_string())?;
                g.sticky.store(false, Release);
            }
        }
        let snap = physical_snapshot();
        return Ok(snap);
    }

    if current().is_some_and(|g| g.cfg.host.is_some() && g.peers.load(Acquire) > 0) {
        return Err("Сначала выйдите из группы на ведущей колонке.".into());
    }

    let known = peers();
    let mut target_peers = Vec::with_capacity(next_ids.len());
    for id in &next_ids {
        let Some(peer) = known.iter().find(|p| p.who.id == *id) else {
            return Err(LOST.into());
        };
        if peer.seen.elapsed() >= Duration::from_secs(20) {
            return Err(format!("Колонка «{}» сейчас не в сети.", peer.who.name));
        }
        target_peers.push(peer.clone());
    }

    if let Some(g) = current().filter(|g| g.cfg.host.is_none()) {
        let prev_ids = g.active_partners();
        let prev_out = *g.output.lock().unwrap();
        let desired_output = if !play_local {
            Output::Remote
        } else if next_ids.len() == 1
            && prev_ids == next_ids
            && matches!(prev_out, Output::Shared(Side::Left | Side::Right))
        {
            prev_out
        } else {
            Output::Shared(Side::Both)
        };
        let to_add: Vec<Peer> = target_peers
            .iter()
            .filter(|p| !prev_ids.iter().any(|id| id == &p.who.id))
            .cloned()
            .collect();
        let to_remove: Vec<String> = prev_ids
            .iter()
            .filter(|id| !next_ids.iter().any(|nid| nid == *id))
            .cloned()
            .collect();

        if !to_add.is_empty() {
            let mut invited = Vec::new();
            for p in &to_add {
                if let Err(err) = request(p, Request::Ping, &[]).await {
                    for inv in &invited {
                        let _ = request(inv, Request::Leave(g.cfg.key), &[]).await;
                    }
                    return Err(err);
                }
                if let Err(err) = request(p, Request::Listen(g.cfg.key), &[]).await {
                    for inv in &invited {
                        let _ = request(inv, Request::Leave(g.cfg.key), &[]).await;
                    }
                    return Err(err);
                }
                invited.push(p.clone());
            }
            let expected = next_ids.len();
            let mut connected = false;
            for _ in 0..45 {
                if current().is_some_and(|cur| Arc::ptr_eq(&cur, &g) && cur.peers.load(Acquire) >= expected) {
                    connected = true;
                    break;
                }
                sleep(Duration::from_millis(100)).await;
            }
            if !connected {
                for inv in &invited {
                    let _ = request(inv, Request::Leave(g.cfg.key), &[]).await;
                }
                return Err(LOST.into());
            }
        }
        for rid in &to_remove {
            if let Some(p) = known.iter().find(|x| x.who.id == *rid) {
                let _ = request(p, Request::Leave(g.cfg.key), &[]).await;
            }
        }
        g.set_output(&app, desired_output).map_err(|_| LOST.to_string())?;
        g.set_partners(&app, next_ids).map_err(|_| LOST.to_string())?;
        let snap = physical_snapshot();
        return Ok(snap);
    }

    // Fresh multi-partner lead group.
    for p in &target_peers {
        request(p, Request::Ping, &[]).await?;
    }
    let key = random().map_err(|_| LOST.to_string())?;
    let old = current().map(|g| g.config());
    let sync_vol = home().is_some_and(|h| h.sync_volume);
    let cfg = Config {
        host: None,
        key,
        side: Side::Both,
        delay: old.as_ref().map_or(0, |g| g.delay),
        remote_only: !play_local,
        local_only: false,
        partner: next_ids.first().cloned(),
        partners: next_ids.iter().skip(1).cloned().collect(),
        sticky: true,
        sync_volume: sync_vol,
    };
    install(&app, Some(cfg), true).map_err(|_| LOST.to_string())?;
    let mut invited: Vec<Peer> = Vec::new();
    for p in &target_peers {
        if let Err(err) = request(p, Request::Listen(key), &[]).await {
            for inv in &invited {
                let _ = request(inv, Request::Leave(key), &[]).await;
            }
            let _ = install(&app, old.clone(), true);
            return Err(err);
        }
        invited.push(p.clone());
    }
    let mut ok = false;
    for _ in 0..45 {
        if current().is_some_and(|g| g.peers.load(Acquire) >= target_peers.len()) {
            ok = true;
            break;
        }
        sleep(Duration::from_millis(100)).await;
    }
    if !ok {
        for inv in &invited {
            let _ = request(inv, Request::Leave(key), &[]).await;
        }
        let _ = install(&app, old.clone(), true);
        return Err(LOST.into());
    }
    if sync_vol {
        for p in &target_peers {
            let _ = timeout(
                Duration::from_secs(3),
                request(p, Request::SetSyncVolume { key, enabled: true }, &[]),
            )
            .await;
        }
    }
    let snap = physical_snapshot();
    Ok(snap)
}

fn snapshot() -> Value {
    let Some(h) = home() else { return json!({}) };
    let share = app().map(|app| library::status(&app, &h));
    let list = peers()
        .into_iter()
        .map(|p| json!({"id":p.who.id,"name":p.who.name,"online":p.seen.elapsed().as_secs()<20,"panel":panel_url(p.ip,p.who.panel_port)}))
        .collect::<Vec<_>>();
    let call=call().map(|c|json!({"name":c.name,"phase":match c.phase.load(Acquire){RING=>"incoming",LIVE=>"live",END=>"ending",_=>"waiting"}}));
    json!({"name":h.me.name,"note_voice":h.note_voice,"sync_volume":h.sync_volume,"wake_arb":h.wake_arb,"wake":app().as_ref().map(call_wake),"linked":h.key.is_some(),"auto":h.auto,"peers":list,"call":call,"audio":state(),"share":share,
        "moved":current().is_some_and(|g|*g.output.lock().unwrap()==Output::Remote)})
}
pub async fn status() -> Response {
    reply(StatusCode::OK, snapshot())
}
pub async fn action(State(app): State<App>, Json(v): Json<Value>) -> Response {
    let op = v["op"].as_str().unwrap_or("");
    let text = v["text"].as_str().unwrap_or("").trim();
    let mut result = String::new();
    match op {
        "password" => {
            let hash = app.store.with(|s| s.password_hash.clone());
            if !crate::web::auth::verify(text.to_owned(), hash).await {
                return bad("Неверный пароль панели");
            }
            if !adopt_password(&app, text.to_owned(), true).await {
                return bad("Не удалось объединить колонки");
            }
        }
        "sync_facts" | "sync_characters" | "note_voice" | "name" | "create" | "join" | "unlink" => {
            let _guard = EDIT.lock().await;
            let mut net = NET.lock().unwrap();
            let Some(n) = net.as_mut() else {
                return bad("Сеть недоступна");
            };
            let mut h = n.home.clone();
            if matches!(op, "sync_facts" | "sync_characters") {
                match library::configure(&app.store, n, &v, op, text) {
                    Ok(share) => h.share = share,
                    Err(error) => return bad(error),
                }
            } else if op == "note_voice" {
                h.note_voice = match text {
                    "auto" => NoteVoice::Auto,
                    "sender" => NoteVoice::Sender,
                    _ => return bad("Выберите способ озвучки"),
                };
            } else if op == "name" {
                h.me.name = text.split_whitespace().collect::<Vec<_>>().join(" ");
                if !valid(&h.me) {
                    return bad("Используйте буквы, цифры и дефис, до 32 символов");
                }
            } else {
                h.hints.clear();
                h.key = match op {
                    "create" if h.key.is_none() => random().ok(),
                    "join" if h.key.is_none() => {
                        let mut key = [0; 16];
                        if hex::decode_to_slice(text, &mut key).is_err() {
                            return bad("Нужен код дома с другой колонки");
                        }
                        Some(key)
                    }
                    "unlink" => None,
                    _ => return bad("Сначала выйдите из текущего дома"),
                };
                if h.key.is_none() && op != "unlink" {
                    return bad("Не удалось создать дом");
                }
                h.auto = false;
                h.left = op == "unlink";
                h.share = None;
            }
            if save(&app, &h).is_err() {
                return bad("Ошибка записи");
            }
            rekey(&app, n, h);
        }
        "code" => {
            let Some(k) = home().and_then(|h| h.key) else {
                return bad("Сначала создайте дом");
            };
            return reply(StatusCode::OK, json!({"code":hex::encode(k)}));
        }
        "answer" | "end" => {
            let Some(c) = call() else {
                return bad("Звонок завершён");
            };
            if op == "end" {
                c.phase.store(END, Release)
            } else if c
                .phase
                .compare_exchange(RING, ACCEPT, AcqRel, Acquire)
                .is_err()
            {
                return bad("Нет входящего звонка");
            }
        }
        "sync_volume" => {
            let enabled = text == "on" || v["enabled"] == true;
            if let Err(err) = apply_sync_volume_setting(&app, enabled).await {
                return bad(&err);
            }
            result = if enabled {
                "Синхронизация громкости включена".into()
            } else {
                "Синхронизация громкости выключена".into()
            };
        }
        "message_all" => match message_all(app, text).await {
            Ok(answer) => result = answer,
            Err(err) => return bad(&err),
        },
        "wake_arb" => {
            let enabled = text == "on" || v["enabled"] == true;
            if let Err(err) = set_wake_arb(&app, enabled) {
                return bad(&err);
            }
            result = if enabled {
                "Отвечать одной колонкой: включено".into()
            } else {
                "Отвечать одной колонкой: выключено".into()
            };
        }
        "stop" => {
            match disconnect(&app).await {
                Ok(answer)=>result=answer,
                Err(err)=>return bad(&err),
            }
        }
        _ => {
            let Some(p) = peers().into_iter().find(|p| v["id"] == p.who.id) else {
                return bad(LOST);
            };
            match execute(app, p, op, text).await {
                Ok(answer) => result = answer,
                Err(err) => return bad(&err),
            }
        }
    }
    let mut out = snapshot();
    out["answer"] = json!(result);
    reply(StatusCode::OK, out)
}

async fn disconnect(app:&App)->ResultMsg<String> {
            let old = {
                let _guard = EDIT.lock().await;
                let old = current();
                if install(app, None, true).is_err() {
                    return Err("Не удалось отключить трансляцию".into());
                }
                old
            };
            let mut failed = false;
            if let Some(g) = old {
                let live_peers = peers();
                for pid in g.active_partners() {
                    if let Some(p) = live_peers.iter().find(|p| p.who.id == pid)
                        && request(p, Request::Leave(g.cfg.key), &[]).await.is_err()
                    {
                        failed = true;
                    }
                }
            }
            if failed {
                return Ok("Здесь отключено. Вторая колонка недоступна".into());
            }
    Ok("Совместное воспроизведение отключено.".into())
}

fn sender_from(name: &str) -> String {
    if let Some(stem) = name.strip_suffix('а') {
        format!(
            "{stem}{}",
            if stem.ends_with(['ш', 'ж', 'щ', 'ч', 'г', 'к', 'х']) {
                "и"
            } else {
                "ы"
            }
        )
    } else if let Some(stem) = name.strip_suffix('я') {
        format!("{stem}и")
    } else if let Some(stem) = name.strip_suffix(['й', 'ь']) {
        format!("{stem}я")
    } else if name.ends_with(['и', 'у', 'ю', 'о', 'е', 'э', 'ы']) {
        name.to_owned()
    } else {
        format!("{name}а")
    }
}
fn delivered(text: &str) -> String {
    format!("«{}» передано.", text.trim())
}
fn forms(name: &str) -> Vec<String> {
    let s = norm_text(name);
    let mut names = vec![s.clone()];
    let (stem, endings) = if let Some(r) = s.strip_suffix('а') {
        (
            r,
            if r.ends_with(['ш', 'ж', 'щ', 'ч', 'г', 'к', 'х']) {
                ["е", "и", "у"]
            } else {
                ["е", "ы", "у"]
            },
        )
    } else if let Some(r) = s.strip_suffix('я') {
        (r, ["е", "и", "ю"])
    } else if let Some(r) = s.strip_suffix(['й', 'ь']) {
        (r, ["ю", "я", "е"])
    } else {
        (s.as_str(), ["у", "а", "е"])
    };
    names.extend(endings.map(|s| format!("{stem}{s}")));
    if s.ends_with('а') {
        names.push(format!("{stem}ой"))
    }
    if s.ends_with('я') || stem.ends_with(['ш', 'ж', 'щ', 'ч', 'ц']) {
        names.push(format!("{stem}ей"))
    }
    if s.ends_with(['й', 'ь']) {
        names.push(format!("{stem}ем"))
    }
    names.push(format!("{stem}ом"));
    names
}
fn addressed<'a>(cmd: &'a str, name: &str) -> Option<&'a str> {
    for form in forms(name) {
        if let Some(rest) = cmd.strip_prefix(&form)
            && (rest.is_empty() || rest.starts_with(' '))
        {
            return Some(rest.trim());
        }
    }
    None
}
// Possessives only make sense alongside a device noun: "на Машину
// колонку" is a destination, while "в машину" may be a playlist title.
fn target_speaker(target: &str, name: &str) -> bool {
    let noun = ["колонку", "колонке", "станцию", "станции"];
    for word in noun {
        if let Some(person) = target.strip_prefix(word).and_then(|s| s.strip_prefix(' ')) {
            return addressed(person, name) == Some("");
        }
        if let Some(person) = target.strip_suffix(word).and_then(|s| s.strip_suffix(' ')) {
            if addressed(person, name) == Some("") {
                return true;
            }
            let name = norm_text(name);
            if let Some(stem) = name.strip_suffix(['а', 'я']) {
                return ["ину", "иной"].iter().any(|ending| person == format!("{stem}{ending}"));
            }
        }
    }
    addressed(target, name) == Some("")
}

fn play_tail(cmd: &str) -> Option<&str> {
    ["включи ", "поставь ", "запусти ", "играй ", "воспроизведи "]
        .iter().find_map(|verb| cmd.strip_prefix(verb))
        .map(|tail| tail.strip_prefix("только ").unwrap_or(tail))
}

fn is_sound_word(text: &str) -> bool {
    matches!(text.trim(), "звук" | "аудио" | "воспроизведение" | "поток")
}

fn music_query(text: &str) -> &str {
    match text.trim() {
        "музыку" | "музыка" | "звук" | "аудио" | "воспроизведение" | "поток" => "",
        "мою волну" | "моя волна" | "мою волну яндекс музыки" => "моя волна",
        other => other,
    }
}

fn everywhere_query_kind(cmd: &str) -> Option<(&str, bool)> {
    let tail = play_tail(cmd)?;
    for place in ["на обеих колонках", "на обоих колонках", "на двух колонках",
        "на всех колонках", "на обеих", "на обоих", "во всем доме", "по всему дому", "везде"] {
        if tail == place { return Some(("", false)); }
        if let Some(q) = tail.strip_prefix(place).and_then(|s| s.strip_prefix(' ')) {
            let q = q.trim();
            return Some((music_query(q), is_sound_word(q)));
        }
        if let Some(q) = tail.strip_suffix(place).and_then(|s| s.strip_suffix(' ')) {
            let q = q.strip_suffix(" только").unwrap_or(q).trim();
            return Some((music_query(q), is_sound_word(q)));
        }
    }
    None
}

#[cfg(test)]
fn everywhere_query(cmd: &str) -> Option<&str> {
    everywhere_query_kind(cmd).map(|(q, _)| q)
}

fn speaker_first(tail: &str) -> Option<&str> {
    ["на колонке ", "на колонку ", "на станции ", "на станцию "]
        .iter().find_map(|prefix| tail.strip_prefix(prefix))
}

fn addressed_song<'a>(cmd: &'a str, name: &str) -> Option<&'a str> {
    let tail = play_tail(cmd)?;
    if let Some(person) = speaker_first(tail) {
        return addressed(person, name).map(music_query);
    }
    if let Some((song, person)) = tail.rsplit_once(" на ") {
        if target_speaker(person, name) && (speaker_noun(person) || song == "музыку") {
            return Some(music_query(song.strip_suffix(" только").unwrap_or(song)));
        }
    }
    None
}

fn music_target(cmd: &str) -> Option<(&str, &str)> {
    let tail = ["включи ", "поставь ", "запусти ", "перенеси ", "переведи "]
        .iter().find_map(|verb| cmd.strip_prefix(verb))?;
    let (music, target) = tail.rsplit_once(" на ")?;
    if music.is_empty() || target.is_empty() { return None; }
    Some((music, target))
}

fn speaker_noun(text: &str) -> bool {
    text.split_whitespace().any(|w| matches!(w, "колонку" | "колонке" | "станцию" | "станции"))
}

// Live ASR, text chat and the tool guard see different stages of the same
// transcript. Recognize the delivery prefix once, including for a lost peer.
struct Delivery<'a> {
    verb: &'a str,
    kind: Option<&'static str>,
    target: &'a str,
    device: bool,
}

fn message_kind(s: &str) -> Option<&'static str> {
    ["сообщение", "напоминание", "голосовое сообщение"]
        .into_iter().find(|k| s == *k || s.strip_prefix(k).is_some_and(|v| v.starts_with(' ')))
}

fn delivery(cmd: &str) -> Option<Delivery<'_>> {
    // Limit wake-word and clipped verb recovery to explicit destinations.
    // In particular, "правь текст" and "правь на колонке громкость" are not messages.
    // Short interjections and common ASR substitutions before a clear imperative.
    // Do not search arbitrary sentences for a quoted or negated command.
    let cmd = ["шары ", "выкладываю ", "хорошо ", "ладно ", "ага "]
        .iter().find_map(|s| cmd.strip_prefix(s).filter(|tail| {
            ["отправь сообщение ", "передай сообщение ", "отправь на колонку ", "передай на колонку "]
                .iter().any(|prefix| tail.starts_with(prefix))
        })).unwrap_or(cmd);
    let lead = cmd.split_once(' ')
        .filter(|(wake, _)| wake.chars().count() <= 12 && crate::fastcmd::name_like(wake))
        .map_or(cmd, |(_, rest)| rest);
    let recovered_wake = lead != cmd;
    let lead = lead.strip_prefix("пожалуйста ").unwrap_or(lead);
    let (verb, tail) = if let Some(tail) = lead.strip_prefix("от правь ") {
        ("отправь", tail)
    } else {
        lead.split_once(' ')?
    };
    if !matches!(verb, "передай" | "скажи" | "отправь" | "пошли" | "сообщи" | "дай" | "правь") {
        return None;
    }
    let kind = message_kind(tail);
    let tail = kind.and_then(|k| tail.strip_prefix(k)).unwrap_or(tail).trim_start();
    let destination = tail.strip_prefix("на колонку ").or_else(|| tail.strip_prefix("на станцию "));
    if verb == "правь" && destination.is_none() {
        return None;
    }
    let device = destination.or_else(|| ["на колонке ", "колонке ", "колонку ", "на станции ",
        "станции ", "станцию "].iter().find_map(|s| tail.strip_prefix(s)));
    if device.is_none() && !speaker_noun(tail) && (explicit_messenger(cmd) || recovered_wake && kind.is_none()) {
        return None;
    }
    let target = device.or_else(|| ["к ", "в ", "на ", "для "].iter()
        .find_map(|s| tail.strip_prefix(s))).unwrap_or(tail);
    Some(Delivery { verb, kind, target, device: device.is_some() })
}

// An explicit delivery verb without a time means an intercom message. A
// scheduled reminder stays on the named speaker, including any follow-up.
fn message_request(cmd: &str, name: &str) -> Option<(&'static str, String)> {
    let Delivery { verb, kind: before, target, device } = delivery(cmd)?;
    let rest = addressed(target, name)?;
    fn suffix(s: &str) -> Option<&str> {
        ["на колонку", "на станцию", "на ее колонку", "на его колонку", "на ее станцию", "на его станцию"]
            .iter().find_map(|prefix| s.strip_prefix(prefix)
                .filter(|tail| tail.is_empty() || tail.starts_with(' ')).map(str::trim_start))
    }
    // «Передай <имя> <фраза>» is literal dictation, even for "что" or "напоминание".
    if verb == "передай" && before.is_none() && !device && !explicit_messenger(cmd) {
        return Some(("message", rest.to_owned()));
    }
    let address_end = suffix(rest);
    let rest = address_end.unwrap_or(rest);
    let after = message_kind(rest);
    let mut body = after.and_then(|k| rest.strip_prefix(k)).unwrap_or(rest).trim_start();
    let trailing_device = after.and_then(|_| suffix(body));
    let device = device || address_end.is_some() || trailing_device.is_some();
    body = trailing_device.unwrap_or(body);
    if !device && explicit_messenger(cmd) { return None; }
    // ASR can drop the beginning of «передай». Never turn «дай Маше книгу»
    // or «отправь Маше деньги» into unsolicited audio.
    if verb == "дай" {
        if let Some(msg) = body.strip_prefix("знать ") {
            body = msg;
        } else if !body.starts_with("чтобы ") && !body.starts_with("чтоб ") {
            return None;
        }
    }
    if matches!(verb, "отправь" | "пошли") && !device && before.or(after).is_none()
        && !body.starts_with("чтобы ") && !body.starts_with("чтоб ")
    {
        return None;
    }
    if matches!(body, "что" | "чтобы" | "чтоб") {
        return Some(("message", String::new()));
    }
    body = body.strip_prefix("что ").unwrap_or(body);
    if before.or(after) == Some("напоминание") {
        let request = format!("напомни {body}");
        if body.is_empty() || crate::timers::parse_voice_command(&request, &jiff::Zoned::now()).is_some() {
            return Some(("schedule", request.trim_end().into()));
        }
    }
    Some(("message", body.to_owned()))
}

fn explicit_message(cmd: &str) -> bool {
    delivery(cmd).is_some_and(|d| d.device || speaker_noun(d.target) && d.kind.is_some()
        || (matches!(d.kind, Some("сообщение" | "голосовое сообщение"))
            && !explicit_messenger(cmd) && linked() && d.target.split_whitespace().next()
                .is_some_and(|word| !matches!(word,"мне"|"всем"|"себе") && word.ends_with(['е','у','ю']))))
}

/// Слова «для всего дома». Второе значение — названы ли колонки или дом прямо.
/// Длинные варианты стоят раньше: «всем колонкам» не должно стать «всем» + «колонкам ...».
const ALL_PLACES: [(&str, bool); 14] = [
    ("на все колонки", true), ("на всех колонках", true), ("всем колонкам", true),
    ("на все станции", true), ("на всех станциях", true), ("всем станциям", true),
    ("во всем доме", true), ("по всему дому", true), ("всему дому", true),
    ("всем в доме", true), ("всем дома", true), ("на весь дом", true),
    ("везде", false), ("всем", false),
];

/// «Скажи всем, что ужин готов» → текст объявления и признак, что колонки или дом названы прямо.
/// Музыка («включи музыку везде») сюда не попадает: у неё другие глаголы.
fn broadcast_request(cmd: &str) -> Option<(String, bool)> {
    if explicit_messenger(cmd) {
        return None;
    }
    let lead = cmd.strip_prefix("пожалуйста ").unwrap_or(cmd);
    let (verb, tail) = lead.split_once(' ')?;
    if !matches!(verb, "скажи" | "передай" | "сообщи" | "объяви" | "отправь" | "пошли") {
        return None;
    }
    let kind = ["сообщение ", "объявление "].iter().find_map(|k| tail.strip_prefix(k));
    let tail = kind.unwrap_or(tail);
    let (rest, explicit) = ALL_PLACES.iter().find_map(|(place, explicit)| {
        tail.strip_prefix(place)
            .filter(|r| r.is_empty() || r.starts_with(' '))
            .map(|r| (r.trim_start(), *explicit))
    })?;
    // «Отправь всем деньги» — не объявление.
    if matches!(verb, "отправь" | "пошли") && kind.is_none() && !explicit {
        return None;
    }
    // «Скажи всем на кухне…» — это одна колонка, а не весь дом.
    if !explicit && rest.split_whitespace().next()
        .is_some_and(|w| matches!(w, "на" | "в" | "во" | "у" | "к" | "по"))
    {
        return None;
    }
    let rest = ["сообщение ", "объявление "].iter().find_map(|k| rest.strip_prefix(k)).unwrap_or(rest);
    let body = if rest == "что" { "" } else { rest.strip_prefix("что ").unwrap_or(rest) };
    Some((body.trim().to_owned(), explicit))
}

const MAX_BROADCAST: usize = 8;
const NOBODY: &str = "Другие колонки дома сейчас не на связи.";

/// Колонка сверх предела: объявление ей не отправлялось.
const TOO_MANY: &str = "Слишком много колонок для одного объявления.";

/// Кому уходит объявление: колонки на связи, кроме этой, не больше MAX_BROADCAST.
/// Второе значение — имена колонок на связи сверх предела, чтобы ответ их назвал.
fn broadcast_targets(me: &str, list: Vec<Peer>) -> (Vec<Peer>, Vec<String>) {
    let mut targets: Vec<Peer> = list.into_iter()
        .filter(|p| p.who.id != me && p.seen.elapsed() < Duration::from_secs(20))
        .collect();
    let extra = targets.split_off(targets.len().min(MAX_BROADCAST));
    (targets, extra.into_iter().map(|p| p.who.name).collect())
}

fn quoted(names: &[&str]) -> String {
    let all: Vec<String> = names.iter().map(|n| format!("«{n}»")).collect();
    match all.split_last() {
        None => String::new(),
        Some((last, [])) => last.clone(),
        Some((last, rest)) => format!("{} и {last}", rest.join(", ")),
    }
}

/// Одна фраза об итогах объявления: куда передано, где занято, куда не дошло.
fn broadcast_summary(text: &str, results: &[(String, ResultMsg<()>)]) -> String {
    if results.is_empty() {
        return NOBODY.into();
    }
    let (mut done, mut busy, mut failed, mut skipped) = (vec![], vec![], vec![], vec![]);
    for (name, result) in results {
        match result {
            Ok(()) => done.push(name.as_str()),
            Err(e) if e == BUSY => busy.push(name.as_str()),
            Err(e) if e == TOO_MANY => skipped.push(name.as_str()),
            Err(_) => failed.push(name.as_str()),
        }
    }
    let speakers = |n: usize| if n == 1 { "колонку" } else { "колонки" };
    let mut parts = vec![if done.is_empty() {
        "Сообщение не передано.".to_string()
    } else {
        format!("«{}» передано на {} {}.", text.trim(), speakers(done.len()), quoted(&done))
    }];
    if busy.len() == 1 {
        parts.push(format!("Колонка {} занята.", quoted(&busy)));
    } else if busy.len() > 1 {
        parts.push(format!("Колонки {} заняты.", quoted(&busy)));
    }
    if !failed.is_empty() {
        parts.push(format!("Не удалось передать на {} {}.", speakers(failed.len()), quoted(&failed)));
    }
    if !skipped.is_empty() {
        parts.push(format!(
            "За один раз объявление уходит не больше чем на {MAX_BROADCAST} колонок, поэтому {} его не {}.",
            if skipped.len() == 1 { format!("колонка {}", quoted(&skipped)) } else { format!("колонки {}", quoted(&skipped)) },
            if skipped.len() == 1 { "получила" } else { "получили" },
        ));
    }
    parts.join(" ")
}

fn parse(cmd: &str, name: &str) -> Option<(&'static str, String)> {
    if let Some(note) = message_request(cmd, name) {
        return Some(note);
    }
    if let Some(body)=voice::schedule_for(cmd,name) {
        return Some(("schedule",body));
    }
    for prefix in ["создай стереопару с ","сделай стереопару с ","объедини в стереопару с ","подключи стереопару с ","включи стереопару с ",
        "перенеси музыку ","перенеси трек ","перенеси песню ","перенеси звук ","переведи музыку ","переведи звук ","перенеси воспроизведение ","переключи музыку ","переключи звук ","передай звук "] {
        if let Some(tail)=cmd.strip_prefix(prefix) {
            let target=["на ","к ","у ","в "].iter().find_map(|s|tail.strip_prefix(s)).unwrap_or(tail);
            if target_speaker(target,name) {
                return Some((if prefix.contains("стереопару") { "left" } else {"move"},String::new()));
            }
        }
    }
    if let Some(query) = addressed_song(cmd, name) {
        return Some(("play_there", query.into()));
    }
    if let Some((music, target)) = music_target(cmd)
        && (music == "музыку" || speaker_noun(target))
        && target_speaker(target, name)
    {
        if cmd.starts_with("перенеси ") || cmd.starts_with("переведи ") {
            return Some(("move", String::new()));
        }
        let query = if music == "музыку" { "" } else { music };
        return Some(("play_there", query.into()));
    }
    for (prefix, op) in [
        ("позвони ", "call"),
        ("позвонить ", "call"),
        ("звони ", "call"),
        ("набери ", "call"),
        ("вызови ", "call"),
        ("соедини меня с ", "call"),
        ("соедини с ", "call"),
        ("свяжи меня с ", "call"),
        ("свяжись с ", "call"),
        ("играй вместе с ", "both"),
        ("включи музыку вместе с ", "play"),
    ] {
        let Some(tail) = cmd.strip_prefix(prefix) else {
            continue;
        };
        let tail = tail
            .strip_prefix("на колонку ")
            .or_else(|| tail.strip_prefix("колонке "))
            .or_else(|| tail.strip_prefix("колонкой "))
            .or_else(|| tail.strip_prefix("станцией "))
            .or_else(|| tail.strip_prefix("на станцию "))
            .or_else(|| tail.strip_prefix("станции "))
            .or_else(|| tail.strip_prefix("к "))
            .or_else(|| tail.strip_prefix("в "))
            .or_else(|| tail.strip_prefix("на "))
            .unwrap_or(tail);
        let Some(rest) = addressed(tail, name) else {
            continue;
        };
        return match op {
            "play" => Some((op, rest.to_owned())),
            _ if rest.is_empty() => Some((op, String::new())),
            _ => None,
        };
    }
    None
}
fn is_unpair_command(cmd: &str) -> bool {
    let norm = cmd.trim().replace("стерео пару", "стереопару").replace("стерео пары", "стереопары");
    let cmd = norm.as_str();
    if matches!(
        cmd,
        "выключи стереопару"
            | "отключи стереопару"
            | "разъедини стереопару"
            | "раздели стереопару"
            | "расформируй стереопару"
            | "убери стереопару"
            | "удали стереопару"
            | "отмени стереопару"
            | "разорви стереопару"
            | "разорви пару"
            | "разъедини пару"
            | "раздели пару"
            | "отключи пару"
            | "выключи пару"
            | "разъедини колонки"
            | "раздели колонки"
            | "разъедини все колонки"
            | "раздели все колонки"
            | "отключи мультирум"
            | "выключи мультирум"
            | "отмени мультирум"
            | "выйди из стереопары"
            | "выйди из группы"
            | "отключи совместное воспроизведение"
            | "выключи совместное воспроизведение"
            | "отключи общее воспроизведение"
            | "выключи общее воспроизведение"
            | "играй только здесь"
            | "играй только на этой колонке"
            | "оставь звук только здесь"
            | "переведи звук только сюда"
            | "верни звук на эту колонку"
            | "верни звук сюда"
            | "отключи остальные колонки"
            | "выключи остальные колонки"
    ) {
        return true;
    }
    [
        "отключи стереопару с ",
        "отключи стереопару со ",
        "выключи стереопару с ",
        "выключи стереопару со ",
        "разъедини стереопару с ",
        "разъедини стереопару со ",
        "раздели стереопару с ",
        "раздели стереопару со ",
        "разорви стереопару с ",
        "разорви стереопару со ",
        "убери стереопару с ",
        "убери стереопару со ",
        "отмени стереопару с ",
        "отмени стереопару со ",
    ]
    .iter()
    .any(|p| cmd.starts_with(p))
}

/// Куда играть музыке: «перенеси музыку на…», «включи … на колонке …».
fn sound_target(cmd: &str) -> bool {
    ["перенеси музыку ", "перенеси трек ", "перенеси песню "].iter().any(|s| cmd.starts_with(s))
        || play_tail(cmd).and_then(speaker_first).is_some()
        || music_target(cmd).is_some_and(|(_, target)| speaker_noun(target))
}

fn intent(text: &str) -> Option<ResultMsg<(Peer, &'static str, String)>> {
    intent_in(text, crate::bluetooth::is_source_mode() || crate::audio_tap::is_active())
}

/// `external_outputs` — есть внешние выходы вне списка дома (Bluetooth «Передача» или `audio.tap`).
fn intent_in(text: &str, external_outputs: bool) -> Option<ResultMsg<(Peer, &'static str, String)>> {
    let clean=voice::clean(text);
    let cmd=clean.as_str();
    let all = broadcast_request(cmd);
    let Some(h) = home() else {
        return (explicit_message(cmd) || all.as_ref().is_some_and(|(_, explicit)| *explicit))
            .then(|| Err("Сначала свяжите колонки в настройках дома.".into()));
    };
    let list=peers();
    let me=Peer{ who:h.me, ip:Ipv4Addr::LOCALHOST, seen:Instant::now(), text_notes:true, wake_arb:false };
    // Объявление на весь дом. Без дома простое «скажи всем…» остаётся разговором с ассистентом.
    if let Some((body, explicit)) = all {
        if h.key.is_some() {
            return Some(Ok((me, "message_all", body)));
        }
        if explicit {
            return Some(Err("Сначала свяжите колонки в настройках дома.".into()));
        }
    }
    let mut found = vec![];
    for p in &list {
        if let Some((op, arg)) = parse(cmd, &p.who.name) {
            found.push((p.clone(), op, arg))
        }
    }
    if let Some((op @ ("schedule"|"move"|"play_there"),arg))=parse(cmd,&me.who.name) {
        found.push((me.clone(),op,arg));
    }
    // A new explicit recipient must never become the body of an earlier reminder.
    if found.is_empty() && explicit_message(cmd) {
        return Some(Err("Не нашёл такую колонку в доме.".into()));
    }
    if found.is_empty() && let Some(next)=voice::resume(cmd,&list) {return Some(Ok(next));}
    if found.is_empty() && let Some(next)=voice::resume(cmd,std::slice::from_ref(&me)) {return Some(Ok(next));}
    // Станции без имени зовутся просто «Колонка», и «перенеси музыку на колонку» подходит им всем сразу.
    // Рядом с внешним выходом (Bluetooth / audio.tap) это не уточнить: кого имели в виду, решит модель.
    if external_outputs && found.len() > 1
        && found.iter().all(|(p, op, _)| matches!(*op, "move" | "play_there") && norm_text(&p.who.name) == "колонка")
    {
        return None;
    }
    if is_unpair_command(cmd) {
        return Some(Ok((me, "unpair", String::new())));
    }
    let everywhere_kind = everywhere_query_kind(cmd);
    let everywhere = everywhere_kind.map(|(q, _)| q);
    let sound_only = everywhere_kind.is_some_and(|(_, only)| only);
    if everywhere.is_some()
        || matches!(
            cmd,
            "включи музыку на двух колонках"
                | "включи музыку на обеих колонках"
                | "включи музыку везде"
                | "играй везде"
                | "перенеси музыку на другую колонку"
                | "перенеси музыку на вторую колонку"
                | "перенеси звук на другую колонку"
                | "перенеси звук на вторую колонку"
                | "включи стереопару"
                | "создай стереопару"
                | "сделай стереопару"
                | "объедини колонки в стереопару"
        )
    {
        for p in list.iter().filter(|p| p.seen.elapsed().as_secs() < 20) {
            found.push((
                p.clone(),
                if cmd.starts_with("перенеси ") {
                    "move"
                } else if cmd.ends_with("стереопару") {
                    "left"
                } else if sound_only {
                    "both_only"
                } else if cmd == "играй везде" {
                    "both"
                } else {
                    "play"
                },
                everywhere
                    .filter(|s| *s != "музыку")
                    .unwrap_or_default()
                    .into(),
            ))
        }
        if sound_only && found.len() > 1 {
            found.truncate(1);
        }
        if found.is_empty() {
            return Some(Err(LOST.into()));
        }
    }
    if found.len() > 1 {
        return Some(Err(
            "Уточните имя колонки. Названия должны различаться.".into()
        ));
    }
    let unknown_note = cmd.strip_prefix("напомни ").is_some_and(|tail| {
        let first = tail.split_whitespace().next().unwrap_or_default();
        !matches!(
            first,
            "мне"
                | "в"
                | "на"
                | "к"
                | "через"
                | "спустя"
                | "завтра"
                | "сегодня"
                | "послезавтра"
                | "про"
                | "о"
                | "об"
        ) && first.ends_with(['е', 'у', 'ю'])
            && tail
                .split_whitespace()
                .nth(1)
                .is_some_and(|w| matches!(w, "через" | "завтра" | "в" | "сегодня"))
    });
    // A disconnected speaker may have disappeared from discovery after a restart.
    // Never reinterpret a dative recipient as the local timer's label.
    let unknown_timer = cmd.split_once("таймер ").is_some_and(|(_, tail)| {
        let w: Vec<_> = tail.split_whitespace().collect();
        let recipient = |s: &str| s.ends_with('е') && !matches!(s, "мне" | "еще" | "позже");
        matches!(w.as_slice(), [name, "на" | "через", ..] if recipient(name))
            || matches!(w.as_slice(), [.., unit, name] if recipient(name) &&
                (unit.starts_with("минут") || unit.starts_with("секунд") || unit.starts_with("час")))
    });
    // Незнакомая колонка для музыки может быть Bluetooth- или виртуальной колонкой: её подключает модель/плагин.
    if found.is_empty() && external_outputs && sound_target(cmd) {
        return None;
    }
    if found.is_empty()
        && (unknown_note || unknown_timer
            || voice::explicit_schedule(cmd)
            || cmd.contains("стереопару с ")
            || sound_target(cmd)
            || ["позвони", "звони", "набери", "позвонить"]
                .iter()
                .any(|verb| cmd.starts_with(&format!("{verb} на колонку ")))
            || (h.key.is_some() && cmd.starts_with("передай ") && !explicit_messenger(cmd)))
    {
        return Some(Err("Не нашёл такую колонку в доме.".into()));
    }
    found.pop().map(Ok)
}
pub fn explicit_messenger(text: &str) -> bool {
    norm_text(text).split_whitespace().any(|w| {
        matches!(
            w,
            "телеграм"
                | "телеграмм"
                | "телеграме"
                | "телеграмме"
                | "телегу"
                | "телеграмму"
                | "телеграму"
                | "телеге"
                | "telegram"
                | "тг"
        )
    })
}
pub fn linked() -> bool {
    home().is_some_and(|h| h.key.is_some())
}
fn plain_music(cmd: &str) -> Option<&'static str> {
    let cmd = ["привет ", "здравствуй ", "здравствуйте ", "доброе утро ", "добрый день ", "добрый вечер "]
        .iter().find_map(|s| cmd.strip_prefix(s)).unwrap_or(cmd);
    let tail = ["включи ", "запусти ", "поставь "].iter()
        .find_map(|s| cmd.strip_prefix("пожалуйста ").unwrap_or(cmd).strip_prefix(s))?;
    match tail {
        "музыку" | "музыку у меня" | "музыку здесь" | "музыку у себя" => Some(""),
        "мою волну" | "мою волну яндекс музыки" => Some("yandex-music"),
        "музыку ютуб" | "музыку youtube" | "музыку на ютубе" | "музыку на youtube"
            | "музыку с ютуба" | "музыку с youtube" => Some("youtube"),
        "музыку soundcloud" | "музыку на soundcloud" | "музыку саундклауд" => Some("soundcloud"),
        _ => None,
    }
}

fn personal_music(cmd: &str) -> bool {
    matches!(cmd, "включи мою музыку" | "включи музыку мою" | "поставь мою музыку" | "запусти мою музыку")
}

fn local_music(cmd: &str) -> Option<&'static str> {
    let source = plain_music(cmd)?;
    let app = app()?;
    (app.store.with(|s| s.standalone_no_alice) || linked() ||
        (source.is_empty() && !app.plugins.music_providers().is_empty()) ||
        (!source.is_empty() && source != "yandex-music"))
        .then_some(source)
}

pub fn matches(text: &str) -> bool {
    let cmd = voice::clean(text);
    personal_music(&cmd) || voice::local(&cmd).is_some() || intent(text).is_some() || local_music(&cmd).is_some()
}
const NO_TRACK: &str = "В плеере Джарвиса сейчас ничего не играет.";

async fn move_track(app: &App, target: &Peer) -> ResultMsg<String> {
    let here = home().is_some_and(|h| h.me.id == target.who.id);
    // Keep the player, queue and position on the speaker that owns the track.
    if app.engine.music.state().playing {
        if !here { return route(app, target, "move").await; }
        let _guard = EDIT.lock().await;
        if let Some(group) = current().filter(|g| g.cfg.host.is_none()) {
            group.set_output(app, Output::Local).map_err(|_| LOST)?;
        }
        return Ok("Музыка играет только здесь.".into());
    }
    let Some(group) = current().filter(|g| g.cfg.host.is_some()) else {
        return Err(NO_TRACK.into());
    };
    let lead = peers().into_iter()
        .find(|p| group.cfg.partner.as_ref() == Some(&p.who.id))
        .ok_or(LOST)?;
    if !here && target.who.id != lead.who.id {
        return Err("Для переноса на третью колонку обратитесь к ведущей.".into());
    }
    request(&lead, Request::MoveOutput { to_listener: here }, &[]).await
}

/// Фраза ещё диктуется: колонка дожидается конца сообщения, прежде чем его передать.
/// Сюда входит и неявное «скажи всем, что…» в связанном доме.
pub(crate) fn dictating(text: &str) -> bool {
    let cmd = voice::clean(text);
    broadcast_request(&cmd).is_some_and(|(_, explicit)| explicit || linked()) || note_to_speaker(&cmd)
}

/// Просьба передать сообщение, которую нельзя принять за разговор с человеком рядом.
/// «Скажи всем, что я задержусь» без имени ассистента часто обращено к людям в комнате,
/// поэтому весь дом получает такое объявление, только если колонки или дом названы прямо.
pub(crate) fn addressed_note(text: &str) -> bool {
    let cmd = voice::clean(text);
    broadcast_request(&cmd).is_some_and(|(_, explicit)| explicit) || note_to_speaker(&cmd)
}

fn note_to_speaker(cmd: &str) -> bool {
    delivery(cmd).is_some() && (explicit_message(cmd)
        || peers().iter().any(|peer| message_request(cmd, &peer.who.name)
            .is_some_and(|(op, _)| op == "message")))
}

// Match only the parsed suffix. Preserve capitalization and sentence boundaries
// from the original transcript even when the wake word was normalized.
fn original_body<'a>(raw: &'a str, body: &'a str) -> &'a str {
    let count = body.split_whitespace().count();
    if count == 0 { return body; }
    let Some((start,_)) = raw.match_indices(|c: char| c.is_alphanumeric())
        .filter(|(i,_)| !raw[..*i].ends_with(char::is_alphanumeric))
        .rev().nth(count - 1) else { return body };
    let tail = raw[start..].trim();
    if norm_text(tail) == body { tail } else { body }
}

pub async fn command(text: &str) -> Option<String> {
    command_with_transcript(text, text).await
}

/// Просьба голосом. Пустой ответ — говорить нечего: просьбу выполняет и отвечает на неё Алиса.
pub async fn command_with_transcript(text: &str, raw: &str) -> Option<String> {
    run_command(text, raw, true).await
}

/// Та же просьба из переписки: вслух на колонке ничего не звучит.
pub async fn typed_command(text: &str, raw: &str) -> Option<String> {
    run_command(text, raw, false).await
}

async fn run_command(text: &str, raw: &str, aloud: bool) -> Option<String> {
    let cmd = voice::clean(text);
    if let Some(action) = voice::local(&cmd) {
        return Some(voice::apply(&app()?, action).await.unwrap_or_else(|e| e));
    }
    let plan = intent(text);
    let personal = personal_music(&cmd);
    let source = local_music(&cmd);
    if plan.is_none() && (personal || source.is_some()) {
        let app = app()?;
        if app.timers.is_ringing() || app.engine.is_alarm_streaming() || in_call() {
            return Some(BUSY.into());
        }
        if personal {
            let preferred = app.store.with(|s| s.music_source.trim().to_owned());
            if preferred == "alice" {
                if !app.store.with(|s| s.alice_music_enabled()) {
                    return Some("Алиса недоступна.".into());
                }
                return Some(match tokio::task::spawn_blocking(move || crate::alice::text("включи мои любимые треки", !aloud)).await {
                    Ok(Ok(())) if aloud => {
                        tokio::spawn(app.engine.clone().watch_alice_start());
                        String::new()
                    }
                    Ok(Ok(())) => "Попросил Алису включить любимые треки.".into(),
                    Ok(Err(err)) => format!("Не получилось: {err}"),
                    Err(err) => format!("Не получилось: {err}"),
                });
            }
            let source = (!preferred.is_empty()).then_some(preferred.as_str());
            return Some(app.engine.music.play_liked_with_source(&app.plugins, source, false, false).await);
        }
        let result = if let Some(source) = source.filter(|s| !s.is_empty()) {
            let query = match source {
                "youtube" => "Популярные музыкальные хиты",
                "yandex-music" => "Моя волна",
                _ => "Музыка",
            };
            app.engine.music.transport_with_source(&app.plugins, Some(source), "play",
                json!({"query":query,"autoplay":true})).await.map(|_| MUSIC_ON.to_string())
        } else {
            start_by_request(&app, aloud).await
        };
        return Some(result.unwrap_or_else(|e| e));
    }
    let plan = plan?;
    let (p, op, t) = match plan {
        Ok(x) => x,
        Err(e) => return Some(e),
    };
    if op == "move" {
        if p.seen.elapsed() > Duration::from_secs(20) { return Some(LOST.into()); }
        return Some(move_track(&app()?, &p).await.unwrap_or_else(|e| e));
    }
    let payload = if matches!(op, "message" | "message_all") { original_body(raw, &t) } else { &t };
    Some(execute(app()?, p, op, payload).await.unwrap_or_else(|e| e))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn note_falls_back_only_before_playback() {
        for (mode, capability, reply, expected, success) in [
            (NoteVoice::Auto, NOTE_CAPABILITY, Ok("started"), "T", true),
            (NoteVoice::Auto, NOTE_CAPABILITY, Err(NEED_AUDIO), "TA", true),
            (NoteVoice::Auto, NOTE_CAPABILITY, Err(LOST), "T", false),
            (NoteVoice::Auto, NOTE_CAPABILITY, Err(BUSY), "T", false),
            (NoteVoice::Auto, "На связи", Ok("unused"), "A", true),
            (NoteVoice::Sender, NOTE_CAPABILITY, Ok("unused"), "A", true),
        ] {
            let sent = std::cell::RefCell::new(String::new());
            let rendered = std::cell::Cell::new(false);
            let result = send_note(mode, capability, "Первая. Я тут.", |req, bytes| {
                let r = match req {
                    Request::SpeakNote(body) => {
                        sent.borrow_mut().push('T');
                        assert!(bytes.is_empty());
                        assert_eq!(body, "Первая. Я тут.");
                        reply
                    }
                    Request::Note(n) => {
                        sent.borrow_mut().push('A');
                        assert_eq!(n, bytes.len());
                        assert_eq!(bytes, [1,2,3]);
                        Ok("started")
                    }
                    _ => panic!("unexpected note packet"),
                };
                std::future::ready(r.map(String::from).map_err(String::from))
            }, || {
                rendered.set(true);
                std::future::ready(Ok(vec![1,2,3]))
            }).await;
            assert_eq!(result.is_ok(), success);
            assert_eq!(sent.into_inner(), expected);
            assert_eq!(rendered.get(), expected.contains('A'));
        }
    }

    #[test]
    fn old_home_uses_recipient_first() {
        let mut v = serde_json::to_value(test_home("Кухня", 1, 2)).unwrap();
        v.as_object_mut().unwrap().remove("note_voice");
        let mut h: Home = serde_json::from_value(v).unwrap();
        assert!(h.note_voice == NoteVoice::Auto);
        h.note_voice = NoteVoice::Sender;
        assert_eq!(serde_json::to_value(h).unwrap()["note_voice"], "sender");
    }

    fn test_home(name: &str, key: u8, id: u8) -> Home {
        Home {
            share: None,
            me: Identity {
                name: name.into(),
                id: hex::encode([id; 16]),
                model: None,
                panel_port: None,
            },
            key: Some([key; 16]),
            hints: vec![],
            note_voice: NoteVoice::Auto,
            auto: false,
            left: false,
            sync_volume: false,
            wake_arb: false,
            output_order: vec![],
        }
    }
    #[test]
    fn speaker_that_left_for_its_own_music_must_be_invited_again() {
        let ids = |list: &[&str]| list.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        let shared = Output::Shared(Side::Both);
        // Последняя ушла: в списке её нет, иначе «обе колонки» включит только ведущую.
        assert_eq!(after_release(ids(&["b"]), "b", shared), (vec![], Output::Local, false));
        // Музыка звучала только там: ставим на паузу, а не переносим сюда.
        assert_eq!(after_release(ids(&["b"]), "b", Output::Remote), (vec![], Output::Local, true));
        // Остальные продолжают играть.
        assert_eq!(after_release(ids(&["b", "c"]), "b", shared), (ids(&["c"]), shared, false));
        assert_eq!(after_release(ids(&["b", "c"]), "c", Output::Remote), (ids(&["b"]), Output::Remote, false));
    }
    #[test]
    fn remote_volume_echo_suppression_and_legacy_home_sync_flag() {
        note_remote_volume(60);
        assert!(is_recent_remote_volume(60));
        assert!(is_recent_remote_volume(55));
        assert!(is_recent_remote_volume(65));
        assert!(!is_recent_remote_volume(80));
        *REMOTE_VOL.lock().unwrap() = None;
        assert!(!is_recent_remote_volume(60));
        let old: Home = serde_json::from_str(r#"{"id":"00000000000000000000000000000000","name":"Кухня","key":null}"#).unwrap();
        assert!(!old.sync_volume);
        assert!(old.output_order.is_empty());
        assert_eq!(old.me.model, None);
    }
    #[test]
    fn output_order_and_identity_model_are_backwards_compatible() {
        let raw_order = vec![
            "house:abc".to_string(),
            "station".to_string(),
            "house:abc".to_string(),
            "bad".to_string(),
            "node:pc1".to_string(),
            "bt:AA:BB:CC:DD:EE:FF".to_string(),
            "bt:".to_string(),
            "house:".to_string(),
        ];
        assert_eq!(
            sanitize_output_order(&raw_order),
            vec!["house:abc", "station", "node:pc1", "bt:AA:BB:CC:DD:EE:FF"]
        );
        let id_with_model = Identity {
            id: hex::encode([7; 16]),
            name: "Зал".into(),
            model: Some("mini3pro".into()),
            panel_port: Some(8080),
        };
        let encoded = serde_json::to_vec(&id_with_model).unwrap();
        let decoded: Identity = serde_json::from_slice(&encoded).unwrap();
        assert_eq!(decoded.model.as_deref(), Some("mini3pro"));
        assert_eq!(decoded.panel_port, Some(8080));
    }
    #[test]
    fn panel_link_only_when_peer_reported_its_port() {
        let ip = Ipv4Addr::new(192, 168, 1, 15);
        assert_eq!(panel_url(ip, Some(8080)).as_deref(), Some("http://192.168.1.15:8080"));
        assert_eq!(panel_url(ip, Some(80)).as_deref(), Some("http://192.168.1.15"));
        // Старое ядро порт не присылает: 8080 не угадываем, ссылки нет.
        assert_eq!(panel_url(ip, None), None);
        let old: Identity = serde_json::from_str(r#"{"id":"00000000000000000000000000000000","name":"Кухня"}"#).unwrap();
        assert_eq!(old.panel_port, None);
        // Порт живёт только в маяке: в speaker-home.json его нет.
        let saved = serde_json::to_value(test_home("Кухня", 1, 1)).unwrap();
        assert!(saved.get("panel_port").is_none());
    }
    #[test]
    fn media_request_roundtrip_and_snapshot_stereo_defaults() {
        let req = Request::Media { key: [7; 16], op: "toggle".into() };
        let raw = serde_json::to_vec(&req).unwrap();
        let decoded: Request = serde_json::from_slice(&raw).unwrap();
        match decoded {
            Request::Media { key, op } => {
                assert_eq!(key, [7; 16]);
                assert_eq!(op, "toggle");
            }
            _ => panic!("expected Media request"),
        }
        let snap = physical_snapshot();
        assert_eq!(snap["stereo_side"], "off");
        assert!(snap["stereo_partner_id"].is_null());
        assert!(snap["lead_name"].is_null());
        assert!(snap["sync_volume"].is_boolean());
        assert!(snap["can_stereo"].is_boolean());
    }
    #[test]
    fn same_panel_password_gives_same_home_key() {
        assert_eq!(password_key("пароль-123"), password_key("пароль-123"));
        assert_ne!(password_key("пароль-123"), password_key("пароль-124"));
        // старый файл дома без новых полей читается
        let old: Home = serde_json::from_str(r#"{"id":"00000000000000000000000000000000","name":"Кухня","key":null}"#).unwrap();
        assert!(!old.auto && !old.left);
    }
    #[test]
    fn destination_is_relative_to_the_player_not_the_microphone() {
        for (here, listener, want) in [(true, false, Output::Local), (false, true, Output::Local),
            (false, false, Output::Remote), (true, true, Output::Remote)] {
            let dest = Destination::from_request(here, listener, false);
            assert_eq!(dest.output(Output::Shared(Side::Both)), want);
            let all = Destination::from_request(here, listener, true);
            assert_eq!(all.output(want), Output::Shared(Side::Both));
            assert_eq!(Destination::Current.output(want), want);
        }
    }

    #[tokio::test]
    async fn only_an_explicit_start_uses_the_other_speaker() {
        for op in ["start", "resume", "play", "play_id", "queue_play", "play_liked", "play_album", "play_playlist"] {
            assert!(starts_local_session(op, false), "{op}");
            assert!(!starts_local_session(op, true));
            ADDRESSED_PLAY.scope((), async {
                assert!(!starts_local_session(op, false));
                assert!(tokio::spawn(async move { starts_local_session(op, false) }).await.unwrap());
            }).await;
            assert!(starts_local_session(op, false));
        }
        for op in ["next", "prev", "seek", "pause", "status", "like", "enqueue"] {
            assert!(!starts_local_session(op, false), "{op}");
        }
        assert!(should_return_local(Output::Remote, true));
        assert!(should_return_local(Output::Remote, false));
        assert!(!should_return_local(Output::Shared(Side::Left), true));
        assert!(!should_return_local(Output::Shared(Side::Right), true));
        assert!(!should_return_local(Output::Shared(Side::Both), true));
        assert!(should_return_local(Output::Shared(Side::Both), false));
        assert!(!should_return_local(Output::Local, true));
        assert!(!should_return_local(Output::Local, false));
    }

    #[test]
    fn pause_resume_and_next_preserve_the_selected_pair() {
        for (op, side) in [("both", Side::Both), ("left", Side::Left), ("right", Side::Right)] {
            let (mut out, sticky) = pair_output(op);
            for action in ["pause", "resume", "next", "pause", "resume"] {
                if starts_local_session(action, false) && should_return_local(out, sticky) {
                    out = Output::Local;
                }
                assert_eq!(out, Output::Shared(side), "{op} / {action}");
            }
        }
        let (out, sticky) = pair_output("move");
        assert!(should_return_local(out, sticky));
    }

    #[test]
    fn volume_sync_only_runs_for_active_shared_output() {
        assert!(!should_sync_volume_for_output(false, false, Output::Local, true, 1));
        assert!(!should_sync_volume_for_output(false, false, Output::Remote, true, 1));
        assert!(should_sync_volume_for_output(false, false, Output::Shared(Side::Left), true, 1));
        assert!(should_sync_volume_for_output(false, false, Output::Shared(Side::Right), true, 1));
        assert!(should_sync_volume_for_output(false, false, Output::Shared(Side::Both), true, 2));
        assert!(!should_sync_volume_for_output(false, false, Output::Shared(Side::Left), false, 1));
        assert!(!should_sync_volume_for_output(false, false, Output::Shared(Side::Left), true, 0));
        assert!(should_sync_volume_for_output(true, false, Output::Shared(Side::Both), true, 1));
        assert!(!should_sync_volume_for_output(true, true, Output::Shared(Side::Both), true, 1));
    }

    #[test]
    fn simple_local_play_does_not_consume_a_recipient_or_queue() {
        for text in ["Включи музыку", "Джарвис, включи музыку у меня",
            "Алиса, привет. Включи музыку, пожалуйста"] {
            assert_eq!(plain_music(&voice::clean(text)), Some(""), "{text}");
        }
        assert_eq!(plain_music("включи мою волну"), Some("yandex-music"));
        assert_eq!(plain_music("включи музыку ютуб"), Some("youtube"));
        for cmd in ["включи музыку на колонке маши", "включи музыку на обоих",
            "добавь музыку в очередь", "не включай музыку", "включи музыку и расскажи сказку"] {
            assert_eq!(plain_music(cmd), None);
        }
    }

    #[test]
    fn personal_music_is_a_local_command_only_without_an_explicit_destination() {
        for text in ["Джарвис, включи мою музыку!", "Включи музыку мою, пожалуйста"] {
            assert!(matches(text), "{text}");
        }
        for text in ["включи музыку", "включи мою музыку на ютубе", "включи мою музыку и расскажи сказку"] {
            assert!(!personal_music(&voice::clean(text)), "{text}");
        }
    }

    #[test]
    fn russian_destination() {
        let raw = "Передай Маше: Что, уже 18:30?";
        let (_, body) = parse(&norm_text(raw), "Маша").unwrap();
        assert_eq!(delivered(original_body(raw, &body)), "«Что, уже 18:30?» передано.");
        for tail in ["что всё готово", "сообщение принято", "напоминание через пять минут"] {
            let tail = norm_text(tail);
            assert_eq!(parse(&format!("передай маше {tail}"), "Маша"), Some(("message", tail)));
        }
        assert_eq!(sender_from("Паша"), "Паши");
        assert_eq!(sender_from("Маша"), "Маши");
        assert_eq!(sender_from("Миди"), "Миди");
        for (text, op, result) in [
            ("передай маше иди кушать", "message", "иди кушать"),
            ("позвони маше", "call", ""),
            ("играй вместе с машей", "both", ""),
            ("перенеси музыку к маше", "move", ""),
            (
                "заведи таймер у маши на пять минут",
                "schedule",
                "поставь таймер на пять минут",
            ),
            (
                "напомни маше через пять минут сделать уроки",
                "schedule",
                "напомни через пять минут сделать уроки",
            ),
        ] {
            assert_eq!(parse(text, "Маша"), Some((op, result.into())));
        }
        assert_eq!(
            parse("включи стереопару с машей", "Маша"),
            Some(("left", String::new()))
        );
        assert_eq!(
            parse("включи музыку вместе с сашей", "Саша"),
            Some(("play", String::new()))
        );
        assert_eq!(
            parse("играй вместе с андреем", "Андрей"),
            Some(("both", String::new()))
        );
        for text in [
            "таймер на пять минут",
            "передай машинке привет",
            "позвони максу",
            "отмени таймер",
        ] {
            assert!(parse(text, "Маша").is_none());
        }
        assert_eq!(parse("передай миди привет", "Миди").unwrap().1, "привет");
    }
    /// Дом у процесса один, а тесты идут параллельно.
    static HOUSE: Mutex<()> = Mutex::new(());

    #[test]
    fn paired_commands_choose_one_station_or_fail_locally() {
        let _house = HOUSE.lock().unwrap_or_else(|e| e.into_inner());
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                *NET.lock().unwrap() = None;
            }
        }
        let peer = |name, id| Peer {
            who: test_home(name, 1, id).me,
            ip: Ipv4Addr::LOCALHOST,
            seen: Instant::now(),
            text_notes: true,
            wake_arb: false,
        };
        let lite = peer("Лайт", 2);
        let mut network = Network {
            home: test_home("Миди", 1, 1),
            app: Weak::new(),
            peers: BTreeMap::new(),
            last_sync: None,
        };
        network.peers.insert(lite.who.id.clone(), lite.clone());
        assert!(NET.lock().unwrap().replace(network).is_none());
        let _reset = Reset;
        // Isolate from concurrent audio_tap tests toggling global ACTIVE.
        let intent = |phrase: &str| intent_in(phrase, false);
        for (phrase, op, arg) in [
            (
                "Джарвис, передай Лайт: иди кушать!",
                "message",
                "иди кушать",
            ),
            (
                "Заведи таймер у Лайт на пять минут",
                "schedule",
                "поставь таймер на пять минут",
            ),
            (
                "Напомни Лайт через 5 минут снять чайник",
                "schedule",
                "напомни через 5 минут снять чайник",
            ),
            ("Позвони на колонку Лайт", "call", ""),
            ("Звони на колонку, Лайт", "call", ""),
            ("Набери Лайт", "call", ""),
            ("Соедини меня с колонкой Лайт", "call", ""),
            ("Включи стереопару", "left", ""),
            ("Перенеси музыку на вторую колонку", "move", ""),
            ("Включи джаз на обеих колонках", "play", "джаз"),
            ("Джарвис, включи на обоих мою волну", "play", "моя волна"),
            ("Включи на обеих", "play", ""),
            ("Включи мою волну на обоих", "play", "моя волна"),
            ("Включи во всём доме джаз", "play", "джаз"),
            ("Включи на колонке Лайт мою волну", "play_there", "моя волна"),
            ("Включи музыку во всём доме.", "play", ""),
            ("Включи музыку на всех колонках", "play", ""),
            ("Включи звук на всех колонках", "both_only", ""),
            ("Включи звук везде", "both_only", ""),
            ("Перенеси звук на Лайт", "move", ""),
            ("Поставь джаз по всему дому", "play", "джаз"),
            ("Включи музыку на колонке Лайт", "play_there", ""),
            ("Играй везде", "both", ""),
        ] {
            let (to, action, text) = intent(phrase).unwrap().unwrap();
            assert_eq!(to.who.id, lite.who.id);
            assert_eq!((action, text.as_str()), (op, arg), "{phrase}");
        }
        assert!(intent("Таймер на пять минут").is_none());
        assert!(intent("Напомни мне через пять минут снять чайник").is_none());
        assert!(intent("Таймер у Маши на пять минут").unwrap().is_err());
        assert!(intent("Поставь таймер Паше на пять минут").unwrap().is_err());
        assert!(intent("Поставь таймер на пять минут Паше").unwrap().is_err());
        let z = jiff::Zoned::now();
        assert!(voice::ask(&lite, "напомни", &z).is_some());
        let (_, _, when) = intent("через пять минут").unwrap().unwrap();
        assert_eq!(when, "напомни через пять минут");
        assert!(voice::ask(&lite, &when, &z).unwrap().ends_with("О чём напомнить?"));
        assert!(intent("включи ночник").is_none());
        let (to, _, full) = intent("проверить духовку").unwrap().unwrap();
        assert_eq!(to.who.id, lite.who.id);
        assert_eq!(full, "напомни через пять минут проверить духовку");
        voice::clear_prompt();
        let (to, op, _) = intent("Перенеси музыку на колонку Миди").unwrap().unwrap();
        assert_eq!(op, "move");
        assert_eq!(to.who.name, "Миди");
        assert!(
            intent("Напомни Маше через пять минут снять чайник")
                .unwrap()
                .is_err()
        );
        let example = "service, передай Маше как дела.";
        assert!(intent(example).unwrap().is_err());
        assert!(!matches("Передай в Telegram привет"));
        assert!(intent("Включи музыку на Машину колонку").unwrap().is_err());
        assert!(intent("Включи на колонке Маши мою волну").unwrap().is_err());
        let (me, op, query) = intent("Включи на колонке Миди мою волну").unwrap().unwrap();
        assert_eq!((me.who.name.as_str(), op, query.as_str()), ("Миди", "play_there", "моя волна"));
        assert!(intent("Включи плейлист в машину").is_none());
        assert!(intent("Включи музыку на YouTube").is_none());
        assert!(intent("Отправь колонке Маша напоминание что пора").unwrap().is_err());
        let clipped = "жарюсь. Правь на колонку Маша, чтобы зашла в Discord.";
        assert!(matches(clipped));
        assert!(intent(clipped).unwrap().is_err(), "never fall through to the model for a missing speaker");
        let masha = peer("Маша", 4);
        NET.lock()
            .unwrap()
            .as_mut()
            .unwrap()
            .peers
            .insert(masha.who.id.clone(), masha);
        for (raw, expected) in [
            ("jarvis, отправь сообщение Маше, чтобы она зашла в Discord. Я тут.", "чтобы она зашла в Discord. Я тут."),
            ("шары. Отправь сообщение Маше, зайди в Discord, блядь, заебала.", "зайди в Discord, блядь, заебала."),
            ("Выкладываю. Отправь сообщение Маше на колонку. Зайди в Discord, блядь, заебала.", "Зайди в Discord, блядь, заебала."),
            ("Отправь Маше на колонку. Привет!", "Привет!"),
        ] {
            let command = crate::fastcmd::command_for_phrase(raw, "Джарвис");
            assert!(dictating(&command), "{command}");
            let (_, op, body) = intent(&command).unwrap().unwrap();
            assert_eq!(op, "message");
            assert_eq!(original_body(raw, &body), expected);
        }
        let spoken = crate::fastcmd::command_for_phrase(clipped, "Джарвис");
        for (phrase, expected, payload) in [
            (clipped, "message", "чтобы зашла в discord"),
            (spoken.as_str(), "message", "чтобы зашла в discord"),
            ("Джарвис, от правь на колонку Маши, что пора домой", "message", "пора домой"),
            ("Жарвис, правь на колонку Маши: привет!", "message", "привет"),
            ("jarvis, отправь сообщение Маше, чтобы она зашла в Discord. Я тут.", "message", "чтобы она зашла в discord я тут"),
            ("шары. Отправь сообщение Маше, зайди в Discord, блядь, заебала.", "message", "зайди в discord блядь заебала"),
            ("Выкладываю. Отправь сообщение Маше на колонку. Зайди в Discord, блядь, заебала.", "message", "зайди в discord блядь заебала"),
            ("Правь на колонку Маша чтобы", "message", ""),
            ("Правь на станцию Маше сообщение пора домой", "message", "пора домой"),
            ("Правь на колонку Маша напоминание через пять минут зайти в Discord", "schedule",
                "напомни через пять минут зайти в discord"),
            ("Отправь Маше, чтобы зашла в Discord", "message", "чтобы зашла в discord"),
            ("Джарвис, дай Маше, чтобы зашла в Discord.", "message", "чтобы зашла в discord"),
            ("Отправь колонке Маша напоминание, что надо идти в Discord зайти.", "message",
                "надо идти в discord зайти"),
            ("Отправь напоминание на колонку Маши через пять минут зайти в Discord", "schedule",
                "напомни через пять минут зайти в discord"),
            ("Отправь Маше сообщение что ужин готов", "message", "ужин готов"),
            ("Дай Маше знать, что пора домой", "message", "пора домой"),
            ("Передай на колонку Маши, выключи свет", "message", "выключи свет"),
            ("Скажи колонке Маша, что пора в Telegram", "message", "пора в telegram"),
        ] {
            let (to, op, body) = intent(phrase).unwrap().unwrap();
            assert_eq!((to.who.name.as_str(), op, body.as_str()), ("Маша", expected, payload), "{phrase}");
        }
        for phrase in ["Дай Маше книгу", "Отправь Маше деньги", "Отправь Маше сообщение в Telegram",
            "Передай Маше в Телеграм привет", "Не отправляй колонке Маша сообщение",
            "Правь текст про колонку Маша", "Не правь на колонку Маша, чтобы зашла в Discord",
            "Правь Маше сообщение в Telegram", "Правь на колонке Маша громкость",
            "Жарюсь на солнце", "Правь в Telegram текст про Машу", "Правь Маше, чтобы зашла в Discord",
            "Отправь Маше деньги, чтобы купила книгу", "Отправь Маше в Telegram, чтобы зашла в Discord"] {
            assert!(intent(phrase).is_none(), "{phrase}");
        }
        for phrase in [
            example,
            "Сервис, передай Маше: как дела?",
            "Джарвис, передай Маше как дела",
        ] {
            let (to, op, body) = intent(phrase).unwrap().unwrap();
            assert_eq!(op, "message");
            assert_eq!(body, "как дела");
            assert_eq!(to.who.name, "Маша");
            assert_eq!(delivered(&body), "«как дела» передано.");
        }
        for phrase in [
            "Джервис, включи музыку на машину-колонку.",
            "Джарвис, включи музыку на Машиной колонке",
            "Включи музыку на колонке Маши",
            "Поставь музыку на колонку Маша",
        ] {
            let (to, op, query) = intent(phrase).unwrap().unwrap();
            assert_eq!(to.who.name, "Маша");
            assert_eq!(op, "play_there");
            assert_eq!(query, "");
        }
        for phrase in ["Включи на колонке Маши мою волну", "Джарвис, включи мою волну на колонке Маши",
            "Включи только на колонке Маши мою волну", "Поставь мою волну только на колонке Маши"] {
            let (to, op, query) = intent(phrase).unwrap().unwrap();
            assert_eq!((to.who.name.as_str(), op, query.as_str()), ("Маша", "play_there", "моя волна"));
        }
        assert!(intent("Включи стереопару").is_some());
        for phrase in [
            "Отключи стереопару",
            "Выключи стереопару",
            "Разъедини стереопару",
            "Раздели стереопару",
            "Отмени стереопару",
            "Расформируй стереопару",
            "Разорви пару",
            "Разъедини колонки",
            "Отключи мультирум",
            "Выйди из группы",
            "Играй только здесь",
            "Отключи стереопару со Спальней",
            "Разъедини стереопару с Машей",
            "Выключи стерео пару",
        ] {
            let (_, op, arg) = intent(phrase).unwrap_or_else(|| panic!("{phrase}")).unwrap();
            assert_eq!(op, "unpair", "{phrase}");
            assert!(arg.is_empty(), "{phrase}");
        }
        for nope in ["выключи свет", "отмени таймер", "включи стереопару", "раздели на два"] {
            assert!(!is_unpair_command(nope), "{nope}");
        }
        assert!(intent("Включи музыку во всем доме").unwrap().is_err());
        let third = peer("Кухня", 3);
        NET.lock()
            .unwrap()
            .as_mut()
            .unwrap()
            .peers
            .insert(third.who.id.clone(), third);
        assert!(
            intent("Перенеси музыку на другую колонку")
                .unwrap()
                .is_err()
        );
        let (to, _, _) = intent("Передай на кухню: обед готов").unwrap().unwrap();
        assert_eq!(to.who.name, "Кухня");
    }

    #[test]
    fn announcement_for_the_whole_house_is_recognized() {
        for (phrase, body, explicit) in [
            ("Джарвис, скажи всем, что ужин готов", "ужин готов", false),
            ("Объяви во всём доме: выходим через пять минут", "выходим через пять минут", true),
            ("Передай на все колонки обед готов", "обед готов", true),
            ("Скажи на всех колонках, что пора спать", "пора спать", true),
            ("Отправь сообщение всем: идём гулять", "идем гулять", false),
            ("Сообщи всем колонкам что пришёл курьер", "пришел курьер", true),
            ("Скажи всем в доме, чтобы шли ужинать", "чтобы шли ужинать", true),
            ("Объяви на всех станциях сообщение: свет отключат в шесть", "свет отключат в шесть", true),
            ("Скажи всем, что", "", false),
        ] {
            assert_eq!(broadcast_request(&voice::clean(phrase)), Some((body.to_owned(), explicit)), "{phrase}");
        }
        for phrase in [
            "Включи музыку везде", "Включи музыку во всём доме", "Играй везде", "Включи звук на всех колонках",
            "Скажи всем в телеграме привет", "Передай мне соль", "Скажи на кухне, что ужин готов",
            "Передай на кухню: обед готов", "Скажи всем на кухне, что ужин готов", "Отправь всем деньги",
            "Скажи, что всем пора спать", "Расскажи всем анекдот", "Скажи всемогущему привет",
        ] {
            assert!(broadcast_request(&voice::clean(phrase)).is_none(), "{phrase}");
        }
    }

    #[test]
    fn announcement_skips_this_speaker_and_reports_each_one() {
        let peer = |name: &str, id: u8, age: u64| Peer {
            who: test_home(name, 1, id).me,
            ip: Ipv4Addr::LOCALHOST,
            seen: Instant::now().checked_sub(Duration::from_secs(age)).unwrap_or_else(Instant::now),
            text_notes: true,
            wake_arb: false,
        };
        let me = peer("Миди", 1, 0);
        let mut list = vec![me.clone(), peer("Старая", 2, 120)];
        list.extend((10..20).map(|id| peer("Кухня", id, 0)));
        list.push(peer("Зал", 30, 0));
        list.push(peer("Детская", 31, 0));
        let (targets, extra) = broadcast_targets(&me.who.id, list);
        assert_eq!(targets.len(), MAX_BROADCAST);
        assert!(targets.iter().all(|p| p.who.id != me.who.id && p.who.name != "Старая"));
        // Колонки сверх предела не пропадают молча: их имена возвращаются для ответа.
        assert_eq!(extra.len(), 4);
        assert_eq!(&extra[2..], ["Зал", "Детская"]);
        let (none, none_extra) = broadcast_targets(&me.who.id, vec![me.clone()]);
        assert!(none.is_empty() && none_extra.is_empty());

        let ok = |n: &str| -> (String, ResultMsg<()>) { (n.to_owned(), Ok(())) };
        let busy = |n: &str| -> (String, ResultMsg<()>) { (n.to_owned(), Err(BUSY.to_owned())) };
        let lost = |n: &str| -> (String, ResultMsg<()>) { (n.to_owned(), Err(LOST.to_owned())) };
        assert_eq!(broadcast_summary("ужин готов", &[ok("Кухня"), ok("Спальня"), ok("Зал")]),
            "«ужин готов» передано на колонки «Кухня», «Спальня» и «Зал».");
        assert_eq!(broadcast_summary(" ужин готов ", &[ok("Кухня"), busy("Спальня")]),
            "«ужин готов» передано на колонку «Кухня». Колонка «Спальня» занята.");
        assert_eq!(broadcast_summary("ужин", &[busy("Кухня"), busy("Зал"), lost("Детская"), lost("Спальня")]),
            "Сообщение не передано. Колонки «Кухня» и «Зал» заняты. Не удалось передать на колонки «Детская» и «Спальня».");
        assert_eq!(broadcast_summary("ужин", &[]), NOBODY);
        let many = |n: &str| -> (String, ResultMsg<()>) { (n.to_owned(), Err(TOO_MANY.to_owned())) };
        assert_eq!(broadcast_summary("ужин", &[ok("Кухня"), many("Зал")]),
            format!("«ужин» передано на колонку «Кухня». За один раз объявление уходит не больше чем на {MAX_BROADCAST} колонок, поэтому колонка «Зал» его не получила."));
        assert_eq!(broadcast_summary("ужин", &[ok("Кухня"), many("Зал"), many("Детская")]),
            format!("«ужин» передано на колонку «Кухня». За один раз объявление уходит не больше чем на {MAX_BROADCAST} колонок, поэтому колонки «Зал» и «Детская» его не получили."));
    }

    #[test]
    fn announcement_goes_from_this_speaker_to_the_whole_house() {
        let _house = HOUSE.lock().unwrap_or_else(|e| e.into_inner());
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                *NET.lock().unwrap() = None;
            }
        }
        voice::clear_prompt();
        let network = Network {
            home: test_home("Миди", 1, 1),
            app: Weak::new(),
            peers: BTreeMap::new(),
            last_sync: None,
        };
        assert!(NET.lock().unwrap().replace(network).is_none());
        let _reset = Reset;
        let (to, op, body) = intent("Джарвис, скажи всем, что ужин готов").unwrap().unwrap();
        assert_eq!((to.who.name.as_str(), op, body.as_str()), ("Миди", "message_all", "ужин готов"));
        assert!(matches("Объяви во всём доме: выходим"));
        assert!(dictating("Скажи всем, что"));
        // Неявное «скажи всем…» удерживает диктовку, но не отменяет заглушение
        // побочного разговора: без имени ассистента это может быть реплика людям рядом.
        assert!(dictating("Скажи всем, что я задержусь"));
        assert!(!addressed_note("Скажи всем, что я задержусь"));
        assert!(addressed_note("Объяви во всём доме: я задержусь"));
        assert!(addressed_note("Передай на все колонки, что ужин готов"));
        // Музыка везде — не объявление: без других колонок это прежний ответ о связи.
        assert_eq!(intent("Включи музыку везде").unwrap().err().as_deref(), Some(LOST));
        // Колонка без дома: простое «скажи всем» остаётся разговором с ассистентом.
        NET.lock().unwrap().as_mut().unwrap().home.key = None;
        assert!(intent("Скажи всем, что ужин готов").is_none());
        assert!(!dictating("Скажи всем, что"));
        assert!(intent("Объяви на всех колонках: ужин готов").unwrap().is_err());
    }

    #[test]
    fn bluetooth_speaker_is_not_mistaken_for_a_station() {
        let _house = HOUSE.lock().unwrap_or_else(|e| e.into_inner());
        let who = |name: &str, id| Peer {
            who: test_home(name, 1, id).me,
            ip: Ipv4Addr::LOCALHOST,
            seen: Instant::now(),
            text_notes: true,
            wake_arb: false,
        };
        let check = |me: &str, other: &str, test: &dyn Fn()| {
            struct Reset;
            impl Drop for Reset {
                fn drop(&mut self) {
                    *NET.lock().unwrap() = None;
                }
            }
            let peer = who(other, 2);
            let _reset = Reset;
            *NET.lock().unwrap() = Some(Network {
                home: test_home(me, 1, 1),
                app: Weak::new(),
                peers: BTreeMap::from([(peer.who.id.clone(), peer)]),
                last_sync: None,
            });
            test();
        };
        let error = |phrase| intent_in(phrase, false).unwrap_or_else(|| panic!("{phrase}")).err();
        // Обе Станции без имени.
        check("Колонка", "Колонка", &|| {
            for phrase in ["Перенеси музыку на колонку", "Перенеси звук на колонку", "Включи музыку на колонке", "Переключи музыку на колонку"] {
                assert_eq!(error(phrase).unwrap(), "Уточните имя колонки. Названия должны различаться.", "{phrase}");
                assert!(intent_in(phrase, true).is_none(), "{phrase}");
            }
            // Разговор с другой Станцией Bluetooth не касается.
            assert!(intent_in("Передай на колонку: обед готов", true).is_some());
            assert!(intent_in("Включи музыку на всех колонках", true).is_some());
            assert!(intent_in("Перенеси музыку на другую колонку", true).unwrap().is_ok());
        });
        check("Миди", "Кухня", &|| {
            for phrase in ["Перенеси музыку на колонку Гинзу", "Перенеси музыку на Гинзу", "Включи на колонке Гинзу джаз", "Включи джаз на колонке Гинзу"] {
                assert_eq!(error(phrase).unwrap(), "Не нашёл такую колонку в доме.", "{phrase}");
                assert!(intent_in(phrase, true).is_none(), "{phrase}");
            }
            // Названная Станция по-прежнему получает команду, а незнакомый адресат — отказ.
            for (phrase, op) in [("Перенеси музыку на кухню", "move"), ("Включи джаз на колонке Кухня", "play_there"), ("Позвони на кухню", "call")] {
                let (to, got, _) = intent_in(phrase, true).unwrap_or_else(|| panic!("{phrase}")).unwrap();
                assert_eq!((to.who.name.as_str(), got), ("Кухня", op), "{phrase}");
            }
            for phrase in ["Позвони на колонку Гинзу", "Передай на колонку Гинзу: обед готов", "Включи стереопару с Гинзу"] {
                assert!(intent_in(phrase, true).unwrap_or_else(|| panic!("{phrase}")).is_err(), "{phrase}");
            }
        });
    }

    #[test]
    fn call_commands_cannot_accept_a_live_or_already_closed_line() {
        for cmd in ["Джарвис, заверши звонок", "Сбрось звонок!", "положи трубку"] {
            assert_eq!(call_decision(LIVE, cmd, "Джарвис"), Some(END));
            assert_eq!(call_decision(RING, cmd, "Джарвис"), Some(END));
            assert_eq!(call_decision(END, cmd, "Джарвис"), None);
        }
        assert_eq!(call_decision(RING, "Атлас, ответь на звонок", "Атлас"), Some(CONFIRM));
        assert_eq!(call_decision(LIVE, "ответь", "Джарвис"), None);
        assert_eq!(call_decision(RING, "да", "Джарвис"), None);
    }

    #[test]
    fn explicit_voice_answers_and_call_signals() {
        for wake in ["Алиса", "Яндекс", "Джарвис", "Сириус"] {
            assert_eq!(
                voice_decision(&format!("{wake}, ответь!"), wake),
                Some(ACCEPT)
            );
            let spoken = invitation("Паша", wake);
            assert!(spoken.starts_with("Вам звонит Павел."));
            assert!(spoken.contains(&format!("«{wake}, ответь»")));
            assert_eq!(voice_decision(&spoken, wake), None);
        }
        assert!(invitation("Маша", "").contains("кнопку паузы"));
        assert_eq!(voice_decision("Отклони.", "Джарвис"), Some(END));
        for phrase in ["Да!", "Нет.", "Джарвис", "да нет", "ответь Маше", ""]
        {
            assert_eq!(voice_decision(phrase, "Джарвис"), None);
        }
        for tones in [RINGBACK, RINGTONE, CONNECTED] {
            let pcm = signal_pcm(tones);
            assert!(pcm.iter().any(|x| *x > 3000));
            assert_eq!(pcm.first(), Some(&0));
            assert_eq!(pcm.last(), Some(&0));
        }
    }
    #[test]
    fn ringing_requires_acceptance_and_hangup_releases_line() {
        let line = Line::take("Лайт", RING).unwrap();
        assert!(!on_call());
        line.0.phase.store(CONFIRM, Release);
        assert!(call_button());
        assert_eq!(line.phase(), CONFIRM);
        line.0.phase.store(RING, Release);
        assert!(Line::take("Миди", WAIT).is_none());
        assert!(call_button());
        assert_eq!(line.phase(), ACCEPT);
        assert!(!on_call());
        assert!(call_button());
        assert_eq!(line.phase(), ACCEPT);
        line.0.phase.store(LIVE, Release);
        assert!(call_button());
        assert_eq!(line.phase(), END);
        drop(line);
        assert!(!call_button());
        let outgoing = Line::take("Миди", WAIT).unwrap();
        assert!(call_button());
        assert_eq!(outgoing.phase(), END);
    }

    #[test]
    fn targeted_schedule_only_creates_timer_and_reminder() {
        let dir = std::env::temp_dir().join(hex::encode(random().unwrap()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = crate::timers::Timers::open(dir.join("test.json"));
        let z = jiff::Zoned::now();
        for cmd in [
            "заведи таймер у маши на пять минут",
            "напомни маше через пять минут сделать уроки",
        ] {
            let (_, body) = parse(cmd, "Маша").unwrap();
            schedule(&db, &z, &body, false).unwrap();
        }
        assert!(schedule(&db, &z, "отмени все таймеры", false).is_err());
        let list = db.list();
        assert_eq!(list.len(), 2);
        assert_eq!(
            list.iter()
                .filter(|i| i.kind == crate::timers::Kind::Timer)
                .count(),
            1
        );
        assert_eq!(
            list.iter()
                .filter(|i| i.kind == crate::timers::Kind::Reminder)
                .count(),
            1
        );
        assert!(
            list.iter()
                .all(|i| i.deadline() - z.timestamp().as_second() == 300)
        );
        assert!(list.iter().any(|i| i.label == "сделать уроки"));
        let _ = std::fs::remove_file(dir.join("test.json"));
        let _ = std::fs::remove_dir(dir);
    }
    #[test]
    fn authenticated_discovery() {
        let h = test_home("Маша", 1, 1);
        let b = beacon(&h).unwrap();
        assert!(!b.windows("Маша".len()).any(|s| s == "Маша".as_bytes()));
        assert!(parse_beacon(&b, &h).is_none());
        assert!(parse_beacon(&b, &test_home("Кухня", 2, 2)).is_none());
        assert_eq!(
            parse_beacon(&b, &test_home("Кухня", 1, 2)).unwrap().name,
            "Маша"
        );
    }
    #[tokio::test]
    async fn encrypted_pair_roundtrip() {
        let sock = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = sock.local_addr().unwrap();
        let task = tokio::spawn(async move {
            let mut l = Link::connect(
                sock.accept().await.unwrap().0,
                &test_home("Маша", 1, 1),
                true,
            )
            .await
            .unwrap();
            assert_eq!(l.peer.name, "Кухня");
            for i in 0..4 {
                assert_eq!(l.read().await.unwrap(), vec![i; 24000]);
                l.send(vec![i; 640]).await.unwrap();
            }
        });
        let mut l = Link::connect(
            TcpStream::connect(addr).await.unwrap(),
            &test_home("Кухня", 1, 2),
            false,
        )
        .await
        .unwrap();
        assert_eq!(l.peer.name, "Маша");
        for i in 0..4 {
            l.send(vec![i; 24000]).await.unwrap();
            assert_eq!(l.read().await.unwrap(), vec![i; 640]);
        }
        task.await.unwrap();
    }
    fn score(prob: f32, level: f32, id: &str) -> WakeScore {
        WakeScore { prob, level, id: id.into() }
    }
    #[test]
    fn wake_arb_louder_wins_then_prob_then_id() {
        let mine = score(0.9, -20.0, "b");
        assert!(wake_loser(&mine, &[score(0.1, -18.0, "a")])); // громче на 2 дБ — пир сильнее
        assert!(!wake_loser(&mine, &[score(0.99, -21.5, "a")])); // тише на децибел — я сильнее
        assert!(wake_loser(&mine, &[score(0.95, -20.4, "a")])); // тот же децибел — решает prob
        assert!(!wake_loser(&mine, &[score(0.8, -20.4, "a")]));
        assert!(wake_loser(&score(0.9, -20.0, "b"), &[score(0.9, -20.0, "a")])); // полный tie — меньший id
        assert!(!wake_loser(&score(0.9, -20.0, "a"), &[score(0.9, -20.0, "b")]));
        assert!(!wake_loser(&mine, &[]));
        // Регрессия цикла на трёх колонках: ровно одна не сдаётся.
        let (a, b, c) = (score(0.1, -20.0, "a"), score(0.5, -20.4, "b"), score(0.9, -21.2, "c"));
        let all = [a.clone(), b.clone(), c.clone()];
        assert!(wake_loser(&a, &all));
        assert!(!wake_loser(&b, &all));
        assert!(wake_loser(&c, &all));
    }
    #[test]
    fn wake_reply_and_parse_roundtrip() {
        assert_eq!(wake_reply_for(None, "me", "peer", 0.9, -20.0), ("ok".into(), false));
        assert_eq!(
            wake_reply_for(Some((0.7, -25.0)), "me", "peer", 0.9, -20.0),
            ("prob=0.7;level=-25".into(), true) // пир громче — сдаюсь, но сообщаю свои
        );
        assert_eq!(
            wake_reply_for(Some((0.7, -15.0)), "me", "peer", 0.9, -20.0),
            ("prob=0.7;level=-15".into(), false)
        );
        assert_eq!(parse_wake_reply("prob=0.7;level=-25"), Some((0.7, -25.0)));
        assert_eq!(parse_wake_reply("ok"), None);
        assert_eq!(parse_wake_reply("level=-25;prob=0.7"), None);
    }
    #[test]
    fn wake_arb_half_enabled_reports_score_without_surrendering() {
        // Если на этой колонке wake_arb выключен, она всё равно отдаёт свой замер,
        // чтобы сосед с wake_arb=true уступил громкой этой колонке, а сама тихая — не сдаётся.
        let (reply, surrender) = wake_incoming_decision(Some((0.8, -15.0, 42)), false, "me", "peer", 0.9, -25.0);
        assert_eq!(reply, "prob=0.8;level=-15");
        assert_eq!(surrender, None);
        let (reply, surrender) = wake_incoming_decision(Some((0.7, -28.0, 42)), false, "me", "peer", 0.9, -15.0);
        assert_eq!(reply, "prob=0.7;level=-28");
        assert_eq!(surrender, None);
        // При включённом wake_arb проигравшая колонка уступает строго свой epoch.
        let (reply, surrender) = wake_incoming_decision(Some((0.7, -28.0, 77)), true, "me", "peer", 0.9, -15.0);
        assert_eq!(reply, "prob=0.7;level=-28");
        assert_eq!(surrender, Some(77));
        // А пир с wake_arb=true, получивший наш более громкий ответ, проигрывает.
        assert!(wake_loser(&score(0.9, -25.0, "peer"), &[score(0.8, -15.0, "me")]));
    }
    #[tokio::test]
    async fn unknown_request_variant_closes_link_without_answer() {
        // Компат-основа Caps-зонда: старая колонка на неизвестный вариант молча рвёт линк.
        let sock = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = sock.local_addr().unwrap();
        let task = tokio::spawn(async move {
            incoming(sock.accept().await.unwrap().0, test_home("Маша", 1, 1)).await
        });
        let mut l = Link::connect(
            TcpStream::connect(addr).await.unwrap(),
            &test_home("Кухня", 1, 2),
            false,
        )
        .await
        .unwrap();
        l.send(br#"{"no_such_request":true}"#.to_vec()).await.unwrap();
        assert!(l.read().await.is_err());
        let res = tokio::time::timeout(Duration::from_secs(3), task).await;
        assert!(matches!(res.unwrap(), Ok(Err(_))));
    }
}

#[test]
fn backlight_is_an_absolute_state_with_pair_identity() {
    for enabled in [true, false] {
        let msg = Request::SetBacklight { key: [7; 16], enabled };
        let raw = serde_json::to_vec(&msg).unwrap();
        let Request::SetBacklight { key, enabled: value } = serde_json::from_slice(&raw).unwrap() else { panic!() };
        assert_eq!((key, value), ([7; 16], enabled));
    }
}

pub(super) fn is_station3(id: &str) -> bool {
    NET.lock().unwrap().as_ref().and_then(|n| n.peers.get(id))
        .is_some_and(|p| p.who.model.as_deref() == Some("station3"))
}
