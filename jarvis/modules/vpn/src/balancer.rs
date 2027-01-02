//! Multi-candidate VPN balancer runtime with latency tracking, cooldowns, and transparent failover.
use crate::{
    config::{BalancerStrategy, Config, Upstream},
    hysteria2::Hy2Session,
    protocol::{BoxIo, Target},
    transport,
};
use serde_json::{Value, json};
use std::{
    io,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::Semaphore,
};

const MAX_ATTEMPTS_PER_DIAL: usize = 4;
const PER_ATTEMPT_TIMEOUT: Duration = Duration::from_secs(5);
const BASE_COOLDOWN: Duration = Duration::from_secs(20);
const MAX_COOLDOWN: Duration = Duration::from_secs(120);
const MAX_PROBE_CANDIDATES: usize = 8;

#[derive(Default)]
struct CandidateHealth {
    rtt_ms: Option<u64>,
    cooldown_until: Option<Instant>,
    last_ok: Option<Instant>,
    failures: u32,
}

impl CandidateHealth {
    fn in_cooldown(&self, now: Instant) -> bool {
        self.cooldown_until.is_some_and(|until| now < until)
    }
    fn record_ok(&mut self, rtt_ms: Option<u64>) {
        self.failures = 0;
        self.cooldown_until = None;
        self.last_ok = Some(Instant::now());
        if let Some(ms) = rtt_ms {
            self.rtt_ms = Some(ms);
        }
    }
    fn record_fail(&mut self) {
        self.failures = self.failures.saturating_add(1);
        let shift = (self.failures.saturating_sub(1)).min(3);
        let secs = (BASE_COOLDOWN.as_secs() << shift).min(MAX_COOLDOWN.as_secs());
        self.cooldown_until = Some(Instant::now() + Duration::from_secs(secs));
    }
}

pub(crate) struct Candidate {
    pub config: Arc<Config>,
    pub tls: Arc<reality_tls::ClientConfig>,
    pub hy2: Option<Arc<Hy2Session>>,
    pub is_fallback: bool,
    health: Mutex<CandidateHealth>,
}

impl Candidate {
    fn build(config: Config, is_fallback: bool) -> Result<Self, String> {
        let config = Arc::new(config);
        let (tls, hy2) = match &config.upstream {
            Upstream::Hysteria2(_) => {
                let tls = transport::tls_config(&Config {
                    upstream: Upstream::Vless,
                    host: String::new(),
                    port: 1,
                    uuid: [0; 16],
                    tls: false,
                    insecure: false,
                    server_name: String::new(),
                    pinned_sha256: Vec::new(),
                    verify_names: Vec::new(),
                    websocket: false,
                    xhttp: None,
                    ws_host: String::new(),
                    ws_path: String::new(),
                    name: String::new(),
                    reality: None,
                    vision: false,
                    flow: String::new(),
                    fingerprint: crate::config::Fingerprint::Rustls,
                })?;
                (tls, Some(Hy2Session::new(config.clone())?))
            }
            _ => (transport::tls_config(&config)?, None),
        };
        Ok(Self {
            config,
            tls,
            hy2,
            is_fallback,
            health: Mutex::new(CandidateHealth::default()),
        })
    }

    pub(crate) async fn dial_tcp(&self, target: &Target) -> io::Result<BoxIo> {
        if let Some(hy2) = &self.hy2 {
            hy2.connect_tcp(target).await
        } else {
            transport::dial(&self.config, self.tls.clone(), target).await
        }
    }

    pub(crate) async fn associate_udp(
        &self,
        control: TcpStream,
        source: Target,
        limit: Arc<Semaphore>,
    ) -> io::Result<()> {
        if let Some(hy2) = &self.hy2 {
            hy2.associate_udp(control, source, limit).await
        } else {
            crate::udp::associate(control, source, self.config.clone(), self.tls.clone(), limit)
                .await
        }
    }

    pub(crate) fn close(&self) {
        if let Some(hy2) = &self.hy2 {
            hy2.close();
        }
    }

    pub(crate) fn supports_udp(&self) -> bool {
        self.config.supports_udp()
    }
}

pub(crate) struct BalancerRuntime {
    name: String,
    strategy: BalancerStrategy,
    candidates: Vec<Arc<Candidate>>,
    active: Mutex<Option<usize>>,
}

impl BalancerRuntime {
    pub(crate) fn new(config: &Config) -> Result<Arc<Self>, String> {
        let Upstream::Balancer(bal) = &config.upstream else {
            return Err("VPN: ожидался балансировщик".into());
        };
        let mut candidates = Vec::with_capacity(bal.primary.len() + bal.fallback.len());
        let mut last_err = None;
        for (is_fallback, list) in [(false, &bal.primary), (true, &bal.fallback)] {
            for item in list {
                match Candidate::build(clone_single_config(item), is_fallback) {
                    Ok(c) => candidates.push(Arc::new(c)),
                    Err(e) => last_err = Some(e),
                }
            }
        }
        if candidates.is_empty() {
            return Err(last_err
                .unwrap_or_else(|| "В балансировщике нет ни одного рабочего узла".into()));
        }
        Ok(Arc::new(Self {
            name: config.name.clone(),
            strategy: bal.strategy,
            candidates,
            active: Mutex::new(None),
        }))
    }

    pub(crate) fn supports_udp(&self) -> bool {
        self.candidates.iter().any(|c| c.supports_udp())
    }

    pub(crate) fn decorate_info(&self, info: &mut Value) {
        let active_idx = *self.active.lock().unwrap();
        if let Some(idx) = active_idx
            && let Some(c) = self.candidates.get(idx)
        {
            info["active_network"] = json!(c.config.probe_mode());
            if let Some(rtt) = c.health.lock().unwrap().rtt_ms {
                info["active_rtt_ms"] = json!(rtt);
            }
        }
        if !self.name.is_empty() {
            info["name"] = json!(self.name);
        }
    }

    fn ordered_indices(&self, require_udp: bool) -> Vec<usize> {
        let now = Instant::now();
        let active = *self.active.lock().unwrap();
        let mut primary_ok = Vec::new();
        let mut fallback_ok = Vec::new();
        let mut cooled_down = Vec::new();

        for (idx, c) in self.candidates.iter().enumerate() {
            if require_udp && !c.supports_udp() {
                continue;
            }
            let h = c.health.lock().unwrap();
            let entry = (
                idx,
                active == Some(idx),
                h.rtt_ms.unwrap_or(u64::MAX),
                h.cooldown_until,
                h.failures,
            );
            if h.in_cooldown(now) {
                cooled_down.push(entry);
            } else if c.is_fallback {
                fallback_ok.push(entry);
            } else {
                primary_ok.push(entry);
            }
        }

        let sort_entries = |list: &mut Vec<(usize, bool, u64, Option<Instant>, u32)>| match self
            .strategy
        {
            BalancerStrategy::LeastLoad => {
                list.sort_by_key(|&(idx, is_act, rtt, _, _)| (!is_act, rtt, idx));
            }
            BalancerStrategy::Fallback => {
                list.sort_by_key(|&(idx, is_act, _, _, _)| (!is_act, idx));
            }
        };
        sort_entries(&mut primary_ok);
        sort_entries(&mut fallback_ok);
        cooled_down.sort_by_key(|&(idx, _, _, until, fails)| (fails, until, idx));

        primary_ok
            .into_iter()
            .chain(fallback_ok)
            .chain(cooled_down)
            .map(|(idx, ..)| idx)
            .collect()
    }

    pub(crate) async fn dial_tcp(&self, target: &Target) -> io::Result<BoxIo> {
        let order = self.ordered_indices(false);
        if order.is_empty() {
            return Err(io::Error::other("[balancer] no candidates available"));
        }
        let mut last_err = io::Error::other("[balancer] all candidates failed");
        let limit = order.len().min(MAX_ATTEMPTS_PER_DIAL);
        for idx in order.into_iter().take(limit) {
            let candidate = &self.candidates[idx];
            let started = Instant::now();
            match tokio::time::timeout(PER_ATTEMPT_TIMEOUT, candidate.dial_tcp(target)).await {
                Ok(Ok(io)) => {
                    let ms = started.elapsed().as_millis() as u64;
                    let mut h = candidate.health.lock().unwrap();
                    let rtt = h.rtt_ms.unwrap_or(ms);
                    h.record_ok(Some(rtt));
                    drop(h);
                    *self.active.lock().unwrap() = Some(idx);
                    return Ok(io);
                }
                Ok(Err(e)) => {
                    candidate.health.lock().unwrap().record_fail();
                    last_err = e;
                }
                Err(_) => {
                    candidate.health.lock().unwrap().record_fail();
                    last_err = io::Error::new(
                        io::ErrorKind::TimedOut,
                        "[balancer] candidate dial timed out",
                    );
                }
            }
        }
        Err(last_err)
    }

    pub(crate) fn best_udp_candidate(&self) -> Option<Arc<Candidate>> {
        let idx = self.ordered_indices(true).into_iter().next()?;
        self.candidates.get(idx).cloned()
    }

    /// Lightweight one-shot warm-up that discovers the fastest working candidate on start.
    pub(crate) async fn warmup(self: Arc<Self>) {
        let indices = select_probe_indices(&self.candidates, 4);
        let sem = Arc::new(Semaphore::new(3));
        let mut set = tokio::task::JoinSet::new();
        for idx in indices {
            let c = self.candidates[idx].clone();
            let sem = sem.clone();
            set.spawn(async move {
                let Ok(_permit) = sem.acquire_owned().await else {
                    return (idx, None);
                };
                let res = probe_candidate(&c, Duration::from_secs(4)).await;
                (idx, res.ok().map(|(ms, _)| ms))
            });
        }
        let mut best: Option<(usize, u64)> = None;
        while let Some(joined) = set.join_next().await {
            let Ok((idx, Some(ms))) = joined else {
                continue;
            };
            self.candidates[idx].health.lock().unwrap().record_ok(Some(ms));
            if best.is_none_or(|(_, best_ms)| ms < best_ms) {
                best = Some((idx, ms));
            }
        }
        if let Some((idx, _)) = best {
            *self.active.lock().unwrap() = Some(idx);
        }
    }

    pub(crate) async fn probe(&self, timeout_ms: u64) -> Result<Value, String> {
        let indices = select_probe_indices(&self.candidates, MAX_PROBE_CANDIDATES);
        if indices.is_empty() {
            return Ok(json!({
                "ok": false,
                "mode": "balancer",
                "error": "в балансировщике нет узлов",
            }));
        }
        let timeout = Duration::from_millis(timeout_ms);
        let sem = Arc::new(Semaphore::new(4));
        let mut set = tokio::task::JoinSet::new();
        for idx in indices {
            let c = self.candidates[idx].clone();
            let sem = sem.clone();
            set.spawn(async move {
                let Ok(_permit) = sem.acquire_owned().await else {
                    return (idx, Err("отменено".to_string()));
                };
                (idx, probe_candidate(&c, timeout).await)
            });
        }
        let mut tested = 0usize;
        let mut alive = 0usize;
        let mut best: Option<(usize, u64, u16)> = None;
        let mut first_err: Option<String> = None;
        while let Some(joined) = set.join_next().await {
            let Ok((idx, outcome)) = joined else { continue };
            tested += 1;
            match outcome {
                Ok((ms, code)) if (200..400).contains(&code) => {
                    alive += 1;
                    self.candidates[idx].health.lock().unwrap().record_ok(Some(ms));
                    if best.is_none_or(|(_, bms, _)| ms < bms) {
                        best = Some((idx, ms, code));
                    }
                }
                Ok((_, code)) => {
                    first_err.get_or_insert_with(|| format!("ответ HTTP {code}"));
                }
                Err(e) => {
                    self.candidates[idx].health.lock().unwrap().record_fail();
                    first_err.get_or_insert(e);
                }
            }
        }
        if let Some((idx, ms, code)) = best {
            *self.active.lock().unwrap() = Some(idx);
            let active_net = self.candidates[idx].config.probe_mode();
            Ok(json!({
                "ok": true,
                "ms": ms,
                "code": code,
                "mode": "balancer",
                "active_network": active_net,
                "alive": alive,
                "tested": tested,
            }))
        } else {
            Ok(json!({
                "ok": false,
                "mode": "balancer",
                "alive": 0,
                "tested": tested,
                "error": first_err.unwrap_or_else(|| "ни один сервер балансировщика не ответил".into()),
            }))
        }
    }

    pub(crate) fn close(&self) {
        for c in &self.candidates {
            c.close();
        }
    }
}

/// Picks up to `limit` candidates favoring primary nodes and diverse protocols (e.g. VLESS + Hy2).
fn select_probe_indices(candidates: &[Arc<Candidate>], limit: usize) -> Vec<usize> {
    let mut selected = Vec::new();
    let mut seen_proto = std::collections::BTreeSet::new();
    for (idx, c) in candidates.iter().enumerate() {
        if c.is_fallback {
            continue;
        }
        if seen_proto.insert(c.config.probe_mode()) {
            selected.push(idx);
            if selected.len() >= limit {
                return selected;
            }
        }
    }
    for (idx, c) in candidates.iter().enumerate() {
        if !c.is_fallback && !selected.contains(&idx) {
            selected.push(idx);
            if selected.len() >= limit {
                return selected;
            }
        }
    }
    for (idx, c) in candidates.iter().enumerate() {
        if c.is_fallback && !selected.contains(&idx) {
            selected.push(idx);
            if selected.len() >= limit {
                return selected;
            }
        }
    }
    selected
}

pub(crate) async fn probe_candidate(candidate: &Candidate, timeout: Duration) -> Result<(u64, u16), String> {
    let target = Target {
        address: crate::protocol::Address::Domain(b"www.gstatic.com".to_vec()),
        port: 80,
    };
    let started = Instant::now();
    let res = tokio::time::timeout(timeout, async {
        let mut io = candidate.dial_tcp(&target).await.map_err(|e| e.to_string())?;
        io.write_all(
            b"GET /generate_204 HTTP/1.1\r\nHost: www.gstatic.com\r\nConnection: close\r\n\r\n",
        )
        .await
        .map_err(|e| format!("[probe] {e}"))?;
        io.flush().await.map_err(|e| format!("[probe] {e}"))?;
        let mut buf = [0u8; 64];
        let mut n = 0usize;
        while n < buf.len() {
            let k = io
                .read(&mut buf[n..])
                .await
                .map_err(|e| format!("[probe] {e}"))?;
            if k == 0 {
                break;
            }
            n += k;
            if buf[..n].windows(2).any(|w| w == b"\r\n") {
                break;
            }
        }
        let line = std::str::from_utf8(&buf[..n])
            .unwrap_or("")
            .lines()
            .next()
            .unwrap_or("");
        line.strip_prefix("HTTP/1.")
            .and_then(|s| s.split_whitespace().nth(1))
            .and_then(|s| s.parse::<u16>().ok())
            .ok_or_else(|| "неверный HTTP-ответ через VPN".to_string())
    })
    .await;
    let ms = started.elapsed().as_millis() as u64;
    match res {
        Ok(Ok(code)) => Ok((ms, code)),
        Ok(Err(e)) => Err(e),
        Err(_) => Err("таймаут проверки".into()),
    }
}

fn clone_single_config(src: &Config) -> Config {
    let upstream = match &src.upstream {
        Upstream::Vless => Upstream::Vless,
        Upstream::Hysteria2(h) => Upstream::Hysteria2(crate::config::Hy2Config {
            auth: h.auth.clone(),
            obfs_salamander: h.obfs_salamander.clone(),
            mport: h.mport.clone(),
            down_mbps: h.down_mbps,
        }),
        Upstream::Socks5 { auth } => Upstream::Socks5 {
            auth: auth.as_ref().map(|a| crate::config::ProxyAuth {
                user: a.user.clone(),
                pass: a.pass.clone(),
            }),
        },
        Upstream::Http { auth } => Upstream::Http {
            auth: auth.as_ref().map(|a| crate::config::ProxyAuth {
                user: a.user.clone(),
                pass: a.pass.clone(),
            }),
        },
        Upstream::Balancer(_) => unreachable!("nested balancers are rejected during parse"),
    };
    Config {
        upstream,
        host: src.host.clone(),
        port: src.port,
        uuid: src.uuid,
        tls: src.tls,
        insecure: src.insecure,
        server_name: src.server_name.clone(),
        pinned_sha256: src.pinned_sha256.clone(),
        verify_names: src.verify_names.clone(),
        websocket: src.websocket,
        xhttp: src.xhttp.clone(),
        ws_host: src.ws_host.clone(),
        ws_path: src.ws_path.clone(),
        name: src.name.clone(),
        reality: src.reality.as_ref().map(|r| crate::config::Reality {
            public_key: r.public_key,
            short_id: r.short_id,
        }),
        vision: src.vision,
        flow: src.flow.clone(),
        fingerprint: src.fingerprint,
    }
}
