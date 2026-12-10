use crate::error::ImporterError;
use std::fmt::Display;

use fancy_regex::Regex;
use markdown::mdast::Node;

use percent_encoding::percent_decode_str;

use crate::notion::page::{ExternalLink, ExternalLinkType};
use std::path::{Component, Path};
pub(crate) fn collect_links_from_node(node: &Node, links: &mut Vec<String>) {
  if let Node::Link(link) = node {
    links.push(link.url.clone());
  }
  if let Some(children) = node.children() {
    for child in children {
      collect_links_from_node(child, links);
    }
  }
}
fn link_type_from_extension(extension: Option<&str>) -> ExternalLinkType {
  match extension {
    Some("md") => ExternalLinkType::Markdown,
    Some("csv") => ExternalLinkType::CSV,
    _ => ExternalLinkType::Unknown,
  }
}

pub(crate) fn extract_external_links(path_str: &str) -> Result<Vec<ExternalLink>, ImporterError> {
  let path_str = percent_decode_str(path_str).decode_utf8()?.to_string();
  let mut result = Vec::new();
  let re = Regex::new(r"^(.*?)\s*([a-f0-9]{32})(?:\.(\w+))?$").unwrap();
  let path = Path::new(&path_str);

  for component in path.components() {
    if let Component::Normal(component_str) = component {
      if let Some(component_str) = component_str.to_str() {
        if let Ok(Some(captures)) = re.captures(component_str) {
          let name = captures.get(1).map_or("", |m| m.as_str()).to_string();
          let id = captures.get(2).map_or("", |m| m.as_str()).to_string();
          let link_type = captures
            .get(3)
            .map(|m| link_type_from_extension(Some(m.as_str())))
            .unwrap_or(ExternalLinkType::Unknown);

          result.push(ExternalLink {
            name,
            id,
            link_type,
            file_name: path
              .file_name()
              .and_then(|name| name.to_str())
              .map(|s| s.to_string())
              .unwrap_or_default(),
          });
        }
      } else {
        return Err(ImporterError::Internal(anyhow::anyhow!(
          "Non-UTF8 path component"
        )));
      }
    }
  }

  Ok(result)
}

pub struct DeltaLink {
  pub file_name: String,
  pub link: String,
  #[allow(dead_code)]
  pub start: usize,
  #[allow(dead_code)]
  pub end: usize,
}

impl Display for DeltaLink {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    write!(
      f,
      "DeltaLink {{ file_name: {}, link: {} }}",
      self.file_name, self.link
    )
  }
}

pub fn extract_delta_link(input: &str) -> Option<DeltaLink> {
  let re = Regex::new(r"!\[(.*?)\]\((.*?)\)").unwrap();

  if let Some(captures) = re.captures(input).ok().flatten() {
    let file_name = captures.get(1)?.as_str().to_string();
    let link = captures.get(2)?.as_str().to_string();
    let start = captures.get(0)?.start();
    let end = captures.get(0)?.end();

    return Some(DeltaLink {
      file_name,
      link,
      start,
      end,
    });
  }

  None
}

pub(super) fn name_and_id_from_path(
  path: &Path,
) -> Result<(String, Option<String>), ImporterError> {
  let re =
    Regex::new(r"^(.*?)(?:\s+([a-f0-9]{32}))?(?:_[a-zA-Z0-9]+)?(?:\.[a-zA-Z0-9]+)?\s*$").unwrap();

  let input = path
    .file_name()
    .and_then(|name| name.to_str())
    .ok_or(ImporterError::InvalidPathFormat)?;

  if let Ok(Some(captures)) = re.captures(input) {
    let file_name = captures
      .get(1)
      .map(|m| m.as_str().trim().to_string())
      .filter(|s| !s.is_empty())
      .ok_or(ImporterError::InvalidPathFormat)?;

    let file_id = captures.get(2).map(|m| m.as_str().to_string());
    return Ok((file_name, file_id));
  }

  // Fallback for cases where no ID is present but a valid name exists
  Err(ImporterError::InvalidPathFormat)
}

pub(crate) fn file_name_from_path(path: &Path) -> Result<String, ImporterError> {
  path
    .file_name()
    .ok_or_else(|| ImporterError::InvalidPath("can't get file name".to_string()))?
    .to_str()
    .ok_or_else(|| ImporterError::InvalidPath("file name is not a valid string".to_string()))
    .map(|s| s.to_string())
}

#[cfg(test)]
mod extract_delta_link_tests {
  use super::*;

  #[test]
  fn test_extract_info_valid_input() {
    let input =
      "![Dishes at Broken Spanish, in Downtown LA.](christine-siracusa-363257-unsplash.jpg)";
    let result = extract_delta_link(input);
    assert!(result.is_some());
    let delta_link = result.unwrap();
    assert_eq!(
      delta_link.file_name,
      "Dishes at Broken Spanish, in Downtown LA."
    );
    assert_eq!(delta_link.link, "christine-siracusa-363257-unsplash.jpg");
    assert_eq!(delta_link.start, 0);
    assert_eq!(delta_link.end, input.len());
  }

  #[test]
  fn test_extract_info_no_alt_text() {
    let input = "![](christine-siracusa-363257-unsplash.jpg)";
    let result = extract_delta_link(input);
    assert!(result.is_some());
    let delta_link = result.unwrap();
    assert_eq!(delta_link.file_name, "");
    assert_eq!(delta_link.link, "christine-siracusa-363257-unsplash.jpg");
    assert_eq!(delta_link.start, 0);
    assert_eq!(delta_link.end, input.len());
  }

  #[test]
  fn test_extract_info_no_link() {
    let input = "![Dishes at Broken Spanish, in Downtown LA.]()";
    let result = extract_delta_link(input);
    assert!(result.is_some());
    let delta_link = result.unwrap();
    assert_eq!(
      delta_link.file_name,
      "Dishes at Broken Spanish, in Downtown LA."
    );
    assert_eq!(delta_link.link, "");
    assert_eq!(delta_link.start, 0);
    assert_eq!(delta_link.end, input.len());
  }

  #[test]
  fn test_extract_info_invalid_format() {
    let input = "This is not an image markdown";
    let result = extract_delta_link(input);
    assert!(result.is_none());
  }

  #[test]
  fn test_extract_info_partial_markdown() {
    let input = "![Only alt text]";
    let result = extract_delta_link(input);
    assert!(result.is_none());
  }

  #[test]
  fn test_extract_info_special_characters() {
    let input = "![Special chars & symbols: @#$%^&*()!](file-with-special-chars-@#$%.jpg)";
    let result = extract_delta_link(input);
    assert!(result.is_some());
    let delta_link = result.unwrap();
    assert_eq!(delta_link.file_name, "Special chars & symbols: @#$%^&*()!");
    assert_eq!(delta_link.link, "file-with-special-chars-@#$%.jpg");
    assert_eq!(delta_link.start, 0);
    assert_eq!(delta_link.end, input.len());
  }
}

#[cfg(test)]
mod name_and_id_from_path_tests {
  use super::*;

  #[test]
  fn test_valid_path_with_single_space() {
    let path = Path::new("root 3 103d4deadd2c80b482abfc878985035f");
    let result = name_and_id_from_path(path);
    assert!(result.is_ok());
    let (name, id) = result.unwrap();
    assert_eq!(name, "root 3");
    assert_eq!(id.unwrap(), "103d4deadd2c80b482abfc878985035f");
  }

  #[test]
  fn test_valid_path_with_single_space2() {
    let path = Path::new("root 1 2 3 103d4deadd2c80b482abfc878985035f");
    let result = name_and_id_from_path(path);
    assert!(result.is_ok());
    let (name, id) = result.unwrap();
    assert_eq!(name, "root 1 2 3");
    assert_eq!(id.unwrap(), "103d4deadd2c80b482abfc878985035f");
  }

  #[test]
  fn test_valid_path_with_dashes() {
    let path = Path::new("root-2-1 103d4deadd2c8032bc32d094d8d5f41f");
    let result = name_and_id_from_path(path);
    assert!(result.is_ok());
    let (name, id) = result.unwrap();
    assert_eq!(name, "root-2-1");
    assert_eq!(id.unwrap(), "103d4deadd2c8032bc32d094d8d5f41f");
  }

  #[test]
  fn test_invalid_path_format_missing_id() {
    let path = Path::new("root-2-1");
    let (_name, id) = name_and_id_from_path(path).unwrap();
    assert!(id.is_none());
  }

  #[test]
  fn test_invalid_path_format_missing_name() {
    let path = Path::new(" 103d4deadd2c8032bc32d094d8d5f41f");
    let result = name_and_id_from_path(path);
    assert!(result.is_err());
    assert_eq!(result.unwrap_err().to_string(), "Invalid path format");
  }

  #[test]
  fn test_path_with_multiple_spaces_in_name() {
    let path = Path::new("root with spaces 103d4deadd2c8032bc32d094d8d5f41f");
    let result = name_and_id_from_path(path);
    assert!(result.is_ok());
    let (name, id) = result.unwrap();
    assert_eq!(name, "root with spaces");
    assert_eq!(id.unwrap(), "103d4deadd2c8032bc32d094d8d5f41f");
  }

  #[test]
  fn test_space_name() {
    let path = Path::new("first space");
    let (name, id) = name_and_id_from_path(path).unwrap();
    assert_eq!(name, "first space");
    assert!(id.is_none());
  }

  #[test]
  fn test_file_name_with_ext() {
    let path = Path::new("My tasks 6db51a77742b4b11bedb1f0e02e27af8.md");
    let (name, id) = name_and_id_from_path(path).unwrap();
    assert_eq!(name, "My tasks");
    assert_eq!(id.unwrap(), "6db51a77742b4b11bedb1f0e02e27af8");
  }

  #[test]
  fn test_file_name_with_id() {
    let path = Path::new("space two 4331f936c1de4ec2bed58d49d9826c76  ");
    let (name, id) = name_and_id_from_path(path).unwrap();
    assert_eq!(name, "space two");
    assert_eq!(id.unwrap(), "4331f936c1de4ec2bed58d49d9826c76");
  }

  #[test]
  fn test_file_name_with_all_csv() {
    let path = Path::new("Projects 58b8977d6e4444a98ec4d64176a071e5_all.csv");
    let (name, id) = name_and_id_from_path(path).unwrap();
    assert_eq!(name, "Projects");
    assert_eq!(id.unwrap(), "58b8977d6e4444a98ec4d64176a071e5");
  }
  #[test]
  fn version_number_name_test() {
    let path = Path::new("v0 7 2 11f96b61692380489555ecb38b723e46");
    let (name, id) = name_and_id_from_path(path).unwrap();
    assert_eq!(name, "v0 7 2");
    assert_eq!(id.unwrap(), "11f96b61692380489555ecb38b723e46");
  }
}

#[cfg(test)]
mod extract_external_links_tests {
  use super::*;

  #[test]
  fn test_extract_external_links_valid_md_path() {
    // Test with a valid path containing an external link
    let path_str = "folder/Marketing_campaign e445ee1fb7ff4591be2de17d906df97e.md";
    let result = extract_external_links(path_str);

    assert!(result.is_ok());
    let links = result.unwrap();
    assert_eq!(links.len(), 1);

    let link = &links[0];
    assert_eq!(link.name, "Marketing_campaign");
    assert_eq!(link.id, "e445ee1fb7ff4591be2de17d906df97e");
    assert_eq!(link.link_type, ExternalLinkType::Markdown);
  }

  #[test]
  fn test_extract_external_links_valid_csv_path() {
    // Test with a valid path containing an external link
    let path_str = "folder/Marketing_campaign e445ee1fb7ff4591be2de17d906df97e.csv";
    let result = extract_external_links(path_str);

    assert!(result.is_ok());
    let links = result.unwrap();
    assert_eq!(links.len(), 1);

    let link = &links[0];
    assert_eq!(link.name, "Marketing_campaign");
    assert_eq!(link.id, "e445ee1fb7ff4591be2de17d906df97e");
    assert_eq!(link.link_type, ExternalLinkType::CSV);
  }

  #[test]
  fn test_extract_external_links_multiple_components() {
    // Test with a path containing multiple components
    let path_str = "folder/Research_study e445ee1fb7ff4591be2de17d906df97e/file_2 a8e534ad763040029d0feb27fdb1820d.md";
    let result = extract_external_links(path_str);

    assert!(result.is_ok());
    let links = result.unwrap();
    assert_eq!(links.len(), 2);

    assert_eq!(links[0].name, "Research_study");
    assert_eq!(links[0].id, "e445ee1fb7ff4591be2de17d906df97e");
    assert_eq!(links[0].link_type, ExternalLinkType::Unknown);

    assert_eq!(links[1].name, "file_2");
    assert_eq!(links[1].id, "a8e534ad763040029d0feb27fdb1820d");
    assert_eq!(links[1].link_type, ExternalLinkType::Markdown);
  }
}
