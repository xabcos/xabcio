//! TCP accepts run on Pingora's HTTP workers. Only the config writer touches
//! the socket registry. Each accepted connection pins its own immutable rule.
use super::Streams;
use crate::{admin::Control, router::Live};
use async_trait::async_trait;
use pingora::{
    server::{Fds, ListenFds, ShutdownWatch},
    services::{Service, ServiceReadyNotifier, ServiceWithDependents},
};
use std::{
    collections::HashMap,
    io,
    net::SocketAddr,
    os::fd::{AsRawFd, FromRawFd},
    sync::Arc,
    time::Duration,
};
use tokio::{
    net::{TcpListener, TcpSocket},
    runtime::Handle,
    task::JoinHandle,
};

fn unavailable(addr: SocketAddr, e: io::Error) -> String {
    format!("TCP 监听地址「{addr}」不可用 {e}")
}

pub struct Reserved(Vec<(SocketAddr, TcpSocket)>);

impl Streams {
    fn addresses(&self) -> impl Iterator<Item = SocketAddr> + '_ {
        self.listeners.values().map(|(a, _)| *a)
    }

    fn contains(&self, addr: &SocketAddr) -> bool {
        self.listeners
            .get(&addr.port())
            .is_some_and(|(a, _)| a == addr)
    }

    // Bind the entire delta before changing anything. Validation drops the
    // reservation without ever calling listen(), even for a real free port.
    pub fn reserve(&self, old: Option<&Self>) -> Result<Reserved, String> {
        let mut sockets = Vec::new();
        for addr in self
            .addresses()
            .filter(|a| !old.is_some_and(|s| s.contains(a)))
        {
            let bind = || {
                let socket = if addr.is_ipv4() {
                    TcpSocket::new_v4()?
                } else {
                    TcpSocket::new_v6()?
                };
                socket.set_reuseaddr(true)?;
                socket.bind(addr)?;
                Ok(socket)
            };
            sockets.push((addr, bind().map_err(|e| unavailable(addr, e))?));
        }
        Ok(Reserved(sockets))
    }
}

type Sockets = Vec<(SocketAddr, TcpListener)>;

impl Reserved {
    pub fn listen(self, bindings: &Bindings) -> Result<Sockets, String> {
        let _enter = bindings.runtime.enter();
        self.0
            .into_iter()
            .map(|(addr, socket)| {
                socket
                    .listen(4096)
                    .map(|listener| (addr, listener))
                    .map_err(|e| unavailable(addr, e))
            })
            .collect()
    }
}

pub struct Bindings {
    runtime: Handle,
    fds: ListenFds,
    active: HashMap<SocketAddr, JoinHandle<()>>,
}

impl Bindings {
    // Called by a blocking config writer. Startup only installs new sockets.
    pub fn install(&mut self, live: &Live, sockets: Sockets) {
        let current = live.load();
        if self
            .active
            .keys()
            .any(|addr| !current.streams.contains(addr))
        {
            self.runtime
                .clone()
                .block_on(self.retire(|addr| !current.streams.contains(addr)));
        }
        if sockets.is_empty() {
            return;
        }
        let mut fds = self.fds.lock();
        for (addr, socket) in sockets {
            fds.add(addr.to_string(), socket.as_raw_fd());
            let task = self.runtime.spawn(accept(socket, addr, live.clone()));
            self.active.insert(addr, task);
        }
    }

    async fn retire(&mut self, remove: impl Fn(&SocketAddr) -> bool) {
        let retired: HashMap<_, _> = self
            .active
            .extract_if(|addr, _| remove(addr))
            .map(|(addr, task)| (addr.to_string(), task))
            .collect();
        if retired.is_empty() {
            return;
        }
        {
            // Pingora indexes raw descriptors. Unregister them before closing
            // sockets, and always release the table lock before awaiting a task.
            let mut fds = self.fds.lock();
            let (keys, values) = fds.serialize();
            *fds = Fds::new();
            for (key, fd) in keys.into_iter().zip(values) {
                if !retired.contains_key(&key) {
                    fds.add(key, fd);
                }
            }
        }
        for task in retired.values() {
            task.abort();
        }
        // Only stop accepts. Wait for the sockets to close so immediate
        // rollback can rebind them. Existing tunnels run independently.
        for task in retired.into_values() {
            let _ = task.await;
        }
    }
}

async fn accept(socket: TcpListener, addr: SocketAddr, live: Live) {
    loop {
        match socket.accept().await {
            Ok((client, peer)) => {
                let rule = live
                    .load()
                    .streams
                    .listeners
                    .get(&addr.port())
                    .filter(|(a, _)| *a == addr)
                    .map(|(_, rule)| rule.clone());
                if let Some(rule) = rule {
                    tokio::spawn(rule.serve(client, peer.ip().to_canonical()));
                }
            }
            Err(e) if e.kind() == io::ErrorKind::ConnectionAborted => continue,
            Err(e) => {
                eprintln!("TCP accept {addr}: {e}");
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
    }
}

pub struct Edge<S> {
    pub http: S,
    pub control: Arc<Control>,
    pub initial: Option<Reserved>,
}

#[async_trait]
impl<S: Service> ServiceWithDependents for Edge<S> {
    fn name(&self) -> &str {
        self.http.name()
    }

    fn listen_addresses(&self) -> Option<Vec<String>> {
        let mut addresses = self.http.listen_addresses()?;
        addresses.extend(
            self.control
                .live
                .load()
                .streams
                .addresses()
                .map(|a| a.to_string()),
        );
        Some(addresses)
    }

    async fn start_service(
        &mut self,
        fds: Option<ListenFds>,
        shutdown: ShutdownWatch,
        count: usize,
        ready: ServiceReadyNotifier,
    ) {
        let mut bindings = Bindings {
            runtime: Handle::current(),
            fds: fds.clone().expect("Pingora listeners"),
            active: HashMap::new(),
        };
        let live = &self.control.live;
        let sockets = match self.initial.take() {
            Some(reserved) => reserved.listen(&bindings),
            None => inherited(&live.load().streams, &bindings.fds),
        }
        .unwrap_or_else(|e| {
            eprintln!("{e}");
            std::process::exit(1)
        });
        bindings.install(live, sockets);
        *self.control.writer.lock().await = Some(bindings);
        ready.notify_ready();
        self.http.start_service(fds, shutdown, count).await;
        shutdown_tcp(&self.control.writer).await;
    }
}

// The writer may be waiting for an accept task on this very worker.
// Yield to it even on a single-thread runtime.
async fn shutdown_tcp(writer: &tokio::sync::Mutex<Option<Bindings>>) {
    let bindings = writer.lock().await.take();
    if let Some(mut bindings) = bindings {
        bindings.retire(|_| true).await;
    }
}

// Only the bootstrapped successor takes ownership. A missing descriptor is
// fatal: never promote a successor that cannot serve every configured port.
fn inherited(streams: &Streams, fds: &ListenFds) -> Result<Sockets, String> {
    let table = fds.lock();
    streams
        .addresses()
        .map(|addr| {
            let fd = *table
                .get(&addr.to_string())
                .ok_or_else(|| format!("缺少交接的 TCP 监听地址「{addr}」"))?;
            // SAFETY: Pingora received each socket via SCM_RIGHTS and only retains
            // a non-owning raw fd. Validation gives each TCP address one owner,
            // distinct from HTTP, HTTPS and admin. This runs once before readiness.
            let listener = unsafe { std::net::TcpListener::from_raw_fd(fd) };
            if listener.local_addr().ok() != Some(addr) {
                return Err(format!("交接的 TCP 监听地址不匹配「{addr}」"));
            }
            #[cfg(target_os = "linux")]
            if nix::sys::socket::getsockopt(&listener, nix::sys::socket::sockopt::AcceptConn)
                != Ok(true)
            {
                return Err(format!("交接的 TCP 套接字未监听「{addr}」"));
            }
            listener
                .set_nonblocking(true)
                .map_err(|e| unavailable(addr, e))?;
            TcpListener::from_std(listener)
                .map(|socket| (addr, socket))
                .map_err(|e| unavailable(addr, e))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::router::Snapshot;
    use std::{os::fd::IntoRawFd, path::Path};

    #[tokio::test]
    async fn shutdown_yields_to_removal_on_the_only_worker() {
        use tokio::sync::{Mutex, oneshot};
        let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = socket.local_addr().unwrap();
        let fds: ListenFds = Arc::new(Fds::new().into());
        fds.lock().add(addr.to_string(), socket.as_raw_fd());
        let task = tokio::spawn(async move {
            let _ = socket.accept().await;
        });
        let bindings = Bindings {
            runtime: Handle::current(),
            fds: fds.clone(),
            active: HashMap::from([(addr, task)]),
        };
        let writer = Arc::new(Mutex::new(Some(bindings)));
        let (locked, ready) = oneshot::channel();
        let (resume, wait) = std::sync::mpsc::channel();
        let worker = writer.clone();
        let publish = tokio::task::spawn_blocking(move || {
            let mut guard = worker.try_lock().unwrap();
            locked.send(()).unwrap();
            // Bound the wait even if shutdown regresses to blocking the worker.
            wait.recv_timeout(Duration::from_secs(2)).unwrap();
            let bindings = guard.as_mut().unwrap();
            Handle::current().block_on(bindings.retire(|_| true));
        });
        ready.await.unwrap();
        let mut shutdown = std::pin::pin!(shutdown_tcp(&writer));
        tokio::select! {
            biased;
            _ = &mut shutdown => panic!("shutdown skipped the active writer"),
            _ = tokio::task::yield_now() => resume.send(()).unwrap(),
        }
        tokio::time::timeout(Duration::from_secs(3), shutdown)
            .await
            .unwrap();
        publish.await.unwrap();
        assert!(writer.lock().await.is_none());
        assert!(fds.lock().is_empty());
        TcpListener::bind(addr).await.unwrap();
    }

    #[tokio::test]
    async fn adopt_inherited_listener_and_check_its_address() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap();
        let source = format!(
            "[gateway]\nlisten='127.0.0.1:8180'\nadmin='127.0.0.1:9080'\n[[streams]]\nname='test'\nlisten='{addr}'\ntargets=['127.0.0.1:9']"
        );
        let snap = Snapshot::build(source.into(), None, Path::new(".")).unwrap();
        let fds: ListenFds = Arc::new(Fds::new().into());
        assert!(inherited(&snap.streams, &fds).is_err());
        let other = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        fds.lock().add(addr.to_string(), other.into_raw_fd());
        assert!(inherited(&snap.streams, &fds).is_err());
        fds.lock().add(addr.to_string(), listener.into_raw_fd());
        let sockets = inherited(&snap.streams, &fds).unwrap();
        let client = tokio::net::TcpStream::connect(addr).await.unwrap();
        assert_eq!(
            sockets[0].1.accept().await.unwrap().1,
            client.local_addr().unwrap()
        );
    }
}
