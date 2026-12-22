use crate::config::{Config, Gateway, Rule};
use crate::{policy::Compiled, tls};
use arc_swap::ArcSwap;
use async_trait::async_trait;
use http::uri::Authority;
use pingora::{prelude::HttpPeer, server::ShutdownWatch, services::background::BackgroundService};
use std::path::Path;
use std::{
    collections::{HashMap, HashSet},
    net::{SocketAddr, ToSocketAddrs},
    sync::{
        Arc,
        atomic::{AtomicU8, AtomicU64, AtomicUsize, Ordering::Relaxed},
    },
    time::Duration,
};
use tokio::{
    net::TcpStream,
    sync::Notify,
    task::JoinSet,
    time::{sleep, timeout},
};

pub type Live = Arc<ArcSwap<Snapshot>>;

pub struct Snapshot {
    pub source: Arc<str>,
    pub previous: Option<Arc<str>>,
    pub version: u64,
    pub gateway: Gateway,
    pub certificates: HashMap<String, tls::Certificate>,
    pub routes: Vec<Arc<Route>>,
    hosts: HashMap<String, Vec<usize>>,
}

pub struct Route {
    pub rule: Rule,
    pub compiled: Compiled,
    pub file: Option<crate::files::File>,
    pub cache: Option<crate::cache::Public>,
    pub targets: Vec<Arc<Target>>,
    next: AtomicUsize,
    pub stats: Arc<Stats>,
}

#[derive(Default)]
pub struct Stats {
    pub requests: AtomicU64,
    pub active: AtomicU64,
    pub streams: AtomicU64,
    pub upstream_429: AtomicU64,
    pub gateway_429: AtomicU64,
    pub upstream_5xx: AtomicU64,
    pub gateway_5xx: AtomicU64,
    pub no_response: AtomicU64,
}

impl Stats {
    // The errors log uses exactly the same outcomes as response diagnostics.
    pub fn record(&self, status: u16, upstream: u16) -> bool {
        let counter = match status {
            0 => &self.no_response,
            429 if upstream == status => &self.upstream_429,
            429 => &self.gateway_429,
            500..=599 if upstream == status => &self.upstream_5xx,
            500..=599 => &self.gateway_5xx,
            _ => return false,
        };
        counter.fetch_add(1, Relaxed);
        true
    }
}

pub struct Target {
    pub addr: SocketAddr,
    peer: HttpPeer,
    health: AtomicU8,
}

const UNKNOWN: u8 = 0;
const UP: u8 = 1;
const DOWN: u8 = 2;

impl Target {
    pub fn status(&self) -> &'static str {
        match self.health.load(Relaxed) {
            UP => "up",
            DOWN => "down",
            _ => "pending",
        }
    }

    fn resolve(raw: &str, g: &Gateway, rule: &Rule) -> Result<Vec<Self>, String> {
        let tls = raw.starts_with("https://");
        let endpoint = raw
            .strip_prefix("https://")
            .or_else(|| raw.strip_prefix("http://"))
            .unwrap_or(raw);
        let invalid = || format!("上游地址「{raw}」无效，需要 主机:端口");
        let a = endpoint.parse::<Authority>().map_err(|_| invalid())?;
        let host = a.host().trim_matches(['[', ']']);
        let port = a.port_u16().filter(|p| *p != 0).ok_or_else(invalid)?;
        if host.is_empty() || endpoint.contains('@') || host.contains('*') {
            return Err(invalid());
        }
        let addrs = (host, port)
            .to_socket_addrs()
            .map_err(|e| format!("无法解析「{raw}」 {e}"))?;
        let mut targets = Vec::new();
        let connect = Duration::from_secs(rule.policy.connect_secs.unwrap_or(10));
        let io = Duration::from_secs(rule.timeout_secs);
        for addr in addrs {
            let ip = addr.ip().to_canonical();
            if ip.is_unspecified()
                || ip.is_multicast()
                || ((ip.is_loopback() || ip == g.listen.ip())
                    && (port == g.admin.port()
                        || port == g.listen.port()
                        || Some(port) == g.https.map(|a| a.port())))
            {
                return Err(format!("请勿将上游「{raw}」指向本机网关或管理端口"));
            }
            // All DNS resolution and peer setup take place before publication.
            let mut peer =
                HttpPeer::new(addr, tls, if tls { host.to_owned() } else { String::new() });
            peer.options.connection_timeout = Some(connect);
            peer.options.total_connection_timeout = Some(connect);
            peer.options.read_timeout = Some(io);
            peer.options.write_timeout = Some(io);
            peer.options.idle_timeout = Some(Duration::from_secs(60));
            targets.push(Self {
                addr,
                peer,
                health: AtomicU8::new(UNKNOWN),
            });
        }
        if targets.is_empty() {
            return Err(format!("「{raw}」未解析到任何地址"));
        }
        Ok(targets)
    }
}

impl Route {
    pub fn select(&self) -> Option<&HttpPeer> {
        let n = self.targets.len();
        if n == 0 {
            return None;
        }
        let i = if n == 1 {
            0
        } else {
            self.next.fetch_add(1, Relaxed) % n
        };
        self.targets[i..]
            .iter()
            .chain(&self.targets[..i])
            .find(|t| t.health.load(Relaxed) != DOWN)
            .map(|t| &t.peer)
    }
}

impl Snapshot {
    pub fn build(source: Arc<str>, old: Option<&Snapshot>, dir: &Path) -> Result<Self, String> {
        let Config {
            gateway,
            routes: rules,
        } = Config::parse(&source)?;
        if old.is_some_and(|s| !s.gateway.can_reload(&gateway)) {
            return Err(
                "热更新只允许修改路由和 gateway.access_log，其他网关设置需在本机修改并重启".into(),
            );
        }
        let certificates = tls::load(&gateway, dir)?;
        let mut hosts = HashMap::<String, Vec<usize>>::new();
        let mut routes = Vec::with_capacity(rules.len());
        let previous: HashMap<_, _> = old
            .into_iter()
            .flat_map(|s| s.routes.iter())
            .map(|r| (r.rule.identifier(), r))
            .collect();
        for (index, rule) in rules.into_iter().enumerate() {
            let mut targets = Vec::new();
            let mut seen = HashSet::new();
            for endpoint in &rule.targets {
                for t in Target::resolve(endpoint, &gateway, &rule)? {
                    if seen.insert((t.addr, t.peer.is_tls(), t.peer.sni.clone())) {
                        targets.push(Arc::new(t));
                    }
                }
            }
            let prior = previous.get(&rule.identifier()).copied();
            for domain in rule.domains() {
                hosts
                    .entry(domain.to_ascii_lowercase())
                    .or_default()
                    .push(index);
            }
            let route = if let Some(r) = prior.filter(|r| {
                r.rule == rule
                    && r.targets
                        .iter()
                        .map(|t| t.addr)
                        .eq(targets.iter().map(|t| t.addr))
            }) {
                Arc::clone(r)
            } else {
                let file = if rule.policy.acme {
                    gateway
                        .acme_root
                        .as_ref()
                        .map(|path| dir.join(path).join(".well-known/acme-challenge"))
                } else {
                    rule.policy
                        .file
                        .as_ref()
                        .map(|key| dir.join(&gateway.files[key]))
                };
                Arc::new(Route {
                    compiled: Compiled::new(&rule)?,
                    file: file.map(crate::files::File::new),
                    cache: rule.policy.public_cache.then(crate::cache::Public::new),
                    rule,
                    targets,
                    next: AtomicUsize::new(0),
                    stats: prior.map(|r| r.stats.clone()).unwrap_or_default(),
                })
            };
            routes.push(route);
        }
        for entries in hosts.values_mut() {
            entries.sort_by_key(|&i| {
                let r = &routes[i].rule;
                std::cmp::Reverse((r.policy.exact, r.path.len(), r.policy.pattern.is_some()))
            });
        }
        Ok(Self {
            previous: old.map(|s| s.source.clone()),
            version: old.map_or(1, |s| s.version + 1),
            source,
            gateway,
            certificates,
            routes,
            hosts,
        })
    }

    pub fn knows(&self, name: &str) -> bool {
        self.hosts.contains_key(name) || self.hosts.contains_key("*")
    }

    // Prefer an exact virtual host. Within a host, longest segment prefix wins.
    pub fn lookup(&self, host: &str, path: &str) -> Option<&Arc<Route>> {
        let find = |domain: &str| {
            self.hosts
                .get(domain)?
                .iter()
                .map(|&i| &self.routes[i])
                .find(|r| r.compiled.matches(&r.rule, path))
        };
        find(host).or_else(|| find("*"))
    }
}

pub struct Probes(pub Live, pub Arc<Notify>);

#[async_trait]
impl BackgroundService for Probes {
    async fn start(&self, mut shutdown: ShutdownWatch) {
        loop {
            let current = self.0.load_full();
            // Several paths can share an origin. Probe each socket once per sweep.
            let mut sockets = HashMap::<_, Vec<_>>::new();
            for t in current.routes.iter().flat_map(|r| &r.targets) {
                sockets.entry(t.addr).or_default().push(Arc::clone(t));
            }
            drop(current);
            let mut checks = JoinSet::new();
            for (addr, targets) in sockets {
                if checks.len() >= 32 {
                    checks.join_next().await;
                }
                checks.spawn(async move {
                    let up = matches!(
                        timeout(Duration::from_secs(2), TcpStream::connect(addr)).await,
                        Ok(Ok(_))
                    );
                    for t in targets {
                        t.health.store(if up { UP } else { DOWN }, Relaxed);
                    }
                });
            }
            while checks.join_next().await.is_some() {}
            tokio::select! {
                _=shutdown.changed()=>break,
                _=self.1.notified()=>{},
                _=sleep(Duration::from_secs(10))=>{}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Edit;

    #[test]
    fn diagnostics_count_only_the_final_response() {
        let s = Stats::default();
        for status in [101, 200, 301, 403, 404, 413, 499, 600] {
            assert!(!s.record(status, 503));
        }
        assert!(s.record(503, 503));
        assert!(s.record(504, 0));
        assert!(s.record(502, 503));
        assert!(s.record(0, 503));
        assert!(s.record(429, 429));
        assert!(s.record(429, 0));
        assert_eq!(s.upstream_5xx.load(Relaxed), 1);
        assert_eq!(s.gateway_5xx.load(Relaxed), 2);
        assert_eq!(s.no_response.load(Relaxed), 1);
        assert_eq!(s.upstream_429.load(Relaxed), 1);
        assert_eq!(s.gateway_429.load(Relaxed), 1);
        assert_eq!(s.streams.load(Relaxed), 0);
    }

    const BASE: &str = r#"
[gateway]
listen = "127.0.0.1:8180"
admin = "127.0.0.1:9080"

[[routes]]
name = "fallback"
host = "*"
path = "/"
policy.status = 404

[[routes]]
name = "api" # custom note
host = "api.example.com"
aliases = ["legacy.example.com"]
path = "/v1"
targets = ["127.0.0.1:5001", "127.0.0.1:5002"]
[routes.policy]
max_body_kib = 32
deny = ["192.0.2.0/24"]

[[routes]]
name = "models"
host = "api.example.com"
path = "/v1/models"
policy.exact = true
policy.status = 204

[[routes]]
name = "batch"
host = "api.example.com"
path = "/v1"
policy.pattern = "/batch$"
policy.status = 200
"#;

    fn build(source: &str) -> Result<Snapshot, String> {
        Snapshot::build(source.into(), None, Path::new("."))
    }

    #[test]
    fn host_and_path_priority() {
        let s = build(BASE).unwrap();
        let name = |domain, path| s.lookup(domain, path).unwrap().rule.name.as_str();
        assert_eq!(name("api.example.com", "/v1/models"), "models");
        assert_eq!(name("api.example.com", "/v1/models/foo"), "api");
        assert_eq!(name("api.example.com", "/v1/batch"), "batch");
        assert_eq!(name("legacy.example.com", "/v1/batch"), "api");
        assert_eq!(name("api.example.com", "/v10"), "fallback");
        assert_eq!(name("example.com", "/v1"), "fallback");
    }

    #[test]
    fn forwarded_client_requires_both_trust_and_a_valid_address() {
        let mut gateway = build(BASE).unwrap().gateway;
        let remote = "127.0.0.1".parse().unwrap();
        let mut headers = http::HeaderMap::new();
        headers.insert("cf-connecting-ip", "::ffff:192.0.2.3".parse().unwrap());
        assert_eq!(gateway.forwarded_client(remote, &headers), None);
        gateway
            .trusted_proxies
            .push("127.0.0.1/32".parse().unwrap());
        assert_eq!(
            gateway.forwarded_client(remote, &headers),
            Some("192.0.2.3".parse().unwrap())
        );
        headers.insert("cf-connecting-ip", "invalid".parse().unwrap());
        assert_eq!(gateway.forwarded_client(remote, &headers), None);
        headers.clear();
        assert_eq!(gateway.forwarded_client(remote, &headers), None);
    }

    #[test]
    fn skip_down_nodes_reuse_unchanged_routes() {
        let s = build(BASE).unwrap();
        let r = &s.routes[1];
        r.targets[0].health.store(DOWN, Relaxed);
        for _ in 0..3 {
            assert!(std::ptr::eq(r.select().unwrap(), &r.targets[1].peer));
        }
        r.targets[1].health.store(DOWN, Relaxed);
        assert!(r.select().is_none());
        let next = Snapshot::build(BASE.into(), Some(&s), Path::new(".")).unwrap();
        assert!(Arc::ptr_eq(r, &next.routes[1]));
        assert_eq!(next.version, s.version + 1);
    }

    #[test]
    fn table_edit_preserves_handwritten_policy_and_comments() {
        let mut rule = build(BASE).unwrap().routes[1].rule.clone();
        rule.policy = Default::default();
        rule.aliases.clear();
        rule.timeout_secs = 120;
        let edited = Edit {
            index: Some(1),
            rule: Some(rule),
        }
        .apply(BASE)
        .unwrap();
        assert!(edited.contains("# custom note"));
        let s = build(&edited).unwrap();
        let r = &s.routes[1];
        assert!(r.rule.aliases.is_empty());
        assert_eq!(r.rule.timeout_secs, 120);
        assert_eq!(r.compiled.max_body, 32 * 1024);
        assert!(!r.rule.policy.permits(
            "127.0.0.1".parse().unwrap(),
            "192.0.2.3".parse().unwrap(),
            true
        ));
    }

    #[test]
    fn refuse_ambiguous_or_unsafe_configs() {
        for (from, to) in [
            ("127.0.0.1:9080", "0.0.0.0:9080"),
            ("127.0.0.1:5001", "127.0.0.1:9080"),
            ("127.0.0.1:5001", "127.0.0.1:8180"),
            ("legacy.example.com", "API.EXAMPLE.COM"),
            ("policy.status = 404", "policy.file = \"unlisted\""),
            (
                "max_body_kib = 32",
                "response_headers = { Connection = 'close' }",
            ),
            ("max_body_kib = 32", "max_body_kib = 0"),
            ("max_body_kib = 32", "bad_setting = 32"),
        ] {
            assert!(build(&BASE.replace(from, to)).is_err(), "accepted {to}");
        }
    }
}
