use actix_web::cookie_0_18::{time::Duration, Cookie, SameSite};
use actix_web::error::{ErrorForbidden, ErrorServiceUnavailable, ErrorUnauthorized};
use actix_web::http::header::{AUTHORIZATION, CACHE_CONTROL, ORIGIN};
use actix_web::{web::Data, FromRequest, HttpRequest, HttpResponse, Result};
use chrono::Utc;
use redis::AsyncCommands;
use uuid::Uuid;

use crate::biz::authentication::jwt::{Authorization, UserUuid};
use crate::state::AppState;

const COOKIE_NAME: &str = "appflowy_attachment";
const COOKIE_PATH: &str = "/api/file_storage";
const MAX_SESSION_SECONDS: i64 = 300;

fn session_id(req: &HttpRequest) -> Option<Uuid> {
  Uuid::parse_str(req.cookie_0_18(COOKIE_NAME)?.value()).ok()
}

fn key(session: Uuid) -> String {
  format!("attachment_session:{session}")
}

fn check_origin(req: &HttpRequest, state: &AppState) -> Result<bool> {
  let url = reqwest::Url::parse(&state.config.appflowy_web_url)
    .map_err(|_| ErrorForbidden("Invalid attachment origin"))?;
  let secure = url.scheme() == "https";
  let local =
    url.scheme() == "http" && matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
  if !secure && !local {
    return Err(ErrorForbidden("Attachment sessions require HTTPS"));
  }
  if let Some(origin) = req.headers().get(ORIGIN) {
    if origin.to_str().ok() != Some(url.origin().ascii_serialization().as_str()) {
      return Err(ErrorForbidden("Attachment origin does not match"));
    }
  }
  if let Some(site) = req.headers().get("sec-fetch-site") {
    if !matches!(site.to_str(), Ok("same-origin" | "none")) {
      return Err(ErrorForbidden("Attachment session is same-origin"));
    }
  }
  Ok(secure)
}

fn cookie(value: String, secure: bool, seconds: i64) -> Cookie<'static> {
  Cookie::build((COOKIE_NAME, value))
    .path(COOKIE_PATH)
    .http_only(true)
    .secure(secure)
    .same_site(SameSite::Strict)
    .max_age(Duration::seconds(seconds))
    .build()
}

pub(super) async fn start(
  auth: Authorization,
  req: HttpRequest,
  state: Data<AppState>,
) -> Result<HttpResponse> {
  let secure = check_origin(&req, &state)?;
  let user = auth.uuid()?;
  let now = Utc::now().timestamp();
  let ttl = auth
    .claims
    .exp
    .and_then(|expires| expires.checked_sub(now))
    .filter(|ttl| *ttl > 0)
    .ok_or_else(|| ErrorUnauthorized("Expired attachment session"))?
    .min(MAX_SESSION_SECONDS);
  let id = Uuid::new_v4();
  let mut connection = state.redis_connection_manager.clone();
  if let Some(old_id) = session_id(&req) {
    connection
      .del::<_, ()>(key(old_id))
      .await
      .map_err(|_| ErrorServiceUnavailable("Attachment session store unavailable"))?;
  }
  connection
    .set_ex::<_, _, ()>(key(id), user.to_string(), ttl as u64)
    .await
    .map_err(|_| ErrorServiceUnavailable("Attachment session store unavailable"))?;
  Ok(
    HttpResponse::NoContent()
      .insert_header((CACHE_CONTROL, "no-store"))
      .cookie_0_18(cookie(id.to_string(), secure, ttl))
      .finish(),
  )
}

pub(super) async fn end(req: HttpRequest, state: Data<AppState>) -> Result<HttpResponse> {
  let secure = check_origin(&req, &state)?;
  if let Some(id) = session_id(&req) {
    state
      .redis_connection_manager
      .clone()
      .del::<_, ()>(key(id))
      .await
      .map_err(|_| ErrorServiceUnavailable("Attachment session store unavailable"))?;
  }
  Ok(
    HttpResponse::NoContent()
      .insert_header((CACHE_CONTROL, "no-store"))
      .cookie_0_18(cookie(String::new(), secure, 0))
      .finish(),
  )
}

pub(super) async fn read_identity(req: &HttpRequest, state: &AppState) -> Result<Uuid> {
  // An explicit bearer header takes precedence. Invalid credentials never fall back to a cookie.
  if req.headers().contains_key(AUTHORIZATION) {
    return Ok(*UserUuid::extract(req).await?);
  }
  check_origin(req, state)?;
  let id = session_id(req).ok_or_else(|| ErrorUnauthorized("Attachment sign-in required"))?;
  let user: Option<String> = state
    .redis_connection_manager
    .clone()
    .get(key(id))
    .await
    .map_err(|_| ErrorServiceUnavailable("Attachment session store unavailable"))?;
  user
    .and_then(|value| Uuid::parse_str(&value).ok())
    .ok_or_else(|| ErrorUnauthorized("Attachment sign-in required"))
}
