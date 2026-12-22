// An opt-in cache for public pages. Credentials, personalized responses, SSE and
// nontrivial Vary rules never enter it. Entries belong to a route's lifetime.
use bytes::Bytes;
use http::Method;
use lru::LruCache;
use pingora::{
    Result,
    http::{RequestHeader, ResponseHeader},
    proxy::Session,
};
use std::{
    num::NonZeroUsize,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const MAX_OBJECT: usize = 1024 * 1024;
const SLOTS: usize = 128;

#[derive(Hash, PartialEq, Eq, Clone)]
pub struct Key(bool, String, String, String);

pub struct Public(Mutex<LruCache<Key, Arc<Entry>>>);
struct Entry {
    stored: Instant,
    ttl: Duration,
    header: ResponseHeader,
    body: Bytes,
}
pub struct Fill {
    pub key: Key,
    record: Option<(ResponseHeader, Duration, Vec<u8>)>,
}

pub fn key(req: &RequestHeader, host: &str, secure: bool) -> Option<Key> {
    if req.method != Method::GET
        || req.uri.path().len() > 4096
        || req.uri.query().is_some()
        || [
            "cookie",
            "authorization",
            "x-api-key",
            "x-goog-api-key",
            "proxy-authorization",
            "range",
            "upgrade",
            "if-none-match",
            "if-modified-since",
            "if-match",
            "if-unmodified-since",
            "origin",
            "cache-control",
            "pragma",
            "content-length",
            "transfer-encoding",
        ]
        .iter()
        .any(|key| req.headers.contains_key(*key))
    {
        return None;
    }
    let encoding = req
        .headers
        .get("accept-encoding")
        .map_or(Some(""), |v| v.to_str().ok())?;
    if encoding.len() > 128 {
        return None;
    }
    Some(Key(
        secure,
        host.to_ascii_lowercase(),
        req.uri.path().into(),
        encoding.into(),
    ))
}

impl Public {
    pub fn new() -> Self {
        Self(Mutex::new(LruCache::new(NonZeroUsize::new(SLOTS).unwrap())))
    }
    pub async fn hit(&self, s: &mut Session, key: &Key, stale: bool) -> Result<bool> {
        let found = self.0.lock().unwrap().get(key).cloned();
        let Some(entry) = found else { return Ok(false) };
        let age = entry.stored.elapsed();
        if age >= entry.ttl && (!stale || age >= entry.ttl + Duration::from_secs(300)) {
            return Ok(false);
        }
        let mut header = entry.header.clone();
        header.insert_header("age", age.as_secs().to_string())?;
        header.insert_header("x-cache-status", if stale { "STALE" } else { "HIT" })?;
        s.write_response_header(Box::new(header), false).await?;
        s.write_response_body(Some(entry.body.clone()), true)
            .await?;
        Ok(true)
    }
}
fn lifetime(resp: &ResponseHeader) -> Option<Duration> {
    let h = &resp.headers;
    if resp.status != 200
        || h.contains_key("set-cookie")
        || h.contains_key("content-range")
        || h.contains_key("age")
        || h.get_all("cache-control").iter().count() != 1
        || h.get_all("vary")
            .iter()
            .any(|v| !v.as_bytes().eq_ignore_ascii_case(b"accept-encoding"))
        || h.get("content-type")?
            .to_str()
            .ok()?
            .to_ascii_lowercase()
            .starts_with("text/event-stream")
    {
        return None;
    }
    let mut public = false;
    let mut ttl = None;
    for directive in h.get("cache-control")?.to_str().ok()?.split(',') {
        let d = directive.trim();
        if d.eq_ignore_ascii_case("public") {
            public = true;
        } else if let Some(value) = d.strip_prefix("max-age=") {
            if ttl.is_some() {
                return None;
            }
            ttl = Some(value.parse::<u64>().ok()?);
        } else if !d.starts_with("stale-while-revalidate=")
            && !d.starts_with("stale-if-error=")
            && d != "immutable"
        {
            return None;
        }
    }
    ttl.filter(|&n| public && n > 0)
        .map(|n| Duration::from_secs(n.min(3600)))
}
impl Fill {
    pub fn new(key: Key) -> Self {
        Self { key, record: None }
    }
    pub fn begin(&mut self, resp: &mut ResponseHeader) -> Result<()> {
        let length = resp
            .headers
            .get("content-length")
            .and_then(|v| v.to_str().ok()?.parse::<usize>().ok());
        if let Some(ttl) = lifetime(resp)
            && length.is_none_or(|l| l <= MAX_OBJECT)
        {
            let mut header = resp.clone();
            for name in [
                "connection",
                "keep-alive",
                "transfer-encoding",
                "trailer",
                "date",
                "proxy-authenticate",
                "upgrade",
            ] {
                header.remove_header(name);
            }
            self.record = Some((header, ttl, Vec::new()));
            resp.insert_header("x-cache-status", "MISS")?;
        } else {
            resp.insert_header("x-cache-status", "BYPASS")?;
        }
        Ok(())
    }
    pub fn write(&mut self, cache: &Public, part: Option<&Bytes>, end: bool) -> Result<()> {
        let Some((_, _, buffer)) = &mut self.record else {
            return Ok(());
        };
        if let Some(data) = part {
            if buffer.len() + data.len() > MAX_OBJECT {
                self.record = None;
                return Ok(());
            }
            buffer.extend_from_slice(data);
        }
        if end
            && let Some((mut header, ttl, bytes)) = self.record.take()
            && !bytes.is_empty()
        {
            let len = bytes.len().to_string();
            if header
                .headers
                .get("content-length")
                .is_some_and(|v| v != len.as_str())
            {
                return Ok(());
            }
            header.insert_header("content-length", len)?;
            let entry = Entry {
                header,
                stored: Instant::now(),
                ttl,
                body: bytes.into(),
            };
            cache
                .0
                .lock()
                .unwrap()
                .put(self.key.clone(), Arc::new(entry));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_public_responses() {
        let mut h = ResponseHeader::build(200, None).unwrap();
        h.insert_header("content-type", "text/html").unwrap();
        for cc in [
            "max-age=20",
            "private",
            "public, max-age=60, no-store",
            "public, max-age=20, private",
        ] {
            h.insert_header("cache-control", cc).unwrap();
            assert!(lifetime(&h).is_none());
        }
        h.insert_header(
            "cache-control",
            "public, max-age=60, stale-while-revalidate=300",
        )
        .unwrap();
        assert_eq!(lifetime(&h), Some(Duration::from_secs(60)));
        h.insert_header("set-cookie", "test=private").unwrap();
        assert!(lifetime(&h).is_none());
    }
}
