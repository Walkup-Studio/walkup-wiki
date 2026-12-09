use anyhow::{Result, ensure};
use collab_database::entity::FieldType;
use collab_database::fields::date_type_option::{DateCellData, DateTypeOption};
use collab_database::rows::Cell;
use collab_database::template::entity::DatabaseTemplate;
use serde::Deserialize;
use std::collections::HashMap;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DateColumn {
  pub index: usize,
  name: String,
  source_type: String,
  timezone: String,
  cells: Vec<Option<SourceDate>>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SourceDate {
  start: i64,
  end: Option<i64>,
  include_time: bool,
}

impl DateColumn {
  pub fn apply(&self, template: &mut DatabaseTemplate) -> Result<()> {
    let field = template
      .fields
      .get_mut(self.index)
      .ok_or_else(|| anyhow::anyhow!("Unknown date column"))?;
    ensure!(
      self.index != 0 && field.name == self.name && template.rows.len() == self.cells.len(),
      "Date evidence does not match the table"
    );
    ensure!(
      matches!(
        self.source_type.as_str(),
        "date" | "created_time" | "last_edited_time"
      ) && !self.timezone.is_empty(),
      "Invalid date property metadata"
    );
    // Imported creation/edit times are historical values, never the Wiki's own audit timestamps.
    let option = DateTypeOption {
      timezone_id: self.timezone.clone(),
      ..DateTypeOption::default_utc()
    };
    field.field_type = FieldType::DateTime;
    field.type_options = HashMap::from([(FieldType::DateTime, option.into())]);
    for (row, value) in template.rows.iter_mut().zip(&self.cells) {
      let Some(date) = value else {
        row.cells.remove(&field.field_id);
        continue;
      };
      // Keep even a reversed historical range exactly as exported.
      let value = DateCellData {
        timestamp: Some(date.start),
        end_timestamp: date.end,
        include_time: date.include_time,
        is_range: date.end.is_some(),
        reminder_id: String::new(),
      };
      row.cells.insert(field.field_id.clone(), Cell::from(&value));
    }
    Ok(())
  }
}
