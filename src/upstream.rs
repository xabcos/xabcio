//! One probe per socket. Load belongs to a rule and follows its in-flight work.
use crate::{config::Config, router::Live};
use async_trait::async_trait;
use pingora::{server::ShutdownWatch, services::background::BackgroundService};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet, hash_map::Entry},
    net::{IpAddr, SocketAddr, ToSocketAddrs},
    sync::{
        Arc,
        atomic::{AtomicU8, AtomicUsize, Ordering::Relaxed},
    },
    time::Duration,
};
use tokio::{
    net::TcpStream,
    sync::Notify,
    task::JoinSet,
    time::{Instant, sleep, sleep_until, timeout, timeout_at},
};

pub type Origins = HashMap<SocketAddr, Arc<AtomicU8>>;
type Origin = (SocketAddr, Arc<AtomicU8>);

pub struct Resolver<'a> {
    pub origins: Origins,
    prior: Option<&'a Origins>,
    answers: HashMap<String, Vec<Origin>>,
    local: HashSet<IpAddr>,
    web_ports: HashSet<u16>,
    tcp: HashMap<u16, IpAddr>,
}
impl<'a> Resolver<'a> {
    pub fn new(config: &Config, prior: Option<&'a Origins>) -> Result<Self, String> {
        let g = &config.gateway;
        let mut local = HashSet::from([g.listen.ip().to_canonical(), g.admin.ip().to_canonical()]);
        let mut web_ports = HashSet::from([g.listen.port(), g.admin.port()]);
        if let Some(a) = g.https {
            web_ports.insert(a.port());
            local.insert(a.ip().to_canonical());
        }
        let mut tcp = HashMap::new();
        if !config.streams.is_empty() {
            // Wildcard listeners also accept connections to the node's private addresses.
            for addr in nix::ifaddrs::getifaddrs()
                .map_err(|e| e.to_string())?
                .filter_map(|iface| iface.address)
            {
                if let Some(a) = addr.as_sockaddr_in() {
                    local.insert(IpAddr::V4(a.ip()));
                }
                if let Some(a) = addr.as_sockaddr_in6() {
                    local.insert(IpAddr::V6(a.ip()).to_canonical());
                }
            }
            for r in &config.streams {
                tcp.insert(r.listen.port(), r.listen.ip());
                local.insert(r.listen.ip().to_canonical());
            }
        }
        Ok(Self {
            origins: Origins::new(),
            prior,
            answers: HashMap::new(),
            local,
            web_ports,
            tcp,
        })
    }

    pub fn resolve(&mut self, raw: &str, host: &str, port: u16) -> Result<&[Origin], String> {
        let key = format!("{host}:{port}");
        match self.answers.entry(key) {
            Entry::Occupied(entry) => Ok(entry.into_mut()),
            Entry::Vacant(entry) => {
                let addrs: Vec<_> = (host, port)
                    .to_socket_addrs()
                    .map_err(|e| format!("无法解析「{raw}」 {e}"))?
                    .collect();
                if addrs.is_empty() {
                    return Err(format!("「{raw}」未解析到任何地址"));
                }
                for addr in &addrs {
                    let ip = addr.ip().to_canonical();
                    let local = ip.is_loopback() || self.local.contains(&ip);
                    // A private listener and a loopback service can share a port.
                    let points_to_tcp = self.tcp.get(&port).is_some_and(|bind| {
                        *bind == ip
                            || (bind.is_unspecified() && local && (bind.is_ipv6() || ip.is_ipv4()))
                    });
                    if ip.is_unspecified()
                        || ip.is_multicast()
                        || (local && self.web_ports.contains(&port))
                        || points_to_tcp
                    {
                        return Err(format!("请勿将上游「{raw}」指向本机网关或管理端口"));
                    }
                }
                let origins = addrs.into_iter().map(|addr| {
                    let health = self.origins.entry(addr).or_insert_with(|| {
                        self.prior
                            .and_then(|old| old.get(&addr))
                            .cloned()
                            .unwrap_or_default()
                    });
                    (addr, health.clone())
                });
                Ok(entry.insert(origins.collect()))
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Balance {
    #[default]
    RoundRobin,
    LeastActive,
}

impl Balance {
    pub fn round_robin(&self) -> bool {
        *self == Self::RoundRobin
    }
}

// Held by the HTTP context or TCP tunnel, including cancellation and errors.
pub struct Lease(Arc<AtomicUsize>);
impl Drop for Lease {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Relaxed);
    }
}

pub struct Target<T> {
    pub addr: SocketAddr,
    pub peer: T,
    pub(crate) health: Arc<AtomicU8>,
    active: Option<Arc<AtomicUsize>>,
}
pub(crate) const UNKNOWN: u8 = 0;
pub(crate) const UP: u8 = 1;
pub(crate) const DOWN: u8 = 2;
impl<T> Target<T> {
    pub fn new((addr, health): &Origin, peer: T) -> Self {
        Self {
            addr: *addr,
            peer,
            health: health.clone(),
            active: None,
        }
    }
    pub fn track(&self) -> Option<Lease> {
        let count = self.active.as_ref()?;
        count.fetch_add(1, Relaxed);
        Some(Lease(count.clone()))
    }
    // A failed dial must not make a peer look attractive just because its
    // load dropped to zero. Only an active probe may mark it down or back up.
    pub fn defer(&self) {
        let _ = self.health.compare_exchange(UP, UNKNOWN, Relaxed, Relaxed);
    }

    pub fn status(&self) -> &'static str {
        match self.health.load(Relaxed) {
            UP => "up",
            DOWN => "down",
            _ => "pending",
        }
    }
}

pub struct Pool<T> {
    peers: Vec<Target<T>>,
    next: AtomicUsize,
}
impl<T> std::ops::Deref for Pool<T> {
    type Target = [Target<T>];
    fn deref(&self) -> &Self::Target {
        &self.peers
    }
}
impl<T> Pool<T> {
    pub fn new(mut peers: Vec<Target<T>>, balance: Balance, previous: Option<&Self>) -> Self {
        if balance == Balance::LeastActive {
            let mut counts: HashMap<_, _> = previous
                .into_iter()
                .flat_map(|p| p.iter())
                .filter_map(|t| Some((t.addr, t.active.clone()?)))
                .collect();
            for t in &mut peers {
                t.active = Some(counts.entry(t.addr).or_default().clone());
            }
        }
        Self {
            peers,
            next: AtomicUsize::new(0),
        }
    }

    pub fn report(&self) -> serde_json::Value {
        serde_json::Value::Array(
            self.iter()
                .map(|t| {
                    let mut row = serde_json::json!({"addr":t.addr,"health":t.status()});
                    if let Some(count) = &t.active {
                        row["active"] = serde_json::json!(count.load(Relaxed));
                    }
                    row
                })
                .collect(),
        )
    }
    pub fn select(&self, skip: Option<SocketAddr>) -> Option<&Target<T>> {
        let n = self.len();
        if n <= 1 {
            let t = self.first()?;
            return (skip != Some(t.addr) && t.health.load(Relaxed) != DOWN).then_some(t);
        }
        // Known healthy peers outrank pending probes. Rotate ties, including
        // ordinary round robin where all loads are zero.
        let mut start = self.next.load(Relaxed);
        loop {
            let mut best = None;
            let mut rank = (true, usize::MAX);
            for i in (start..n).chain(0..start) {
                let t = &self.peers[i];
                let health = t.health.load(Relaxed);
                if health == DOWN || skip == Some(t.addr) {
                    continue;
                }
                let score = (
                    health == UNKNOWN,
                    t.active.as_ref().map_or(0, |c| c.load(Relaxed)),
                );
                if score < rank {
                    best = Some(i);
                    rank = score;
                    if rank == (false, 0) {
                        break;
                    }
                }
            }
            let i = best?;
            let next = if i + 1 == n { 0 } else { i + 1 };
            match self
                .next
                .compare_exchange_weak(start, next, Relaxed, Relaxed)
            {
                Ok(_) => return Some(&self.peers[i]),
                Err(actual) => start = actual,
            }
        }
    }
}

pub struct Probes(pub Live, pub Arc<Notify>);

// Return only failed sockets for the short retry cycle.
async fn probe(mut origins: impl Iterator<Item = Origin>) -> Vec<Origin> {
    let mut checks = JoinSet::new();
    let mut failed = Vec::new();
    loop {
        while checks.len() < 32
            && let Some((addr, health)) = origins.next()
        {
            checks.spawn(async move {
                let up = matches!(
                    timeout(Duration::from_secs(2), TcpStream::connect(addr)).await,
                    Ok(Ok(_))
                );
                health.store(if up { UP } else { DOWN }, Relaxed);
                (!up).then_some((addr, health))
            });
        }
        let Some(result) = checks.join_next().await else {
            return failed;
        };
        if let Ok(Some(origin)) = result {
            failed.push(origin);
        }
    }
}

impl Probes {
    pub(crate) async fn sweep(&self) {
        let sockets = self.0.load().origins.clone();
        let mut failed = probe(sockets.iter().map(|(&addr, h)| (addr, h.clone()))).await;
        let next = Instant::now() + Duration::from_secs(10);
        let mut delay = Duration::from_secs(1);
        while !failed.is_empty() && Instant::now() + delay < next {
            sleep(delay).await;
            // A large group of unreachable sockets must not postpone the next full sweep.
            let Ok(remaining) = timeout_at(next, probe(failed.into_iter())).await else {
                return;
            };
            failed = remaining;
            delay = Duration::from_secs(2);
        }
        sleep_until(next).await;
    }
}

#[async_trait]
impl BackgroundService for Probes {
    async fn start(&self, mut shutdown: ShutdownWatch) {
        loop {
            tokio::select! {
                _ = shutdown.changed() => break,
                _ = self.1.notified() => {},
                _ = self.sweep() => {},
            }
        }
    }
}
