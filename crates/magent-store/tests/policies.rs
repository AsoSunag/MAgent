//! Week 6, design decision 16: task types' policies are streams in the
//! log, and the `policies` table is their projection, rebuilt exactly by
//! replay like tasks and workers.

mod common;

use common::{Harness, human};
use magent_core::{Actor, ApplyError, Autonomy, Counts, EventKind, Stream};
use magent_store::{NewEvent, StoreError};
use serde_json::{Value, json};
use sqlx::{Connection, SqliteConnection};

fn doc(task_type: &str, autonomy: &str) -> Value {
    json!({
        "type": task_type,
        "autonomy": autonomy,
        "create": { "kinds": ["human"] },
        "claim": { "kinds": ["human"] },
        "approve": { "kinds": ["human"] },
        "lease_seconds": 600,
        "input_schema": { "type": "object" },
        "transcripts": { "retain_days": 90 },
    })
}

fn created(h: &mut Harness, task_type: &str, autonomy: &str) -> NewEvent {
    NewEvent {
        id: h.mint(),
        at: h.now,
        actor: Actor::System,
        kind: EventKind::PolicyCreated {
            policy: doc(task_type, autonomy),
            source: Some(format!("policies/{task_type}.yaml")),
            reason: None,
            channel: None,
        },
    }
}

fn changed(h: &mut Harness, from: Autonomy, to: Autonomy) -> NewEvent {
    NewEvent {
        id: h.mint(),
        at: h.now,
        actor: human(),
        kind: EventKind::AutonomyChanged {
            from,
            to,
            reason: "20 drafts approved, none reworked".to_owned(),
            channel: "cli".to_owned(),
            evidence: Some(Counts {
                submitted: 20,
                approved: 20,
                ..Counts::default()
            }),
        },
    }
}

#[tokio::test]
async fn a_policy_is_a_stream_and_a_row() {
    let mut h = Harness::new().await;
    let event = created(&mut h, "chore", "L0");
    let appended = h
        .store
        .append_policy("chore", None, vec![event])
        .await
        .unwrap();
    let record = appended.policy.unwrap();
    assert_eq!(record.autonomy, Autonomy::L0);
    assert_eq!(record.revision, 1);
    assert_eq!(record.policy, doc("chore", "L0"));
    assert_eq!(h.store.policy("chore").await.unwrap(), Some(record.clone()));

    let events = h.store.policy_events("chore").await.unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].stream(), Stream::Policy);
    assert_eq!(events[0].policy.as_deref(), Some("chore"));
    assert_eq!(events[0].task_id, None);
    assert_eq!(events[0].worker_id, None);
    assert_eq!(events[0].version, Some(1));
    // The task log is unchanged; the whole log has the policy.
    assert!(h.store.events().await.unwrap().is_empty());
    assert_eq!(h.store.log().await.unwrap().len(), 1);

    let event = changed(&mut h, Autonomy::L0, Autonomy::L2);
    let after = h
        .store
        .append_policy("chore", Some(&record), vec![event])
        .await
        .unwrap()
        .policy
        .unwrap();
    assert_eq!(after.autonomy, Autonomy::L2);
    assert_eq!(after.revision, 2);
    assert_eq!(after.policy["autonomy"], "L2");
    assert_eq!(h.store.policies().await.unwrap(), vec![after]);
}

#[tokio::test]
async fn a_second_creation_or_a_stale_change_writes_nothing() {
    let mut h = Harness::new().await;
    let first = created(&mut h, "chore", "L0");
    let record = h
        .store
        .append_policy("chore", None, vec![first])
        .await
        .unwrap()
        .policy
        .unwrap();

    // Another board seeding the same type, from the same empty read.
    let again = created(&mut h, "chore", "L1");
    let err = h
        .store
        .append_policy("chore", None, vec![again])
        .await
        .unwrap_err();
    assert!(
        matches!(err, StoreError::PolicyConflict { ref task_type } if task_type == "chore"),
        "{err:?}"
    );

    // Two people changing the rung from the same read: one lands.
    let one = changed(&mut h, Autonomy::L0, Autonomy::L1);
    let two = changed(&mut h, Autonomy::L0, Autonomy::L2);
    h.store
        .append_policy("chore", Some(&record), vec![one])
        .await
        .unwrap();
    let err = h
        .store
        .append_policy("chore", Some(&record), vec![two])
        .await
        .unwrap_err();
    assert!(matches!(err, StoreError::PolicyConflict { .. }), "{err:?}");

    // A change that does not start from the rung on record does not fold.
    let current = h.store.policy("chore").await.unwrap().unwrap();
    let wrong = changed(&mut h, Autonomy::L0, Autonomy::L3);
    let err = h
        .store
        .append_policy("chore", Some(&current), vec![wrong])
        .await
        .unwrap_err();
    assert!(
        matches!(
            err,
            StoreError::Apply(ApplyError::InvalidPolicyEvent { .. })
        ),
        "{err:?}"
    );
    assert_eq!(h.store.policy_events("chore").await.unwrap().len(), 2);
    assert_eq!(
        h.store.policy("chore").await.unwrap().unwrap().autonomy,
        Autonomy::L1
    );
}

#[tokio::test]
async fn leaving_l3_drops_the_review_sample_and_keeps_the_rest() {
    let mut h = Harness::new().await;
    let mut policy = doc("translate", "L3");
    policy["review"] = json!({ "sample_every": 3 });
    let event = NewEvent {
        id: h.mint(),
        at: h.now,
        actor: Actor::System,
        kind: EventKind::PolicyCreated {
            policy,
            source: None,
            reason: None,
            channel: None,
        },
    };
    let record = h
        .store
        .append_policy("translate", None, vec![event])
        .await
        .unwrap()
        .policy
        .unwrap();
    let down = changed(&mut h, Autonomy::L3, Autonomy::L2);
    let after = h
        .store
        .append_policy("translate", Some(&record), vec![down])
        .await
        .unwrap()
        .policy
        .unwrap();
    let expected = doc("translate", "L2");
    assert_eq!(after.policy, expected);
}

#[tokio::test]
async fn replay_rebuilds_the_policies_exactly() {
    let mut h = Harness::new().await;
    for (task_type, rung) in [("chore", "L0"), ("release-notes.draft", "L2")] {
        let event = created(&mut h, task_type, rung);
        h.store
            .append_policy(task_type, None, vec![event])
            .await
            .unwrap();
    }
    let draft = h
        .store
        .policy("release-notes.draft")
        .await
        .unwrap()
        .unwrap();
    let up = changed(&mut h, Autonomy::L2, Autonomy::L3);
    h.store
        .append_policy("release-notes.draft", Some(&draft), vec![up])
        .await
        .unwrap();
    let draft = h
        .store
        .policy("release-notes.draft")
        .await
        .unwrap()
        .unwrap();
    let down = changed(&mut h, Autonomy::L3, Autonomy::L2);
    h.store
        .append_policy("release-notes.draft", Some(&draft), vec![down])
        .await
        .unwrap();

    let live = h.store.policies().await.unwrap();
    assert_eq!(h.store.replay_policies().await.unwrap(), live);
    assert!(h.store.check_projection().await.unwrap().is_empty());

    // A drifted row is caught, and a rebuild puts back exactly the fold.
    let url = format!("sqlite://{}", h.dir.path().join("board.db").display());
    let mut conn = SqliteConnection::connect(&url).await.unwrap();
    sqlx::query("UPDATE policies SET autonomy = 'L4' WHERE task_type = 'chore'")
        .execute(&mut conn)
        .await
        .unwrap();
    sqlx::query("DELETE FROM policies WHERE task_type = 'release-notes.draft'")
        .execute(&mut conn)
        .await
        .unwrap();
    conn.close().await.unwrap();
    let diff = h.store.check_projection().await.unwrap();
    assert_eq!(diff.changed_policies, ["chore"]);
    assert_eq!(diff.missing_policies, ["release-notes.draft"]);
    let rebuilt = h.store.rebuild_projection().await.unwrap();
    assert_eq!(rebuilt.policies, 2);
    assert_eq!(h.store.policies().await.unwrap(), live);
    assert!(h.store.check_projection().await.unwrap().is_empty());
}
