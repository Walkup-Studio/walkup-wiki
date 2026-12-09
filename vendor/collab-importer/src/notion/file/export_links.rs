use super::render::{MdLink, image_path, markdown_links};
use crate::error::ImporterError;
use percent_encoding::percent_decode_str;
use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum ImportTarget {
  Page(String),
  Row { view_id: String, row_id: String },
}

impl ImportTarget {
  pub(super) fn url(&self, host: &str, workspace: &str) -> String {
    match self {
      Self::Page(view) => format!("{host}/app/{workspace}/{view}"),
      Self::Row { view_id, row_id } => format!("{host}/app/{workspace}/{view_id}?r={row_id}"),
    }
  }
}

#[derive(Debug)]
pub(crate) struct ExportLinks {
  require_local_targets: bool,
  source_root: PathBuf,
  root: PathBuf,
  pages: HashMap<PathBuf, ImportTarget>,
  ids: HashMap<String, Option<ImportTarget>>,
  assets: HashSet<PathBuf>,
}

pub(super) enum Destination<'a> {
  Page(&'a ImportTarget),
  Asset(&'a PathBuf),
  External,
  Blocked,
  Missing,
}

fn trailing_id(path: &str) -> Option<String> {
  let end = path.trim_end_matches('/').rsplit('/').next()?;
  let stem = end
    .strip_suffix(".md")
    .or_else(|| end.strip_suffix(".csv"))
    .unwrap_or(end);
  let stem = stem.strip_suffix("_all").unwrap_or(stem);
  for size in [36, 32] {
    if let Some(tail) = stem.get(stem.len().saturating_sub(size)..)
      && tail.len() == size
      && let Ok(id) = uuid::Uuid::parse_str(tail)
    {
      return Some(id.simple().to_string());
    }
  }
  None
}

fn split_url(value: &str) -> &str {
  value.split(['?', '#']).next().unwrap_or("")
}

impl ExportLinks {
  pub(crate) fn new(
    root: PathBuf,
    pages: HashMap<PathBuf, ImportTarget>,
    assets: HashSet<PathBuf>,
  ) -> Result<Self, ImporterError> {
    let source_root = std::path::absolute(root)?;
    let root = source_root.canonicalize()?;
    let normalize = |path: &Path| -> Result<PathBuf, ImporterError> {
      let absolute = std::path::absolute(path)?;
      let relative = absolute
        .strip_prefix(&source_root)
        .or_else(|_| absolute.strip_prefix(&root))
        .map_err(|_| ImporterError::InvalidPathFormat)?;
      if relative
        .components()
        .any(|c| !matches!(c, Component::Normal(_)))
      {
        return Err(ImporterError::InvalidPathFormat);
      }
      Ok(root.join(relative))
    };
    let mut ids = HashMap::new();
    let mut safe_pages = HashMap::new();
    for (path, target) in pages {
      // A generated alias (e.g. a sibling database filename) need not exist.
      let absolute = normalize(&path)?;
      if absolute.try_exists()? && absolute.canonicalize()? != absolute {
        return Err(ImporterError::InvalidPathFormat);
      }
      if let Some(id) = absolute
        .file_name()
        .and_then(|f| f.to_str())
        .and_then(trailing_id)
      {
        let entry = ids.entry(id).or_insert_with(|| Some(target.clone()));
        if entry.as_ref() != Some(&target) {
          *entry = None;
        }
      }
      safe_pages.insert(absolute, target);
    }
    let mut safe_assets = HashSet::new();
    for asset in assets {
      let full = asset.canonicalize()?;
      if !full.starts_with(&root) || !full.is_file() || full != normalize(&asset)? {
        return Err(ImporterError::InvalidPathFormat);
      }
      safe_assets.insert(full);
    }
    Ok(Self {
      require_local_targets: false,
      source_root,
      root,
      pages: safe_pages,
      ids,
      assets: safe_assets,
    })
  }

  pub(crate) fn require_local_targets(mut self, required: bool) -> Self {
    self.require_local_targets = required;
    self
  }

  pub(super) fn checked_target(
    &self,
    source: &Path,
    url: &str,
  ) -> Result<Destination<'_>, ImporterError> {
    let destination = self.resolve(source, url);
    if self.require_local_targets && matches!(destination, Destination::Missing) {
      return Err(ImporterError::InvalidFileType(
        "Verified Notion export has an unresolved archive-local link".into(),
      ));
    }
    Ok(destination)
  }

  pub(super) fn resolve(&self, source: &Path, value: &str) -> Destination<'_> {
    let value = value.trim();
    let url = split_url(value);
    if let Some((scheme, remainder)) = value.split_once(':')
      && !scheme.is_empty()
      && scheme
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    {
      let lower = scheme.to_ascii_lowercase();
      if matches!(lower.as_str(), "http" | "https") {
        if let Some((host, path)) = remainder.strip_prefix("//").and_then(|s| s.split_once('/'))
          && matches!(
            host.to_ascii_lowercase().as_str(),
            "notion.so" | "www.notion.so" | "notion.site"
          )
          && let Some(id) = trailing_id(split_url(path))
          && let Some(Some(target)) = self.ids.get(&id)
        {
          return Destination::Page(target);
        }
        return Destination::External;
      }
      return if matches!(lower.as_str(), "mailto" | "tel") {
        Destination::External
      } else {
        Destination::Blocked
      };
    }
    if value.starts_with('#') {
      return Destination::External;
    }
    let Ok(decoded) = percent_decode_str(url).decode_utf8() else {
      return Destination::Missing;
    };
    if decoded.is_empty() || decoded.contains(['\\', '\0']) || decoded.starts_with('/') {
      return Destination::Missing;
    }
    let absolute_source = match std::path::absolute(source) {
      Ok(path) => path,
      Err(_) => return Destination::Missing,
    };
    let absolute_source = match absolute_source.strip_prefix(&self.source_root) {
      Ok(path) => self.root.join(path),
      Err(_) => absolute_source,
    };
    let Some(mut path) = absolute_source.parent().map(Path::to_owned) else {
      return Destination::Missing;
    };
    if !path.starts_with(&self.root) {
      return Destination::Missing;
    }
    for component in Path::new(decoded.as_ref()).components() {
      match component {
        Component::Normal(piece) => path.push(piece),
        Component::CurDir => {},
        Component::ParentDir if path != self.root => {
          path.pop();
        },
        _ => return Destination::Missing,
      }
    }
    if let Some(target) = self.pages.get(&path) {
      return Destination::Page(target);
    }
    if let Some(file) = self.assets.get(&path) {
      return Destination::Asset(file);
    }
    if matches!(
      path.extension().and_then(|s| s.to_str()),
      Some("md" | "csv") | None
    ) && let Some(id) = trailing_id(&decoded)
      && let Some(Some(target)) = self.ids.get(&id)
    {
      return Destination::Page(target);
    }
    Destination::Missing
  }

  pub(super) fn csv_assets<'a>(&'a self, source: &Path, cell: &str) -> Option<Vec<&'a PathBuf>> {
    if let Destination::Asset(path) = self.resolve(source, cell) {
      return Some(vec![path]);
    }
    if !cell.contains(',') {
      return None;
    }
    cell
      .split(',')
      .map(|s| match self.resolve(source, s.trim()) {
        Destination::Asset(path) => Some(path),
        _ => None,
      })
      .collect()
  }

  pub(super) fn check_csv_links(&self, source: &Path, cell: &str) -> Result<(), ImporterError> {
    if !self.require_local_targets || self.csv_assets(source, cell).is_some() {
      return Ok(());
    }
    // Notion CSV has no field schema. Titles and comments can be literal
    // filenames. Validate destination syntax and members of a known file list,
    // without guessing that an ordinary word or number names an attachment.
    let parts: Vec<_> = cell.split(", ").collect();
    let has_asset = parts
      .iter()
      .any(|piece| matches!(self.resolve(source, piece), Destination::Asset(_)));
    for piece in parts {
      let named = piece
        .strip_suffix(')')
        .and_then(|s| s.rsplit_once(" ("))
        .map(|(_, path)| path)
        .or_else(|| {
          piece
            .strip_prefix('[')?
            .strip_suffix(')')?
            .rsplit_once("](")
            .map(|(_, path)| path)
        });
      let path = named.unwrap_or(piece).trim();
      let decoded = percent_decode_str(split_url(path)).decode_utf8_lossy();
      let has_extension = Path::new(decoded.as_ref()).extension().is_some();
      let exported_path =
        !path.chars().any(char::is_whitespace) && decoded.contains('/') && has_extension;
      if has_asset || exported_path || (named.is_some() && (has_extension || decoded.contains('/')))
      {
        self.checked_target(source, path)?;
      }
    }
    Ok(())
  }

  pub(super) fn markdown_links(
    &self,
    source: &Path,
    text: &str,
  ) -> Result<Vec<MdLink>, ImporterError> {
    markdown_links(
      text,
      |url| matches!(self.resolve(source, url), Destination::Asset(path) if image_path(path)),
    )
  }

  pub(crate) fn unreferenced(&self, sources: &[PathBuf]) -> Result<Vec<PathBuf>, ImporterError> {
    let mut missing = self.assets.clone();
    for file in sources {
      let absolute = std::path::absolute(file)?;
      let relative = absolute
        .strip_prefix(&self.source_root)
        .or_else(|_| absolute.strip_prefix(&self.root))
        .map_err(|_| ImporterError::InvalidPathFormat)?;
      if !relative
        .components()
        .all(|part| matches!(part, Component::Normal(_)))
        || file.canonicalize()? != self.root.join(relative)
      {
        return Err(ImporterError::InvalidPathFormat);
      }
      match file.extension().and_then(|e| e.to_str()) {
        Some("md") => {
          let text = std::fs::read_to_string(file)?;
          for link in self.markdown_links(file, &text)? {
            if let Destination::Asset(path) = self.checked_target(file, &link.url)? {
              missing.remove(path);
            }
          }
        },
        Some("csv") => {
          let mut reader = csv::Reader::from_path(file).map_err(anyhow::Error::from)?;
          // Only non-primary columns containing exclusively local attachments
          // become clickable media cells. Files used only in a mixed text
          // column also need an open action on the private attachments page.
          let column_count = reader.headers().map_err(anyhow::Error::from)?.len();
          let mut media_columns = vec![Some(HashSet::new()); column_count];
          for record in reader.records() {
            let record = record.map_err(anyhow::Error::from)?;
            for (index, (column, cell)) in media_columns.iter_mut().zip(record.iter()).enumerate() {
              self.check_csv_links(file, cell)?;
              if index == 0 {
                continue;
              }
              let Some(files) = column else { continue };
              if cell.is_empty() {
                continue;
              }
              if let Some(paths) = self.csv_assets(file, cell) {
                files.extend(paths);
              } else {
                *column = None;
              }
            }
          }
          for path in media_columns.into_iter().flatten().flatten() {
            missing.remove(path);
          }
        },
        _ => {},
      }
    }
    let mut missing: Vec<_> = missing.into_iter().collect();
    missing.sort();
    Ok(missing)
  }

  pub(super) fn is_asset(&self, path: &Path) -> bool {
    self.assets.contains(path)
  }
}
