//! Small, bounded records. Configuration transitions and their audit events
//! share one redb commit. Live counters are never persisted here.
use crate::wire::{Result, now};
use redb::{Database, ReadableDatabase, ReadableTable, TableDefinition};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::json;
use std::{fs::OpenOptions, os::unix::fs::OpenOptionsExt, path::Path};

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
        for t in [KEYS, CHANGES, EVENTS, NODES, PENDING, HISTORY, HEADS] {
            txn.open_table(t)?;
        }
        txn.open_table(SESSIONS)?;
        txn.commit()?;
        Ok(Self(db))
    }
    pub fn session(&self, id: &str) -> Result<Option<(String, String)>> {
        let txn = self.0.begin_read()?;
        let table = txn.open_table(SESSIONS)?;
        Ok(table.get(id)?.and_then(|row| {
            let (until, key, digest) = row.value();
            (until > now()).then(|| (key.to_owned(), digest.to_owned()))
        }))
    }
    pub fn set_session(&self, id: &str, login: Option<(u64, &str, &str)>) -> Result<()> {
        tokio::task::block_in_place(|| -> Result<()> {
            let txn = self.0.begin_write()?;
            {
                let mut table = txn.open_table(SESSIONS)?;
                if let Some(record) = login {
                    let at = now();
                    table.retain(|_, (until, _, _)| until > at)?;
                    table.insert(id, record)?;
                } else if table.remove(id)?.is_none() {
                    return Ok(());
                }
            }
            txn.commit()?;
            Ok(())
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
