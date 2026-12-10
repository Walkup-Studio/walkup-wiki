use super::CollabCache;
use app_error::AppError;
use collab::core::collab::{default_client_id, CollabOptions};
use collab::core::origin::CollabOrigin;
use collab::entity::EncoderVersion;
use collab::preclude::Collab;
use collab_database::database::{get_inline_view_id, DatabaseBody};
use collab_database::database_trait::NoPersistenceDatabaseCollabService;
use collab_database::rows::{DatabaseRowBody, RowDetail};
use collab_database::workspace_database::{DatabaseMeta, WorkspaceDatabase};
use collab_entity::CollabType;
use collab_folder::{Folder, View, ViewLayout};
use database::collab::select_workspace_database_oid;
use database_entity::dto::{AFRole, QueryCollab};
use sqlx::types::Uuid;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

#[derive(Debug, thiserror::Error)]
#[error("Invalid database body")]
struct InvalidDatabaseBody;

enum FolderParent {
  Visible,
  Hidden,
  OrphanDocument,
  Missing,
}

pub struct ObjectParents<'a> {
  cache: &'a CollabCache,
  folder: &'a Folder,
  workspace: Uuid,
  uid: i64,
  owner: bool,
  restrictions: HashSet<String>,
  allowed: HashMap<Uuid, bool>,
  catalog: Option<WorkspaceDatabase>,
  database_rows: HashMap<Uuid, Option<HashSet<Uuid>>>,
  row_documents: Option<HashMap<Uuid, Uuid>>,
}

impl<'a> ObjectParents<'a> {
  pub fn new(
    cache: &'a CollabCache,
    folder: &'a Folder,
    workspace: Uuid,
    uid: i64,
    role: &AFRole,
  ) -> Self {
    let my_private: HashSet<_> = folder
      .get_my_private_sections(uid)
      .into_iter()
      .map(|section| section.id.clone())
      .collect();
    let restrictions = folder
      .get_all_private_sections(uid)
      .iter()
      .filter(|section| !my_private.contains(&section.id))
      .chain(folder.get_all_trash_sections(uid).iter())
      .map(|section| section.id.clone())
      .collect();
    Self {
      cache,
      folder,
      workspace,
      uid,
      owner: *role == AFRole::Owner,
      restrictions,
      allowed: HashMap::new(),
      catalog: None,
      database_rows: HashMap::new(),
      row_documents: None,
    }
  }

  pub async fn allows_attachment(&mut self, parent: &str) -> Result<bool, AppError> {
    let Ok(parent) = Uuid::parse_str(parent) else {
      return Ok(self.owner);
    };
    if parent == self.workspace {
      return Ok(true);
    }
    if let Some(allowed) = self.allowed.get(&parent) {
      return Ok(*allowed);
    }
    let allowed = self.allows_uuid(parent, true).await?;
    self.allowed.insert(parent, allowed);
    Ok(allowed)
  }

  /// Use a single request's folder and catalog snapshot for all entries in their original order.
  pub async fn visible_database_metas(
    &mut self,
    view_id: Option<&str>,
  ) -> Result<Vec<DatabaseMeta>, AppError> {
    let metas = self.catalog().await?.get_all_database_meta();
    let candidates = database_directory_candidates(metas, view_id, |id| self.folder_parent(id))?;
    filter_database_directory(candidates, async |database| {
      self
        .allows_collab(database, Some(CollabType::Database), false)
        .await
    })
    .await
  }

  pub(super) async fn allows_collab(
    &mut self,
    object: Uuid,
    requested_type: Option<CollabType>,
    allow_new: bool,
  ) -> Result<bool, AppError> {
    if let Some((_, kind, _)) = self.collab_info(object).await? {
      if !matches!(
        kind,
        CollabType::Document | CollabType::Database | CollabType::DatabaseRow
      ) || requested_type.is_some_and(|requested| requested != kind)
      {
        return Ok(false);
      }
      return self.allows_uuid(object, false).await;
    }

    if !allow_new || requested_type != Some(CollabType::Document) {
      return Ok(false);
    }
    let view_id = object.to_string();
    match self.folder_parent(&view_id)? {
      FolderParent::Visible => Ok(
        self
          .folder
          .get_view(&view_id, self.uid)
          .is_some_and(|view| view.layout == ViewLayout::Document),
      ),
      FolderParent::OrphanDocument | FolderParent::Missing => {
        if let Some(row) = self.row_for_document(object).await? {
          return self.allows_row(row, None).await;
        }
        Ok(false)
      },
      FolderParent::Hidden => Ok(false),
    }
  }

  async fn load_collab(&self, object: Uuid, kind: CollabType) -> Result<Collab, AppError> {
    let data = self
      .cache
      .get_full_collab(
        &self.workspace,
        QueryCollab::new(object, kind),
        None,
        EncoderVersion::V1,
      )
      .await?
      .encoded_collab;
    let options =
      CollabOptions::new(object.to_string(), default_client_id()).with_data_source(data.into());
    Collab::new_with_options(CollabOrigin::Server, options)
      .map_err(|err| AppError::Internal(anyhow::anyhow!("Invalid collaboration data: {err}")))
  }

  async fn allows_uuid(
    &mut self,
    parent: Uuid,
    require_nonempty_document: bool,
  ) -> Result<bool, AppError> {
    let folder_parent = self.folder_parent(&parent.to_string())?;
    if matches!(folder_parent, FolderParent::Hidden) {
      return Ok(false);
    }
    match self.collab_info(parent).await? {
      Some((workspace, _, _)) if workspace != self.workspace => Ok(false),
      Some((_, _, false)) => Ok(false),
      Some((_, CollabType::Database, true)) => Ok(self.database_rows(parent).await?.is_some()),
      Some((_, CollabType::DatabaseRow, true)) => self.allows_row(parent, None).await,
      Some((_, CollabType::Document, true)) => match folder_parent {
        FolderParent::Visible => Ok(true),
        FolderParent::OrphanDocument | FolderParent::Missing => {
          let Some(row_id) = self.row_for_document(parent).await? else {
            return Ok(false);
          };
          // A blank row page still has an editor. Attachment access additionally checks
          // the row's nonempty-document flag.
          self
            .allows_row(row_id, require_nonempty_document.then_some(parent))
            .await
        },
        FolderParent::Hidden => Ok(false),
      },
      Some(_) => Ok(false),
      None if matches!(folder_parent, FolderParent::Visible) => Ok(true),
      None if self.owner && matches!(folder_parent, FolderParent::Missing) => {
        // Distinguish an old attachment directory from a database recorded in the catalog.
        let catalog = self.catalog().await?;
        let parent = parent.to_string();
        Ok(
          catalog.get_database_meta(&parent).is_none()
            && catalog.get_database_meta_with_view_id(&parent).is_none(),
        )
      },
      None => Ok(false),
    }
  }

  fn folder_parent(&self, parent: &str) -> Result<FolderParent, AppError> {
    if self.restrictions.contains(parent) {
      return Ok(FolderParent::Hidden);
    }
    let mut views = Vec::new();
    let mut next = parent.to_string();
    let mut visited = HashSet::new();
    while visited.insert(next.clone()) {
      let Some(view) = self.folder.get_view(&next, self.uid) else {
        break;
      };
      next = view.parent_view_id.clone();
      views.push(View::clone(&view));
    }
    let Some(view) = views.first() else {
      return Ok(FolderParent::Missing);
    };
    if view.parent_view_id == view.id && view.layout == ViewLayout::Document {
      return Ok(FolderParent::OrphanDocument);
    }
    let rooted = views
      .last()
      .is_some_and(|view| view.id == self.workspace.to_string());
    let linked = views.windows(2).all(|pair| {
      let [child, parent] = pair else {
        return false;
      };
      parent.children.iter().any(|link| link.id == child.id)
    });
    if rooted
      && linked
      && views
        .iter()
        .all(|view| !self.restrictions.contains(&view.id))
    {
      Ok(FolderParent::Visible)
    } else {
      Ok(FolderParent::Hidden)
    }
  }

  async fn collab_info(&self, object: Uuid) -> Result<Option<(Uuid, CollabType, bool)>, AppError> {
    // Keep tombstones distinguishable from ordinary legacy directories.
    let info = sqlx::query_as::<_, (Uuid, i32, bool)>(
      "SELECT workspace_id, partition_key, deleted_at IS NULL FROM af_collab WHERE oid = $1",
    )
    .bind(object)
    .fetch_optional(self.cache.pg_pool())
    .await?;
    Ok(info.map(|(workspace, kind, live)| (workspace, CollabType::from(kind), live)))
  }

  async fn catalog(&mut self) -> Result<&WorkspaceDatabase, AppError> {
    if self.catalog.is_none() {
      let id = select_workspace_database_oid(self.cache.pg_pool(), &self.workspace).await?;
      let collab = self.load_collab(id, CollabType::WorkspaceDatabase).await?;
      let catalog = WorkspaceDatabase::open(collab)
        .map_err(|err| AppError::Internal(anyhow::anyhow!("Invalid workspace database: {err}")))?;
      self.catalog = Some(catalog);
    }
    Ok(self.catalog.as_ref().unwrap())
  }

  pub async fn load_row_documents<'b>(
    &mut self,
    parents: impl Iterator<Item = &'b str>,
  ) -> Result<(), AppError> {
    let parents: HashSet<_> = parents.filter_map(|id| Uuid::parse_str(id).ok()).collect();
    let mut documents = Vec::new();
    for parent in parents {
      if parent != self.workspace
        && matches!(
          self.folder_parent(&parent.to_string())?,
          FolderParent::OrphanDocument | FolderParent::Missing
        )
      {
        documents.push(parent);
      }
    }
    self.row_documents = Some(self.find_row_documents(&documents).await?);
    Ok(())
  }

  async fn row_for_document(&self, document: Uuid) -> Result<Option<Uuid>, AppError> {
    if let Some(documents) = &self.row_documents {
      return Ok(documents.get(&document).copied());
    }
    Ok(
      self
        .find_row_documents(&[document])
        .await?
        .remove(&document),
    )
  }

  async fn find_row_documents(&self, documents: &[Uuid]) -> Result<HashMap<Uuid, Uuid>, AppError> {
    if documents.is_empty() {
      return Ok(HashMap::new());
    }
    // Row documentation uses UUIDv5 with the row UUID as namespace and `document_id` as
    // the name. Bound the workspace-scoped reverse lookup with a transaction-local timeout.
    let mut transaction = self.cache.pg_pool().begin().await?;
    sqlx::query("SET LOCAL statement_timeout = '250ms'")
      .execute(&mut *transaction)
      .await?;
    let candidates = sqlx::query_as::<_, (Uuid, Uuid)>(
      "SELECT uuid_generate_v5(oid, 'document_id'), oid
       FROM af_collab
       WHERE workspace_id = $1 AND partition_key = $2 AND deleted_at IS NULL
         AND uuid_generate_v5(oid, 'document_id') = ANY($3)",
    )
    .bind(self.workspace)
    .bind(CollabType::DatabaseRow.value())
    .bind(documents)
    .fetch_all(&mut *transaction)
    .await;
    let candidates = match candidates {
      Ok(candidates) => candidates,
      Err(sqlx::Error::Database(error)) if error.code().as_deref() == Some("57014") => {
        transaction.rollback().await?;
        return Ok(HashMap::new());
      },
      Err(error) => return Err(error.into()),
    };
    transaction.commit().await?;

    let count = candidates.len();
    let rows: HashMap<_, _> = candidates.into_iter().collect();
    // Ambiguous reverse mappings cannot identify the owning database safely.
    Ok(if rows.len() == count {
      rows
    } else {
      HashMap::new()
    })
  }

  async fn allows_row(&mut self, row: Uuid, document: Option<Uuid>) -> Result<bool, AppError> {
    let mut collab = self.load_collab(row, CollabType::DatabaseRow).await?;
    let body = DatabaseRowBody::open(row.to_string().into(), &mut collab)
      .map_err(|err| AppError::Internal(anyhow::anyhow!("Invalid database row: {err}")))?;
    let Some(detail) = RowDetail::from_collab(&collab) else {
      return Ok(false);
    };
    if Uuid::parse_str(&detail.row.id).ok() != Some(row) {
      return Ok(false);
    }
    if let Some(document) = document {
      let linked = body
        .document_id(&collab.transact())
        .ok()
        .flatten()
        .and_then(|id| Uuid::parse_str(&id).ok());
      if linked != Some(document) {
        return Ok(false);
      }
    }
    let Ok(database) = Uuid::parse_str(&detail.row.database_id) else {
      return Ok(false);
    };
    Ok(
      self
        .database_rows(database)
        .await?
        .is_some_and(|rows| rows.contains(&row)),
    )
  }

  async fn database_rows(&mut self, database: Uuid) -> Result<Option<&HashSet<Uuid>>, AppError> {
    if !self.database_rows.contains_key(&database) {
      let rows = self.visible_database_rows(database).await?;
      self.database_rows.insert(database, rows);
    }
    Ok(self.database_rows.get(&database).and_then(Option::as_ref))
  }

  async fn visible_database_rows(
    &mut self,
    database: Uuid,
  ) -> Result<Option<HashSet<Uuid>>, AppError> {
    if self.collab_info(database).await? != Some((self.workspace, CollabType::Database, true)) {
      return Ok(None);
    }
    let database_id = database.to_string();
    let Some(meta) = self.catalog().await?.get_database_meta(&database_id) else {
      return Ok(None);
    };
    let collab = self.load_collab(database, CollabType::Database).await?;
    let body = DatabaseBody::from_collab(
      &collab,
      Arc::new(NoPersistenceDatabaseCollabService::new(default_client_id())),
      None,
    )
    .ok_or_else(|| AppError::Internal(InvalidDatabaseBody.into()))?;
    let Some(inline_id) = get_inline_view_id(&collab) else {
      return Ok(None);
    };
    let txn = collab.transact();
    let Some(inline) = body.views.get_view(&txn, &inline_id) else {
      return Ok(None);
    };
    if !inline.is_inline || inline.database_id != database_id {
      return Ok(None);
    }

    // The importer's registered external view is the actual CSV page. The synthetic inline
    // view supplies the row order. A visible alias cannot grant access past a hidden parent.
    let registered: HashSet<_> = meta
      .linked_views
      .iter()
      .filter(|view| view.as_str() != inline_id)
      .map(String::as_str)
      .collect();
    let views = body.views.get_all_views_meta(&txn);
    let linked: HashSet<_> = views
      .iter()
      .filter(|view| !view.is_inline)
      .map(|view| view.id.as_str())
      .collect();
    if registered.is_empty()
      || registered != linked
      || self.folder.get_view(&inline_id, self.uid).is_some()
      || self.restrictions.contains(&inline_id)
    {
      return Ok(None);
    }
    for view in registered {
      if !self.folder.get_view(view, self.uid).is_some_and(|view| {
        matches!(
          view.layout,
          ViewLayout::Grid | ViewLayout::Calendar | ViewLayout::Board
        )
      }) || !matches!(self.folder_parent(view)?, FolderParent::Visible)
      {
        return Ok(None);
      }
    }

    Ok(Some(
      inline
        .row_orders
        .into_iter()
        .filter_map(|row| Uuid::parse_str(&row.id).ok())
        .collect(),
    ))
  }
}

fn database_directory_candidates(
  mut metas: Vec<DatabaseMeta>,
  view_id: Option<&str>,
  mut folder_parent: impl FnMut(&str) -> Result<FolderParent, AppError>,
) -> Result<Vec<DatabaseMeta>, AppError> {
  if let Some(view_id) = view_id {
    let claims_view = |meta: &DatabaseMeta| meta.linked_views.iter().any(|id| id == view_id);
    let Some(index) = metas.iter().position(claims_view) else {
      return Ok(Vec::new());
    };
    let target = metas.swap_remove(index);
    // Physical authorization reads the catalog by canonical database UUID. A second
    // record for that key or a competing view claim makes the mapping ambiguous.
    let Ok(database_id) = Uuid::parse_str(&target.database_id) else {
      return Ok(Vec::new());
    };
    if database_id.to_string() != target.database_id
      || target
        .linked_views
        .iter()
        .filter(|id| id.as_str() == view_id)
        .count()
        != 1
      || metas.iter().any(|meta| {
        claims_view(meta) || Uuid::parse_str(&meta.database_id).ok() == Some(database_id)
      })
      || !matches!(folder_parent(view_id)?, FolderParent::Visible)
    {
      return Ok(Vec::new());
    }
    metas = vec![target];
  }

  let mut candidates = Vec::with_capacity(metas.len());
  for meta in metas {
    // Preserve every alias for the physical database authorization that follows.
    if has_visible_database_links(meta.linked_views.iter().map(|id| folder_parent(id)))? {
      candidates.push(meta);
    }
  }
  Ok(candidates)
}

fn has_visible_database_links(
  parents: impl IntoIterator<Item = Result<FolderParent, AppError>>,
) -> Result<bool, AppError> {
  let mut has_visible = false;
  for parent in parents {
    match parent? {
      FolderParent::Visible => has_visible = true,
      FolderParent::Hidden | FolderParent::OrphanDocument => return Ok(false),
      // The catalog also lists an inline view, which has no folder entry.
      FolderParent::Missing => {},
    }
  }
  Ok(has_visible)
}

async fn filter_database_directory(
  metas: Vec<DatabaseMeta>,
  mut check: impl AsyncFnMut(Uuid) -> Result<bool, AppError>,
) -> Result<Vec<DatabaseMeta>, AppError> {
  let mut visible = Vec::with_capacity(metas.len());
  for meta in metas {
    let Ok(database) = Uuid::parse_str(&meta.database_id) else {
      continue;
    };
    match check(database).await {
      Ok(true) => visible.push(meta),
      Ok(false)
      | Err(
        AppError::NotEnoughPermissions | AppError::RecordNotFound(_) | AppError::RecordDeleted(_),
      ) => {},
      // Older catalog entries may reference a live collab without a database schema.
      Err(AppError::Internal(err)) if err.is::<InvalidDatabaseBody>() => {},
      Err(err) => {
        tracing::warn!(code = err.code().value(), "Database directory read failed");
        let timed_out = "Database directory timed out";
        return Err(match err {
          AppError::ActionTimeout(_) => AppError::ActionTimeout(timed_out.into()),
          AppError::RequestTimeout(_) => AppError::RequestTimeout(timed_out.into()),
          _ => AppError::Internal(anyhow::anyhow!("Database directory unavailable")),
        });
      },
    }
  }
  Ok(visible)
}

#[cfg(test)]
mod directory_tests {
  use super::*;

  fn directory() -> Vec<DatabaseMeta> {
    (1..=151)
      .map(|n| DatabaseMeta {
        database_id: Uuid::from_u128(n).to_string(),
        created_at: 0,
        linked_views: vec![Uuid::from_u128(1000 + n).to_string()],
      })
      .collect()
  }

  #[test]
  fn directory_rejects_hidden_ancestry_even_with_a_visible_alias() {
    use FolderParent::{Hidden, Missing, OrphanDocument, Visible};
    assert!(has_visible_database_links([Ok(Missing), Ok(Visible)]).unwrap());
    assert!(!has_visible_database_links([Ok(Missing), Ok(Hidden)]).unwrap());
    assert!(!has_visible_database_links([Ok(Visible), Ok(Hidden)]).unwrap());
    assert!(!has_visible_database_links([Ok(Visible), Ok(OrphanDocument)]).unwrap());
    assert!(!has_visible_database_links([Ok(Missing)]).unwrap());
  }

  #[tokio::test]
  async fn scoped_directory_authorizes_only_the_one_registered_database_and_all_its_aliases() {
    let mut metas = directory();
    let target = metas[70].linked_views[0].clone();
    let alias = Uuid::from_u128(2010).to_string();
    metas[70].linked_views.push(alias.clone());
    let mut checked_views = HashSet::new();
    let candidates = database_directory_candidates(metas, Some(&target), |view| {
      checked_views.insert(view.to_string());
      Ok(FolderParent::Visible)
    })
    .unwrap();
    assert_eq!(
      checked_views,
      HashSet::from([target.clone(), alias.clone()])
    );
    let mut checked = Vec::new();
    let visible = filter_database_directory(candidates, async |id| {
      checked.push(id);
      Ok(true)
    })
    .await
    .unwrap();
    assert_eq!(checked, [Uuid::from_u128(71)]);
    assert_eq!(visible[0].linked_views, [target, alias]);
  }

  #[test]
  fn scoped_directory_omits_hidden_or_missing_targets_and_targets_with_a_hidden_alias() {
    let mut metas = directory();
    let target = metas[0].linked_views[0].clone();
    let alias = Uuid::from_u128(2010).to_string();
    metas[0].linked_views.push(alias.clone());
    for hidden in [&target, &alias] {
      let visible = database_directory_candidates(metas.clone(), Some(&target), |view| {
        Ok(if view == hidden {
          FolderParent::Hidden
        } else {
          FolderParent::Visible
        })
      })
      .unwrap();
      assert!(visible.is_empty());
    }
    let missing = database_directory_candidates(metas.clone(), Some(&target), |view| {
      Ok(if view == target {
        FolderParent::Missing
      } else {
        FolderParent::Visible
      })
    })
    .unwrap();
    assert!(missing.is_empty());
    let unknown = Uuid::from_u128(9999).to_string();
    assert!(
      database_directory_candidates(metas, Some(&unknown), |_| panic!("unrelated view"))
        .unwrap()
        .is_empty()
    );
  }

  #[test]
  fn scoped_directory_rejects_competing_view_or_database_records_before_visibility_filtering() {
    let mut metas = directory();
    let target = metas[0].linked_views[0].clone();
    metas[1].linked_views.push(target.clone());
    assert!(
      database_directory_candidates(metas.clone(), Some(&target), |_| panic!("ambiguous view"))
        .unwrap()
        .is_empty()
    );
    metas[1].linked_views.pop();
    metas[1].database_id = metas[0].database_id.clone();
    assert!(
      database_directory_candidates(metas, Some(&target), |_| panic!("ambiguous database"))
        .unwrap()
        .is_empty()
    );
  }

  #[test]
  fn scoped_directory_rejects_duplicated_alias_and_equivalent_database_ids() {
    let mut metas = directory();
    let target = metas[0].linked_views[0].clone();
    metas[0].linked_views.push(target.clone());
    assert!(
      database_directory_candidates(metas.clone(), Some(&target), |_| panic!("duplicate alias"))
        .unwrap()
        .is_empty()
    );
    metas[0].linked_views.pop();
    let database_id = "abcdef12-3456-4567-89ab-0123456789ab";
    metas[0].database_id = database_id.to_string();
    metas[1].database_id = database_id.to_uppercase();
    assert!(
      database_directory_candidates(metas, Some(&target), |_| panic!("duplicate database"))
        .unwrap()
        .is_empty()
    );
  }

  #[tokio::test]
  async fn directory_keeps_visible_entries_in_order_and_omits_hidden_and_gone_entries() {
    let mut entries = directory();
    entries[5].database_id = "invalid".into();
    let entries =
      database_directory_candidates(entries, None, |_| Ok(FolderParent::Visible)).unwrap();
    let mut checked = Vec::new();
    let visible = filter_database_directory(entries, async |id| {
      let n = id.as_u128();
      checked.push(n);
      match n {
        2 => Ok(false),
        3 => Err(AppError::NotEnoughPermissions),
        4 => Err(AppError::RecordNotFound("gone".into())),
        5 => Err(AppError::RecordDeleted("deleted".into())),
        7 => Err(AppError::Internal(InvalidDatabaseBody.into())),
        _ => Ok(true),
      }
    })
    .await
    .unwrap();

    assert_eq!(checked, (1..=151).filter(|n| *n != 6).collect::<Vec<_>>());
    assert_eq!(
      visible
        .into_iter()
        .map(|m| m.database_id)
        .collect::<Vec<_>>(),
      (1..=151)
        .filter(|n| !(2..=7).contains(n))
        .map(|n| Uuid::from_u128(n).to_string())
        .collect::<Vec<_>>()
    );
  }

  #[tokio::test]
  async fn directory_propagates_timeout_instead_of_returning_partial_success() {
    let mut checked = 0;
    let result = filter_database_directory(directory(), async |_| {
      checked += 1;
      if checked == 78 {
        Err(AppError::ActionTimeout("pool unavailable".into()))
      } else {
        Ok(true)
      }
    })
    .await;
    assert!(matches!(
      result,
      Err(AppError::ActionTimeout(message)) if message == "Database directory timed out"
    ));
    assert_eq!(checked, 78);
    let failed = filter_database_directory(directory(), async |_| {
      Err(AppError::Internal(anyhow::anyhow!(
        "unrelated storage failure"
      )))
    })
    .await;
    assert!(matches!(
      failed,
      Err(AppError::Internal(error)) if error.to_string() == "Database directory unavailable"
    ));
  }
}
