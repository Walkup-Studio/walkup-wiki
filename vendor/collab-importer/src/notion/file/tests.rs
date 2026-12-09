use super::export_links::Destination;
use super::{ExportLinks, ImportTarget};
use crate::util::FileId;
use std::collections::{HashMap, HashSet};
use std::fs;
use tempfile::tempdir;

#[tokio::test]
async fn markdown_keeps_scoped_files_rows_and_relative_pages() {
  let stage = tempdir().unwrap();
  let root = stage.path().canonicalize().unwrap();
  let sub = root.join("Sub");
  fs::create_dir(&sub).unwrap();
  let page = sub.join("Page.md");
  let sibling = root.join("Guide 123456781234123412341234567890ab.csv");
  let photo = sub.join("a #1.png");
  let pdf = root.join("Project file.pdf");
  let hidden = root.join("extra.bin");
  for file in [&photo, &pdf, &hidden] {
    fs::write(file, b"test attachment").unwrap();
  }
  fs::write(&sibling, b"title\nrow").unwrap();
  let note = sub.join("row.md");
  fs::write(&note, "row").unwrap();
  let metadata = HashMap::from([
    (sibling, ImportTarget::Page("wview".to_owned())),
    (
      note,
      ImportTarget::Row {
        view_id: "wview".into(),
        row_id: "wrow".into(),
      },
    ),
  ]);
  let mut links = ExportLinks::new(
    root.clone(),
    metadata,
    HashSet::from([photo.clone(), pdf.clone(), hidden.clone()]),
  )
  .unwrap();
  let body = "# Héllo\n\n![diagram](a%20%231.png)\n\n[Project file](../Project%20file.pdf)\n\nGo to [**the guide**](../Moved%20123456781234123412341234567890ab.md) or [its row](row.md). Read [the file](../Project%20file.pdf).\n\n[absent](lost.pdf)\n\n![remote](https://example.invalid/external.png)\n\n`[literal](unparsed)`";
  fs::write(&page, body).unwrap();
  assert!(matches!(
    links.resolve(&page, "../../Project%20file.pdf"),
    Destination::Missing
  ));
  assert!(matches!(
    links.resolve(&page, "..%2F..%2FProject%20file.pdf"),
    Destination::Missing
  ));
  assert!(matches!(
    links.resolve(&page, "file:///etc/passwd"),
    Destination::Blocked
  ));
  assert_eq!(
    links.scan_attachments(std::slice::from_ref(&page)).unwrap(),
    vec![hidden.clone()]
  );
  let (document, resource) = links
    .render_markdown(&page, body, "https://wiki.example", "workspace", "page")
    .await
    .unwrap();
  let route = "/app/workspace/wview?r=wrow";
  assert!(!document.to_json_value().to_string().contains(route));
  let encoded = document.encode_collab().unwrap().doc_state;
  assert!(
    encoded
      .windows(route.len())
      .any(|part| part == route.as_bytes())
  );
  let data = document.get_document_data().unwrap();
  let image = data.blocks.values().find(|b| b.ty == "image").unwrap();
  let file = data.blocks.values().find(|b| b.ty == "file").unwrap();
  let prefix = "https://wiki.example/api/file_storage/workspace/v1/blob/page/";
  assert_eq!(
    image.data["url"],
    format!(
      "{prefix}{}",
      FileId::from_bytes(b"test attachment", "png".into())
    )
  );
  assert_eq!(image.data["image_type"], 1);
  assert_eq!(image.data["alt"], "diagram");
  assert_eq!(
    file.data["url"],
    format!(
      "{prefix}{}",
      FileId::from_bytes(b"test attachment", "pdf".into())
    )
  );
  assert_eq!(file.data["name"], "Project file.pdf");
  assert_eq!(file.data["url_type"], 2);
  assert_eq!(data.blocks.values().filter(|b| b.ty == "image").count(), 1);
  let texts: Vec<_> = data.meta.text_map.unwrap().into_values().collect();
  let contents = texts.join(" ");
  for expected in [
    "https://wiki.example/app/workspace/wview",
    "?r=wrow",
    "not included in export",
    "https://example.invalid/external.png",
    prefix,
    "[literal](unparsed)",
  ] {
    assert!(contents.contains(expected), "missing {expected}");
  }
  assert!(contents.contains("\"bold\":true"));
  assert!(!contents.contains("lost.pdf"));
  assert_eq!(resource.object_id, "page");
  assert_eq!(resource.files.len(), 2);
  let (landing, resources) = links
    .render_landing(&[hidden], "https://wiki.example", "workspace", "landing")
    .await
    .unwrap();
  let landing = landing.get_document_data().unwrap();
  assert!(landing.blocks.values().any(|b| b.ty == "file"
    && b.data["name"] == "extra.bin"
    && b.data["url"].as_str().unwrap().contains("/landing/")));
  assert_eq!(resources.files.len(), 1);
}

#[tokio::test]
async fn csv_keeps_raw_values_stable_rows_and_native_attachments() {
  let stage = tempdir().unwrap();
  let root = stage.path().canonicalize().unwrap();
  let csv = root.join("Data.csv");
  let asset = root.join("Photo file.png");
  fs::write(&asset, b"data").unwrap();
  let mut links = ExportLinks::new(root, HashMap::new(), HashSet::from([asset.clone()])).unwrap();
  let source = "Name,Notes,Photos\n00123,50%25,Photo%20file.png\n0007,%FF,\n";
  fs::write(&csv, source).unwrap();
  assert_eq!(
    links
      .scan_attachments(std::slice::from_ref(&csv))
      .unwrap()
      .len(),
    0
  );
  let rows = vec![
    uuid::Uuid::new_v4().to_string(),
    uuid::Uuid::new_v4().to_string(),
  ];
  let (template, resources) = links
    .csv_template(
      &csv,
      source,
      &rows,
      "https://wiki.example",
      "workspace",
      "view",
    )
    .await
    .unwrap();
  assert_eq!(resources.files, vec![asset.to_str().unwrap()]);
  let (retry, retry_resources) = links
    .csv_template(
      &csv,
      source,
      &rows,
      "https://wiki.example",
      "workspace",
      "view",
    )
    .await
    .unwrap();
  assert_eq!(retry.database_id, template.database_id);
  assert_eq!(retry_resources.files, resources.files);
  assert_eq!(retry_resources.object_id, resources.object_id);
  assert_eq!(
    template
      .rows
      .iter()
      .map(|r| r.row_id.clone())
      .collect::<Vec<_>>(),
    rows
  );
  assert_eq!(
    template.rows[0].cells[&template.fields[0].field_id]["data"].to_string(),
    "00123"
  );
  assert_eq!(
    template.rows[0].cells[&template.fields[1].field_id]["data"].to_string(),
    "50%25"
  );
  assert_eq!(
    template.rows[1].cells[&template.fields[1].field_id]["data"].to_string(),
    "%FF"
  );
  assert_eq!(
    template.fields[2].field_type,
    collab_database::entity::FieldType::Media
  );
  let native = collab_database::fields::media_type_option::MediaCellData::try_from(
    template.rows[0].cells[&template.fields[2].field_id]["data"].clone(),
  )
  .unwrap();
  assert_eq!(native.files[0].name, "Photo file.png");
  assert!(
    native.files[0]
      .url
      .contains(&format!("/v1/blob/{}/", template.database_id))
  );
  assert!(
    links
      .csv_template(&csv, "a,b\n1,2,3\n", &rows, "h", "w", "v")
      .await
      .is_err()
  );
}

#[tokio::test]
async fn preview_indented_image_only_code_and_preserve_all_original_code() {
  let stage = tempdir().unwrap();
  let root = stage.path().canonicalize().unwrap();
  let file = root.join("Readme.md");
  let names = ["a.png", "b.png", "fenced.png", "mixed.png", "remote.png"];
  let paths: Vec<_> = names.iter().map(|name| root.join(name)).collect();
  for (name, path) in names.iter().zip(&paths) {
    fs::write(path, name.as_bytes()).unwrap();
  }
  let mut links = ExportLinks::new(root, HashMap::new(), paths.iter().cloned().collect()).unwrap();
  let md = "# Actual syntax\n\n    ![one](a.png)\n\n    ![two](b.png)\n\n---\n\n~~~\n![fenced](fenced.png)\n~~~\n\n---\n\n    ![mixed](mixed.png)\n    keep this code sample\n\n---\n\n    ![one](remote.png)\n    ![other](https://example.invalid/a.png)";
  fs::write(&file, md).unwrap();
  let unlinked = links.scan_attachments(std::slice::from_ref(&file)).unwrap();
  assert_eq!(unlinked, paths[2..]);
  let (doc, resources) = links
    .render_markdown(&file, md, "https://wiki.example", "workspace", "document")
    .await
    .unwrap();
  let data = doc.get_document_data().unwrap();
  assert_eq!(resources.files.len(), 2);
  assert_eq!(data.blocks.values().filter(|b| b.ty == "image").count(), 2);
  let texts = data
    .meta
    .text_map
    .unwrap()
    .into_values()
    .collect::<Vec<_>>()
    .join(" ");
  for literal in [
    "![one](a.png)",
    "![two](b.png)",
    "![fenced](fenced.png)",
    "keep this code sample",
    "![other](https://example.invalid/a.png)",
  ] {
    assert!(texts.contains(literal));
  }
}

#[tokio::test]
async fn source_paths_with_shared_bytes_still_have_individual_receipts() {
  let stage = tempdir().unwrap();
  let root = stage.path().canonicalize().unwrap();
  let first = root.join("a.pdf");
  let second = root.join("b.pdf");
  let special = root.join("manual.ext#version");
  for file in [&first, &second, &special] {
    fs::write(file, b"same").unwrap();
  }
  let links = ExportLinks::new(
    root.clone(),
    HashMap::new(),
    HashSet::from([first, second, special]),
  )
  .unwrap();
  let md = "[alpha](a.pdf)\n\n[beta](b.pdf)\n\n[encoded](manual.ext%23version)";
  let (doc, resources) = links
    .render_markdown(
      &root.join("import.md"),
      md,
      "https://wiki.example",
      "workspace",
      "page",
    )
    .await
    .unwrap();
  assert_eq!(resources.files.len(), 3);
  let blocks: Vec<_> = doc
    .get_document_data()
    .unwrap()
    .blocks
    .into_values()
    .filter(|b| b.ty == "file")
    .collect();
  assert_eq!(blocks.len(), 3);
  let urls: HashSet<_> = blocks
    .iter()
    .map(|b| b.data["url"].as_str().unwrap())
    .collect();
  assert_eq!(urls.len(), 2);
  assert!(urls.iter().any(|url| url.ends_with(".ext%23version")));
}

#[test]
fn exact_source_path_wins_when_external_notion_ids_collide() {
  let stage = tempdir().unwrap();
  let root = stage.path().canonicalize().unwrap();
  let id = "d12881f44e094da181b7ac141beb93de";
  let md = format!("Guide {id}.md");
  let db = format!("Guide {id}.csv");
  let links = ExportLinks::new(
    root.clone(),
    HashMap::from([
      (root.join(&md), ImportTarget::Page("document".into())),
      (root.join(&db), ImportTarget::Page("table".into())),
    ]),
    HashSet::new(),
  )
  .unwrap();
  let source = root.join("Index.md");
  assert!(
    matches!(links.resolve(&source,&md),Destination::Page(ImportTarget::Page(id)) if id=="document")
  );
  assert!(
    matches!(links.resolve(&source,&db),Destination::Page(ImportTarget::Page(id)) if id=="table")
  );
  assert!(matches!(
    links.resolve(&source, &format!("stale {id}.md")),
    Destination::Missing
  ));
}

#[tokio::test]
async fn native_types_require_a_lossless_whole_column() {
  use collab_database::entity::FieldType::*;
  use collab_database::fields::TypeOptionCellReader;
  use collab_database::fields::select_type_option::SelectTypeOption;

  let stage = tempdir().unwrap();
  let root = stage.path().canonicalize().unwrap();
  let source = root.join("Projects.csv");
  let links = ExportLinks::new(root, HashMap::new(), HashSet::new()).unwrap();
  let body = "Name,Enabled,Amount,Site,Status,Tags,ID,Date,Optional,Notes\nOne,Yes,1.25,https://wiki.example/a%20b,Active,\"Red, Blue\",001,2026-04-01,Yes,x\nTwo,No,3,https://wiki.example/b,Done,Red,002,2026-04-02,,1\nThree,TRUE,-4,,Active,Blue,003,2026-04-03,No,x\n";
  let rows: Vec<_> = (0..3).map(|_| uuid::Uuid::new_v4().to_string()).collect();
  let (db, _) = links
    .csv_template(
      &source,
      body,
      &rows,
      "https://wiki.example",
      "workspace",
      "view",
    )
    .await
    .unwrap();
  assert_eq!(
    db.fields.iter().map(|f| f.field_type).collect::<Vec<_>>(),
    vec![
      RichText,
      Checkbox,
      Number,
      URL,
      SingleSelect,
      MultiSelect,
      RichText,
      RichText,
      RichText,
      RichText
    ]
  );
  let mut csv = csv::Reader::from_reader(body.as_bytes());
  for (source, row) in csv.records().zip(&db.rows) {
    for (raw, field) in source.unwrap().iter().zip(&db.fields) {
      let data = row.cells[&field.field_id]["data"].to_string();
      let text = match field.field_type {
        SingleSelect | MultiSelect => {
          SelectTypeOption::from(field.type_options[&field.field_type].clone())
            .convert_raw_cell_data(&data)
        },
        _ => data,
      };
      assert_eq!(text, raw);
    }
  }
}

#[tokio::test]
async fn previews_stay_inside_their_nested_list_and_url_labels_keep_the_authored_target() {
  let stage = tempdir().unwrap();
  let root = stage.path().canonicalize().unwrap();
  let file = root.join("Index.md");
  let image = root.join("original.png");
  fs::write(&image, b"synthetic image").unwrap();
  let mut links = ExportLinks::new(root, HashMap::new(), HashSet::from([image])).unwrap();
  let md = "- Alpha\n\n      ![one](original.png)\n\n  - Beta\n\n        ![two](original.png)\n\n    Continued\n\nA [https://example.net/shown](https://example.org/target?a=1&b=2), plus https://example.test/direct.\n\n[https://example.org/a_b?one=1&two=2#here](https://example.org/a_b?one=1&two=2#here)";
  fs::write(&file, md).unwrap();
  assert!(
    links
      .scan_attachments(std::slice::from_ref(&file))
      .unwrap()
      .is_empty()
  );
  let (doc, resources) = links
    .render_markdown(&file, md, "https://wiki.example", "w", "doc")
    .await
    .unwrap();
  assert_eq!(resources.files.len(), 1);
  let data = doc.get_document_data().unwrap();
  let previews: Vec<_> = data.blocks.values().filter(|b| b.ty == "image").collect();
  let alt_texts: HashSet<_> = previews.iter().map(|b| b.data["alt"].as_str()).collect();
  assert_eq!(alt_texts, HashSet::from([Some("one"), Some("two")]));
  assert_eq!(previews.len(), 2);
  for block in previews {
    let parent = &data.blocks[&block.parent];
    let children = &data.meta.children_map[&parent.children];
    let i = children.iter().position(|id| id == &block.id).unwrap();
    assert!(
      i > 0 && data.blocks[&children[i - 1]].ty == "code",
      "Preview should follow the original code at the same depth"
    );
  }
  let values: Vec<serde_json::Value> = data
    .meta
    .text_map
    .unwrap()
    .into_values()
    .flat_map(|s| serde_json::from_str::<Vec<serde_json::Value>>(&s).unwrap())
    .collect();
  assert!(
    values
      .iter()
      .any(|v| v["insert"] == "https://example.net/shown"
        && v["attributes"]["href"] == "https://example.org/target?a=1&b=2")
  );
  assert!(
    values
      .iter()
      .any(|v| v["attributes"]["href"] == "https://example.test/direct")
  );
  let punctuated = "https://example.org/a_b?one=1&two=2#here";
  assert!(
    values
      .iter()
      .any(|v| v["insert"] == punctuated && v["attributes"]["href"] == punctuated)
  );
  assert!(values.iter().any(|v| v["insert"] == "Continued"));
}

#[test]
fn files_only_in_mixed_text_cells_get_a_native_download_on_the_attachment_page() {
  let stage = tempdir().unwrap();
  let root = stage.path().canonicalize().unwrap();
  let csv = root.join("Records.csv");
  let md = root.join("Index.md");
  let loose = root.join("mixed.txt");
  let linked = root.join("linked.pdf");
  let native = root.join("media.png");
  for file in [&loose, &linked, &native] {
    fs::write(file, b"test").unwrap();
  }
  fs::write(
    &csv,
    "Title,Notes,Media\nA,mixed.txt,media.png\nB,plain,\nC,linked.pdf,\n",
  )
  .unwrap();
  fs::write(&md, "[Other copy](linked.pdf)").unwrap();
  let mut links = ExportLinks::new(
    root,
    HashMap::new(),
    HashSet::from([loose.clone(), linked, native]),
  )
  .unwrap();
  assert_eq!(links.scan_attachments(&[csv, md]).unwrap(), vec![loose]);
}

#[tokio::test]
async fn callout_image_is_a_passive_external_link_with_its_neighboring_prose() {
  let stage = tempdir().unwrap();
  let root = stage.path().canonicalize().unwrap();
  let file = root.join("Index.md");
  let links = ExportLinks::new(root, HashMap::new(), HashSet::new()).unwrap();
  let md = "<aside>\n<img alt='Diagram' width=\"32\" src=\"https://example.org/img.png?one=1&amp;two=2\" /> Important words after the icon.\n\nA final paragraph.\n\n</aside>";
  let (doc, resources) = links
    .render_markdown(&file, md, "https://wiki.example", "w", "doc")
    .await
    .unwrap();
  assert!(resources.files.is_empty());
  let data = doc.get_document_data().unwrap();
  assert!(!data.blocks.values().any(|b| b.ty == "image"));
  let values: Vec<serde_json::Value> = data
    .meta
    .text_map
    .unwrap()
    .into_values()
    .flat_map(|s| serde_json::from_str::<Vec<serde_json::Value>>(&s).unwrap())
    .collect();
  assert!(values.iter().any(|v| v["insert"] == "Diagram"
    && v["attributes"]["href"] == "https://example.org/img.png?one=1&two=2"));
  for expected in ["Important words after the icon.", "A final paragraph."] {
    assert!(
      values
        .iter()
        .any(|v| v["insert"].as_str().is_some_and(|s| s.contains(expected)))
    );
  }
}

#[tokio::test]
async fn manifest_imports_report_missing_local_links_before_any_publication() {
  let stage = tempdir().unwrap();
  let root = stage.path().canonicalize().unwrap();
  let page = root.join("Home.md");
  let table = root.join("Table.csv");
  let present = root.join("attached.pdf");
  fs::write(&present, b"pdf").unwrap();
  let mut links = ExportLinks::new(root, HashMap::new(), HashSet::from([present]))
    .unwrap()
    .require_local_targets(true);
  for text in [
    "[gone](Missing.md)",
    "[table](Missing.csv)",
    "![photo](media/missing.png)",
    "[file](missing.pdf)",
  ] {
    fs::write(&page, text).unwrap();
    assert!(links.scan_attachments(std::slice::from_ref(&page)).is_err());
    assert!(
      links
        .render_markdown(&page, text, "https://wiki.example", "w", "doc")
        .await
        .is_err()
    );
  }
  for text in [
    "Name,Files\nA,\"attached.pdf, lost.pdf\"\n",
    "Name,Link\nA,Project (Missing.md)\n",
    "Name,File\nA,Files/missing.bin\n",
    "Name,Caption\nA,[guide](missing.pdf)\n",
    "Name,Custom\nA,attached.pdf\nB,missing.pdf\n",
  ] {
    fs::write(&table, text).unwrap();
    assert!(
      links
        .scan_attachments(std::slice::from_ref(&table))
        .is_err()
    );
  }
  fs::write(
    &table,
    "Name,Notes\nproject.csv,A title with an ordinary filename\n",
  )
  .unwrap();
  assert!(links.scan_attachments(std::slice::from_ref(&table)).is_ok());
  let literal_csv =
    "Name,Notes\nItem (word/word),example.test/user.bright\nTitle (2/3),example.test/user.c\n";
  fs::write(&table, literal_csv).unwrap();
  assert!(links.scan_attachments(std::slice::from_ref(&table)).is_ok());
  let (template, _) = links
    .csv_template(
      &table,
      literal_csv,
      &["1".into(), "2".into()],
      "h",
      "w",
      "v",
    )
    .await
    .unwrap();
  for (source, row) in csv::Reader::from_reader(literal_csv.as_bytes())
    .records()
    .zip(&template.rows)
  {
    for (expected, field) in source.unwrap().iter().zip(&template.fields) {
      assert_eq!(row.cells[&field.field_id]["data"].to_string(), expected);
    }
  }
  let placeholder = "Keep [**unfinished**]() and []() here.";
  fs::write(&page, placeholder).unwrap();
  assert!(links.scan_attachments(std::slice::from_ref(&page)).is_ok());
  let (empty, _) = links
    .render_markdown(&page, placeholder, "h", "w", "v")
    .await
    .unwrap();
  let text = empty
    .get_document_data()
    .unwrap()
    .meta
    .text_map
    .unwrap()
    .into_values()
    .collect::<String>();
  assert!(text.contains("unfinished"));
  for unexpected in ["href", "not included", "Attachment"] {
    assert!(!text.contains(unexpected));
  }
  let passive = "[Unsafe](javascript:blocked)";
  fs::write(&page, passive).unwrap();
  assert!(links.scan_attachments(std::slice::from_ref(&page)).is_ok());
  let (safe, _) = links
    .render_markdown(&page, passive, "https://wiki.example", "w", "doc")
    .await
    .unwrap();
  let data = safe.get_document_data().unwrap();
  assert!(
    !data
      .meta
      .text_map
      .unwrap()
      .into_values()
      .any(|delta| delta.contains("javascript:"))
  );
}

#[tokio::test]
async fn literal_currency_and_explicit_notion_math_remain_distinct() {
  let stage = tempdir().unwrap();
  let root = stage.path().canonicalize().unwrap();
  let page = root.join("Prices.md");
  let links = ExportLinks::new(root, HashMap::new(), HashSet::new()).unwrap();
  let md = "From $5 per unit to $12 per box. An equation $$x+y$$ follows.\n\n$$\na=b\n$$";
  let (doc, _) = links
    .render_markdown(&page, md, "https://wiki.example", "w", "doc")
    .await
    .unwrap();
  let data = doc.get_document_data().unwrap();
  let values: Vec<serde_json::Value> = data
    .meta
    .text_map
    .unwrap()
    .into_values()
    .flat_map(|s| serde_json::from_str::<Vec<serde_json::Value>>(&s).unwrap())
    .collect();
  assert!(values.iter().any(|v| {
    v["insert"]
      .as_str()
      .is_some_and(|s| s.contains("$5 per unit to $12 per box."))
  }));
  assert!(values.iter().any(|v| v["attributes"]["formula"] == "x+y"));
  assert!(
    data
      .blocks
      .values()
      .any(|b| b.data.values().any(|v| v == "a=b"))
  );
}

#[tokio::test]
async fn authored_file_label_remains_next_to_its_original_download_filename() {
  let stage = tempdir().unwrap();
  let root = stage.path().canonicalize().unwrap();
  let page = root.join("Guide.md");
  let file = root.join("drawing.pdf");
  fs::write(&file, b"PDF fixture").unwrap();
  let links = ExportLinks::new(root, HashMap::new(), HashSet::from([file])).unwrap();
  for body in [
    "[Original **design** drawing](drawing.pdf)",
    "> [Original **design** drawing](drawing.pdf)",
    "- Parent\n\n  [Original **design** drawing](drawing.pdf)",
  ] {
    let (doc, resource) = links
      .render_markdown(&page, body, "https://wiki.example", "w", "d")
      .await
      .unwrap();
    let data = doc.get_document_data().unwrap();
    let native = data.blocks.values().find(|b| b.ty == "file").unwrap();
    assert_eq!(native.data["name"], "drawing.pdf");
    assert!(native.data["url"].as_str().unwrap().contains("/v1/blob/d/"));
    assert_eq!(resource.files.len(), 1);
    let siblings = &data.meta.children_map[&data.blocks[&native.parent].children];
    let pos = siblings.iter().position(|id| id == &native.id).unwrap();
    // A quote holds its first paragraph in the quote block's own text.
    let label = pos
      .checked_sub(1)
      .map_or(&data.blocks[&native.parent], |previous| {
        &data.blocks[&siblings[previous]]
      });
    let delta: Vec<serde_json::Value> = serde_json::from_str(
      &data.meta.text_map.as_ref().unwrap()[label.external_id.as_ref().unwrap()],
    )
    .unwrap();
    assert_eq!(
      delta
        .iter()
        .filter_map(|op| op["insert"].as_str())
        .collect::<String>(),
      "Original design drawing"
    );
    assert!(
      delta
        .iter()
        .any(|op| op["insert"] == "design" && op["attributes"]["bold"] == true)
    );
  }
}

#[test]
fn csv_media_root_fallback_uses_exact_members_and_prefers_source_relative_assets() {
  let temp = tempdir().unwrap();
  let root = temp.path().canonicalize().unwrap();
  let directory = root.join("My table");
  fs::create_dir_all(directory.join("My table")).unwrap();
  let direct = directory.join("My table").join("photo.png");
  let fallback = directory.join("photo.png");
  let only_root = directory.join("cover.png");
  for file in [&direct, &fallback, &only_root] {
    fs::write(file, b"fixture").unwrap();
  }
  let links = ExportLinks::new(
    root.clone(),
    HashMap::new(),
    HashSet::from([direct.clone(), fallback, only_root.clone()]),
  )
  .unwrap()
  .require_local_targets(true);
  let source = directory.join("Rows.csv");
  assert_eq!(
    links.csv_assets(&source, "My%20table/photo.png, My%20table/cover.png"),
    Some(vec![&direct, &only_root])
  );
  assert!(
    links
      .csv_assets(&source, "../../My%20table/cover.png")
      .is_none()
  );
  assert!(links.csv_assets(&source, "/My%20table/cover.png").is_none());
  assert!(links.csv_assets(&source, "unrelated/cover.png").is_none());
}

#[test]
fn missing_attachment_report_uses_distinct_archive_paths_and_excludes_nonfiles() {
  let dir = tempdir().unwrap();
  let root = dir.path().canonicalize().unwrap();
  let page = root.join("Home.md");
  let nested = root.join("Notes");
  fs::create_dir(&nested).unwrap();
  let other = nested.join("Page.md");
  let csv = root.join("Table.csv");
  fs::write(&page, "![a](Notes/lost%20photo.png) [same](Notes/./lost%20photo.png#x) [page](Absent.md) [site](https://example.invalid/file.pdf) [unsafe](../private.pdf)").unwrap();
  fs::write(&other, "![duplicate](lost%20photo.png) [other](lost.pdf)").unwrap();
  fs::write(&csv, "Name,Files\nA,Notes/lost.pdf\nB,other.pdf\n").unwrap();
  let mut links = ExportLinks::new(root, HashMap::new(), HashSet::new()).unwrap();
  assert!(
    links
      .scan_attachments(&[page, other, csv])
      .unwrap()
      .is_empty()
  );
  assert_eq!(
    links.missing_attachments,
    ["Notes/lost photo.png", "Notes/lost.pdf", "other.pdf"]
  );
}

#[test]
fn csv_missing_attachment_report_matches_file_list_syntax() {
  let dir = tempdir().unwrap();
  let root = dir.path().canonicalize().unwrap();
  let csv = root.join("Table.csv");
  let present = root.join("present.pdf");
  let comma = root.join("draft,final.pdf");
  for file in [&present, &comma] {
    fs::write(file, b"fixture").unwrap();
  }
  fs::write(
    &csv,
    concat!(
      "Name,Files,Notes\n",
      "A,\"present.pdf,missing.pdf\",\"revised,final.pdf\"\n",
      "B,\"gone-a.pdf,gone-b.pdf\",unrelated/LICENSE\n",
      "C,\"draft,final.pdf\",example.test/user.name\n",
      "D,assets/LICENSE,release draft\n",
      "E,\"draft%2Cfinal.pdf, absent.pdf\",\n",
    ),
  )
  .unwrap();
  let mut links = ExportLinks::new(root, HashMap::new(), HashSet::from([present, comma])).unwrap();
  links.scan_attachments(&[csv]).unwrap();
  assert_eq!(
    links.missing_attachments,
    [
      "absent.pdf",
      "assets/LICENSE",
      "gone-a.pdf",
      "gone-b.pdf",
      "missing.pdf"
    ]
  );
}
