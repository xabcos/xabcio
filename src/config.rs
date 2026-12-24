use crate::{
    policy::{IpList, Policy},
    tls::Site,
};
use http::{HeaderMap, uri::Authority};
use ipnet::IpNet;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashSet},
    net::{IpAddr, SocketAddr},
};
use toml_edit::{ArrayOfTables, DocumentMut, Item, Table};

pub const MAX_CONFIG: usize = 256 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub gateway: Gateway,
    #[serde(default)]
    pub routes: Vec<Rule>,
    #[serde(default)]
    pub streams: Vec<crate::stream::Rule>,
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Gateway {
    pub listen: SocketAddr,
    pub admin: SocketAddr,
    #[serde(default)]
    pub threads: usize,
    pub https: Option<SocketAddr>,
    #[serde(default)]
    pub tls: Vec<Site>,
    #[serde(default)]
    pub trusted_proxies: Vec<IpNet>,
    #[serde(default)]
    pub files: BTreeMap<String, String>,
    pub acme_root: Option<String>,
    #[serde(default)]
    pub access_log: crate::access::Mode,
    #[serde(default)]
    pub drop_unknown_hosts: bool,
}

#[derive(Deserialize, Serialize, Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
    pub name: String,
    pub host: String,
    pub path: String,
    #[serde(default)]
    pub targets: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    #[serde(default, skip_serializing_if = "Policy::empty")]
    pub policy: Policy,
    #[serde(default)]
    pub cors: Vec<String>,
    #[serde(default = "hour")]
    pub timeout_secs: u64,
    #[serde(default = "body_limit")]
    pub max_body_mib: u64,
}

pub(crate) fn hour() -> u64 {
    3600
}
fn body_limit() -> u64 {
    200
}

pub fn valid_host(host: &str) -> bool {
    host == "*"
        || (host.len() <= 253
            && host.split('.').all(|label| {
                (1..=63).contains(&label.len())
                    && !label.starts_with('-')
                    && !label.ends_with('-')
                    && label
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            }))
}

fn valid_origin(s: &str) -> bool {
    let Some(rest) = s
        .strip_prefix("https://")
        .or_else(|| s.strip_prefix("http://"))
    else {
        return false;
    };
    !rest.contains('@')
        && rest.parse::<Authority>().is_ok_and(|a| {
            !a.host().is_empty()
                && a.host() != "*"
                && (a.host().len() == rest.len() || a.port_u16().is_some_and(|p| p != 0))
        })
}

// Syntax only. A proposal awaiting owner review must not trigger DNS.
pub fn endpoint(raw: &str) -> Result<(Authority, u16), String> {
    let addr = raw
        .strip_prefix("https://")
        .or_else(|| raw.strip_prefix("http://"))
        .unwrap_or(raw);
    let invalid = || format!("上游地址「{raw}」无效，需要 主机:端口");
    let a = addr.parse::<Authority>().map_err(|_| invalid())?;
    let port = a.port_u16().filter(|p| *p != 0).ok_or_else(invalid)?;
    if a.host().trim_matches(['[', ']']).is_empty() || addr.contains(['@', '*']) {
        return Err(invalid());
    }
    Ok((a, port))
}

impl Config {
    pub fn parse(source: &str) -> Result<Self, String> {
        if source.len() > MAX_CONFIG {
            return Err("配置不能超过 256 KiB".into());
        }
        let conf: Config = toml_edit::de::from_str(source).map_err(|e| e.to_string())?;
        let g = &conf.gateway;
        if !g.admin.ip().is_loopback() {
            return Err("管理地址必须是回环地址，例如 127.0.0.1:9080".into());
        }
        if g.admin.port() == 0 || g.listen.port() == 0 || g.admin.port() == g.listen.port() {
            return Err("流量端口和管理端口必须非零且不同".into());
        }
        if g.threads > 256 {
            return Err("threads 取值为 0 到 256".into());
        }
        if g.https.is_some() == g.tls.is_empty()
            || g.https
                .is_some_and(|a| [0, g.listen.port(), g.admin.port()].contains(&a.port()))
        {
            return Err("https 监听地址和 [[gateway.tls]] 需同时配置，并使用独立端口".into());
        }
        crate::stream::validate(&conf.streams, g)?;
        let mut names = HashSet::new();
        let mut ids = HashSet::new();
        let mut matches = HashSet::new();
        for r in &conf.routes {
            let id = r.identifier();
            if !valid_id(&id) || !ids.insert(id) {
                return Err("路由 ID 不合法或已存在".into());
            }
            if r.name.trim().is_empty()
                || r.name.chars().any(char::is_control)
                || r.name.len() > 128
                || !names.insert(r.name.trim())
            {
                return Err(format!("路由名称为空、重复或过长「{}」", r.name));
            }
            if !valid_host(&r.host)
                || !r.path.starts_with('/')
                || r.path.contains(['?', '#', '\\'])
                || !r.path.bytes().all(|b| b.is_ascii_graphic())
            {
                return Err(format!(
                    "「{}」需要合法的域名或 *，路径应以 / 开始且不含查询参数",
                    r.name
                ));
            }
            for host in r.domains() {
                if !r.policy.acme
                    && g.tls
                        .iter()
                        .any(|site| site.admin && site.host.eq_ignore_ascii_case(host))
                {
                    return Err(format!("管理域名 {host} 仅支持 ACME 验证路由"));
                }
                if !valid_host(host)
                    || !matches.insert((
                        host.to_ascii_lowercase(),
                        &r.path,
                        r.policy.exact,
                        &r.policy.pattern,
                    ))
                {
                    return Err(format!("无效或重复的路由匹配条件 {host}{}", r.path));
                }
            }
            r.policy.validate(g, r)?;
            if r.targets.len() > 64
                || r.targets.iter().collect::<HashSet<_>>().len() != r.targets.len()
            {
                return Err(format!("「{}」需要 1 至 64 个不重复的上游地址", r.name));
            }
            if !(1..=86400).contains(&r.timeout_secs) || !(1..=65536).contains(&r.max_body_mib) {
                return Err(format!(
                    "「{}」超时应为 1–86400 秒，请求体上限应为 1–65536 MiB",
                    r.name
                ));
            }
            if r.cors
                .iter()
                .any(|s| !(valid_origin(s) || (s == "*" && r.cors.len() == 1)))
            {
                return Err(format!(
                    "「{}」跨域来源应填写完整源，例如 https://admin.example.com，或单独使用 *",
                    r.name
                ));
            }
        }
        Ok(conf)
    }
}

impl Gateway {
    // New gateway fields remain restart-only unless explicitly allowed here.
    pub fn can_reload(&self, next: &Self) -> bool {
        self == next
            || *self
                == Self {
                    access_log: self.access_log,
                    ..next.clone()
                }
    }

    pub fn forwarded_client(&self, remote: IpAddr, headers: &HeaderMap) -> Option<IpAddr> {
        if !self.trusted_proxies.iter().any(|net| net.contains(&remote)) {
            return None;
        }
        let client = headers
            .get("cf-connecting-ip")?
            .to_str()
            .ok()?
            .parse::<IpAddr>()
            .ok()?;
        Some(client.to_canonical())
    }

    pub fn workers(&self) -> usize {
        if self.threads == 0 {
            std::thread::available_parallelism().map_or(1, usize::from)
        } else {
            self.threads
        }
    }
}
pub fn valid_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
}
impl Rule {
    // Legacy files need no migration. Pin the ID on the first structured edit.
    pub fn identifier(&self) -> String {
        if !self.id.is_empty() {
            return self.id.clone();
        }
        let key = serde_json::to_vec(&(
            &self.host.to_ascii_lowercase(),
            &self.path,
            self.policy.exact,
            &self.policy.pattern,
        ))
        .unwrap();
        format!("r_{}", hex::encode(&openssl::sha::sha256(&key)[..12]))
    }
    pub fn domains(&self) -> impl Iterator<Item = &str> {
        std::iter::once(self.host.as_str()).chain(self.aliases.iter().map(String::as_str))
    }
    // The regular expression, if any, can only narrow this path match.
    pub fn matches_path(&self, path: &str) -> bool {
        if self.policy.exact {
            return path == self.path;
        }
        path.strip_prefix(&self.path).is_some_and(|rest| {
            self.path.ends_with('/') || rest.is_empty() || rest.starts_with('/')
        })
    }
}

// Both lists are required: clearing either list is an explicit decision.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IpAccess {
    allow_clients: IpList,
    deny: IpList,
    #[serde(default)]
    sync_site: bool,
}

impl IpAccess {
    // An omitted access edit is distinct from null. Standalone edits with
    // only an index are deletions, so never silently drop a malformed edit.
    pub fn present<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Self>, D::Error> {
        Self::deserialize(d).map(Some)
    }

    fn apply(self, entries: &mut ArrayOfTables, index: usize) -> Result<(), String> {
        let acme = |r: &Table| {
            r.get("policy")
                .and_then(|p| p.get("acme"))
                .and_then(Item::as_bool)
                == Some(true)
        };
        let selected = entries.get(index).ok_or("路由不存在")?;
        if self.sync_site && acme(selected) {
            return Err("ACME 验证规则只能单独修改".into());
        }
        let host = selected
            .get("host")
            .and_then(Item::as_str)
            .ok_or("路由不存在")?
            .to_owned();
        let fields = [("allow_clients", self.allow_clients), ("deny", self.deny)];
        // Bound expansion before copying a large list across many paths.
        let fields = fields.map(|(key, ips)| (key, ips.array(), ips));
        let size: usize = fields
            .iter()
            .filter(|(_, a, _)| !a.is_empty())
            .map(|(_, a, _)| a.to_string().len())
            .sum();
        let mut remaining = MAX_CONFIG;
        for (i, row) in entries.iter_mut().enumerate() {
            if i != index
                && !(self.sync_site
                    && !acme(row)
                    && row
                        .get("host")
                        .and_then(Item::as_str)
                        .is_some_and(|h| h.eq_ignore_ascii_case(&host)))
            {
                continue;
            }
            remaining = remaining.checked_sub(size).ok_or("配置不能超过 256 KiB")?;
            if !row.contains_key("policy") && size == 0 {
                continue;
            }
            let policy = row
                .entry("policy")
                .or_insert_with(|| {
                    let mut table = Table::new();
                    table.set_dotted(true);
                    Item::Table(table)
                })
                .as_table_like_mut()
                .ok_or("路由策略无效")?;
            for (key, values, ips) in &fields {
                if values.is_empty() {
                    policy.remove(key);
                } else if let Some(old) = policy.get_mut(key).and_then(Item::as_array_mut) {
                    if !ips.matches(old) {
                        let decor = old.decor().clone();
                        *old = values.clone();
                        *old.decor_mut() = decor;
                    }
                } else {
                    policy.insert(key, toml_edit::value(values.clone()));
                }
            }
            if policy.is_empty() {
                row.remove("policy");
            }
        }
        Ok(())
    }
}

// Patch only the selected fields. Preserve surrounding comments and handwritten settings.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Edit {
    pub index: Option<usize>,
    pub rule: Option<Rule>,
    #[serde(default, deserialize_with = "IpAccess::present")]
    pub ip_access: Option<IpAccess>,
}

impl Edit {
    pub fn apply(self, source: &str) -> Result<String, String> {
        let mut doc = source.parse::<DocumentMut>().map_err(|e| e.to_string())?;
        let entries = doc
            .entry("routes")
            .or_insert(Item::ArrayOfTables(ArrayOfTables::new()))
            .as_array_of_tables_mut()
            .ok_or("请在 TOML 中使用 [[routes]] 定义路由")?;
        if self.index.is_some_and(|i| i >= entries.len()) {
            return Err("路由不存在".into());
        }
        let index = self.index.unwrap_or(entries.len());
        if let Some(rule) = self.rule {
            let mut table = Table::new();
            let row = match self.index {
                Some(i) => entries.get_mut(i).unwrap(),
                None => &mut table,
            };
            if !rule.policy.empty() {
                return Err("高级策略请通过完整 TOML 修改".into());
            }
            if rule.aliases.is_empty() {
                row.remove("aliases");
            }
            write_fields(row, &rule, |key| match key {
                "cors" => rule.cors.is_empty(),
                "timeout_secs" => rule.timeout_secs == hour(),
                "max_body_mib" => rule.max_body_mib == body_limit(),
                _ => false,
            })?;
            if self.index.is_none() {
                entries.push(table);
            }
        } else if self.ip_access.is_none() {
            entries.remove(self.index.ok_or("缺少路由索引")?);
            if entries.is_empty() {
                doc.remove("routes");
            }
            return Ok(doc.to_string());
        }
        if let Some(access) = self.ip_access {
            access.apply(entries, index)?;
        }
        Ok(doc.to_string())
    }
}

// A TCP name identifies a rule within one revision. Renames are explicit,
// and an omitted request body must never be interpreted as a deletion.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StreamEdit {
    name: Option<String>,
    rule: Option<crate::stream::Rule>,
    #[serde(default)]
    delete: bool,
}

impl StreamEdit {
    pub fn apply(self, source: &str) -> Result<String, String> {
        if self.delete == self.rule.is_some() || (self.delete && self.name.is_none()) {
            return Err("请指定一项 TCP 规则操作".into());
        }
        let mut doc = source.parse::<DocumentMut>().map_err(|e| e.to_string())?;
        let entries = doc
            .entry("streams")
            .or_insert(Item::ArrayOfTables(ArrayOfTables::new()))
            .as_array_of_tables_mut()
            .ok_or("请在 TOML 中使用 [[streams]] 定义 TCP 规则")?;
        let index = self
            .name
            .as_deref()
            .map(|name| {
                entries
                    .iter()
                    .position(|r| r.get("name").and_then(Item::as_str) == Some(name))
                    .ok_or("TCP 规则不存在")
            })
            .transpose()?;
        if let Some(rule) = self.rule {
            let mut table = Table::new();
            let row = match index {
                Some(i) => entries.get_mut(i).unwrap(),
                None => &mut table,
            };
            if rule.sni.is_none() {
                row.remove("sni");
            }
            // Older clients omit deny. Only an explicit [] removes it.
            if rule.deny.as_ref().is_some_and(IpList::is_empty) {
                row.remove("deny");
            }
            write_fields(row, &rule, |key| match key {
                "balance" => rule.balance.round_robin(),
                "allow_clients" => rule.allow_clients.is_empty(),
                "deny" => rule.deny.as_ref().is_none_or(IpList::is_empty),
                "connect_secs" => rule.connect_secs == crate::stream::connect_timeout(),
                "timeout_secs" => rule.timeout_secs == hour(),
                "max_connections" => rule.max_connections == 0,
                _ => false,
            })?;
            if index.is_none() {
                entries.push(table);
            }
        } else if let Some(i) = index {
            entries.remove(i);
            if entries.is_empty() {
                doc.remove("streams");
            }
        }
        Ok(doc.to_string())
    }
}

fn write_fields(
    row: &mut Table,
    rule: &impl Serialize,
    default: impl Fn(&str) -> bool,
) -> Result<(), String> {
    let fields = toml_edit::ser::to_document(rule).map_err(|e| e.to_string())?;
    for (key, item) in fields.iter() {
        if let Some(old) = row.get_mut(key).and_then(Item::as_value_mut) {
            if let Some(v) = item.as_value() {
                let decor = old.decor().clone();
                *old = v.clone();
                *old.decor_mut() = decor;
            }
        } else if !default(key) {
            row.insert(key, item.clone());
        }
    }
    Ok(())
}
