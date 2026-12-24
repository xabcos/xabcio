use crate::{access, cache, files, router::Route, tls::Identity, upstream::Lease};
use async_trait::async_trait;
use bytes::Bytes;
use http::{HeaderValue, Method};
use pingora::{
    Error, ErrorSource,
    ErrorType::{self, HTTPStatus},
    Result,
    http::{RequestHeader, ResponseHeader},
    modules::http::HttpModules,
    prelude::HttpPeer,
    proxy::{FailToProxy, ProxyHttp, Session},
    upstreams::peer::Peer,
};
use std::{
    net::IpAddr,
    sync::{Arc, atomic::Ordering::Relaxed},
    time::Duration,
};

pub struct Proxy {
    pub admin: crate::admin::Admin,
}

enum Destination {
    Traffic(Arc<Route>),
    Admin(String),
}

#[derive(Default)]
pub struct Context {
    route: Option<Arc<Route>>,
    lease: Option<Lease>,
    origin: Option<HeaderValue>,
    received: u64,
    client: Option<IpAddr>,
    https: bool,
    trusted: bool,
    streaming: bool,
    configured_response: bool,
    upstream_status: u16,
    fill: Option<Box<cache::Fill>>,
    access: Option<access::Entry>,
}

impl Drop for Context {
    fn drop(&mut self) {
        if let Some(route) = &self.route {
            if self.streaming {
                route.stats.streams.fetch_sub(1, Relaxed);
            }
            route.stats.active.fetch_sub(1, Relaxed);
        }
    }
}

fn host(req: &RequestHeader) -> Option<&str> {
    if let Some(s) = req.uri.host() {
        return Some(s);
    }
    let raw = req.headers.get("host")?.to_str().ok()?;
    let name = if raw.starts_with('[') {
        &raw[..=raw.find(']')?]
    } else {
        raw.split_once(':').map_or(raw, |(name, _)| name)
    };
    (!name.is_empty()).then_some(name)
}

pub fn decorate(ctx: &Context, resp: &mut ResponseHeader) -> Result<()> {
    let Some(r) = ctx.route.as_ref() else {
        return Ok(());
    };
    for (name, value) in &r.compiled.headers {
        resp.insert_header(name.clone(), value.clone())?;
    }
    if r.rule.cors.is_empty() {
        return Ok(());
    }
    let policy = &r.rule.policy;
    for name in [
        "access-control-allow-origin",
        "access-control-allow-credentials",
        "access-control-allow-headers",
        "access-control-allow-methods",
        "access-control-max-age",
    ] {
        resp.remove_header(name);
    }
    resp.append_header(
        "vary",
        "Origin, Access-Control-Request-Method, Access-Control-Request-Headers",
    )?;
    if let Some(origin) = &ctx.origin {
        resp.insert_header("access-control-allow-origin", origin.clone())?;
        resp.insert_header(
            "access-control-allow-methods",
            policy
                .cors_methods
                .as_deref()
                .unwrap_or("GET, HEAD, POST, PUT, PATCH, DELETE, OPTIONS"),
        )?;
        if let Some(h) = &policy.cors_headers {
            resp.insert_header("access-control-allow-headers", h.as_str())?;
        }
        resp.insert_header(
            "access-control-max-age",
            policy.cors_age.unwrap_or(600).to_string(),
        )?;
    }
    Ok(())
}

async fn reply(session: &mut Session, ctx: &Context, status: u16, preflight: bool) -> Result<()> {
    let mut resp = ResponseHeader::build(status, Some(6))?;
    decorate(ctx, &mut resp)?;
    if preflight
        && !resp.headers.contains_key("access-control-allow-headers")
        && let Some(headers) = session
            .req_header()
            .headers
            .get("access-control-request-headers")
    {
        resp.insert_header("access-control-allow-headers", headers.clone())?;
    }
    if status == 301
        && let Some(url) = ctx
            .route
            .as_ref()
            .and_then(|r| r.rule.policy.redirect.as_deref())
    {
        resp.insert_header("location", url)?;
    }
    if !matches!(status, 204 | 304) {
        resp.insert_header("content-length", "0")?;
    }
    session.write_response_header(Box::new(resp), true).await?;
    // Pingora 0.9.1 uses the header's end flag for modules only. The error
    // path may skip Session::finish, so explicitly send END_STREAM on H2.
    if session.is_http2() {
        session.write_response_body(None, true).await?;
    }
    Ok(())
}

// Bound each write separately so a progressing download can outlive the timeout.
pub async fn write_body(s: &mut Session, mut bytes: Bytes) -> Result<()> {
    const CHUNK: usize = 64 * 1024;
    while bytes.len() > CHUNK {
        s.write_response_body(Some(bytes.split_to(CHUNK)), false)
            .await?;
    }
    s.write_response_body(Some(bytes), true).await
}

impl Proxy {
    // The snapshot guard never crosses an await. A long-lived stream pins only its own route.
    fn select(&self, s: &Session, ctx: &mut Context) -> Result<Destination> {
        let req = s.req_header();
        if req.method == Method::CONNECT || !req.uri.path().starts_with('/') {
            return Err(Error::new(HTTPStatus(400)));
        }
        let name = host(req)
            .ok_or_else(|| Error::new(HTTPStatus(400)))?
            .trim_end_matches('.');
        let snap = self.admin.control.live.load();
        let lower;
        let name = if name.bytes().any(|b| b.is_ascii_uppercase()) {
            lower = name.to_ascii_lowercase();
            lower.as_str()
        } else {
            name
        };
        let unknown = if snap.gateway.drop_unknown_hosts {
            0
        } else {
            404
        };
        let certificate = snap.certificates.get(name);
        if let Some(tls) = s.digest().and_then(|d| d.ssl_digest.as_ref()) {
            let identity = tls
                .extension
                .get::<Identity>()
                .ok_or_else(|| Error::new(HTTPStatus(421)))?;
            let cert = certificate.ok_or_else(|| Error::new(HTTPStatus(421)))?;
            if identity.sni != name || (cert.mutual() && !identity.verified) {
                return Err(Error::new(HTTPStatus(421)));
            }
            ctx.https = true;
        } else if certificate.is_some_and(|c| c.https_only && !c.admin) {
            return Err(Error::new(HTTPStatus(unknown)));
        }
        // This check must precede any trusted CDN processing. A header cannot
        // substitute for the encrypted transport to the management listener.
        if certificate.is_some_and(|c| c.admin) {
            let challenge = req.uri.path().starts_with("/.well-known/acme-challenge/")
                && snap
                    .lookup(name, req.uri.path())
                    .is_some_and(|r| r.rule.policy.acme);
            if !challenge {
                return Ok(Destination::Admin(name.to_owned()));
            }
        }
        let route = snap
            .lookup(name, req.uri.path())
            .cloned()
            .ok_or_else(|| Error::new(HTTPStatus(if snap.knows(name) { 404 } else { unknown })))?;
        route.stats.requests.fetch_add(1, Relaxed);
        route.stats.active.fetch_add(1, Relaxed);
        ctx.route = Some(route.clone());
        ctx.access = snap.gateway.access_log.begin();
        let remote = s
            .client_addr()
            .and_then(|a| a.as_inet())
            .map(|a| a.ip().to_canonical())
            .ok_or_else(|| Error::new(HTTPStatus(400)))?;
        let cf = snap.gateway.forwarded_client(remote, &req.headers);
        let client = cf.unwrap_or(remote);
        ctx.client = Some(client);
        ctx.trusted = cf.is_some();
        if ctx.trusted
            && req
                .headers
                .get("x-forwarded-proto")
                .is_some_and(|v| v == "https")
        {
            ctx.https = true;
        }
        if !route.rule.policy.permits(remote, client, ctx.trusted)
            || route.compiled.blocks(&req.headers)
        {
            return Err(Error::new(HTTPStatus(403)));
        }
        Ok(Destination::Traffic(route))
    }
}

#[async_trait]
impl ProxyHttp for Proxy {
    type CTX = Context;
    fn new_ctx(&self) -> Context {
        Context::default()
    }
    fn init_downstream_modules(&self, _: &mut HttpModules) {}

    async fn request_filter(&self, s: &mut Session, ctx: &mut Context) -> Result<bool> {
        let route = match self.select(s, ctx)? {
            Destination::Traffic(route) => route,
            Destination::Admin(name) => {
                let response = self.admin.public(s, &name, ctx.https).await;
                let (parts, body) = response.into_parts();
                let empty = body.is_empty() || s.req_header().method == Method::HEAD;
                s.write_response_header(Box::new(parts.into()), empty)
                    .await?;
                if !empty {
                    s.write_response_body(Some(Bytes::from(body)), true).await?;
                }
                return Ok(true);
            }
        };
        let rule = &route.rule;
        s.set_write_timeout(Some(Duration::from_secs(rule.timeout_secs)));
        let req = s.req_header();
        if !rule.cors.is_empty() {
            let origin = req.headers.get("origin");
            ctx.origin = if rule.cors[0] == "*" {
                Some(HeaderValue::from_static("*"))
            } else {
                origin
                    .filter(|v| rule.cors.iter().any(|o| o.as_bytes() == v.as_bytes()))
                    .cloned()
            };
            if req.method == Method::OPTIONS {
                if ctx.origin.is_none() {
                    return Err(Error::new(HTTPStatus(403)));
                }
                reply(s, ctx, 204, true).await?;
                return Ok(true);
            }
        }
        if let Some(size) = req.headers.get("content-length") {
            let n = size
                .to_str()
                .ok()
                .and_then(|s| s.parse::<u64>().ok())
                .ok_or_else(|| Error::new(HTTPStatus(400)))?;
            if n > route.compiled.max_body {
                return Err(Error::new(HTTPStatus(413)));
            }
        }
        if let Some(file) = &route.file {
            files::serve(s, ctx, file, rule.policy.acme).await?;
            return Ok(true);
        }
        if let Some(status) = rule
            .policy
            .status
            .or_else(|| rule.policy.redirect.as_ref().map(|_| 301))
        {
            let result = reply(s, ctx, status, false).await;
            // The status can already be on the wire when H2 END_STREAM fails.
            ctx.configured_response = s.response_written().is_some_and(|h| h.status == status);
            result?;
            return Ok(true);
        }
        if let Some(cache) = &route.cache
            && let Some(key) = cache::key(req, host(req).unwrap_or_default(), ctx.https)
        {
            if cache.hit(s, &key, false).await? {
                return Ok(true);
            }
            ctx.fill = Some(Box::new(cache::Fill::new(key)));
        }
        let upload_timeout = if s.is_upgrade_req() {
            rule.timeout_secs
        } else {
            rule.timeout_secs.min(300)
        };
        s.set_read_timeout(Some(Duration::from_secs(upload_timeout)));
        Ok(false)
    }
    async fn request_body_filter(
        &self,
        s: &mut Session,
        body: &mut Option<Bytes>,
        _: bool,
        ctx: &mut Context,
    ) -> Result<()> {
        if !s.was_upgraded()
            && let (Some(part), Some(r)) = (body, &ctx.route)
        {
            ctx.received = ctx.received.saturating_add(part.len() as u64);
            if ctx.received > r.compiled.max_body {
                return Err(Error::new(HTTPStatus(413)));
            }
        }
        Ok(())
    }

    async fn upstream_peer(&self, _: &mut Session, ctx: &mut Context) -> Result<Box<HttpPeer>> {
        let target = ctx
            .route
            .as_ref()
            .and_then(|r| r.select())
            .ok_or_else(|| Error::new(HTTPStatus(502)))?;
        ctx.lease = target.track();
        Ok(Box::new(target.peer.clone()))
    }

    fn fail_to_connect(
        &self,
        _: &mut Session,
        peer: &HttpPeer,
        ctx: &mut Context,
        mut error: Box<Error>,
    ) -> Box<Error> {
        // TCP reachability is shared. Never penalize an address for a TLS,
        // application or downstream error, or replay the failed HTTP request.
        let network = matches!(
            error.etype(),
            ErrorType::ConnectRefused | ErrorType::ConnectNoRoute
        ) || (!peer.tls() && error.etype() == &ErrorType::ConnectTimedout);
        if network
            && let Some(route) = &ctx.route
            && let Some(addr) = peer.address().as_inet()
            && let Some(target) = route.targets.iter().find(|t| t.addr == *addr)
        {
            target.defer();
        }
        error.set_retry(false);
        error
    }

    async fn upstream_request_filter(
        &self,
        _: &mut Session,
        req: &mut RequestHeader,
        ctx: &mut Context,
    ) -> Result<()> {
        if ctx
            .route
            .as_ref()
            .is_some_and(|r| r.rule.policy.minimal_headers)
        {
            let removed: Vec<_> = req
                .headers
                .keys()
                .filter(|h| {
                    !matches!(
                        h.as_str(),
                        "host"
                            | "connection"
                            | "upgrade"
                            | "sec-websocket-key"
                            | "sec-websocket-version"
                            | "sec-websocket-protocol"
                            | "origin"
                            | "accept-encoding"
                            | "content-length"
                            | "transfer-encoding"
                    )
                })
                .cloned()
                .collect();
            for key in removed {
                req.remove_header(&key);
            }
            if !req.headers.contains_key("upgrade") {
                req.insert_header("content-type", HeaderValue::from_static("application/json"))?;
            }
        }
        for key in [
            "forwarded",
            "true-client-ip",
            "x-forwarded-port",
            "proxy-authorization",
            "proxy-connection",
        ] {
            req.remove_header(key);
        }
        if !ctx.trusted {
            req.remove_header("cf-connecting-ip");
        }
        if let Some(client) = ctx.client {
            let ip = HeaderValue::try_from(client.to_string()).expect("IP address is ASCII");
            req.insert_header("x-real-ip", ip.clone())?;
            req.insert_header("x-forwarded-for", ip)?;
        }
        if let Some(host) = req.headers.get("host").cloned() {
            req.insert_header("x-forwarded-host", host)?;
        } else {
            req.remove_header("x-forwarded-host");
        }
        req.insert_header(
            "x-forwarded-proto",
            HeaderValue::from_static(if ctx.https { "https" } else { "http" }),
        )?;
        Ok(())
    }

    async fn upstream_response_filter(
        &self,
        _: &mut Session,
        resp: &mut ResponseHeader,
        ctx: &mut Context,
    ) -> Result<()> {
        ctx.upstream_status = resp.status.as_u16();
        Ok(())
    }

    async fn response_filter(
        &self,
        s: &mut Session,
        resp: &mut ResponseHeader,
        ctx: &mut Context,
    ) -> Result<()> {
        let sse = resp.status == 200
            && s.req_header().method != Method::HEAD
            && resp
                .headers
                .get("content-type")
                .and_then(|v| v.as_bytes().split(|&b| b == b';').next())
                .is_some_and(|v| v.trim_ascii().eq_ignore_ascii_case(b"text/event-stream"));
        // Pingora coalesces fixed-length H1 writes. SSE must flush each event.
        if sse
            && s.req_header().version == http::Version::HTTP_11
            && resp.headers.contains_key("content-length")
        {
            resp.remove_header("content-length");
            resp.insert_header("transfer-encoding", "chunked")?;
        }
        decorate(ctx, resp)?;
        if let Some(fill) = &mut ctx.fill {
            fill.begin(resp)?;
        }
        if (sse || resp.status == 101)
            && !ctx.streaming
            && let Some(r) = &ctx.route
        {
            ctx.streaming = true;
            r.stats.streams.fetch_add(1, Relaxed);
        }
        Ok(())
    }
    fn response_body_filter(
        &self,
        _: &mut Session,
        body: &mut Option<Bytes>,
        end: bool,
        ctx: &mut Context,
    ) -> Result<Option<Duration>> {
        if let Some(fill) = &mut ctx.fill
            && let Some(cache) = ctx.route.as_ref().and_then(|r| r.cache.as_ref())
        {
            fill.write(cache, body.as_ref(), end)?;
        }
        Ok(None)
    }
    async fn fail_to_proxy(&self, s: &mut Session, e: &Error, ctx: &mut Context) -> FailToProxy {
        let mut code = match (e.etype(), e.esource()) {
            (HTTPStatus(code), _) => *code,
            (
                ErrorType::ConnectTimedout | ErrorType::ReadTimedout | ErrorType::WriteTimedout,
                ErrorSource::Upstream,
            ) => 504,
            (_, ErrorSource::Upstream) => 502,
            (
                ErrorType::ConnectionClosed | ErrorType::WriteError | ErrorType::ReadError,
                ErrorSource::Downstream,
            ) => 0,
            (_, ErrorSource::Downstream) => 400,
            _ => 500,
        };
        if code >= 500
            && s.response_written().is_none()
            && let Some(fill) = &ctx.fill
            && let Some(cache) = ctx.route.as_ref().and_then(|r| r.cache.as_ref())
            && cache.hit(s, &fill.key, true).await.unwrap_or(false)
        {
            code = 200;
        }
        if code != 0 && s.response_written().is_none() {
            if !s.is_http2() {
                s.set_keepalive(None);
            }
            let _ = reply(s, ctx, code, false).await;
        }
        FailToProxy {
            error_code: code,
            can_reuse_downstream: false,
        }
    }

    async fn logging(&self, s: &mut Session, _: Option<&Error>, ctx: &mut Context) {
        if let Some(r) = &ctx.route {
            let code = s.response_written().map_or(0, |h| h.status.as_u16());
            let abnormal = r
                .stats
                .record(code, ctx.upstream_status, ctx.configured_response);
            if let Some(entry) = &ctx.access {
                entry.finish(&r.rule.name, s, code, abnormal);
            }
        }
    }
}
