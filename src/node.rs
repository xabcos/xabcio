use crate::{
    admin::{Change, Control, Report},
    wire::{self, Answer, Command, Result},
};
use async_trait::async_trait;
use openssl::{
    ssl::{SslConnector, SslFiletype, SslMethod, SslVersion},
    x509::{X509, store::X509StoreBuilder},
};
use pingora::{
    server::{ListenFds, ShutdownWatch},
    services::Service,
};
use serde::Deserialize;
use std::{
    fs, net::SocketAddr, os::unix::fs::MetadataExt, path::PathBuf, pin::Pin, sync::Arc,
    time::Duration,
};
use tokio::{
    net::TcpStream,
    time::{sleep, timeout},
};
use tokio_openssl::SslStream;

pub const SOCKET: &str = "run/upgrade.sock";

// Pingora chmods the socket to 0666. Keep it behind a private directory.
pub fn check_upgrade_dir() -> std::result::Result<(), String> {
    let root = fs::metadata(".").map_err(|e| e.to_string())?;
    let run = fs::symlink_metadata("run").map_err(|e| e.to_string())?;
    if !run.is_dir()
        || root.uid() != run.uid()
        || root.mode() & 0o022 != 0
        || run.mode() & 0o077 != 0
    {
        return Err("升级需要同属主的私有 run 目录（0700）".into());
    }
    Ok(())
}

// Copy Pingora's listeners without triggering its unconditional SIGQUIT shutdown.
// The deployment helper sends SIGTERM only after verifying the successor.
async fn transfers(fds: ListenFds) {
    use tokio::signal::unix::{SignalKind, signal};
    let mut request = signal(SignalKind::user_defined2()).expect("SIGUSR2");
    while request.recv().await.is_some() {
        if check_upgrade_dir().is_err() || !std::path::Path::new(SOCKET).exists() {
            continue;
        }
        let fds = fds.clone();
        match tokio::task::spawn_blocking(move || fds.lock().send_to_sock(SOCKET)).await {
            Ok(Ok(_)) => eprintln!("listeners shared"),
            result => eprintln!("listener transfer failed: {result:?}"),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub config: PathBuf,
    pub control: SocketAddr,
    pub server_name: String,
    pub ca: PathBuf,
    pub cert: PathBuf,
    pub key: PathBuf,
    pub console: Option<PathBuf>,
}
pub struct Agent {
    tls: SslConnector,
    settings: Settings,
    engine: Arc<Control>,
}
impl Agent {
    pub fn new(settings: Settings, engine: Arc<Control>) -> Result<Self> {
        let mut tls = SslConnector::builder(SslMethod::tls_client())?;
        tls.set_min_proto_version(Some(SslVersion::TLS1_3))?;
        let mut roots = X509StoreBuilder::new()?;
        roots.add_cert(X509::from_pem(&std::fs::read(&settings.ca)?)?)?;
        tls.set_cert_store(roots.build());
        tls.set_certificate_chain_file(&settings.cert)?;
        tls.set_private_key_file(&settings.key, SslFiletype::PEM)?;
        tls.check_private_key()?;
        if engine.live.load().gateway.tls.iter().any(|s| s.admin) != settings.console.is_some() {
            return Err("托管控制台的节点需要同时配置 admin TLS 域名和 console 套接字".into());
        }
        Ok(Self {
            tls: tls.build(),
            settings,
            engine,
        })
    }
    async fn execute(&self, cmd: Command) -> Result<Answer> {
        let (op, revision, source) = match cmd {
            Command::Poll { revision } => {
                return Ok(Answer::ok(self.engine.snapshot(Report::Poll(&revision))));
            }
            Command::Validate { revision, source } => ("validate", revision, Some(source)),
            Command::Publish { revision, source } => ("publish", revision, Some(source)),
            Command::Reload { revision, .. } => ("reload", revision, None),
        };
        // The same validation, compare-and-swap and atomic file replacement as standalone.
        let engine = self.engine.clone();
        Ok(tokio::task::spawn_blocking(move || {
            engine.change(
                op,
                Change {
                    revision,
                    source,
                    edit: None,
                    stream: None,
                },
                Report::Updated,
            )
        })
        .await?)
    }
    async fn connect(&self) -> Result<SslStream<TcpStream>> {
        let tcp = TcpStream::connect(self.settings.control).await?;
        tcp.set_nodelay(true)?;
        let ssl = self.tls.configure()?.into_ssl(&self.settings.server_name)?;
        let mut stream = SslStream::new(ssl, tcp)?;
        if let Err(error) = Pin::new(&mut stream).connect().await {
            return Err(format!(
                "TLS {}: {} ({error})",
                self.settings.server_name,
                stream.ssl().verify_result()
            )
            .into());
        }
        Ok(stream)
    }
    async fn session(&self) -> Result<()> {
        let mut stream = timeout(Duration::from_secs(6), self.connect()).await??;
        loop {
            let cmd = timeout(Duration::from_secs(20), wire::recv(&mut stream)).await??;
            let reply = self.execute(cmd).await?;
            timeout(Duration::from_secs(8), wire::send(&mut stream, &reply)).await??;
        }
    }
    async fn link(&self) {
        // During handoff only the old process should own the Control session.
        while fs::File::open(".").is_ok_and(|dir| dir.try_lock_shared().is_err()) {
            sleep(Duration::from_millis(100)).await;
        }
        let mut delay = 1;
        loop {
            let start = std::time::Instant::now();
            if let Err(e) = self.session().await {
                eprintln!("control link: {e}");
            }
            if start.elapsed().as_secs() > 10 {
                delay = 1;
            }
            sleep(Duration::from_secs(delay)).await;
            delay = (delay * 2).min(15);
        }
    }
}

#[async_trait]
impl Service for Agent {
    fn name(&self) -> &str {
        "Control link"
    }
    fn threads(&self) -> Option<usize> {
        Some(1)
    }
    fn listen_addresses(&self) -> Option<Vec<String>> {
        Some(Vec::new())
    }
    async fn start_service(
        &mut self,
        fds: Option<ListenFds>,
        mut shutdown: ShutdownWatch,
        _: usize,
    ) {
        tokio::select! {
            _ = shutdown.changed() => {},
            _ = self.link() => {},
            _ = transfers(fds.expect("Pingora listeners")) => {},
        }
    }
}
