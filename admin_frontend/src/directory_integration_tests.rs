//! Loopback HTTP fixtures exercise the same admin routes and Redis operations as the binary.
//! Run with `cargo test -p admin_frontend --bin admin_frontend admin_directory_sync -- --ignored`.
//! Set WIKI_DIRECTORY_TEST_REDIS_SERVER when redis-server is outside PATH.
use super::*;
use crate::{
  config::OAuthConfig, directory_source::DirectorySource, directory_store::DirectoryStore,
  session::UserSession,
};
use axum::{
  extract::{Query, State},
  http::{HeaderMap, StatusCode},
  response::{IntoResponse, Response},
  Json,
};
use reqwest::{Client, Method};
use serde_json::{json, Value};
use std::{
  collections::HashMap,
  path::{Path, PathBuf},
  process::{Child, Command, Stdio},
  sync::{
    atomic::{AtomicUsize, Ordering::SeqCst},
    Arc, Mutex,
  },
  time::Duration,
};
use tokio::{sync::Notify, time::timeout};

const DIRECTORY: &str = "/web/admin/directory";
const ADMIN: &str = "fixture-admin";
const DEMOTED: &str = "fixture-demoted";
const USERS: &str = "/admin/directory/v1/users";

struct RedisFixture {
  child: Child,
  dir: PathBuf,
}

impl RedisFixture {
  async fn start() -> (Self, redis::aio::ConnectionManager) {
    let dir = std::env::temp_dir().join(format!(
      "wd-{}",
      &uuid::Uuid::new_v4().simple().to_string()[..12]
    ));
    std::fs::create_dir(&dir).unwrap();
    let socket = dir.join("redis.sock");
    let bin =
      std::env::var_os("WIKI_DIRECTORY_TEST_REDIS_SERVER").unwrap_or_else(|| "redis-server".into());
    let child = Command::new(bin)
      .current_dir(&dir)
      .args([
        "--port",
        "0",
        "--save",
        "",
        "--appendonly",
        "no",
        "--unixsocketperm",
        "700",
        "--unixsocket",
      ])
      .arg(&socket)
      .stdout(Stdio::null())
      .spawn()
      .expect("install redis-server or set WIKI_DIRECTORY_TEST_REDIS_SERVER to its executable");
    let mut fixture = Self { child, dir };
    let client = redis::Client::open(format!("redis+unix://{}", socket.display())).unwrap();
    timeout(Duration::from_secs(5), async {
      loop {
        assert!(
          fixture.child.try_wait().unwrap().is_none(),
          "test Redis exited before startup"
        );
        if client.get_multiplexed_async_connection().await.is_ok() {
          break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
      }
    })
    .await
    .expect("test Redis startup timed out");
    (fixture, client.get_connection_manager().await.unwrap())
  }
}

impl Drop for RedisFixture {
  fn drop(&mut self) {
    let _ = self.child.kill();
    let _ = self.child.wait();
    let _ = std::fs::remove_dir_all(&self.dir);
  }
}

#[derive(Clone, Copy, Default)]
enum Listing {
  #[default]
  Original,
  PauseSecondPage,
  FailSecondPage,
  Renamed,
  PagedRoster,
  ForeignOnly,
}

#[derive(Default)]
struct FixtureApi {
  listing: Mutex<Listing>,
  pages: AtomicUsize,
  unexpected_calls: AtomicUsize,
  at_second_page: Notify,
  resume: Notify,
}

fn user(role: &str) -> Value {
  json!({
    "id":"test-admin", "aud":"authenticated", "role":role, "email":"test@example.invalid",
    "phone":"", "app_metadata":{}, "user_metadata":{}, "created_at":"", "updated_at":""
  })
}

async fn current_user(headers: HeaderMap) -> Response {
  match headers.get("authorization").and_then(|v| v.to_str().ok()) {
    Some("Bearer fixture-admin") => Json(user("supabase_admin")).into_response(),
    Some("Bearer fixture-demoted") => Json(user("authenticated")).into_response(),
    _ => StatusCode::UNAUTHORIZED.into_response(),
  }
}

async fn google_users(
  State(api): State<Arc<FixtureApi>>,
  Query(params): Query<HashMap<String, String>>,
  headers: HeaderMap,
) -> Response {
  if headers.get("authorization").and_then(|v| v.to_str().ok())
    != Some("Bearer fixture-directory-token")
    || params.get("domain").map(String::as_str) != Some("walkup.studio")
  {
    return StatusCode::FORBIDDEN.into_response();
  }
  api.pages.fetch_add(1, SeqCst);
  let mode = *api.listing.lock().unwrap();
  match params.get("pageToken").map(String::as_str) {
    None => {
      let (email, name) = match mode {
        Listing::ForeignOnly => {
          return Json(json!({"kind":"admin#directory#users","users":[
            {"id":"foreign","primaryEmail":"external@example.invalid","name":{"fullName":"Outside Organization"}}
          ]})).into_response();
        },
        Listing::Original | Listing::PauseSecondPage | Listing::PagedRoster => {
          ("casey@walkup.studio", "Casey Example")
        },
        Listing::FailSecondPage | Listing::Renamed => ("renamed@walkup.studio", "Casey Renamed"),
      };
      Json(json!({"users":[
        {"id":"staff-1","primaryEmail":email,"name":{"fullName":name}},
        {"id":"external","primaryEmail":"external@example.invalid","name":{"fullName":"Outside Organization"}}
      ],"nextPageToken":"fixture-next"})).into_response()
    },
    Some("fixture-next") => {
      match mode {
        Listing::FailSecondPage => return StatusCode::SERVICE_UNAVAILABLE.into_response(),
        Listing::PauseSecondPage => {
          api.at_second_page.notify_one();
          api.resume.notified().await;
        },
        _ => {},
      }
      let mut users = vec![
        json!({"id":"staff-2","primaryEmail":"jordan@walkup.studio","name":{"fullName":"Jordan Example"},"suspended":true}),
      ];
      if matches!(mode, Listing::PagedRoster) {
        for i in 1..=25 {
          users.push(json!({"id":format!("fixture-{i}"),"primaryEmail":format!("sample{i:02}@walkup.studio"),"name":{"fullName":format!("Sample {i:02}")}}));
        }
      }
      Json(json!({"users":users})).into_response()
    },
    _ => StatusCode::BAD_REQUEST.into_response(),
  }
}

async fn serve(app: Router) -> String {
  let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
  let address = listener.local_addr().unwrap();
  tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
  format!("http://{address}")
}

struct Harness {
  base: String,
  http: Client,
  api: Arc<FixtureApi>,
  connection: redis::aio::ConnectionManager,
  _redis: RedisFixture,
}

impl Harness {
  async fn start() -> Self {
    let (redis, connection) = RedisFixture::start().await;
    let api = Arc::new(FixtureApi::default());
    let mock_url = serve(
      Router::new()
        .route("/user", get(current_user))
        .route(USERS, get(google_users))
        .fallback(|State(api): State<Arc<FixtureApi>>| async move {
          api.unexpected_calls.fetch_add(1, SeqCst);
          StatusCode::NOT_FOUND
        })
        .with_state(api.clone()),
    )
    .await;
    let http = Client::builder()
      .redirect(reqwest::redirect::Policy::none())
      .build()
      .unwrap();
    let token_file = redis.dir.join("token");
    std::fs::write(&token_file, "fixture-directory-token").unwrap();
    let state = AppState {
      config: Config {
        host: "127.0.0.1".into(),
        port: 0,
        path_prefix: String::new(),
        wiki_cloud_url: mock_url.clone(),
        redis_url: String::new(),
        gotrue_url: mock_url.clone(),
        oauth: OAuthConfig {
          client_id: String::new(),
          client_secret: None,
          allowable_redirect_uris: vec![],
        },
      },
      wiki_cloud_url: mock_url.clone(),
      gotrue_client: gotrue::api::Client::new(http.clone(), &mock_url),
      session_store: session::SessionStorage::new(connection.clone()),
      directory_store: DirectoryStore::new(connection.clone()),
      directory_source: DirectorySource::with_endpoint(
        token_file,
        format!("{mock_url}{USERS}").parse().unwrap(),
      ),
    };
    for id in [ADMIN, DEMOTED] {
      // Both sessions were issued to admins. GoTrue now returns a regular role for DEMOTED.
      let token = serde_json::from_value(json!({
        "access_token":id, "token_type":"bearer", "expires_in":3600, "expires_at":4102444800_i64,
        "refresh_token":"fixture-refresh","user":user("supabase_admin")
      }))
      .unwrap();
      state
        .session_store
        .put_user_session(&UserSession {
          session_id: id.into(),
          token,
        })
        .await
        .unwrap();
    }
    let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets");
    let app = Router::new()
      .nest_service("/web", web_app::router(state.clone()).with_state(state))
      .nest_service("/assets", ServeDir::new(assets));
    Self {
      base: serve(app).await,
      http,
      api,
      connection,
      _redis: redis,
    }
  }

  async fn request(
    &self,
    method: Method,
    path: &str,
    session: Option<&str>,
    form: Option<&str>,
  ) -> reqwest::Response {
    let mut req = self.http.request(method, format!("{}{path}", self.base));
    if let Some(session) = session {
      req = req.header("cookie", format!("session_id={session}"));
    }
    if let Some(form) = form {
      req = req
        .header("content-type", "application/x-www-form-urlencoded")
        .body(form.to_owned());
    }
    req.send().await.unwrap()
  }

  async fn page(&self, path: &str) -> String {
    let resp = self.request(Method::GET, path, Some(ADMIN), None).await;
    assert_eq!(resp.status(), StatusCode::OK);
    resp.text().await.unwrap()
  }

  async fn sync(&self, form: &str) {
    let resp = self
      .request(Method::POST, DIRECTORY, Some(ADMIN), Some(form))
      .await;
    assert_eq!(resp.status(), StatusCode::SEE_OTHER);
    assert_eq!(resp.headers()["location"], DIRECTORY);
  }
}

fn attribute_after<'a>(html: &'a str, prefix: &str) -> &'a str {
  html
    .split_once(prefix)
    .unwrap_or_else(|| panic!("missing {prefix}"))
    .1
    .split_once('"')
    .unwrap()
    .0
}

#[tokio::test]
#[ignore = "requires local redis-server and loopback networking"]
async fn admin_directory_sync() {
  let h = Harness::start().await;
  for (method, form) in [
    (Method::GET, None),
    (Method::POST, Some("csrf_token=invalid")),
  ] {
    let signed_out = h.request(method.clone(), DIRECTORY, None, form).await;
    assert!(signed_out.status().is_redirection());
    assert!(signed_out.headers()["location"]
      .to_str()
      .unwrap()
      .contains("/web/login"));
    let demoted = h.request(method, DIRECTORY, Some(DEMOTED), form).await;
    assert_eq!(demoted.status(), StatusCode::FORBIDDEN);
  }

  assert!(h.page("/web/admin/home").await.contains(DIRECTORY));
  let empty = h.page(DIRECTORY).await;
  assert!(empty.contains("Google Workspace Directory"));
  let csrf = attribute_after(&empty, "name=\"csrf_token\" value=\"");
  assert!(!csrf.is_empty());
  let form = format!("csrf_token={}", urlencoding::encode(csrf));
  for bad_form in ["", "csrf_token=invalid"] {
    assert_eq!(
      h.request(Method::POST, DIRECTORY, Some(ADMIN), Some(bad_form))
        .await
        .status(),
      StatusCode::FORBIDDEN
    );
  }
  assert_eq!(h.api.pages.load(SeqCst), 0);

  *h.api.listing.lock().unwrap() = Listing::PauseSecondPage;
  timeout(Duration::from_secs(5), async {
    tokio::join!(h.sync(&form), async {
      h.api.at_second_page.notified().await;
      assert!(!h.page(DIRECTORY).await.contains("Casey Example"));
      h.sync(&form).await;
      assert_eq!(h.api.pages.load(SeqCst), 2);
      h.api.resume.notify_one();
    });
  })
  .await
  .expect("overlapping sync did not finish");
  let first = h.page(DIRECTORY).await;
  for text in ["Casey Example", "Jordan Example", "Suspended", "2 added"] {
    assert!(first.contains(text), "missing {text}");
  }
  assert!(!first.contains("external@example.invalid"));

  *h.api.listing.lock().unwrap() = Listing::Original;
  h.sync(&form).await;
  let repeat = h.page(DIRECTORY).await;
  for text in ["0 added", "0 updated", "0 removed"] {
    assert!(repeat.contains(text), "missing {text}");
  }
  let previous_time = attribute_after(&repeat, "data-unix-seconds=\"");
  // Distinguish preserving the previous time from assigning a fresh timestamp on failure.
  tokio::time::sleep(Duration::from_secs(1)).await;
  for mode in [Listing::FailSecondPage, Listing::ForeignOnly] {
    *h.api.listing.lock().unwrap() = mode;
    h.sync(&form).await;
    let failed = h.page(DIRECTORY).await;
    assert!(failed.contains("Sync failed."));
    assert!(failed.contains("Casey Example") && failed.contains("Jordan Example"));
    assert!(
      !failed.contains("renamed@walkup.studio") && !failed.contains("external@example.invalid")
    );
    assert_eq!(
      attribute_after(&failed, "data-unix-seconds=\""),
      previous_time
    );
  }

  *h.api.listing.lock().unwrap() = Listing::Renamed;
  h.sync(&form).await;
  let recovered = h.page(DIRECTORY).await;
  for text in [
    "Casey Renamed",
    "renamed@walkup.studio",
    "Jordan Example",
    "0 added",
    "1 updated",
    "0 removed",
  ] {
    assert!(recovered.contains(text), "missing {text}");
  }
  assert!(!recovered.contains("Sync failed.") && !recovered.contains("casey@walkup.studio"));
  assert_eq!(h.api.pages.load(SeqCst), 9);
  *h.api.listing.lock().unwrap() = Listing::PagedRoster;
  h.sync(&form).await;
  let page_one = h.page(DIRECTORY).await;
  assert!(page_one.contains("Page 1 of 2") && !page_one.contains("sample25@walkup.studio"));
  let page_two = h.page(&format!("{DIRECTORY}?page=2")).await;
  assert!(page_two.contains("Page 2 of 2") && page_two.contains("sample25@walkup.studio"));
  assert!(!page_two.contains("casey@walkup.studio"));
  assert_eq!(h.api.unexpected_calls.load(SeqCst), 0);
}

#[tokio::test]
#[ignore = "requires local redis-server and loopback networking"]
async fn admin_directory_sync_recovers_expired_lease() {
  let h = Harness::start().await;
  let initial = h.page(DIRECTORY).await;
  let csrf = attribute_after(&initial, "name=\"csrf_token\" value=\"");
  let form = format!("csrf_token={}", urlencoding::encode(csrf));
  h.sync(&form).await;
  let saved = h.page(DIRECTORY).await;
  let saved_at = attribute_after(&saved, "data-unix-seconds=\"");

  *h.api.listing.lock().unwrap() = Listing::PauseSecondPage;
  timeout(Duration::from_secs(5), async {
    tokio::join!(h.sync(&form), async {
      h.api.at_second_page.notified().await;
      // Simulate the deadline passing without a minute-long sleep or touching live Redis.
      redis::cmd("HSET")
        .arg("wiki:directory:walkup.studio")
        .arg("lease_until")
        .arg(1)
        .query_async::<_, ()>(&mut h.connection.clone())
        .await
        .unwrap();
      let interrupted = h.page(DIRECTORY).await;
      assert!(interrupted.contains("interrupted") && interrupted.contains("Casey Example"));
      assert_eq!(
        attribute_after(&interrupted, "data-unix-seconds=\""),
        saved_at
      );

      *h.api.listing.lock().unwrap() = Listing::Renamed;
      h.sync(&form).await;
      let retry = h.page(DIRECTORY).await;
      assert!(retry.contains("renamed@walkup.studio") && retry.contains("1 updated"));
      h.api.resume.notify_one();
    });
  })
  .await
  .expect("the stale attempt and replacement did not finish");

  let final_page = h.page(DIRECTORY).await;
  assert!(final_page.contains("Casey Renamed") && !final_page.contains("casey@walkup.studio"));
  assert!(final_page.contains("1 updated") && !final_page.contains("interrupted"));
  assert_eq!(h.api.pages.load(SeqCst), 6);
  assert_eq!(h.api.unexpected_calls.load(SeqCst), 0);
}

#[tokio::test]
#[ignore = "manual browser verification with disposable loopback fixtures"]
async fn serve_directory_preview_for_browser() {
  let ready = PathBuf::from(
    std::env::var_os("WIKI_DIRECTORY_QA_READY")
      .expect("set WIKI_DIRECTORY_QA_READY to a new file in a private test directory"),
  );
  let h = Harness::start().await;
  let mut file = std::fs::OpenOptions::new()
    .create_new(true)
    .write(true)
    .open(&ready)
    .unwrap();
  serde_json::to_writer(&mut file, &json!({"url":h.base, "admin_cookie":ADMIN})).unwrap();
  drop(file);
  timeout(Duration::from_secs(600), async {
    while ready.exists() {
      let mode = std::fs::read_to_string(ready.with_extension("mode")).unwrap_or_default();
      *h.api.listing.lock().unwrap() = match mode.trim() {
        "fail" => Listing::FailSecondPage,
        "renamed" => Listing::Renamed,
        "paged" => Listing::PagedRoster,
        "foreign" => Listing::ForeignOnly,
        _ => Listing::Original,
      };
      tokio::time::sleep(Duration::from_millis(200)).await;
    }
  })
  .await
  .expect("remove the fixture ready file when browser verification is complete");
}
