//! One private, operator-pinned plan. No object IDs, patches or names come from HTTP.
mod native;
mod stream;
#[cfg(test)]
mod tests;

use super::directory;
use crate::{biz::authentication::jwt::UserUuid, state::AppState};
use actix_web::{
  dev::HttpServiceFactory, http::header::CACHE_CONTROL, middleware::DefaultHeaders, web,
};
use app_error::{AppError, ErrorCode};
use collab::entity::EncoderVersion;
use collab_entity::CollabType;
use database_entity::dto::QueryCollab;
use futures_util::{stream::iter, StreamExt, TryStreamExt};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use shared_entity::response::{AppResponse, AppResponseError, JsonAppResponse};
use sqlx::PgConnection;
use std::{
  collections::{BTreeMap, BTreeSet},
  path::Path,
};
use tokio::io::AsyncReadExt;
use uuid::Uuid;

type Result<T> = std::result::Result<T, AppResponseError>;
type Fields = BTreeMap<Uuid, BTreeMap<String, String>>;
type Updates = Vec<(Uuid, Vec<u8>, usize)>;
const FORMAT: &str = "wiki-people-backup-v1";
const PLAN_PATH: &str = "WIKI_PEOPLE_PLAN_FILE";
const PLAN_HASH: &str = "WIKI_PEOPLE_PLAN_SHA256";

pub(super) fn resource() -> impl HttpServiceFactory {
  web::scope("/{workspace_id}/people-restore")
    .wrap(DefaultHeaders::new().add((CACHE_CONTROL, "private, no-store")))
    .route("/backup", web::get().to(backup))
    .route("/apply", web::post().to(apply))
}

pub(super) fn configured() -> bool {
  std::env::var(PLAN_PATH).is_ok_and(|v| Path::new(&v).is_absolute())
    && std::env::var(PLAN_HASH).is_ok_and(|v| is_hash(&v))
}

fn is_hash(s: &str) -> bool {
  s.len() == 64
    && s
      .bytes()
      .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn denied() -> AppResponseError {
  AppError::NotEnoughPermissions.into()
}

fn unavailable() -> AppResponseError {
  AppResponseError::new(
    ErrorCode::ServiceTemporaryUnavailable,
    "People restoration unavailable. Check the private plan, Directory and workspace.",
  )
}

fn changed() -> AppResponseError {
  AppResponseError::new(
    ErrorCode::InvalidRequest,
    "The workspace or people fields changed. Check the current data and take a fresh backup.",
  )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RowPlan {
  db: Uuid,
  view: Uuid,
  page: String,
  index: usize,
  fields: BTreeMap<String, Vec<String>>,
  #[serde(default)]
  unnamed: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Plan {
  workspace_id: Uuid,
  // Stable Google ID -> reviewed display label. No IDs are written to Wiki.
  staff: BTreeMap<String, String>,
  rows: BTreeMap<Uuid, RowPlan>,
  #[serde(default)]
  field_ids: Option<Fields>,
}

impl Plan {
  fn queries(&self, workspace: Uuid) -> Result<Vec<QueryCollab>> {
    let mut dbs = BTreeSet::new();
    let mut names = BTreeSet::new();
    let mut pages = BTreeSet::new();
    let mut cells = 0;
    let mut labels = 0;
    let staff: BTreeSet<_> = self.staff.values().collect();
    let mut matched = 0;
    if self.workspace_id != workspace || self.rows.len() != 1149 || self.staff.len() != 18 {
      return Err(unavailable());
    }
    for (id, r) in &self.rows {
      if id.is_nil()
        || r.db.is_nil()
        || r.view.is_nil()
        || r.fields.is_empty()
        || r.page.len() != 32
        || !r.page.bytes().all(|b| b.is_ascii_hexdigit())
        || !pages.insert(&r.page)
      {
        return Err(unavailable());
      }
      dbs.insert(r.db);
      for (field, people) in &r.fields {
        if field.trim().is_empty() || people.is_empty() {
          return Err(unavailable());
        }
        cells += 1;
        for name in people {
          if name.trim().is_empty() || name.chars().any(char::is_control) {
            return Err(unavailable());
          }
          labels += 1;
          matched += usize::from(staff.contains(name));
          names.insert(name);
        }
      }
    }
    if dbs.len() != 54
      || dbs.iter().any(|db| self.rows.contains_key(db))
      || cells != 1572
      || labels != 3199
      || matched != 1823
      || !self.staff.values().all(|n| names.remove(n))
      || names.len() != 22
    {
      return Err(unavailable());
    }
    Ok(
      dbs
        .into_iter()
        .map(|id| QueryCollab::new(id, CollabType::Database))
        .chain(
          self
            .rows
            .keys()
            .map(|id| QueryCollab::new(*id, CollabType::DatabaseRow)),
        )
        .collect(),
    )
  }

  async fn check_roster(&self) -> Result<()> {
    let file = std::env::var("WIKI_DIRECTORY_SNAPSHOT_FILE").map_err(|_| unavailable())?;
    let roster = directory::read_snapshot(Path::new(&file)).await?;
    self.validate_roster(&roster, chrono::Utc::now().timestamp())
  }

  fn validate_roster(&self, roster: &directory::Snapshot, now: i64) -> Result<()> {
    if now - roster.synced_at > 3600
      || !self.staff.iter().all(|(id, name)| {
        roster
          .entries
          .iter()
          .any(|e| e.id == *id && e.name == *name && !e.suspended && !e.archived)
      })
    {
      return Err(unavailable());
    }
    Ok(())
  }
}

async fn load_plan() -> Result<(Plan, String)> {
  let hash = std::env::var(PLAN_HASH).map_err(|_| denied())?;
  let path = std::env::var(PLAN_PATH).map_err(|_| denied())?;
  let mut bytes = Vec::new();
  let f = tokio::fs::File::open(path)
    .await
    .map_err(|_| unavailable())?;
  if !f.metadata().await.map_err(|_| unavailable())?.is_file() {
    return Err(unavailable());
  }
  f.take(2_097_153)
    .read_to_end(&mut bytes)
    .await
    .map_err(|_| unavailable())?;
  if bytes.len() > 2_097_152 || format!("{:x}", Sha256::digest(&bytes)) != hash {
    return Err(unavailable());
  }
  Ok((
    serde_json::from_slice(&bytes).map_err(|_| unavailable())?,
    hash,
  ))
}

#[derive(Clone, Copy)]
struct Owner {
  uid: i64,
  uuid: Uuid,
  ws: Uuid,
}

impl Owner {
  async fn resolve(user: UserUuid, ws: Uuid, state: &AppState) -> Result<Self> {
    if !configured()
      || !directory::enabled_for(
        ws,
        *user,
        std::env::var("WIKI_DIRECTORY_WORKSPACE_ID").ok().as_deref(),
        std::env::var("WIKI_DIRECTORY_OWNER_ID").ok().as_deref(),
      )
    {
      return Err(denied());
    }
    let uid = state
      .user_cache
      .get_user_uid(&user)
      .await
      .map_err(|_| denied())?;
    let owner = Self {
      uid,
      uuid: *user,
      ws,
    };
    let mut db = state.pg_pool.acquire().await.map_err(|_| unavailable())?;
    owner.check(&mut db).await?;
    Ok(owner)
  }

  async fn check(&self, db: &mut PgConnection) -> Result<()> {
    let allowed = sqlx::query_scalar::<_, bool>(
      r#"
      SELECT EXISTS (
       SELECT 1 FROM af_workspace w JOIN af_user u ON w.owner_uid=u.uid
       WHERE w.workspace_id=$1 AND w.owner_uid=$2 AND u.uuid=$3 AND u.deleted_at IS NULL
         AND w.deleted_at IS NULL AND w.is_initialized
         AND (SELECT count(*) FROM af_workspace_member WHERE workspace_id=$1)=1
         AND EXISTS(SELECT 1 FROM af_workspace_member WHERE workspace_id=$1 AND uid=$2 AND role_id=1)
         AND NOT EXISTS(SELECT 1 FROM af_workspace_invitation WHERE workspace_id=$1 AND status=0)
         AND NOT EXISTS(SELECT 1 FROM af_workspace_invite_code WHERE workspace_id=$1 AND (expires_at IS NULL OR expires_at>now()))
         AND NOT EXISTS(SELECT 1 FROM af_published_collab WHERE workspace_id=$1 AND unpublished_at IS NULL)
      )"#,
    )
    .bind(self.ws)
    .bind(self.uid)
    .bind(self.uuid)
    .fetch_one(db)
    .await
    .map_err(|_| unavailable())?;
    if !allowed {
      return Err(denied());
    }
    Ok(())
  }
}

// Keep a storage revision for every source. A snapshot flush, deletion or
// replacement during collection must force a fresh read, even on stream trim.
async fn versions(
  db: &mut PgConnection,
  ws: Uuid,
  ids: &[Uuid],
  lock: bool,
) -> Result<Vec<(Uuid, String)>> {
  let sql = "SELECT oid,xmin::text FROM af_collab
             WHERE workspace_id=$1 AND oid=ANY($2) AND deleted_at IS NULL ORDER BY oid";
  let sql = if lock {
    format!("{sql} FOR SHARE NOWAIT")
  } else {
    sql.to_owned()
  };
  let stamps = sqlx::query_as::<_, (Uuid, String)>(&sql)
    .bind(ws)
    .bind(ids)
    .fetch_all(db)
    .await
    .map_err(|_| unavailable())?;
  if stamps.len() != ids.len() || !stamps.iter().map(|s| s.0).eq(ids.iter().copied()) {
    return Err(changed());
  }
  Ok(stamps)
}

#[derive(Serialize)]
struct Record {
  object_id: Uuid,
  collab_type: CollabType,
  doc_state: Vec<u8>,
  state_vector: Vec<u8>,
}

async fn collect(
  state: &AppState,
  owner: Owner,
  queries: &[QueryCollab],
  marker: &str,
) -> Result<Vec<Record>> {
  let cache = &state.collab_cache;
  for id in queries.iter().map(|q| q.object_id).chain([owner.ws]) {
    stream::observe(state, id, marker).map_err(|_| unavailable())?;
  }
  cache
    .enforce_existing_collabs(&owner.ws, owner.uid, queries)
    .await
    .map_err(|_| denied())?;
  let mut reads = iter(queries)
    .map(|q| async move {
      let value = cache
        .verified_snapshot(&owner.ws, q.clone())
        .await
        .map_err(|_| unavailable())?;
      if value.version != EncoderVersion::V1 || value.doc_state.is_empty() {
        return Err(unavailable());
      }
      Ok(Record {
        object_id: q.object_id,
        collab_type: q.collab_type,
        doc_state: value.doc_state.to_vec(),
        state_vector: value.state_vector.to_vec(),
      })
    })
    .buffered(8);
  let mut records = Vec::with_capacity(queries.len());
  let mut size = 0;
  while let Some(record) = reads.try_next().await? {
    size += record.doc_state.len() + record.state_vector.len();
    if size > 16 * 1024 * 1024 {
      return Err(unavailable());
    }
    records.push(record);
  }
  Ok(records)
}

#[derive(Serialize)]
struct Backup {
  format: &'static str,
  workspace_id: Uuid,
  plan_sha256: String,
  snapshot_sha256: String,
  databases: usize,
  rows: usize,
  cells: usize,
  matched_accounts: usize,
  historical_names: usize,
  remaining_cells: usize,
  field_ids: Fields,
  fields_verified: bool,
  records: Vec<Record>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Confirmation {
  plan_sha256: String,
  snapshot_sha256: String,
}

impl Confirmation {
  fn check(&self, plan: &str, snapshot: &str, fields_verified: bool) -> Result<()> {
    if !fields_verified
      || !is_hash(plan)
      || !is_hash(snapshot)
      || self.plan_sha256 != plan
      || self.snapshot_sha256 != snapshot
    {
      return Err(changed());
    }
    Ok(())
  }
}

fn digest(plan: &str, records: &[Record]) -> String {
  let mut hash = Sha256::new();
  hash.update(FORMAT);
  hash.update(plan);
  for record in records {
    hash.update(record.object_id.as_bytes());
    hash.update([record.collab_type as u8]);
    for bytes in [&record.state_vector, &record.doc_state] {
      hash.update((bytes.len() as u64).to_be_bytes());
      hash.update(bytes);
    }
  }
  format!("{:x}", hash.finalize())
}

#[derive(Serialize)]
#[serde(untagged)]
enum ReadResult {
  Pending { pending: bool },
  Ready(Box<Backup>),
}

async fn backup(
  user: UserUuid,
  workspace: web::Path<Uuid>,
  state: web::Data<AppState>,
) -> Result<JsonAppResponse<ReadResult>> {
  let owner = Owner::resolve(user, *workspace, &state).await?;
  let backup = match run(state, owner, None).await? {
    Some((b, _)) => ReadResult::Ready(Box::new(b)),
    None => ReadResult::Pending { pending: true },
  };
  Ok(web::Json(AppResponse::Ok().with_data(backup)))
}

#[derive(Serialize)]
struct Applied {
  updated_rows: usize,
  updated_cells: usize,
}

async fn apply(
  user: UserUuid,
  workspace: web::Path<Uuid>,
  state: web::Data<AppState>,
  confirmation: web::Json<Confirmation>,
) -> Result<JsonAppResponse<Applied>> {
  let owner = Owner::resolve(user, *workspace, &state).await?;
  let (_, applied) = run(state, owner, Some(confirmation.into_inner()))
    .await?
    .ok_or_else(changed)?;
  Ok(web::Json(AppResponse::Ok().with_data(applied)))
}

async fn run(
  state: web::Data<AppState>,
  owner: Owner,
  confirmation: Option<Confirmation>,
) -> Result<Option<(Backup, Applied)>> {
  let (plan, hash) = load_plan().await?;
  let queries = plan.queries(owner.ws)?;
  plan.check_roster().await?;
  let mut ids: Vec<_> = queries.iter().map(|q| q.object_id).collect();
  ids.sort_unstable();
  if confirmation.is_some() {
    stream::warm(&state, owner.ws)
      .await
      .map_err(|_| unavailable())?;
  }
  let marker = stream::version(&state, owner.ws)
    .await
    .map_err(|_| unavailable())?;
  // Do not treat an acknowledged realtime write as a durable backup.
  // Let the normal worker persist and trim the stream before reading storage.
  if !stream::quiet(&marker) {
    return Ok(None);
  }
  let stamps = {
    let mut db = state.pg_pool.acquire().await.map_err(|_| unavailable())?;
    versions(&mut db, owner.ws, &ids, false).await?
  };
  let records = collect(&state, owner, &queries, &marker).await?;
  let (plan, hash, records, snapshot_sha256, updates, field_ids) =
    tokio::task::spawn_blocking(move || {
      let docs = records
        .iter()
        .map(|r| (r.object_id, r.doc_state.clone()))
        .collect();
      let fields = native::targets(&plan.rows, &docs)?;
      let updates: Updates = native::prepare(&plan.rows, &docs)?;
      let digest = digest(&hash, &records);
      Ok::<_, &'static str>((plan, hash, records, digest, updates, fields))
    })
    .await
    .map_err(|_| unavailable())?
    .map_err(|_| changed())?;
  let fields_verified = plan.field_ids.as_ref() == Some(&field_ids);
  let remaining_cells = updates.iter().map(|u| u.2).sum();
  if let Some(request) = confirmation.as_ref() {
    request.check(&hash, &snapshot_sha256, fields_verified)?;
  }
  let writing = confirmation.is_some() && !updates.is_empty();
  let updated_rows = updates.len();
  if writing {
    plan.check_roster().await?;
  }
  // Once we enter the publish phase a lost HTTP connection must not drop
  // the guards while an already issued Redis operation is pending.
  let finish = async move {
    let mut db = state.pg_pool.begin().await.map_err(|_| unavailable())?;
    if writing {
      lock_access(&mut db, owner).await?;
    }
    owner.check(&mut db).await?;
    if versions(&mut db, owner.ws, &ids, writing).await? != stamps {
      return Err(changed());
    }
    if writing {
      // Redis also checks a shorter absolute deadline. Keep the SQL locks
      // through that deadline even if the Redis reply is lost.
      let until = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
      if !matches!(
        tokio::time::timeout_at(until, stream::publish(&state, owner.ws, &marker, &updates)).await,
        Ok(Ok(()))
      ) {
        tokio::time::sleep_until(until).await;
        return Err(changed());
      }
    } else if stream::version(&state, owner.ws)
      .await
      .map_err(|_| unavailable())?
      != marker
    {
      return Err(changed());
    }
    db.commit().await.map_err(|_| unavailable())?;
    Ok(())
  };
  if writing {
    actix_web::rt::spawn(finish)
      .await
      .map_err(|_| unavailable())??;
  } else {
    finish.await?;
  }
  let backup = Backup {
    format: FORMAT,
    workspace_id: owner.ws,
    plan_sha256: hash,
    snapshot_sha256,
    databases: queries.len() - plan.rows.len(),
    rows: plan.rows.len(),
    cells: plan.rows.values().map(|row| row.fields.len()).sum(),
    matched_accounts: plan.staff.len(),
    historical_names: 22,
    remaining_cells,
    field_ids,
    fields_verified,
    records,
  };
  Ok(Some((
    backup,
    Applied {
      updated_cells: remaining_cells,
      updated_rows,
    },
  )))
}

async fn lock_access(db: &mut PgConnection, owner: Owner) -> Result<()> {
  // A row lock alone cannot rule out a new guest or invitation (phantoms).
  // Fail immediately if a competing access change is already in progress.
  sqlx::query(
    "LOCK TABLE af_workspace_member, af_workspace_invitation,
      af_workspace_invite_code, af_published_collab IN SHARE MODE NOWAIT",
  )
  .execute(&mut *db)
  .await
  .map_err(|_| unavailable())?;
  sqlx::query(
    "SELECT 1 FROM af_workspace w JOIN af_user u ON w.owner_uid=u.uid
     WHERE w.workspace_id=$1 AND w.owner_uid=$2 FOR SHARE OF w,u NOWAIT",
  )
  .bind(owner.ws)
  .bind(owner.uid)
  .fetch_one(db)
  .await
  .map_err(|_| denied())?;
  Ok(())
}
