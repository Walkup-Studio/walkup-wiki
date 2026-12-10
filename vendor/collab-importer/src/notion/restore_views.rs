//! Translate verified Notion view rules to separate Wiki grid views.

use anyhow::{Context, Result, bail, ensure};
use collab::util::AnyMapExt;
use collab_database::database::Database;
use collab_database::entity::{CreateViewParams, FieldType};
use collab_database::fields::{Field, select_type_option::SelectOption};
use collab_database::views::{DatabaseLayout, FilterMap, SortMap};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashSet};
use uuid::Uuid;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RestoreView {
  pub key: String,
  pub name: String,
  pub conditions: Vec<RestoreCondition>,
  #[serde(default, skip_serializing_if = "Vec::is_empty")]
  pub filters: Vec<RestoreFilter>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RestoreCondition {
  pub field: String,
  pub kind: RestoreConditionKind,
  pub condition: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RestoreConditionKind {
  Sort,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RestoreFilter {
  pub field: String,
  pub operator: RestoreFilterOperator,
  pub values: Vec<String>,
  #[serde(default, skip_serializing_if = "Vec::is_empty")]
  pub hydrate_values: Vec<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RestoreFilterOperator {
  SelectIsAny,
  SelectContainsAny,
}

impl RestoreFilterOperator {
  pub(super) fn field_type(self) -> FieldType {
    match self {
      Self::SelectIsAny => FieldType::SingleSelect,
      Self::SelectContainsAny => FieldType::MultiSelect,
    }
  }
}

/// The web client represents a flat conjunction of independent data filters.
/// One select filter already matches any listed option, so this also represents
/// verified same-field OR expressions without rewriting broader groups.
fn build_filter(
  field: &mut Field,
  rule: &RestoreFilter,
  base_view_id: &str,
  id: String,
) -> Result<(FilterMap, bool)> {
  let field_type = FieldType::from(field.field_type);
  ensure!(
    field_type == rule.operator.field_type(),
    "Restored view filter is incompatible with the imported field type"
  );
  let condition = match rule.operator {
    RestoreFilterOperator::SelectIsAny => 0_i64,
    RestoreFilterOperator::SelectContainsAny => 2_i64,
  };
  let labels: HashSet<_> = rule.values.iter().map(String::as_str).collect();
  let hydratable: HashSet<_> = rule.hydrate_values.iter().map(String::as_str).collect();
  ensure!(
    !labels.is_empty()
      && labels.len() == rule.values.len()
      && labels
        .iter()
        .all(|label| !label.is_empty() && label.trim() == *label)
      && hydratable.len() == rule.hydrate_values.len()
      && hydratable.is_subset(&labels),
    "Restored view filter has missing, repeated, or inconsistent option labels"
  );
  let mut type_option = field
    .get_any_type_option(field_type)
    .context("Restored view filter field has no select options")?;
  let serialized = type_option
    .get_as::<String>("content")
    .context("Malformed restored select field")?;
  let mut content: serde_json::Value = serde_json::from_str(&serialized)?;
  let options = content
    .get_mut("options")
    .and_then(serde_json::Value::as_array_mut)
    .context("Malformed restored select options")?;
  let scope = Uuid::new_v5(
    &Uuid::NAMESPACE_URL,
    b"https://wiki.walkup.studio/notion-option/v1",
  );
  let database = Uuid::new_v5(&scope, base_view_id.as_bytes());
  let option_namespace = Uuid::new_v5(&database, field.name.as_bytes());
  let mut hydrated = false;
  let mut seen = HashSet::new();
  let mut ids = Vec::with_capacity(rule.values.len());
  for label in &rule.values {
    let mut candidates = options
      .iter()
      .filter(|option| option["name"].as_str() == Some(label.as_str()));
    let option_id = if let Some(target) = candidates.next() {
      ensure!(
        candidates.next().is_none(),
        "Restored view filter value is ambiguous"
      );
      target["id"]
        .as_str()
        .context("Restored view filter value is malformed")?
        .to_owned()
    } else {
      ensure!(
        hydratable.contains(label.as_str()),
        "Restored view filter value is absent"
      );
      let option_id = Uuid::new_v5(&option_namespace, label.as_bytes()).to_string();
      ensure!(
        !options
          .iter()
          .any(|option| option["id"].as_str() == Some(option_id.as_str())),
        "Restored view filter option identifier collides with an existing option"
      );
      options.push(serde_json::to_value(SelectOption {
        id: option_id.clone(),
        name: label.clone(),
        color: Default::default(),
      })?);
      hydrated = true;
      option_id
    };
    ensure!(
      !option_id.trim().is_empty()
        && !option_id.contains(',')
        && seen.insert(option_id.clone())
        && options
          .iter()
          .filter(|o| o["id"].as_str() == Some(option_id.as_str()))
          .count()
          == 1,
      "Restored view filter has an invalid or repeated option identifier"
    );
    ids.push(option_id);
  }
  if hydrated {
    type_option.insert("content".into(), serde_json::to_string(&content)?.into());
    field.type_options.insert(field_type.type_id(), type_option);
  }
  Ok((
    FilterMap::from([
      ("id".into(), id.into()),
      ("field_id".into(), field.id.clone().into()),
      ("ty".into(), field.field_type.into()),
      ("filter_type".into(), 0_i64.into()),
      ("notion_restored_select".into(), true.into()),
      ("condition".into(), condition.into()),
      ("content".into(), ids.join(",").into()),
    ]),
    hydrated,
  ))
}

fn resolve_field(fields: &[Field], name: &str) -> Result<usize> {
  let mut matches = fields
    .iter()
    .enumerate()
    .filter(|(_, field)| field.name == name);
  let (index, _) = matches
    .next()
    .context("Restored view rule field is absent")?;
  ensure!(
    matches.next().is_none(),
    "Restored view rule field is ambiguous"
  );
  Ok(index)
}

impl RestoreView {
  pub fn id(&self, base_view_id: &str) -> String {
    let scope = Uuid::new_v5(
      &Uuid::NAMESPACE_URL,
      b"https://wiki.walkup.studio/notion-view/v1",
    );
    let database = Uuid::new_v5(&scope, base_view_id.as_bytes());
    Uuid::new_v5(&database, self.key.as_bytes()).to_string()
  }
}

/// Keep the inline grid intact and link one separate grid per verified notice.
/// Invalid active plans fail before any new view is created.
pub fn apply(database: &mut Database, base_view_id: &str, views: &[RestoreView]) -> Result<()> {
  if views.is_empty() {
    return Ok(());
  }
  let base = database
    .get_view(base_view_id)
    .context("Missing base grid for the imported views")?;
  ensure!(
    base.layout == DatabaseLayout::Grid,
    "Imported views require a base grid"
  );
  let mut fields = database.get_all_fields();
  let mut hydrated_fields = BTreeSet::new();
  let mut seen_views = HashSet::new();
  let mut plans = Vec::with_capacity(views.len());
  for view in views {
    ensure!(
      !view.key.trim().is_empty()
        && !view.name.trim().is_empty()
        && (!view.conditions.is_empty() || !view.filters.is_empty()),
      "Restored Wiki view is missing its key, name, or active conditions"
    );
    let view_id = view.id(base_view_id);
    ensure!(
      seen_views.insert(view_id.clone()) && database.get_view(&view_id).is_none(),
      "Duplicate restored Wiki view"
    );
    let namespace = Uuid::parse_str(&view_id)?;
    let mut seen_fields = HashSet::new();
    let mut sorts = Vec::with_capacity(view.conditions.len());
    for (index, rule) in view.conditions.iter().enumerate() {
      let field = &fields[resolve_field(&fields, &rule.field)?];
      ensure!(
        seen_fields.insert(&field.id),
        "Restored view sorts its field more than once"
      );
      let condition = match (rule.kind, rule.condition.as_str()) {
        (RestoreConditionKind::Sort, "Ascending") => 0_i64,
        (RestoreConditionKind::Sort, "Descending") => 1_i64,
        _ => bail!("Unsupported restored view sort direction"),
      };
      let id = Uuid::new_v5(&namespace, &(index as u64).to_be_bytes()).to_string();
      sorts.push(SortMap::from([
        ("id".into(), id.into()),
        ("field_id".into(), field.id.clone().into()),
        ("ty".into(), field.field_type.into()),
        ("condition".into(), condition.into()),
      ]));
    }
    let mut params = CreateViewParams::new(
      database.get_database_id(),
      view_id,
      view.name.clone(),
      DatabaseLayout::Grid,
    );
    params.field_settings = base.field_settings.clone();
    params.layout_settings = base.layout_settings.clone();
    params.sorts = sorts;
    for (index, rule) in view.filters.iter().enumerate() {
      let field_index = resolve_field(&fields, &rule.field)?;
      let key = format!("filter:{index}");
      let id = Uuid::new_v5(&namespace, key.as_bytes()).to_string();
      let (filter, hydrated) = build_filter(&mut fields[field_index], rule, base_view_id, id)?;
      if hydrated {
        hydrated_fields.insert(field_index);
      }
      params.filters.push(filter);
    }
    plans.push(params);
  }
  for index in hydrated_fields {
    let field = &fields[index];
    database.update_field(&field.id, |update| {
      update.set_type_option(
        field.field_type,
        field.get_any_type_option(field.field_type),
      );
    });
  }
  for plan in plans {
    database.create_linked_view(plan)?;
  }
  Ok(())
}

#[cfg(test)]
mod tests {
  use super::*;
  use collab::core::collab::default_client_id;
  use collab::preclude::Any;
  use collab_database::database_trait::NoPersistenceDatabaseCollabService;
  use collab_database::fields::select_type_option::SelectTypeOption;
  use collab_database::template::builder::DatabaseTemplateBuilder;
  use collab_database::template::csv::CSVTemplate;
  use std::sync::Arc;

  #[tokio::test]
  async fn saved_sort_views_use_separate_grids_and_preserve_rule_order() {
    let base_id = Uuid::new_v4().to_string();
    let mut template =
      CSVTemplate::try_from_reader("Name,Rating\nA,2\nB,1\n".as_bytes(), true, None).unwrap();
    template.reset_view_id(base_id.clone());
    let template = template.try_into_database_template(None).await.unwrap();
    let service = Arc::new(NoPersistenceDatabaseCollabService::new(default_client_id()));
    let mut database = Database::create_with_template(template, service.clone(), service)
      .await
      .unwrap();
    let restored = |key: &str, conditions| RestoreView {
      key: key.to_owned(),
      name: format!("Exported {key}"),
      conditions,
      filters: Vec::new(),
    };
    let sort = |field: &str, condition: &str| RestoreCondition {
      field: field.to_owned(),
      kind: RestoreConditionKind::Sort,
      condition: condition.to_owned(),
    };
    let first = restored(
      "first",
      vec![sort("Rating", "Descending"), sort("Name", "Ascending")],
    );
    let second = restored("second", vec![sort("Rating", "Ascending")]);
    apply(&mut database, &base_id, &[first.clone(), second.clone()]).unwrap();
    let base = database.get_view(&base_id).unwrap();
    let first_view = database.get_view(&first.id(&base_id)).unwrap();
    let second_view = database.get_view(&second.id(&base_id)).unwrap();
    let rating = database
      .get_all_fields()
      .into_iter()
      .find(|field| field.name == "Rating")
      .unwrap();
    assert!(base.sorts.is_empty());
    assert!(first_view.filters.is_empty());
    assert_eq!(first_view.row_orders, base.row_orders);
    assert_eq!(first_view.field_orders, base.field_orders);
    assert_eq!(first_view.sorts[0]["field_id"], rating.id.into());
    assert_eq!(
      first_view
        .sorts
        .iter()
        .map(|s| &s["condition"])
        .collect::<Vec<_>>(),
      vec![&Any::Number(1.0), &Any::Number(0.0)]
    );
    assert_eq!(second_view.sorts[0]["condition"], Any::Number(0.0));
    assert_ne!(first_view.id, second_view.id);

    let valid = restored("third", vec![sort("Name", "Ascending")]);
    let invalid = restored("invalid", vec![sort("Missing", "Ascending")]);
    assert!(apply(&mut database, &base_id, &[valid.clone(), invalid]).is_err());
    assert!(database.get_view(&valid.id(&base_id)).is_none());
  }

  #[tokio::test]
  async fn verified_filters_hydrate_unseen_labels_and_use_native_option_ids() {
    let base_id = Uuid::new_v4().to_string();
    let database_id = Uuid::new_v4().to_string();
    let template = DatabaseTemplateBuilder::new(database_id.clone(), base_id.clone(), None)
      .create_field(
        &None,
        &database_id,
        "Name",
        FieldType::RichText,
        true,
        |field| field.create_cell("A").create_cell("B"),
      )
      .await
      .create_field(
        &None,
        &database_id,
        "Status",
        FieldType::SingleSelect,
        false,
        |field| field.create_cell("In progress").create_cell("Done"),
      )
      .await
      .create_field(
        &None,
        &database_id,
        "Labels",
        FieldType::MultiSelect,
        false,
        |field| field.create_cell("One, Two").create_cell("Two"),
      )
      .await
      .build();
    let service = Arc::new(NoPersistenceDatabaseCollabService::new(default_client_id()));
    let mut database = Database::create_with_template(template, service.clone(), service)
      .await
      .unwrap();
    let options_for = |db: &Database, name, kind| {
      db.get_all_fields()
        .into_iter()
        .find(|field| field.name == name)
        .unwrap()
        .get_type_option::<SelectTypeOption>(kind)
        .unwrap()
    };
    let initial_status = options_for(&database, "Status", FieldType::SingleSelect);
    let initial_labels = options_for(&database, "Labels", FieldType::MultiSelect);
    let view: RestoreView = serde_json::from_value(serde_json::json!({
      "key":"verified-view", "name":"Verified view", "conditions":[],
      "filters":[
        {"field":"Status","operator":"select_is_any","values":["To do","In progress"],"hydrate_values":["To do"]},
        {"field":"Labels","operator":"select_contains_any","values":["One"]}
      ]
    })).unwrap();
    let mut invalid = view.clone();
    invalid.key = "invalid".into();
    invalid.filters[0].values = vec!["Unverified".into()];
    invalid.filters[0].hydrate_values.clear();
    assert!(apply(&mut database, &base_id, &[view.clone(), invalid]).is_err());
    assert_eq!(
      options_for(&database, "Status", FieldType::SingleSelect)
        .options
        .len(),
      2
    );
    assert!(database.get_view(&view.id(&base_id)).is_none());

    apply(&mut database, &base_id, &[view.clone()]).unwrap();
    let status = options_for(&database, "Status", FieldType::SingleSelect);
    assert_eq!(status.options.len(), 3);
    for (old, current) in initial_status.options.iter().zip(&status.options) {
      assert_eq!(
        serde_json::to_value(old).unwrap(),
        serde_json::to_value(current).unwrap()
      );
    }
    assert_eq!(status.options[2].name, "To do");
    let in_progress = initial_status
      .options
      .iter()
      .find(|o| o.name == "In progress")
      .unwrap();
    let one = initial_labels
      .options
      .iter()
      .find(|o| o.name == "One")
      .unwrap();
    let base = database.get_view(&base_id).unwrap();
    let restored = database.get_view(&view.id(&base_id)).unwrap();
    assert!(base.filters.is_empty());
    assert_eq!(restored.row_orders, base.row_orders);
    assert_eq!(restored.filters.len(), 2);
    assert_eq!(restored.filters[0]["filter_type"], Any::Number(0.0));
    assert_eq!(
      restored.filters[0]["notion_restored_select"],
      Any::Bool(true)
    );
    assert_eq!(restored.filters[0]["condition"], Any::Number(0.0));
    assert_eq!(
      restored.filters[0]["content"],
      format!("{},{}", status.options[2].id, in_progress.id).into()
    );
    assert_eq!(restored.filters[1]["condition"], Any::Number(2.0));
    assert_eq!(restored.filters[1]["content"], one.id.clone().into());
  }
}
