// Optional per-route behaviour. Expressions and response headers are compiled on publication.
use crate::{
    config::{Gateway, Rule},
    upstream::Balance,
};
use http::{HeaderMap, HeaderName, HeaderValue, Uri};
use ipnet::IpNet;
use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, net::IpAddr};

pub const INVALID_IP: &str = "请输入有效的 IP 地址或 CIDR";

// Parse once on publication. Both protocols compare canonical peer addresses.
#[derive(Default, Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(try_from = "Vec<String>")]
pub struct IpList(Vec<IpNet>);

impl TryFrom<Vec<String>> for IpList {
    type Error = &'static str;

    fn try_from(values: Vec<String>) -> Result<Self, Self::Error> {
        values
            .iter()
            .map(|s| network(s).ok_or(INVALID_IP))
            .collect::<Result<_, _>>()
            .map(Self)
    }
}

fn network(s: &str) -> Option<IpNet> {
    // Existing CIDRs keep their address family. Do not silently widen an
    // IPv6 allowlist to IPv4 when loading an older configuration.
    let s = s.trim();
    s.parse::<IpNet>().map(|net| net.trunc()).ok().or_else(|| {
        s.parse::<IpAddr>()
            .ok()
            .map(|ip| IpNet::from(ip.to_canonical()))
    })
}

impl IpList {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn contains(&self, ip: IpAddr) -> bool {
        self.0.iter().any(|net| net.contains(&ip))
    }

    pub fn allows(&self, client: IpAddr) -> bool {
        self.is_empty() || self.contains(client)
    }

    pub fn array(&self) -> toml_edit::Array {
        self.0.iter().map(ToString::to_string).collect()
    }

    pub fn matches(&self, values: &toml_edit::Array) -> bool {
        self.0
            .iter()
            .copied()
            .map(Some)
            .eq(values.iter().map(|v| v.as_str().and_then(network)))
    }
}

#[derive(Default, Deserialize, Serialize, Clone, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct Policy {
    pub exact: bool,
    pub pattern: Option<String>,
    pub max_body_kib: Option<u64>,
    pub connect_secs: Option<u64>,
    #[serde(skip_serializing_if = "Balance::round_robin")]
    pub balance: Balance,
    pub file: Option<String>,
    pub acme: bool,
    pub redirect: Option<String>,
    pub status: Option<u16>,
    pub allow_clients: IpList,
    pub deny: IpList,
    pub trusted_only: bool,
    pub allow_ua: Option<String>,
    pub deny_ua: Option<String>,
    pub minimal_headers: bool,
    pub cors_methods: Option<String>,
    pub cors_headers: Option<String>,
    pub cors_age: Option<u32>,
    pub response_headers: BTreeMap<String, String>,
    pub public_cache: bool,
}

impl Policy {
    pub fn restricts_ip(&self) -> bool {
        self.trusted_only || !self.allow_clients.is_empty() || !self.deny.is_empty()
    }

    pub fn empty(&self) -> bool {
        *self == Self::default()
    }
    pub fn validate(&self, g: &Gateway, r: &Rule) -> Result<(), String> {
        let modes = [
            !r.targets.is_empty(),
            self.file.is_some(),
            self.acme,
            self.redirect.is_some(),
            self.status.is_some(),
        ];
        if modes.iter().filter(|b| **b).count() != 1 {
            return Err(format!(
                "「{}」应设置上游地址，或选择一种本地响应方式",
                r.name
            ));
        }
        if self
            .file
            .as_ref()
            .is_some_and(|f| !g.files.contains_key(f) || !self.exact)
        {
            return Err("本地文件须引用 gateway.files 中的名称，并使用 exact 匹配".into());
        }
        if self.acme && (g.acme_root.is_none() || r.path != "/.well-known/acme-challenge/") {
            return Err("请配置 gateway.acme_root 和标准的 ACME 路径".into());
        }
        if self.redirect.as_ref().is_some_and(|s| {
            !s.parse::<Uri>().is_ok_and(|u| {
                matches!(u.scheme_str(), Some("http" | "https"))
                    && u.host().is_some()
                    && !u.authority().unwrap().as_str().contains('@')
            })
        }) {
            return Err("跳转地址必须为完整的 HTTP 或 HTTPS URL".into());
        }
        if self
            .max_body_kib
            .is_some_and(|v| !(1..=67108864).contains(&v))
            || self.connect_secs.is_some_and(|v| !(1..=300).contains(&v))
            || self.status.is_some_and(|s| !(200..=599).contains(&s))
            || self.exact && self.pattern.is_some()
            || self.trusted_only && g.trusted_proxies.is_empty()
            || (self.public_cache || !self.balance.round_robin()) && r.targets.is_empty()
        {
            return Err(format!("「{}」路由策略组合或范围无效", r.name));
        }
        for raw in [self.cors_headers.as_ref(), self.cors_methods.as_ref()]
            .into_iter()
            .flatten()
        {
            HeaderValue::from_str(raw).map_err(|_| "无效的 CORS 配置")?;
        }
        Ok(())
    }
    pub fn permits(&self, remote: IpAddr, client: IpAddr, trusted: bool) -> bool {
        (!self.trusted_only || trusted)
            && !self.deny.contains(client)
            && (remote == client || !self.deny.contains(remote))
            && self.allow_clients.allows(client)
    }
}

pub struct Compiled {
    pattern: Option<Regex>,
    allow_ua: Option<Regex>,
    deny_ua: Option<Regex>,
    pub headers: Vec<(HeaderName, HeaderValue)>,
    pub max_body: u64,
}

impl Compiled {
    pub fn new(rule: &Rule) -> Result<Self, String> {
        let p = &rule.policy;
        let re = |s: &Option<String>, insensitive| {
            s.as_ref()
                .map(|s| {
                    RegexBuilder::new(s)
                        .case_insensitive(insensitive)
                        .size_limit(512 * 1024)
                        .build()
                        .map_err(|e| e.to_string())
                })
                .transpose()
        };
        let mut headers = Vec::new();
        for (name, value) in &p.response_headers {
            let key = HeaderName::from_bytes(name.as_bytes())
                .map_err(|_| format!("响应头名称无效 {name}"))?;
            if matches!(
                key.as_str(),
                "content-length"
                    | "connection"
                    | "transfer-encoding"
                    | "upgrade"
                    | "trailer"
                    | "content-encoding"
                    | "keep-alive"
            ) {
                return Err(format!("不可改写传输头 {name}"));
            }
            headers.push((
                key,
                HeaderValue::from_str(value).map_err(|_| format!("响应头值无效 {name}"))?,
            ));
        }
        Ok(Self {
            pattern: re(&p.pattern, false)?,
            allow_ua: re(&p.allow_ua, true)?,
            deny_ua: re(&p.deny_ua, true)?,
            headers,
            max_body: p.max_body_kib.map_or(rule.max_body_mib << 20, |n| n << 10),
        })
    }
    pub fn matches(&self, rule: &Rule, path: &str) -> bool {
        rule.matches_path(path) && self.pattern.as_ref().is_none_or(|re| re.is_match(path))
    }
    pub fn blocks(&self, headers: &HeaderMap) -> bool {
        let Some(deny) = &self.deny_ua else {
            return false;
        };
        let ua = headers
            .get(http::header::USER_AGENT)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        deny.is_match(ua) && !self.allow_ua.as_ref().is_some_and(|r| r.is_match(ua))
    }
}
