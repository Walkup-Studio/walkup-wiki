use super::hierarchy::{Source, companion_directories, source_id};

use anyhow::{Context, Result, ensure};
use csv::StringRecord;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

pub(super) const SIDECAR: &str = "walkup-notion-row-map.json";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Overlay {
  version: u32,
  tables: Vec<TableOverlay>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TableOverlay {
  notion_id: String,
  csv_sha256: String,
  row_pages: Vec<Option<String>>,
}

pub(super) struct Table {
  pub headers: StringRecord,
  pub rows: Vec<StringRecord>,
  pub sha256: String,
}

impl Table {
  pub fn read(path: &Path) -> Result<Self> {
    let bytes = std::fs::read(path)?;
    let mut reader = csv::Reader::from_reader(bytes.as_slice());
    let headers = reader
      .headers()
      .context("Invalid database CSV header")?
      .clone();
    let rows = reader
      .records()
      .collect::<Result<Vec<_>, _>>()
      .context("Invalid database CSV row")?;
    Ok(Self {
      headers,
      rows,
      sha256: hex::encode(Sha256::digest(&bytes)),
    })
  }
}

type RowKey = (PathBuf, usize);
pub(super) type RowPages = HashMap<RowKey, PathBuf>;

pub(super) fn match_documents(
  root: &Path,
  sources: &BTreeMap<PathBuf, Source>,
  tables: &BTreeMap<PathBuf, Table>,
) -> Result<RowPages> {
  let mut assignments = RowPages::new();
  let mut claimed = HashSet::new();
  let mut authoritative_tables = HashSet::new();
  let mut by_id = HashMap::new();
  for (path, source) in sources {
    if let Some(id) = &source.id {
      ensure!(
        by_id
          .insert((id.as_str(), path.extension()), path)
          .is_none(),
        "Duplicate source page identity"
      );
    }
  }

  let database_ids: HashSet<_> = tables.keys().filter_map(|p| source_id(p)).collect();
  let overlay_path = root.join(SIDECAR);
  if overlay_path.exists() {
    let overlay: Overlay = serde_json::from_slice(&std::fs::read(overlay_path)?)
      .context("Invalid Notion row identity manifest")?;
    ensure!(
      overlay.version == 1,
      "Unsupported Notion row identity manifest version"
    );
    let mut seen_tables = HashSet::new();
    for entry in overlay.tables {
      ensure!(
        seen_tables.insert(entry.notion_id.clone()),
        "Repeated table in row identity manifest"
      );
      let path = *by_id
        .get(&(entry.notion_id.as_str(), Some(std::ffi::OsStr::new("csv"))))
        .context("Unknown table in row identity manifest")?;
      let table = tables
        .get(path)
        .context("Row identity manifest refers to a partial CSV")?;
      ensure!(
        table.sha256 == entry.csv_sha256 && table.rows.len() == entry.row_pages.len(),
        "Row identity manifest does not match the source CSV"
      );
      authoritative_tables.insert(path.clone());
      let dirs = companion_directories(path, &sources[path]);
      for (i, id) in entry.row_pages.into_iter().enumerate() {
        let Some(id) = id else { continue };
        let doc = *by_id
          .get(&(id.as_str(), Some(std::ffi::OsStr::new("md"))))
          .context("Unknown row page in identity manifest")?;
        ensure!(
          dirs.iter().any(|d| doc.parent() == Some(d)) && claimed.insert(doc.clone()),
          "Invalid or repeated row-page scope"
        );
        // Accept a renamed exported row (e.g. a blank title) when HTML identifies it,
        // but reject a mapping contradicting an unambiguous exact title in this table.
        let heading = sources[doc].heading.as_deref().unwrap_or("");
        let expected = table.rows[i].get(0).unwrap_or("").trim();
        ensure!(
          heading == expected
            || !table
              .rows
              .iter()
              .any(|r| r.get(0).is_some_and(|v| v.trim() == heading)),
          "Row identity manifest conflicts with a known source title"
        );
        for (j, key) in table.headers.iter().enumerate().skip(1) {
          if let Some(value) = sources[doc].properties.get(key)
            && table.rows[i]
              .get(j)
              .is_some_and(|cell| cell.trim() != value)
            && table.rows.iter().any(|r| {
              r.get(0) == table.rows[i].get(0) && r.get(j).is_some_and(|cell| cell.trim() == value)
            })
          {
            anyhow::bail!("Row identity manifest contradicts a discriminating row property");
          }
        }
        if database_ids.contains(&id) {
          let nested = *by_id
            .get(&(id.as_str(), Some(std::ffi::OsStr::new("csv"))))
            .context("Missing nested row database")?;
          ensure!(
            nested != path && sources[doc].links_to_sibling(doc, nested),
            "Nested row database requires an exact source link to its sibling CSV"
          );
        }
        assignments.insert((path.clone(), i), doc.clone());
      }
    }
  }

  // Only bind when the row AND the page select one another uniquely. Multiple spreadsheets
  // can share a directory and duplicate titles can refer to entirely different records.
  let mut candidates: BTreeMap<RowKey, Vec<PathBuf>> = BTreeMap::new();
  let mut by_dir: HashMap<&Path, Vec<(&PathBuf, &Source)>> = HashMap::new();
  for (path, source) in sources {
    if source.heading.is_some() && !claimed.contains(path) {
      by_dir
        .entry(path.parent().unwrap())
        .or_default()
        .push((path, source));
    }
  }
  for (path, table) in tables {
    // Each covered ordinal was verified against HTML, including rows with no Markdown.
    if authoritative_tables.contains(path) {
      continue;
    }
    let dirs: HashSet<_> = companion_directories(path, &sources[path])
      .into_iter()
      .collect();
    let docs: Vec<_> = dirs
      .iter()
      .flat_map(|d| by_dir.get(d.as_path()).into_iter().flatten())
      .collect();
    let mut titles: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, row) in table.rows.iter().enumerate() {
      titles
        .entry(row.get(0).unwrap_or("").trim())
        .or_default()
        .push(i);
    }
    for (doc, source) in docs {
      let heading = source.heading.as_deref().unwrap();
      let Some(rows) = titles.get(heading) else {
        continue;
      };
      // Database landing Markdown is a separate, editable document, even if its
      // Notion ID is also used by the accompanying CSV.
      if source
        .id
        .as_ref()
        .is_some_and(|id| database_ids.contains(id))
      {
        continue;
      }
      let compatible: Vec<_> = rows
        .iter()
        .copied()
        .filter(|&i| {
          rows.len() == 1
            || table.headers.iter().enumerate().skip(1).all(|(j, key)| {
              source
                .properties
                .get(key)
                .is_none_or(|v| table.rows[i].get(j).is_some_and(|cell| cell.trim() == v))
            })
        })
        .collect();
      for i in compatible {
        candidates
          .entry((path.clone(), i))
          .or_default()
          .push((*doc).clone());
      }
    }
  }

  let mut doc_counts = HashMap::new();
  for docs in candidates.values() {
    for p in docs {
      *doc_counts.entry(p.clone()).or_insert(0) += 1;
    }
  }
  let mut ambiguous = 0;
  for (row, choices) in candidates {
    if choices.len() == 1 && doc_counts[&choices[0]] == 1 {
      assignments.insert(row, choices.into_iter().next().unwrap());
    } else {
      ambiguous += 1;
    }
  }
  ensure!(
    ambiguous == 0,
    "{} CSV rows have ambiguous page identities; supply a verified row identity manifest",
    ambiguous
  );
  Ok(assignments)
}
