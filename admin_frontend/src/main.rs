mod askama_entities;
mod config;
#[cfg(test)]
mod directory_integration_tests;
mod directory_source;
mod directory_store;
mod error;
mod ext;
mod models;
mod response;
mod session;
mod templates;
mod web_api;
mod web_app;

use axum::{response::Redirect, routing::get, Router};
use directory_source::DirectorySource;
use directory_store::DirectoryStore;
use models::AppState;
use tokio::net::TcpListener;
use tower_http::services::ServeDir;
use tracing::info;

use crate::config::Config;

#[tokio::main]
async fn main() {
  // load from .env
  dotenvy::dotenv().ok();

  // set up tracing
  tracing_subscriber::fmt()
    .json()
    .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
    .with_line_number(true)
    .init();

  let config = Config::from_env().unwrap();
  info!("config loaded: {:?}", &config);

  let gotrue_client = gotrue::api::Client::new(reqwest::Client::new(), &config.gotrue_url);
  gotrue_client
    .health()
    .await
    .expect("gotrue health check failed");
  info!("Gotrue client initialized.");

  let redis_client = redis::Client::open(config.redis_url.clone())
    .expect("failed to create redis client")
    .get_connection_manager()
    .await
    .expect("failed to get redis connection manager");
  info!("Redis client initialized.");

  let session_store = session::SessionStorage::new(redis_client.clone());
  let directory_store = DirectoryStore::new(redis_client);
  let directory_source = DirectorySource::new(
    std::env::var_os("WIKI_DIRECTORY_TOKEN_FILE")
      .filter(|path| !path.is_empty())
      .map(Into::into),
  );

  let address = format!("{}:{}", config.host, config.port);
  let path_prefix = config.path_prefix.clone();
  let state = AppState {
    wiki_cloud_url: config.wiki_cloud_url.clone(),
    gotrue_client,
    session_store,
    directory_source,
    directory_store,
    config,
  };

  let web_app_router = web_app::router(state.clone()).with_state(state.clone());
  let web_api_router = web_api::router().with_state(state.clone());

  let favicon_redirect_url = state.prepend_with_path_prefix("/assets/wiki.svg");
  let base_path_redirect_url = state.prepend_with_path_prefix("/web");
  let base_app = Router::new()
    .route(
      "/favicon.ico",
      get(|| async {
        let favicon_redirect_url = favicon_redirect_url;
        Redirect::permanent(&favicon_redirect_url)
      }),
    )
    .route(
      "/",
      get(|| async {
        let base_path_redirect_url = base_path_redirect_url;
        Redirect::permanent(&base_path_redirect_url)
      }),
    )
    .nest_service("/web", web_app_router)
    .nest_service("/web-api", web_api_router)
    .nest_service("/assets", ServeDir::new("assets"));
  let app = if path_prefix.is_empty() {
    base_app
  } else {
    Router::new().nest(&path_prefix, base_app)
  };

  let listener = TcpListener::bind(address)
    .await
    .expect("failed to bind to port");
  info!("listening on: {:?}", listener);
  axum::serve(listener, app)
    .await
    .expect("failed to run server");
}
