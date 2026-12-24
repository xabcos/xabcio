//! A single ordered command stream per authenticated node. Framing is shared
//! with the local Unix socket, never exposed as an Internet-facing protocol.
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{io, net::IpAddr, path::Path, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::UnixStream,
    time::timeout,
};

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
const MAX: usize = 4 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
pub struct Call {
    pub method: String,
    pub path: String,
    pub query: String,
    pub auth: String,
    // SHA-256 of the browser's opaque cookie. Older nodes send only a bearer.
    #[serde(default)]
    pub session: Option<String>,
    pub client: IpAddr,
    pub body: Value,
}
pub fn digest(s: &str) -> String {
    hex::encode(openssl::sha::sha256(s.as_bytes()))
}
#[derive(Serialize, Deserialize, Debug)]
pub struct Answer {
    pub code: u16,
    pub data: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub renewal: Option<u64>,
}
impl Answer {
    pub fn ok(data: Value) -> Self {
        Self {
            code: 200,
            data,
            grant: None,
            renewal: None,
        }
    }
    pub fn error(code: u16, why: &str) -> Self {
        Self {
            code,
            data: json!({"error":why}),
            grant: None,
            renewal: None,
        }
    }
}
#[derive(Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Command {
    Poll {
        revision: String,
    },
    Validate {
        revision: String,
        source: String,
    },
    Publish {
        revision: String,
        source: String,
    },
    Reload {
        revision: String,
        // Control commits the audit event with the node's report. Never send the actor.
        #[serde(skip)]
        actor: String,
    },
}
pub async fn recv<T: DeserializeOwned>(s: &mut (impl AsyncRead + Unpin)) -> Result<T> {
    let n = s.read_u32().await? as usize;
    if n == 0 || n > MAX {
        return Err(io::Error::other("invalid frame length").into());
    }
    let mut buf = vec![0; n];
    s.read_exact(&mut buf).await?;
    Ok(serde_json::from_slice(&buf)?)
}
pub async fn send(s: &mut (impl AsyncWrite + Unpin), msg: &impl Serialize) -> Result<()> {
    let buf = serde_json::to_vec(msg)?;
    if buf.len() > MAX {
        return Err("message too large".into());
    }
    s.write_u32(buf.len() as u32).await?;
    s.write_all(&buf).await?;
    s.flush().await?;
    Ok(())
}
pub async fn invoke(path: &Path, call: &Call) -> Result<Answer> {
    timeout(Duration::from_secs(26), async {
        let mut stream = UnixStream::connect(path).await?;
        send(&mut stream, call).await?;
        recv(&mut stream).await
    })
    .await?
}
pub fn read<T: DeserializeOwned>(path: &Path) -> Result<T> {
    let s = std::fs::read_to_string(path)?;
    // Avoid echoing a source line that might contain deployment secrets.
    toml_edit::de::from_str(&s).map_err(|e| format!("{}: {}", path.display(), e.message()).into())
}
pub fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
