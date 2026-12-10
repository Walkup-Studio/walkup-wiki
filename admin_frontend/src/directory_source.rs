//! Read-only Workspace directory source for the Wiki admin preview.
use reqwest::{redirect, Client, StatusCode, Url};
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::HashSet;
use std::path::PathBuf;
use std::time::Duration;

const GOOGLE_USERS: &str = "https://admin.googleapis.com/admin/directory/v1/users";
const DOMAIN: &str = "walkup.studio";
const COLLECTION_KIND: &str = "admin#directory#users";
const PAGE_LIMIT: usize = 20;
const PAGE_SIZE: usize = 500;
const PAGE_BYTES: usize = 2 * 1024 * 1024;

#[derive(Clone)]
pub struct DirectorySource {
  token_file: Option<PathBuf>,
  endpoint: Url,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirectoryEntry {
  pub id: String,
  pub email: String,
  pub name: String,
  pub suspended: bool,
  pub archived: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum DirectorySourceError {
  MissingToken,
  PermissionDenied,
  Unavailable,
  InvalidData,
}

impl DirectorySourceError {
  pub fn message(self) -> &'static str {
    match self {
      Self::MissingToken => "A read-only directory token is missing or unreadable.",
      Self::PermissionDenied => "Google rejected the directory token. Check that it is current and has permission to read Workspace users.",
      Self::Unavailable => "Google Workspace could not complete the directory read. Try again.",
      Self::InvalidData => "Google returned an invalid or incomplete directory listing. Try again.",
    }
  }
}

impl DirectorySource {
  pub fn new(token_file: Option<PathBuf>) -> Self {
    Self {
      token_file,
      endpoint: Url::parse(GOOGLE_USERS).expect("fixed Google directory URL"),
    }
  }

  #[cfg(test)]
  pub fn with_endpoint(token_file: PathBuf, endpoint: Url) -> Self {
    Self {
      token_file: Some(token_file),
      endpoint,
    }
  }

  pub fn is_configured(&self) -> bool {
    self.token_file.is_some()
  }

  pub async fn fetch(&self) -> Result<Vec<DirectoryEntry>, DirectorySourceError> {
    use DirectorySourceError::*;
    let path = self.token_file.as_ref().ok_or(MissingToken)?;
    // The operator can atomically rotate a mounted short-lived token between syncs.
    let token = tokio::fs::read_to_string(path)
      .await
      .map_err(|_| MissingToken)?;
    let token = token.trim();
    if token.is_empty() || !token.bytes().all(|b| b.is_ascii_graphic()) {
      return Err(MissingToken);
    }
    let client = Client::builder()
      .redirect(redirect::Policy::none())
      .timeout(Duration::from_secs(10))
      .build()
      .map_err(|_| Unavailable)?;

    let mut entries = Vec::new();
    let mut ids = HashSet::new();
    let mut emails = HashSet::new();
    let mut tokens = HashSet::new();
    let mut saw_users = false;
    let mut page_token = String::new();
    for _ in 0..PAGE_LIMIT {
      let mut request = client
        .get(self.endpoint.clone())
        .bearer_auth(token)
        .header(reqwest::header::ACCEPT, "application/json")
        .query(&[("maxResults", PAGE_SIZE)])
        .query(&[
          ("domain", DOMAIN),
          ("orderBy", "email"),
          ("projection", "basic"),
          (
            "fields",
            "kind,nextPageToken,users(id,primaryEmail,name/fullName,suspended,archived)",
          ),
        ]);
      if !page_token.is_empty() {
        request = request.query(&[("pageToken", &page_token)]);
      }
      let mut response = request.send().await.map_err(|_| Unavailable)?;
      match response.status() {
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => return Err(PermissionDenied),
        StatusCode::OK => {},
        _ => return Err(Unavailable),
      }
      let mut body = Vec::new();
      while let Some(chunk) = response.chunk().await.map_err(|_| Unavailable)? {
        if chunk.len() > PAGE_BYTES - body.len() {
          return Err(InvalidData);
        }
        body.extend_from_slice(&chunk);
      }
      let (page_users, next_page_token) = UsersPage::parse(&body)?;
      for user in page_users {
        saw_users = true;
        if let Some(entry) = user.normalize()? {
          if !ids.insert(entry.id.clone()) || !emails.insert(entry.email.clone()) {
            return Err(InvalidData);
          }
          entries.push(entry);
        }
      }
      if next_page_token.is_empty() {
        if saw_users && entries.is_empty() {
          return Err(InvalidData);
        }
        return Ok(entries);
      }
      page_token = next_page_token;
      if page_token.len() > 4096 || !tokens.insert(page_token.clone()) {
        return Err(InvalidData);
      }
    }
    Err(InvalidData)
  }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UsersPage {
  #[serde(default)]
  kind: String,
  #[serde(default)]
  next_page_token: String,
  #[serde(default, deserialize_with = "present_users")]
  users: Option<Vec<UserObject>>,
}

type UserObject = serde_json::Map<String, serde_json::Value>;

// Google may omit an empty list. An explicit null, on the other hand, is invalid.
fn present_users<'de, D>(deserializer: D) -> Result<Option<Vec<UserObject>>, D::Error>
where
  D: Deserializer<'de>,
{
  Vec::<UserObject>::deserialize(deserializer).map(Some)
}

impl UsersPage {
  fn parse(bytes: &[u8]) -> Result<(Vec<GoogleUser>, String), DirectorySourceError> {
    use DirectorySourceError::InvalidData;
    // Serde structs also accept positional arrays. Google returns JSON objects.
    if bytes.iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'{') {
      return Err(InvalidData);
    }
    let page: Self = serde_json::from_slice(bytes).map_err(|_| InvalidData)?;
    if !page.kind.is_empty() && page.kind != COLLECTION_KIND {
      return Err(InvalidData);
    }
    let objects = match page.users {
      Some(users) if users.len() <= PAGE_SIZE => users,
      None if page.kind == COLLECTION_KIND => Vec::new(),
      _ => return Err(InvalidData),
    };
    let users = objects
      .into_iter()
      .map(|user| {
        if user.get("name").is_some_and(|name| !name.is_object()) {
          return Err(InvalidData);
        }
        serde_json::from_value(serde_json::Value::Object(user)).map_err(|_| InvalidData)
      })
      .collect::<Result<_, _>>()?;
    Ok((users, page.next_page_token))
  }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GoogleUser {
  id: String,
  primary_email: String,
  #[serde(default)]
  name: GoogleName,
  #[serde(default)]
  suspended: bool,
  #[serde(default)]
  archived: bool,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GoogleName {
  #[serde(default)]
  full_name: String,
}

impl GoogleUser {
  fn normalize(self) -> Result<Option<DirectoryEntry>, DirectorySourceError> {
    let email = self.primary_email.trim().to_lowercase();
    let (local, domain) = email
      .split_once('@')
      .ok_or(DirectorySourceError::InvalidData)?;
    if email.len() > 254
      || local.is_empty()
      || domain.is_empty()
      || domain.contains('@')
      || email.chars().any(|c| c.is_whitespace() || c.is_control())
    {
      return Err(DirectorySourceError::InvalidData);
    }
    if domain != DOMAIN {
      return Ok(None);
    }
    if self.id.is_empty()
      || self.id.len() > 256
      || self.id.chars().any(|c| c.is_control() || c.is_whitespace())
    {
      return Err(DirectorySourceError::InvalidData);
    }
    let name = self
      .name
      .full_name
      .trim()
      .chars()
      .filter(|c| !c.is_control())
      .take(200)
      .collect();
    Ok(Some(DirectoryEntry {
      id: self.id,
      email,
      name,
      suspended: self.suspended,
      archived: self.archived,
    }))
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use serde_json::{json, Value};

  fn person(email: &str) -> GoogleUser {
    serde_json::from_value(json!({"id": "stable-id", "primaryEmail": email})).unwrap()
  }

  #[test]
  fn validates_collection_before_treating_missing_users_as_empty() {
    fn valid(value: Value) -> bool {
      UsersPage::parse(&serde_json::to_vec(&value).unwrap()).is_ok()
    }
    assert!(valid(json!({"kind": COLLECTION_KIND})));
    assert!(valid(json!({"users": []})));
    assert!(!valid(json!({})));
    assert!(!valid(json!(["", "", []])));
    assert!(!valid(json!({"users": [["id", "x@walkup.studio"]]})));
    assert!(!valid(
      json!({"users": [{"id":"id", "primaryEmail":"x@walkup.studio", "name":["X"]}]})
    ));
    assert!(!valid(json!({"kind": COLLECTION_KIND, "users": null})));
    assert!(!valid(
      json!({"kind": "admin#directory#groups", "users": []})
    ));
  }

  #[test]
  fn rejects_malformed_identity_and_normalizes_workspace_users() {
    assert!(person("x@other.example").normalize().unwrap().is_none());
    assert!(person("x@walkup.studio.example")
      .normalize()
      .unwrap()
      .is_none());
    assert!(person("x@other@walkup.studio").normalize().is_err());
    let mut user = person(" Ada@Walkup.Studio ");
    user.name.full_name = " Ada\n Lovelace ".into();
    let entry = user.normalize().unwrap().unwrap();
    assert_eq!(entry.email, "ada@walkup.studio");
    assert_eq!(entry.id, "stable-id");
    assert_eq!(entry.name, "Ada Lovelace");
    let mut user = person("ada@walkup.studio");
    user.id.clear();
    assert!(user.normalize().is_err());
  }
}
