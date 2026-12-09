//! Restore archived Notion attribution in ordinary Wiki text cells. No user
//! account or access-control operations are part of this import.
use anyhow::{Context, Result, ensure};
use collab_database::entity::FieldType;
use collab_database::rows::new_cell_builder;
use collab_database::template::entity::{CELL_DATA, DatabaseTemplate, FieldTemplate};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

#[derive(Debug, Default, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct People {
  columns: Vec<Column>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Column {
  index: usize,
  name: String,
  append: bool,
  source_name: String,
  source_type: String,
  cells: Vec<PeopleCell>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PeopleCell {
  row: usize,
  page_id: String,
  users: Vec<ArchivedUser>,
  #[serde(skip_serializing_if = "Option::is_none")]
  witness: Option<Witness>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ArchivedUser {
  label: String,
  #[serde(skip_serializing_if = "Option::is_none")]
  notion_user_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Witness {
  source_user_ids: Vec<String>,
  receipt_sha256: Vec<String>,
}

fn canonical_id(value: &str) -> bool {
  value.len() == 32
    && value
      .bytes()
      .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

impl PeopleCell {
  fn validate(&self) -> Result<()> {
    ensure!(canonical_id(&self.page_id), "Invalid Notion people row ID");
    ensure!(!self.users.is_empty(), "Missing Notion user chips");
    let mut ids = HashSet::new();
    for user in &self.users {
      ensure!(!user.label.trim().is_empty(), "Empty Notion user label");
      if let Some(id) = &user.notion_user_id {
        ensure!(
          canonical_id(id) && ids.insert(id),
          "Invalid or repeated Notion user ID"
        );
      }
    }
    if let Some(witness) = &self.witness {
      let witnessed: HashSet<_> = witness.source_user_ids.iter().collect();
      ensure!(
        witnessed.len() == self.users.len()
          && witnessed.len() == witness.source_user_ids.len()
          && witnessed.iter().all(|id| canonical_id(id))
          && ids.is_subset(&witnessed),
        "Invalid source people witness"
      );
      ensure!(
        !witness.receipt_sha256.is_empty()
          && witness
            .receipt_sha256
            .iter()
            .all(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())),
        "Missing or invalid people witness digest"
      );
    }
    Ok(())
  }
}

impl People {
  pub(super) fn indices(&self) -> impl Iterator<Item = usize> + '_ {
    self.columns.iter().map(|c| c.index)
  }

  pub(super) fn validate_row_pages(&self, row_pages: &[Option<String>]) -> Result<()> {
    for cell in self.columns.iter().flat_map(|col| &col.cells) {
      ensure!(
        row_pages.get(cell.row).and_then(Option::as_deref) == Some(cell.page_id.as_str()),
        "Notion people point to the wrong source row"
      );
    }
    Ok(())
  }

  pub(super) fn apply(&self, template: &mut DatabaseTemplate) -> Result<()> {
    let mut indices = HashSet::new();
    for col in &self.columns {
      ensure!(indices.insert(col.index), "Repeated Notion people column");
      let unnamed = match col.source_type.as_str() {
        "person" => "Unnamed Notion people",
        "created_by" => "Unnamed Notion creator",
        "last_edited_by" => "Unnamed Notion last editor",
        _ => anyhow::bail!("Invalid Notion people property type"),
      };
      if col.append {
        ensure!(
          col.index == template.fields.len()
            && col.source_name.is_empty()
            && col.name == unnamed
            && template.fields.iter().all(|f| f.name != col.name),
          "Unverified appended Notion people column"
        );
        let ns = Uuid::parse_str(&template.database_id).context("Invalid template database ID")?;
        let id = Uuid::new_v5(
          &ns,
          format!("notion-unnamed-people/{}", col.source_type).as_bytes(),
        );
        template.fields.push(FieldTemplate {
          field_id: id.to_string(),
          name: col.name.clone(),
          field_type: FieldType::RichText,
          is_primary: false,
          type_options: HashMap::new(),
        });
      }
      let field = template
        .fields
        .get_mut(col.index)
        .context("Unrecognized Notion people field")?;
      ensure!(
        !field.is_primary && field.name == col.name,
        "Mismatched Notion people field"
      );
      if !col.append {
        ensure!(
          !col.source_name.is_empty()
            && col
              .source_name
              .split_whitespace()
              .eq(field.name.split_whitespace()),
          "Mismatched source people property name"
        );
      }
      field.field_type = FieldType::RichText;
      field.type_options = HashMap::from([(
        FieldType::RichText,
        HashMap::from([
          (
            "notion_property_type".into(),
            col.source_type.clone().into(),
          ),
          ("notion_source_name".into(), col.source_name.clone().into()),
        ]),
      )]);
      let mut seen_rows = HashSet::new();
      for recovered in &col.cells {
        recovered.validate()?;
        ensure!(
          seen_rows.insert(recovered.row),
          "Duplicate Notion people cell"
        );
        let row = template
          .rows
          .get_mut(recovered.row)
          .context("Notion people row outside table")?;
        let display = recovered
          .users
          .iter()
          .map(|user| user.label.as_str())
          .collect::<Vec<_>>()
          .join(", ");
        let mut cell = new_cell_builder(FieldType::RichText);
        cell.insert(CELL_DATA.into(), display.into());
        cell.insert(
          "notion_people".into(),
          serde_json::to_string(recovered)?.into(),
        );
        row.cells.insert(field.field_id.clone(), cell);
      }
      for (ordinal, row) in template.rows.iter_mut().enumerate() {
        if !seen_rows.contains(&ordinal) {
          let original = row
            .cells
            .get(&field.field_id)
            .and_then(|cell| cell.get(CELL_DATA));
          ensure!(
            original.is_none_or(|v| v.to_string().is_empty()),
            "Unwitnessed populated Notion people cell"
          );
          row.cells.remove(&field.field_id);
        }
      }
    }
    Ok(())
  }
}
