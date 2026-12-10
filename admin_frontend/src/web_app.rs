use crate::error::WebAppError;
use crate::ext::api::{
  accept_workspace_invitation, get_accepted_workspace_invitations,
  get_pending_workspace_invitations, get_user_profile, get_user_workspaces, get_workspace_members,
  get_workspace_usage, verify_token_cloud,
};
use crate::models::{LoginParams, OAuthLoginAction, WebAppOAuthLoginRequest};
use crate::session::{self, new_session_cookie, UserSession};
use crate::templates::SignInState;
use crate::view::{
  self, Invitation, Member, OwnedWorkspace, Person, SamlProvider, SignIn, Usage, Workspace,
};
use askama::Template;
use axum::extract::{Path, Query, State};
use axum::response::{IntoResponse, Redirect, Result};
use axum::{response::Html, routing::get, Router};
use axum_extra::extract::CookieJar;
use gotrue_entity::dto::AuthProvider;

use crate::{templates, AppState};

static DEFAULT_OAUTH_REDIRECT_TO_WITHOUT_PREFIX: &str = "/web/login-callback";

pub fn router(state: AppState) -> Router<AppState> {
  Router::new()
    .nest_service("/", page_router().with_state(state.clone()))
    .nest_service("/components", component_router().with_state(state))
}

fn page_router() -> Router<AppState> {
  Router::new()
    .route("/", get(home_handler))
    .route("/login", get(login_handler))
    .route("/login-v2", get(login_handler))
    .route("/login-callback", get(login_callback_handler))
    .route("/payment-success", get(payment_success_handler))
    .route("/login-callback-query", get(login_callback_query_handler))
    .route(
      "/open-appflowy-or-download",
      get(open_appflowy_or_download_handler),
    )
    .route("/home", get(home_handler))
    .route("/admin/home", get(admin_home_handler))
}

/// The sections of the settings pages, loaded into the shell with htmx.
fn component_router() -> Router<AppState> {
  Router::new()
    // Your account
    .route("/user/account", get(account_handler))
    .route("/user/workspaces", get(workspaces_handler))
    .route("/user/invite", get(invite_handler))
    // Admin
    .route("/admin/users", get(people_handler))
    .route("/admin/users/:user_id", get(person_handler))
    .route("/admin/sign-in", get(sign_in_methods_handler))
    .route("/admin/sso/:sso_provider_id", get(admin_sso_detail_handler))
    .route("/admin/services", get(services_handler))
}

async fn open_appflowy_or_download_handler(
  State(state): State<AppState>,
) -> Result<Html<String>, WebAppError> {
  render_template(templates::OpenAppFlowyOrDownload {
    path_prefix: &state.config.path_prefix,
  })
}

async fn login_callback_handler(
  State(state): State<AppState>,
) -> Result<Html<String>, WebAppError> {
  render_template(templates::LoginCallback {
    path_prefix: &state.config.path_prefix,
  })
}

async fn payment_success_handler() -> Result<Html<String>, WebAppError> {
  render_template(templates::PaymentSuccessRedirect {})
}

async fn login_callback_query_handler(
  State(state): State<AppState>,
  session: Option<UserSession>,
  Query(query): Query<WebAppOAuthLoginRequest>,
  mut jar: CookieJar,
) -> Result<axum::response::Response, WebAppError> {
  let path_prefix = state.config.path_prefix.as_str();
  let refresh_token = {
    match query.refresh_token {
      Some(refresh_token) => refresh_token,
      None => match session {
        Some(session) => session.token.refresh_token,
        None => match query.error {
          Some(err) => {
            tracing::error!(
              "OAuth login error: {:?}, code: {:?}, description: {:?}",
              err,
              query.error_code,
              query.error_description
            );
            if query.action.is_none() && query.workspace_invitation_id.is_none() {
              // Signing in didn't work: say why and offer another account.
              let reason = sign_in_failure(&err, query.error_description.as_deref());
              let page = sign_in_page(&state, query.redirect_to.as_deref(), Some(reason)).await?;
              return Ok(page.into_response());
            }
            let redirect_url = format!(
                "https://appflowy.io/invitation/expired?workspace_name={}&workspace_icon={}&user_name={}&user_icon={}&workspace_member_count={}",
                query.workspace_name.unwrap_or_default(),
                query.workspace_icon.unwrap_or_default(),
                query.user_name.unwrap_or_default(),
                query.user_icon.unwrap_or_default(),
                query.workspace_member_count.unwrap_or_default());

            let expired_html = render_template(templates::Redirect {
              path_prefix,
              redirect_url,
            })?;
            return Ok(expired_html.into_response());
          },
          None => {
            return Err(WebAppError::BadRequest(
              "refresh_token not found".to_string(),
            ));
          },
        },
      },
    }
  };

  let token = state
    .gotrue_client
    .token(&gotrue::grant::Grant::RefreshToken(
      gotrue::grant::RefreshTokenGrant { refresh_token },
    ))
    .await
    .map_err(|_| WebAppError::LoginRedirectRequired(state.config.path_prefix.clone()))?;

  verify_token_cloud(
    token.access_token.as_str(),
    state.appflowy_cloud_url.as_str(),
  )
  .await?;

  let new_session_id = uuid::Uuid::new_v4();
  let new_session = session::UserSession {
    session_id: new_session_id.to_string(),
    token,
  };
  state.session_store.put_user_session(&new_session).await?;
  jar = jar.add(new_session_cookie(new_session_id));

  match query.action {
    Some(action) => match action {
      OAuthLoginAction::AcceptWorkspaceInvite => {
        let invite_id = query
          .workspace_invitation_id
          .ok_or(WebAppError::BadRequest(
            "workspace_invitation_id not found".to_string(),
          ))?;

        {
          // If user has already accepted the invitation, redirect to open or download AppFlowy
          let accepted_invitations = get_accepted_workspace_invitations(
            &new_session.token.access_token,
            &state.appflowy_cloud_url,
          )
          .await?;
          let found = accepted_invitations
            .iter()
            .find(|w| w.invite_id.to_string() == invite_id);
          if found.is_some() {
            let open_or_dl_html =
              render_template(templates::OpenAppFlowyOrDownload { path_prefix })?;
            return Ok((jar, open_or_dl_html).into_response());
          }
        }

        if let Err(err) = accept_workspace_invitation(
          &new_session.token.access_token,
          &invite_id,
          &state.appflowy_cloud_url,
        )
        .await
        {
          tracing::error!("accepting workspace invitation: {:?}", err);
          let redirect_url = format!(
            "https://appflowy.io/invitation/expired?workspace_name={}&workspace_icon={}&user_name={}&user_icon={}&workspace_member_count={}",
            query.workspace_name.unwrap_or_default(),
            query.workspace_icon.unwrap_or_default(),
            query.user_name.unwrap_or_default(),
            query.user_icon.unwrap_or_default(),
            query.workspace_member_count.unwrap_or_default());
          let redirect_html = render_template(templates::Redirect {
            path_prefix,
            redirect_url,
          })?;
          return Ok(redirect_html.into_response());
        };
        let open_or_dl_html = render_template(templates::OpenAppFlowyOrDownload { path_prefix })?;
        Ok((jar, open_or_dl_html).into_response())
      },
    },
    None => {
      let decoded = query
        .redirect_to
        .map(|redirect_url| urlencoding::decode(&redirect_url).map(String::from));
      match decoded {
        Some(Ok(redirect_url)) => {
          let redirect_html = render_template(templates::Redirect {
            path_prefix,
            redirect_url,
          })?;
          Ok((jar, redirect_html).into_response())
        },
        other => {
          if let Some(Err(err)) = other {
            tracing::error!("Error decoding redirect_url: {:?}", err);
          }
          // Open the settings at their own address, not at this one, which
          // carries the refresh token.
          let home = state.prepend_with_path_prefix("/web/home");
          Ok((jar, Redirect::to(&home)).into_response())
        },
      }
    },
  }
}

/// What to tell someone whose sign-in came back with an error.
fn sign_in_failure(error: &str, description: Option<&str>) -> String {
  match description.map(str::trim).filter(|d| !d.is_empty()) {
    Some(d) if d.to_lowercase().contains("signup") => {
      "That Google account doesn't have a wiki account, and new accounts are turned off.".to_owned()
    },
    Some(d) => format!("Sign-in didn't work: {}", d),
    None if error == "access_denied" => "Sign-in was cancelled or refused.".to_owned(),
    None => "Sign-in didn't work. Try again, or choose another account.".to_owned(),
  }
}

/// The sign-in page. The wiki signs people in with Google only.
async fn login_handler(
  State(state): State<AppState>,
  Query(login): Query<LoginParams>,
) -> Result<Html<String>, WebAppError> {
  sign_in_page(&state, login.redirect_to.as_deref(), None).await
}

async fn sign_in_page(
  state: &AppState,
  redirect_to: Option<&str>,
  failure: Option<String>,
) -> Result<Html<String>, WebAppError> {
  let callback = match redirect_to {
    Some(redirect_to) => format!(
      "{}{}?redirect_to={}",
      state.config.path_prefix,
      DEFAULT_OAUTH_REDIRECT_TO_WITHOUT_PREFIX,
      urlencoding::encode(redirect_to)
    ),
    None => state.prepend_with_path_prefix(DEFAULT_OAUTH_REDIRECT_TO_WITHOUT_PREFIX),
  };
  let sign_in_url = format!(
    "/gotrue/authorize?provider=google&redirect_to={}",
    urlencoding::encode(&callback)
  );
  let switch_url = format!("{}&prompt=select_account", sign_in_url);

  let state_of_sign_in = match state.gotrue_client.settings().await {
    Err(err) => {
      tracing::error!("unable to read GoTrue settings: {:?}", err);
      SignInState::Unavailable
    },
    Ok(settings) if !settings.external.has_provider(&AuthProvider::Google) => {
      SignInState::GoogleOff
    },
    Ok(_) => match failure {
      Some(reason) => SignInState::Failed(reason),
      None => SignInState::Ready,
    },
  };

  render_template(templates::Login {
    path_prefix: &state.config.path_prefix,
    state: state_of_sign_in,
    sign_in_url,
    switch_url,
  })
}

/// The settings, opening on the signed-in person's account.
pub async fn home_handler(
  State(state): State<AppState>,
  session: Option<UserSession>,
  jar: CookieJar,
) -> Result<axum::response::Response, WebAppError> {
  let session = match session {
    Some(session) => session,
    None => {
      let login = state.prepend_with_path_prefix("/web/login");
      return Ok(Redirect::to(&login).into_response());
    },
  };
  let page = console_page(&state, &session, false).await?;
  Ok((jar, page).into_response())
}

/// The settings, opening on People for an admin.
async fn admin_home_handler(
  State(state): State<AppState>,
  session: UserSession,
) -> Result<Html<String>, WebAppError> {
  console_page(&state, &session, true).await
}

async fn console_page(
  state: &AppState,
  session: &UserSession,
  admin_first: bool,
) -> Result<Html<String>, WebAppError> {
  let me = signed_in_person(state, session).await?;
  let section = if admin_first && me.is_admin {
    "people"
  } else {
    "account"
  };
  render_template(templates::Console {
    path_prefix: &state.config.path_prefix,
    me,
    section,
  })
}

async fn signed_in_person(state: &AppState, session: &UserSession) -> Result<Person, WebAppError> {
  let user = state
    .gotrue_client
    .user_info(&session.token.access_token)
    .await
    .map_err(|_| WebAppError::LoginRedirectRequired(state.config.path_prefix.clone()))?;
  Ok(Person::from_user(&user))
}

/// How people sign in, or nothing switched on if GoTrue doesn't say.
async fn sign_in_settings(state: &AppState) -> SignIn {
  match state.gotrue_client.settings().await {
    Ok(settings) => SignIn::from_settings(&settings),
    Err(err) => {
      tracing::warn!("unable to read GoTrue settings: {:?}", err);
      SignIn::default()
    },
  }
}

async fn account_handler(
  State(state): State<AppState>,
  session: UserSession,
) -> Result<Html<String>, WebAppError> {
  let me = signed_in_person(&state, &session).await?;
  let sign_in = sign_in_settings(&state).await;
  render_template(templates::Account {
    path_prefix: &state.config.path_prefix,
    can_change_password: sign_in.email && !me.google,
    me,
  })
}

async fn workspaces_handler(
  State(state): State<AppState>,
  session: UserSession,
) -> Result<Html<String>, WebAppError> {
  let access_token = session.token.access_token.as_str();
  let cloud_url = state.appflowy_cloud_url.as_str();
  let profile = get_user_profile(access_token, cloud_url).await?;
  let workspaces = get_user_workspaces(access_token, cloud_url).await?;

  let mut usages = Vec::new();
  for workspace in workspaces.iter().filter(|w| w.owner_uid == profile.uid) {
    match get_workspace_usage(workspace, access_token, cloud_url).await {
      Ok(usage) => usages.push(Usage::new(&usage)),
      Err(err) => tracing::warn!(
        "unable to get usage of workspace {}: {:?}",
        workspace.workspace_id,
        err
      ),
    }
  }

  render_template(templates::Workspaces {
    path_prefix: &state.config.path_prefix,
    workspaces: workspaces
      .iter()
      .map(|workspace| Workspace::new(workspace, profile.uid))
      .collect(),
    usages,
  })
}

async fn invite_handler(
  State(state): State<AppState>,
  session: UserSession,
) -> Result<Html<String>, WebAppError> {
  let access_token = session.token.access_token.as_str();
  let cloud_url = state.appflowy_cloud_url.as_str();
  let profile = get_user_profile(access_token, cloud_url).await?;

  let mut owned = Vec::new();
  for workspace in get_user_workspaces(access_token, cloud_url)
    .await?
    .iter()
    .filter(|w| w.owner_uid == profile.uid)
  {
    let members =
      get_workspace_members(&workspace.workspace_id.to_string(), access_token, cloud_url).await?;
    owned.push(OwnedWorkspace {
      workspace: Workspace::new(workspace, profile.uid),
      members: members.iter().map(Member::new).collect(),
    });
  }

  let invitations = get_pending_workspace_invitations(access_token, cloud_url)
    .await?
    .iter()
    .map(Invitation::new)
    .collect();

  render_template(templates::Invite {
    path_prefix: &state.config.path_prefix,
    owned,
    invitations,
  })
}

async fn people_handler(
  State(state): State<AppState>,
  session: UserSession,
) -> Result<Html<String>, WebAppError> {
  let mut people: Vec<Person> = state
    .gotrue_client
    .admin_list_user(&session.token.access_token, None)
    .await
    .map_err(WebAppError::GoTrue)?
    .users
    .iter()
    .filter(|user| user.deleted_at.is_none())
    .map(Person::from_user)
    .collect();
  people.sort_by_key(|person| person.name.to_lowercase());

  render_template(templates::People {
    path_prefix: &state.config.path_prefix,
    people,
    sign_in: sign_in_settings(&state).await,
  })
}

async fn person_handler(
  State(state): State<AppState>,
  session: UserSession,
  Path(user_id): Path<String>,
) -> Result<Html<String>, WebAppError> {
  let user = state
    .gotrue_client
    .admin_user_details(&session.token.access_token, &user_id)
    .await
    .map_err(WebAppError::GoTrue)?;

  render_template(templates::PersonDetails {
    path_prefix: &state.config.path_prefix,
    is_me: user.id == session.token.user.id,
    person: Person::from_user(&user),
    sign_in: sign_in_settings(&state).await,
  })
}

async fn sign_in_methods_handler(
  State(state): State<AppState>,
  session: UserSession,
) -> Result<Html<String>, WebAppError> {
  let settings = state
    .gotrue_client
    .settings()
    .await
    .map_err(WebAppError::GoTrue)?;
  let sign_in = SignIn::from_settings(&settings);

  let saml_providers = if sign_in.saml {
    state
      .gotrue_client
      .admin_list_sso_providers(&session.token.access_token)
      .await
      .map_err(WebAppError::GoTrue)?
      .items
      .unwrap_or_default()
      .iter()
      .map(SamlProvider::new)
      .collect()
  } else {
    Vec::new()
  };

  render_template(templates::SignInMethods {
    path_prefix: &state.config.path_prefix,
    sign_in,
    saml_providers,
  })
}

async fn admin_sso_detail_handler(
  State(state): State<AppState>,
  session: UserSession,
  Path(sso_provider_id): Path<String>,
) -> Result<Html<String>, WebAppError> {
  let provider = state
    .gotrue_client
    .admin_get_sso_provider(&session.token.access_token, &sso_provider_id)
    .await
    .map_err(WebAppError::GoTrue)?;

  render_template(templates::SsoDetail {
    mapping_json: serde_json::to_string_pretty(&provider.saml.attribute_mapping)
      .unwrap_or_default(),
    domains: provider.domains.join(", "),
    added: view::date(&provider.created_at),
    updated: view::date(&provider.updated_at),
    metadata_url: provider.saml.metadata_url.unwrap_or_default(),
    metadata_xml: provider.saml.metadata_xml.unwrap_or_default(),
    entity_id: provider.saml.entity_id,
    id: provider.id,
  })
}

async fn services_handler() -> Result<Html<String>, WebAppError> {
  render_template(templates::Services)
}

fn render_template<T>(x: T) -> Result<Html<String>, WebAppError>
where
  T: Template,
{
  let s = x.render()?;
  Ok(Html(s))
}

#[cfg(test)]
mod tests {
  use super::sign_in_failure;

  #[test]
  fn sign_in_failures_read_plainly() {
    assert_eq!(
      sign_in_failure(
        "access_denied",
        Some("Signups not allowed for this instance")
      ),
      "That Google account doesn't have a wiki account, and new accounts are turned off."
    );
    assert_eq!(
      sign_in_failure("access_denied", None),
      "Sign-in was cancelled or refused."
    );
    assert_eq!(
      sign_in_failure("server_error", Some("Unverified email with google")),
      "Sign-in didn't work: Unverified email with google"
    );
  }
}
