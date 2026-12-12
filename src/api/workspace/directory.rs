use crate::biz::authentication::jwt::UserUuid;
use crate::biz::workspace::ops::require_current_workspace_owner;
use crate::state::AppState;
use actix_web::dev::HttpServiceFactory;
use actix_web::http::header::CACHE_CONTROL;
use actix_web::middleware::DefaultHeaders;
use actix_web::{web, Result};
use app_error::{AppError, ErrorCode};
use serde::{Deserialize, Serialize};
use shared_entity::response::{AppResponse, AppResponseError, JsonAppResponse};
use std::collections::HashSet;
use std::path::Path;
use tokio::io::AsyncReadExt;
use uuid::Uuid;
use validator::ValidateEmail;

const MAX_SNAPSHOT_BYTES: u64 = 4 * 1024 * 1024;
const MAX_ENTRIES: usize = 10_000;
const MAX_CLOCK_SKEW_SECONDS: i64 = 300;

pub(super) fn resource() -> impl HttpServiceFactory {
  web::resource("/{workspace_id}/directory")
    .wrap(DefaultHeaders::new().add((CACHE_CONTROL, "private, no-store")))
    .route(web::get().to(get_directory))
}

pub(super) fn enabled_for(
  workspace: Uuid,
  owner: Uuid,
  workspace_setting: Option<&str>,
  owner_setting: Option<&str>,
) -> bool {
  !workspace.is_nil()
    && !owner.is_nil()
    && workspace_setting.and_then(|s| s.parse().ok()) == Some(workspace)
    && owner_setting.and_then(|s| s.parse().ok()) == Some(owner)
}

async fn get_directory(
  user_uuid: UserUuid,
  workspace_id: web::Path<Uuid>,
  state: web::Data<AppState>,
) -> Result<JsonAppResponse<Snapshot>> {
  let workspace_id = workspace_id.into_inner();
  if !enabled_for(
    workspace_id,
    *user_uuid,
    std::env::var("WIKI_DIRECTORY_WORKSPACE_ID").ok().as_deref(),
    std::env::var("WIKI_DIRECTORY_OWNER_ID").ok().as_deref(),
  ) {
    return Err(AppError::NotEnoughPermissions.into());
  }

  // The configured identity must still own this workspace at the time of the request.
  let uid = state
    .user_cache
    .get_user_uid(&user_uuid)
    .await
    .map_err(|_| unavailable())?;
  require_current_workspace_owner(&state.pg_pool, uid, &workspace_id)
    .await
    .map_err(|error| match error {
      AppError::NotEnoughPermissions => AppResponseError::from(error),
      _ => unavailable(),
    })?;

  let file = std::env::var_os("WIKI_DIRECTORY_SNAPSHOT_FILE").ok_or_else(unavailable)?;
  let mut snapshot = read_snapshot(Path::new(&file)).await?;
  snapshot.people_restore_enabled = super::people_restore::configured().then_some(true);
  Ok(AppResponse::Ok().with_data(snapshot).into())
}

fn unavailable() -> AppResponseError {
  AppResponseError::new(
    ErrorCode::ServiceTemporaryUnavailable,
    "Directory temporarily unavailable",
  )
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Snapshot {
  #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
  people_restore_enabled: Option<bool>,
  pub(super) synced_at: i64,
  pub(super) entries: Vec<Entry>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Entry {
  pub(super) id: String,
  pub(super) name: String,
  email: String,
  pub(super) suspended: bool,
  pub(super) archived: bool,
}

pub(super) async fn read_snapshot(path: &Path) -> Result<Snapshot, AppResponseError> {
  let metadata = tokio::fs::metadata(path).await.map_err(|_| unavailable())?;
  if !metadata.is_file() || metadata.len() > MAX_SNAPSHOT_BYTES {
    return Err(unavailable());
  }

  // The producer publishes by rename. Read a single open file and enforce the
  // bound on the bytes actually read even if replacement raced the metadata check.
  let file = tokio::fs::File::open(path)
    .await
    .map_err(|_| unavailable())?;
  let mut bytes = Vec::new();
  file
    .take(MAX_SNAPSHOT_BYTES + 1)
    .read_to_end(&mut bytes)
    .await
    .map_err(|_| unavailable())?;
  if bytes.len() as u64 > MAX_SNAPSHOT_BYTES {
    return Err(unavailable());
  }
  parse_snapshot(&bytes, chrono::Utc::now().timestamp())
}

fn parse_snapshot(bytes: &[u8], now: i64) -> Result<Snapshot, AppResponseError> {
  let snapshot: Snapshot = serde_json::from_slice(bytes).map_err(|_| unavailable())?;
  if !(1..=now + MAX_CLOCK_SKEW_SECONDS).contains(&snapshot.synced_at)
    || !(1..=MAX_ENTRIES).contains(&snapshot.entries.len())
  {
    return Err(unavailable());
  }

  // Derived struct decoders also accept positional arrays. Require the published
  // object shape as well as typed decoding, which catches repeated field names.
  let raw: serde_json::Value = serde_json::from_slice(bytes).map_err(|_| unavailable())?;
  if !raw
    .get("entries")
    .and_then(|v| v.as_array())
    .is_some_and(|entries| entries.iter().all(|entry| entry.is_object()))
  {
    return Err(unavailable());
  }

  let mut ids = HashSet::new();
  let mut emails = HashSet::new();
  for entry in &snapshot.entries {
    let email = entry.email.to_ascii_lowercase();
    if entry.id.is_empty()
      || !entry.id.bytes().all(|b| b.is_ascii_graphic())
      || entry.name.chars().any(char::is_control)
      || !email.ends_with("@walkup.studio")
      || !email.validate_email()
      || !ids.insert(&entry.id)
      || !emails.insert(email)
    {
      return Err(unavailable());
    }
  }
  Ok(snapshot)
}

#[cfg(test)]
mod tests {
  use super::*;
  use actix_web::{test as http, App};
  use secrecy::Secret;
  use serde_json::{json, Value};

  fn fixture() -> Value {
    json!({
      "synced_at": 1000,
      "entries": [{
        "id": "staff-1",
        "name": "Example Person",
        "email": "example@walkup.studio",
        "suspended": true,
        "archived": true
      }]
    })
  }

  fn rejected(input: Value) {
    let error = parse_snapshot(&serde_json::to_vec(&input).unwrap(), 1000)
      .err()
      .unwrap();
    assert_eq!(error.code, ErrorCode::ServiceTemporaryUnavailable);
    assert_eq!(error.message, "Directory temporarily unavailable");
  }

  #[test]
  fn both_configured_ids_must_match_the_signed_in_owner_and_workspace() {
    let workspace = Uuid::new_v4();
    let owner = Uuid::new_v4();
    let workspace_id = workspace.to_string();
    let owner_id = owner.to_string();
    let workspace_setting = Some(workspace_id.as_str());
    let owner_setting = Some(owner_id.as_str());
    assert!(enabled_for(
      workspace,
      owner,
      workspace_setting,
      owner_setting
    ));
    for invalid in [
      None,
      Some(""),
      Some("bad-id"),
      Some("00000000-0000-0000-0000-000000000000"),
    ] {
      assert!(!enabled_for(workspace, owner, invalid, owner_setting));
      assert!(!enabled_for(workspace, owner, workspace_setting, invalid));
    }
    assert!(!enabled_for(
      Uuid::new_v4(),
      owner,
      workspace_setting,
      owner_setting
    ));
    assert!(!enabled_for(
      workspace,
      Uuid::new_v4(),
      workspace_setting,
      owner_setting
    ));
  }

  #[actix_web::test]
  async fn workspace_directory_requires_login_and_disallows_mutations() {
    let app = http::init_service(
      App::new()
        .app_data(web::Data::new(Secret::new(String::from(
          "test signing key",
        ))))
        .service(super::super::workspace_scope(false)),
    )
    .await;
    let path = format!("/api/workspace/{}/directory", Uuid::new_v4());
    for (request, status) in [
      (http::TestRequest::get(), 401),
      (http::TestRequest::post(), 405),
    ] {
      let response = http::call_service(&app, request.uri(&path).to_request()).await;
      assert_eq!(response.status().as_u16(), status);
      assert_eq!(
        response.headers().get(CACHE_CONTROL).unwrap(),
        "private, no-store"
      );
    }
  }

  #[test]
  fn only_complete_walkup_snapshots_are_accepted() {
    let good = fixture();
    let data = parse_snapshot(&serde_json::to_vec(&good).unwrap(), 990).unwrap();
    assert_eq!(
      serde_json::to_value(AppResponse::Ok().with_data(data)).unwrap()["data"],
      good
    );
    for timestamp in [json!(0), json!(-1), json!(1301), json!("1000"), json!(1.5)] {
      let mut invalid = fixture();
      invalid["synced_at"] = timestamp;
      rejected(invalid);
    }
    for email in [
      "x@walkup.studio.example",
      "x@sub.walkup.studio",
      "@walkup.studio",
      "x@example.org@walkup.studio",
      "x @walkup.studio",
    ] {
      let mut invalid = fixture();
      invalid["entries"][0]["email"] = json!(email);
      rejected(invalid);
    }
    for (field, value) in [
      ("id", json!("")),
      ("name", json!(false)),
      ("suspended", json!("true")),
      ("archived", Value::Null),
      ("unexpected", json!("private")),
    ] {
      let mut invalid = fixture();
      invalid["entries"][0][field] = value;
      rejected(invalid);
    }
    let mut extra = fixture();
    extra["secret"] = json!("private");
    rejected(extra);
    rejected(json!({"synced_at": 1000, "entries": []}));
    rejected(json!([1000, good["entries"]]));
    rejected(json!({"synced_at": 1000, "entries": [
      ["staff-1", "Example", "example@walkup.studio", false, true]
    ]}));
  }

  #[test]
  fn duplicate_ids_or_case_insensitive_emails_reject_the_entire_snapshot() {
    for (key, value) in [("email", "other@walkup.studio"), ("id", "staff-2")] {
      let mut data = fixture();
      let mut duplicate = data["entries"][0].clone();
      duplicate["email"] = json!("EXAMPLE@walkup.studio");
      duplicate[key] = json!(value);
      data["entries"].as_array_mut().unwrap().push(duplicate);
      rejected(data);
    }
  }

  #[tokio::test]
  async fn each_read_observes_atomic_replacement_and_rejects_bad_files() {
    let dir = std::env::temp_dir().join(format!("wiki-roster-{}", Uuid::new_v4()));
    tokio::fs::create_dir(&dir).await.unwrap();
    let path = dir.join("snapshot.json");
    assert!(read_snapshot(&path).await.is_err());
    let temp = dir.join("next.json");
    for synced_at in [1000, 1001] {
      let mut data = fixture();
      data["synced_at"] = json!(synced_at);
      tokio::fs::write(&temp, serde_json::to_vec(&data).unwrap())
        .await
        .unwrap();
      tokio::fs::rename(&temp, &path).await.unwrap();
      assert_eq!(read_snapshot(&path).await.unwrap().synced_at, synced_at);
    }
    tokio::fs::write(&path, b"{").await.unwrap();
    assert!(read_snapshot(&path).await.is_err());
    tokio::fs::File::create(&path)
      .await
      .unwrap()
      .set_len(MAX_SNAPSHOT_BYTES + 1)
      .await
      .unwrap();
    assert!(read_snapshot(&path).await.is_err());
    tokio::fs::remove_file(&path).await.unwrap();
    tokio::fs::remove_dir(&dir).await.unwrap();
  }
}
