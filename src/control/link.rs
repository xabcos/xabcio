//! The certificate allowlist, not a name supplied over the wire, selects a slot.
//! Only this task writes to the stream. Each request receives exactly one reply.
use super::{ApiResult, Hub, Settings, store::NODES};
use crate::wire::{self, Answer, Command, Result, now};
use openssl::{
    hash::MessageDigest,
    ssl::{Ssl, SslAcceptor, SslFiletype, SslMethod, SslVerifyMode, SslVersion},
    x509::X509,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    net::IpAddr,
    path::PathBuf,
    pin::Pin,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{
    net::TcpStream,
    sync::{mpsc, oneshot},
    time::timeout,
};
use tokio_openssl::SslStream;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Peer {
    pub id: String,
    pub name: String,
    pub cert: PathBuf,
    pub source: Option<IpAddr>,
}

pub struct Node {
    pub id: String,
    pub name: String,
    pin: Vec<u8>,
    pub source: Option<IpAddr>,
    pub update: tokio::sync::Mutex<()>,
    session: tokio::sync::Mutex<()>,
    pub history: Mutex<super::metrics::History>,
    link: Mutex<Option<Link>>,
}
struct Link {
    report: Arc<Value>,
    seen: Instant,
    commands: mpsc::Sender<Delivery>,
}

impl Link {
    // The link owns the only long-lived reference. Copy only when an API
    // reader still holds the previous report.
    fn refresh(&mut self, stats: &mut Value) -> Result<()> {
        if self.report["revision"] != stats["revision"] {
            return Err("stale heartbeat".into());
        }
        let report = Arc::make_mut(&mut self.report);
        if let Some(streams) = report.get_mut("streams").and_then(Value::as_array_mut) {
            let updates = stats["streams"]
                .as_array_mut()
                .filter(|v| v.len() == streams.len())
                .ok_or("invalid stream counters")?;
            for (row, update) in streams.iter_mut().zip(updates) {
                for key in [
                    "connections",
                    "active",
                    "failures",
                    "denied",
                    "failovers",
                    "targets",
                ] {
                    row[key] = update[key].take();
                }
            }
        }
        let rows = report["routes"].as_array_mut().ok_or("no prior report")?;
        let updates = stats["routes"].as_array_mut().ok_or("invalid report")?;
        if rows.len() != updates.len() {
            return Err("invalid counters".into());
        }
        for (row, update) in rows.iter_mut().zip(updates) {
            for field in ["active", "requests", "failures", "targets"] {
                row[field] = update[field].take();
            }
            if let Some(d) = update.get_mut("diagnostics") {
                row["diagnostics"] = d.take();
            }
        }
        report["uptime"] = stats["uptime"].take();
        self.seen = Instant::now();
        Ok(())
    }
}
type Delivery = (Command, oneshot::Sender<Answer>);

// A slow heartbeat can outlive a queued RPC. Once sent, a publish must
// still finish the exchange so reconciliation sees the node's actual state.
async fn next_rpc(rx: &mut mpsc::Receiver<Delivery>) -> Option<Delivery> {
    while let Some((cmd, reply)) = rx.recv().await {
        if !reply.is_closed() {
            return Some((cmd, reply));
        }
    }
    None
}

fn offline() -> Answer {
    Answer::error(503, "节点离线或连接超时，请检查实际生效版本")
}
impl Node {
    pub fn new(p: Peer) -> Result<Self> {
        let cert = X509::from_pem(&std::fs::read(p.cert)?)?;
        Ok(Self {
            id: p.id,
            name: p.name,
            pin: cert.digest(MessageDigest::sha256())?.to_vec(),
            source: p.source.map(|ip| ip.to_canonical()),
            update: Default::default(),
            session: Default::default(),
            history: Default::default(),
            link: Default::default(),
        })
    }
    #[cfg(test)]
    pub(super) fn fixture() -> Self {
        Self {
            id: "test".into(),
            name: "Test".into(),
            pin: vec![],
            source: None,
            update: Default::default(),
            session: Default::default(),
            history: Default::default(),
            link: Default::default(),
        }
    }
    pub fn fingerprint(&self) -> &[u8] {
        &self.pin
    }
    pub fn state(&self) -> ApiResult<Arc<Value>> {
        self.link
            .lock()
            .unwrap()
            .as_ref()
            .filter(|l| !l.commands.is_closed() && l.seen.elapsed() < Duration::from_secs(15))
            .map(|l| l.report.clone())
            .ok_or_else(offline)
    }
    pub async fn rpc(&self, cmd: Command) -> ApiResult<Value> {
        let tx = self
            .link
            .lock()
            .unwrap()
            .as_ref()
            .map(|l| l.commands.clone())
            .ok_or_else(offline)?;
        let (reply, rx) = oneshot::channel();
        tx.try_send((cmd, reply)).map_err(|_| offline())?;
        let r = timeout(Duration::from_secs(12), rx)
            .await
            .map_err(|_| offline())?
            .map_err(|_| offline())?;
        if r.code == 200 { Ok(r.data) } else { Err(r) }
    }
}
pub fn acceptor(conf: &Settings) -> Result<SslAcceptor> {
    let mut a = SslAcceptor::mozilla_intermediate_v5(SslMethod::tls_server())?;
    a.set_min_proto_version(Some(SslVersion::TLS1_3))?;
    a.set_certificate_chain_file(&conf.cert)?;
    a.set_private_key_file(&conf.key, SslFiletype::PEM)?;
    a.check_private_key()?;
    a.set_ca_file(&conf.ca)?;
    a.set_verify(SslVerifyMode::PEER | SslVerifyMode::FAIL_IF_NO_PEER_CERT);
    a.set_num_tickets(0)?;
    Ok(a.build())
}
impl Hub {
    pub async fn accept(
        &self,
        tcp: TcpStream,
        tls: &SslAcceptor,
        source: Option<IpAddr>,
    ) -> Result<()> {
        tcp.set_nodelay(true)?;
        let mut stream = SslStream::new(Ssl::new(tls.context())?, tcp)?;
        timeout(Duration::from_secs(5), Pin::new(&mut stream).accept()).await??;
        let fingerprint = stream
            .ssl()
            .peer_certificate()
            .ok_or("missing certificate")?
            .digest(MessageDigest::sha256())?;
        let node = self
            .nodes
            .values()
            .find(|n| n.pin == fingerprint.as_ref())
            .ok_or("unregistered certificate")?;
        if node.source != source {
            return Err("node source does not match its certificate".into());
        }
        let _guard = node
            .session
            .try_lock()
            .map_err(|_| "duplicate node connection")?;
        let result = self.exchange(node, &mut stream).await;
        *node.link.lock().unwrap() = None;
        result
    }
    async fn exchange(&self, node: &Node, stream: &mut SslStream<TcpStream>) -> Result<()> {
        let (tx, mut rx) = mpsc::channel::<Delivery>(4);
        let mut revision = String::new();
        let mut ticks = tokio::time::interval(Duration::from_secs(2));
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            let (cmd, reply) = tokio::select! {
                _ = ticks.tick() => (Command::Poll { revision: revision.clone() }, None),
                Some((cmd, reply)) = next_rpc(&mut rx) => (cmd, Some(reply)),
            };
            let mut r: Answer = timeout(Duration::from_secs(10), async {
                wire::send(stream, &cmd).await?;
                wire::recv(stream).await
            })
            .await??;
            if r.code == 200 && !matches!(cmd, Command::Validate { .. }) {
                let state = if let Some(source) = r.data["source"].as_str() {
                    let cfg = crate::config::Config::parse(source)?;
                    if r.data["routes"].as_array().map(Vec::len) != Some(cfg.routes.len())
                        || r.data["streams"].as_array().map_or(0, Vec::len) != cfg.streams.len()
                    {
                        return Err("invalid node state".into());
                    }
                    revision = r.data["revision"]
                        .as_str()
                        .ok_or("invalid node revision")?
                        .into();
                    let metadata = json!({
                        "revision":revision, "build":r.data["build"], "at":now(),
                        "name":node.name, "routes":cfg.routes.len()
                    });
                    let audit = match &cmd {
                        Command::Reload { actor, .. } => {
                            Some(("node.reload", actor.as_str(), node.id.as_str()))
                        }
                        _ => None,
                    };
                    self.db.record(NODES, &node.id, &metadata, audit)?;
                    self.reconcile(node, &r.data)?;
                    let report = Arc::new(r.data.take());
                    *node.link.lock().unwrap() = Some(Link {
                        commands: tx.clone(),
                        report: report.clone(),
                        seen: Instant::now(),
                    });
                    report
                } else {
                    let report = {
                        let mut slot = node.link.lock().unwrap();
                        let link = slot.as_mut().ok_or("no prior report")?;
                        link.refresh(&mut r.data)?;
                        link.report.clone()
                    };
                    // A full report may have arrived while a timed-out write held the lock.
                    self.reconcile(node, &report)?;
                    report
                };
                node.history.lock().unwrap().update(now(), &state);
                if reply.is_some() {
                    r.data = (*state).clone();
                }
            }
            if let Some(ch) = reply {
                let _ = ch.send(r);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn expired_publish_is_skipped_before_sending() {
        let (tx, mut rx) = mpsc::channel(2);
        let (reply, waiting) = oneshot::channel();
        let publish = Command::Publish {
            revision: "old".into(),
            source: "new".into(),
        };
        tx.send((publish, reply)).await.unwrap();
        assert!(timeout(Duration::ZERO, waiting).await.is_err());
        let (reply, waiting) = oneshot::channel();
        tx.send((
            Command::Reload {
                revision: "old".into(),
                actor: "owner".into(),
            },
            reply,
        ))
        .await
        .unwrap();
        drop(tx);
        let (cmd, reply) = next_rpc(&mut rx).await.unwrap();
        assert_eq!(
            serde_json::to_value(cmd).unwrap(),
            json!({"op":"reload","revision":"old"})
        );
        reply.send(Answer::ok(Value::Null)).unwrap();
        assert_eq!(waiting.await.unwrap().code, 200);
        assert!(next_rpc(&mut rx).await.is_none());
    }

    #[test]
    fn heartbeat_reuses_the_report_until_a_reader_holds_it() {
        let mut link = Link {
            report: Arc::new(json!({
                "revision":"a", "source":"toml", "routes":[{"id":"first","requests":0}]
            })),
            seen: Instant::now(),
            commands: mpsc::channel(1).0,
        };
        let stats = |n| {
            json!({
                "revision":"a", "uptime":n,
                "routes":[{"requests":n,"active":1,"failures":0,"targets":[]}]
            })
        };
        let original = Arc::as_ptr(&link.report);
        link.refresh(&mut stats(1)).unwrap();
        assert_eq!(original, Arc::as_ptr(&link.report));
        let reader = link.report.clone();
        let mut with_diagnostics = stats(2);
        with_diagnostics["routes"][0]["diagnostics"] = json!({"upstream_429": 2});
        link.refresh(&mut with_diagnostics).unwrap();
        assert_eq!(reader["routes"][0]["requests"], 1);
        assert!(reader["routes"][0].get("diagnostics").is_none());
        assert_eq!(link.report["routes"][0]["diagnostics"]["upstream_429"], 2);
        assert_eq!(link.report["routes"][0]["requests"], 2);
        assert_eq!(link.report["source"], "toml");
        assert_eq!(link.report["routes"][0]["id"], "first");
        assert!(
            link.refresh(&mut json!({"revision":"a","routes":[]}))
                .is_err()
        );
        assert!(
            link.refresh(&mut json!({"revision":"b","routes":[{}]}))
                .is_err()
        );
        assert_eq!(link.report["uptime"], 2);
    }
}
