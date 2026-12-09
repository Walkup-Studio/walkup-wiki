use std::{
  collections::{HashMap, HashSet},
  time::{Duration, SystemTime, UNIX_EPOCH},
};

use redis::{aio::ConnectionManager, ErrorKind, RedisError, Script};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::directory_source::{DirectoryEntry, DirectorySource, DirectorySourceError};

const DIRECTORY_KEY: &str = "wiki:directory:walkup.studio";
const SYNC_TIMEOUT: Duration = Duration::from_secs(30);
const LEASE_SECONDS: u64 = 60;

#[derive(Clone)]
pub struct DirectoryStore {
  redis: ConnectionManager,
}

pub struct DirectoryStatus {
  pub snapshot: Option<DirectorySnapshot>,
  pub error: Option<DirectorySyncError>,
  pub running: bool,
}

#[derive(Deserialize, Serialize)]
pub struct DirectorySnapshot {
  pub synced_at: u64,
  pub entries: Vec<DirectoryEntry>,
  pub changes: DirectoryChanges,
}

#[derive(Deserialize, Serialize)]
pub struct DirectoryChanges {
  pub added: usize,
  pub updated: usize,
  pub removed: usize,
}

#[derive(Deserialize, Serialize)]
pub enum DirectorySyncError {
  Source(DirectorySourceError),
  TimedOut,
  Interrupted,
}

impl DirectorySyncError {
  pub fn message(&self) -> &'static str {
    match self {
      Self::Source(error) => error.message(),
      Self::TimedOut => "Google Directory did not finish responding in time. Try syncing again.",
      Self::Interrupted => "The previous sync was interrupted. Try syncing again.",
    }
  }
}

impl DirectoryStore {
  pub fn new(redis: ConnectionManager) -> Self {
    Self { redis }
  }

  pub async fn read(&self) -> Result<DirectoryStatus, RedisError> {
    let (snapshot, error, lease): (Option<String>, Option<String>, i64) = Script::new(
      r#"
      local deadline = redis.call('HGET', KEYS[1], 'lease_until')
      local lease = 0
      if deadline then
        lease = tonumber(deadline) > tonumber(redis.call('TIME')[1]) and 1 or -1
      end
      return {redis.call('HGET', KEYS[1], 'snapshot'), redis.call('HGET', KEYS[1], 'error'), lease}
      "#,
    )
    .key(DIRECTORY_KEY)
    .invoke_async(&mut self.redis.clone())
    .await?;

    Ok(DirectoryStatus {
      snapshot: snapshot.as_deref().map(decode).transpose()?,
      error: match lease {
        1 => None,
        -1 => Some(DirectorySyncError::Interrupted),
        _ => error.as_deref().map(decode).transpose()?,
      },
      running: lease == 1,
    })
  }

  pub async fn sync(&self, source: &DirectorySource) -> Result<(), RedisError> {
    let attempt = Uuid::new_v4().to_string();
    let (started, previous): (bool, Option<String>) = Script::new(
      r#"
      local now = tonumber(redis.call('TIME')[1])
      local deadline = tonumber(redis.call('HGET', KEYS[1], 'lease_until') or '0')
      if deadline > now then
        return {0, false}
      end
      redis.call('HSET', KEYS[1], 'attempt', ARGV[1], 'lease_until', now + tonumber(ARGV[2]))
      return {1, redis.call('HGET', KEYS[1], 'snapshot')}
      "#,
    )
    .key(DIRECTORY_KEY)
    .arg(&attempt)
    .arg(LEASE_SECONDS)
    .invoke_async(&mut self.redis.clone())
    .await?;
    if !started {
      return Ok(());
    }

    let previous: Option<DirectorySnapshot> = previous.as_deref().map(decode).transpose()?;
    let (field, value) = match tokio::time::timeout(SYNC_TIMEOUT, source.fetch()).await {
      Ok(Ok(mut entries)) => {
        entries.sort_unstable_by(|a, b| a.email.cmp(&b.email).then_with(|| a.id.cmp(&b.id)));
        let previous_entries = previous.as_ref().map_or(&[][..], |s| s.entries.as_slice());
        let snapshot = DirectorySnapshot {
          synced_at: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| data_error())?
            .as_secs(),
          changes: directory_changes(previous_entries, &entries),
          entries,
        };
        ("snapshot", serde_json::to_string(&snapshot))
      },
      Ok(Err(error)) => (
        "error",
        serde_json::to_string(&DirectorySyncError::Source(error)),
      ),
      Err(_) => (
        "error",
        serde_json::to_string(&DirectorySyncError::TimedOut),
      ),
    };

    // Only the current lease holder can publish. A failed run records an error while preserving
    // the complete previous snapshot. Both fields and the lease change in one Redis operation.
    Script::new(
      r#"
      if redis.call('HGET', KEYS[1], 'attempt') ~= ARGV[1] then
        return
      end
      if tonumber(redis.call('HGET', KEYS[1], 'lease_until')) <= tonumber(redis.call('TIME')[1]) then
        return
      end
      redis.call('HSET', KEYS[1], ARGV[2], ARGV[3])
      redis.call('HDEL', KEYS[1], 'attempt', 'lease_until')
      if ARGV[2] == 'snapshot' then
        redis.call('HDEL', KEYS[1], 'error')
      end
      "#,
    )
    .key(DIRECTORY_KEY)
    .arg(attempt)
    .arg(field)
    .arg(value.map_err(|_| data_error())?)
    .invoke_async(&mut self.redis.clone())
    .await
  }
}

fn directory_changes(previous: &[DirectoryEntry], current: &[DirectoryEntry]) -> DirectoryChanges {
  let previous_by_id: HashMap<_, _> = previous.iter().map(|entry| (&entry.id, entry)).collect();
  let current_ids: HashSet<_> = current.iter().map(|entry| &entry.id).collect();
  let mut changes = DirectoryChanges {
    added: 0,
    updated: 0,
    removed: previous
      .iter()
      .filter(|entry| !current_ids.contains(&entry.id))
      .count(),
  };
  for entry in current {
    match previous_by_id.get(&entry.id) {
      None => changes.added += 1,
      Some(old) if *old != entry => changes.updated += 1,
      Some(_) => {},
    }
  }
  changes
}

fn decode<T: serde::de::DeserializeOwned>(value: &str) -> Result<T, RedisError> {
  serde_json::from_str(value).map_err(|_| data_error())
}

fn data_error() -> RedisError {
  RedisError::from((ErrorKind::TypeError, "Invalid Wiki Directory preview data"))
}
