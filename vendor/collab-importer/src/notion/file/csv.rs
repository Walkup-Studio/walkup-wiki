use super::export_links::{Destination, ExportLinks};
use super::render::blob_url;
use crate::error::ImporterError;
use crate::notion::hierarchy::database_id;
use crate::notion::page::CollabResource;
use crate::notion::restore_views::RestoreView;
use anyhow::{Context, ensure};
use collab_database::entity::FieldType;
use collab_database::fields::TypeOptionCellReader;
use collab_database::fields::media_type_option::{
  MediaCellData, MediaFile, MediaFileType, MediaTypeOption, MediaUploadType,
};
use collab_database::fields::number_type_option::NumberTypeOption;
use collab_database::rows::new_cell_builder;
use collab_database::template::builder::DatabaseTemplateBuilder;
use collab_database::template::date_parse::cast_string_to_timestamp;
use collab_database::template::entity::{CELL_DATA, DatabaseTemplate};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

// CSV exports omit the source schema. Only infer native types when the full
// column can retain its source values; the primary field remains an editable title.
fn text_field_type(cells: &[String]) -> FieldType {
  let values: Vec<_> = cells
    .iter()
    .map(String::as_str)
    .filter(|s| !s.is_empty())
    .collect();
  if values.is_empty() {
    return FieldType::RichText;
  }
  let is_url = |s: &str| {
    s.strip_prefix("https://")
      .or_else(|| s.strip_prefix("http://"))
      .is_some_and(|rest| {
        !rest.is_empty() && !rest.starts_with('/') && !s.chars().any(char::is_whitespace)
      })
  };
  if values.iter().all(|s| is_url(s)) {
    return FieldType::URL;
  }
  let checkbox = |s: &str| {
    ["yes", "no", "true", "false"]
      .iter()
      .any(|v| s.eq_ignore_ascii_case(v))
  };
  if values.len() == cells.len() && values.iter().all(|s| checkbox(s)) {
    return FieldType::Checkbox;
  }
  let number = NumberTypeOption::default();
  if values.iter().all(|s| {
    s.parse::<f64>()
      .is_ok_and(|v| v.is_finite() && v.to_string() == **s)
      && number.convert_raw_cell_data(s) == **s
  }) {
    return FieldType::Number;
  }
  // Dates and ranges may depend on a source timezone. Mixed values, numeric
  // identifiers, and links embedded in free text must also remain literal.
  if values.iter().any(|s| {
    s.parse::<f64>().is_ok()
      || checkbox(s)
      || is_url(s)
      || s.contains("://")
      || s.contains('→')
      || cast_string_to_timestamp(s).is_some()
      || s.lines().count() != 1
  }) {
    return FieldType::RichText;
  }
  let mut seen = HashSet::new();
  let mut repeated = false;
  let mut multi = false;
  for value in values {
    let mut in_cell = HashSet::new();
    let parts: Vec<_> = value.split(", ").collect();
    multi |= parts.len() > 1;
    for part in parts {
      // The native select codec trims labels and joins multiple selections
      // with a comma and one space. Reject anything it would normalize.
      if part.is_empty() || part.trim() != part || part.contains(',') || !in_cell.insert(part) {
        return FieldType::RichText;
      }
      repeated |= !seen.insert(part);
    }
  }
  match (repeated, multi) {
    (true, true) => FieldType::MultiSelect,
    (true, false) => FieldType::SingleSelect,
    _ => FieldType::RichText,
  }
}

fn restored_select_columns(
  headers: &csv::StringRecord,
  views: &[RestoreView],
) -> anyhow::Result<HashMap<usize, FieldType>> {
  let mut columns = HashMap::new();
  for rule in views.iter().flat_map(|view| &view.filters) {
    let mut matching = headers
      .iter()
      .enumerate()
      .filter(|(_, name)| *name == rule.field);
    let (index, _) = matching
      .next()
      .with_context(|| format!("Restored select field {:?} is absent", rule.field))?;
    ensure!(
      index != 0 && matching.next().is_none(),
      "Restored select field {:?} must refer to one non-title column",
      rule.field
    );
    let field_type = rule.operator.field_type();
    ensure!(
      columns
        .insert(index, field_type)
        .is_none_or(|old| old == field_type),
      "Conflicting restored select types for {:?}",
      rule.field
    );
    ensure!(
      rule.values.iter().all(|label| !label.contains(',')),
      "Restored select options for {:?} contain the native selection separator",
      rule.field
    );
  }
  Ok(columns)
}

fn select_value_round_trips(value: &str, field_type: FieldType) -> bool {
  if value.is_empty() {
    return true;
  }
  let valid_label =
    |label: &str| !label.is_empty() && label.trim() == label && !label.contains(',');
  if field_type == FieldType::SingleSelect {
    return valid_label(value);
  }
  // The native builder trims comma-delimited input and the reader joins labels
  // with a comma and space. Only accept a source value in that exact form.
  let mut labels = HashSet::new();
  value
    .split(", ")
    .all(|label| valid_label(label) && labels.insert(label))
}

impl ExportLinks {
  pub(crate) async fn csv_template(
    &self,
    source: &Path,
    text: &str,
    row_ids: &[String],
    host: &str,
    workspace: &str,
    view: &str,
  ) -> Result<(DatabaseTemplate, CollabResource), ImporterError> {
    let mut reader = csv::Reader::from_reader(text.as_bytes());
    let headers = reader.headers().map_err(anyhow::Error::from)?.clone();
    if headers.is_empty() {
      return Err(ImporterError::InvalidFileType("CSV has no columns".into()));
    }
    let records = reader
      .records()
      .collect::<Result<Vec<_>, _>>()
      .map_err(anyhow::Error::from)?;
    if records.len() != row_ids.len() {
      return Err(ImporterError::InvalidFileType(
        "CSV row count differs from the source plan".into(),
      ));
    }
    let database = database_id(view);
    let mut builder = DatabaseTemplateBuilder::new(database.clone(), view.to_string(), None);
    let mut files = BTreeSet::<PathBuf>::new();
    let mut urls = HashMap::<PathBuf, String>::new();
    let mut media_columns = Vec::new();
    let file_columns = self.csv_file_columns(source, &headers, &records);
    let restored_selects = self
      .restored
      .get(source)
      .map(|entry| restored_select_columns(&headers, &entry.views))
      .transpose()?
      .unwrap_or_default();
    for (index, name) in headers.iter().enumerate() {
      let restored_type = restored_selects.get(&index).copied();
      let mut cell_text = Vec::with_capacity(records.len());
      let mut media_data = Vec::with_capacity(records.len());
      let mut all_media = true;
      let mut has_media = false;
      for record in &records {
        let value = record.get(index).ok_or(ImporterError::InvalidPathFormat)?;
        if let Some(field_type) = restored_type {
          if !select_value_round_trips(value, field_type) {
            return Err(ImporterError::InvalidFileType(format!(
              "Restored select field {name:?} cannot retain an original cell exactly"
            )));
          }
          // Verified option labels are literal even when they resemble links or assets.
          cell_text.push(value.to_owned());
          continue;
        }
        self.check_csv_links(source, value, file_columns[index])?;
        let mut media = Vec::new();
        if let Some(paths) = self.csv_assets(source, value) {
          let mut converted = Vec::new();
          for path in paths {
            let url = if let Some(url) = urls.get(path) {
              url.clone()
            } else {
              let url = blob_url(host, workspace, &database, path).await?;
              urls.insert(path.clone(), url.clone());
              url
            };
            let name = path
              .file_name()
              .and_then(|n| n.to_str())
              .ok_or(ImporterError::InvalidPathFormat)?;
            files.insert(path.clone());
            media.push(MediaFile::new(
              name.to_owned(),
              url.clone(),
              MediaUploadType::Cloud,
              MediaFileType::from_file(path),
            ));
            converted.push(format!("{name} ({url})"));
          }
          has_media = true;
          cell_text.push(converted.join(", "));
        } else {
          if !value.is_empty() {
            all_media = false;
          }
          let mut references = Vec::new();
          for piece in value.split(", ") {
            let (label, target) = if let Some((label, target)) =
              piece.strip_suffix(')').and_then(|s| s.rsplit_once(" ("))
            {
              (Some(label), target)
            } else {
              (None, piece)
            };
            match self.resolve(source, target) {
              Destination::Page(mapped) => {
                let url = mapped.url(host.trim_end_matches('/'), workspace);
                references
                  .push(label.map_or_else(|| url.clone(), |label| format!("{label} ({url})")));
              },
              _ => references.push(piece.to_owned()),
            }
          }
          cell_text.push(references.join(", "));
        }
        media_data.push(MediaCellData { files: media });
      }
      let field_type = restored_type.unwrap_or_else(|| {
        if index == 0 || has_media {
          FieldType::RichText
        } else {
          text_field_type(&cell_text)
        }
      });
      builder = builder
        .create_field(
          &None,
          &database,
          name,
          field_type,
          index == 0,
          |mut builder| {
            for value in cell_text {
              builder = builder.create_cell(value);
            }
            builder
          },
        )
        .await;
      if all_media && has_media && index != 0 {
        media_columns.push((index, media_data));
      }
    }
    let mut template = builder.build();
    if template.rows.len() != row_ids.len() {
      return Err(ImporterError::InvalidFileType(
        "CSV rows were not retained".into(),
      ));
    }
    for (row, id) in template.rows.iter_mut().zip(row_ids) {
      row.row_id = id.clone();
    }
    for (index, media_data) in media_columns {
      let field = &mut template.fields[index];
      field.field_type = FieldType::Media;
      field.type_options = HashMap::from([(FieldType::Media, MediaTypeOption::default().into())]);
      for (row, media) in template.rows.iter_mut().zip(media_data) {
        let mut cell = new_cell_builder(FieldType::Media);
        cell.insert(CELL_DATA.to_owned(), media.into());
        row.cells.insert(field.field_id.clone(), cell);
      }
    }
    let files = files
      .into_iter()
      .map(|p| {
        p.into_os_string()
          .into_string()
          .map_err(|_| ImporterError::InvalidPathFormat)
      })
      .collect::<Result<_, _>>()?;
    Ok((
      template,
      CollabResource {
        object_id: database,
        files,
      },
    ))
  }
}
