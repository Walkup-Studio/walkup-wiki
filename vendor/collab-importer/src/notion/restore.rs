use super::hierarchy::source_id;
use super::restore_date::DateColumn;
use super::restore_people::People;
use super::restore_views::RestoreView;
use super::row_map::{RowPages, Table};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

pub(super) const SIDECAR: &str = "walkup-notion-properties.json";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TableRestore {
  notion_id: String,
  csv_sha256: String,
  row_pages: Vec<Option<String>>,
  pub(super) dates: Vec<DateColumn>,
  pub(super) people: People,
  pub(super) views: Vec<RestoreView>,
  // The exported field names and rule directions remain available even when a
  // missing predicate or property identifier prevents creating a working view.
  pub(super) exported_rules: Vec<serde_json::Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Properties {
  version: u32,
  tables: Vec<TableRestore>,
}

pub(super) fn load(
  root: &Path,
  tables: &BTreeMap<PathBuf, Table>,
  rows: &RowPages,
) -> Result<HashMap<PathBuf, TableRestore>> {
  let path = root.join(SIDECAR);
  let mut result = HashMap::new();
  if !path.try_exists()? {
    return Ok(result);
  }
  ensure!(
    root.join(super::row_map::SIDECAR).is_file(),
    "Property restoration requires a verified row manifest"
  );
  let metadata: Properties = serde_json::from_reader(std::fs::File::open(path)?)?;
  ensure!(
    metadata.version == 1,
    "Unknown Notion property manifest version"
  );
  let paths: HashMap<_, _> = tables
    .keys()
    .filter_map(|p| Some((source_id(p)?, p)))
    .collect();
  for entry in metadata.tables {
    let path = *paths
      .get(&entry.notion_id)
      .context("Property manifest references an unknown table")?;
    let table = &tables[path];
    ensure!(
      entry.csv_sha256 == table.sha256 && entry.row_pages.len() == table.rows.len(),
      "Property manifest does not match the source CSV"
    );
    for (ordinal, id) in entry.row_pages.iter().enumerate() {
      let expected = rows
        .get(&(path.clone(), ordinal))
        .and_then(|p| source_id(p));
      ensure!(
        id == &expected,
        "Property manifest disagrees with the verified source row identity"
      );
    }
    entry.people.validate_row_pages(&entry.row_pages)?;
    let mut dates = HashSet::new();
    ensure!(
      entry.dates.iter().all(|c| dates.insert(c.index))
        && entry.people.indices().all(|i| !dates.contains(&i)),
      "Overlapping property columns in manifest"
    );
    let mut views = HashSet::new();
    ensure!(
      entry.views.iter().all(|v| views.insert(v.id("validate"))),
      "Repeated restored view identity"
    );
    ensure!(
      result.insert(path.clone(), entry).is_none(),
      "Duplicate table in property manifest"
    );
  }
  Ok(result)
}

#[cfg(test)]
mod tests {
  use super::*;
  use serde_json::json;

  #[test]
  fn optional_overlay_is_bound_to_csv_bytes_and_source_row_identity() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let table_id = "11111111111111111111111111111111";
    let row_id = "22222222222222222222222222222222";
    let table = root.join(format!("Tasks {table_id}_all.csv"));
    std::fs::write(&table, "Name,Due\nTask,July 1\n").unwrap();
    let tables = BTreeMap::from([(table.clone(), Table::read(&table).unwrap())]);
    let rows = RowPages::from([((table.clone(), 0), root.join(format!("Task {row_id}.md")))]);
    assert!(load(root, &tables, &rows).unwrap().is_empty());
    std::fs::write(root.join(super::super::row_map::SIDECAR), "{}").unwrap();
    let mut entry = json!({
      "notion_id":table_id, "csv_sha256":tables[&table].sha256, "row_pages":[row_id],
      "dates":[], "people":{"columns":[]}, "views":[], "exported_rules":[]
    });
    let write = |entry: &serde_json::Value| {
      std::fs::write(
        root.join(SIDECAR),
        json!({"version":1,"tables":[entry]}).to_string(),
      )
      .unwrap();
    };
    write(&entry);
    assert_eq!(load(root, &tables, &rows).unwrap().len(), 1);
    entry["row_pages"][0] = json!("33333333333333333333333333333333");
    write(&entry);
    assert!(load(root, &tables, &rows).is_err());
    entry["row_pages"][0] = json!(row_id);
    entry["csv_sha256"] = json!("stale");
    write(&entry);
    assert!(load(root, &tables, &rows).is_err());
  }
}
