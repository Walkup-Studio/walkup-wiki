use std::env::VarError;

/// Read a setting, accepting its former AppFlowy environment name when the Wiki setting is absent.
pub fn read_env_var(key: &str) -> Result<String, VarError> {
  read_env_var_with(key, |name| std::env::var(name))
}

fn read_env_var_with(
  key: &str,
  read: impl Fn(&str) -> Result<String, VarError>,
) -> Result<String, VarError> {
  match (read(key), key.strip_prefix("WIKI_")) {
    (Err(VarError::NotPresent), Some(suffix)) => read(&format!("APPFLOWY_{suffix}")),
    (result, _) => result,
  }
}

pub fn get_env_var(key: &str, default: &str) -> String {
  read_env_var(key).unwrap_or_else(|err| {
    match err {
      VarError::NotPresent => {
        tracing::info!("using default environment variable {}:{}", key, default)
      },
      VarError::NotUnicode(_) => {
        tracing::error!(
          "{} is not a valid UTF-8 string, use default value:{}",
          key,
          default
        );
      },
    }
    default.to_owned()
  })
}

/// Optionally get an environment variable.
/// if value is empty, return None.
pub fn get_env_var_opt(key: &str) -> Option<String> {
  match read_env_var(key) {
    Ok(val) => {
      if val.is_empty() {
        None
      } else {
        Some(val)
      }
    },
    Err(_) => {
      tracing::info!("using default environment variable {}:None", key);
      None
    },
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn wiki_setting_takes_precedence_over_legacy_value() {
    let read = |name: &str| match name {
      "WIKI_ACCESS_CONTROL" => Ok("true".to_owned()),
      "APPFLOWY_ACCESS_CONTROL" => Ok("false".to_owned()),
      _ => Err(VarError::NotPresent),
    };
    assert_eq!(
      read_env_var_with("WIKI_ACCESS_CONTROL", read),
      Ok("true".to_owned())
    );
  }

  #[test]
  fn missing_wiki_setting_uses_legacy_value() {
    let read = |name: &str| match name {
      "APPFLOWY_WEB_URL" => Ok("https://wiki.example.test".to_owned()),
      _ => Err(VarError::NotPresent),
    };
    assert_eq!(
      read_env_var_with("WIKI_WEB_URL", read),
      Ok("https://wiki.example.test".to_owned())
    );
    assert_eq!(
      read_env_var_with("WIKI_OTHER", read),
      Err(VarError::NotPresent)
    );
  }

  #[test]
  fn explicitly_empty_or_invalid_wiki_setting_does_not_use_legacy_value() {
    let read = |name: &str| match name {
      "WIKI_WEB_URL" => Ok(String::new()),
      "WIKI_OTHER" => Err(VarError::NotUnicode("invalid".into())),
      _ => panic!("should not read another environment variable"),
    };
    assert_eq!(read_env_var_with("WIKI_WEB_URL", read), Ok(String::new()));
    assert_eq!(
      read_env_var_with("WIKI_OTHER", read),
      Err(VarError::NotUnicode("invalid".into()))
    );
  }
}
