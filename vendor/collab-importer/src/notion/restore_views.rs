//! Translate verified Notion sort instructions to separate Wiki grid views.

use anyhow::{Context, Result, bail, ensure};
use collab_database::database::Database;
use collab_database::entity::CreateViewParams;
use collab_database::views::{DatabaseLayout, SortMap};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use uuid::Uuid;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RestoreView {
  pub key: String,
  pub name: String,
  pub conditions: Vec<RestoreCondition>,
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
  let fields = database.get_all_fields();
  let mut seen_views = HashSet::new();
  let mut plans = Vec::with_capacity(views.len());
  for view in views {
    ensure!(
      !view.key.trim().is_empty() && !view.name.trim().is_empty() && !view.conditions.is_empty(),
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
      let mut matches = fields.iter().filter(|field| field.name == rule.field);
      let field = matches
        .next()
        .context("Restored view sort field is absent")?;
      ensure!(
        matches.next().is_none(),
        "Restored view sort field is ambiguous"
      );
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
    plans.push(params);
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
}
