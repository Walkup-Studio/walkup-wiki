use super::*;
use futures::TryStreamExt;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::fs;
use tempfile::TempDir;

const DB: &str = "11111111111111111111111111111111";
const DOC_A: &str = "22222222222222222222222222222222";
const DOC_B: &str = "33333333333333333333333333333333";
const CSV: &[u8] = b"Name,Code\nReview,First\nReview,Second\n";

fn fixture(properties: bool) -> TempDir {
  let dir = tempfile::tempdir().unwrap();
  fs::create_dir(dir.path().join("Reviews")).unwrap();
  fs::write(dir.path().join(format!("Reviews {DB}_all.csv")), CSV).unwrap();
  for (id, code) in [(DOC_A, "First"), (DOC_B, "Second")] {
    let props = if properties {
      format!("Code: {code}\n\n")
    } else {
      String::new()
    };
    fs::write(
      dir.path().join(format!("Reviews/Review {id}.md")),
      format!("# Review\n\n{props}Body {code}\n"),
    )
    .unwrap();
  }
  dir
}

fn add_map(root: &Path, ids: serde_json::Value, hash: String) {
  fs::write(
    root.join(SIDECAR),
    serde_json::to_vec(&json!({"version": 1,"tables": [
      {"notion_id": DB, "csv_sha256": hash, "row_pages": ids}
    ]}))
    .unwrap(),
  )
  .unwrap();
}

#[test]
fn duplicate_titles_match_only_by_discriminating_evidence() {
  let fixture = fixture(true);
  let pages = discover(fixture.path(), "", "w").unwrap();
  assert_eq!(pages.len(), 1);
  let NotionFile::CSV {
    file_path,
    row_documents,
    ..
  } = &pages[0].notion_file
  else {
    panic!()
  };
  let ids = pages[0].csv_relation.row_ids(file_path).unwrap();
  assert_eq!(row_documents.len(), 2);
  for (i, id) in [DOC_A, DOC_B].iter().enumerate() {
    assert_eq!(row_documents[i].page.notion_id.as_deref(), Some(*id));
    let row: Uuid = ids[i].parse().unwrap();
    assert_eq!(
      row_documents[i].page.view_id,
      get_row_document_id(&row.into()).unwrap()
    );
  }
}

#[tokio::test]
async fn verified_view_filters_import_sparse_select_columns_without_changing_cell_values() {
  use crate::notion::restore_views::RestoreView;
  use collab::util::AnyMapExt;
  use collab_database::entity::FieldType;
  use collab_database::template::entity::CELL_DATA;

  let temp = tempfile::tempdir().unwrap();
  let root = temp.path();
  let csv = b"Name,Status,Empty,Repeated,Labels,Notes\nFirst,Open,,Waiting,\"Blue, Green\",draft\nSecond,Done,,Waiting,Orange,approved\n";
  fs::write(root.join(format!("Reviews {DB}_all.csv")), csv).unwrap();
  let digest = hex::encode(Sha256::digest(csv));
  add_map(root, json!([null, null]), digest.clone());
  let view: RestoreView = serde_json::from_value(json!({
    "key": "verified", "name": "Verified reviews", "conditions": [], "filters": [
      {"field": "Status", "operator": "select_is_any", "values": ["Open"]},
      {"field": "Empty", "operator": "select_is_any", "values": ["Blocked"], "hydrate_values": ["Blocked"]},
      {"field": "Repeated", "operator": "select_is_any", "values": ["Waiting"]},
      {"field": "Labels", "operator": "select_contains_any", "values": ["Green"]}
    ]
  })).unwrap();
  fs::write(
    root.join(crate::notion::restore::SIDECAR),
    json!({"version": 1, "tables": [{
      "notion_id": DB, "csv_sha256": digest, "row_pages": [null, null],
      "dates": [], "people": {"columns": []}, "views": [&view], "exported_rules": []
    }]})
    .to_string(),
  )
  .unwrap();

  let roots = discover(root, "http://localhost", "workspace").unwrap();
  let page = roots
    .iter()
    .find(|page| page.notion_id.as_deref() == Some(DB))
    .unwrap();
  let database = page.as_database().await.unwrap().database;
  let base = database.get_view(&page.view_id).unwrap();
  let restored = database.get_view(&view.id(&page.view_id)).unwrap();
  assert!(base.filters.is_empty());
  assert_eq!(restored.filters.len(), 4);
  assert_eq!(restored.row_orders, base.row_orders);
  let rows = &base.row_orders;
  assert_eq!(rows.len(), 2);
  for (name, field_type, cells) in [
    ("Status", FieldType::SingleSelect, ["Open", "Done"]),
    ("Empty", FieldType::SingleSelect, ["", ""]),
    ("Repeated", FieldType::SingleSelect, ["Waiting", "Waiting"]),
    ("Labels", FieldType::MultiSelect, ["Blue, Green", "Orange"]),
    ("Notes", FieldType::RichText, ["draft", "approved"]),
  ] {
    let field = database
      .get_all_fields()
      .into_iter()
      .find(|field| field.name == name)
      .unwrap();
    assert_eq!(FieldType::from(field.field_type), field_type);
    let reader = database.get_cell_reader(&field.id).unwrap();
    for (row, expected) in rows.iter().zip(cells) {
      let row = database.get_row(&row.id).await;
      let cell = row.cells.get(&field.id).unwrap();
      let encoded = cell.get_as::<String>(CELL_DATA).unwrap();
      assert_eq!(reader.convert_raw_cell_data(&encoded), expected, "{name}");
    }
  }
}

#[test]
fn ambiguous_duplicates_require_verified_manifest() {
  let fixture = fixture(false);
  let root = fixture.path();
  assert!(
    discover(root, "", "w")
      .unwrap_err()
      .to_string()
      .contains("ambiguous")
  );
  let digest = hex::encode(Sha256::digest(CSV));
  for (ids, hash) in [
    (json!([DOC_A, DOC_A]), digest.clone()),
    (json!([DOC_A, DOC_B]), "0".repeat(64)),
    (json!([DOC_A]), digest.clone()),
  ] {
    add_map(root, ids, hash);
    assert!(discover(root, "", "w").is_err());
  }
  fs::write(
    root.join("Outside 44444444444444444444444444444444.md"),
    "# Outside",
  )
  .unwrap();
  add_map(
    root,
    json!([DOC_A, "44444444444444444444444444444444"]),
    digest.clone(),
  );
  assert!(discover(root, "", "w").is_err());
  add_map(root, json!([DOC_B, DOC_A]), digest);
  let pages = discover(root, "", "w").unwrap();
  let page = pages
    .iter()
    .find(|p| p.notion_id.as_deref() == Some(DB))
    .unwrap();
  let NotionFile::CSV { row_documents, .. } = &page.notion_file else {
    panic!()
  };
  assert_eq!(row_documents[0].page.notion_id.as_deref(), Some(DOC_B));
}

#[test]
fn full_heading_and_physical_child_directory_are_both_preserved() {
  let dir = tempfile::tempdir().unwrap();
  let root = dir.path();
  fs::create_dir(root.join("Short title")).unwrap();
  fs::write(
    root.join(format!("Short title {DOC_A}.md")),
    "# Full title / including punctuation\n",
  )
  .unwrap();
  fs::write(
    root.join("Short title").join(format!("Child {DOC_B}.md")),
    "# Nested page\n",
  )
  .unwrap();
  let roots = discover(root, "", "w").unwrap();
  assert_eq!(roots.len(), 1);
  assert_eq!(roots[0].notion_name, "Full title / including punctuation");
  assert_eq!(roots[0].children.len(), 1);
  assert_eq!(roots[0].children[0].notion_name, "Nested page");
}

#[test]
fn shared_source_id_retains_landing_document_and_child_database() {
  let dir = fixture(true);
  fs::write(
    dir.path().join(format!("Reviews {DB}.md")),
    format!("# Reviews\n\n[Grid](Reviews%20{DB}_all.csv)"),
  )
  .unwrap();
  let mut roots = discover(dir.path(), "", "w").unwrap();
  assert_eq!(roots.len(), 1);
  let wrapper = roots.pop().unwrap();
  assert!(wrapper.notion_file.is_markdown());
  assert_eq!(wrapper.children.len(), 1);
  assert!(wrapper.children[0].notion_file.is_csv());
  assert_ne!(wrapper.view_id, wrapper.children[0].view_id);
}

#[tokio::test]
async fn legacy_public_fixtures_keep_database_hierarchy_and_rows() {
  for (archive, dir, db_count, row_count) in [
    (
      include_bytes!("../../../../tests/workspace/asset/project&task.zip").as_slice(),
      "project&task",
      2,
      21,
    ),
    (
      include_bytes!("../../../../tests/workspace/asset/blog_post.zip").as_slice(),
      "blog_post",
      0,
      0,
    ),
  ] {
    let tmp = tempfile::tempdir().unwrap();
    zip::ZipArchive::new(std::io::Cursor::new(archive))
      .unwrap()
      .extract(tmp.path())
      .unwrap();
    let imported = super::super::importer::NotionImporter::new(
      1,
      tmp.path().join(dir),
      Uuid::new_v4().to_string(),
      "http://localhost".into(),
    )
    .unwrap()
    .import()
    .await
    .unwrap();
    let items = imported
      .into_collab_stream()
      .await
      .try_collect::<Vec<_>>()
      .await
      .unwrap();
    let records = items
      .iter()
      .flat_map(|i| i.imported_collabs.iter())
      .collect::<Vec<_>>();
    assert_eq!(
      records
        .iter()
        .filter(|r| r.collab_type == collab_entity::CollabType::Database)
        .count(),
      db_count
    );
    assert_eq!(
      records
        .iter()
        .filter(|r| r.collab_type == collab_entity::CollabType::DatabaseRow)
        .count(),
      row_count
    );
    if db_count > 0 {
      assert_eq!(imported_names(&items), vec!["Projects", "Tasks"]);
      let projects = items.iter().find(|item| item.name == "Projects").unwrap();
      let crate::imported_collab::ImportType::Database { database_id, .. } = &projects.import_type
      else {
        panic!()
      };
      let media = projects
        .resources
        .iter()
        .find(|resource| resource.object_id == *database_id)
        .unwrap();
      let file = media
        .files
        .iter()
        .find(|path| path.ends_with("/appflowy_2x.png"))
        .expect("Projects must own its exported media file");
      assert_eq!(
        crate::util::FileId::from_path(&PathBuf::from(file))
          .await
          .unwrap(),
        "c9Ju1jv95fPw6irxJACDKPDox_-hfd-3_blIEapMaZc=.png"
      );
      let media_url =
        format!("/v1/blob/{database_id}/c9Ju1jv95fPw6irxJACDKPDox_-hfd-3_blIEapMaZc=.png");
      assert!(projects.imported_collabs.iter().any(|record| {
        record.collab_type == collab_entity::CollabType::DatabaseRow
          && record
            .encoded_collab
            .doc_state
            .windows(media_url.len())
            .any(|s| s == media_url.as_bytes())
      }));
    }
  }
}
fn imported_names(items: &[crate::imported_collab::ImportedCollabInfo]) -> Vec<&str> {
  let mut names = items
    .iter()
    .filter(|i| {
      matches!(
        i.import_type,
        crate::imported_collab::ImportType::Database { .. }
      )
    })
    .map(|i| i.name.as_str())
    .collect::<Vec<_>>();
  names.sort();
  names
}

#[test]
fn authoritative_absent_row_page_stays_an_independent_document() {
  let fixture = fixture(true);
  add_map(
    fixture.path(),
    json!([null, DOC_B]),
    hex::encode(Sha256::digest(CSV)),
  );
  let pages = discover(fixture.path(), "", "workspace").unwrap();
  let db = &pages[0];
  let NotionFile::CSV { row_documents, .. } = &db.notion_file else {
    panic!()
  };
  assert_eq!(row_documents.len(), 1);
  assert_eq!(row_documents[0].page.notion_id.as_deref(), Some(DOC_B));
  assert_eq!(db.children.len(), 1);
  assert_eq!(db.children[0].notion_id.as_deref(), Some(DOC_A));
}

#[test]
fn partial_csv_requires_verified_columns_rows_and_multiplicity() {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  let filtered = root.join(format!("Reviews {DB}.csv"));
  fs::write(root.join(format!("Reviews {DB}_all.csv")), CSV).unwrap();
  for conflict in ["Code\nUnknown\n", "Other\nFirst\n", "Code\nFirst\nFirst\n"] {
    fs::write(&filtered, conflict).unwrap();
    assert!(
      discover(root, "", "w")
        .unwrap_err()
        .to_string()
        .contains("Filtered CSV")
    );
  }
  fs::write(&filtered, "Code\nSecond\n").unwrap();
  assert_eq!(discover(root, "", "w").unwrap().len(), 1);
  let other = root.join("Standalone");
  fs::create_dir(&other).unwrap();
  fs::write(other.join(format!("Reviews {DOC_B}.csv")), "Code\nSecond\n").unwrap();
  let pages = discover(root, "", "w").unwrap();
  assert_eq!(pages.len(), 2);
  let folder = pages
    .iter()
    .find(|p| p.notion_name == "Standalone")
    .unwrap();
  assert_eq!(folder.children.len(), 1);
  assert!(folder.children[0].notion_file.is_csv());
}

#[test]
fn same_notion_id_document_and_database_are_distinct_projection_targets() {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  fs::write(
    root.join(format!("Reviews {DB}_all.csv")),
    format!("Link\nPage (Folder/Page%20{DOC_A}.md)\n"),
  )
  .unwrap();
  fs::write(
    root.join(format!("Reviews {DB}.csv")),
    format!("Link\nPage (../Folder/Page%20{DOC_A}_all.csv)\n"),
  )
  .unwrap();
  assert!(
    discover(root, "", "w")
      .unwrap_err()
      .to_string()
      .contains("Filtered CSV")
  );
}

#[test]
fn archive_without_any_notion_source_is_rejected() {
  let tmp = tempfile::tempdir().unwrap();
  fs::write(tmp.path().join("Unrelated.zip"), [0; 5]).unwrap();
  assert!(discover(tmp.path(), "", "w").is_err());
}

#[test]
fn retries_reuse_all_object_owners_only_within_the_same_workspace() {
  fn planned(root: &Path, workspace: &str) -> Vec<String> {
    let pages = discover(root, "", workspace).unwrap();
    let db = pages
      .iter()
      .find(|p| p.notion_id.as_deref() == Some(DB))
      .unwrap();
    let attachment_page = pages
      .iter()
      .find(|p| matches!(p.notion_file, NotionFile::Attachments { .. }))
      .unwrap();
    let folder = pages.iter().find(|p| p.notion_name == "Folder").unwrap();
    let NotionFile::CSV {
      file_path,
      row_documents,
      ..
    } = &db.notion_file
    else {
      panic!()
    };
    let mut ids = vec![
      imported_space_id(workspace),
      db.view_id.clone(),
      database_id(&db.view_id),
      attachment_page.view_id.clone(),
      folder.view_id.clone(),
      folder.children[0].view_id.clone(),
    ];
    ids.extend(db.csv_relation.row_ids(file_path).unwrap().iter().cloned());
    ids.extend(row_documents.iter().map(|d| d.page.view_id.clone()));
    assert_eq!(ids.iter().collect::<HashSet<_>>().len(), ids.len());
    ids
  }
  let first = fixture(true);
  let second = fixture(true);
  for dir in [&first, &second] {
    fs::create_dir(dir.path().join("Folder")).unwrap();
    fs::write(dir.path().join("Folder/Page.md"), "# A page").unwrap();
    fs::write(dir.path().join("Attachment.txt"), "a file").unwrap();
  }
  let first_ids = planned(first.path(), "workspace-a");
  assert_eq!(first_ids, planned(second.path(), "workspace-a"));
  let other = planned(first.path(), "workspace-b");
  assert!(first_ids.iter().all(|id| !other.contains(id)));
}

#[test]
fn equal_table_names_keep_distinct_row_documents_and_nested_pages() {
  const OTHER_DB: &str = "aaab444444444444444444444444cdef";
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  let raw = "Name\nReview\n";
  for (id, dir, row, nested) in [
    (DB, "Reviews", DOC_A, "First notes"),
    (OTHER_DB, "Reviews aaab-cdef", DOC_B, "Second notes"),
  ] {
    fs::create_dir(root.join(dir)).unwrap();
    fs::write(root.join(format!("Reviews {id}_all.csv")), raw).unwrap();
    fs::write(
      root.join(dir).join(format!("Review {row}.md")),
      "# Review\n",
    )
    .unwrap();
    fs::write(
      root.join(dir).join(format!("{nested}.md")),
      format!("# {nested}"),
    )
    .unwrap();
  }
  let pages = discover(root, "", "w").unwrap();
  assert_eq!(pages.len(), 2);
  for (id, row, note) in [
    (DB, DOC_A, "First notes"),
    (OTHER_DB, DOC_B, "Second notes"),
  ] {
    let db = pages
      .iter()
      .find(|db| db.notion_id.as_deref() == Some(id))
      .unwrap();
    let NotionFile::CSV { row_documents, .. } = &db.notion_file else {
      panic!()
    };
    assert_eq!(row_documents.len(), 1);
    assert_eq!(row_documents[0].page.notion_id.as_deref(), Some(row));
    assert_eq!(db.children.len(), 1);
    assert_eq!(db.children[0].notion_name, note);
  }
  let make_map = |row| {
    json!({"version":1,"tables":[{"notion_id":OTHER_DB,
    "csv_sha256":hex::encode(Sha256::digest(raw.as_bytes())), "row_pages":[row]}]})
  };
  for (row, ok) in [(DOC_A, false), (DOC_B, true)] {
    fs::write(
      root.join(SIDECAR),
      serde_json::to_vec(&make_map(row)).unwrap(),
    )
    .unwrap();
    assert_eq!(discover(root, "", "w").is_ok(), ok);
  }
}

#[tokio::test]
async fn verified_row_can_open_its_own_nested_database() {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  fs::create_dir_all(root.join("Outer/Nested")).unwrap();
  let outer_csv = b"Name\nNested\n";
  fs::write(root.join(format!("Outer {DB}_all.csv")), outer_csv).unwrap();
  let note = root.join("Outer").join(format!("Nested {DOC_A}.md"));
  fs::write(
    root.join("Outer").join(format!("Nested {DOC_A}_all.csv")),
    "Name\nOne\n",
  )
  .unwrap();
  fs::write(
    root.join("Outer/Nested").join(format!("One {DOC_B}.md")),
    "# One\n\nInner row content",
  )
  .unwrap();
  fs::write(root.join("Outer/Nested/Readme.md"), "# Readme\n\nReference").unwrap();
  add_map(root, json!([DOC_A]), hex::encode(Sha256::digest(outer_csv)));
  fs::write(
    &note,
    format!("# Nested\n\n[Wrong](../Outer%20{DB}_all.csv)"),
  )
  .unwrap();
  assert!(
    discover(root, "", "w")
      .unwrap_err()
      .to_string()
      .contains("exact source link")
  );
  fs::write(
    &note,
    format!("# Nested\n\n[Open database](Nested%20{DOC_A}_all.csv)"),
  )
  .unwrap();
  let pages = discover(root, "https://offline.invalid", "w").unwrap();
  assert_eq!(pages.len(), 1);
  let outer = &pages[0];
  let NotionFile::CSV {
    row_documents: outer_rows,
    ..
  } = &outer.notion_file
  else {
    panic!()
  };
  assert_eq!(outer_rows.len(), 1);
  assert_eq!(outer.children.len(), 1);
  let inner = &outer.children[0];
  let row = &outer_rows[0].page;
  assert_eq!(row.notion_id.as_deref(), Some(DOC_A));
  assert_eq!(inner.notion_id, row.notion_id);
  assert_ne!(row.view_id, inner.view_id);
  let (doc, _) = row.as_document().await.unwrap();
  let data = doc.get_document_data().unwrap();
  assert!(
    data
      .meta
      .text_map
      .unwrap()
      .values()
      .any(|text| text.contains(&inner.view_id))
  );
  let NotionFile::CSV {
    row_documents: inner_rows,
    ..
  } = &inner.notion_file
  else {
    panic!()
  };
  assert_eq!(inner_rows.len(), 1);
  assert_eq!(inner_rows[0].page.notion_id.as_deref(), Some(DOC_B));
  assert_eq!(inner.children.len(), 1);
  assert_eq!(inner.children[0].notion_name, "Readme");
}
