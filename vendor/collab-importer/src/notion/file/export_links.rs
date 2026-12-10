use super::render::{MdLink, image_path, markdown_links};
use crate::error::ImporterError;
use percent_encoding::percent_decode_str;
use std::collections::{BTreeSet, HashMap, HashSet};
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
  pub(crate) restored: HashMap<PathBuf, crate::notion::restore::TableRestore>,
  require_local_targets: bool,
  source_root: PathBuf,
  root: PathBuf,
  pages: HashMap<PathBuf, ImportTarget>,
  ids: HashMap<String, Option<ImportTarget>>,
  assets: HashSet<PathBuf>,
  pub(crate) missing_attachments: Vec<String>,
}

pub(super) enum Destination<'a> {
  Page(&'a ImportTarget),
  Asset(&'a PathBuf),
  External,
  Empty,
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
      restored: HashMap::new(),
      require_local_targets: false,
      source_root,
      root,
      pages: safe_pages,
      ids,
      assets: safe_assets,
      missing_attachments: Vec::new(),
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
    if value.is_empty() {
      return Destination::Empty;
    }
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
    let Some(path) = self.local_path(source, url) else {
      return Destination::Missing;
    };
    if let Some(target) = self.pages.get(&path) {
      return Destination::Page(target);
    }
    if let Some(file) = self.assets.get(&path) {
      return Destination::Asset(file);
    }
    if matches!(
      path.extension().and_then(|s| s.to_str()),
      Some("md" | "csv") | None
    ) && let Some(id) = path
      .file_name()
      .and_then(|s| s.to_str())
      .and_then(trailing_id)
      && let Some(Some(target)) = self.ids.get(&id)
    {
      return Destination::Page(target);
    }
    Destination::Missing
  }

  fn local_path(&self, source: &Path, url: &str) -> Option<PathBuf> {
    let decoded = percent_decode_str(url).decode_utf8().ok()?;
    if decoded.is_empty() || decoded.contains(['\\', '\0']) || decoded.starts_with('/') {
      return None;
    }
    let absolute = std::path::absolute(source).ok()?;
    let source = match absolute.strip_prefix(&self.source_root) {
      Ok(relative) => self.root.join(relative),
      Err(_) => absolute,
    };
    let mut path = source.parent()?.to_owned();
    if !path.starts_with(&self.root) {
      return None;
    }
    for component in Path::new(decoded.as_ref()).components() {
      match component {
        Component::Normal(piece) => path.push(piece),
        Component::CurDir => {},
        Component::ParentDir if path != self.root => {
          path.pop();
        },
        _ => return None,
      }
    }
    Some(path)
  }

  fn record_missing_attachment(
    &self,
    source: &Path,
    url: &str,
    file_hint: bool,
    missing: &mut BTreeSet<String>,
  ) {
    let Some(path) = self.local_path(source, split_url(url.trim())) else {
      return;
    };
    let extension = path
      .extension()
      .and_then(|s| s.to_str())
      .unwrap_or_default();
    if extension.eq_ignore_ascii_case("md")
      || extension.eq_ignore_ascii_case("csv")
      || (!file_hint && extension.is_empty())
    {
      return;
    }
    if let Ok(relative) = path.strip_prefix(&self.root)
      && let Some(name) = relative.to_str()
      && !name.is_empty()
      && !name.chars().any(char::is_control)
    {
      missing.insert(name.to_owned());
    }
  }

  fn csv_asset(&self, source: &Path, value: &str) -> Option<&PathBuf> {
    match self.resolve(source, value) {
      Destination::Asset(path) => return Some(path),
      Destination::Missing => {},
      _ => return None,
    }
    // Older Notion exports write some CSV file cells relative to the export
    // root. Prefer the ordinary source-relative match, then require an exact
    // in-archive path with no parent traversal or absolute components.
    let decoded = percent_decode_str(split_url(value.trim()))
      .decode_utf8()
      .ok()?;
    let path = Path::new(decoded.as_ref());
    if decoded.contains(['\\', '\0'])
      || path.components().count() < 2
      || !path
        .components()
        .all(|component| matches!(component, Component::Normal(_)))
    {
      return None;
    }
    self.assets.get(&self.root.join(path))
  }

  pub(super) fn csv_assets<'a>(&'a self, source: &Path, cell: &str) -> Option<Vec<&'a PathBuf>> {
    if let Some(path) = self.csv_asset(source, cell) {
      return Some(vec![path]);
    }
    if !cell.contains(',') {
      return None;
    }
    cell
      .split(',')
      .map(|s| self.csv_asset(source, s.trim()))
      .collect()
  }

  pub(super) fn check_csv_links(
    &self,
    source: &Path,
    cell: &str,
    file_column: bool,
    mut missing: Option<&mut BTreeSet<String>>,
  ) -> Result<(), ImporterError> {
    if (!self.require_local_targets && missing.is_none()) || self.csv_assets(source, cell).is_some()
    {
      return Ok(());
    }
    // The exact archive lookup above takes precedence for filenames that contain
    // literal commas. Split remaining file lists the same way as csv_assets.
    let parts: Vec<_> = cell.split(',').map(str::trim).collect();
    let file_list = parts
      .iter()
      .any(|piece| self.csv_asset(source, piece).is_some());
    for piece in parts {
      let markdown = piece
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(')'))
        .and_then(|s| s.rsplit_once("]("))
        .map(|(_, path)| path);
      let named = piece
        .strip_suffix(')')
        .and_then(|s| s.rsplit_once(" ("))
        .map(|(_, path)| path);
      let path = markdown.or(named).unwrap_or(piece).trim();
      if self.csv_asset(source, path).is_some() {
        continue;
      }
      let decoded = percent_decode_str(split_url(path)).decode_utf8_lossy();
      let relative = Path::new(decoded.as_ref());
      let extension = relative.extension().and_then(|s| s.to_str());
      let parent = relative
        .parent()
        .filter(|path| !path.as_os_str().is_empty());
      // CSV has no field schema. A dotted username on a scheme-less website,
      // or a title such as "Item (2/3)", is not evidence of an attachment.
      let archive_directory = parent
        .and_then(|p| p.components().next())
        .is_some_and(|first| {
          if let Component::Normal(first) = first
            && let Some(directory) = source.parent().map(|p| p.join(first))
            && let Ok(directory) = directory.canonicalize()
          {
            return directory.starts_with(&self.root) && directory.is_dir();
          }
          false
        });
      let notion_page = trailing_id(&decoded).is_some()
        || (matches!(extension, Some("md" | "csv")) && (parent.is_some() || named.is_some()));
      let looks_like_link = markdown.is_some()
        || file_list
        || notion_page
        || (file_column && (extension.is_some() || parent.is_some()))
        || (archive_directory && extension.is_some());
      if looks_like_link
        && matches!(self.checked_target(source, path)?, Destination::Missing)
        && let Some(missing) = missing.as_deref_mut()
      {
        self.record_missing_attachment(source, path, file_column, missing);
      }
    }
    Ok(())
  }

  pub(super) fn csv_file_columns(
    &self,
    source: &Path,
    headers: &csv::StringRecord,
    records: &[csv::StringRecord],
  ) -> Vec<bool> {
    headers
      .iter()
      .enumerate()
      .map(|(index, name)| {
        matches!(
          name.to_ascii_lowercase().as_str(),
          "file" | "files" | "attachment" | "attachments" | "files & media"
        ) || records
          .iter()
          .filter_map(|r| r.get(index))
          .any(|cell| self.csv_assets(source, cell).is_some())
      })
      .collect()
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

  pub(crate) fn scan_attachments(
    &mut self,
    sources: &[PathBuf],
  ) -> Result<Vec<PathBuf>, ImporterError> {
    let mut unreferenced = self.assets.clone();
    let mut missing = BTreeSet::new();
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
            match self.checked_target(file, &link.url)? {
              Destination::Asset(path) => {
                unreferenced.remove(path);
              },
              Destination::Missing => {
                self.record_missing_attachment(file, &link.url, link.image, &mut missing)
              },
              _ => {},
            }
          }
        },
        Some("csv") => {
          let mut reader = csv::Reader::from_path(file).map_err(anyhow::Error::from)?;
          // Only non-primary columns containing exclusively local attachments
          // become clickable media cells. Files used only in a mixed text
          // column also need an open action on the private attachments page.
          let headers = reader.headers().map_err(anyhow::Error::from)?.clone();
          let records = reader
            .records()
            .collect::<Result<Vec<_>, _>>()
            .map_err(anyhow::Error::from)?;
          let file_columns = self.csv_file_columns(file, &headers, &records);
          let mut media_columns = vec![Some(HashSet::new()); headers.len()];
          for record in records {
            for (index, (column, cell)) in media_columns.iter_mut().zip(record.iter()).enumerate() {
              self.check_csv_links(file, cell, file_columns[index], Some(&mut missing))?;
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
            unreferenced.remove(path);
          }
        },
        _ => {},
      }
    }
    self.missing_attachments = missing.into_iter().collect();
    let mut unreferenced: Vec<_> = unreferenced.into_iter().collect();
    unreferenced.sort();
    Ok(unreferenced)
  }

  pub(super) fn is_asset(&self, path: &Path) -> bool {
    self.assets.contains(path)
  }
}
