//! The workers table, seeded from the dev fixture until D5.

use magent_core::{Worker, WorkerId, WorkerStatus};
use magent_store::Store;

fn worker(status: WorkerStatus, version: &str) -> Worker {
    Worker {
        id: WorkerId::from("release-notes-agent"),
        kind: "agent".to_owned(),
        owner: "gautier".to_owned(),
        capabilities: vec!["release-notes.draft".to_owned()],
        version: version.to_owned(),
        status,
    }
}

#[tokio::test]
async fn reseeding_refreshes_details_but_keeps_the_stored_status() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().join("board.db")).await.unwrap();
    let id = WorkerId::from("release-notes-agent");
    assert_eq!(store.worker(&id).await.unwrap(), None);

    // A new worker takes the status it is seeded with.
    let disabled = worker(WorkerStatus::Disabled, "0.1.0");
    store
        .upsert_workers(std::slice::from_ref(&disabled))
        .await
        .unwrap();
    assert_eq!(store.worker(&id).await.unwrap(), Some(disabled));

    // A restart that seeds it again as active does not re-enable it, but
    // does pick up its new details.
    store
        .upsert_workers(&[worker(WorkerStatus::Active, "0.2.0")])
        .await
        .unwrap();
    assert_eq!(
        store.worker(&id).await.unwrap(),
        Some(worker(WorkerStatus::Disabled, "0.2.0"))
    );
}
