use anyhow::{Context, Result, ensure};
use chrono::NaiveDate;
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
  start_day: Option<String>,
  end_day: Option<String>,
}

fn store_calendar_day(
  cell: &mut Cell,
  day_key: &str,
  source_key: &str,
  day: &str,
  epoch: i64,
) -> Result<()> {
  let civil = NaiveDate::parse_from_str(day, "%Y-%m-%d")?;
  let midnight = civil
    .and_hms_opt(0, 0, 0)
    .context("Invalid source calendar day")?
    .and_utc()
    .timestamp();
  ensure!(
    civil.to_string() == day && midnight.abs_diff(epoch) <= 14 * 3600,
    "Invalid Notion civil day or epoch"
  );
  cell.insert(day_key.into(), day.to_owned().into());
  cell.insert(source_key.into(), epoch.to_string().into());
  Ok(())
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
      let mut cell = Cell::from(&value);
      if date.include_time {
        ensure!(
          date.start_day.is_none() && date.end_day.is_none(),
          "Timed values must not have civil-day overrides"
        );
      } else {
        let start = date.start_day.as_deref().context("Missing all-day start")?;
        store_calendar_day(
          &mut cell,
          "notion_start_day",
          "notion_source_start",
          start,
          date.start,
        )?;
        ensure!(
          date.end_day.is_some() == date.end.is_some(),
          "Inconsistent all-day range"
        );
        if let (Some(day), Some(end)) = (&date.end_day, date.end) {
          store_calendar_day(&mut cell, "notion_end_day", "notion_source_end", day, end)?;
        }
      }
      row.cells.insert(field.field_id.clone(), cell);
    }
    Ok(())
  }
}
