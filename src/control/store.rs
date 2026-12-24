//! Small, bounded records. Configuration transitions and their audit events
//! share one redb commit. Live counters are never persisted here.
use super::{
    ApiResult,
    auth::{Key, stale_key},
    internal,
};
use crate::wire::{Answer, Result, now};
use redb::{Database, ReadableDatabase, ReadableTable, TableDefinition};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{collections::HashSet, fs::OpenOptions, os::unix::fs::OpenOptionsExt, path::Path};

type Table = TableDefinition<'static, &'static str, &'static [u8]>;
pub const KEYS: Table = TableDefinition::new("keys");
pub const CHANGES: Table = TableDefinition::new("changes");
pub const HISTORY: Table = TableDefinition::new("history");
pub const HEADS: Table = TableDefinition::new("heads");
pub const PENDING: Table = TableDefinition::new("pending");
pub const EVENTS: Table = TableDefinition::new("events");
pub const NODES: Table = TableDefinition::new("nodes");
// Cookie digest -> (absolute expiry, key ID, key digest at sign-in).
const SESSIONS: TableDefinition<&str, (u64, &str, &str)> = TableDefinition::new("sessions");

pub fn random<const N: usize>() -> String {
    let mut b = [0u8; N];
    openssl::rand::rand_bytes(&mut b).expect("system entropy");
    hex::encode(b)
}
pub fn id() -> String {
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_micros();
    format!("{ts:016x}{}", random::<8>())
}
fn record_event(
    txn: &redb::WriteTransaction,
    key: &str,
    action: &str,
    actor: &str,
    node: &str,
    at: u64,
) -> Result<()> {
    let event =
        serde_json::to_vec(&json!({"id":key,"action":action,"actor":actor,"node":node,"at":at}))?;
    txn.open_table(EVENTS)?
        .insert(id().as_str(), event.as_slice())?;
    Ok(())
}

pub struct Store(Database);
// Check under the same writer lock as the mutation, including after async validation.
fn current(txn: &redb::WriteTransaction, id: &str, revision: u64) -> Result<Option<Key>> {
    let keys = txn.open_table(KEYS)?;
    let Some(row) = keys.get(id)? else {
        return Ok(None);
    };
    let key: Key = serde_json::from_slice(row.value())?;
    Ok((key.revision == revision && key.active(now())).then_some(key))
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(path)?;
        let db = Database::builder().set_cache_size(8 << 20).create(path)?;
        let txn = db.begin_write()?;
        for t in [CHANGES, EVENTS, NODES, PENDING, HISTORY, HEADS] {
            txn.open_table(t)?;
        }
        // Older Controls kept revoked grants. Only purge explicit revocations,
        // including after a downgrade, without writing duplicate audit events.
        let mut revoked = HashSet::new();
        for row in txn.open_table(KEYS)?.extract_if(.., |_, bytes| {
            serde_json::from_slice::<Key>(bytes).is_ok_and(|k| k.revoked_at.is_some())
        })? {
            revoked.insert(row?.0.value().to_owned());
        }
        {
            let mut sessions = txn.open_table(SESSIONS)?;
            if !revoked.is_empty() {
                sessions.retain(|_, (_, key, _)| !revoked.contains(key))?;
            }
        }
        txn.commit()?;
        Ok(Self(db))
    }
    pub fn active_keys(&self) -> Result<Vec<Value>> {
        let txn = self.0.begin_read()?;
        let at = now();
        let mut keys = Vec::new();
        for row in txn.open_table(KEYS)?.iter()?.rev() {
            let key: Key = serde_json::from_slice(row?.1.value())?;
            if key.active(at) {
                keys.push(key.public());
                if keys.len() == 500 {
                    break;
                }
            }
        }
        Ok(keys)
    }
    pub fn save_key(&self, key: &Key, previous: Option<u64>, actor: &str) -> ApiResult<()> {
        tokio::task::block_in_place(|| {
            let txn = self.0.begin_write().map_err(internal)?;
            let at = now();
            let name = key.grant.name.to_lowercase();
            let (action, check_name) = if let Some(revision) = previous {
                let old = current(&txn, &key.id, revision)
                    .map_err(internal)?
                    .ok_or_else(stale_key)?;
                ("key.updated", old.grant.name.trim().to_lowercase() != name)
            } else {
                ("key.created", true)
            };
            if !key.active(at) {
                return Err(super::bad("授权范围、角色或有效期不合法"));
            }
            {
                let mut keys = txn.open_table(KEYS).map_err(internal)?;
                if check_name {
                    // Check every live grant, independent of the console's list limit.
                    for entry in keys.iter().map_err(internal)? {
                        let (id, row) = entry.map_err(internal)?;
                        if id.value() == key.id {
                            if previous.is_none() {
                                return Err(stale_key());
                            }
                            continue;
                        }
                        let other: Key = serde_json::from_slice(row.value()).map_err(internal)?;
                        if other.active(at) && other.grant.name.trim().to_lowercase() == name {
                            return Err(Answer::error(409, "已有同名有效密钥"));
                        }
                    }
                }
                let data = serde_json::to_vec(key).map_err(internal)?;
                keys.insert(key.id.as_str(), data.as_slice())
                    .map_err(internal)?;
            }
            record_event(&txn, &key.id, action, actor, "", at).map_err(internal)?;
            txn.commit().map_err(internal)
        })
    }
    pub fn revoke_key(&self, key_id: &str, actor: &str) -> Result<Option<Key>> {
        tokio::task::block_in_place(|| -> Result<_> {
            let txn = self.0.begin_write()?;
            let mut key: Key = match txn.open_table(KEYS)?.remove(key_id)? {
                Some(row) => serde_json::from_slice(row.value())?,
                None => return Ok(None),
            };
            txn.open_table(SESSIONS)?
                .retain(|_, (_, key, _)| key != key_id)?;
            let at = now();
            key.revoked_at = Some(at);
            record_event(&txn, key_id, "key.revoked", actor, "", at)?;
            txn.commit()?;
            Ok(Some(key))
        })
    }
    pub fn session(&self, id: &str) -> Result<Option<(String, String, u64)>> {
        let txn = self.0.begin_read()?;
        let table = txn.open_table(SESSIONS)?;
        Ok(table.get(id)?.and_then(|row| {
            let (until, key, digest) = row.value();
            (until > now()).then(|| (key.to_owned(), digest.to_owned(), until))
        }))
    }
    // A delayed renewal must never recreate a session that has been signed out.
    pub fn renew_session(&self, id: &str, previous: u64, until: u64) -> Result<bool> {
        tokio::task::block_in_place(|| {
            let txn = self.0.begin_write()?;
            {
                let mut table = txn.open_table(SESSIONS)?;
                let Some(row) = table.get(id)? else {
                    return Ok(false);
                };
                let (expiry, key, digest) = row.value();
                if expiry != previous || expiry <= now() || until <= expiry {
                    return Ok(false);
                }
                let (key, digest) = (key.to_owned(), digest.to_owned());
                drop(row);
                table.insert(id, (until, key.as_str(), digest.as_str()))?;
            }
            txn.commit()?;
            Ok(true)
        })
    }
    pub fn set_session(&self, id: &str, login: Option<(u64, &str, &str)>) -> Result<bool> {
        tokio::task::block_in_place(|| -> Result<_> {
            let txn = self.0.begin_write()?;
            {
                let mut table = txn.open_table(SESSIONS)?;
                if let Some(record @ (until, key, _)) = login {
                    let at = now();
                    // Revocation can win the write lock after login authentication.
                    if until <= at || (key != "owner" && txn.open_table(KEYS)?.get(key)?.is_none())
                    {
                        return Ok(false);
                    }
                    table.retain(|_, (until, _, _)| until > at)?;
                    table.insert(id, record)?;
                } else if table.remove(id)?.is_none() {
                    return Ok(true);
                }
            }
            txn.commit()?;
            Ok(true)
        })
    }
    pub fn get<T: DeserializeOwned>(&self, table: Table, key: &str) -> Result<Option<T>> {
        let txn = self.0.begin_read()?;
        let t = txn.open_table(table)?;
        Ok(t.get(key)?
            .map(|v| serde_json::from_slice(v.value()))
            .transpose()?)
    }
    pub fn recent<T: DeserializeOwned>(&self, table: Table, max: usize) -> Result<Vec<T>> {
        let txn = self.0.begin_read()?;
        let t = txn.open_table(table)?;
        t.iter()?
            .rev()
            .take(max)
            .map(|entry| {
                let (_, v) = entry?;
                Ok(serde_json::from_slice(v.value())?)
            })
            .collect()
    }
    // A small history index keeps the common list and rollback queries independent
    // of the size of TOML documents. The latest successful release is per node.
    pub fn release(
        &self,
        r: &super::changes::Release,
        actor: &str,
        grant: Option<&Key>,
    ) -> Result<bool> {
        let key = r.id.as_str();
        let data = serde_json::to_vec(r)?;
        let view = serde_json::to_vec(&r.view())?;
        let ref_id = serde_json::to_vec(key)?;
        let node = r.node.as_str();
        tokio::task::block_in_place(|| -> Result<bool> {
            let txn = self.0.begin_write()?;
            if let Some(k) = grant
                && !k.owner()
                && current(&txn, &k.id, k.revision)?.is_none()
            {
                return Ok(false);
            }
            txn.open_table(CHANGES)?.insert(key, data.as_slice())?;
            txn.open_table(HISTORY)?.insert(key, view.as_slice())?;
            match r.status.as_str() {
                "applying" => {
                    txn.open_table(PENDING)?.insert(node, ref_id.as_slice())?;
                }
                "applied" | "failed" | "conflict" => {
                    if r.status == "applied" {
                        txn.open_table(HEADS)?.insert(node, ref_id.as_slice())?;
                    }
                    txn.open_table(PENDING)?.remove(node)?;
                }
                _ => {}
            }
            record_event(
                &txn,
                key,
                &format!("change.{}", r.status),
                actor,
                node,
                now(),
            )?;
            txn.commit()?;
            Ok(true)
        })
    }
    pub fn record(
        &self,
        table: Table,
        key: &str,
        value: &impl Serialize,
        audit: Option<(&str, &str, &str)>,
    ) -> Result<()> {
        let data = serde_json::to_vec(value)?;
        // The manager uses a multi-thread Tokio runtime. Never block the proxy or a node heartbeat on fsync.
        tokio::task::block_in_place(|| -> Result<()> {
            let txn = self.0.begin_write()?;
            txn.open_table(table)?.insert(key, data.as_slice())?;
            if let Some((action, actor, node)) = audit {
                record_event(&txn, key, action, actor, node, now())?;
            }
            txn.commit()?;
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn revoked_keys_and_sessions_are_removed_together() -> Result<()> {
        let path = std::env::temp_dir().join(format!("xabcio-{}.redb", id()));
        let db = Store::open(&path)?;
        let grant = |id: &str| {
            json!({
                "id": id, "digest": "digest", "created_at": 1,
                "grant": {"name": id, "role": "viewer", "nodes": ["alpha"], "domains": ["*"]}
            })
        };
        let until = now() + 3600;
        for key in ["live", "legacy", "remove"] {
            db.record(KEYS, key, &grant(key), Some(("key.created", "owner", "")))?;
            assert!(db.set_session(key, Some((until, key, "digest")))?);
        }
        let mut old = grant("legacy");
        old["revoked_at"] = json!(now());
        db.record(KEYS, "legacy", &old, Some(("key.revoked", "owner", "")))?;
        drop(db);

        let db = Store::open(&path)?;
        assert!(db.session("live")?.is_some());
        assert!(db.session("remove")?.is_some());
        assert!(db.revoke_key("remove", "owner")?.is_some());
        // A login authenticated before revocation must not recreate a session afterwards.
        assert!(!db.set_session("late", Some((until, "remove", "digest")))?);
        for key in ["remove", "legacy"] {
            assert!(db.get::<Key>(KEYS, key)?.is_none());
            assert!(db.session(key)?.is_none());
            assert!(db.revoke_key(key, "owner")?.is_none());
        }
        assert_eq!(db.recent::<Value>(EVENTS, 10)?.len(), 5);
        assert!(db.session("live")?.is_some());
        assert!(db.session("late")?.is_none());
        drop(db);
        std::fs::remove_file(path)?;
        Ok(())
    }

    #[test]
    fn expired_keys_do_not_hide_older_active_keys() -> Result<()> {
        let path = std::env::temp_dir().join(format!("xabcio-{}.redb", id()));
        let db = Store::open(&path)?;
        let txn = db.0.begin_write()?;
        {
            let mut keys = txn.open_table(KEYS)?;
            for i in 0..=500 {
                let id = format!("{i:03}");
                let data = serde_json::to_vec(&json!({
                    "id": id, "digest": "", "created_at": 1,
                    "grant": {"name": id, "role": "viewer", "nodes": [], "domains": [],
                              "expires_at": (i > 0).then_some(now())}
                }))?;
                keys.insert(id.as_str(), data.as_slice())?;
            }
        }
        txn.commit()?;
        drop(db);
        let db = Store::open(&path)?;
        let active = db.active_keys()?;
        assert_eq!(active.len(), 1);
        assert_eq!(active[0]["id"], "000");
        assert!(db.get::<Key>(KEYS, "500")?.is_some());
        drop(db);
        std::fs::remove_file(path)?;
        Ok(())
    }
}
