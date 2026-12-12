use super::disk_cache::CollabDiskCache;
use super::mem_cache::{cache_exp_secs_from_collab_type, CollabMemCache, MillisSeconds};
use super::ObjectParents;
use crate::collab::cache::DECODE_SPAWN_THRESHOLD;
use crate::config::get_env_var;
use crate::CollabMetrics;
use access_control::act::Action;
use anyhow::anyhow;
use app_error::AppError;
use bytes::Bytes;
use chrono::{DateTime, Utc};
use collab::core::collab::{default_client_id, CollabOptions, DataSource};
use collab::core::origin::CollabOrigin;
use collab::entity::{EncodedCollab, EncoderVersion};
use collab::preclude::Collab;
use collab_entity::CollabType;
use collab_folder::Folder;
use collab_stream::model::UpdateStreamMessage;
use dashmap::DashMap;
use database::collab::partition_key_from_collab_type;
use database::file::s3_client_impl::AwsS3BucketClientImpl;
use database_entity::dto::{
  AFRole, CollabParams, CollabUpdateData, PendingCollabWrite, QueryCollab, QueryCollabResult,
};
use futures_util::{stream, StreamExt};
use infra::thread_pool::ThreadPoolNoAbort;
use sqlx::{PgPool, Transaction};
use std::collections::HashMap;
use std::sync::Arc;
use tracing::{debug, error, instrument, trace, warn};
use uuid::Uuid;
use wiki_proto::{Rid, TimestampedEncodedCollab, UpdateFlags};
use yrs::updates::decoder::Decode;
use yrs::updates::encoder::Encode;
use yrs::{ReadTxn, StateVector, Update};

pub struct CollabCache {
  thread_pool: Arc<ThreadPoolNoAbort>,
  disk_cache: CollabDiskCache,
  mem_cache: CollabMemCache,
  s3_collab_threshold: usize,
  /// Threshold for spawning background tasks for memory cache operations.
  /// Data smaller than this will be processed on the current thread.
  /// Data larger than this will be spawned to avoid blocking.
  small_collab_size: usize,
  metrics: Arc<CollabMetrics>,
  dirty_collabs: DashMap<Uuid, u64>,
}

impl CollabCache {
  pub fn new(
    thread_pool: Arc<ThreadPoolNoAbort>,
    redis_conn_manager: redis::aio::ConnectionManager,
    pg_pool: PgPool,
    s3: AwsS3BucketClientImpl,
    metrics: Arc<CollabMetrics>,
    s3_collab_threshold: usize,
  ) -> Arc<Self> {
    let mem_cache = CollabMemCache::new(
      thread_pool.clone(),
      redis_conn_manager.clone(),
      metrics.clone(),
    );
    let disk_cache = CollabDiskCache::new(
      thread_pool.clone(),
      pg_pool.clone(),
      s3,
      s3_collab_threshold,
      metrics.clone(),
    );

    let small_collab_size = get_env_var("WIKI_SMALL_COLLAB_SIZE", "4096")
      .parse::<usize>()
      .unwrap_or(DECODE_SPAWN_THRESHOLD);
    Arc::new(Self {
      thread_pool,
      disk_cache,
      mem_cache,
      s3_collab_threshold,
      small_collab_size,
      metrics,
      dirty_collabs: DashMap::new(),
    })
  }

  #[instrument(level = "trace", skip_all)]
  pub fn mark_as_dirty(&self, object_id: Uuid, millis_secs: MillisSeconds) {
    let millis_secs = millis_secs.into_inner();
    match self.dirty_collabs.entry(object_id) {
      dashmap::mapref::entry::Entry::Occupied(mut entry) => {
        // Only update if the new timestamp is newer
        if millis_secs > *entry.get() {
          tracing::trace!(
            "marking collab {} as dirty at timestamp {}",
            object_id,
            millis_secs
          );
          entry.insert(millis_secs);
        }
      },
      dashmap::mapref::entry::Entry::Vacant(entry) => {
        tracing::trace!(
          "marking collab {} as dirty at timestamp {}",
          object_id,
          millis_secs
        );
        entry.insert(millis_secs);
      },
    }
  }

  pub fn is_dirty_since(&self, object_id: &Uuid, millis_seconds: MillisSeconds) -> bool {
    let millis_secs = millis_seconds.into_inner();
    if let Some(value) = self.dirty_collabs.get(object_id) {
      // Cached snapshots preserve milliseconds but can lose the Redis RID
      // sequence. Replay even when the update shares the snapshot timestamp.
      let is_dirty = *value >= millis_secs;
      trace!(
        "collab {} is dirty:{}, dirty ts:{}, get ts:{}, ",
        object_id,
        is_dirty,
        *value,
        millis_secs,
      );
      is_dirty
    } else {
      // A cold cache has not checked Redis for pending updates yet.
      true
    }
  }

  pub fn metrics(&self) -> &CollabMetrics {
    &self.metrics
  }

  /// **Note: This function will override any existing values without timestamp comparison.**
  /// Use the single insert methods if you need conditional insertion based on timestamps.
  #[instrument(level = "trace", skip_all)]
  pub async fn bulk_insert_collab(
    &self,
    workspace_id: Uuid,
    uid: &i64,
    params_list: Vec<CollabParams>,
  ) -> Result<(), AppError> {
    self
      .disk_cache
      .bulk_insert_collab(workspace_id, uid, params_list.clone())
      .await?;

    // Group params by collab type for different batch sizes
    let mut database_rows = Vec::new();
    let mut other_types = Vec::new();
    for params in params_list {
      let mills_secs = params
        .updated_at
        .as_ref()
        .map(|v| MillisSeconds::from(v.timestamp_millis() as u64))
        .unwrap_or_else(|| {
          warn!(
            "CollabParams updated_at should not be None for object_id: {}",
            params.object_id
          );
          MillisSeconds::now()
        });

      let batch_item = (
        params.object_id,
        params.encoded_collab_v1,
        mills_secs,
        Some(cache_exp_secs_from_collab_type(&params.collab_type)),
      );

      match params.collab_type {
        CollabType::DatabaseRow => database_rows.push(batch_item),
        _ => other_types.push(batch_item),
      }
    }

    let batch_row_size = get_env_var("WIKI_REDIS_BATCH_DB_ROW_COLLAB_SIZE", "50")
      .parse::<usize>()
      .unwrap_or(50);

    // Process database rows in batches of 50
    for batch in database_rows.chunks(batch_row_size) {
      if let Err(err) = self
        .mem_cache
        .batch_insert_raw_data(batch)
        .await
        .map_err(|err| AppError::Internal(err.into()))
      {
        tracing::warn!(
          "Failed to batch insert {} database row collabs into memory cache: {}",
          batch.len(),
          err
        );
      }
    }

    let size = get_env_var("WIKI_REDIS_BATCH_COLLAB_SIZE", "10")
      .parse::<usize>()
      .unwrap_or(10);
    for batch in other_types.chunks(size) {
      if let Err(err) = self
        .mem_cache
        .batch_insert_raw_data(batch)
        .await
        .map_err(|err| AppError::Internal(err.into()))
      {
        tracing::warn!(
          "Failed to batch insert {} collabs into memory cache: {}",
          batch.len(),
          err
        );
      }
    }

    Ok(())
  }

  #[instrument(level = "trace", skip_all)]
  pub async fn get_snapshot_collab(
    &self,
    workspace_id: &Uuid,
    query: QueryCollab,
  ) -> Result<(Rid, EncodedCollab), AppError> {
    self
      .require_object(workspace_id, &query.object_id, Some(query.collab_type))
      .await?;
    // Attempt to retrieve encoded collab from memory cache, falling back to disk cache if necessary.
    if let Some((rid, encoded_collab)) = self.mem_cache.get_encode_collab(&query.object_id).await {
      debug!(
        "Did get encode collab: {} from cache at {}",
        query.object_id, rid,
      );
      return Ok((rid, encoded_collab));
    }

    // Retrieve from disk cache as fallback. After retrieval, the value is inserted into the memory cache.
    let object_id = query.object_id;
    let expiration_secs = cache_exp_secs_from_collab_type(&query.collab_type);
    let (rid, encode_collab) = self
      .disk_cache
      .get_encoded_collab_from_disk(workspace_id, query)
      .await?;

    self
      .mem_cache
      .insert_encode_collab(
        &object_id,
        encode_collab.clone(),
        MillisSeconds::from(&rid),
        expiration_secs,
      )
      .await;
    Ok((rid, encode_collab))
  }

  #[instrument(level = "debug", skip_all)]
  pub async fn get_full_collab(
    &self,
    workspace_id: &Uuid,
    query: QueryCollab,
    from: Option<StateVector>,
    encoding: EncoderVersion,
  ) -> Result<TimestampedEncodedCollab, AppError> {
    self
      .load_full_collab(workspace_id, query, from, encoding, true)
      .await
  }

  async fn load_full_collab(
    &self,
    workspace_id: &Uuid,
    query: QueryCollab,
    from: Option<StateVector>,
    encoding: EncoderVersion,
    allow_stream_only: bool,
  ) -> Result<TimestampedEncodedCollab, AppError> {
    let object_id = query.object_id;
    let collab_type = query.collab_type;
    let (rid, mut encoded_collab) = match self.get_snapshot_collab(workspace_id, query).await {
      Ok((rid, encoded_collab)) => {
        debug!(
          "Snapshot Collab:{} at {} found in cache",
          object_id, rid.timestamp
        );
        (rid, Some(encoded_collab))
      },
      Err(AppError::RecordNotFound(_)) if allow_stream_only => {
        debug!(
          "Snapshot Collab:{} not found in cache, returning default state",
          object_id
        );
        (Rid::default(), None)
      },
      Err(err) => return Err(err),
    };

    let from = from.unwrap_or_default();
    if !self.is_dirty_since(&object_id, MillisSeconds::from(&rid)) {
      // there are no pending updates for this collab, so we can return the cached value directly
      trace!("no pending updates for collab: {}", object_id);
      return match encoded_collab {
        Some(encoded_collab) if encoded_collab.doc_state.len() <= self.small_collab_size => {
          Ok(TimestampedEncodedCollab {
            encoded_collab,
            rid,
          })
        },
        Some(encoded_collab) => {
          // If the collab is large, we do not replay updates and return the snapshot only.
          let diff_encoded = self.encode_diff_for_large_collab(object_id, encoded_collab, &from)?;
          Ok(TimestampedEncodedCollab {
            encoded_collab: diff_encoded,
            rid,
          })
        },
        None => Err(AppError::RecordNotFound(format!(
          "Collab not found for object_id: {}",
          object_id
        ))),
      };
    }

    let updates = self
      .get_workspace_updates(workspace_id, Some(&object_id), Some(rid), None)
      .await?;

    if let Some(update) = updates.last() {
      self.mark_as_dirty(
        object_id,
        MillisSeconds::from(update.last_message_id.timestamp),
      );
    } else {
      // Remember the completed check without overwriting a concurrent update.
      self
        .dirty_collabs
        .entry(object_id)
        .or_insert(rid.timestamp.saturating_sub(1));
    }

    let size = encoded_collab
      .as_ref()
      .map(|v| v.doc_state.len())
      .unwrap_or(0)
      + updates.iter().map(|u| u.update.len()).sum::<usize>();

    trace!(
      "found {} pending updates for collab: {}/{}",
      updates.len(),
      object_id,
      collab_type
    );
    if !updates.is_empty() {
      encoded_collab = if size <= self.small_collab_size {
        // For small collab, replaying updates on the current thread
        replaying_updates(
          encoding,
          object_id,
          collab_type,
          encoded_collab,
          updates,
          &from,
        )?
      } else {
        self
          .thread_pool
          .install(|| {
            replaying_updates(
              encoding,
              object_id,
              collab_type,
              encoded_collab,
              updates,
              &from,
            )
          })
          .map_err(|err| AppError::Internal(err.into()))??
      }
    }

    match encoded_collab {
      Some(encoded_collab) => Ok(TimestampedEncodedCollab {
        encoded_collab,
        rid,
      }),
      None => Err(AppError::RecordNotFound(format!(
        "Collab not found for object_id: {}",
        object_id
      ))),
    }
  }

  pub async fn get_collabs_created_since(
    &self,
    workspace_id: Uuid,
    since: DateTime<Utc>,
    limit: usize,
  ) -> Result<Vec<CollabUpdateData>, AppError> {
    self
      .disk_cache
      .get_collabs_created_since(workspace_id, since, limit)
      .await
  }

  pub async fn get_workspace_updates(
    &self,
    workspace_id: &Uuid,
    object_id: Option<&Uuid>,
    from: Option<Rid>,
    to: Option<Rid>,
  ) -> Result<Vec<UpdateStreamMessage>, AppError> {
    self
      .mem_cache
      .get_workspace_updates(workspace_id, object_id, from, to)
      .await
  }

  /// Batch get the encoded collab **SNAPSHOT** data from the cache.
  /// This function only returns cached/stored data and does NOT apply pending updates.
  /// Use batch_get_full_collab() if you need current state with updates applied.
  /// Returns a hashmap of the object_id to the encoded collab data.
  #[instrument(level = "debug", skip_all)]
  pub async fn batch_get_snapshot_collab<T: Into<QueryCollab>>(
    &self,
    workspace_id: &Uuid,
    queries: Vec<T>,
  ) -> HashMap<Uuid, QueryCollabResult> {
    self
      .batch_get_collab_data(workspace_id, queries, None)
      .await
  }

  async fn batch_get_collab_data<T: Into<QueryCollab>>(
    &self,
    workspace_id: &Uuid,
    queries: Vec<T>,
    current: Option<(Option<StateVector>, EncoderVersion)>,
  ) -> HashMap<Uuid, QueryCollabResult> {
    let queries = queries.into_iter().map(Into::into).collect::<Vec<_>>();
    let mut results = HashMap::new();

    // Group queries by collab_type for optimal batch sizing
    let mut db_row_queries = Vec::new();
    let mut other_queries = Vec::new();

    for query in queries {
      if matches!(query.collab_type, CollabType::DatabaseRow) {
        db_row_queries.push(query);
      } else {
        other_queries.push(query);
      }
    }

    if !db_row_queries.is_empty() {
      let size = get_env_var("WIKI_REDIS_BATCH_DB_ROW_COLLAB_SIZE", "50")
        .parse::<usize>()
        .unwrap_or(50);
      for chunk in db_row_queries.chunks(size) {
        let batch_results = self
          .process_query_batch(workspace_id, chunk.to_vec(), current.as_ref())
          .await;
        results.extend(batch_results);
      }
    }

    // Process other queries in batches of 20
    if !other_queries.is_empty() {
      let size = get_env_var("WIKI_REDIS_BATCH_COLLAB_SIZE", "10")
        .parse::<usize>()
        .unwrap_or(10);
      for chunk in other_queries.chunks(size) {
        let batch_results = self
          .process_query_batch(workspace_id, chunk.to_vec(), current.as_ref())
          .await;
        results.extend(batch_results);
      }
    }

    results
  }

  async fn process_query_batch(
    &self,
    workspace_id: &Uuid,
    queries: Vec<QueryCollab>,
    current: Option<&(Option<StateVector>, EncoderVersion)>,
  ) -> HashMap<Uuid, QueryCollabResult> {
    let mut results = HashMap::new();
    let object_ids: Vec<Uuid> = queries.iter().map(|q| q.object_id).collect();
    let partitions = self
      .disk_cache
      .query_partitions(workspace_id, &object_ids)
      .await;
    let queries: Vec<_> = queries
      .into_iter()
      .filter(|query| {
        let allowed = partitions
          .as_ref()
          .ok()
          .and_then(|partitions| partitions.get(&query.object_id))
          .is_some_and(|partition| {
            *partition == partition_key_from_collab_type(&query.collab_type)
          });
        if !allowed {
          results.insert(
            query.object_id,
            QueryCollabResult::Failed {
              error: "Collab access denied".to_string(),
            },
          );
        }
        allowed
      })
      .collect();
    if queries.is_empty() {
      return results;
    }
    let object_ids: Vec<Uuid> = queries.iter().map(|q| q.object_id).collect();
    let cache_results = match self
      .mem_cache
      .batch_get_data_with_timestamp(&object_ids)
      .await
    {
      Ok(entries) => entries,
      Err(err) => {
        error!(
          "Batch get from memory cache failed: {}, falling back to individual calls",
          err
        );
        stream::iter(&queries)
          .then(|query| async move {
            self
              .mem_cache
              .get_data_with_timestamp(&query.object_id)
              .await
              .ok()
              .flatten()
              .map(|(timestamp, data)| (query.object_id, timestamp, data))
          })
          .filter_map(futures_util::future::ready)
          .collect()
          .await
      },
    };
    let use_snapshot = |object_id: &Uuid, snapshot_ms: u64| match current {
      None => true,
      Some((None, EncoderVersion::V1)) => self
        .dirty_collabs
        .get(object_id)
        .is_some_and(|update_ms| *update_ms < snapshot_ms),
      Some(_) => false,
    };
    for (object_id, snapshot_ms, data) in cache_results {
      if use_snapshot(&object_id, snapshot_ms) {
        results.insert(
          object_id,
          QueryCollabResult::Success {
            encode_collab_v1: data,
          },
        );
      }
    }
    let remaining_queries = queries
      .into_iter()
      .filter(|query| !results.contains_key(&query.object_id))
      .collect::<Vec<_>>();
    if let Some((from, encoding)) = current {
      results.extend(
        self
          .read_current_collabs(workspace_id, remaining_queries, from, encoding)
          .await,
      );
    } else {
      results.extend(
        self
          .disk_cache
          .batch_get_collab(workspace_id, remaining_queries)
          .await,
      );
    }
    results
  }

  /// Batch get the FULL/CURRENT collab data (applying pending updates for dirty collabs).
  /// This function is consistent with get_full_collab - it applies pending updates.
  /// Returns a hashmap of the object_id to the encoded collab data.
  #[instrument(level = "debug", skip_all)]
  pub async fn batch_get_full_collab<T: Into<QueryCollab>>(
    &self,
    workspace_id: &Uuid,
    queries: Vec<T>,
    from: Option<StateVector>,
    encoding: EncoderVersion,
  ) -> HashMap<Uuid, QueryCollabResult> {
    self
      .batch_get_collab_data(workspace_id, queries, Some((from, encoding)))
      .await
  }

  async fn read_current_collabs(
    &self,
    workspace_id: &Uuid,
    queries: Vec<QueryCollab>,
    from: &Option<StateVector>,
    encoding: &EncoderVersion,
  ) -> HashMap<Uuid, QueryCollabResult> {
    // A completed snapshot may be older than an already acknowledged stream update.
    // Use the actual snapshot RID for replay, as for a single read.
    const MAX_CONCURRENT_READS: usize = 10;
    stream::iter(queries)
      .map(|query| {
        let from = from.clone();
        let encoding = encoding.clone();
        async move {
          let object_id = query.object_id;
          // Require a current scoped snapshot before considering updates. An
          // old stream entry alone must not make a deleted object readable.
          let result = self
            .load_full_collab(workspace_id, query, from, encoding, false)
            .await
            .and_then(|value| {
              value
                .encoded_collab
                .encode_to_bytes()
                .map_err(|err| AppError::Internal(err.into()))
            });
          let result = match result {
            Ok(encode_collab_v1) => QueryCollabResult::Success { encode_collab_v1 },
            Err(err) => QueryCollabResult::Failed {
              error: err.to_string(),
            },
          };
          (object_id, result)
        }
      })
      .buffered(MAX_CONCURRENT_READS)
      .collect()
      .await
  }

  /// Insert the encoded collab data into the cache.
  /// The data is inserted into both the memory and disk cache.
  #[instrument(level = "trace", skip_all)]
  pub async fn insert_encode_collab_data(
    &self,
    workspace_id: &Uuid,
    uid: &i64,
    params: CollabParams,
    transaction: &mut Transaction<'_, sqlx::Postgres>,
  ) -> Result<(), AppError> {
    self
      .write_encode_collab_data(workspace_id, uid, params, transaction, true)
      .await
  }

  #[instrument(level = "trace", skip_all)]
  pub(crate) async fn write_encode_collab_data(
    &self,
    workspace_id: &Uuid,
    uid: &i64,
    params: CollabParams,
    transaction: &mut Transaction<'_, sqlx::Postgres>,
    allow_update: bool,
  ) -> Result<(), AppError> {
    let collab_type = params.collab_type;
    let object_id = params.object_id;
    let encode_collab_data = params.encoded_collab_v1.clone();
    let s3 = self.disk_cache.s3_client();
    CollabDiskCache::write_collab_with_transaction(
      workspace_id,
      uid,
      params,
      transaction,
      s3,
      self.s3_collab_threshold,
      &self.metrics,
      allow_update,
    )
    .await?;

    self
      .cache_collab(
        object_id,
        collab_type,
        encode_collab_data,
        MillisSeconds::now(),
      )
      .await;
    Ok(())
  }

  #[instrument(level = "trace", skip_all)]
  async fn cache_collab(
    &self,
    object_id: Uuid,
    collab_type: CollabType,
    encode_collab_data: Bytes,
    mills_secs: MillisSeconds,
  ) {
    let mem_cache = self.mem_cache.clone();
    let expiration_secs = cache_exp_secs_from_collab_type(&collab_type);
    if let Err(err) = mem_cache
      .insert_encode_collab_data(
        &object_id,
        &encode_collab_data,
        mills_secs,
        Some(expiration_secs),
      )
      .await
    {
      error!("Failed to insert encode collab into memory cache: {}", err);
    }
  }

  #[instrument(level = "trace", skip_all)]
  pub async fn insert_encode_collab_to_disk(
    &self,
    workspace_id: &Uuid,
    uid: &i64,
    params: CollabParams,
  ) -> Result<(), AppError> {
    let mills_secs = params
      .updated_at
      .as_ref()
      .map(|v| v.timestamp_millis() as u64)
      .ok_or_else(|| AppError::Internal(anyhow!("Update_at should not be None")))?;

    let p = params.clone();
    self
      .disk_cache
      .upsert_collab(workspace_id, uid, params)
      .await?;

    self
      .cache_collab(
        p.object_id,
        p.collab_type,
        p.encoded_collab_v1,
        MillisSeconds::from(mills_secs),
      )
      .await;
    Ok(())
  }

  pub async fn delete_collab(&self, workspace_id: &Uuid, object_id: &Uuid) -> Result<(), AppError> {
    self
      .disk_cache
      .delete_collab(workspace_id, object_id)
      .await?;
    self.mem_cache.remove_encode_collab(object_id).await?;
    Ok(())
  }

  pub(super) fn pg_pool(&self) -> &PgPool {
    self.disk_cache.pg_pool()
  }

  pub async fn enforce_client_access(
    &self,
    workspace_id: &Uuid,
    uid: i64,
    object_id: &Uuid,
    collab_type: Option<CollabType>,
    action: Action,
    allow_new: bool,
  ) -> Result<(), AppError> {
    let role = self.disk_cache.workspace_role(workspace_id, uid).await?;
    if (!matches!(action, Action::Read) && !matches!(role, AFRole::Owner | AFRole::Member))
      || collab_type.is_some_and(|kind| {
        !matches!(
          kind,
          CollabType::Document | CollabType::Database | CollabType::DatabaseRow
        )
      })
    {
      return Err(AppError::NotEnoughPermissions);
    }

    self
      .check_objects(
        workspace_id,
        uid,
        &role,
        [(*object_id, collab_type)],
        allow_new,
      )
      .await
  }

  /// For a previously authorized, quiescent scope only. A cache read alone
  /// is insufficient evidence that a snapshot has reached durable storage.
  pub async fn verified_snapshot(
    &self,
    workspace_id: &Uuid,
    query: QueryCollab,
  ) -> Result<EncodedCollab, AppError> {
    let (_, stored) = self
      .disk_cache
      .get_encoded_collab_from_disk(workspace_id, query.clone())
      .await?;
    if let Some((_, cached)) = self.mem_cache.get_encode_collab(&query.object_id).await {
      if cached.version != stored.version || cached.doc_state != stored.doc_state {
        return Err(AppError::ServiceTemporaryUnavailable(
          "Snapshot is not stable".into(),
        ));
      }
    }
    Ok(stored)
  }

  /// Check a fixed set of existing objects with one folder and parent resolution
  /// cache. Callers must discard the entire result if the workspace changes.
  pub async fn enforce_existing_collabs(
    &self,
    workspace_id: &Uuid,
    uid: i64,
    queries: &[QueryCollab],
  ) -> Result<(), AppError> {
    let role = self.disk_cache.workspace_role(workspace_id, uid).await?;
    if role != AFRole::Owner {
      return Err(AppError::NotEnoughPermissions);
    }
    self
      .check_objects(
        workspace_id,
        uid,
        &role,
        queries.iter().map(|q| (q.object_id, Some(q.collab_type))),
        false,
      )
      .await
  }

  async fn check_objects(
    &self,
    workspace_id: &Uuid,
    uid: i64,
    role: &AFRole,
    objects: impl IntoIterator<Item = (Uuid, Option<CollabType>)>,
    allow_new: bool,
  ) -> Result<(), AppError> {
    let encoded = self
      .get_full_collab(
        workspace_id,
        QueryCollab::new(*workspace_id, CollabType::Folder),
        None,
        EncoderVersion::V1,
      )
      .await?
      .encoded_collab;
    let folder = Folder::from_collab_doc_state(
      CollabOrigin::Server,
      encoded.into(),
      &workspace_id.to_string(),
      default_client_id(),
    )
    .map_err(|err| AppError::Internal(anyhow!("Unable to read workspace folder: {err}")))?;
    let mut parents = ObjectParents::new(self, &folder, *workspace_id, uid, role);
    for (id, kind) in objects {
      if !parents.allows_collab(id, kind, allow_new).await? {
        return Err(AppError::NotEnoughPermissions);
      }
    }
    Ok(())
  }

  pub async fn enforce_current_membership(
    &self,
    workspace_id: &Uuid,
    uid: i64,
    action: Action,
  ) -> Result<(), AppError> {
    let role = self.disk_cache.workspace_role(workspace_id, uid).await?;
    if matches!(action, Action::Read) || matches!(role, AFRole::Owner | AFRole::Member) {
      Ok(())
    } else {
      Err(AppError::NotEnoughPermissions)
    }
  }

  pub async fn require_object(
    &self,
    workspace_id: &Uuid,
    object_id: &Uuid,
    collab_type: Option<CollabType>,
  ) -> Result<(), AppError> {
    if self
      .disk_cache
      .object_exists(workspace_id, object_id, collab_type)
      .await?
    {
      Ok(())
    } else {
      Err(AppError::RecordNotFound("Collab was not found".to_string()))
    }
  }

  pub async fn is_exist(&self, workspace_id: &Uuid, oid: &Uuid) -> Result<bool, AppError> {
    self.disk_cache.object_exists(workspace_id, oid, None).await
  }

  #[instrument(level = "debug", skip_all)]
  pub async fn batch_insert_collab(
    &self,
    records: Vec<PendingCollabWrite>,
  ) -> Result<(), AppError> {
    let mem_cache_params: Vec<_> = records
      .iter()
      .map(|r| {
        (
          r.params.object_id,
          r.params.encoded_collab_v1.clone(),
          cache_exp_secs_from_collab_type(&r.params.collab_type),
        )
      })
      .collect();

    let persisted = self.disk_cache.batch_insert_collab(records).await?;
    for (index, (oid, data, expire)) in mem_cache_params.into_iter().enumerate() {
      if !persisted.contains(&index) {
        continue;
      }
      if let Err(err) = self
        .mem_cache
        .insert_encode_collab_data(&oid, &data, MillisSeconds::now(), Some(expire))
        .await
      {
        error!(
          "Failed to insert collab `{}` into memory cache: {}",
          oid, err
        );
      }
    }

    Ok(())
  }

  /// Encode diff for a large collab without full replay (optimization for clean large collabs)
  fn encode_diff_for_large_collab(
    &self,
    object_id: Uuid,
    encoded_collab: EncodedCollab,
    from: &StateVector,
  ) -> Result<EncodedCollab, AppError> {
    let options = CollabOptions::new(object_id.to_string(), default_client_id()).with_data_source(
      match encoded_collab.version {
        EncoderVersion::V1 => DataSource::DocStateV1(encoded_collab.doc_state.into()),
        EncoderVersion::V2 => DataSource::DocStateV2(encoded_collab.doc_state.into()),
      },
    );

    let collab = Collab::new_with_options(CollabOrigin::Server, options)
      .map_err(|err| AppError::Internal(err.into()))?;

    let tx = collab.transact();
    let doc_state: Bytes = match encoded_collab.version {
      EncoderVersion::V1 => tx.encode_diff_v1(from),
      EncoderVersion::V2 => tx.encode_diff_v2(from),
    }
    .into();

    Ok(EncodedCollab {
      version: encoded_collab.version,
      state_vector: encoded_collab.state_vector,
      doc_state,
    })
  }
}

#[inline]
fn replaying_updates(
  encoding: EncoderVersion,
  object_id: Uuid,
  collab_type: CollabType,
  mut encoded_collab: Option<EncodedCollab>,
  updates: Vec<UpdateStreamMessage>,
  from: &StateVector,
) -> Result<Option<EncodedCollab>, AppError> {
  tracing::trace!(
    "replaying {} updates for {}/{}, from: {:#?}",
    updates.len(),
    object_id,
    collab_type,
    from,
  );
  let mut collab = match encoded_collab {
    Some(encoded_collab) => {
      let options = CollabOptions::new(object_id.to_string(), default_client_id())
        .with_data_source(match encoded_collab.version {
          EncoderVersion::V1 => DataSource::DocStateV1(encoded_collab.doc_state.into()),
          EncoderVersion::V2 => DataSource::DocStateV2(encoded_collab.doc_state.into()),
        });
      Collab::new_with_options(CollabOrigin::Server, options)
        .map_err(|err| AppError::Internal(err.into()))?
    },
    None => {
      let options = CollabOptions::new(object_id.to_string(), default_client_id());
      Collab::new_with_options(CollabOrigin::Server, options)
        .map_err(|err| AppError::Internal(err.into()))?
    },
  };
  {
    let mut tx = collab.transact_mut();
    for msg in updates {
      if msg.object_id == object_id {
        let update = match msg.update_flags {
          UpdateFlags::Lib0v1 => Update::decode_v1(&msg.update),
          UpdateFlags::Lib0v2 => Update::decode_v2(&msg.update),
        }
        .map_err(|err| AppError::DecodeUpdateError(err.to_string()))?;

        tracing::trace!(
          "replaying {} update for {}/{}: {:#?}",
          msg.last_message_id,
          object_id,
          collab_type,
          update,
        );
        tx.apply_update(update)
          .map_err(|err| AppError::ApplyUpdateError(err.to_string()))?;
      }
    }
  }
  let tx = collab.transact();
  encoded_collab = Some(match encoding {
    EncoderVersion::V1 => {
      EncodedCollab::new_v1(tx.state_vector().encode_v1(), tx.encode_diff_v1(from))
    },
    EncoderVersion::V2 => {
      EncodedCollab::new_v2(tx.state_vector().encode_v2(), tx.encode_diff_v2(from))
    },
  });

  Ok(encoded_collab)
}
