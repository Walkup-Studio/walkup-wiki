use collab_document::importer::md_importer::MDImporter;
use serde_json::json;

#[test]
fn nested_heading_paragraphs_and_quoted_link_stay_in_source_order() {
  let markdown = "- ## Heading first\n\n  First paragraph.  \n  Next line.\n\n  Second paragraph.\n\n  > ### Quoted heading\n  >\n  > [More](https://example.org/more)\n";
  let data = MDImporter::new(None)
    .import("document", markdown.into())
    .unwrap();
  let children = |parent: &str| {
    data.meta.children_map[parent]
      .iter()
      .map(|id| &data.blocks[id])
      .collect::<Vec<_>>()
  };
  let list = children(&data.page_id);
  let blocks = children(&list[0].id);
  let delta = |id: &str| {
    serde_json::from_str::<serde_json::Value>(&data.meta.text_map.as_ref().unwrap()[id]).unwrap()
  };
  assert_eq!(
    blocks.iter().map(|b| b.ty.as_str()).collect::<Vec<_>>(),
    ["heading", "paragraph", "paragraph", "quote"]
  );
  let text = |id: &str| {
    delta(id)
      .as_array()
      .unwrap()
      .iter()
      .filter_map(|op| op["insert"].as_str())
      .collect::<String>()
  };
  assert_eq!(text(&blocks[0].id), "Heading first");
  assert_eq!(text(&blocks[1].id), "First paragraph.\nNext line.");
  assert_eq!(text(&blocks[2].id), "Second paragraph.");
  let quote = children(&blocks[3].id);
  assert_eq!(text(&quote[0].id), "Quoted heading");
  assert_eq!(
    delta(&quote[1].id),
    json!([{"attributes":{"href":"https://example.org/more"},"insert":"More"}])
  );
}
