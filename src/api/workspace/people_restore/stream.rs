//! A normal edit appends a V1 update to the workspace's Redis stream. Check the
//! stream and append the whole prepared batch in a single Redis execution. The
//! HTTP client supplies neither Redis commands nor update bytes.
use crate::state::AppState;
use collab::core::origin::CollabOrigin;
use collab_entity::CollabType;
use collab_stream::model::UpdateStreamMessage;
use redis::{Arg, Cmd};
use std::collections::HashSet;
use uuid::Uuid;
use wiki_collaborate::ws2::WorkspaceCollabInstanceCache;
use wiki_proto::{Rid, UpdateFlags};

const MAX_ROWS: usize = 1149;
const MAX_UPDATE_BYTES: usize = 8 * 1024 * 1024;
const INVALID: &str = "invalid people update batch";
const UNAVAILABLE: &str = "workspace update stream unavailable";

// Redis 7 keeps last-generated-id even when a snapshot trims the entire
// stream. Include trimming and deletion metadata, not just the last entry.
// An absent stream is distinct from an existing empty stream.
const MARKER: &str = r#"
local key = KEYS[1]
local version = 'absent'
if redis.call('EXISTS', key) ~= 0 then
  local info = redis.call('XINFO', 'STREAM', key)
  local fields = {}
  for i = 1, #info, 2 do fields[info[i]] = info[i+1] end
  version = table.concat({
    fields['last-generated-id'], fields['entries-added'], fields['length'],
    fields['max-deleted-entry-id'], fields['recorded-first-entry-id']
  }, '/', 1, 5)
end
"#;

// Each XADD has '*' and five field/value pairs from prepare_command. Validate
// before the first append. Redis scripts exclude competing commands, but a
// script error cannot roll back earlier writes. Never retry an unknown result.
const APPLY: &str = r#"
if version ~= ARGV[1] then return {} end
local seq = tonumber(string.match(version, '^%d+%-(%d+)/')) or 0
if seq + (#ARGV - 2) / 11 >= 65535 then return {} end
-- Redis and Cloud share Kit's clock. Dropping a Redis future cannot cancel
-- a queued EVAL. Refuse late commands and clocks outside the dispatch window.
local now = redis.call('TIME')
local ms = tonumber(now[1]) * 1000 + math.floor(tonumber(now[2]) / 1000)
local deadline = tonumber(ARGV[2])
if not deadline or ms >= deadline or deadline - ms > 3000 then return {} end
local ids = {}
for i = 3, #ARGV, 11 do
  ids[#ids+1] = redis.call('XADD', key, unpack(ARGV, i, i+10))
end
return ids
"#;

// The snapshot worker trims persisted messages. An empty stream may still
// have a nonzero last-generated-id, which must remain in the version guard.
pub(super) fn quiet(marker: &str) -> bool {
  if marker == "absent" {
    return true;
  }
  let mut fields = marker.split('/');
  let valid_id = |s: &str| s.parse::<Rid>().is_ok_and(|id| id.to_string() == s);
  fields.next().is_some_and(valid_id)
    && fields
      .next()
      .is_some_and(|s| s.parse::<u64>().is_ok_and(|n| n.to_string() == s))
    && fields.next() == Some("0")
    && fields.next().is_some_and(valid_id)
    && fields.next() == Some("0-0")
    && fields.next().is_none()
}

fn marker_command(workspace: Uuid) -> Cmd {
  let mut cmd = redis::cmd("EVAL_RO");
  cmd
    .arg(format!("{MARKER}\nreturn version"))
    .arg(1)
    .arg(UpdateStreamMessage::stream_key(&workspace));
  cmd
}

pub(super) async fn version(state: &AppState, workspace: Uuid) -> Result<String, &'static str> {
  marker_command(workspace)
    .query_async(&mut state.redis_connection_manager.clone())
    .await
    .map_err(|_| UNAVAILABLE)
}

// A different process may have published the latest edit before our local
// observer received it. Force the normal cache to replay through that time.
pub(super) fn observe(state: &AppState, id: Uuid, marker: &str) -> Result<(), &'static str> {
  if marker != "absent" {
    let (id_str, _) = marker.split_once('/').ok_or(UNAVAILABLE)?;
    let last = id_str.parse::<Rid>().map_err(|_| UNAVAILABLE)?;
    state.collab_cache.mark_as_dirty(id, last.timestamp.into());
  }
  Ok(())
}

fn guarded_command(
  workspace: Uuid,
  expected: &str,
  updates: &[(Uuid, Vec<u8>, usize)],
) -> Result<Cmd, &'static str> {
  if updates.is_empty() || updates.len() > MAX_ROWS || workspace.is_nil() {
    return Err(INVALID);
  }
  // Allow 3s to enter Redis, shorter than the enclosing 5s lock window.
  let deadline = std::time::UNIX_EPOCH
    .elapsed()
    .map_err(|_| UNAVAILABLE)?
    .as_millis() as u64
    + 3000;
  let key = UpdateStreamMessage::stream_key(&workspace);
  let mut cmd = redis::cmd("EVAL");
  cmd
    .arg(format!("{MARKER}{APPLY}"))
    .arg(1)
    .arg(&key)
    .arg(expected)
    .arg(deadline);
  let mut seen = HashSet::new();
  let mut budget = MAX_UPDATE_BYTES;
  for (id, delta, cells) in updates {
    if *cells == 0 || delta.is_empty() || id.is_nil() || *id == workspace || !seen.insert(*id) {
      return Err(INVALID);
    }
    budget = budget.checked_sub(delta.len()).ok_or(INVALID)?;
    let append = UpdateStreamMessage::prepare_command(
      &key,
      id,
      CollabType::DatabaseRow,
      &CollabOrigin::Server,
      delta.clone(),
      UpdateFlags::Lib0v1.into(),
    );
    let mut args = append.args_iter();
    if args.len() != 13
      || !matches!(args.next(), Some(Arg::Simple(b"XADD")))
      || !matches!(args.next(), Some(Arg::Simple(k)) if k == key.as_bytes())
    {
      return Err(INVALID);
    }
    for arg in args {
      let Arg::Simple(value) = arg else {
        return Err(INVALID);
      };
      cmd.arg(value);
    }
  }
  Ok(cmd)
}

pub(super) async fn warm(state: &AppState, workspace: Uuid) -> Result<(), &'static str> {
  // Like PublishUpdate, this starts (or reuses) the workspace actor even if
  // no browser is connected. Its stream observer drives fan-out and snapshots.
  state
    .ws_server
    .get_folder(workspace)
    .await
    .map_err(|_| UNAVAILABLE)?;
  Ok(())
}

pub(super) async fn publish(
  state: &AppState,
  workspace: Uuid,
  expected: &str,
  updates: &[(Uuid, Vec<u8>, usize)],
) -> Result<(), &'static str> {
  let cmd = guarded_command(workspace, expected, updates)?;
  let ids: Vec<String> = cmd
    .query_async(&mut state.redis_connection_manager.clone())
    .await
    .map_err(|_| UNAVAILABLE)?;
  if ids.len() != updates.len() {
    return Err("workspace changed since backup");
  }
  for ((id, _, _), raw) in updates.iter().zip(ids) {
    let rid = raw.parse::<Rid>().map_err(|_| UNAVAILABLE)?;
    state.collab_cache.mark_as_dirty(*id, rid.timestamp.into());
  }
  Ok(())
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn quiet_requires_no_untrimmed_entries() {
    assert!(quiet("absent"));
    assert!(quiet("0-0/0/0/0-0/0-0"));
    assert!(quiet("123-42/1149/0/123-20/0-0"));
    assert!(!quiet("123-42/1149/1/123-20/123-42"));
    assert!(!quiet("123-42/1149/0/123-20/123-42"));
    assert!(!quiet("123-42/1149/0"));
    assert!(!quiet("x/1149/0/123-20/0-0"));
    assert!(!quiet("123-42/1149/0/123-20/0-0/"));
  }

  #[test]
  fn rejects_empty_duplicate_and_over_limit_batches() {
    let ws = Uuid::new_v4();
    let one = (Uuid::new_v4(), vec![1], 1);
    assert!(guarded_command(ws, "absent", &[]).is_err());
    assert!(guarded_command(ws, "absent", &[one.clone(), one.clone()]).is_err());
    assert!(guarded_command(ws, "absent", &vec![one; MAX_ROWS + 1]).is_err());
    assert!(guarded_command(ws, "absent", &[(ws, vec![1], 1)]).is_err());
    assert!(guarded_command(ws, "absent", &[(Uuid::new_v4(), vec![], 1)]).is_err());
  }

  #[test]
  fn preserves_standard_stream_codec_including_binary_deltas() {
    let ws = Uuid::new_v4();
    let id = Uuid::new_v4();
    let delta = vec![0, 1, 255, 0];
    let cmd = guarded_command(ws, "absent", &[(id, delta.clone(), 1)]).unwrap();
    let args: Vec<_> = cmd
      .args_iter()
      .map(|arg| match arg {
        Arg::Simple(v) => v,
        Arg::Cursor => panic!("unexpected cursor"),
      })
      .collect();
    assert_eq!(args.len(), 17);
    assert_eq!(args[3], UpdateStreamMessage::stream_key(&ws).as_bytes());
    assert_eq!(args[4], b"absent");
    assert_eq!(args[6], b"*");
    assert_eq!(args[7], b"oid");
    assert_eq!(args[8], id.as_bytes());
    assert_eq!(args[9], b"ct");
    assert_eq!(args[10], b"4");
    assert_eq!(args[11], b"sender");
    assert_eq!(args[12], b"server");
    assert_eq!(args[13], b"data");
    assert_eq!(args[14], delta);
    assert_eq!(args[15], b"flags");
    assert_eq!(args[16], b"0");
  }

  #[tokio::test]
  #[ignore = "requires an isolated Redis 7 Unix socket in WIKI_PEOPLE_REDIS_SOCKET"]
  async fn competing_batches_and_delayed_dispatch() {
    use collab_stream::{
      metrics::CollabStreamMetrics,
      stream_router::{StreamRouter, StreamRouterOptions},
    };
    use futures_util::StreamExt;
    use std::{sync::Arc, time::Duration};
    let socket = std::env::var("WIKI_PEOPLE_REDIS_SOCKET").unwrap();
    assert!(std::path::Path::new(&socket).is_absolute());
    let client = redis::Client::open(format!("redis+unix://{socket}")).unwrap();
    let mut conn = client.get_multiplexed_async_connection().await.unwrap();
    let ws = Uuid::new_v4();
    let key = UpdateStreamMessage::stream_key(&ws);
    let before: String = marker_command(ws).query_async(&mut conn).await.unwrap();
    assert_eq!(before, "absent");
    let rows = (0..MAX_ROWS)
      .map(|n| (Uuid::new_v4(), vec![0, 255, (n >> 8) as u8, n as u8, 0], 1))
      .collect::<Vec<_>>();
    let late = guarded_command(ws, &before, &rows).unwrap();
    tokio::time::sleep(Duration::from_millis(3050)).await;
    let expired: Vec<String> = late.query_async(&mut conn).await.unwrap();
    assert!(expired.is_empty());
    let router = StreamRouter::with_options(
      &client,
      Arc::new(CollabStreamMetrics::default()),
      StreamRouterOptions {
        worker_count: 1,
        xread_streams: 100,
        xread_count: None,
        xread_block_millis: Some(5000),
      },
    )
    .unwrap();
    let mut msgs = router.observe::<UpdateStreamMessage>(key.clone(), None);
    let command = guarded_command(ws, &before, &rows).unwrap();
    let mut results = futures_util::future::join_all((0..4).map(|_| {
      let mut connection = conn.clone();
      let cmd = &command;
      async move {
        cmd
          .query_async::<Vec<String>>(&mut connection)
          .await
          .unwrap()
      }
    }))
    .await;
    results.sort_by_key(Vec::len);
    let ids = results.pop().unwrap();
    assert!(results.iter().all(Vec::is_empty));
    assert_eq!(ids.len(), rows.len());
    tokio::time::timeout(Duration::from_secs(6), async {
      for (id, expected) in ids.iter().zip(&rows) {
        let got = msgs.next().await.unwrap().unwrap();
        assert_eq!(got.object_id, expected.0);
        assert_eq!(got.update, expected.1);
        assert_eq!(got.sender, CollabOrigin::Server);
        assert_eq!(got.collab_type, CollabType::DatabaseRow);
        assert_eq!(got.update_flags, UpdateFlags::Lib0v1);
        assert_eq!(got.last_message_id, id.parse::<Rid>().unwrap());
      }
    })
    .await
    .unwrap();
    let written: String = marker_command(ws).query_async(&mut conn).await.unwrap();
    assert!(!quiet(&written));
    let removed: i64 = redis::cmd("XTRIM")
      .arg(&key)
      .arg("MAXLEN")
      .arg(0)
      .query_async(&mut conn)
      .await
      .unwrap();
    assert_eq!(removed, MAX_ROWS as i64);
    let trimmed: String = marker_command(ws).query_async(&mut conn).await.unwrap();
    assert!(quiet(&trimmed));
    assert_ne!(trimmed, before);
    let stale: Vec<String> = guarded_command(ws, &before, &rows)
      .unwrap()
      .query_async(&mut conn)
      .await
      .unwrap();
    assert!(stale.is_empty());
  }
}
