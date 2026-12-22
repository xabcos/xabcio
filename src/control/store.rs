//! Small, bounded records. Configuration transitions and their audit events
//! share one redb commit. Live counters are never persisted here.
use super::auth::Key;
use crate::wire::{Result, now};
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
pub struct Store(Database);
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
            let event = serde_json::to_vec(
                &json!({"id":key_id,"action":"key.revoked","actor":actor,"node":"","at":at}),
            )?;
            txn.open_table(EVENTS)?
                .insert(id().as_str(), event.as_slice())?;
            txn.commit()?;
            Ok(Some(key))
        })
    }
    pub fn session(&self, id: &str) -> Result<Option<(String, String)>> {
        let txn = self.0.begin_read()?;
        let table = txn.open_table(SESSIONS)?;
        Ok(table.get(id)?.and_then(|row| {
            let (until, key, digest) = row.value();
            (until > now()).then(|| (key.to_owned(), digest.to_owned()))
        }))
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
    pub fn release(&self, r: &super::changes::Release, actor: &str) -> Result<()> {
        let key = r.id.as_str();
        let data = serde_json::to_vec(r)?;
        let view = serde_json::to_vec(&r.view())?;
        let ref_id = serde_json::to_vec(key)?;
        let node = r.node.as_str();
        let event = serde_json::to_vec(
            &json!({"id":key,"action":format!("change.{}",r.status),"actor":actor,"node":node,"at":now()}),
        )?;
        tokio::task::block_in_place(|| -> Result<()> {
            let txn = self.0.begin_write()?;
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
            txn.open_table(EVENTS)?
                .insert(id().as_str(), event.as_slice())?;
            txn.commit()?;
            Ok(())
        })
    }
    pub fn record(
        &self,
        table: Table,
        key: &str,
        value: &impl Serialize,
        action: &str,
        actor: &str,
        node: &str,
    ) -> Result<()> {
        let data = serde_json::to_vec(value)?;
        let event = serde_json::to_vec(
            &json!({"id":key,"action":action,"actor":actor,"node":node,"at":now()}),
        )?;
        // The manager uses a multi-thread Tokio runtime. Never block the proxy or a node heartbeat on fsync.
        tokio::task::block_in_place(|| -> Result<()> {
            let txn = self.0.begin_write()?;
            txn.open_table(table)?.insert(key, data.as_slice())?;
            if !action.is_empty() {
                txn.open_table(EVENTS)?
                    .insert(id().as_str(), event.as_slice())?;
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
            db.record(KEYS, key, &grant(key), "key.created", "owner", "")?;
            assert!(db.set_session(key, Some((until, key, "digest")))?);
        }
        let mut old = grant("legacy");
        old["revoked_at"] = json!(now());
        db.record(KEYS, "legacy", &old, "key.revoked", "owner", "")?;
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
