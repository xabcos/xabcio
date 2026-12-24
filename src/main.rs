mod access;
mod admin;
mod cache;
mod config;
mod control;
mod files;
mod node;
mod policy;
mod proxy;
mod router;
mod stream;
mod tls;
mod upstream;
mod wire;

use admin::{Admin, Control};
use pingora::{
    prelude::{Opt, Server, background_service, http_proxy_service},
    server::configuration::ServerConf,
    services::listening::Service,
};
use std::{
    env, fs::OpenOptions, io::Write, os::unix::fs::OpenOptionsExt, path::PathBuf,
    process::ExitCode, sync::Arc,
};

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("xabcio: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), String> {
    let mut args = env::args().skip(1).peekable();
    let cmd = args.next().unwrap_or_else(|| "run".into());
    let default = match cmd.as_str() {
        "node" => "node.toml",
        "control" => "control.toml",
        _ => "xabcio.toml",
    };
    let upgrade = cmd == "node" && args.next_if(|v| v == "--upgrade").is_some();
    if upgrade && !cfg!(target_os = "linux") {
        return Err("Pingora 监听交接仅支持 Linux".into());
    }
    let mut path = PathBuf::from(args.next().unwrap_or_else(|| default.into()));
    if args.next().is_some() {
        return Err("请指定一个配置文件".into());
    }
    match cmd.as_str() {
        "init" => {
            let mut f = OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(&path)
                .map_err(|e| e.to_string())?;
            f.write_all(include_bytes!("../xabcio.example.toml"))
                .map_err(|e| e.to_string())?;
            println!("已创建 {}", path.display());
            return Ok(());
        }
        "-h" | "--help" => {
            println!("xabcio [init|check|run|node [--upgrade]|control] [file.toml]");
            return Ok(());
        }
        "-V" | "--version" => {
            println!("xabcio {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        "check" | "run" | "node" | "control" => {}
        _ => return Err("使用 xabcio [init|check|run|node|control] [file.toml]".into()),
    }
    let token = env::var("XABCIO_ADMIN_TOKEN").ok();
    if token
        .as_ref()
        .is_some_and(|s| s.len() < 24 || s.len() > 512 || !s.bytes().all(|b| b.is_ascii_graphic()))
    {
        return Err("管理密钥需为 24–512 个可打印的非空白 ASCII 字符".into());
    }
    let mut settings = None;
    if matches!(cmd.as_str(), "control" | "node") {
        let full = path.canonicalize().map_err(|e| e.to_string())?;
        env::set_current_dir(full.parent().unwrap()).map_err(|e| e.to_string())?;
        if cmd == "control" {
            let token = token.ok_or("Control 需要 XABCIO_ADMIN_TOKEN")?;
            return control::run(wire::read(&full).map_err(|e| e.to_string())?, token)
                .map_err(|e| e.to_string());
        }
        let node: node::Settings = wire::read(&full).map_err(|e| e.to_string())?;
        path = node.config.clone();
        settings = Some(node);
    }
    let control = Arc::new(Control::open(&path)?);
    let snap = control.live.load_full();
    let g = &snap.gateway;
    if token.is_none() && (settings.is_some() || g.tls.iter().any(|s| s.admin)) {
        return Err("受管节点和 HTTPS 管理入口必须配置 XABCIO_ADMIN_TOKEN".into());
    }
    let https = if g.https.is_some() {
        Some(tls::listener(control.live.clone())?)
    } else {
        None
    };
    let grace = match env::var_os("XABCIO_GRACE_SECONDS") {
        None => 30,
        Some(raw) => raw
            .to_str()
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|s| (1..=86400).contains(s))
            .ok_or("XABCIO_GRACE_SECONDS 必须为 1–86400 秒")?,
    };
    eprintln!(
        "xabcio {} · {} routes · {} threads · grace {grace}s · http://{} · admin http://{} ({})",
        env!("CARGO_PKG_VERSION"),
        snap.routes.len(),
        g.workers(),
        g.listen,
        g.admin,
        if token.is_some() {
            "bearer"
        } else {
            "loopback"
        }
    );
    if !snap.streams.rules.is_empty() {
        eprintln!("TCP · {} rules", snap.streams.rules.len());
    }
    if cmd == "check" {
        return Ok(());
    }
    // Complete all fallible initialization before advertising the transfer socket.
    let console = Admin {
        control: control.clone(),
        token,
        managed: settings.is_some(),
        console: settings.as_ref().and_then(|n| n.console.clone()),
    };
    let link = settings
        .map(|s| node::Agent::new(s, control.clone()))
        .transpose()
        .map_err(|e| e.to_string())?;
    let initial = if upgrade {
        node::check_upgrade_dir()?;
        None
    } else {
        Some(snap.streams.reserve(None)?)
    };
    let conf = ServerConf {
        upgrade_sock: node::SOCKET.into(),
        threads: g.workers(),
        upstream_keepalive_pool_size: 256,
        // Pingora 0.9.1 counts the first attempt against this budget.
        max_retries: 1,
        grace_period_seconds: Some(grace),
        graceful_shutdown_timeout_seconds: Some(5),
        ..Default::default()
    };
    let mut server = Server::new_with_opt_and_conf(
        Opt {
            upgrade,
            ..Default::default()
        },
        conf,
    );
    server.bootstrap();
    g.access_log.prepare();
    let proxy = proxy::Proxy {
        admin: console.clone(),
    };
    let mut edge = http_proxy_service(&server.configuration, proxy);
    let mut options = pingora::apps::HttpServerOptions::default();
    options.keepalive_request_limit = Some(1000);
    options.h2_idle_timeout = Some(std::time::Duration::from_secs(65));
    edge.app_logic_mut().unwrap().server_options = Some(options);
    edge.add_tcp(&g.listen.to_string());
    if let (Some(addr), Some(settings)) = (g.https, https) {
        eprintln!("https://{addr} · {} certificates", g.tls.len());
        edge.add_tls_with_settings(&addr.to_string(), None, settings);
    }
    let probes = upstream::Probes(control.live.clone(), control.refresh.clone());
    let mut admin = Service::new("Control".into(), console);
    admin.add_tcp(&g.admin.to_string());
    admin.threads = Some(1);
    drop(snap);
    let edge = server.add_service(stream::Edge {
        http: edge,
        control,
        initial,
    });
    server.add_service(admin).add_dependency(&edge);
    if let Some(link) = link {
        server.add_service(link).add_dependency(&edge);
    }
    server.add_service(background_service("TCP health", probes));
    server.run_forever();
}
