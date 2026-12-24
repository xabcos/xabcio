//! Trusted deployment metadata lives on Control. Routes contain concrete
//! endpoints so a catalog update can never redirect live traffic by itself.
use super::{
    ApiResult,
    auth::{Key, Upstreams, covers, valid_domain},
    denied,
};
use crate::{
    config::{Config, MAX_CONFIG, Rule, endpoint, valid_id},
    wire::Answer,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    io::ErrorKind,
};
use tokio::io::AsyncReadExt;

#[derive(Deserialize, Serialize, Default)]
#[serde(deny_unknown_fields)]
pub struct Catalog {
    #[serde(default)]
    services: BTreeMap<String, Service>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Service {
    domains: BTreeSet<String>,
    targets: Vec<String>,
}

impl Catalog {
    pub async fn load(node: &str, key: &Key) -> ApiResult<Self> {
        // Node IDs are checked when loading the certificate allowlist.
        let path = format!("services/{node}.toml");
        let unavailable = |reason: &str| {
            if key.owner() {
                Answer::error(503, &format!("{path} · {reason}"))
            } else {
                Answer::error(503, "服务清单不可用，请联系 Owner 检查节点清单")
            }
        };
        let file = match tokio::fs::File::open(&path).await {
            Ok(f) => f,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(unavailable(&e.to_string())),
        };
        let mut text = String::new();
        file.take(MAX_CONFIG as u64 + 1)
            .read_to_string(&mut text)
            .await
            .map_err(|e| unavailable(&e.to_string()))?;
        if text.len() > MAX_CONFIG {
            return Err(unavailable("文件不能超过 256 KiB"));
        }
        let mut catalog: Self = toml_edit::de::from_str(&text).map_err(|e| {
            let offset = e.span().map_or(0, |s| s.start);
            let line = text.bytes().take(offset).filter(|b| *b == b'\n').count() + 1;
            unavailable(&format!("请检查第 {line} 行附近的 TOML 和必填字段"))
        })?;
        for (name, service) in &mut catalog.services {
            if !valid_id(name) {
                return Err(unavailable(
                    "服务名限 1 至 64 个英文字母、数字、下划线或连字符",
                ));
            }
            if service.domains.is_empty() || !service.domains.iter().all(|d| valid_domain(d)) {
                return Err(unavailable(&format!("请检查 {name} 的 domains")));
            }
            if !(1..=64).contains(&service.targets.len())
                || service.targets.iter().any(|s| endpoint(s).is_err())
                || service.targets.iter().collect::<BTreeSet<_>>().len() != service.targets.len()
            {
                return Err(unavailable(&format!(
                    "{name} 需要 1 至 64 个不重复的完整上游地址"
                )));
            }
            service.domains = service
                .domains
                .iter()
                .map(|d| d.to_ascii_lowercase())
                .collect();
        }
        Ok(catalog.visible(key))
    }

    fn visible(mut self, key: &Key) -> Self {
        if !key.owner() {
            self.services.retain(|_, service| {
                let mut domains = BTreeSet::new();
                for allowed in &key.grant.domains {
                    for domain in &service.domains {
                        if covers(allowed, domain) {
                            domains.insert(domain.clone());
                        } else if covers(domain, allowed) {
                            domains.insert(allowed.clone());
                        }
                    }
                }
                service.domains = domains;
                !service.domains.is_empty()
            });
        }
        self
    }

    fn trusts(&self, rule: &Rule) -> bool {
        rule.domains().all(|host| {
            let host = host.to_ascii_lowercase();
            rule.targets.iter().all(|addr| {
                self.services
                    .values()
                    .any(|s| s.targets.contains(addr) && s.domains.iter().any(|d| covers(d, &host)))
            })
        })
    }
}

// A grant can change after a draft was saved. Check both sides, including
// aliases and deletions. Only new bindings need an upstream policy check.
pub(super) fn bindings<'a>(
    key: &Key,
    before: &Config,
    after: &'a Config,
) -> ApiResult<Vec<&'a Rule>> {
    if before.streams != after.streams || before.gateway != after.gateway {
        return Err(denied());
    }
    let mut previous: HashMap<_, _> = before.routes.iter().map(|r| (r.identifier(), r)).collect();
    let mut bindings = Vec::new();
    for rule in &after.routes {
        let old = previous.remove(&rule.identifier());
        if old == Some(rule) {
            continue;
        }
        key.check_rule(rule)?;
        if let Some(old) = old {
            key.check_rule(old)?;
            if old.targets == rule.targets
                && old.host == rule.host
                && old.aliases == rule.aliases
                && old.path == rule.path
            {
                continue;
            }
        }
        bindings.push(rule);
    }
    for deleted in previous.values() {
        key.check_rule(deleted)?;
    }
    Ok(bindings)
}

pub async fn needs_review(
    key: &Key,
    node: &str,
    before: &Config,
    after: &Config,
) -> ApiResult<bool> {
    if key.owner() {
        return Ok(false);
    }
    let bindings = bindings(key, before, after)?;
    if bindings.is_empty() {
        return Ok(false);
    }
    match key.upstreams() {
        Upstreams::Smart => {
            let catalog = Catalog::load(node, key).await?;
            let mut review = false;
            for rule in bindings {
                for raw in &rule.targets {
                    endpoint(raw).map_err(|e| Answer::error(422, &e))?;
                }
                review |= !catalog.trusts(rule);
            }
            Ok(review)
        }
        Upstreams::Exact
            if bindings
                .iter()
                .all(|r| r.targets.iter().all(|t| key.grant.targets.contains(t))) =>
        {
            Ok(false)
        }
        _ => Err(denied()),
    }
}
