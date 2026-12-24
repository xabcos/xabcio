use super::{
    ApiResult, Hub,
    auth::Key,
    bad,
    changes::Proposal,
    denied, internal,
    link::Node,
    services::Catalog,
    store::{EVENTS, HEADS, HISTORY, NODES},
};
use crate::wire::{Answer, Call, Command};
use serde_json::{Value, json};

fn in_scope(k: &Key, r: &Value) -> bool {
    k.owner()
        || r["host"].as_str().is_some_and(|h| k.domain(h))
            && r["aliases"]
                .as_array()
                .is_some_and(|a| a.iter().all(|h| h.as_str().is_some_and(|h| k.domain(h))))
}
fn counters(row: &Value) -> Value {
    let fields = row
        .as_object()
        .unwrap()
        .iter()
        .filter(|(name, _)| name.as_str() != "rule")
        .map(|(name, value)| (name.clone(), value.clone()));
    Value::Object(fields.collect())
}
fn filter(k: &Key, s: &Value, stats: bool) -> Value {
    let mut v = json!({"revision":s["revision"],"version":s["version"],"workers":s["workers"],"uptime":s["uptime"],"build":s["build"]});
    let mut routes = Vec::new();
    for row in s["routes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| in_scope(k, r))
    {
        if stats {
            // Do not copy route policies into the counters response.
            routes.push(counters(row));
            continue;
        }
        let mut r = row.clone();
        if !k.owner()
            && let Some(p) = r["rule"]["policy"].as_object_mut()
        {
            p.retain(|name, _| {
                matches!(
                    name.as_str(),
                    "exact" | "pattern" | "acme" | "status" | "trusted_only"
                )
            });
        }
        routes.push(r);
    }
    v["routes"] = Value::Array(routes);
    if k.owner()
        && let Some(streams) = s["streams"].as_array()
    {
        v["streams"] = if stats {
            Value::Array(streams.iter().map(counters).collect())
        } else {
            s["streams"].clone()
        };
    }
    if !stats && k.owner() {
        for key in ["source", "gateway", "rollback"] {
            v[key] = s[key].clone()
        }
    }
    v
}
impl Hub {
    pub fn node(&self, k: &Key, id: &str) -> ApiResult<&Node> {
        if !k.node(id) {
            return Err(denied());
        }
        self.nodes
            .get(id)
            .ok_or_else(|| Answer::error(404, "找不到节点"))
    }
    fn nodes(&self, k: &Key) -> ApiResult<Value> {
        let mut nodes = Vec::new();
        for n in self.nodes.values().filter(|n| k.node(&n.id)) {
            let mut v = json!({"id":n.id,"name":n.name,"online":false});
            if let Ok(s) = n.state() {
                v["online"] = json!(true);
                for field in ["revision", "version", "build", "uptime", "workers"] {
                    v[field] = s[field].clone();
                }
                let rows = s["routes"]
                    .as_array()
                    .ok_or_else(|| bad("节点状态异常"))?
                    .iter()
                    .filter(|r| in_scope(k, r))
                    .collect::<Vec<_>>();
                v["routes"] = json!(rows.len());
                for field in ["active", "requests", "failures"] {
                    v[field] = json!(rows.iter().filter_map(|r| r[field].as_u64()).sum::<u64>());
                }
            } else if k.owner() {
                v["last_report"] = self
                    .db
                    .get::<Value>(NODES, &n.id)
                    .map_err(internal)?
                    .unwrap_or_default();
            }
            nodes.push(v);
        }
        Ok(Value::Array(nodes))
    }
    fn selected<'a>(&'a self, k: &Key, c: &Call) -> ApiResult<&'a Node> {
        let id = c
            .query
            .strip_prefix("node=")
            .or_else(|| c.body["node"].as_str());
        match id {
            Some(id) => self.node(k, id),
            None if self.nodes.len() == 1 => self.node(k, self.nodes.keys().next().unwrap()),
            None => Err(bad("请指定 node")),
        }
    }
    pub async fn handle(&self, c: Call) -> Answer {
        if c.path == "/api/session" {
            return self.session(&c).map(Answer::ok).unwrap_or_else(|e| e);
        }
        let (k, renewal) = match self.authenticate(&c) {
            Ok(k) => k,
            Err(e) => return e,
        };
        // Even a 403 can be the first response after a grant was narrowed.
        let grant = format!("{}.{}", k.id, k.revision);
        let mut answer = self
            .authorized(c, k)
            .await
            .map(Answer::ok)
            .unwrap_or_else(|e| e);
        answer.grant = Some(grant);
        answer.renewal = renewal;
        answer
    }
    async fn authorized(&self, c: Call, k: Key) -> ApiResult<Value> {
        let Some(suffix) = c.path.strip_prefix("/api/") else {
            return Err(bad("无效路径"));
        };
        let path = suffix.split('/').collect::<Vec<_>>();
        if !c.query.is_empty()
            && !matches!(
                suffix,
                "metrics"
                    | "services"
                    | "routes"
                    | "certificates"
                    | "stats"
                    | "state"
                    | "deployments"
                    | "changes"
                    | "events"
                    | "reload"
            )
        {
            return Err(bad("此接口不接受查询参数"));
        }
        if !c.query.is_empty()
            && !c
                .query
                .strip_prefix("node=")
                .is_some_and(crate::config::valid_id)
        {
            return Err(bad("仅支持 node 筛选"));
        }
        match (c.method.as_str(), path.as_slice()) {
            ("GET", ["me"]) => Ok(k.me()),
            ("GET", ["nodes"]) => self.nodes(&k),
            ("GET", ["services"]) => {
                if !k.can_discover() {
                    return Err(denied());
                }
                let n = self.selected(&k, &c)?;
                let mut data = json!(Catalog::load(&n.id, &k).await?);
                data["node"] = json!(n.id);
                Ok(data)
            }
            ("GET", ["state" | "stats" | "metrics" | "routes" | "certificates"]) => {
                let n = self.selected(&k, &c)?;
                let s = n.state()?;
                if suffix == "certificates" {
                    return Ok(Value::Array(
                        s["certificates"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter(|r| r["host"].as_str().is_some_and(|h| k.domain(h)))
                            .cloned()
                            .collect(),
                    ));
                }
                let mut v = filter(&k, &s, matches!(suffix, "stats" | "metrics"));
                v["node"] = json!(n.id);
                if suffix == "metrics" {
                    n.history.lock().unwrap().append(&mut v);
                }
                if suffix == "state" && k.owner() {
                    let head = self.db.get::<String>(HEADS, &n.id).map_err(internal)?;
                    let current = match &head {
                        Some(id) => self.release(&k, id)?.matches(&s),
                        None => false,
                    };
                    v["rollback"] = json!(current);
                    if current {
                        v["deployment"] = json!(head);
                    }
                }
                Ok(v)
            }
            ("POST", ["changes"]) => {
                if !c.query.is_empty() {
                    return Err(bad("请在请求体指定 node"));
                }
                let p: Proposal = serde_json::from_value(c.body).map_err(|e| {
                    if e.to_string() == crate::policy::INVALID_IP {
                        bad(crate::policy::INVALID_IP)
                    } else {
                        bad("需要 node、revision 和一项合法变更")
                    }
                })?;
                self.propose(&k, p).await
            }
            ("GET", ["changes" | "deployments"]) => {
                let entries = self.db.recent::<Value>(HISTORY, 250).map_err(internal)?;
                let node = c.query.strip_prefix("node=");
                Ok(Value::Array(
                    entries
                        .into_iter()
                        .filter(|r| {
                            let n = r["node"].as_str().unwrap_or_default();
                            (k.owner() || k.node(n) && r["author"] == k.id)
                                && node.is_none_or(|x| x == n)
                                && (suffix == "changes"
                                    || !matches!(
                                        r["status"].as_str(),
                                        Some("draft" | "review" | "cancelled")
                                    ))
                        })
                        .take(100)
                        .collect(),
                ))
            }
            ("GET", ["changes" | "deployments", id]) => self.release(&k, id)?.detail(&k),
            ("POST", ["changes", id, "apply"]) => self.apply(&c, &k, id, false).await,
            ("DELETE", ["changes", id]) => self.cancel(&k, id),
            ("POST", ["deployments", id, "rollback"]) => self.apply(&c, &k, id, true).await,
            ("GET", ["events"]) => {
                if !k.owner() {
                    return Err(denied());
                }
                let node = c.query.strip_prefix("node=");
                let mut events = self.db.recent::<Value>(EVENTS, 250).map_err(internal)?;
                events.retain(|r| node.is_none_or(|n| r["node"] == n));
                Ok(Value::Array(events))
            }
            ("POST", ["reload"]) => {
                if !k.owner() {
                    return Err(denied());
                }
                let n = self.selected(&k, &c)?;
                let _guard = n
                    .update
                    .try_lock()
                    .map_err(|_| Answer::error(409, "节点正在发布"))?;
                let revision = c.body["revision"]
                    .as_str()
                    .ok_or_else(|| bad("缺少 revision"))?
                    .to_owned();
                n.rpc(Command::Reload {
                    revision,
                    actor: k.id,
                })
                .await
            }
            (_, ["keys"]) => self.keys(&k, &c, None),
            (_, ["keys", id]) => self.keys(&k, &c, Some(id)),
            _ => Err(Answer::error(404, "没有这个接口")),
        }
    }
}
