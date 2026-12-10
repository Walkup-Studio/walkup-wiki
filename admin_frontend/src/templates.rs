use askama::Template;

use crate::view::{Invitation, OwnedWorkspace, Person, SamlProvider, SignIn, Usage, Workspace};

#[derive(Template)]
#[template(path = "pages/redirect.html")]
pub struct Redirect<'a> {
  pub path_prefix: &'a str,
  pub redirect_url: String,
}

#[derive(Template)]
#[template(path = "pages/open_appflowy_or_download.html")]
pub struct OpenAppFlowyOrDownload<'a> {
  pub path_prefix: &'a str,
}

#[derive(Template)]
#[template(path = "pages/login_callback.html")]
pub struct LoginCallback<'a> {
  pub path_prefix: &'a str,
}

#[derive(Template)]
#[template(path = "pages/payment_success_redirect.html")]
pub struct PaymentSuccessRedirect {}

/// What the sign-in page offers.
pub enum SignInState {
  /// Sign in with Google.
  Ready,
  /// The last attempt came back with this error: choose another account.
  Failed(String),
  /// Google sign-in is turned off in GoTrue, so there's no way in.
  GoogleOff,
  /// GoTrue didn't answer.
  Unavailable,
}

impl SignInState {
  /// Whether to show "Switch Account" under the sign-in link.
  pub fn offers_switch(&self) -> bool {
    matches!(self, SignInState::Ready)
  }
}

/// The sign-in page: Google is the only way in.
#[derive(Template)]
#[template(path = "pages/login.html")]
pub struct Login<'a> {
  pub path_prefix: &'a str,
  pub state: SignInState,
  /// GoTrue's Google sign-in, coming back to the console.
  pub sign_in_url: String,
  /// The same, asking Google to show its account chooser first.
  pub switch_url: String,
}

/// The settings shell: sidebar, top bar and the section it opens with.
#[derive(Template)]
#[template(path = "pages/console.html")]
pub struct Console<'a> {
  pub path_prefix: &'a str,
  pub me: Person,
  pub section: &'static str,
}

#[derive(Template)]
#[template(path = "components/account.html")]
pub struct Account<'a> {
  pub path_prefix: &'a str,
  pub me: Person,
  pub can_change_password: bool,
}

#[derive(Template)]
#[template(path = "components/workspaces.html")]
pub struct Workspaces<'a> {
  pub path_prefix: &'a str,
  pub workspaces: Vec<Workspace>,
  pub usages: Vec<Usage>,
}

#[derive(Template)]
#[template(path = "components/invite.html")]
pub struct Invite<'a> {
  pub path_prefix: &'a str,
  pub owned: Vec<OwnedWorkspace>,
  pub invitations: Vec<Invitation>,
}

#[derive(Template)]
#[template(path = "components/people.html")]
pub struct People<'a> {
  pub path_prefix: &'a str,
  pub people: Vec<Person>,
  pub sign_in: SignIn,
}

#[derive(Template)]
#[template(path = "components/person.html")]
pub struct PersonDetails<'a> {
  pub path_prefix: &'a str,
  pub person: Person,
  pub sign_in: SignIn,
  /// The person is the admin looking at them, who can't remove themselves.
  pub is_me: bool,
}

#[derive(Template)]
#[template(path = "components/sign_in.html")]
pub struct SignInMethods<'a> {
  pub path_prefix: &'a str,
  pub sign_in: SignIn,
  pub saml_providers: Vec<SamlProvider>,
}

#[derive(Template)]
#[template(path = "components/sso_detail.html")]
pub struct SsoDetail {
  pub id: String,
  pub entity_id: String,
  pub domains: String,
  pub added: String,
  pub updated: String,
  pub metadata_url: String,
  pub metadata_xml: String,
  pub mapping_json: String,
}

#[derive(Template)]
#[template(path = "components/services.html")]
pub struct Services;
