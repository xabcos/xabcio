use crate::{
    config::{Edit, MAX_CONFIG},
    router::{Live, Snapshot},
    wire::Answer,
};
use async_trait::async_trait;
use http::{Method, Response};
use pingora::{apps::http_app::ServeHttp, protocols::http::ServerSession};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::{Arc, atomic::Ordering::Relaxed},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::sync::{Mutex, Notify};

pub type Reply = Response<Vec<u8>>;
fn reply(code: u16, kind: &str, data: impl Into<Vec<u8>>) -> Reply {
    let body = data.into();
    const CSP: &str = "default-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'self'";
    Response::builder()
        .status(code)
        .header("content-type", kind)
        .header("content-length", body.len())
        .header("cache-control", "no-store")
        .header("x-content-type-options", "nosniff")
        .header("referrer-policy", "no-referrer")
        .header("content-security-policy", CSP)
        .body(body)
        .unwrap()
}
fn json_response(code: u16, data: &Value) -> Reply {
    reply(code, "application/json", data.to_string())
}
fn error(code: u16, why: &str) -> Reply {
    json_response(code, &json!({"error":why}))
}

fn asset(path: &str, console: bool) -> Option<Reply> {
    const JS: &str = "text/javascript; charset=utf-8";
    let (mime, body): (_, &[u8]) = match path {
        "/" => (
            "text/html; charset=utf-8",
            include_bytes!("../web/index.html"),
        ),
        "/i18n.js" => (JS, include_bytes!("../web/i18n.js")),
        "/app.js" => (JS, include_bytes!("../web/app.js")),
        "/fleet.js" => (JS, include_bytes!("../web/fleet.js")),
        "/style.css" => (
            "text/css; charset=utf-8",
            include_bytes!("../web/style.css"),
        ),
        "/mark.svg" => ("image/svg+xml", include_bytes!("../web/mark.svg")),
        "/favicon.ico" => (
            "image/vnd.microsoft.icon",
            include_bytes!("../web/favicon.ico"),
        ),
        "/apple-touch-icon.png" => ("image/png", include_bytes!("../web/apple-touch-icon.png")),
        "/llms.txt" if console => (
            "text/plain; charset=utf-8",
            include_bytes!("../web/llms.txt"),
        ),
        "/openapi.json" if console => ("application/json", include_bytes!("../web/openapi.json")),
        _ => return None,
    };
    let mut response = reply(200, mime, body);
    if mime.starts_with("image/") {
        response.headers_mut().insert(
            http::header::CACHE_CONTROL,
            http::HeaderValue::from_static("public, max-age=86400"),
        );
    }
    Some(response)
}

const COOKIE: &str = "__Host-xabcio";

fn bearer(headers: &http::HeaderMap) -> &str {
    headers
        .get("authorization")
        .and_then(|v| v.to_str().ok()?.strip_prefix("Bearer "))
        .unwrap_or_default()
}

fn session_cookie(headers: &http::HeaderMap) -> Option<&str> {
    headers
        .get_all("cookie")
        .iter()
        .filter_map(|h| h.to_str().ok())
        .flat_map(|h| h.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(name, _)| *name == COOKIE)
        .map(|(_, value)| value)
        .filter(|v| v.len() == 64 && v.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn set_cookie(response: &mut Reply, value: &str, age: u64) {
    let cookie =
        format!("{COOKIE}={value}; Path=/; Max-Age={age}; Secure; HttpOnly; SameSite=Strict");
    response
        .headers_mut()
        .insert(http::header::SET_COOKIE, cookie.parse().unwrap());
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Change {
    pub revision: String,
    pub source: Option<String>,
    pub edit: Option<Edit>,
    pub stream: Option<crate::config::StreamEdit>,
}

#[derive(Clone, Copy)]
pub enum Report<'a> {
    State,
    Stats,
    Poll(&'a str),
    Updated,
}

pub struct Control {
    pub live: Live,
    pub path: PathBuf,
    pub refresh: Arc<Notify>,
    boot: u128,
    started: Instant,
    pub(crate) writer: Mutex<Option<crate::stream::Bindings>>,
}

fn read(path: &Path) -> Result<String, String> {
    if fs::metadata(path).map_err(|e| e.to_string())?.len() > MAX_CONFIG as u64 {
        return Err("文件超过 256 KiB".into());
    }
    fs::read_to_string(path).map_err(|e| e.to_string())
}

fn persist(path: &Path, source: &str, expected: &str) -> Result<(), String> {
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .map_err(|e| e.to_string())?;
    let mut write = || -> Result<(), String> {
        file.write_all(source.as_bytes())
            .and_then(|_| file.sync_all())
            .map_err(|e| e.to_string())?;
        if read(path)? != expected {
            return Err("磁盘文件已有改动，请先从磁盘重载".into());
        }
        fs::rename(&tmp, path).map_err(|e| e.to_string())?;
        // The rename is already visible. Keep memory and disk consistent even if
        // the file system cannot provide directory durability.
        if let Some(dir) = path.parent()
            && let Err(e) = fs::File::open(dir).and_then(|d| d.sync_all())
        {
            eprintln!("config directory sync: {e}");
        }
        Ok(())
    };
    let result = write();
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

impl Control {
    pub fn open(path: &Path) -> Result<Self, String> {
        let path = path
            .canonicalize()
            .map_err(|e| format!("{} {e}", path.display()))?;
        let first = Snapshot::build(read(&path)?.into(), None, path.parent().unwrap())?;
        Ok(Self {
            path,
            live: Arc::new(arc_swap::ArcSwap::from_pointee(first)),
            refresh: Arc::new(Notify::new()),
            started: Instant::now(),
            boot: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos(),
            writer: Mutex::new(None),
        })
    }
    fn revision(&self, s: &Snapshot) -> String {
        format!("{}-{}", self.boot, s.version)
    }
    pub fn snapshot(&self, report: Report<'_>) -> Value {
        let s = self.live.load();
        let revision = self.revision(&s);
        // Within a revision Control already has the route identities and order.
        let heartbeat = matches!(report, Report::Poll(previous) if previous == revision);
        let full = !heartbeat && !matches!(report, Report::Stats);
        // Older Controls never refresh unknown fields in a full report.
        let diagnostics = !full || matches!(report, Report::State);
        let mut data = json!({
            "revision": revision, "uptime": self.started.elapsed().as_secs(),
        });
        if !heartbeat {
            data["version"] = json!(s.version);
            data["workers"] = json!(s.gateway.workers());
            data["rollback"] = json!(s.previous.is_some());
            data["build"] = json!(env!("CARGO_PKG_VERSION"));
        }
        let mut routes = Vec::with_capacity(s.routes.len());
        for r in &s.routes {
            let stats = &r.stats;
            let upstream = stats.upstream_5xx.load(Relaxed);
            let configured = stats.configured_5xx.load(Relaxed);
            let gateway = stats.unexpected_5xx.load(Relaxed) + configured;
            let mut entry = json!({
                "requests": stats.requests.load(Relaxed), "active": stats.active.load(Relaxed),
                "failures": upstream + gateway,
            });
            if !heartbeat {
                entry["name"] = json!(r.rule.name);
                entry["host"] = json!(r.rule.host);
                entry["aliases"] = json!(r.rule.aliases);
                entry["path"] = json!(r.rule.path);
            }
            if diagnostics {
                entry["diagnostics"] = json!({
                    "streams": stats.streams.load(Relaxed),
                    "upstream_429": stats.upstream_429.load(Relaxed),
                    "gateway_429": stats.gateway_429.load(Relaxed),
                    "upstream_5xx": upstream, "gateway_5xx": gateway,
                    "no_response": stats.no_response.load(Relaxed),
                });
                // Only the local rollout worker needs the split. Keep the
                // aggregate on the control link and in traffic statistics.
                if matches!(report, Report::State) && configured != 0 {
                    entry["diagnostics"]["configured_5xx"] = json!(configured);
                }
            }
            entry["targets"] = r.targets.report();
            if full {
                entry["rule"] = json!(r.rule);
                entry["id"] = Value::String(r.rule.identifier());
            }
            routes.push(entry);
        }
        data["routes"] = Value::Array(routes);
        if !s.streams.rules.is_empty() {
            data["streams"] = Value::Array(
                s.streams
                    .rules
                    .iter()
                    .map(|r| {
                        let stats = &r.stats;
                        let mut row = json!({
                            "connections":stats.connections.load(Relaxed),
                            "active":stats.active.load(Relaxed),
                            "denied":stats.denied.load(Relaxed),
                            "failovers":stats.failovers.load(Relaxed),
                            "failures":stats.failures.load(Relaxed),
                            "targets":r.targets.report(),
                        });
                        if !heartbeat {
                            row["name"] = json!(r.rule.name);
                            row["listen"] = json!(r.rule.listen);
                            row["sni"] = json!(r.rule.sni);
                        }
                        if full {
                            row["rule"] = json!(r.rule);
                        }
                        row
                    })
                    .collect(),
            );
        }
        if full {
            if matches!(report, Report::State | Report::Updated) {
                data["pid"] = json!(std::process::id());
            }
            data["source"] = json!(s.source.as_ref());
            data["gateway"] = json!(s.gateway);
            let certificates = s.certificates.iter().map(|(host, cert)| {
                json!({
                    "host": host, "expires_at": cert.expires_at(),
                    "mtls": cert.mutual(), "admin": cert.admin,
                })
            });
            data["certificates"] = Value::Array(certificates.collect());
        }
        data
    }
    pub fn change(&self, op: &str, change: Change, report: Report<'_>) -> Answer {
        let Ok(mut writer) = self.writer.try_lock() else {
            return Answer::error(409, "正在发布另一项更改，请稍后重试");
        };
        // The deployment helper holds an exclusive flock across both generations.
        let Ok(dir) = fs::File::open(self.path.parent().unwrap()) else {
            return Answer::error(500, "无法打开配置目录");
        };
        if dir.try_lock_shared().is_err() {
            return Answer::error(409, "节点正在升级，请稍后重试");
        }
        let old = self.live.load_full();
        if change.revision != self.revision(&old) {
            return Answer::error(409, "运行配置已更新，请先载入最新版本");
        }
        let candidate = match op {
            "reload" => read(&self.path).map(Arc::from),
            "rollback" => old
                .previous
                .clone()
                .ok_or_else(|| "没有可回退的版本".into()),
            _ => match (change.source, change.edit, change.stream) {
                (Some(src), None, None) => Ok(src.into()),
                (None, Some(edit), None) => edit.apply(&old.source).map(Arc::from),
                (None, None, Some(edit)) => edit.apply(&old.source).map(Arc::from),
                _ => Err("请提交一份完整的 TOML 或一项路由变更".into()),
            },
        };
        let source = match candidate {
            Ok(s) => s,
            Err(e) => return Answer::error(400, &e),
        };
        let mut next = match Snapshot::build(source, Some(&old), self.path.parent().unwrap()) {
            Ok(s) => s,
            Err(e) => return Answer::error(422, &e),
        };
        let reserved = match next.streams.reserve(Some(&old.streams)) {
            Ok(sockets) => sockets,
            Err(e) => return Answer::error(422, &e),
        };
        if op == "validate" {
            return Answer::ok(
                json!({"count":next.routes.len(),"stream_count":next.streams.rules.len(),"source":next.source.as_ref()}),
            );
        }
        let Some(bindings) = writer.as_mut() else {
            return Answer::error(409, "节点尚未就绪");
        };
        let sockets = match reserved.listen(bindings) {
            Ok(sockets) => sockets,
            Err(e) => return Answer::error(422, &e),
        };
        next.gateway.access_log.prepare();
        if op != "reload"
            && let Err(e) = persist(&self.path, &next.source, &old.source)
        {
            return Answer::error(409, &e);
        }
        if old.source == next.source {
            next.previous = old.previous.clone();
        }
        eprintln!(
            "config {} via {} ({} routes)",
            next.version,
            op,
            next.routes.len()
        );
        self.live.store(Arc::new(next));
        bindings.install(&self.live, sockets);
        self.refresh.notify_one();
        Answer::ok(self.snapshot(report))
    }
}

#[derive(Clone)]
pub struct Admin {
    pub control: Arc<Control>,
    pub token: Option<String>,
    pub managed: bool,
    pub console: Option<PathBuf>,
}

#[async_trait]
impl ServeHttp for Admin {
    async fn response(&self, s: &mut ServerSession) -> Reply {
        // Requests reaching this interface through the proxy must never acquire local privileges.
        s.set_keepalive(None);
        let req = s.req_header();
        let bind = self.control.live.load().gateway.admin;
        let authority = req
            .headers
            .get("host")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default();
        if !(authority == bind.to_string() || authority == format!("localhost:{}", bind.port()))
            || req.headers.contains_key("x-forwarded-for")
            || req.headers.contains_key("forwarded")
        {
            return error(403, "仅允许本地同源管理请求");
        }
        self.handle(s, &format!("http://{authority}"), false).await
    }
}

impl Admin {
    // Only the SNI-checked TLS vhost may reach this method. Forwarded headers
    // never grant the permission to serve the UI or receive a bearer token.
    pub async fn public(&self, s: &mut ServerSession, name: &str, tls: bool) -> Reply {
        if !tls {
            let req = s.req_header();
            if req
                .headers
                .get("x-forwarded-proto")
                .is_some_and(|v| v == "https")
                || !matches!(req.method, Method::GET | Method::HEAD)
            {
                return error(403, "管理入口需要 HTTPS 回源");
            }
            let mut redirect = reply(308, "text/plain", Vec::new());
            redirect
                .headers_mut()
                .insert("location", format!("https://{name}/").parse().unwrap());
            return redirect;
        }
        if self.token.is_none() {
            return error(403, "管理入口未配置密钥");
        }
        let mut response = self.handle(s, &format!("https://{name}"), true).await;
        response.headers_mut().insert(
            "strict-transport-security",
            http::HeaderValue::from_static("max-age=86400"),
        );
        response
    }

    async fn handle(&self, s: &mut ServerSession, origin: &str, public: bool) -> Reply {
        let req = s.req_header();
        if req.headers.get("origin").is_some_and(|v| v != origin) {
            return error(403, "仅允许同源管理请求");
        }
        let path = req.uri.path();
        let console = self.console.as_deref().filter(|_| public);
        if self.managed && public && console.is_none() {
            return error(403, "此节点未托管管理中心");
        }
        if matches!(req.method, Method::GET | Method::HEAD)
            && let Some(response) = asset(path, console.is_some())
        {
            return response;
        }
        if let Some(socket) = console {
            let mut res = self.forward(s, socket).await;
            res.headers_mut()
                .insert("x-xabcio-session", http::HeaderValue::from_static("1"));
            return res;
        }
        if !req.headers.get("x-xabcio").is_some_and(|v| v == "1") {
            return error(403, "缺少管理请求标记");
        }
        if let Some(secret) = &self.token {
            let got = bearer(&req.headers);
            if got.len() != secret.len() || !openssl::memcmp::eq(got.as_bytes(), secret.as_bytes())
            {
                return error(401, "请输入有效的管理密钥");
            }
        }
        let op = match (req.method.as_str(), path) {
            ("GET", "/api/me") => {
                return json_response(200, &json!({"mode":"standalone","role":"owner"}));
            }
            ("GET", "/api/state") => {
                let mut state = self.control.snapshot(Report::State);
                // A Linux Node with file capabilities can stat its own executable
                // even when the rollout user cannot follow /proc/<pid>/exe.
                if self.managed
                    && !public
                    && let Ok(meta) = fs::metadata("/proc/self/exe")
                {
                    use std::os::unix::fs::MetadataExt;
                    state["executable"] = json!({"dev":meta.dev(), "ino":meta.ino()});
                }
                return json_response(200, &state);
            }
            ("GET", "/api/stats") => {
                return json_response(200, &self.control.snapshot(Report::Stats));
            }
            ("POST", "/api/validate") if !self.managed => "validate",
            ("PUT", "/api/config") if !self.managed => "publish",
            ("POST", "/api/reload") => "reload",
            ("POST", "/api/rollback") if !self.managed => "rollback",
            _ => return error(404, "没有这个接口"),
        };
        let body = match read_body(s).await {
            Ok(b) => b,
            Err(e) => return e,
        };
        let change = match serde_json::from_slice(&body) {
            Ok(x) => x,
            Err(e) => return error(400, &e.to_string()),
        };
        let control = self.control.clone();
        tokio::task::spawn_blocking(move || control.change(op, change, Report::State))
            .await
            .map(|a| json_response(a.code, &a.data))
            .unwrap_or_else(|_| error(500, "配置处理失败"))
    }

    async fn forward(&self, s: &mut ServerSession, socket: &Path) -> Reply {
        let req = s.req_header();
        if !req.uri.path().starts_with("/api/") {
            return error(404, "没有这个接口");
        }
        let auth = bearer(&req.headers);
        let session_api = req.uri.path() == "/api/session";
        let login = session_api && req.method == Method::POST;
        let logout = session_api && req.method == Method::DELETE;
        let explicit = req.headers.contains_key("authorization");
        if auth.len() > 512 || (auth.is_empty() && (explicit || login)) {
            return error(401, "请输入有效的管理密钥");
        }
        // An explicit bearer never falls back to the browser's permissions.
        let cookie = if explicit && !logout {
            None
        } else {
            session_cookie(&req.headers)
        };
        if !explicit && cookie.is_none() && !logout {
            return error(401, "请输入管理密钥");
        }
        // handle() already checked the Origin value. Require it on browser writes.
        if (session_api || cookie.is_some())
            && (!req.headers.get("x-xabcio").is_some_and(|v| v == "1")
                || (req.method != Method::GET && !req.headers.contains_key("origin"))
                || req
                    .headers
                    .get("sec-fetch-site")
                    .is_some_and(|v| v != "same-origin"))
        {
            return error(403, "仅允许同源控制台请求");
        }
        let fresh = if login {
            let mut bytes = [0u8; 32];
            if openssl::rand::rand_bytes(&mut bytes).is_err() {
                return error(500, "无法创建登录会话");
            }
            Some(hex::encode(bytes))
        } else {
            None
        };
        let Some(remote) = s
            .client_addr()
            .and_then(|a| a.as_inet())
            .map(|a| a.ip().to_canonical())
        else {
            return error(403, "无法识别来源");
        };
        let client = self
            .control
            .live
            .load()
            .gateway
            .forwarded_client(remote, &req.headers)
            .unwrap_or(remote);
        let mut call = crate::wire::Call {
            method: req.method.to_string(),
            path: req.uri.path().to_owned(),
            query: req.uri.query().unwrap_or_default().to_string(),
            auth: auth.to_owned(),
            session: fresh.as_deref().or(cookie).map(crate::wire::digest),
            client,
            body: Value::Null,
        };
        if matches!(
            req.method,
            Method::POST | Method::PUT | Method::PATCH | Method::DELETE
        ) {
            let data = match read_body(s).await {
                Ok(b) => b,
                Err(e) => return e,
            };
            if !data.is_empty() {
                call.body = match serde_json::from_slice(&data) {
                    Ok(b) => b,
                    Err(_) => return error(400, "无效的 JSON 请求"),
                };
            }
        }
        match crate::wire::invoke(socket, &call).await {
            Ok(res) => {
                let age = res.data["max_age"].as_u64();
                let mut response = json_response(res.code, &res.data);
                if let Some(tag) = res.grant.and_then(|g| g.parse().ok()) {
                    response.headers_mut().insert("x-xabcio-grant", tag);
                }
                if res.code == 200
                    && let (Some(token), Some(age)) = (fresh, age)
                {
                    set_cookie(&mut response, &token, age);
                } else if (logout && res.code == 200) || (!explicit && res.code == 401) {
                    set_cookie(&mut response, "", 0);
                } else if let Some(age) = res.renewal
                    && let Some(token) = session_cookie(&s.req_header().headers)
                {
                    set_cookie(&mut response, token, age);
                }
                response
            }
            Err(_) => error(503, "管理中心暂时不可用，请确认发布记录后再重试"),
        }
    }
}
async fn read_body(s: &mut ServerSession) -> Result<Vec<u8>, Reply> {
    s.set_read_timeout(Some(Duration::from_secs(5)));
    let mut body = Vec::new();
    loop {
        match s.read_request_body().await {
            Ok(Some(chunk)) if body.len() + chunk.len() <= MAX_CONFIG * 2 => {
                body.extend_from_slice(&chunk)
            }
            Ok(Some(_)) => return Err(error(413, "管理请求过大")),
            Ok(None) => break,
            Err(_) => return Err(error(400, "请求体不完整")),
        }
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_heartbeats_send_diagnostics_to_control() {
        let control = Control::open(Path::new("xabcio.example.toml")).unwrap();
        let state = control.snapshot(Report::State);
        let stats = control.snapshot(Report::Stats);
        let revision = state["revision"].as_str().unwrap();
        let delta = control.snapshot(Report::Poll(revision));
        for report in [Report::Poll(""), Report::Updated] {
            let full = control.snapshot(report);
            assert_eq!(full["source"], state["source"]);
            assert_eq!(full["routes"][0]["rule"], state["routes"][0]["rule"]);
            assert!(full["routes"][0].get("diagnostics").is_none());
        }
        let row = &delta["routes"][0];
        assert!(row["diagnostics"].is_object());
        assert!(row.get("name").is_none() && row.get("rule").is_none());
        assert!(delta.get("source").is_none() && delta.get("gateway").is_none());
        for local in [state, stats] {
            assert!(local["routes"][0]["name"].is_string());
            for field in ["requests", "failures", "active", "targets", "diagnostics"] {
                assert_eq!(local["routes"][0][field], row[field]);
            }
        }
    }
}
