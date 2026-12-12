use super::*;
use actix_web::{test as http, App};
use secrecy::Secret;
use serde_json::json;

#[actix_web::test]
async fn owner_routes_require_login_and_disable_caching() {
  let app = http::init_service(
    App::new()
      .app_data(web::Data::new(Secret::new(String::from(
        "test signing key",
      ))))
      .service(super::super::workspace_scope(false)),
  )
  .await;
  let base = format!("/api/workspace/{}/people-restore", Uuid::new_v4());
  for (path, req, expected) in [
    ("backup", http::TestRequest::get(), 401),
    (
      "apply",
      http::TestRequest::post().set_json(json!({
        "plan_sha256": "a".repeat(64), "snapshot_sha256": "b".repeat(64)
      })),
      401,
    ),
    ("backup", http::TestRequest::post(), 405),
    ("apply", http::TestRequest::get(), 405),
  ] {
    let res = http::call_service(&app, req.uri(&format!("{base}/{path}")).to_request()).await;
    assert_eq!(res.status().as_u16(), expected);
    assert_eq!(
      res.headers().get(CACHE_CONTROL).unwrap(),
      "private, no-store"
    );
  }
}

fn fixture() -> Plan {
  let mut label = 0;
  let mut rows = BTreeMap::new();
  for i in 0..1149 {
    let mut fields = BTreeMap::new();
    for j in 0..if i < 423 { 2 } else { 1 } {
      let mut people = vec![];
      for _ in 0..if label < 165 { 3 } else { 2 } {
        let n = if label < 1823 {
          label % 18
        } else {
          18 + label % 22
        };
        people.push(format!("label-{n}"));
        label += 1;
      }
      fields.insert(format!("people-{j}"), people);
    }
    rows.insert(
      Uuid::from_u128(i as u128 + 1000),
      RowPlan {
        db: Uuid::from_u128(1 + i as u128 % 54),
        view: Uuid::from_u128(100 + i as u128 % 54),
        index: i,
        page: format!("{i:032x}"),
        fields,
        unnamed: false,
      },
    );
  }
  Plan {
    workspace_id: Uuid::new_v4(),
    staff: (0..18)
      .map(|i| (format!("id-{i}"), format!("label-{i}")))
      .collect(),
    rows,
    field_ids: None,
  }
}

#[test]
fn exact_inventory_and_distinct_staff_are_required() {
  let mut p = fixture();
  let ws = p.workspace_id;
  let q = p.queries(ws).unwrap();
  assert_eq!(q.len(), 1203);
  assert!(q[..54]
    .iter()
    .all(|q| q.collab_type == CollabType::Database));
  assert!(q[54..]
    .iter()
    .all(|q| q.collab_type == CollabType::DatabaseRow));
  assert!(p.queries(Uuid::new_v4()).is_err());
  p.staff.insert("id-0".into(), "label-1".into());
  assert!(p.queries(ws).is_err());
  p.staff.insert("id-0".into(), "label-0".into());
  p.rows
    .values_mut()
    .next()
    .unwrap()
    .fields
    .values_mut()
    .next()
    .unwrap()[0] = "label-19".into();
  assert!(p.queries(ws).is_err());
  p.rows.pop_last();
  assert!(p.queries(ws).is_err());
}

#[test]
fn directory_requires_fresh_active_matches_by_stable_id_and_label() {
  let p = fixture();
  let entries: Vec<_> = p
    .staff
    .iter()
    .map(|(id, name)| {
      json!({
        "id":id, "name":name, "email":format!("{id}@walkup.studio"),
        "suspended":false,"archived":false
      })
    })
    .collect();
  let mut roster: directory::Snapshot =
    serde_json::from_value(json!({"synced_at":1,"entries":entries})).unwrap();
  assert!(p.validate_roster(&roster, 3601).is_ok());
  assert!(p.validate_roster(&roster, 3602).is_err());
  roster.entries[0].archived = true;
  assert!(p.validate_roster(&roster, 2).is_err());
  roster.entries[0].archived = false;
  roster.entries[0].suspended = true;
  assert!(p.validate_roster(&roster, 2).is_err());
  roster.entries[0].suspended = false;
  roster.entries[0].name.push('!');
  assert!(p.validate_roster(&roster, 2).is_err());
  roster.entries[0].name.pop();
  roster.entries[0].id.push('!');
  assert!(p.validate_roster(&roster, 2).is_err());
}

#[test]
fn approval_binds_plan_column_pins_and_native_bytes() {
  let hash = "a".repeat(64);
  let mut records = [Record {
    object_id: Uuid::new_v4(),
    collab_type: CollabType::DatabaseRow,
    doc_state: vec![1, 2, 3],
    state_vector: vec![4],
  }];
  let snapshot = digest(&hash, &records);
  let mut body = json!({"plan_sha256":hash,"snapshot_sha256":snapshot});
  let request: Confirmation = serde_json::from_value(body.clone()).unwrap();
  assert!(request.check(&hash, &snapshot, true).is_ok());
  assert!(request.check(&hash, &snapshot, false).is_err());
  assert!(request.check(&"b".repeat(64), &snapshot, true).is_err());
  body["rows"] = json!([]);
  assert!(serde_json::from_value::<Confirmation>(body).is_err());
  records[0].state_vector.push(5);
  assert!(request
    .check(&hash, &digest(&hash, &records), true)
    .is_err());
  records[0].state_vector.pop();
  records[0].doc_state[0] = 9;
  assert!(request
    .check(&hash, &digest(&hash, &records), true)
    .is_err());
}

// Only temporary tables on a disposable Unix socket. No application DSN or data.
#[tokio::test]
#[ignore = "run explicitly with WIKI_PEOPLE_TEST_SOCKET pointing to an isolated PostgreSQL cluster"]
async fn postgres_sole_owner_and_storage_guards() {
  use sqlx::{postgres::PgConnectOptions, Connection};
  let socket = std::env::var("WIKI_PEOPLE_TEST_SOCKET").unwrap();
  assert!(Path::new(&socket).is_absolute());
  let opts = PgConnectOptions::new()
    .socket(&socket)
    .username("postgres")
    .database("postgres")
    .port(5432);
  let mut db = PgConnection::connect_with(&opts).await.unwrap();
  sqlx::raw_sql(r#"
    SET search_path TO pg_temp;
    CREATE TEMP TABLE af_user(uid bigint,uuid uuid,deleted_at timestamptz);
    CREATE TEMP TABLE af_workspace(workspace_id uuid,owner_uid bigint,deleted_at timestamptz,is_initialized boolean);
    CREATE TEMP TABLE af_workspace_member(workspace_id uuid,uid bigint,role_id integer);
    CREATE TEMP TABLE af_workspace_invitation(workspace_id uuid,status smallint);
    CREATE TEMP TABLE af_workspace_invite_code(workspace_id uuid,expires_at timestamp);
    CREATE TEMP TABLE af_published_collab(workspace_id uuid,unpublished_at timestamptz);
    CREATE TEMP TABLE af_collab(oid uuid primary key,workspace_id uuid,deleted_at timestamptz);
    INSERT INTO af_user VALUES (42,gen_random_uuid(),NULL);
    INSERT INTO af_workspace VALUES (gen_random_uuid(),42,NULL,true);
    INSERT INTO af_workspace_member SELECT workspace_id,42,1 FROM af_workspace;
    INSERT INTO af_collab SELECT gen_random_uuid(),workspace_id,NULL FROM af_workspace;
    INSERT INTO af_published_collab SELECT workspace_id,now() FROM af_workspace;
    INSERT INTO af_workspace_invite_code SELECT workspace_id,now()-interval '1 hour' FROM af_workspace;
    INSERT INTO af_workspace_invitation SELECT workspace_id,2 FROM af_workspace;
  "#).execute(&mut db).await.unwrap();
  let (uuid, ws, id) = sqlx::query_as::<_, (Uuid, Uuid, Uuid)>(
    "SELECT uuid,workspace_id,oid FROM af_user CROSS JOIN af_collab",
  )
  .fetch_one(&mut db)
  .await
  .unwrap();
  let owner = Owner { uid: 42, uuid, ws };
  owner.check(&mut db).await.unwrap();
  assert!(Owner {
    uuid: Uuid::new_v4(),
    ..owner
  }
  .check(&mut db)
  .await
  .is_err());
  for sql in [
    "INSERT INTO af_workspace_member SELECT workspace_id,43,3 FROM af_workspace",
    "UPDATE af_workspace_member SET role_id=2",
    "INSERT INTO af_workspace_invitation SELECT workspace_id,0 FROM af_workspace",
    "INSERT INTO af_workspace_invite_code SELECT workspace_id,NULL FROM af_workspace",
    "INSERT INTO af_workspace_invite_code SELECT workspace_id,now()+interval '1 hour' FROM af_workspace",
    "INSERT INTO af_published_collab SELECT workspace_id,NULL FROM af_workspace",
    "UPDATE af_user SET deleted_at=now()",
    "UPDATE af_workspace SET is_initialized=false",
  ] {
    let mut tx = db.begin().await.unwrap();
    sqlx::query(sql).execute(&mut *tx).await.unwrap();
    assert!(owner.check(&mut tx).await.is_err(),"{sql}");
    tx.rollback().await.unwrap();
  }
  let before = versions(&mut db, ws, &[id], false).await.unwrap();
  let mut tx = db.begin().await.unwrap();
  lock_access(&mut tx, owner).await.unwrap();
  owner.check(&mut tx).await.unwrap();
  assert_eq!(before, versions(&mut tx, ws, &[id], true).await.unwrap());
  tx.commit().await.unwrap();
  sqlx::query("UPDATE af_collab SET deleted_at=NULL")
    .execute(&mut db)
    .await
    .unwrap();
  assert_ne!(before, versions(&mut db, ws, &[id], false).await.unwrap());
  sqlx::query("UPDATE af_collab SET deleted_at=now()")
    .execute(&mut db)
    .await
    .unwrap();
  assert!(versions(&mut db, ws, &[id], false).await.is_err());
}

#[test]
#[ignore = "requires the private, offline migration rehearsal fixture"]
fn offline_replay() {
  use base64::{engine::general_purpose::STANDARD, Engine};
  use collab::entity::EncodedCollab;
  use std::fs::read;
  use yrs::{types::ToJson, updates::decoder::Decode, Doc, ReadTxn, StateVector, Transact, Update};
  let dir = std::path::PathBuf::from(std::env::var("WIKI_PEOPLE_FIXTURE_DIR").unwrap());
  let p: Plan = serde_json::from_slice(&read(dir.join("owner-plan.json")).unwrap()).unwrap();
  let queries = p.queries(p.workspace_id).unwrap();
  let expected: BTreeMap<Uuid, String> =
    serde_json::from_slice(&read(dir.join("offline.json")).unwrap()).unwrap();
  let mut docs = BTreeMap::new();
  for q in queries {
    let b = read(dir.join("fixture").join(q.object_id.to_string())).unwrap();
    let ec = EncodedCollab::decode_from_bytes(&b).unwrap();
    assert!(ec.version == EncoderVersion::V1);
    docs.insert(q.object_id, ec.doc_state.to_vec());
  }
  assert!(p.field_ids.is_none());
  let pins = native::targets(&p.rows, &docs).unwrap();
  assert_eq!(pins.len(), 54);
  let updates = native::prepare(&p.rows, &docs).unwrap();
  assert_eq!(updates.len(), 1149);
  assert_eq!(updates.iter().map(|u| u.2).sum::<usize>(), 1572);
  fn replay(bytes: &[u8], delta: Option<&[u8]>) -> (yrs::Any, Vec<u8>) {
    let doc = Doc::new();
    doc
      .transact_mut()
      .apply_update(Update::decode_v1(bytes).unwrap())
      .unwrap();
    if let Some(d) = delta {
      for _ in 0..2 {
        doc
          .transact_mut()
          .apply_update(Update::decode_v1(d).unwrap())
          .unwrap();
      }
    }
    let txn = doc.transact();
    (
      txn.get_map("data").unwrap().to_json(&txn),
      txn.encode_state_as_update_v1(&StateVector::default()),
    )
  }
  for (id, delta, _) in updates {
    let (actual, raw) = replay(&docs[&id], Some(&delta));
    let prior =
      EncodedCollab::decode_from_bytes(&STANDARD.decode(&expected[&id]).unwrap()).unwrap();
    assert!(
      actual == replay(&prior.doc_state, None).0,
      "offline comparison mismatch"
    );
    docs.insert(id, raw);
  }
  assert!(native::prepare(&p.rows, &docs).unwrap().is_empty());
  assert!(native::targets(&p.rows, &docs).unwrap() == pins);
}
