use super::{
    ApiResult, Hub, bad, denied, internal,
    store::{self, KEYS},
};
use crate::{
    config::{Rule, endpoint, valid_host},
    wire::{Answer, Call, digest, now},
};
use ipnet::IpNet;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

// Refresh persistent cookies at most daily, without writing on routine polls.
const DAY: u64 = 86400;
const SESSION_LIFETIME: u64 = 400 * DAY;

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
    #[serde(default)]
    pub(super) revision: u64,
    created_at: u64,
    pub(super) revoked_at: Option<u64>,
}
fn constant_eq(a: &str, b: &str) -> bool {
    a.len() == b.len() && openssl::memcmp::eq(a.as_bytes(), b.as_bytes())
}
pub(super) fn stale_key() -> Answer {
    Answer::error(409, "密钥已更新，请重新打开编辑")
}

impl Key {
    fn expansions(&self, next: &Grant, smart: bool) -> Vec<&'static str> {
        let old = &self.grant;
        let mut fields = Vec::new();
        if next.role > old.role {
            fields.push("role");
        }
        if next.nodes.iter().any(|n| !old.nodes.contains(n)) {
            fields.push("nodes");
        }
        if next
            .domains
            .iter()
            .any(|d| !old.domains.iter().any(|scope| covers(scope, d)))
        {
            fields.push("domains");
        }
        if next.role != Role::Viewer
            && (smart && !self.smart || next.targets.iter().any(|t| !old.targets.contains(t)))
        {
            fields.push("upstream_policy");
        }
        if !old.ips.is_empty()
            && (next.ips.is_empty()
                || next
                    .ips
                    .iter()
                    .any(|net| !old.ips.iter().any(|ip| ip.contains(net))))
        {
            fields.push("ips");
        }
        if old
            .expires_at
            .is_some_and(|at| next.expires_at.is_none_or(|t| t > at))
        {
            fields.push("expires_at");
        }
        fields
    }

    pub(super) fn active(&self, at: u64) -> bool {
        self.revoked_at.is_none() && self.grant.expires_at.is_none_or(|t| t > at)
    }
    fn session_until(&self, at: u64) -> u64 {
        self.grant
            .expires_at
            .unwrap_or(u64::MAX)
            .min(at + SESSION_LIFETIME)
    }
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
    pub fn check_rule(&self, rule: &Rule) -> ApiResult<()> {
        if self.owner() || !rule.targets.is_empty() && rule.domains().all(|h| self.domain(h)) {
            return Ok(());
        }
        Err(denied())
    }
    pub fn public(&self) -> Value {
        let mut info = json!(self.grant);
        if !self.owner() {
            info["revision"] = json!(self.revision);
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
    pub fn authenticate(&self, c: &Call) -> ApiResult<(Key, Option<u64>)> {
        let unauthorized = || Answer::error(401, "密钥或登录会话无效，请重新登录");
        // Both forms of authentication use the current key and policy on every request.
        let (id, proof, until) = if c.auth.is_empty() {
            let session = c.session.as_deref().ok_or_else(unauthorized)?;
            self.db
                .session(session)
                .map_err(internal)?
                .ok_or_else(unauthorized)?
        } else if constant_eq(&self.owner, &c.auth) {
            ("owner".into(), digest(&c.auth), 0)
        } else {
            let (id, _) = c
                .auth
                .strip_prefix("xio_")
                .and_then(|s| s.split_once('_'))
                .ok_or_else(unauthorized)?;
            (id.to_owned(), digest(&c.auth), 0)
        };
        let key = if id == "owner" {
            Key {
                id,
                smart: false,
                revision: 0,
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
        let at = now();
        if !key.active(at) || !constant_eq(&key.digest, &proof) {
            return Err(unauthorized());
        }
        if !key.grant.ips.is_empty() && !key.grant.ips.iter().any(|net| net.contains(&c.client)) {
            return Err(if c.auth.is_empty() {
                unauthorized()
            } else {
                denied()
            });
        }
        let mut renewal = None;
        if until != 0
            && c.method == "GET"
            && until <= at + SESSION_LIFETIME - DAY
            && let Some(session) = c.session.as_deref()
        {
            let next = key.session_until(at);
            if next > until
                && self
                    .db
                    .renew_session(session, until, next)
                    .map_err(internal)?
            {
                renewal = Some(next - at);
            }
        }
        Ok((key, renewal))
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
                let (key, _) = self.authenticate(c)?;
                let id = c.session.as_deref().ok_or_else(|| bad("缺少会话标识"))?;
                let at = now();
                let until = key.session_until(at);
                if !self
                    .db
                    .set_session(id, Some((until, &key.id, &key.digest)))
                    .map_err(internal)?
                {
                    return Err(Answer::error(401, "密钥已失效"));
                }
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
    fn parse_grant(&self, mut body: Value) -> ApiResult<(Grant, bool)> {
        let upstream_policy = body
            .as_object_mut()
            .and_then(|fields| fields.remove("upstream_policy"))
            .map(serde_json::from_value::<Upstreams>)
            .transpose()
            .map_err(|_| bad("无效的上游授权策略"))?;
        let mut grant: Grant =
            serde_json::from_value(body).map_err(|_| bad("请提供名称、角色、节点和域名范围"))?;
        let smart = upstream_policy == Some(Upstreams::Smart);
        let valid = match upstream_policy {
            Some(Upstreams::Smart) => grant.role != Role::Viewer && grant.targets.is_empty(),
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
        grant.name = grant.name.trim().to_owned();
        if grant.role == Role::Owner
            || grant.name.is_empty()
            || grant.name.chars().count() > 80
            || grant.name.chars().any(char::is_control)
            || grant.nodes.is_empty()
            || !grant.nodes.iter().all(|n| self.nodes.contains_key(n))
            || grant.domains.is_empty()
            || !grant.domains.iter().all(|d| valid_domain(d))
            || grant
                .expires_at
                .is_some_and(|t| t <= now() || t > 253_402_300_799)
        {
            return Err(bad("授权范围、角色或有效期不合法"));
        }
        Ok((grant, smart))
    }

    fn edit_key(&self, actor: &Key, id: &str, body: &Value) -> ApiResult<Value> {
        let mut fields = body
            .as_object()
            .cloned()
            .ok_or_else(|| bad("请提供密钥变更"))?;
        let revision = fields
            .remove("revision")
            .and_then(|v| v.as_u64())
            .ok_or_else(|| bad("请提供密钥版本"))?;
        let confirm = fields
            .remove("confirm")
            .map(serde_json::from_value::<bool>)
            .transpose()
            .map_err(|_| bad("请确认授权变更"))?
            .unwrap_or(false);
        if fields.is_empty() {
            return Err(bad("请提供密钥变更"));
        }
        let mut key = self
            .db
            .get::<Key>(KEYS, id)
            .map_err(internal)?
            .filter(|k| k.active(now()))
            .ok_or_else(|| Answer::error(404, "找不到密钥"))?;
        if key.revision != revision {
            return Err(stale_key());
        }

        // Merge into the grant only. Neither identity nor credentials are editable.
        let mut raw = json!(key.grant);
        raw["upstream_policy"] = json!(key.upstreams());
        if fields.get("role").is_some_and(|role| role == "viewer")
            && !fields.contains_key("upstream_policy")
        {
            raw["upstream_policy"] = json!(Upstreams::Existing);
            raw["targets"] = json!([]);
        } else if fields.get("upstream_policy").is_some_and(|p| p != "exact") {
            raw["targets"] = json!([]);
        }
        raw.as_object_mut().unwrap().extend(fields);
        let (grant, smart) = self.parse_grant(raw)?;
        if !confirm {
            let expanded = key.expansions(&grant, smart);
            if !expanded.is_empty() {
                let mut error = Answer::error(409, "请确认扩大授权范围");
                error.data["expanded"] = json!(expanded);
                return Err(error);
            }
        }
        key.grant = grant;
        key.smart = smart;
        key.revision += 1;
        self.db.save_key(&key, Some(revision), &actor.id)?;
        Ok(key.public())
    }

    pub fn keys(&self, actor: &Key, c: &Call, id: Option<&str>) -> ApiResult<Value> {
        if !actor.owner() {
            return Err(denied());
        }
        match (c.method.as_str(), id) {
            ("GET", None) => Ok(Value::Array(self.db.active_keys().map_err(internal)?)),
            ("POST", None) => {
                let (grant, smart) = self.parse_grant(c.body.clone())?;
                let id = store::id();
                let token = format!("xio_{id}_{}", store::random::<32>());
                let key = Key {
                    id,
                    smart,
                    revision: 1,
                    digest: digest(&token),
                    grant,
                    created_at: now(),
                    revoked_at: None,
                };
                self.db.save_key(&key, None, &actor.id)?;
                Ok(json!({"key":key.public(),"token":token}))
            }
            ("PATCH", Some(id)) => self.edit_key(actor, id, &c.body),
            ("DELETE", Some(id)) => self
                .db
                .revoke_key(id, &actor.id)
                .map_err(internal)?
                .map(|key| key.public())
                .ok_or_else(|| Answer::error(404, "找不到密钥")),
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
        assert_eq!(existing.public()["revision"], 0);
        assert!(existing.upstreams() == Upstreams::Existing && !existing.can_discover());
        record["grant"]["targets"] = json!(["127.0.0.1:5443"]);
        let exact: Key = serde_json::from_value(record).unwrap();
        assert!(exact.upstreams() == Upstreams::Exact && !exact.can_discover());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn existing_sessions_renew_once_and_cannot_outlive_logout() {
        let path = std::env::temp_dir().join(format!("xabcio-{}.redb", store::id()));
        let hub = Hub {
            db: store::Store::open(&path).unwrap(),
            owner: store::id(),
            nodes: Default::default(),
        };
        let call = Call {
            method: "GET".into(),
            path: "/api/me".into(),
            query: String::new(),
            auth: String::new(),
            session: Some("browser".into()),
            client: "127.0.0.1".parse().unwrap(),
            body: Value::Null,
        };
        let old = now() + 30 * DAY;
        assert!(
            hub.db
                .set_session("browser", Some((old, "owner", &digest(&hub.owner))))
                .unwrap()
        );
        assert_eq!(hub.authenticate(&call).unwrap().1, Some(SESSION_LIFETIME));
        assert_eq!(hub.authenticate(&call).unwrap().1, None);
        let expires = hub.db.session("browser").unwrap().unwrap().2;
        assert!(!hub.db.renew_session("browser", old, expires + 1).unwrap());
        assert!(hub.db.set_session("browser", None).unwrap());
        assert!(
            !hub.db
                .renew_session("browser", expires, expires + DAY)
                .unwrap()
        );
        assert_eq!(hub.authenticate(&call).err().unwrap().code, 401);
        drop(hub);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn expansion_checks_coverage_instead_of_list_equality() {
        let key: Key = serde_json::from_value(json!({
            "id":"test", "digest":"test", "created_at":0,
            "grant":{"name":"test", "role":"editor", "nodes":["east","west"],
                "domains":["*.example.org"], "targets":["127.0.0.1:3000"],
                "ips":["10.0.0.0/8","2001:db8::/32"], "expires_at":100}
        }))
        .unwrap();
        let mut next = Grant {
            name: "renamed".into(),
            role: Role::Editor,
            nodes: vec!["west".into()],
            domains: vec!["*.east.example.org".into(), "west.example.org".into()],
            ips: vec![
                "2001:db8:1::/48".parse().unwrap(),
                "10.2.0.0/16".parse().unwrap(),
            ],
            expires_at: Some(90),
            ..Default::default()
        };
        assert!(key.expansions(&next, false).is_empty());
        assert_eq!(key.expansions(&next, true), ["upstream_policy"]);
        next.domains.push("example.org".into());
        next.ips.push("10.0.0.0/7".parse().unwrap());
        next.targets.push("127.0.0.1:3001".into());
        next.expires_at = Some(101);
        assert_eq!(
            key.expansions(&next, false),
            ["domains", "upstream_policy", "ips", "expires_at"]
        );
    }

    #[test]
    fn domain_boundaries() {
        let k = Key {
            id: "test".into(),
            smart: false,
            revision: 0,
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
