use crate::biz::collab::folder_view::get_self_and_ancestor_views;
use crate::biz::collab::ops::get_latest_workspace_database;
use crate::biz::collab::utils::{
  get_latest_collab_database_body, get_latest_collab_database_row_body,
};
use crate::state::AppState;
use app_error::AppError;
use collab_database::database::get_inline_view_id;
use collab_database::rows::RowDetail;
use collab_database::workspace_database::WorkspaceDatabase;
use collab_entity::CollabType;
use collab_folder::{Folder, ViewLayout};
use database::collab::GetCollabOrigin;
use database_entity::dto::AFRole;
use sqlx::types::Uuid;
use std::collections::{HashMap, HashSet};

enum FolderParent {
  Visible,
  Hidden,
  OrphanDocument,
  Missing,
}

pub(super) struct AttachmentParents<'a> {
  state: &'a AppState,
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

impl<'a> AttachmentParents<'a> {
  pub(super) fn new(
    state: &'a AppState,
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
      state,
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

  pub(super) async fn allows(&mut self, parent: &str) -> Result<bool, AppError> {
    let Ok(parent) = Uuid::parse_str(parent) else {
      return Ok(self.owner);
    };
    if parent == self.workspace {
      return Ok(true);
    }
    if let Some(allowed) = self.allowed.get(&parent) {
      return Ok(*allowed);
    }
    let allowed = self.allows_uuid(parent).await?;
    self.allowed.insert(parent, allowed);
    Ok(allowed)
  }

  async fn allows_uuid(&mut self, parent: Uuid) -> Result<bool, AppError> {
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
          self.allows_row(row_id, Some(parent)).await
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
    let views = get_self_and_ancestor_views(self.folder, parent, self.uid)?;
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
    .fetch_optional(&self.state.pg_pool)
    .await?;
    Ok(info.map(|(workspace, kind, live)| (workspace, CollabType::from(kind), live)))
  }

  async fn catalog(&mut self) -> Result<&WorkspaceDatabase, AppError> {
    if self.catalog.is_none() {
      let (_, catalog) = get_latest_workspace_database(
        &self.state.collab_storage,
        &self.state.pg_pool,
        GetCollabOrigin::Server,
        self.workspace,
      )
      .await?;
      self.catalog = Some(catalog);
    }
    Ok(self.catalog.as_ref().unwrap())
  }

  pub(super) async fn load_row_documents<'b>(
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
    let mut transaction = self.state.pg_pool.begin().await?;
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
    let (collab, body) =
      get_latest_collab_database_row_body(&self.state.collab_storage, self.workspace, row).await?;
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
    let (collab, body) =
      get_latest_collab_database_body(&self.state.collab_storage, self.workspace, database).await?;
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
