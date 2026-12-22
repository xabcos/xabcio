use crate::{config::Gateway, router::Live};
use async_trait::async_trait;
use pingora::{
    listeners::{TlsAccept, tls::TlsSettings},
    tls::{
        pkey::{PKey, Private},
        ssl::{
            NameType, SniError, SslAlert, SslOptions, SslRef, SslSessionCacheMode, SslVerifyMode,
        },
        x509::{X509, store::X509StoreBuilder},
    },
};
use serde::{Deserialize, Serialize};
use std::{any::Any, collections::HashMap, fs, path::Path, sync::Arc};

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Site {
    pub host: String,
    pub cert: String,
    pub key: String,
    pub client_ca: Option<String>,
    #[serde(default)]
    pub admin: bool,
    #[serde(default)]
    pub https_only: bool,
}

pub struct Identity {
    pub sni: String,
    pub verified: bool,
}

pub struct Certificate {
    chain: Vec<X509>,
    key: PKey<Private>,
    authorities: Vec<X509>,
    pub admin: bool,
    pub https_only: bool,
}

impl Certificate {
    pub fn expires_at(&self) -> i64 {
        let epoch = openssl::asn1::Asn1Time::from_unix(0).unwrap();
        epoch
            .diff(self.chain[0].not_after())
            .map_or(0, |d| i64::from(d.days) * 86400 + i64::from(d.secs))
    }
    pub fn mutual(&self) -> bool {
        !self.authorities.is_empty()
    }

    fn load(site: &Site, dir: &Path) -> Result<Self, Box<dyn std::error::Error>> {
        let chain = X509::stack_from_pem(&fs::read(dir.join(&site.cert))?)?;
        let leaf = chain.first().ok_or("证书链为空")?;
        let key = PKey::private_key_from_pem(&fs::read(dir.join(&site.key))?)?;
        if !leaf.public_key()?.public_eq(&key) {
            return Err("证书与私钥不匹配".into());
        }
        let mut authorities = Vec::new();
        if let Some(ca) = &site.client_ca {
            authorities = X509::stack_from_pem(&fs::read(dir.join(ca))?)?;
            if authorities.is_empty() || !site.https_only {
                return Err("mTLS 需要有效的客户端 CA 和 https_only = true".into());
            }
        }
        Ok(Self {
            chain,
            key,
            authorities,
            admin: site.admin,
            https_only: site.https_only,
        })
    }

    fn install(&self, ssl: &mut SslRef) -> Result<(), pingora::tls::error::ErrorStack> {
        ssl.set_certificate(&self.chain[0])?;
        ssl.set_private_key(&self.key)?;
        for cert in &self.chain[1..] {
            ssl.add_chain_cert(cert.clone())?;
        }
        if self.mutual() {
            let mut store = X509StoreBuilder::new()?;
            for ca in &self.authorities {
                store.add_cert(ca.clone())?;
            }
            ssl.set_verify_cert_store(store.build())?;
            ssl.set_verify(SslVerifyMode::PEER | SslVerifyMode::FAIL_IF_NO_PEER_CERT);
        }
        Ok(())
    }
}

pub fn load(g: &Gateway, dir: &Path) -> Result<HashMap<String, Certificate>, String> {
    let mut out = HashMap::new();
    for site in &g.tls {
        let name = site.host.to_ascii_lowercase();
        if !crate::config::valid_host(&name) || name == "*" || out.contains_key(&name) {
            return Err(format!("HTTPS 域名不合法或重复 {name}"));
        }
        let cert =
            Certificate::load(site, dir).map_err(|e| format!("无法加载 {name} 的 TLS 配置 {e}"))?;
        out.insert(name, cert);
    }
    Ok(out)
}

struct Handshake;
#[async_trait]
impl TlsAccept for Handshake {
    async fn handshake_complete_callback(
        &self,
        ssl: &SslRef,
    ) -> Option<Arc<dyn Any + Send + Sync>> {
        Some(Arc::new(Identity {
            sni: ssl.servername(NameType::HOST_NAME)?.to_ascii_lowercase(),
            verified: ssl.peer_certificate().is_some()
                && ssl.verify_result() == pingora::tls::x509::X509VerifyResult::OK,
        }))
    }
}

pub fn listener(live: Live) -> Result<TlsSettings, String> {
    let mut settings =
        TlsSettings::with_callbacks(Box::new(Handshake)).map_err(|e| e.to_string())?;
    settings.enable_h2();
    // Do not share resumption state between public and client-authenticated origins.
    if live.load().certificates.values().any(Certificate::mutual) {
        settings.set_options(SslOptions::NO_TICKET);
        settings.set_session_cache_mode(SslSessionCacheMode::OFF);
        settings.set_num_tickets(0).map_err(|e| e.to_string())?;
    }
    settings.set_servername_callback(move |ssl, alert| {
        let snap = live.load();
        let cert = ssl
            .servername(NameType::HOST_NAME)
            .and_then(|n| snap.certificates.get(&n.to_ascii_lowercase()));
        let Some(cert) = cert else {
            *alert = SslAlert::UNRECOGNIZED_NAME;
            return Err(SniError::ALERT_FATAL);
        };
        cert.install(ssl).map_err(|_| SniError::ALERT_FATAL)
    });
    Ok(settings)
}
