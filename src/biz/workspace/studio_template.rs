use app_error::AppError;
use collab_database::database::gen_row_id;
use collab_database::entity::FieldType;
use collab_database::fields::select_type_option::{
  SelectOption, SelectOptionIds, SingleSelectTypeOption,
};
use collab_database::fields::Field;
use collab_database::rows::{new_cell_builder, CreateRowParams};
use collab_database::template::entity::CELL_DATA;
use serde::Deserialize;
use serde_json::{json, Value};
use shared_entity::dto::workspace_dto::ViewLayout;
use std::sync::LazyLock;
use uuid::Uuid;

static CATALOG: LazyLock<Vec<StudioTemplate>> = LazyLock::new(|| {
  serde_json::from_str(include_str!("../../../deploy/wiki/studio-templates.json"))
    .expect("invalid bundled studio template catalog")
});

#[derive(Deserialize)]
pub(super) struct StudioTemplate {
  id: String,
  pub(super) title: String,
  #[serde(flatten)]
  pub(super) body: StarterBody,
}

#[derive(Deserialize)]
#[serde(tag = "layout", rename_all = "lowercase")]
pub(super) enum StarterBody {
  Document {
    blocks: Vec<StarterBlock>,
  },
  Grid {
    fields: Vec<StarterField>,
    rows: Vec<Vec<String>>,
  },
}

#[derive(Deserialize)]
pub(super) struct StarterBlock {
  #[serde(rename = "type")]
  kind: BlockKind,
  text: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum BlockKind {
  Heading,
  Paragraph,
  Bullet,
  Todo,
}

#[derive(Deserialize)]
pub(super) struct StarterField {
  name: String,
  #[serde(rename = "type")]
  kind: ColumnKind,
  #[serde(default)]
  options: Vec<String>,
}

#[derive(Deserialize, Clone, Copy)]
#[serde(rename_all = "lowercase")]
enum ColumnKind {
  Text,
  Select,
  Number,
}

pub(super) fn selected(
  page_data: Option<&Value>,
  layout: &ViewLayout,
) -> Result<Option<&'static StudioTemplate>, AppError> {
  let Some(id) = page_data.and_then(|data| data.get("walkup_template")) else {
    return Ok(None);
  };
  let template = CATALOG
    .iter()
    .find(|template| Some(template.id.as_str()) == id.as_str())
    .ok_or_else(|| AppError::InvalidPageData("Unknown studio template".into()))?;
  if !matches!(
    (&template.body, layout),
    (StarterBody::Document { .. }, ViewLayout::Document)
      | (StarterBody::Grid { .. }, ViewLayout::Grid)
  ) {
    return Err(AppError::InvalidPageData(
      "Studio template layout does not match the requested page".into(),
    ));
  }
  Ok(Some(template))
}

pub(super) fn document(blocks: &[StarterBlock]) -> Value {
  let children: Vec<_> = blocks
    .iter()
    .map(|block| {
      let (kind, mut data) = match block.kind {
        BlockKind::Heading => ("heading", json!({"level": 2})),
        BlockKind::Paragraph => ("paragraph", json!({})),
        BlockKind::Bullet => ("bulleted_list", json!({})),
        BlockKind::Todo => ("todo_list", json!({"checked": false})),
      };
      data["delta"] = json!([{ "insert": block.text }]);
      json!({ "type": kind, "data": data })
    })
    .collect();
  json!({ "type": "page", "children": children })
}

pub(super) fn grid(
  columns: &[StarterField],
  records: &[Vec<String>],
  database_id: &Uuid,
) -> Result<(Vec<Field>, Vec<CreateRowParams>), AppError> {
  let fields: Vec<_> = columns
    .iter()
    .enumerate()
    .map(|(index, column)| {
      let field_type = match column.kind {
        ColumnKind::Text => FieldType::RichText,
        ColumnKind::Number => FieldType::Number,
        ColumnKind::Select => FieldType::SingleSelect,
      };
      let mut field = Field::from_field_type(&column.name, field_type, index == 0);
      if let ColumnKind::Select = column.kind {
        let mut options = SingleSelectTypeOption::default();
        options.options = column
          .options
          .iter()
          .map(|name| SelectOption::new(name))
          .collect();
        field
          .type_options
          .insert(field_type.to_string(), options.into());
      }
      field
    })
    .collect();

  let mut rows = Vec::with_capacity(records.len());
  for record in records {
    if record.len() != fields.len() {
      return Err(AppError::InvalidPageData(
        "Invalid studio template row width".into(),
      ));
    }
    let mut row = CreateRowParams::new(gen_row_id(), database_id.to_string());
    for (field, value) in fields.iter().zip(record) {
      let cell = if field.field_type == i64::from(FieldType::SingleSelect) {
        let options = field
          .get_type_option::<SingleSelectTypeOption>(FieldType::SingleSelect)
          .ok_or_else(|| AppError::InvalidPageData("Missing studio select options".into()))?;
        let option = options
          .options
          .iter()
          .find(|option| option.name == *value)
          .ok_or_else(|| {
            AppError::InvalidPageData(format!("Unknown studio select option in {}", field.name))
          })?;
        SelectOptionIds::from(vec![option.id.clone()]).to_cell(FieldType::SingleSelect)
      } else {
        let mut cell = new_cell_builder(field.field_type);
        cell.insert(CELL_DATA.into(), value.clone().into());
        cell
      };
      row.cells.insert(field.id.clone(), cell);
    }
    rows.push(row);
  }
  Ok((fields, rows))
}
