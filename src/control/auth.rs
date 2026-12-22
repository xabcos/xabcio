use super::{
    ApiResult, Hub, bad, denied, internal,
    store::{self, KEYS},
};
use crate::{
    config::{endpoint, valid_host},
    wire::{Answer, Call, digest, now},
};
use ipnet::IpNet;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord, Clone, Copy, Default)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    #[default]
    Viewer,
    Editor,
    Operator,
    Owner,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Upstreams {
    Existing,
    Exact,
    Smart,
}

pub fn valid_domain(d: &str) -> bool {
    let host = d.strip_prefix("*.").unwrap_or(d);
    d == "*" || host != "*" && valid_host(host)
}

// Both arguments are lowercase. A wildcard excludes its apex.
pub fn covers(scope: &str, host: &str) -> bool {
    scope == "*"
        || scope == host
        || scope.strip_prefix("*.").is_some_and(|suffix| {
            host.strip_suffix(suffix)
                .is_some_and(|prefix| prefix.len() > 1 && prefix.ends_with('.'))
        })
}

#[derive(Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct Grant {
    pub name: String,
    pub role: Role,
    pub nodes: Vec<String>,
    pub domains: Vec<String>,
    #[serde(default)]
    pub targets: Vec<String>,
    #[serde(default)]
    pub ips: Vec<IpNet>,
    pub expires_at: Option<u64>,
}
#[derive(Serialize, Deserialize)]
pub struct Key {
    pub id: String,
    digest: String,
    pub grant: Grant,
    // Keep legacy grants readable and never widen an old key by default.
    #[serde(default)]
    smart: bool,
    created_at: u64,
    revoked_at: Option<u64>,
}
fn constant_eq(a: &str, b: &str) -> bool {
    a.len() == b.len() && openssl::memcmp::eq(a.as_bytes(), b.as_bytes())
}
impl Key {
    pub fn upstreams(&self) -> Upstreams {
        if self.smart {
            Upstreams::Smart
        } else if self.grant.targets.is_empty() {
            Upstreams::Existing
        } else {
            Upstreams::Exact
        }
    }
    pub fn can_discover(&self) -> bool {
        self.owner() || self.smart && self.grant.role >= Role::Editor
    }
    pub fn owner(&self) -> bool {
        self.grant.role == Role::Owner
    }
    pub fn node(&self, id: &str) -> bool {
        self.owner() || self.grant.nodes.iter().any(|n| n == id)
    }
    pub fn domain(&self, host: &str) -> bool {
        if self.owner() {
            return true;
        }
        if host == "*" {
            return false;
        }
        let h = host.to_ascii_lowercase();
        self.grant.domains.iter().any(|d| covers(d, &h))
    }
    pub fn public(&self) -> Value {
        let mut info = json!(self.grant);
        if !self.owner() {
            info["upstream_policy"] = json!(self.upstreams());
        }
        info["id"] = json!(self.id);
        info["created_at"] = json!(self.created_at);
        info["revoked_at"] = json!(self.revoked_at);
        info
    }
    pub fn me(&self) -> Value {
        let mut v = self.public();
        let mut permissions = vec![
            "nodes.read",
            "routes.read",
            "metrics.read",
            "certificates.read",
            "deployments.read",
        ];
        if self.grant.role >= Role::Editor {
            permissions.push("changes.create")
        }
        if self.can_discover() {
            permissions.push("services.read");
        }
        if self.grant.role >= Role::Operator {
            permissions.extend(["changes.apply", "deployments.rollback"])
        }
        if self.owner() {
            permissions.extend(["config.write", "keys.manage", "events.read"])
        }
        v["permissions"] = json!(permissions);
        v["mode"] = json!("control");
        v
    }
}
impl Hub {
    pub fn authenticate(&self, c: &Call) -> ApiResult<Key> {
        let unauthorized = || Answer::error(401, "密钥或登录会话无效，请重新登录");
        // Both forms of authentication use the current key and policy on every request.
        let (id, proof) = if c.auth.is_empty() {
            let session = c.session.as_deref().ok_or_else(unauthorized)?;
            self.db
                .session(session)
                .map_err(internal)?
                .ok_or_else(unauthorized)?
        } else if constant_eq(&self.owner, &c.auth) {
            ("owner".into(), digest(&c.auth))
        } else {
            let (id, _) = c
                .auth
                .strip_prefix("xio_")
                .and_then(|s| s.split_once('_'))
                .ok_or_else(unauthorized)?;
            (id.to_owned(), digest(&c.auth))
        };
        let key = if id == "owner" {
            Key {
                id,
                smart: false,
                digest: digest(&self.owner),
                grant: Grant {
                    name: "Owner".into(),
                    role: Role::Owner,
                    ..Default::default()
                },
                created_at: 0,
                revoked_at: None,
            }
        } else {
            self.db
                .get::<Key>(KEYS, &id)
                .map_err(internal)?
                .ok_or_else(unauthorized)?
        };
        if key.revoked_at.is_some()
            || key.grant.expires_at.is_some_and(|t| t <= now())
            || !constant_eq(&key.digest, &proof)
        {
            return Err(unauthorized());
        }
        if !key.grant.ips.is_empty() && !key.grant.ips.iter().any(|net| net.contains(&c.client)) {
            // A remembered login can outlive a change of network. Let the browser sign in again.
            return Err(if c.auth.is_empty() {
                unauthorized()
            } else {
                denied()
            });
        }
        Ok(key)
    }
    pub fn session(&self, c: &Call) -> ApiResult<Value> {
        if !c.query.is_empty() {
            return Err(bad("此接口不接受查询参数"));
        }
        match c.method.as_str() {
            "POST" => {
                if c.auth.is_empty() {
                    return Err(Answer::error(401, "请输入管理密钥"));
                }
                let key = self.authenticate(c)?;
                let id = c.session.as_deref().ok_or_else(|| bad("缺少会话标识"))?;
                let at = now();
                let until = key
                    .grant
                    .expires_at
                    .unwrap_or(u64::MAX)
                    .min(at + 30 * 86400);
                if until <= at {
                    return Err(Answer::error(401, "密钥已过期"));
                }
                self.db
                    .set_session(id, Some((until, &key.id, &key.digest)))
                    .map_err(internal)?;
                Ok(json!({"max_age": until - at}))
            }
            "DELETE" => {
                if let Some(id) = c.session.as_deref() {
                    self.db.set_session(id, None).map_err(internal)?;
                }
                Ok(json!({}))
            }
            _ => Err(Answer::error(405, "不支持此操作")),
        }
    }
    pub fn keys(&self, actor: &Key, c: &Call, id: Option<&str>) -> ApiResult<Value> {
        if !actor.owner() {
            return Err(denied());
        }
        match (c.method.as_str(), id) {
            ("GET", None) => Ok(json!(
                self.db
                    .recent::<Key>(KEYS, 500)
                    .map_err(internal)?
                    .iter()
                    .map(Key::public)
                    .collect::<Vec<_>>()
            )),
            ("POST", None) => {
                let mut body = c.body.clone();
                let upstream_policy = body
                    .as_object_mut()
                    .and_then(|fields| fields.remove("upstream_policy"))
                    .map(serde_json::from_value::<Upstreams>)
                    .transpose()
                    .map_err(|_| bad("无效的上游授权策略"))?;
                let mut grant: Grant = serde_json::from_value(body)
                    .map_err(|_| bad("请提供名称、角色、节点和域名范围"))?;
                let smart = upstream_policy == Some(Upstreams::Smart);
                let valid = match upstream_policy {
                    Some(Upstreams::Smart) => {
                        grant.role != Role::Viewer && grant.targets.is_empty()
                    }
                    Some(Upstreams::Existing) => grant.targets.is_empty(),
                    Some(Upstreams::Exact) => !grant.targets.is_empty(),
                    None => true, // Legacy clients infer the policy from targets.
                };
                if !valid || grant.targets.iter().any(|t| endpoint(t).is_err()) {
                    return Err(bad(
                        "仅指定上游策略需要填写完整地址，智能授权适用于 Editor 和 Operator",
                    ));
                }
                for d in &mut grant.domains {
                    d.make_ascii_lowercase();
                }
                if grant.role == Role::Owner
                    || grant.name.trim().is_empty()
                    || grant.name.len() > 80
                    || grant.name.chars().any(char::is_control)
                    || grant.nodes.is_empty()
                    || !grant.nodes.iter().all(|n| self.nodes.contains_key(n))
                    || grant.domains.is_empty()
                    || !grant.domains.iter().all(|d| valid_domain(d))
                    || grant.expires_at.is_some_and(|t| t <= now())
                {
                    return Err(bad("授权范围、角色或有效期不合法"));
                }
                let id = store::id();
                let token = format!("xio_{id}_{}", store::random::<32>());
                let key = Key {
                    id,
                    smart,
                    digest: digest(&token),
                    grant,
                    created_at: now(),
                    revoked_at: None,
                };
                self.db
                    .record(KEYS, &key.id, &key, "key.created", &actor.id, "")
                    .map_err(internal)?;
                Ok(json!({"key":key.public(),"token":token}))
            }
            ("DELETE", Some(id)) => {
                let mut key: Key = self
                    .db
                    .get(KEYS, id)
                    .map_err(internal)?
                    .ok_or_else(|| Answer::error(404, "找不到密钥"))?;
                if key.revoked_at.is_none() {
                    key.revoked_at = Some(now());
                    self.db
                        .record(KEYS, id, &key, "key.revoked", &actor.id, "")
                        .map_err(internal)?;
                }
                Ok(key.public())
            }
            _ => Err(Answer::error(405, "不支持此操作")),
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn legacy_keys_keep_their_binding_scope() {
        let mut record = json!({
            "id":"legacy", "digest":"test", "created_at":0,
            "grant":{"name":"agent","role":"operator","nodes":["east"],"domains":["*.example.org"]}
        });
        let existing: Key = serde_json::from_value(record.clone()).unwrap();
        assert!(existing.upstreams() == Upstreams::Existing && !existing.can_discover());
        record["grant"]["targets"] = json!(["127.0.0.1:5443"]);
        let exact: Key = serde_json::from_value(record).unwrap();
        assert!(exact.upstreams() == Upstreams::Exact && !exact.can_discover());
    }

    #[test]
    fn domain_boundaries() {
        let k = Key {
            id: "test".into(),
            smart: false,
            digest: String::new(),
            grant: Grant {
                domains: vec!["*.example.org".into()],
                ..Default::default()
            },
            created_at: 0,
            revoked_at: None,
        };
        assert!(k.domain("A.example.org"));
        for x in ["example.org", "badexample.org", "example.org.bad", "*"] {
            assert!(!k.domain(x))
        }
    }
}
