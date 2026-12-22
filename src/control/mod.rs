mod api;
mod auth;
mod changes;
mod link;
mod metrics;
mod services;
mod store;

use crate::wire::{self, Answer, Call, Result};
use serde::Deserialize;
use std::{
    collections::{BTreeMap, HashSet},
    net::{IpAddr, SocketAddr},
    os::unix::fs::{FileTypeExt, PermissionsExt},
    path::PathBuf,
    sync::Arc,
    time::Duration,
};
use tokio::{
    net::{TcpListener, TcpStream, UnixListener, UnixStream},
    sync::Semaphore,
    time::timeout,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    listen: SocketAddr,
    private_listen: Option<SocketAddr>,
    console: PathBuf,
    database: PathBuf,
    ca: PathBuf,
    cert: PathBuf,
    key: PathBuf,
    nodes: Vec<link::Peer>,
}
struct Hub {
    owner: String,
    db: store::Store,
    nodes: BTreeMap<String, link::Node>,
}
type ApiResult<T> = std::result::Result<T, Answer>;
fn bad(msg: &str) -> Answer {
    Answer::error(400, msg)
}
fn denied() -> Answer {
    Answer::error(403, "权限或资源范围不足")
}
fn internal(e: impl std::fmt::Display) -> Answer {
    eprintln!("control storage: {e}");
    Answer::error(500, "存储操作失败")
}

fn internal_ip(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(v) => v.is_loopback() || v.is_private(),
        IpAddr::V6(v) => v.is_loopback() || v.is_unique_local(),
    }
}

// A connection on the original listener must use a node identity with no
// private source. The private listener checks the transport peer before TLS.
async fn accept_node(
    local: &TcpListener,
    private: Option<&TcpListener>,
) -> std::io::Result<(TcpStream, Option<IpAddr>)> {
    let Some(private) = private else {
        return Ok((local.accept().await?.0, None));
    };
    tokio::select! {
        result=local.accept()=>Ok((result?.0,None)),
        result=private.accept()=>{
            let (stream,addr)=result?;
            Ok((stream,Some(addr.ip().to_canonical())))
        }
    }
}

#[tokio::main(worker_threads = 2)]
pub async fn run(cfg: Settings, owner: String) -> Result<()> {
    if cfg.nodes.is_empty() {
        return Err("请配置至少一个节点".into());
    }
    let tls = Arc::new(link::acceptor(&cfg)?);
    let mut nodes = BTreeMap::new();
    let mut pins = HashSet::new();
    let mut sources = HashSet::new();
    for p in cfg.nodes {
        let n = link::Node::new(p)?;
        if let Some(ip) = n.source {
            if !internal_ip(ip) || cfg.private_listen.is_none() {
                return Err("节点 source 需要内网地址和 private_listen".into());
            }
            sources.insert(ip);
        }
        if !crate::config::valid_id(&n.id)
            || !pins.insert(n.fingerprint().to_vec())
            || nodes.insert(n.id.clone(), n).is_some()
        {
            return Err("节点 ID 不合法或节点身份重复".into());
        }
    }
    let private = if let Some(addr) = cfg.private_listen {
        if !cfg.listen.ip().is_loopback() || !internal_ip(addr.ip()) || sources.is_empty() {
            return Err("双监听需要本机 listen、内网 private_listen 和节点 source".into());
        }
        let listener = TcpListener::bind(addr).await?;
        eprintln!("xabcio control · private mTLS {addr}");
        Some(listener)
    } else {
        None
    };
    let hub = Arc::new(Hub {
        owner,
        db: store::Store::open(&cfg.database)?,
        nodes,
    });
    let tcp = TcpListener::bind(cfg.listen).await?;
    if let Ok(m) = std::fs::symlink_metadata(&cfg.console) {
        if !m.file_type().is_socket() || UnixStream::connect(&cfg.console).await.is_ok() {
            return Err("控制台套接字路径已占用".into());
        }
        std::fs::remove_file(&cfg.console)?;
    }
    let socket = UnixListener::bind(&cfg.console)?;
    std::fs::set_permissions(&cfg.console, std::fs::Permissions::from_mode(0o600))?;
    let connections = Arc::new(Semaphore::new(32 + hub.nodes.len()));
    let clients = Arc::new(Semaphore::new(48));
    let mut stop = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    eprintln!(
        "xabcio control · {} nodes · mTLS {}",
        hub.nodes.len(),
        cfg.listen
    );
    loop {
        tokio::select! {
            _=stop.recv()=>break,
            _=tokio::signal::ctrl_c()=>break,
            conn=accept_node(&tcp,private.as_ref())=>{
                let (stream,source)=conn?;
                if source.is_some_and(|ip| !sources.contains(&ip)) {continue}
                let Ok(permit)=connections.clone().try_acquire_owned()else{continue};
                let hub=hub.clone();let tls=tls.clone();
                tokio::spawn(async move{
                    let _permit=permit;
                    if let Err(e)=hub.accept(stream,&tls,source).await{eprintln!("node disconnected: {e}");}
                });
            }
            conn=socket.accept()=>{
                let (mut stream,_)=conn?;
                let Ok(permit)=clients.clone().try_acquire_owned()else{continue};
                let hub=hub.clone();
                tokio::spawn(async move{
                    let _permit=permit;
                    let Ok(Ok(call))=timeout(Duration::from_secs(5),wire::recv::<Call>(&mut stream)).await else{return};
                    let response=match hub.handle(call).await{ Ok(v)=>Answer::ok(v),Err(e)=>e };
                    let _=timeout(Duration::from_secs(5),wire::send(&mut stream,&response)).await;
                });
            }
        }
    }
    std::fs::remove_file(cfg.console)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_addresses_only() {
        for s in [
            "10.2.3.4",
            "172.16.0.1",
            "172.31.255.254",
            "192.168.0.1",
            "::1",
            "fdab::2",
            "::ffff:10.0.0.1",
        ] {
            assert!(internal_ip(s.parse().unwrap()), "{s}");
        }
        for s in [
            "0.0.0.0",
            "::",
            "172.32.1.1",
            "198.51.100.42",
            "::ffff:203.0.113.1",
            "2001:db8::1",
        ] {
            assert!(!internal_ip(s.parse().unwrap()), "{s}");
        }
    }
}
