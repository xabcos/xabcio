use crate::{
    config::{Config, Gateway, Rule},
    policy::Compiled,
    stream::Streams,
    tls,
    upstream::{Origins, Pool, Resolver, Target},
};
use arc_swap::ArcSwap;
use pingora::prelude::HttpPeer;
use std::sync::atomic::Ordering::Relaxed;
use std::{
    collections::{HashMap, HashSet},
    path::Path,
    sync::{Arc, atomic::AtomicU64},
    time::Duration,
};

pub type Live = Arc<ArcSwap<Snapshot>>;

pub struct Snapshot {
    pub source: Arc<str>,
    pub previous: Option<Arc<str>>,
    pub version: u64,
    pub gateway: Gateway,
    pub certificates: HashMap<String, tls::Certificate>,
    pub routes: Vec<Arc<Route>>,
    pub streams: Streams,
    pub origins: Arc<Origins>,
    hosts: HashMap<String, Vec<usize>>,
}

pub struct Route {
    pub rule: Rule,
    pub compiled: Compiled,
    pub file: Option<crate::files::File>,
    pub cache: Option<crate::cache::Public>,
    pub targets: Pool<HttpPeer>,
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
    pub unexpected_5xx: AtomicU64,
    pub configured_5xx: AtomicU64,
    pub no_response: AtomicU64,
}

impl Stats {
    // The errors log uses exactly the same outcomes as response diagnostics.
    pub fn record(&self, status: u16, upstream: u16, configured: bool) -> bool {
        let counter = match status {
            0 => &self.no_response,
            429 if upstream == status => &self.upstream_429,
            429 => &self.gateway_429,
            500..=599 if upstream == status => &self.upstream_5xx,
            500..=599 if configured => &self.configured_5xx,
            500..=599 => &self.unexpected_5xx,
            _ => return false,
        };
        counter.fetch_add(1, Relaxed);
        true
    }
}

impl Route {
    pub fn select(&self) -> Option<&Target<HttpPeer>> {
        self.targets.select(None)
    }
}
impl Snapshot {
    pub fn build(source: Arc<str>, old: Option<&Snapshot>, dir: &Path) -> Result<Self, String> {
        let config = Config::parse(&source)?;
        let mut resolver = Resolver::new(&config, old.map(|s| s.origins.as_ref()))?;
        let Config {
            gateway,
            routes: rules,
            streams,
        } = config;
        if old.is_some_and(|s| !s.gateway.can_reload(&gateway)) {
            return Err("修改网关监听地址等设置需在本机修改并重启".into());
        }
        let certificates = tls::load(&gateway, dir)?;
        let mut hosts = HashMap::<String, Vec<usize>>::new();
        let mut routes = Vec::with_capacity(rules.len());
        let streams = Streams::build(streams, old.map(|s| &s.streams), &mut resolver)?;
        let previous: HashMap<_, _> = old
            .into_iter()
            .flat_map(|s| s.routes.iter())
            .map(|r| (r.rule.identifier(), r))
            .collect();
        for (index, rule) in rules.into_iter().enumerate() {
            let mut targets = Vec::new();
            let mut seen = HashSet::new();
            let connect = Duration::from_secs(rule.policy.connect_secs.unwrap_or(10));
            let io = Duration::from_secs(rule.timeout_secs);
            for raw in &rule.targets {
                let tls = raw.starts_with("https://");
                let (a, port) = crate::config::endpoint(raw)?;
                let host = a.host().trim_matches(['[', ']']);
                let sni = if tls { host } else { "" };
                for origin in resolver.resolve(raw, host, port)? {
                    let addr = origin.0;
                    if seen.insert((addr, tls, sni.to_owned())) {
                        let mut peer = HttpPeer::new(addr, tls, sni.to_owned());
                        peer.options.connection_timeout = Some(connect);
                        peer.options.total_connection_timeout = Some(connect);
                        peer.options.read_timeout = Some(io);
                        peer.options.write_timeout = Some(io);
                        peer.options.idle_timeout = Some(Duration::from_secs(60));
                        targets.push(Target::new(origin, peer));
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
                    targets: Pool::new(targets, rule.policy.balance, prior.map(|r| &r.targets)),
                    rule,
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
            streams,
            origins: Arc::new(resolver.origins),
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config::Edit,
        upstream::{DOWN, Probes, UNKNOWN, UP},
    };
    use tokio::time::{sleep, timeout};

    #[test]
    fn diagnostics_count_only_the_final_response() {
        let s = Stats::default();
        for status in [101, 200, 301, 403, 404, 413, 499, 600] {
            assert!(!s.record(status, 503, false));
        }
        assert!(s.record(503, 503, false));
        assert!(s.record(503, 0, true));
        assert!(s.record(504, 0, false));
        assert!(s.record(502, 503, false));
        assert!(s.record(0, 503, false));
        assert!(s.record(429, 429, false));
        assert!(s.record(429, 0, true));
        assert_eq!(s.upstream_5xx.load(Relaxed), 1);
        assert_eq!(s.configured_5xx.load(Relaxed), 1);
        assert_eq!(s.unexpected_5xx.load(Relaxed), 2);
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
targets = ["127.0.0.1:5001", "127.0.0.1:5002", "127.0.0.1:5003"]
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
        r.targets[2].health.store(DOWN, Relaxed);
        for _ in 0..3 {
            assert!(std::ptr::eq(&r.select().unwrap().peer, &r.targets[1].peer));
        }
        r.targets[1].health.store(DOWN, Relaxed);
        assert!(r.select().is_none());
        let next = Snapshot::build(BASE.into(), Some(&s), Path::new(".")).unwrap();
        assert!(Arc::ptr_eq(r, &next.routes[1]));
        assert_eq!(next.version, s.version + 1);
    }

    #[test]
    fn shared_health_and_per_rule_load_survive_updates() {
        let source = r#"
[gateway]
listen="127.0.0.1:8180"
admin="127.0.0.1:9080"
[[routes]]
name="API"
host="api.local"
path="/"
targets=["127.0.0.1:4001", "127.0.0.1:4002"]
policy.balance="least_active"
[[streams]]
name="TCP"
listen="127.0.0.1:9090"
targets=["127.0.0.1:4001", "127.0.0.1:4002"]
balance="least_active"
"#;
        let s = build(source).unwrap();
        assert_eq!(s.origins.len(), 2);
        let http = &s.routes[0].targets;
        let tcp = &s.streams.rules[0].targets;
        assert!(Arc::ptr_eq(&http[0].health, &tcp[0].health));
        http[0].health.store(UP, Relaxed);
        let lease = http[0].track().unwrap();
        assert_eq!(tcp.report()[0]["active"], 0);
        assert_eq!(http.select(None).unwrap().addr.port(), 4001);
        http[1].health.store(UP, Relaxed);
        for _ in 0..4 {
            assert_eq!(http.select(None).unwrap().addr.port(), 4002);
        }
        tcp[1].defer();
        assert_eq!(http[1].status(), "pending");
        assert_eq!(http.select(None).unwrap().addr.port(), 4001);
        tcp[1].health.store(DOWN, Relaxed);
        http[1].defer();
        assert_eq!(http[1].status(), "down");
        let changed = source.replace("targets=", "timeout_secs=90\ntargets=");
        let next = Snapshot::build(changed.into(), Some(&s), Path::new(".")).unwrap();
        let peers = &next.routes[0].targets;
        assert_eq!(peers[1].status(), "down");
        assert_eq!(peers.report()[0]["active"], 1);
        drop(lease);
        assert_eq!(peers.report()[0]["active"], 0);
        assert!(build(&source.replace("least_active", "typo")).is_err());
    }

    #[test]
    fn round_robin_counts_only_available_peers() {
        let s = build(BASE).unwrap();
        let r = &s.routes[1];
        r.targets[1].health.store(UP, Relaxed);
        r.targets[2].health.store(UP, Relaxed);
        for health in [UNKNOWN, DOWN] {
            r.targets[0].health.store(health, Relaxed);
            for i in 0..300 {
                assert!(std::ptr::eq(
                    &r.select().unwrap().peer,
                    &r.targets[1 + i % 2].peer
                ));
            }
        }
        r.targets[0].health.store(UP, Relaxed);
        for i in 0..300 {
            assert!(std::ptr::eq(
                &r.select().unwrap().peer,
                &r.targets[i % 3].peer
            ));
        }
    }

    #[tokio::test]
    async fn only_failed_sockets_are_retried_before_the_next_sweep() {
        use tokio::net::{TcpListener, TcpSocket};
        let offline = TcpSocket::new_v4().unwrap();
        offline.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let healthy = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = healthy.local_addr().unwrap().to_string();
        let source = BASE
            .replace("127.0.0.1:5001", &offline.local_addr().unwrap().to_string())
            .replace("127.0.0.1:5002", &addr)
            .replace("127.0.0.1:5003", &format!("https://{addr}"));
        let s = build(&source).unwrap();
        let r = s.routes[1].clone();
        let probes = Probes(Arc::new(ArcSwap::from_pointee(s)), Arc::default());
        let check = async {
            healthy.accept().await.unwrap();
            while r.targets[0].status() != "down" {
                sleep(Duration::from_millis(10)).await;
            }
            let _recovered = offline.listen(8).unwrap();
            while r.targets[0].status() != "up" {
                sleep(Duration::from_millis(10)).await;
            }
            assert_eq!(r.targets[1].status(), "up");
            assert_eq!(r.targets[2].status(), "up");
            assert!(
                timeout(Duration::from_millis(100), healthy.accept())
                    .await
                    .is_err()
            );
        };
        tokio::select! {
            _ = probes.sweep() => panic!("retry missed the current sweep"),
            result = timeout(Duration::from_secs(5), check) => result.unwrap(),
        }
    }

    #[test]
    fn ip_edit_scopes_and_preserves_policy_forms() {
        let original = BASE
            .replace(
                "policy.exact = true\npolicy.status = 204",
                "policy = { exact = true, status = 204 }",
            )
            .replace(
                "name = \"models\"\nhost = \"api",
                "name = \"models\"\nhost = \"API",
            );
        let edit = |source: &str, sync: bool, clear: bool| {
            let mut access =
                serde_json::json!({"allow_clients": [], "deny": [], "sync_site": sync});
            if !clear {
                access["allow_clients"] = serde_json::json!(["192.0.2.33/24", "2001:db8::1"]);
                access["deny"] = serde_json::json!(["192.0.2.8", "2001:db8:1::/48"]);
            }
            serde_json::from_value::<Edit>(serde_json::json!({"index": 1, "ip_access": access}))
                .unwrap()
                .apply(source)
                .unwrap()
        };
        let single = edit(&original, false, false);
        assert_eq!(single.matches("allow_clients").count(), 1);
        let all = edit(&original, true, false);
        assert!(all.contains("# custom note"));
        let snap = build(&all).unwrap();
        assert!(snap.routes[0].rule.policy.deny.is_empty());
        let proxy = "10.0.0.1".parse().unwrap();
        let good = "192.0.2.7".parse().unwrap();
        let bad = "192.0.2.8".parse().unwrap();
        for route in &snap.routes[1..] {
            let p = &route.rule.policy;
            assert!(p.permits(proxy, good, true));
            assert!(!p.permits(bad, good, true));
            assert!(!p.permits(proxy, bad, true));
            assert!(!p.permits(proxy, proxy, false));
            assert!(p.permits(proxy, "2001:db8::1".parse().unwrap(), true));
            assert!(!p.permits(proxy, "2001:db8::2".parse().unwrap(), true));
        }
        let cleared = edit(&all, true, true);
        assert!(!cleared.contains("allow_clients") && !cleared.contains("deny"));
        let expected = build(&original.replace("deny = [\"192.0.2.0/24\"]", "")).unwrap();
        for (a, b) in build(&cleared).unwrap().routes.iter().zip(&expected.routes) {
            assert!(a.rule == b.rule);
        }
    }

    #[test]
    fn ip_sync_preserves_comments_and_skips_acme() {
        let source = BASE
            .replace("[gateway]", "[gateway]\nacme_root = \"challenges\"")
            .replace(
                "deny = [\"192.0.2.0/24\"]",
                r#"
allow_clients = [
    "192.0.2.1", # first
]
# exempt one address
deny = ["192.0.2.2"] # keep this
[[routes]]
name = "challenge"
host = "api.example.com"
path = "/.well-known/acme-challenge/"
policy.acme = true"#,
            );
        let edit = |index, sync| {
            serde_json::from_value::<Edit>(serde_json::json!({
            "index":index, "ip_access":{"allow_clients":["192.0.2.1/32"], "deny":["192.0.2.3"], "sync_site":sync}
        })).unwrap().apply(&source)
        };
        let out = edit(1, true).unwrap();
        assert!(out.contains("\"192.0.2.1\", # first"));
        assert!(out.contains("# exempt one address\ndeny = [\"192.0.2.3/32\"] # keep this"));
        let snapshot = build(&out).unwrap();
        assert!(!snapshot.routes[2].rule.policy.restricts_ip());
        assert!(edit(2, true).is_err());
        assert!(
            build(&edit(2, false).unwrap()).unwrap().routes[2]
                .rule
                .policy
                .restricts_ip()
        );
    }

    #[test]
    fn ip_edit_requires_complete_lists_and_bounds_expansion() {
        for bad in [
            r#"{"deny":[]}"#,
            r#"{"allow_clients":[]}"#,
            r#"{"allow_clients":[""],"deny":[]}"#,
            r#"{"allow_clients":["10.0.0.0/33"],"deny":[]}"#,
            r#"{"allow_clients":[],"deny":["::/129"]}"#,
            r#"{"allow_clients":[],"deny":[],"sync":true}"#,
        ] {
            assert!(serde_json::from_str::<crate::config::IpAccess>(bad).is_err());
        }
        let op: Edit = serde_json::from_value(serde_json::json!({"index": 1, "ip_access": {
            "allow_clients": vec!["2001:db8::1"; 6000], "deny": [], "sync_site":true
        }}))
        .unwrap();
        assert_eq!(op.apply(BASE).unwrap_err(), "配置不能超过 256 KiB");
    }

    #[test]
    fn table_edit_preserves_handwritten_policy_and_comments() {
        let mut rule = build(BASE).unwrap().routes[1].rule.clone();
        assert!(
            Edit {
                index: Some(1),
                rule: Some(rule.clone()),
                ip_access: None,
            }
            .apply(BASE)
            .is_err()
        );
        rule.policy = Default::default();
        rule.aliases.clear();
        rule.timeout_secs = 120;
        let edited = Edit {
            index: Some(1),
            rule: Some(rule),
            ip_access: None,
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
