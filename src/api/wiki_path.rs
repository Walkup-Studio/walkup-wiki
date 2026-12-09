use crate::biz::authentication::jwt::UserUuid;
use crate::biz::workspace::page_view::{
  check_folder_page_access, require_current_workspace_member,
};
use crate::state::AppState;
use actix_web::web::{self, Data, Json, JsonConfig};
use actix_web::{Resource, Result};
use app_error::AppError;
use appflowy_collaborate::ws2::WorkspaceCollabInstanceCache;
use database::workspace::select_workspace;
use serde::{Deserialize, Serialize};
use shared_entity::response::{AppResponse, JsonAppResponse};
use sqlx::PgPool;
use uuid::Uuid;

const TITLE_SLUG_LENGTH: usize = 64;
const MAX_SEGMENT_BYTES: usize = TITLE_SLUG_LENGTH * 4 + 21;
const WORKSPACE_ROUTE_NAMES: &[&str] = &[
  "trash",
  "invited",
  "accept-guest-invitation",
  "approve-guest-conversion",
  "approve-request",
];

#[derive(Deserialize)]
struct WikiPathRequest {
  workspace: String,
  page: Option<String>,
}

#[derive(Serialize)]
struct WikiPath {
  workspace_id: Uuid,
  workspace_slug: String,
  #[serde(skip_serializing_if = "Option::is_none")]
  page_id: Option<Uuid>,
  #[serde(skip_serializing_if = "Option::is_none")]
  page_slug: Option<String>,
}

pub fn wiki_path_resource() -> Resource {
  web::resource("/api/wiki/path")
    .app_data(JsonConfig::default().limit(2048))
    .route(web::post().to(resolve_wiki_path))
}

async fn resolve_wiki_path(
  user_uuid: UserUuid,
  state: Data<AppState>,
  request: Json<WikiPathRequest>,
) -> Result<JsonAppResponse<WikiPath>> {
  let uid = state.user_cache.get_user_uid(&user_uuid).await?;
  let pool = &state.pg_pool;
  let workspace_id = workspace_id_from_segment(pool, &request.workspace).await?;
  require_current_workspace_member(pool, uid, &workspace_id)
    .await
    .map_err(hide_unavailable_path)?;
  // Imports grant the owner membership before committing the workspace.
  let workspace = select_workspace(pool, &workspace_id)
    .await
    .map_err(hide_unavailable_path)?;
  if workspace.deleted_at.is_some() {
    return Err(path_not_found().into());
  }

  let page = if let Some(segment) = request.page.as_deref() {
    let target = page_id_from_segment(pool, workspace_id, segment).await?;
    let folder = state
      .ws_server
      .get_folder(workspace_id)
      .await
      .map_err(hide_unavailable_path)?;
    let target_id = target.to_string();
    check_folder_page_access(&folder, uid, &workspace_id, &target_id)
      .map_err(hide_unavailable_path)?;
    let view = folder
      .get_view(&target_id, uid)
      .ok_or_else(path_not_found)?;
    Some((target, view.name.clone()))
  } else {
    None
  };

  let workspace_slug = match assigned_slug(pool, workspace_id, workspace_id).await? {
    Some(slug) => slug,
    None => {
      let title = workspace.workspace_name.as_deref().unwrap_or_default();
      assign_slug(pool, workspace_id, workspace_id, title).await?
    },
  };
  let (page_id, page_slug) = match page {
    Some((page_id, title)) => {
      let slug = match assigned_slug(pool, workspace_id, page_id).await? {
        Some(slug) => slug,
        None => assign_slug(pool, workspace_id, page_id, &title).await?,
      };
      (Some(page_id), Some(slug))
    },
    None => (None, None),
  };

  Ok(
    AppResponse::Ok()
      .with_data(WikiPath {
        workspace_id,
        workspace_slug,
        page_id,
        page_slug,
      })
      .into(),
  )
}

async fn workspace_id_from_segment(pool: &PgPool, segment: &str) -> Result<Uuid, AppError> {
  if let Ok(id) = Uuid::parse_str(segment) {
    return Ok(id);
  }
  validate_slug(segment)?;
  sqlx::query_scalar(
    "SELECT workspace_id FROM public.wiki_path WHERE target_id = workspace_id AND slug = $1",
  )
  .bind(segment)
  .fetch_optional(pool)
  .await?
  .ok_or_else(path_not_found)
}

async fn page_id_from_segment(
  pool: &PgPool,
  workspace_id: Uuid,
  segment: &str,
) -> Result<Uuid, AppError> {
  if let Ok(id) = Uuid::parse_str(segment) {
    return (id != workspace_id)
      .then_some(id)
      .ok_or_else(path_not_found);
  }
  validate_slug(segment)?;
  sqlx::query_scalar(
    "SELECT target_id FROM public.wiki_path WHERE workspace_id = $1 AND target_id <> workspace_id AND slug = $2",
  )
  .bind(workspace_id)
  .bind(segment)
  .fetch_optional(pool)
  .await?
  .ok_or_else(path_not_found)
}

async fn assigned_slug(
  pool: &PgPool,
  workspace_id: Uuid,
  target_id: Uuid,
) -> Result<Option<String>, AppError> {
  Ok(
    sqlx::query_scalar(
      "SELECT slug FROM public.wiki_path WHERE workspace_id = $1 AND target_id = $2",
    )
    .bind(workspace_id)
    .bind(target_id)
    .fetch_optional(pool)
    .await?,
  )
}

async fn assign_slug(
  pool: &PgPool,
  workspace_id: Uuid,
  target_id: Uuid,
  title: &str,
) -> Result<String, AppError> {
  let base = title_slug(title, workspace_id == target_id);
  for sequence in 1_u64.. {
    let slug = if sequence == 1 {
      base.clone()
    } else {
      format!("{base}-{sequence}")
    };
    let inserted: Option<String> = sqlx::query_scalar(
      "INSERT INTO public.wiki_path (workspace_id, target_id, slug) VALUES ($1, $2, $3)
       ON CONFLICT DO NOTHING RETURNING slug",
    )
    .bind(workspace_id)
    .bind(target_id)
    .bind(&slug)
    .fetch_optional(pool)
    .await?;
    if let Some(slug) = inserted {
      return Ok(slug);
    }
    // An overlapping request may already have assigned this target. The
    // previous insert waits for the conflicting transaction to finish.
    if let Some(slug) = assigned_slug(pool, workspace_id, target_id).await? {
      return Ok(slug);
    }
  }
  unreachable!("a Wiki path cannot exhaust all numeric suffixes")
}

fn title_slug(title: &str, is_workspace: bool) -> String {
  let fallback = if is_workspace { "workspace" } else { "page" };
  let mut title_slug = String::new();
  let mut remaining = TITLE_SLUG_LENGTH;
  let mut separator = false;
  for character in title.chars().flat_map(char::to_lowercase) {
    if !character.is_alphanumeric() {
      separator = !title_slug.is_empty();
      continue;
    }
    if remaining <= usize::from(separator) {
      break;
    }
    if separator {
      title_slug.push('-');
      remaining -= 1;
      separator = false;
    }
    title_slug.push(character);
    remaining -= 1;
  }
  if title_slug.is_empty() || Uuid::parse_str(&title_slug).is_ok() {
    return fallback.to_owned();
  }
  if is_workspace && WORKSPACE_ROUTE_NAMES.contains(&title_slug.as_str()) {
    title_slug.push_str("-workspace");
  }
  title_slug
}

fn validate_slug(slug: &str) -> Result<(), AppError> {
  if slug.is_empty()
    || slug.len() > MAX_SEGMENT_BYTES
    || !slug.chars().all(|c| c.is_alphanumeric() || c == '-')
  {
    return Err(path_not_found());
  }
  Ok(())
}

fn path_not_found() -> AppError {
  AppError::RecordNotFound("Wiki path not found".into())
}

fn hide_unavailable_path(error: AppError) -> AppError {
  match error {
    AppError::NotEnoughPermissions | AppError::RecordNotFound(_) | AppError::RecordDeleted(_) => {
      path_not_found()
    },
    other => other,
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn creates_readable_slugs_from_page_and_workspace_titles() {
    assert_eq!(title_slug("✅  To-dos", false), "to-dos");
    assert_eq!(title_slug("My Workspace", true), "my-workspace");
    assert_eq!(title_slug("Équipe / 日本語", false), "équipe-日本語");
    assert_eq!(title_slug("✨", false), "page");
    assert_eq!(title_slug("", true), "workspace");
  }

  #[test]
  fn reserves_application_routes_and_legacy_id_shapes() {
    for name in WORKSPACE_ROUTE_NAMES {
      assert_eq!(title_slug(name, true), format!("{name}-workspace"));
      assert_eq!(title_slug(name, false), *name);
    }
    assert_eq!(
      title_slug("42ff4156-1738-4d1f-9929-7529192c4e77", false),
      "page"
    );
    assert_eq!(
      title_slug("42ff415617384d1f99297529192c4e77", true),
      "workspace"
    );
  }

  #[test]
  fn bounds_generated_and_received_path_segments() {
    let title = format!("{} Next", "文".repeat(TITLE_SLUG_LENGTH - 1));
    let slug = title_slug(&title, false);
    assert_eq!(slug, "文".repeat(TITLE_SLUG_LENGTH - 1));
    assert!(validate_slug(&format!("{slug}-10")).is_ok());
    assert!(validate_slug("team/notes").is_err());
    assert!(validate_slug(&"x".repeat(MAX_SEGMENT_BYTES + 1)).is_err());
  }
}
