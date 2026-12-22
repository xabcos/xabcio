// A closed set of named assets, plus the single ACME challenge directory. No directory listing.
use crate::proxy::{Context, decorate};
use bytes::Bytes;
use flate2::{Compression, write::GzEncoder};
use http::Method;
use pingora::{Error, ErrorType::HTTPStatus, Result, http::ResponseHeader, proxy::Session};
use std::{io::Write, path::PathBuf, sync::Arc, time::SystemTime};
use tokio::{fs, sync::Mutex};

struct Asset {
    stamp: SystemTime,
    raw: Bytes,
    gzip: Option<Bytes>,
}

pub struct File {
    path: PathBuf,
    cached: Mutex<Option<Arc<Asset>>>,
}

impl File {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            cached: Mutex::new(None),
        }
    }

    async fn read(&self) -> Result<Arc<Asset>> {
        let meta = fs::metadata(&self.path)
            .await
            .map_err(|_| Error::new(HTTPStatus(404)))?;
        if !meta.is_file() || meta.len() > 32 * 1024 * 1024 {
            return Err(Error::new(HTTPStatus(404)));
        }
        let stamp = meta.modified().map_err(|_| Error::new(HTTPStatus(500)))?;
        let mut cached = self.cached.lock().await;
        if let Some(a) = cached
            .as_ref()
            .filter(|a| a.stamp == stamp && a.raw.len() as u64 == meta.len())
        {
            return Ok(a.clone());
        }
        let raw = Bytes::from(
            fs::read(&self.path)
                .await
                .map_err(|_| Error::new(HTTPStatus(404)))?,
        );
        let gzip = if self.path.extension().is_some_and(|ext| ext == "html") {
            let body = raw.clone();
            tokio::task::spawn_blocking(move || {
                let mut writer = GzEncoder::new(Vec::new(), Compression::fast());
                writer.write_all(&body).ok()?;
                writer.finish().ok().map(Bytes::from)
            })
            .await
            .ok()
            .flatten()
        } else {
            None
        };
        let asset = Arc::new(Asset { stamp, raw, gzip });
        *cached = Some(asset.clone());
        Ok(asset)
    }
}

fn range(s: &str, len: usize) -> Option<std::ops::Range<usize>> {
    let (a, b) = s.strip_prefix("bytes=")?.split_once('-')?;
    if a.is_empty() {
        let n = b.parse::<usize>().ok()?;
        return (n > 0 && len > 0).then_some(len.saturating_sub(n)..len);
    }
    let start = a.parse::<usize>().ok()?;
    let end = if b.is_empty() {
        len
    } else {
        b.parse::<usize>().ok()?.saturating_add(1).min(len)
    };
    (start < end).then_some(start..end)
}

pub async fn serve(s: &mut Session, ctx: &Context, file: &File, challenge: bool) -> Result<()> {
    let req = s.req_header();
    if !matches!(req.method, Method::GET | Method::HEAD) {
        return Err(Error::new(HTTPStatus(405)));
    }
    let mut resp = ResponseHeader::build(200, Some(8))?;
    let body = if challenge {
        let token = req
            .uri
            .path()
            .strip_prefix("/.well-known/acme-challenge/")
            .unwrap_or("");
        if token.is_empty()
            || !token
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
        {
            return Err(Error::new(HTTPStatus(404)));
        }
        let path = file.path.join(token);
        if !fs::symlink_metadata(&path)
            .await
            .is_ok_and(|m| m.is_file() && m.len() <= 8192)
        {
            return Err(Error::new(HTTPStatus(404)));
        }
        resp.insert_header("content-type", "text/plain")?;
        Bytes::from(
            fs::read(&path)
                .await
                .map_err(|_| Error::new(HTTPStatus(404)))?,
        )
    } else {
        let asset = file.read().await?;
        let mime = match file.path.extension().and_then(|v| v.to_str()) {
            Some("html") => "text/html; charset=utf-8",
            Some("mp3") => "audio/mpeg",
            Some("css") => "text/css",
            Some("js") => "text/javascript",
            Some("svg") => "image/svg+xml",
            _ => "application/octet-stream",
        };
        resp.insert_header("content-type", mime)?;
        resp.insert_header("accept-ranges", "bytes")?;
        if asset.gzip.is_some() {
            resp.append_header("vary", "Accept-Encoding")?;
        }
        if let Some(spec) = req.headers.get("range").and_then(|v| v.to_str().ok()) {
            let len = asset.raw.len();
            if let Some(part) = range(spec, len) {
                resp.set_status(206)?;
                resp.insert_header(
                    "content-range",
                    format!("bytes {}-{}/{len}", part.start, part.end - 1),
                )?;
                asset.raw.slice(part)
            } else {
                resp.set_status(416)?;
                resp.insert_header("content-range", format!("bytes */{len}"))?;
                Bytes::new()
            }
        } else if let Some(gz) = &asset.gzip
            && req
                .headers
                .get("accept-encoding")
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.split(',').any(|k| k.trim().eq_ignore_ascii_case("gzip")))
        {
            resp.insert_header("content-encoding", "gzip")?;
            gz.clone()
        } else {
            asset.raw.clone()
        }
    };
    resp.insert_header("content-length", body.len().to_string())?;
    decorate(ctx, &mut resp)?;
    let empty = body.is_empty() || req.method == Method::HEAD;
    s.write_response_header(Box::new(resp), empty).await?;
    if !empty {
        s.write_response_body(Some(body), true).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::range;
    #[test]
    fn audio_ranges() {
        assert_eq!(range("bytes=0-3", 9), Some(0..4));
        assert_eq!(range("bytes=-4", 9), Some(5..9));
        assert_eq!(range("bytes=4-", 9), Some(4..9));
        assert_eq!(range("bytes=9-", 9), None);
        assert_eq!(range("bytes=7-1", 9), None);
    }
}
