use super::{
    ApiResult, Hub,
    auth::{Key, Role},
    bad, denied, internal,
    link::Node,
    services::{bindings, needs_review},
    store::{self, CHANGES, PENDING},
};
use crate::{
    config::{Config, Edit, IpAccess, Rule, valid_id},
    wire::{self, Answer, Call, Command, now},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Proposal {
    pub node: String,
    revision: String,
    route_id: Option<String>,
    stream: Option<crate::config::StreamEdit>,
    patch: Option<Value>,
    rule: Option<Rule>,
    #[serde(default, deserialize_with = "IpAccess::present")]
    ip_access: Option<IpAccess>,
    #[serde(default)]
    delete: bool,
    // Owner-only complete documents. Scoped agents never get a document or write one.
    source: Option<String>,
    #[serde(default)]
    dry_run: bool,
}
#[derive(Serialize, Deserialize)]
pub struct Release {
    pub id: String,
    pub node: String,
    author: String,
    operator: Option<String>,
    created_at: u64,
    updated_at: u64,
    revision: String,
    pub status: String,
    before: String,
    after: String,
    rollback_of: Option<String>,
    reason: Option<String>,
}
fn missing() -> Answer {
    Answer::error(404, "找不到变更")
}
fn conflict() -> Answer {
    Answer::error(409, "配置版本已变化，请刷新并重新预览")
}
fn source(s: &Value) -> ApiResult<&str> {
    s["source"].as_str().ok_or_else(|| bad("节点配置不可用"))
}
fn parse(s: &str) -> ApiResult<Config> {
    Config::parse(s).map_err(|e| Answer::error(422, &e))
}
// A node validates the entire snapshot, including private upstream addresses.
fn node_error(key: &Key, error: Answer) -> Answer {
    if error.code == 422 && !key.owner() {
        Answer::error(422, "节点拒绝配置")
    } else {
        error
    }
}

impl Proposal {
    fn render(self, key: &Key, old: &str, config: &Config) -> ApiResult<String> {
        let access_only = self.ip_access.is_some() && self.patch.is_none() && self.rule.is_none();
        let count = self.source.is_some() as u8
            + self.stream.is_some() as u8
            + self.patch.is_some() as u8
            + self.rule.is_some() as u8
            + self.delete as u8
            + access_only as u8;
        if self.ip_access.is_some() && !key.owner() {
            return Err(denied());
        }
        if count != 1 || (access_only && self.route_id.is_none()) {
            return Err(bad("请指定一项路由操作"));
        }
        if let Some(edit) = self.stream {
            if !key.owner() {
                return Err(denied());
            }
            if self.route_id.is_some() {
                return Err(bad("请指定一项路由操作"));
            }
            return edit.apply(old).map_err(|e| bad(&e));
        }
        if let Some(raw) = self.source {
            if !key.owner() {
                return Err(denied());
            }
            if self.route_id.is_some() {
                return Err(bad("完整配置不能同时指定路由"));
            }
            return Ok(raw);
        }
        let index = if let Some(id) = &self.route_id {
            let i = config
                .routes
                .iter()
                .position(|r| r.identifier() == *id)
                .ok_or_else(|| Answer::error(404, "找不到路由"))?;
            key.check_rule(&config.routes[i])?;
            Some(i)
        } else {
            None
        };
        let existing = index.map(|i| &config.routes[i]);
        let rule = if self.delete || access_only {
            if existing.is_none() {
                return Err(bad("请指定删除的路由"));
            }
            None
        } else {
            let mut next = if let Some(patch) = self.patch {
                let current = existing.ok_or_else(|| bad("请指定要修改的路由"))?;
                let mut raw = json!(current);
                let fields = patch
                    .as_object()
                    .filter(|p| !p.is_empty())
                    .ok_or_else(|| bad("patch 不能为空"))?;
                for (k, v) in fields {
                    if !matches!(
                        k.as_str(),
                        "name"
                            | "host"
                            | "aliases"
                            | "path"
                            | "targets"
                            | "timeout_secs"
                            | "max_body_mib"
                            | "cors"
                    ) {
                        return Err(bad("不支持该路由字段"));
                    }
                    raw[k] = v.clone();
                }
                raw.as_object_mut().unwrap().remove("policy");
                serde_json::from_value(raw).map_err(|_| bad("路由字段类型错误"))?
            } else {
                self.rule.ok_or_else(|| bad("请提供路由"))?
            };
            if !next.policy.empty()
                || !next.id.is_empty() && Some(&next.id) != self.route_id.as_ref()
            {
                return Err(bad("结构化操作不允许修改高级策略或 ID"));
            }
            next.id = self
                .route_id
                .unwrap_or_else(|| format!("r_{}", store::random::<12>()));
            key.check_rule(&next)?;
            Some(next)
        };
        Edit {
            index,
            rule,
            ip_access: self.ip_access,
        }
        .apply(old)
        .map_err(|e| bad(&e))
    }
}
impl Release {
    fn draft(&self) -> bool {
        matches!(self.status.as_str(), "draft" | "review")
    }
    pub fn matches(&self, s: &Value) -> bool {
        self.status == "applied" && s["source"] == self.after
    }
    pub fn visible(&self, k: &Key) -> bool {
        k.owner() || (k.node(&self.node) && k.id == self.author)
    }
    fn scoped_configs(&self, k: &Key) -> ApiResult<(Config, Config)> {
        let before = parse(&self.before)?;
        let after = parse(&self.after)?;
        if !k.owner() {
            bindings(k, &before, &after)?;
        }
        Ok((before, after))
    }
    pub fn detail(&self, k: &Key) -> ApiResult<Value> {
        let (before, after) = self.scoped_configs(k)?;
        Ok(self.preview(k, &before, &after))
    }
    fn preview(&self, k: &Key, before: &Config, after: &Config) -> Value {
        let mut v = self.view();
        v["diff"] = diff(before, after, k.owner());
        if !k.owner() {
            for change in v["diff"].as_array_mut().unwrap() {
                for side in ["before", "after"] {
                    if let Some(rule) = change[side].as_object_mut() {
                        rule.remove("policy");
                    }
                }
            }
        }
        v
    }
    pub fn view(&self) -> Value {
        let mut view = json!({"id":self.id,"node":self.node,"author":self.author,"operator":self.operator,
            "created_at":self.created_at,"updated_at":self.updated_at,"revision":self.revision,"status":self.status,
            "rollback_of":self.rollback_of,"reason":self.reason});
        if self.status == "review" {
            view["requires_owner"] = json!(true);
            view["validation"] = json!("static");
        }
        view
    }
    fn mark(&mut self, hub: &Hub, status: &str, grant: Option<&Key>) -> ApiResult<()> {
        self.status = status.into();
        self.updated_at = now();
        let actor = self.operator.as_deref().unwrap_or(&self.author);
        if !hub.db.release(self, actor, grant).map_err(internal)? {
            return Err(denied());
        }
        Ok(())
    }
}
fn diff(before: &Config, after: &Config, owner: bool) -> Value {
    let map = |c: &Config| {
        let mut order = Vec::new();
        let routes = c
            .routes
            .iter()
            .map(|r| {
                let id = r.identifier();
                if owner {
                    order.push(id.clone());
                }
                (id, json!(r))
            })
            .collect::<BTreeMap<_, _>>();
        let streams = if owner {
            c.streams
                .iter()
                .map(|r| (r.name.clone(), json!(r)))
                .collect::<BTreeMap<_, _>>()
        } else {
            BTreeMap::new()
        };
        (c.gateway.access_log, routes, order, streams)
    };
    let (old_log, a, old_order, old_streams) = map(before);
    let (new_log, b, new_order, new_streams) = map(after);
    let mut out = Vec::new();
    if old_log != new_log {
        out.push(json!({"before":{"access_log":old_log},"after":{"access_log":new_log}}));
    }
    // Deleting or appending rules preserves precedence. An insertion can
    // preempt an existing rule even when no retained pair has moved.
    let expected = old_order
        .iter()
        .filter(|id| b.contains_key(*id))
        .chain(new_order.iter().filter(|id| !a.contains_key(*id)));
    if expected.ne(&new_order) {
        let order = |ids: &[String], routes: &BTreeMap<String, Value>| {
            ids.iter()
                .map(|id| json!({"id":id, "name":routes[id]["name"]}))
                .collect::<Vec<_>>()
        };
        out.push(json!({
            "before":{"route_order":order(&old_order, &a)},
            "after":{"route_order":order(&new_order, &b)}
        }));
    }
    for id in a.keys().chain(b.keys().filter(|i| !a.contains_key(*i))) {
        if a.get(id) != b.get(id) {
            out.push(json!({"route_id":id,"before":a.get(id),"after":b.get(id)}));
        }
    }
    for name in old_streams
        .keys()
        .chain(new_streams.keys().filter(|n| !old_streams.contains_key(*n)))
    {
        if old_streams.get(name) != new_streams.get(name) {
            out.push(
                json!({"stream":name,"before":old_streams.get(name),"after":new_streams.get(name)}),
            );
        }
    }
    Value::Array(out)
}

impl Hub {
    pub fn release(&self, k: &Key, id: &str) -> ApiResult<Release> {
        if !valid_id(id) {
            return Err(missing());
        }
        self.db
            .get::<Release>(CHANGES, id)
            .map_err(internal)?
            .filter(|r| r.visible(k))
            .ok_or_else(missing)
    }
    fn pending(&self, n: &Node) -> ApiResult<Option<String>> {
        self.db.get(PENDING, &n.id).map_err(internal)
    }
    // A disconnect can lose the acknowledgement *after* the atomic rename.
    // Reconcile the exact bytes against a fresh full report, never replay a write.
    pub fn reconcile(&self, n: &Node, s: &Value) -> wire::Result<()> {
        let Ok(_guard) = n.update.try_lock() else {
            return Ok(());
        };
        if let Some(id) = self.db.get::<String>(PENDING, &n.id)? {
            let mut r = self
                .db
                .get::<Release>(CHANGES, &id)?
                .ok_or("missing pending deployment")?;
            let status = if s["source"] == r.after {
                "applied"
            } else if s["source"] == r.before {
                "failed"
            } else {
                "conflict"
            };
            r.mark(self, status, None)
                .map_err(|_| "could not reconcile release")?;
        }
        Ok(())
    }
    pub async fn propose(&self, key: &Key, p: Proposal) -> ApiResult<Value> {
        if key.grant.role < Role::Editor {
            return Err(denied());
        }
        let n = self.node(key, &p.node)?;
        let _guard = n
            .update
            .try_lock()
            .map_err(|_| Answer::error(409, "节点正在校验或发布"))?;
        let state = n.state()?;
        if state["revision"] != p.revision {
            return Err(conflict());
        }
        let before = source(&state)?;
        let dry = p.dry_run;
        let revision = p.revision.clone();
        let current = parse(before)?;
        let after = p.render(key, before, &current)?;
        let next = parse(&after)?;
        if !current.gateway.can_reload(&next.gateway) {
            return Err(bad("修改网关监听地址等设置需在本机修改并重启"));
        }
        let review = needs_review(key, &n.id, &current, &next).await?;
        if !review {
            n.rpc(Command::Validate {
                revision: revision.clone(),
                source: after.clone(),
            })
            .await
            .map_err(|e| node_error(key, e))?;
        }
        if !dry && after == before {
            return Err(bad("配置没有变化"));
        }
        let mut r = Release {
            id: store::id(),
            node: n.id.clone(),
            author: key.id.clone(),
            operator: None,
            created_at: now(),
            updated_at: now(),
            revision,
            status: "preview".into(),
            before: before.into(),
            after,
            rollback_of: None,
            reason: None,
        };
        if !dry {
            // A distinct state also prevents older Controls from applying an
            // unvalidated proposal as an ordinary draft after a downgrade.
            r.mark(self, if review { "review" } else { "draft" }, Some(key))?;
        }
        let mut view = r.preview(key, &current, &next);
        view["count"] = json!(next.routes.len());
        if key.owner() && !next.streams.is_empty() {
            view["stream_count"] = json!(next.streams.len());
        }
        view["validation"] = json!(if review { "static" } else { "node" });
        view["requires_owner"] = json!(review || key.grant.role == Role::Editor);
        if dry {
            view["id"] = Value::Null;
        }
        Ok(view)
    }
    pub async fn apply(&self, c: &Call, key: &Key, id: &str, rollback: bool) -> ApiResult<Value> {
        if key.grant.role < Role::Operator {
            return Err(denied());
        }
        let initial = self.release(key, id)?;
        let n = self.node(key, &initial.node)?;
        let _guard = n
            .update
            .try_lock()
            .map_err(|_| Answer::error(409, "此节点正在发布"))?;
        let mut r = self.release(key, id)?;
        if !rollback && r.status == "applied" {
            return Ok(r.view());
        }
        if self.pending(n)?.is_some() {
            return Err(Answer::error(409, "等待节点重连并确认上次发布"));
        }
        let state = n.state()?;
        if rollback {
            if self
                .db
                .get::<String>(store::HEADS, &n.id)
                .map_err(internal)?
                .as_deref()
                != Some(id)
                || !r.matches(&state)
                || c.body["revision"] != state["revision"]
            {
                return Err(conflict());
            }
            let revision = state["revision"].as_str().ok_or_else(conflict)?.to_string();
            r = Release {
                id: store::id(),
                node: n.id.clone(),
                author: key.id.clone(),
                operator: None,
                created_at: now(),
                updated_at: now(),
                revision,
                status: "draft".into(),
                before: r.after,
                after: r.before,
                rollback_of: Some(r.id),
                reason: None,
            };
        }
        if !r.draft() || state["revision"] != r.revision || source(&state)? != r.before {
            return Err(conflict());
        }
        if !key.owner() {
            if r.status == "review" {
                return Err(Answer::error(403, "此变更需要 Owner 审核并发布"));
            }
            if needs_review(key, &n.id, &parse(&r.before)?, &parse(&r.after)?).await? {
                let reason = if rollback {
                    "当前授权不足，请由 Owner 执行回滚"
                } else {
                    "请重新预览并由 Owner 审核"
                };
                return Err(Answer::error(409, reason));
            }
        }
        // Publish already validates on the node before writing. For a review
        // this is the first time the node may resolve the proposed endpoints.
        // Recheck expiry/revocation after async validation and before the commit.
        let (current, _) = self.authenticate(c)?;
        if current.id != key.id {
            return Err(denied());
        }
        r.operator = Some(key.id.clone());
        r.mark(self, "applying", Some(key))?;
        match n
            .rpc(Command::Publish {
                revision: r.revision.clone(),
                source: r.after.clone(),
            })
            .await
        {
            Ok(s) if source(&s)? == r.after => {
                r.mark(self, "applied", None)?;
                Ok(r.view())
            }
            Err(e) if e.code < 500 => {
                r.reason = Some("节点拒绝配置".into());
                r.mark(self, "failed", None)?;
                Err(node_error(key, e))
            }
            _ => Err(Answer {
                code: 503,
                grant: None,
                renewal: None,
                data: json!({"error":"尚未收到节点回执，请查询变更状态","id":r.id}),
            }),
        }
    }
    pub fn cancel(&self, k: &Key, id: &str) -> ApiResult<Value> {
        if k.grant.role < Role::Editor {
            return Err(denied());
        }
        let first = self.release(k, id)?;
        let n = self.node(k, &first.node)?;
        let _guard = n.update.try_lock().map_err(|_| conflict())?;
        let mut r = self.release(k, id)?;
        if !r.draft() {
            return Err(conflict());
        }
        if !k.owner() {
            r.scoped_configs(k)?;
        }
        r.operator = Some(k.id.clone());
        r.mark(self, "cancelled", Some(k))?;
        Ok(r.view())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::store::Store;
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn editing_or_revoking_a_key_blocks_in_flight_writes() {
        let path = std::env::temp_dir().join(format!("xabcio-{}.redb", store::id()));
        let hub = Hub {
            owner: String::new(),
            db: Store::open(&path).unwrap(),
            nodes: Default::default(),
        };
        let old: Key = serde_json::from_value(json!({
            "id":"agent","digest":"test","created_at":0,
            "grant":{"name":"agent","role":"operator","domains":["*"],"nodes":["test"]}
        }))
        .unwrap();
        hub.db.record(store::KEYS, &old.id, &old, None).unwrap();
        let mut r = Release {
            id: store::id(),
            node: "test".into(),
            author: old.id.clone(),
            operator: None,
            created_at: now(),
            updated_at: now(),
            revision: "initial".into(),
            before: "before".into(),
            after: "after".into(),
            rollback_of: None,
            reason: None,
            status: String::new(),
        };
        r.mark(&hub, "draft", Some(&old)).unwrap();
        let mut new: Key = hub.db.get(store::KEYS, &old.id).unwrap().unwrap();
        new.revision += 1;
        new.grant.role = Role::Viewer;
        hub.db.save_key(&new, Some(0), "owner").unwrap();
        for status in ["draft", "review", "applying", "cancelled"] {
            assert_eq!(r.mark(&hub, status, Some(&old)).unwrap_err().code, 403);
        }
        assert_eq!(hub.release(&new, &r.id).unwrap().status, "draft");
        assert!(hub.pending(&Node::fixture()).unwrap().is_none());
        hub.db.revoke_key(&old.id, "owner").unwrap();
        assert!(hub.db.save_key(&new, Some(1), "owner").is_err());
        assert!(hub.db.active_keys().unwrap().is_empty());
        drop(hub);
        std::fs::remove_file(path).unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn missing_acknowledgement_is_reconciled_after_restart() {
        let path = std::env::temp_dir().join(format!("xabcio-{}.redb", store::id()));
        let open = || Hub {
            owner: String::new(),
            nodes: Default::default(),
            db: Store::open(&path).unwrap(),
        };
        let node = Node::fixture();
        for (source, status) in [("new", "applied"), ("old", "failed"), ("third", "conflict")] {
            let mut r = Release {
                id: store::id(),
                node: node.id.clone(),
                author: "owner".into(),
                operator: None,
                created_at: now(),
                updated_at: now(),
                revision: "old-revision".into(),
                before: "old".into(),
                after: "new".into(),
                rollback_of: None,
                reason: None,
                status: String::new(),
            };
            r.mark(&open(), "applying", None).unwrap();
            let hub = open();
            assert_eq!(hub.pending(&node).unwrap().as_ref(), Some(&r.id));
            hub.reconcile(&node, &json!({"source":source})).unwrap();
            assert!(hub.pending(&node).unwrap().is_none());
            let read: Release = hub.db.get(CHANGES, &r.id).unwrap().unwrap();
            assert_eq!(read.status, status);
            assert_eq!(
                hub.db
                    .get::<String>(store::HEADS, &node.id)
                    .unwrap()
                    .as_ref()
                    == Some(&r.id),
                status == "applied"
            );
        }
        std::fs::remove_file(path).unwrap();
    }
}
