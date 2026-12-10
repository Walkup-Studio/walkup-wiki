use jsonwebtoken::{decode, Algorithm, DecodingKey, Validation};
use serde::{Deserialize, Serialize};
use std::fmt::{Display, Formatter};

#[derive(Debug, Serialize)]
pub struct GoTrueServiceRoleClaims {
  pub role: String,
}

impl GoTrueServiceRoleClaims {
  pub fn encode(&self, jwt_secret: &[u8]) -> Result<String, jsonwebtoken::errors::Error> {
    jsonwebtoken::encode(
      &jsonwebtoken::Header::default(),
      &self,
      &jsonwebtoken::EncodingKey::from_secret(jwt_secret),
    )
  }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct GoTrueJWTClaims {
  // JWT standard claims
  pub aud: Option<String>,
  pub exp: Option<i64>,
  pub jti: Option<String>,
  pub iat: Option<i64>,
  pub iss: Option<String>,
  pub nbf: Option<i64>,
  pub sub: Option<String>,

  pub email: String,
  pub phone: String,
  pub app_metadata: serde_json::Value,
  pub user_metadata: serde_json::Value,
  pub role: String,
  pub aal: Option<String>,
  pub amr: Option<Vec<Amr>>,
  pub session_id: Option<String>,
}

impl Display for GoTrueJWTClaims {
  fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
    f.debug_struct("GoTrueJWTClaims")
      .field("exp", &self.exp)
      .field("email", &self.email)
      .finish()
  }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Amr {
  pub method: String,
  pub timestamp: u64,
  pub provider: Option<String>,
}

lazy_static::lazy_static! {
  pub static ref VALIDATION: Validation = {
    // GoTrue 0.8.0 emits a single audience string, including "" in older unconfigured deployments.
    let audience = std::env::var("GOTRUE_JWT_AUD").unwrap_or_default();
    let mut validation = Validation::new(Algorithm::HS256);
    validation.set_audience(&[audience]);
    validation.set_required_spec_claims(&["exp", "aud"]);
    validation
  };
}

impl GoTrueJWTClaims {
  pub fn decode(token: &str, secret: &[u8]) -> Result<Self, jsonwebtoken::errors::Error> {
    let token_data = decode::<Self>(token, &DecodingKey::from_secret(secret), &VALIDATION)?;
    Ok(token_data.claims)
  }
}

#[cfg(test)]
mod tests {
  use super::GoTrueJWTClaims;
  use jsonwebtoken::{encode, Algorithm, EncodingKey, Header};
  use serde_json::{json, Value};
  use std::time::{SystemTime, UNIX_EPOCH};

  #[test]
  fn accepts_gotrue_user_token_only_for_configured_audience() {
    let secret: &[u8] = &[7; 64];
    let audience = std::env::var("GOTRUE_JWT_AUD").unwrap_or_default();
    let now = SystemTime::now()
      .duration_since(UNIX_EPOCH)
      .unwrap()
      .as_secs();
    // GoTrue 0.8.0 serializes the user's single audience as a string.
    let claims = json!({
      "aud": audience, "exp": now + 3600, "iat": now, "sub": "fixture-user",
      "email": "staff@example.invalid", "phone": "", "role": "authenticated",
      "app_metadata": {}, "user_metadata": {}
    });
    let signed = |payload: &Value, algorithm, key: &[u8]| {
      encode(
        &Header::new(algorithm),
        payload,
        &EncodingKey::from_secret(key),
      )
      .unwrap()
    };
    let decode = |token: String| GoTrueJWTClaims::decode(&token, secret);
    let valid = decode(signed(&claims, Algorithm::HS256, secret)).unwrap();
    assert_eq!(valid.aud.as_deref(), Some(audience.as_str()));
    assert!(decode(signed(
      &claims,
      Algorithm::HS256,
      b"different disposable signature test key"
    ))
    .is_err());
    assert!(decode(signed(&claims, Algorithm::HS384, secret)).is_err());
    for (field, value) in [
      ("aud", Some(json!(format!("{audience}-different")))),
      ("aud", None),
      ("exp", Some(json!(now - 3600))),
      ("exp", None),
    ] {
      let mut invalid = claims.clone();
      match value {
        Some(value) => invalid[field] = value,
        None => {
          invalid.as_object_mut().unwrap().remove(field);
        },
      }
      assert!(
        decode(signed(&invalid, Algorithm::HS256, secret)).is_err(),
        "accepted invalid {field}"
      );
    }
  }
}
