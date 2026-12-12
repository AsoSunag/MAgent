//! Week 7, design decision 19: pools are streams in the log, and the
//! `pools` table is their projection, rebuilt exactly by replay like tasks,
//! workers and policies.

mod common;

use common::{Harness, human};
use magent_core::{Actor, ApplyError, EventKind, Stream};
use magent_store::{NewEvent, StoreError};
use serde_json::{Value, json};
use sqlx::{Connection, SqliteConnection};

fn doc(name: &str, max: u32) -> Value {
    json!({
        "pool": name,
        "provider": "process",
        "start": {},
        "worker": {
            "kind": "agent",
            "owner": "gautier",
            "capabilities": ["classify-task"],
            "labels": { "net": "internal" },
        },
        "scale": {
            "min": 0, "max": max, "tasks_per_worker": 1,
            "idle_seconds": 300, "cooldown_seconds": 30,
        },
    })
}

fn created(h: &mut Harness, name: &str) -> NewEvent {
    NewEvent {
        id: h.mint(),
        at: h.now,
        actor: Actor::System,
        kind: EventKind::PoolCreated {
            pool: doc(name, 3),
            source: Some(format!("pools/{name}.yaml")),
        },
    }
}

fn changed(h: &mut Harness, name: &str, max: u32) -> NewEvent {
    NewEvent {
        id: h.mint(),
        at: h.now,
        actor: human(),
        kind: EventKind::PoolChanged {
            pool: doc(name, max),
            reason: "release week".to_owned(),
            channel: "cli".to_owned(),
        },
    }
}

#[tokio::test]
async fn a_pool_is_a_stream_and_a_row() {
    let mut h = Harness::new().await;
    let event = created(&mut h, "drafters");
    let appended = h
        .store
        .append_pool("drafters", None, vec![event])
        .await
        .unwrap();
    let record = appended.pool.unwrap();
    assert_eq!(record.revision, 1);
    assert_eq!(record.pool, doc("drafters", 3));
    assert_eq!(
        h.store.pool("drafters").await.unwrap(),
        Some(record.clone())
    );

    let up = changed(&mut h, "drafters", 5);
    let record = h
        .store
        .append_pool("drafters", Some(&record), vec![up])
        .await
        .unwrap()
        .pool
        .unwrap();
    assert_eq!(record.revision, 2);
    assert_eq!(record.pool["scale"]["max"], 5);

    let events = h.store.pool_events("drafters").await.unwrap();
    assert_eq!(events.len(), 2);
    for (n, event) in events.iter().enumerate() {
        assert_eq!(event.stream(), Stream::Pool);
        assert_eq!(event.pool.as_deref(), Some("drafters"));
        assert_eq!(event.task_id, None);
        assert_eq!(event.worker_id, None);
        assert_eq!(event.policy, None);
        assert_eq!(event.version, Some(n as u64 + 1));
    }
    assert_eq!(h.store.pools().await.unwrap(), [record]);
}

#[tokio::test]
async fn a_second_creation_a_stale_change_or_a_bad_event_writes_nothing() {
    let mut h = Harness::new().await;
    let first = created(&mut h, "drafters");
    let record = h
        .store
        .append_pool("drafters", None, vec![first])
        .await
        .unwrap()
        .pool
        .unwrap();
    let again = created(&mut h, "drafters");
    let err = h
        .store
        .append_pool("drafters", None, vec![again])
        .await
        .unwrap_err();
    assert!(matches!(err, StoreError::PoolConflict { .. }), "{err:?}");

    let up = changed(&mut h, "drafters", 5);
    h.store
        .append_pool("drafters", Some(&record), vec![up])
        .await
        .unwrap();
    // Based on revision 1, which is no longer the pool's.
    let stale = changed(&mut h, "drafters", 2);
    let err = h
        .store
        .append_pool("drafters", Some(&record), vec![stale])
        .await
        .unwrap_err();
    assert!(matches!(err, StoreError::PoolConflict { .. }), "{err:?}");

    // A document for another pool, or one that changes nothing, does not
    // fold.
    let current = h.store.pool("drafters").await.unwrap().unwrap();
    for bad in [changed(&mut h, "other", 4), changed(&mut h, "drafters", 5)] {
        let err = h
            .store
            .append_pool("drafters", Some(&current), vec![bad])
            .await
            .unwrap_err();
        assert!(
            matches!(err, StoreError::Apply(ApplyError::InvalidPoolEvent { .. })),
            "{err:?}"
        );
    }
    assert_eq!(h.store.pool_events("drafters").await.unwrap().len(), 2);
}

#[tokio::test]
async fn replay_rebuilds_the_pools_exactly() {
    let mut h = Harness::new().await;
    for name in ["drafters", "gpu"] {
        let event = created(&mut h, name);
        h.store.append_pool(name, None, vec![event]).await.unwrap();
    }
    let gpu = h.store.pool("gpu").await.unwrap().unwrap();
    let up = changed(&mut h, "gpu", 1);
    h.store
        .append_pool("gpu", Some(&gpu), vec![up])
        .await
        .unwrap();

    let live = h.store.pools().await.unwrap();
    assert_eq!(h.store.replay_pools().await.unwrap(), live);
    assert!(h.store.check_projection().await.unwrap().is_empty());

    // A drifted row is caught, and a rebuild puts back exactly the fold.
    let url = format!("sqlite://{}", h.dir.path().join("board.db").display());
    let mut conn = SqliteConnection::connect(&url).await.unwrap();
    sqlx::query("UPDATE pools SET pool = json_set(pool, '$.scale.max', 64) WHERE name = 'gpu'")
        .execute(&mut conn)
        .await
        .unwrap();
    sqlx::query("DELETE FROM pools WHERE name = 'drafters'")
        .execute(&mut conn)
        .await
        .unwrap();
    sqlx::query("INSERT INTO pools (name, pool, revision) VALUES ('ghost', '{}', 1)")
        .execute(&mut conn)
        .await
        .unwrap();
    conn.close().await.unwrap();
    let diff = h.store.check_projection().await.unwrap();
    assert_eq!(diff.changed_pools, ["gpu"]);
    assert_eq!(diff.missing_pools, ["drafters"]);
    assert_eq!(diff.extra_pools, ["ghost"]);
    let rebuilt = h.store.rebuild_projection().await.unwrap();
    assert_eq!(rebuilt.pools, 2);
    assert_eq!(h.store.pools().await.unwrap(), live);
    assert!(h.store.check_projection().await.unwrap().is_empty());
}

/// Week 7, day 4: a scale step is on the pool's stream with no version, as
/// a refusal is. It changes no pool, so a person's change read before it
/// still applies, and replay folds it to the same row.
#[tokio::test]
async fn a_scale_step_takes_no_version_and_changes_no_pool() {
    let mut h = Harness::new().await;
    let event = created(&mut h, "drafters");
    let record = h
        .store
        .append_pool("drafters", None, vec![event])
        .await
        .unwrap()
        .pool
        .unwrap();
    let scaled = NewEvent {
        id: h.mint(),
        at: h.now,
        actor: Actor::Scaler {
            name: "scaler".to_owned(),
        },
        kind: EventKind::PoolScaled {
            from: 0,
            to: 2,
            queued: 2,
            wanted: 2,
        },
    };
    let appended = h
        .store
        .append_pool("drafters", Some(&record), vec![scaled])
        .await
        .unwrap();
    assert_eq!(appended.events[0].version, None);
    assert_eq!(
        appended.pool.as_ref(),
        Some(&record),
        "the pool is as it was"
    );
    assert_eq!(
        h.store.pool("drafters").await.unwrap(),
        Some(record.clone())
    );

    // A change based on the read from before the scale step still applies.
    let up = changed(&mut h, "drafters", 5);
    let after = h
        .store
        .append_pool("drafters", Some(&record), vec![up])
        .await
        .unwrap()
        .pool
        .unwrap();
    assert_eq!(after.revision, 2);
    let kinds: Vec<&str> = h
        .store
        .pool_events("drafters")
        .await
        .unwrap()
        .iter()
        .map(|e| e.kind.name())
        .collect();
    assert_eq!(kinds, ["pool_created", "pool_scaled", "pool_changed"]);
    assert_eq!(h.store.replay_pools().await.unwrap(), vec![after]);
    assert!(h.store.check_projection().await.unwrap().is_empty());

    // A scale step of a pool that does not exist is refused, and writes
    // nothing.
    let ghost = NewEvent {
        id: h.mint(),
        at: h.now,
        actor: human(),
        kind: EventKind::PoolScaled {
            from: 0,
            to: 1,
            queued: 1,
            wanted: 1,
        },
    };
    let err = h
        .store
        .append_pool("ghost", None, vec![ghost])
        .await
        .unwrap_err();
    assert!(
        matches!(err, StoreError::Apply(ApplyError::InvalidPoolEvent { .. })),
        "{err:?}"
    );
}
