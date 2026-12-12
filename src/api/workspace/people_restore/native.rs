use super::RowPlan;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use uuid::Uuid;
use yrs::updates::decoder::{Decode, Decoder, DecoderV1};
use yrs::{Any, Array, Doc, Map, MapRef, Out, ReadTxn, Transact, Update};

type Result<T> = std::result::Result<T, &'static str>;
const INVALID: &str = "invalid native record";
const CONFLICT: &str = "people field changed";

fn decode(bytes: &[u8]) -> Result<Doc> {
  let mut decoder = DecoderV1::from(bytes);
  let update = Update::decode(&mut decoder).map_err(|_| INVALID)?;
  if !decoder.read_to_end().map_err(|_| INVALID)?.is_empty() {
    return Err(INVALID);
  }
  let doc = Doc::new();
  doc
    .transact_mut()
    .apply_update(update)
    .map_err(|_| INVALID)?;
  let txn = doc.transact();
  if txn.store().pending_update().is_some() || txn.store().pending_ds().is_some() {
    return Err("incomplete edit history");
  }
  drop(txn);
  Ok(doc)
}

fn map(txn: &impl ReadTxn, parent: &MapRef, key: &str) -> Result<MapRef> {
  match parent.get(txn, key) {
    Some(Out::YMap(m)) => Ok(m),
    _ => Err(INVALID),
  }
}

fn string(txn: &impl ReadTxn, parent: &MapRef, key: &str) -> Result<Arc<str>> {
  match parent.get(txn, key) {
    Some(Out::Any(Any::String(s))) => Ok(s),
    _ => Err(INVALID),
  }
}

fn number(txn: &impl ReadTxn, parent: &MapRef, key: &str) -> Result<i64> {
  match parent.get(txn, key) {
    Some(Out::Any(Any::BigInt(i))) => Ok(i),
    Some(Out::Any(Any::Number(n))) if n.fract() == 0.0 => Ok(n as i64),
    _ => Err(INVALID),
  }
}

struct Field {
  id: String,
  ty: i64,
  primary: bool,
}

struct Schema {
  fields: BTreeMap<Arc<str>, Field>,
  views: BTreeSet<Uuid>,
  rows: BTreeSet<Uuid>,
}

impl Schema {
  fn read(id: Uuid, bytes: &[u8]) -> Result<Self> {
    let doc = decode(bytes)?;
    let txn = doc.transact();
    let root = txn.get_map("data").ok_or(INVALID)?;
    let db = map(&txn, &root, "database")?;
    if root.contains_key(&txn, "data") || string(&txn, &db, "id")?.as_ref() != id.to_string() {
      return Err("wrong database");
    }
    let mut fields = BTreeMap::new();
    for (key, value) in map(&txn, &db, "fields")?.iter(&txn) {
      let Out::YMap(field) = value else {
        return Err(INVALID);
      };
      let name = string(&txn, &field, "name")?;
      let Some(Out::Any(Any::Bool(primary))) = field.get(&txn, "is_primary") else {
        return Err(INVALID);
      };
      let descriptor = Field {
        id: key.to_owned(),
        ty: number(&txn, &field, "ty")?,
        primary,
      };
      if key.is_empty()
        || string(&txn, &field, "id")?.as_ref() != key
        || fields.insert(name, descriptor).is_some()
      {
        return Err("ambiguous field");
      }
    }
    let mut views = BTreeSet::new();
    let mut inline = None;
    for (key, value) in map(&txn, &db, "views")?.iter(&txn) {
      let Out::YMap(view) = value else {
        return Err(INVALID);
      };
      if string(&txn, &view, "id")?.as_ref() != key
        || string(&txn, &view, "database_id")?.as_ref() != id.to_string()
        || !views.insert(key.parse().map_err(|_| INVALID)?)
      {
        return Err("invalid view");
      }
      if view.get(&txn, "is_inline") == Some(Out::Any(Any::Bool(true)))
        && inline.replace(view).is_some()
      {
        return Err("ambiguous inline view");
      }
    }
    let Some(Out::YArray(order)) = inline.ok_or(INVALID)?.get(&txn, "row_orders") else {
      return Err(INVALID);
    };
    let mut rows = BTreeSet::new();
    for value in order.iter(&txn) {
      let Out::Any(Any::Map(item)) = value else {
        return Err(INVALID);
      };
      let Some(Any::String(key)) = item.get("id") else {
        return Err(INVALID);
      };
      if !rows.insert(key.parse().map_err(|_| INVALID)?) {
        return Err("ambiguous row");
      }
    }
    Ok(Self {
      fields,
      views,
      rows,
    })
  }

  fn validate(&self, id: Uuid, plan: &RowPlan) -> Result<()> {
    if !self.views.contains(&plan.view) || !self.rows.contains(&id) {
      return Err("row or view missing from database");
    }
    // Only explicitly flagged source columns may use the exporter's placeholder.
    if plan.unnamed {
      let expected = [
        ("Name", 0),
        ("Property", 0),
        ("Date Created", 4),
        ("Status", 3),
      ];
      if plan.fields.len() != 1
        || !plan.fields.contains_key("Property")
        || self.fields.len() != expected.len()
        || expected
          .iter()
          .any(|&(name, ty)| self.fields.get(name).map(|f| f.ty) != Some(ty))
      {
        return Err("unnamed field schema changed");
      }
    }
    Ok(())
  }
}

// Preserve the importer's ordering and labels. No Wiki user or mention is created.
#[derive(Serialize)]
struct Attribution<'a> {
  row: usize,
  page_id: &'a str,
  users: Vec<Label<'a>>,
}

#[derive(Serialize)]
struct Label<'a> {
  label: &'a str,
}

fn row_update(
  id: Uuid,
  plan: &RowPlan,
  schema: &Schema,
  bytes: &[u8],
) -> Result<Option<(Vec<u8>, usize)>> {
  schema.validate(id, plan)?;
  let doc = decode(bytes)?;
  let txn = doc.transact();
  let root = txn.get_map("data").ok_or(INVALID)?;
  let row = map(&txn, &root, "data")?;
  if root.contains_key(&txn, "database")
    || string(&txn, &row, "id")?.as_ref() != id.to_string()
    || string(&txn, &row, "database_id")?.as_ref() != plan.db.to_string()
  {
    return Err("wrong row");
  }
  let cells = map(&txn, &row, "cells")?;
  let mut pending = Vec::new();
  for (name, names) in &plan.fields {
    let Some(Field {
      id: key,
      ty: 0,
      primary: false,
    }) = schema.fields.get(name.as_str())
    else {
      return Err("missing or changed RichText field");
    };
    let cell = map(&txn, &cells, key)?;
    if number(&txn, &cell, "field_type")? != 0 || names.is_empty() {
      return Err(CONFLICT);
    }
    let display = names.join(", ");
    let metadata = serde_json::to_string(&Attribution {
      row: plan.index,
      page_id: &plan.page,
      users: names.iter().map(|label| Label { label }).collect(),
    })
    .map_err(|_| INVALID)?;
    let data = string(&txn, &cell, "data")?;
    if data.as_ref() == display && string(&txn, &cell, "notion_people")?.as_ref() == metadata {
      continue;
    }
    // A blank with an edit timestamp or unknown metadata is not a pristine import.
    if !data.is_empty() || cell.len(&txn) != 2 {
      return Err(CONFLICT);
    }
    pending.push((cell, display, metadata));
  }
  drop(txn);
  let count = pending.len();
  if count == 0 {
    return Ok(None);
  }
  let mut txn = doc.transact_mut();
  for (cell, display, metadata) in pending {
    cell.insert(&mut txn, "data", display);
    cell.insert(&mut txn, "notion_people", metadata);
  }
  Ok(Some((txn.encode_update_v1(), count)))
}

/// Only the reviewed operator file can authorize the live column identities.
/// The initial backup exports the mapping for review but cannot authorize itself.
pub(super) fn targets(
  plan: &BTreeMap<Uuid, RowPlan>,
  records: &BTreeMap<Uuid, Vec<u8>>,
) -> Result<super::Fields> {
  let mut result = super::Fields::new();
  let mut schemas = BTreeMap::new();
  for row in plan.values() {
    if let std::collections::btree_map::Entry::Vacant(e) = schemas.entry(row.db) {
      e.insert(Schema::read(row.db, records.get(&row.db).ok_or(INVALID)?)?);
    }
    for name in row.fields.keys() {
      let field = schemas[&row.db].fields.get(name.as_str()).ok_or(INVALID)?;
      result
        .entry(row.db)
        .or_default()
        .insert(name.clone(), field.id.clone());
    }
  }
  Ok(result)
}

/// Build deltas on detached documents. Discard the entire batch on any conflict.
pub(super) fn prepare(
  plan: &BTreeMap<Uuid, RowPlan>,
  records: &BTreeMap<Uuid, Vec<u8>>,
) -> Result<Vec<(Uuid, Vec<u8>, usize)>> {
  let mut schemas = BTreeMap::new();
  let mut updates = Vec::new();
  for (&id, row) in plan {
    if let std::collections::btree_map::Entry::Vacant(e) = schemas.entry(row.db) {
      e.insert(Schema::read(row.db, records.get(&row.db).ok_or(INVALID)?)?);
    }
    if let Some((delta, count)) =
      row_update(id, row, &schemas[&row.db], records.get(&id).ok_or(INVALID)?)?
    {
      updates.push((id, delta, count));
    }
  }
  if records.len() != plan.len() + schemas.len() {
    return Err("scope mismatch");
  }
  Ok(updates)
}

#[cfg(test)]
mod tests {
  use super::*;
  use yrs::{ArrayPrelim, MapPrelim};
  const DB: Uuid = Uuid::from_u128(1);
  const VIEW: Uuid = Uuid::from_u128(2);
  const ROW: Uuid = Uuid::from_u128(3);

  fn fixture() -> (BTreeMap<Uuid, RowPlan>, BTreeMap<Uuid, Vec<u8>>) {
    let schema = Doc::new();
    let root = schema.get_or_insert_map("data");
    let mut txn = schema.transact_mut();
    let db = root.insert(&mut txn, "database", MapPrelim::default());
    db.insert(&mut txn, "id", DB.to_string());
    let fields = db.insert(&mut txn, "fields", MapPrelim::default());
    for (key, name, ty) in [
      ("title", "Name", 0),
      ("a", "Property", 0),
      ("created", "Date Created", 4),
      ("s", "Status", 3),
    ] {
      let field = fields.insert(&mut txn, key, MapPrelim::default());
      field.insert(&mut txn, "id", key);
      field.insert(&mut txn, "name", name);
      field.insert(&mut txn, "is_primary", key == "title");
      field.insert(&mut txn, "ty", Any::BigInt(ty));
    }
    let views = db.insert(&mut txn, "views", MapPrelim::default());
    let view = views.insert(&mut txn, VIEW.to_string(), MapPrelim::default());
    view.insert(&mut txn, "id", VIEW.to_string());
    view.insert(&mut txn, "database_id", DB.to_string());
    view.insert(&mut txn, "is_inline", true);
    let order = view.insert(&mut txn, "row_orders", ArrayPrelim::default());
    order.push_back(&mut txn, yrs::any!({"id": ROW.to_string()}));
    let database = txn.encode_update_v1();

    let doc = Doc::new();
    let data = doc.get_or_insert_map("data");
    let mut txn = doc.transact_mut();
    let row = data.insert(&mut txn, "data", MapPrelim::default());
    row.insert(&mut txn, "id", ROW.to_string());
    row.insert(&mut txn, "database_id", DB.to_string());
    let cells = row.insert(&mut txn, "cells", MapPrelim::default());
    let person = cells.insert(&mut txn, "a", MapPrelim::default());
    person.insert(&mut txn, "data", "");
    person.insert(&mut txn, "field_type", 0);
    let status = cells.insert(&mut txn, "s", MapPrelim::default());
    status.insert(&mut txn, "data", "owner edit");
    let plan = RowPlan {
      db: DB,
      view: VIEW,
      page: "a".repeat(32),
      index: 0,
      fields: BTreeMap::from([("Property".into(), vec!["Staff".into(), "Alumnus".into()])]),
      unnamed: true,
    };
    (
      BTreeMap::from([(ROW, plan)]),
      BTreeMap::from([(DB, database), (ROW, txn.encode_update_v1())]),
    )
  }

  fn cells(doc: &Doc) -> MapRef {
    let txn = doc.transact();
    let row = map(&txn, &txn.get_map("data").unwrap(), "data").unwrap();
    map(&txn, &row, "cells").unwrap()
  }

  #[test]
  fn replay_preserves_edited_status_and_ordered_attribution() {
    let (plan, mut records) = fixture();
    let updates = prepare(&plan, &records).unwrap();
    assert_eq!(updates.len(), 1);
    let (id, delta, count) = &updates[0];
    assert_eq!((*id, *count), (ROW, 1));
    let doc = decode(&records[&ROW]).unwrap();
    for _ in 0..2 {
      doc
        .transact_mut()
        .apply_update(Update::decode_v1(delta).unwrap())
        .unwrap();
    }
    let values = cells(&doc);
    let txn = doc.transact();
    let person = map(&txn, &values, "a").unwrap();
    assert_eq!(
      string(&txn, &person, "data").unwrap().as_ref(),
      "Staff, Alumnus"
    );
    assert_eq!(
      string(&txn, &person, "notion_people").unwrap().as_ref(),
      r#"{"row":0,"page_id":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","users":[{"label":"Staff"},{"label":"Alumnus"}]}"#
    );
    assert_eq!(
      string(&txn, &map(&txn, &values, "s").unwrap(), "data")
        .unwrap()
        .as_ref(),
      "owner edit"
    );
    records.insert(ROW, txn.encode_state_as_update_v1(&Default::default()));
    assert!(prepare(&plan, &records).unwrap().is_empty());
  }

  #[test]
  fn partial_history_and_crossed_object_bindings_are_rejected() {
    let (plan, mut records) = fixture();
    let delta = prepare(&plan, &records).unwrap().pop().unwrap().1;
    assert!(decode(&delta).is_err(), "a delta alone is not a backup");
    let original = records.remove(&ROW).unwrap();
    assert!(prepare(&plan, &records).is_err());
    records.insert(ROW, records[&DB].clone());
    assert!(prepare(&plan, &records).is_err());
    records.insert(ROW, original);
    let doc = decode(&records[&ROW]).unwrap();
    let root = doc.transact().get_map("data").unwrap();
    let row = map(&doc.transact(), &root, "data").unwrap();
    for key in ["database_id", "id"] {
      row.insert(&mut doc.transact_mut(), key, Uuid::from_u128(5).to_string());
      records.insert(
        ROW,
        doc
          .transact()
          .encode_state_as_update_v1(&Default::default()),
      );
      assert!(prepare(&plan, &records).is_err());
      row.insert(&mut doc.transact_mut(), "database_id", DB.to_string());
    }
  }

  #[test]
  fn stale_or_ambiguous_cells_abort_preparation() {
    let (plan, mut records) = fixture();
    let original = records[&ROW].clone();
    for (key, value) in [
      ("data", Any::from("new value")),
      ("notion_people", Any::from("{}")),
      ("last_modified", Any::BigInt(1)),
      ("field_type", Any::Bool(false)),
      ("field_type", Any::BigInt(2)),
    ] {
      let doc = decode(&original).unwrap();
      let person = map(&doc.transact(), &cells(&doc), "a").unwrap();
      person.insert(&mut doc.transact_mut(), key, value);
      records.insert(
        ROW,
        doc
          .transact()
          .encode_state_as_update_v1(&Default::default()),
      );
      assert!(prepare(&plan, &records).is_err());
    }
  }

  #[test]
  fn reject_renamed_alias_schema_corrupt_records_and_missing_view() {
    let (mut plan, mut records) = fixture();
    let db = decode(&records[&DB]).unwrap();
    let fields = {
      let txn = db.transact();
      let database = map(&txn, &txn.get_map("data").unwrap(), "database").unwrap();
      map(&txn, &database, "fields").unwrap()
    };
    let person = map(&db.transact(), &fields, "a").unwrap();
    person.insert(&mut db.transact_mut(), "is_primary", true);
    let mut changed = records.clone();
    changed.insert(
      DB,
      db.transact().encode_state_as_update_v1(&Default::default()),
    );
    assert!(prepare(&plan, &changed).is_err());
    person.insert(&mut db.transact_mut(), "is_primary", false);
    let field = map(&db.transact(), &fields, "s").unwrap();
    let original = records[&DB].clone();
    for name in ["Stage", "Property"] {
      field.insert(&mut db.transact_mut(), "name", name);
      records.insert(
        DB,
        db.transact().encode_state_as_update_v1(&Default::default()),
      );
      assert!(prepare(&plan, &records).is_err());
    }
    records.insert(DB, original);
    records.get_mut(&ROW).unwrap().push(0);
    assert!(prepare(&plan, &records).is_err());
    records.get_mut(&ROW).unwrap().pop();
    plan.get_mut(&ROW).unwrap().view = Uuid::from_u128(4);
    assert!(prepare(&plan, &records).is_err());
  }
}
