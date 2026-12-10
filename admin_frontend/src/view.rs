//! What the console pages show, built from GoTrue and AppFlowy Cloud responses.

use database_entity::dto::{AFRole, AFWorkspace, AFWorkspaceInvitation};
use gotrue_entity::dto::{AuthProvider, GoTrueSettings, User};
use gotrue_entity::sso::SSOProvider;

use crate::ext::entities::{WorkspaceMember, WorkspaceUsageLimits};

/// Square avatar and workspace tile colours, picked from a stable seed so a
/// person keeps the same colour everywhere.
const TONES: [&str; 5] = ["", "g", "r", "m", "o"];

pub fn tone(seed: &str) -> &'static str {
  let sum = seed
    .bytes()
    .fold(0usize, |acc, b| acc.wrapping_add(b as usize));
  TONES[sum % TONES.len()]
}

/// "Camille Durand" -> "CD", "camille" -> "C".
pub fn initials(name: &str) -> String {
  let words: Vec<&str> = name
    .split(|c: char| !c.is_alphanumeric())
    .filter(|w| !w.is_empty())
    .collect();
  let first = |w: &str| {
    w.chars()
      .next()
      .map(|c| c.to_uppercase().collect::<String>())
  };
  match (words.first(), words.last()) {
    (Some(a), Some(b)) if words.len() > 1 => {
      format!(
        "{}{}",
        first(a).unwrap_or_default(),
        first(b).unwrap_or_default()
      )
    },
    (Some(a), _) => first(a).unwrap_or_default(),
    _ => "?".to_owned(),
  }
}

const MONTHS: [&str; 12] = [
  "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// "2026-12-09T09:41:23Z" -> "Dec 9, 2026". Anything else is shown as given.
pub fn date(timestamp: &str) -> String {
  let parts: Vec<&str> = timestamp.get(..10).unwrap_or("").split('-').collect();
  let parsed = match parts.as_slice() {
    [y, m, d] => match (m.parse::<usize>(), d.parse::<u32>()) {
      (Ok(m @ 1..=12), Ok(d)) if y.len() == 4 => Some(format!("{} {}, {}", MONTHS[m - 1], d, y)),
      _ => None,
    },
    _ => None,
  };
  parsed.unwrap_or_else(|| timestamp.to_owned())
}

/// "2026-12-09T09:41:23Z" -> "Dec 9, 2026, 09:41 UTC".
pub fn date_time(timestamp: &str) -> String {
  match timestamp.get(10..16) {
    Some(time) if time.starts_with('T') || time.starts_with(' ') => {
      format!("{}, {} UTC", date(timestamp), &time[1..])
    },
    _ => date(timestamp),
  }
}

pub fn provider_label(provider: &str) -> String {
  match provider {
    "github" => "GitHub".to_owned(),
    "gitlab" => "GitLab".to_owned(),
    "linkedin" => "LinkedIn".to_owned(),
    "workos" => "WorkOS".to_owned(),
    "sso" | "saml" => "SAML".to_owned(),
    other => {
      let mut chars = other.chars();
      match chars.next() {
        Some(c) => c.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
      }
    },
  }
}

/// A wiki account, as the console lists it.
pub struct Person {
  pub id: String,
  pub email: String,
  pub name: String,
  pub initials: String,
  pub tone: &'static str,
  pub is_admin: bool,
  /// Signs in with Google.
  pub google: bool,
  /// How they sign in: "Google", "Email", or several joined.
  pub method: String,
  pub joined: String,
  pub last_active: String,
  pub last_active_at: String,
  pub email_confirmed: bool,
  /// Lower-case name and email, for the People search box.
  pub search_text: String,
}

impl Person {
  pub fn from_user(user: &User) -> Self {
    let meta_name = ["full_name", "name"].iter().find_map(|key| {
      user
        .user_metadata
        .get(key)
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
    });
    let name =
      meta_name.unwrap_or_else(|| user.email.split('@').next().unwrap_or_default().to_owned());

    let mut providers: Vec<&str> = Vec::new();
    for identity in user.identities.iter().flatten() {
      if !providers.contains(&identity.provider.as_str()) {
        providers.push(identity.provider.as_str());
      }
    }
    if providers.is_empty() {
      if let Some(provider) = user.app_metadata.get("provider").and_then(|v| v.as_str()) {
        providers.push(provider);
      }
    }
    let google = providers.contains(&"google");
    let method = if providers.is_empty() {
      "Email".to_owned()
    } else {
      providers
        .iter()
        .map(|p| provider_label(p))
        .collect::<Vec<_>>()
        .join(", ")
    };

    let (last_active, last_active_at) = match user.last_sign_in_at.as_deref() {
      Some(at) => (date(at), date_time(at)),
      None => ("Never".to_owned(), "Never".to_owned()),
    };

    Person {
      id: user.id.clone(),
      email: user.email.clone(),
      initials: initials(&name),
      tone: tone(&user.email),
      is_admin: user.role == "supabase_admin",
      google,
      method,
      joined: date(&user.created_at),
      last_active,
      last_active_at,
      email_confirmed: user.email_confirmed_at.is_some(),
      search_text: format!("{} {}", name, user.email).to_lowercase(),
      name,
    }
  }
}

/// The sign-in methods GoTrue reports, for the Sign-in page and for hiding
/// password controls when nobody signs in with a password.
#[derive(Default)]
pub struct SignIn {
  pub google: bool,
  pub email: bool,
  pub saml: bool,
  pub signup_open: bool,
  /// Other OAuth providers that are on, e.g. "GitHub, Discord".
  pub others: String,
}

impl SignIn {
  pub fn from_settings(settings: &GoTrueSettings) -> Self {
    let others = settings
      .external
      .oauth_providers()
      .into_iter()
      .filter(|p| *p != "google" && AuthProvider::from(p).is_some())
      .map(provider_label)
      .collect::<Vec<_>>()
      .join(", ");
    SignIn {
      google: settings.external.has_provider(&AuthProvider::Google),
      email: settings.external.has_provider(&AuthProvider::Email),
      saml: settings.saml_enabled,
      signup_open: !settings.disable_signup,
      others,
    }
  }
}

pub struct Workspace {
  pub id: String,
  pub name: String,
  pub initial: String,
  pub tone: &'static str,
  pub owned: bool,
  pub role: &'static str,
  pub members: String,
  pub owner: String,
}

impl Workspace {
  pub fn new(workspace: &AFWorkspace, my_uid: i64) -> Self {
    let owned = workspace.owner_uid == my_uid;
    let role = match (&workspace.role, owned) {
      (_, true) | (Some(AFRole::Owner), _) => "Owner",
      (Some(AFRole::Guest), _) => "Guest",
      _ => "Member",
    };
    Workspace {
      id: workspace.workspace_id.to_string(),
      name: workspace.workspace_name.clone(),
      initial: initials(&workspace.workspace_name)
        .chars()
        .next()
        .map(String::from)
        .unwrap_or_else(|| "W".to_owned()),
      tone: tone(&workspace.workspace_id.to_string()),
      owned,
      role,
      members: workspace
        .member_count
        .map(|n| n.to_string())
        .unwrap_or_else(|| "—".to_owned()),
      owner: if owned {
        "You".to_owned()
      } else {
        workspace.owner_name.clone()
      },
    }
  }
}

pub struct Member {
  pub name: String,
  pub email: String,
  pub initials: String,
  pub tone: &'static str,
  pub role: String,
}

impl Member {
  pub fn new(member: &WorkspaceMember) -> Self {
    let name = if member.name.trim().is_empty() {
      member
        .email
        .split('@')
        .next()
        .unwrap_or_default()
        .to_owned()
    } else {
      member.name.clone()
    };
    Member {
      initials: initials(&name),
      tone: tone(&member.email),
      email: member.email.clone(),
      role: member.role.clone(),
      name,
    }
  }
}

/// A workspace you own, with the people in it.
pub struct OwnedWorkspace {
  pub workspace: Workspace,
  pub members: Vec<Member>,
}

/// What a workspace you own holds. Sizes are split into number and unit,
/// "2.4" and "GB", so the unit can be set smaller.
pub struct Usage {
  pub name: String,
  pub people: usize,
  pub documents: String,
  pub documents_unit: String,
  pub files: String,
  pub files_unit: String,
}

impl Usage {
  pub fn new(usage: &WorkspaceUsageLimits) -> Self {
    let (documents, documents_unit) = split_size(&usage.total_doc_size);
    let (files, files_unit) = split_size(&usage.total_blob_size);
    Usage {
      name: usage.name.clone(),
      people: usage.member_count,
      documents,
      documents_unit,
      files,
      files_unit,
    }
  }
}

fn split_size(size: &str) -> (String, String) {
  match size.trim().rsplit_once(' ') {
    Some((number, unit)) => (number.to_owned(), unit.to_owned()),
    None => (size.trim().to_owned(), String::new()),
  }
}

/// A SAML identity provider, as the Sign-in page lists it.
pub struct SamlProvider {
  pub id: String,
  pub entity_id: String,
  pub added: String,
}

impl SamlProvider {
  pub fn new(provider: &SSOProvider) -> Self {
    SamlProvider {
      id: provider.id.clone(),
      entity_id: provider.saml.entity_id.clone(),
      added: date(&provider.created_at),
    }
  }
}

/// An invitation for the signed-in person to join someone else's workspace.
pub struct Invitation {
  pub id: String,
  pub workspace: String,
  pub from: String,
  pub date: String,
}

impl Invitation {
  pub fn new(invitation: &AFWorkspaceInvitation) -> Self {
    let from = invitation
      .inviter_name
      .clone()
      .filter(|s| !s.trim().is_empty())
      .or_else(|| invitation.inviter_email.clone())
      .unwrap_or_default();
    Invitation {
      id: invitation.invite_id.to_string(),
      workspace: invitation.workspace_name.clone().unwrap_or_default(),
      from,
      date: invitation.updated_at.format("%b %-d, %Y").to_string(),
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn initials_from_names_and_emails() {
    assert_eq!(initials("Camille Durand"), "CD");
    assert_eq!(initials("Mei Kato Lindqvist"), "ML");
    assert_eq!(initials("camille"), "C");
    assert_eq!(initials("camille.durand"), "CD");
    assert_eq!(initials(""), "?");
  }

  #[test]
  fn dates_read_like_the_rest_of_the_studio() {
    assert_eq!(date("2026-12-09T09:41:23.123456Z"), "Dec 9, 2026");
    assert_eq!(date_time("2026-12-09T09:41:23Z"), "Dec 9, 2026, 09:41 UTC");
    assert_eq!(date("2025-06-18"), "Jun 18, 2025");
    assert_eq!(date_time("2025-06-18"), "Jun 18, 2025");
    assert_eq!(date("not a date"), "not a date");
  }

  #[test]
  fn sizes_split_into_number_and_unit() {
    assert_eq!(split_size("2.4 GB"), ("2.4".to_owned(), "GB".to_owned()));
    assert_eq!(split_size("0"), ("0".to_owned(), String::new()));
  }

  #[test]
  fn provider_names() {
    assert_eq!(provider_label("google"), "Google");
    assert_eq!(provider_label("github"), "GitHub");
    assert_eq!(provider_label("email"), "Email");
  }

  #[test]
  fn tone_is_stable() {
    assert_eq!(tone("camille@walkup.studio"), tone("camille@walkup.studio"));
    assert!(TONES.contains(&tone("anyone@walkup.studio")));
  }
}
