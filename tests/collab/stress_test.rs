use std::sync::Arc;
use std::time::Duration;

use collab_entity::CollabType;
use serde_json::json;
use shared_entity::dto::workspace_dto::{CreatePageParams, ViewLayout};
use tokio::time::sleep;
use uuid::Uuid;
use yrs::ReadTxn;

use super::util::TestScenario;
use client_api_test::{assert_server_collab, TestClient};
use database_entity::dto::AFRole;

async fn open_stress_document(client: &mut TestClient, workspace_id: Uuid, document_id: Uuid) {
  let document = client
    .get_collab(workspace_id, document_id, CollabType::Document)
    .await
    .expect("the user can read the shared document before opening it");
  client
    .open_collab_with_doc_state(
      workspace_id,
      document_id,
      CollabType::Document,
      document.encode_collab.doc_state.to_vec(),
    )
    .await;
  client
    .wait_object_sync_complete(&document_id)
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stress_test_run_multiple_text_edits() {
  const READER_COUNT: usize = 1;
  let test_scenario = Arc::new(TestScenario::open(
    "./tests/collab/asset/automerge-paper.json.gz",
  ));
  // create writer
  let mut writer = TestClient::new_user().await;
  sleep(Duration::from_secs(5)).await; // sleep 5 secs to make sure it do not trigger register user too fast in gotrue

  let workspace_id = writer.workspace_id().await;
  let folder = writer
    .api_client
    .get_workspace_folder(&workspace_id, Some(2), None)
    .await
    .unwrap();
  let general = folder
    .children
    .iter()
    .find(|view| view.name == "General")
    .expect("a new workspace has a shared General space");
  let page = writer
    .api_client
    .create_workspace_page_view(
      workspace_id,
      &CreatePageParams {
        parent_view_id: general.view_id,
        layout: ViewLayout::Document,
        name: Some("Collab stress test".to_string()),
        page_data: None,
        view_id: None,
        collab_id: None,
      },
    )
    .await
    .unwrap();
  let object_id = page.view_id;
  eprintln!("WIKI_SYNC_DIAG fixture object={object_id}");

  open_stress_document(&mut writer, workspace_id, object_id).await;

  // create readers and invite them into the same workspace
  let mut readers = Vec::with_capacity(READER_COUNT);
  for _ in 0..READER_COUNT {
    let mut reader = TestClient::new_user().await;
    sleep(Duration::from_secs(2)).await; // sleep 2 secs to make sure it do not trigger register user too fast in gotrue
    writer
      .invite_and_accepted_workspace_member(&workspace_id, &reader, AFRole::Member)
      .await
      .unwrap();

    open_stress_document(&mut reader, workspace_id, object_id).await;

    readers.push(reader);
  }

  // run test scenario
  let collab = writer.collabs.get(&object_id).unwrap().collab.clone();
  let expected = test_scenario.execute(collab.clone(), 20_000).await;
  {
    let collab = collab.read().await;
    let state_vector = (*collab).borrow().transact().state_vector();
    eprintln!(
      "WIKI_SYNC_DIAG writer object={object_id} characters={} state={state_vector:?}",
      expected.len(),
    );
  }

  // wait for the writer to complete sync
  writer.wait_object_sync_complete(&object_id).await.unwrap();

  // wait for the readers to complete sync
  let mut tasks = Vec::with_capacity(READER_COUNT);
  for reader in readers.iter() {
    let fut = reader.wait_object_sync_complete(&object_id);
    tasks.push(fut);
  }
  let results = futures::future::join_all(tasks).await;

  // make sure that the readers are in correct state
  for res in results {
    res.unwrap();
  }

  for mut reader in readers.drain(..) {
    assert_server_collab(
      workspace_id,
      &mut reader.api_client,
      object_id,
      &CollabType::Document,
      10,
      json!({
        "text-id": &expected,
      }),
    )
    .await
    .unwrap();
  }
}
