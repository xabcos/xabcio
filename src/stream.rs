//! TCP forwarding. The only protocol-aware step is optional ClientHello pre-reading.
use crate::{
    config::{self, Gateway},
    router::Live,
    upstream::{Balance, Lease, Pool, Resolver, Target},
};
use async_trait::async_trait;
use ipnet::IpNet;
use pingora::{
    apps::ServerApp, protocols::Stream, server::ShutdownWatch, services::listening::Service,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    io,
    net::{IpAddr, SocketAddr},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering::Relaxed},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpSocket, TcpStream},
    sync::Semaphore,
    time::{Instant, timeout, timeout_at},
};

mod relay;

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    pub name: String,
    pub listen: SocketAddr,
    pub targets: Vec<String>,
    #[serde(default, skip_serializing_if = "Balance::round_robin")]
    pub balance: Balance,
    pub sni: Option<String>,
    #[serde(default)]
    pub allow_clients: Vec<IpNet>,
    #[serde(default = "connect_timeout")]
    pub connect_secs: u64,
    #[serde(default = "config::hour")]
    pub timeout_secs: u64,
    #[serde(default)]
    pub max_connections: u64,
}

fn connect_timeout() -> u64 {
    10
}

fn endpoint(raw: &str) -> Result<(http::uri::Authority, u16), String> {
    if raw.contains("://") {
        return Err("TCP 上游只接受主机:端口，不填写协议".into());
    }
    config::endpoint(raw)
}

// Also runs on Control. Do not resolve a proposed address until Node validation.
pub fn validate(rules: &[Rule], gateway: &Gateway) -> Result<(), String> {
    if rules.is_empty() {
        return Ok(());
    }
    let mut names = HashSet::new();
    let mut ports = HashMap::new();
    let mut bindings = HashSet::new();
    for r in rules {
        let port = r.listen.port();
        if r.name.trim().is_empty()
            || r.name.len() > 128
            || r.name.chars().any(char::is_control)
            || !names.insert(r.name.trim())
        {
            return Err("TCP 规则名称为空、重复或过长".into());
        }
        if port == 0
            || r.listen.ip().is_multicast()
            || matches!(r.listen.ip(), IpAddr::V6(ip) if ip.to_ipv4_mapped().is_some())
            || port == gateway.listen.port()
            || port == gateway.admin.port()
            || Some(port) == gateway.https.map(|addr| addr.port())
        {
            return Err("TCP 监听地址无效或与网关端口冲突".into());
        }
        if r.sni
            .as_deref()
            .is_some_and(|s| !config::valid_host(s) || s == "*" || s.parse::<IpAddr>().is_ok())
        {
            return Err("SNI 必须是完整域名".into());
        }
        let binding = (r.listen, r.sni.is_some());
        if ports
            .insert(port, binding)
            .is_some_and(|prior| prior != binding)
            || !bindings.insert((port, r.sni.as_deref().map(str::to_ascii_lowercase)))
        {
            return Err("共用 TCP 端口须使用同一监听地址和不同的 SNI 域名".into());
        }
        if !(1..=300).contains(&r.connect_secs) || !(1..=86400).contains(&r.timeout_secs) {
            return Err("TCP 连接超时应为 1–300 秒，空闲超时应为 1–86400 秒".into());
        }
        if !(1..=64).contains(&r.targets.len())
            || r.targets.iter().collect::<HashSet<_>>().len() != r.targets.len()
        {
            return Err("TCP 规则需要 1 至 64 个不重复的上游地址".into());
        }
        for t in &r.targets {
            endpoint(t)?;
        }
    }
    // Pingora 0.9.1 receives up to 32 FDs, including HTTP, admin and optional HTTPS.
    if ports.len() + 2 + usize::from(gateway.https.is_some()) > 32 {
        return Err("监听地址总数超过 32，无法平滑交接".into());
    }
    Ok(())
}

#[derive(Default)]
pub struct Stats {
    pub connections: AtomicU64,
    pub active: AtomicU64,
    pub denied: AtomicU64,
    pub failures: AtomicU64,
    pub failovers: AtomicU64,
}

pub struct Route {
    pub rule: Rule,
    pub targets: Pool<()>,
    pub stats: Arc<Stats>,
}

type Hosts = HashMap<String, Arc<Route>>;
enum Listener {
    Tcp(Arc<Route>),
    Sni(Hosts),
}

pub struct Streams {
    pub rules: Vec<Arc<Route>>,
    listeners: HashMap<u16, (SocketAddr, Arc<Listener>)>,
}

impl Streams {
    pub fn build(
        rules: Vec<Rule>,
        old: Option<&Self>,
        resolver: &mut Resolver,
    ) -> Result<Self, String> {
        let mut listeners = HashMap::new();
        let mut routes = Vec::with_capacity(rules.len());
        let previous: HashMap<_, _> = old
            .into_iter()
            .flat_map(|s| &s.rules)
            .map(|r| (r.rule.name.as_str(), r))
            .collect();
        for rule in rules {
            let mut seen = HashSet::new();
            let mut targets = Vec::new();
            for raw in &rule.targets {
                let (a, port) = endpoint(raw)?;
                let host = a.host().trim_matches(['[', ']']);
                for origin in resolver.resolve(raw, host, port)? {
                    if seen.insert(origin.0) {
                        targets.push(Target::new(origin, ()));
                    }
                }
            }
            let prior = previous.get(rule.name.as_str()).copied();
            let route = if let Some(r) = prior.filter(|r| {
                r.rule == rule
                    && r.targets
                        .iter()
                        .map(|t| t.addr)
                        .eq(targets.iter().map(|t| t.addr))
            }) {
                r.clone()
            } else {
                Arc::new(Route {
                    targets: Pool::new(targets, rule.balance, prior.map(|r| &r.targets)),
                    rule,
                    stats: prior.map(|r| r.stats.clone()).unwrap_or_default(),
                })
            };
            let addr = route.rule.listen;
            if let Some(sni) = &route.rule.sni {
                let (_, listener) = listeners
                    .entry(addr.port())
                    .or_insert_with(|| (addr, Listener::Sni(Hosts::new())));
                if let Listener::Sni(hosts) = listener {
                    hosts.insert(sni.to_ascii_lowercase(), route.clone());
                }
            } else {
                listeners.insert(addr.port(), (addr, Listener::Tcp(route.clone())));
            }
            routes.push(route);
        }
        if let Some(old) = old
            && (old.listeners.len() != listeners.len()
                || listeners
                    .iter()
                    .any(|(port, (addr, _))| old.listeners.get(port).map(|p| p.0) != Some(*addr)))
        {
            return Err("增删或修改 TCP 监听地址需在本机修改配置并重启".into());
        }
        Ok(Self {
            rules: routes,
            listeners: listeners
                .into_iter()
                .map(|(p, (a, l))| (p, (a, Arc::new(l))))
                .collect(),
        })
    }

    // Pingora starts services independently and retries occupied ports. Fail early
    // on a cold start, before the admin endpoint can advertise an unusable rule.
    pub fn check_bindings(&self) -> Result<(), String> {
        for &(addr, _) in self.listeners.values() {
            let socket = if addr.is_ipv4() {
                TcpSocket::new_v4()
            } else {
                TcpSocket::new_v6()
            };
            socket
                .and_then(|socket| {
                    socket.set_reuseaddr(true)?;
                    socket.bind(addr)
                })
                .map_err(|e| format!("TCP 监听地址「{addr}」不可用 {e}"))?;
        }
        Ok(())
    }

    pub fn service(&self, live: Live) -> Option<Service<Proxy>> {
        if self.listeners.is_empty() {
            return None;
        }
        let mut service = Service::new(
            "TCP".into(),
            Proxy {
                live,
                prereads: Semaphore::new(512),
            },
        );
        for (addr, _) in self.listeners.values() {
            service.add_tcp(&addr.to_string());
        }
        Some(service)
    }
}

pub struct Proxy {
    live: Live,
    prereads: Semaphore,
}

// Keep a byte-for-byte copy, including data coalesced with the last TLS record.
// Acceptor only parses ClientHello. No certificate, key or TLS session is created.
async fn preread(client: &mut Stream, hosts: &Hosts) -> Option<(Arc<Route>, Vec<u8>)> {
    let mut input = client.take(64 * 1024);
    let mut bytes = Vec::with_capacity(4096);
    let mut acceptor = rustls::server::Acceptor::default();
    loop {
        let start = bytes.len();
        if input.read_buf(&mut bytes).await.ok()? == 0 {
            return None;
        }
        let mut pending = &bytes[start..];
        while !pending.is_empty() {
            if acceptor.read_tls(&mut pending).ok()? == 0 {
                return None;
            }
            if let Some(hello) = acceptor.accept().ok()? {
                let name = hello.client_hello().server_name()?.to_ascii_lowercase();
                return Some((hosts.get(&name)?.clone(), bytes));
            }
        }
    }
}

impl Proxy {
    async fn route(&self, client: &mut Stream, port: u16) -> Option<(Arc<Route>, Vec<u8>)> {
        // Drop the HTTP snapshot before waiting for bytes from the client.
        let listener = self.live.load().streams.listeners.get(&port)?.1.clone();
        match &*listener {
            Listener::Tcp(r) => Some((r.clone(), Vec::new())),
            Listener::Sni(hosts) => {
                let _permit = self.prereads.try_acquire().ok()?;
                timeout(Duration::from_secs(5), preread(client, hosts))
                    .await
                    .ok()?
            }
        }
    }
}

struct Active<'a>(&'a AtomicU64);
impl Drop for Active<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Relaxed);
    }
}

impl Route {
    // At most one alternate address, before writing any data. Both dials
    // share a single deadline. Established tunnels are never replayed.
    async fn connect(&self) -> io::Result<(TcpStream, Option<Lease>)> {
        let deadline = Instant::now() + Duration::from_secs(self.rule.connect_secs);
        let mut target = self
            .targets
            .select(None)
            .ok_or(io::ErrorKind::NotConnected)?;
        let mut alternate = false;
        loop {
            let lease = target.track();
            let dial = timeout_at(deadline, TcpStream::connect(target.addr)).await;
            match dial.unwrap_or_else(|_| Err(io::ErrorKind::TimedOut.into())) {
                Ok(socket) => {
                    if alternate {
                        self.stats.failovers.fetch_add(1, Relaxed);
                    }
                    return Ok((socket, lease));
                }
                Err(error) => {
                    // A second dial gets only the remaining budget. Its
                    // timeout alone is not evidence against the address.
                    if matches!(
                        error.kind(),
                        io::ErrorKind::ConnectionRefused
                            | io::ErrorKind::NetworkUnreachable
                            | io::ErrorKind::HostUnreachable
                    ) || (!alternate && error.kind() == io::ErrorKind::TimedOut)
                    {
                        target.defer();
                    }
                    if alternate || Instant::now() >= deadline {
                        return Err(error);
                    }
                    target = self.targets.select(Some(target.addr)).ok_or(error)?;
                    alternate = true;
                }
            }
        }
    }

    async fn forward(&self, mut client: Stream, prefix: Vec<u8>) -> io::Result<()> {
        let (mut upstream, _lease) = self.connect().await?;
        upstream.set_nodelay(true)?;
        let idle = Duration::from_secs(self.rule.timeout_secs);
        if !prefix.is_empty() {
            timeout(idle, upstream.write_all(&prefix)).await??;
        }
        drop(prefix);
        relay::copy(&mut client, upstream, idle).await
    }
}

#[async_trait]
impl ServerApp for Proxy {
    async fn process_new(
        self: &Arc<Self>,
        mut client: Stream,
        _: &ShutdownWatch,
    ) -> Option<Stream> {
        let socket = client.get_socket_digest()?;
        let port = socket.local_addr()?.as_inet()?.port();
        let ip = socket.peer_addr()?.as_inet()?.ip().to_canonical();
        let (route, prefix) = self.route(&mut client, port).await?;
        let stats = &route.stats;
        let r = &route.rule;
        stats.connections.fetch_add(1, Relaxed);
        if (!r.allow_clients.is_empty() && !r.allow_clients.iter().any(|net| net.contains(&ip)))
            || stats
                .active
                .try_update(Relaxed, Relaxed, |n| {
                    (r.max_connections == 0 || n < r.max_connections).then_some(n + 1)
                })
                .is_err()
        {
            stats.denied.fetch_add(1, Relaxed);
            return None;
        }
        let _active = Active(&stats.active);
        if route.forward(client, prefix).await.is_err() {
            stats.failures.fetch_add(1, Relaxed);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{config::Config, router::Snapshot};
    use std::path::Path;

    const BASE: &str = "[gateway]\nlisten='127.0.0.1:8180'\nadmin='127.0.0.1:9080'\n";

    fn rule(port: u16, name: &str) -> String {
        format!(
            "[[streams]]\nname='{name}'\nlisten='127.0.0.1:{port}'\nsni='{name}.example'\ntargets=['127.0.0.1:5001']\n"
        )
    }

    #[test]
    fn handoff_budget_counts_sockets_not_sni_rules() {
        let mut src = BASE.to_owned();
        for port in 10000..10030 {
            src += &rule(port, &port.to_string());
        }
        src += &rule(10001, "another");
        assert!(Config::parse(&src).is_ok());
        assert!(Config::parse(&(src.clone() + &rule(10030, "extra"))).is_err());
        let with_tls = src.replacen(
            "[[streams]]",
            "https='127.0.0.1:8443'\n[[gateway.tls]]\nhost='a.test'\ncert='a.crt'\nkey='a.key'\n[[streams]]",
            1,
        );
        assert!(Config::parse(&with_tls).is_err_and(|e| e.contains("32")));
    }

    #[test]
    fn reject_conflicting_listeners_and_invalid_tcp_targets() {
        let base = BASE.to_owned() + &rule(10001, "a");
        for extra in [
            rule(10001, "A"),
            rule(10001, "b").replace("127.0.0.1:10001", "0.0.0.0:10001"),
            rule(10001, "b").replace("sni='b.example'", ""),
            rule(10002, "a"),
            rule(0, "b"),
            rule(8180, "b"),
            rule(9080, "b"),
            rule(10002, "b").replace("b.example", "127.0.0.1"),
            rule(10002, "b").replace("127.0.0.1:5001", "udp://127.0.0.1:5001"),
            rule(10002, "b").replace("127.0.0.1:5001", "db.internal"),
            rule(10002, "b") + "protocol='udp'\n",
        ] {
            assert!(Config::parse(&(base.clone() + &extra)).is_err(), "{extra}");
        }
    }

    #[test]
    fn same_port_on_distinct_addresses_does_not_create_a_loop() {
        let config = BASE.to_owned() + &rule(5001, "a");
        for (bind, allowed) in [
            ("127.0.0.1", false),
            ("0.0.0.0", false),
            ("[::]", false),
            ("192.0.2.1", true),
            ("[::1]", true),
        ] {
            let text = config.replace("listen='127.0.0.1:5001'", &format!("listen='{bind}:5001'"));
            assert_eq!(
                Snapshot::build(text.into(), None, Path::new(".")).is_ok(),
                allowed,
                "{bind}"
            );
        }
    }

    #[tokio::test]
    async fn failed_tcp_dial_uses_one_alternate_and_releases_load() {
        use tokio::net::TcpListener;
        let a = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let b = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let live = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let first = a.local_addr().unwrap();
        let second = b.local_addr().unwrap();
        let last = live.local_addr().unwrap();
        drop((a, b));
        let build = |targets: &str| {
            let source = BASE.to_owned()
                + &rule(10001, "a").replace("127.0.0.1:5001", targets)
                + "balance='least_active'\n";
            Snapshot::build(source.into(), None, Path::new(".")).unwrap()
        };
        let snapshot = build(&format!("{first}','{last}"));
        let r = &snapshot.streams.rules[0];
        let connection = r.connect().await.unwrap();
        assert_eq!(
            connection.0.peer_addr().unwrap(),
            live.local_addr().unwrap()
        );
        assert_eq!(r.stats.failovers.load(Relaxed), 1);
        assert_eq!(r.targets.report()[0]["active"], 0);
        assert_eq!(r.targets.report()[1]["active"], 1);
        drop(connection);
        assert_eq!(r.targets.report()[1]["active"], 0);

        let snapshot = build(&format!("{first}','{second}','{last}"));
        let r = &snapshot.streams.rules[0];
        assert!(
            r.connect().await.is_err(),
            "must not dial the third address"
        );
        assert_eq!(r.stats.failovers.load(Relaxed), 0);
        assert!(
            r.targets
                .report()
                .as_array()
                .unwrap()
                .iter()
                .all(|p| p["active"] == 0)
        );
    }

    #[test]
    fn reload_pins_listener_addresses_and_preserves_counters() {
        let source = BASE.to_owned() + &rule(10001, "a");
        let old = Snapshot::build(source.clone().into(), None, Path::new(".")).unwrap();
        let reload = |s: String| Snapshot::build(s.into(), Some(&old), Path::new("."));
        assert!(reload(source.replace("127.0.0.1:10001", "0.0.0.0:10001")).is_err());
        assert!(reload(BASE.to_owned()).is_err());
        let next = reload(source.replace("5001", "5002")).unwrap();
        assert!(Arc::ptr_eq(
            &old.streams.rules[0].stats,
            &next.streams.rules[0].stats
        ));
        assert_eq!(next.streams.rules[0].targets[0].addr.port(), 5002);
        assert_eq!(old.streams.rules[0].targets[0].addr.port(), 5001);
    }
}
