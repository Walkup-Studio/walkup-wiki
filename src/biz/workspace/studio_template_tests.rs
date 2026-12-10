use super::*;
use collab::util::AnyMapExt;
use collab_database::fields::TypeOptionCellReader;
use collab_database::rows::DatabaseRow;
use serde_json::Value;

fn reopen(id: Uuid, encoded: EncodedCollab) -> Collab {
  let options =
    CollabOptions::new(id.to_string(), default_client_id()).with_data_source(encoded.into());
  Collab::new_with_options(CollabOrigin::Empty, options).unwrap()
}

#[tokio::test]
async fn studio_templates_round_trip_all_native_seeds() {
  let catalog: Vec<Value> =
    serde_json::from_str(include_str!("../../../deploy/wiki/studio-templates.json")).unwrap();
  assert_eq!(catalog.len(), 30);
  let mut ids = HashSet::new();
  let mut slugs = HashSet::new();
  for source in &catalog {
    let slug = source["id"].as_str().unwrap();
    assert!(slugs.insert(slug));
    let layout = if source["layout"] == "document" {
      ViewLayout::Document
    } else {
      ViewLayout::Grid
    };
    let request = json!({ "walkup_template": slug });
    let template = studio_template::selected(Some(&request), &layout)
      .unwrap()
      .unwrap();
    for _ in 0..2 {
      let view_id = Uuid::new_v4();
      match &template.body {
        StarterBody::Document { blocks } => {
          let params = prepare_document_collab_param_with_initial_data(
            default_client_id(),
            studio_template::document(blocks),
            view_id,
          )
          .await
          .unwrap();
          let encoded = EncodedCollab::decode_from_bytes(&params.encoded_collab_v1).unwrap();
          let doc = Document::open(reopen(view_id, encoded))
            .unwrap()
            .get_document_data()
            .unwrap();
          assert!(ids.insert(doc.page_id.clone()));
          let root = &doc.blocks[&doc.page_id];
          let children = &doc.meta.children_map[&root.children];
          let expected = source["blocks"].as_array().unwrap();
          assert_eq!(children.len(), expected.len(), "{slug}");
          for (id, expected) in children.iter().zip(expected) {
            assert!(ids.insert(id.clone()));
            let block = &doc.blocks[id];
            let kind = match expected["type"].as_str().unwrap() {
              "bullet" => "bulleted_list",
              "todo" => "todo_list",
              other => other,
            };
            assert_eq!(block.ty, kind);
            let text_id = block.external_id.as_ref().unwrap();
            let delta: Value =
              serde_json::from_str(&doc.meta.text_map.as_ref().unwrap()[text_id]).unwrap();
            assert_eq!(delta[0]["insert"], expected["text"], "{slug}");
          }
        },
        StarterBody::Grid { fields, rows } => {
          let db_id = Uuid::new_v4();
          let (fields, rows) = studio_template::grid(fields, rows, &db_id).unwrap();
          let encoded = prepare_new_encoded_database(
            &view_id,
            &db_id,
            &template.title,
            fields,
            rows,
            DatabaseLayout::Grid,
            None,
            vec![],
          )
          .await
          .unwrap();
          let db = reopen(db_id, encoded.encoded_database_collab.encoded_collab);
          let body = DatabaseBody::from_collab(
            &db,
            Arc::new(NoPersistenceDatabaseCollabService::new(default_client_id())),
            None,
          )
          .unwrap();
          let fields = body.get_fields_in_view(&db.transact(), &view_id.to_string(), None);
          let expected_fields = source["fields"].as_array().unwrap();
          assert_eq!(fields.len(), expected_fields.len());
          for (i, (field, expected)) in fields.iter().zip(expected_fields).enumerate() {
            assert!(ids.insert(field.id.clone()));
            assert_eq!(field.name, expected["name"].as_str().unwrap());
            assert_eq!(field.is_primary, i == 0);
            let ty = match expected["type"].as_str().unwrap() {
              "select" => FieldType::SingleSelect,
              "number" => FieldType::Number,
              _ => FieldType::RichText,
            };
            assert_eq!(field.field_type, i64::from(ty));
          }
          let expected_rows = source["rows"].as_array().unwrap();
          let orders = body
            .views
            .get_row_orders(&db.transact(), &view_id.to_string());
          assert_eq!(orders.len(), expected_rows.len());
          assert_eq!(encoded.encoded_row_collabs.len(), expected_rows.len());
          let encoded_rows: HashMap<_, _> = encoded
            .encoded_row_collabs
            .into_iter()
            .map(|row| (row.object_id.to_string(), row))
            .collect();
          for (order, expected) in orders.iter().zip(expected_rows) {
            assert!(ids.insert(order.id.to_string()));
            let encoded = &encoded_rows[&order.id.to_string()];
            let row = DatabaseRow::open(
              order.id.clone(),
              reopen(encoded.object_id, encoded.encoded_collab.clone()),
              None,
            )
            .unwrap()
            .get_row()
            .unwrap();
            for (field, expected_value) in fields.iter().zip(expected.as_array().unwrap()) {
              let cell = &row.cells[&field.id];
              let value = if field.field_type == i64::from(FieldType::SingleSelect) {
                field
                  .get_type_option::<SingleSelectTypeOption>(FieldType::SingleSelect)
                  .unwrap()
                  .json_cell(cell)
              } else {
                json!(cell.get_as::<String>(CELL_DATA).unwrap())
              };
              assert_eq!(&value, expected_value, "{slug}: {}", field.name);
            }
          }
        },
      }
    }
  }
}

#[test]
fn studio_template_selection_preserves_existing_creates_and_checks_layout() {
  assert!(studio_template::selected(None, &ViewLayout::Grid)
    .unwrap()
    .is_none());
  assert!(
    studio_template::selected(Some(&json!({"type": "page"})), &ViewLayout::Document)
      .unwrap()
      .is_none()
  );
  for request in [
    json!({"walkup_template": 3}),
    json!({"walkup_template": "missing"}),
    json!({"walkup_template":"project-kickoff-brief"}),
  ] {
    assert!(studio_template::selected(Some(&request), &ViewLayout::Grid).is_err());
  }
}
