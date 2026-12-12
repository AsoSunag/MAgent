//! Week 7, design decision 19: pool files load, check and export like
//! policy files, and a pool only ever starts agent workers.

use std::path::Path;

use magent_core::{WorkerKind, WorkerStatus};
use magent_policy::{PolicySet, Pool, PoolSet, check_pool_name, merge_patch};
use serde_json::json;

const DRAFTERS: &str = "\
pool: drafters
provider: docker
start:
  image: ghcr.io/asosunag/magent-demo:1.3.0
  command: [release-notes-agent, --role, drafter]
worker:
  kind: agent
  owner: gautier
  capabilities: [release-notes.draft]
  labels: { net: internal, model: opus }
resources: { cpus: 0.5, memory: 512M }
scale:
  max: 3
  max_worker_hours_per_day: 8
";

fn policies() -> PolicySet {
    PolicySet::load_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../policies")).unwrap()
}

#[test]
fn a_pool_file_loads_with_every_default_filled_in() {
    let pool = Pool::from_yaml(DRAFTERS).unwrap();
    assert_eq!(pool.name(), "drafters");
    assert_eq!(pool.provider(), "docker");
    let scale = pool.scale();
    assert_eq!((scale.min, scale.max, scale.tasks_per_worker), (0, 3, 1));
    assert_eq!((scale.idle_seconds, scale.cooldown_seconds), (300, 30));
    assert_eq!(scale.max_worker_hours_per_day, Some(8.0));
    assert_eq!(pool.doc()["scale"]["idle_seconds"], 300);
    assert_eq!(
        pool.doc()["resources"],
        json!({ "cpus": 0.5, "memory": "512M" })
    );
    assert!(pool.can_do("release-notes.draft"));
    pool.check_types(&policies()).unwrap();

    // A slot is a fixed, active agent worker with the pool's labels.
    let slot = pool.slot_worker(2);
    assert_eq!(slot.id.as_str(), "drafters-2");
    assert_eq!(slot.kind, WorkerKind::Agent);
    assert_eq!(slot.status, WorkerStatus::Active);
    assert_eq!(slot.labels.get("net").map(String::as_str), Some("internal"));

    // The document and the export load back the same.
    assert_eq!(Pool::from_value(pool.doc()).unwrap(), pool);
    let yaml = pool.to_yaml();
    assert!(yaml.starts_with("# Exported from the board's event log"));
    assert_eq!(Pool::from_yaml(&yaml).unwrap(), pool);
}

#[test]
fn a_pool_never_starts_a_person_and_keeps_its_limits_sane() {
    for (from, to, says) in [
        ("kind: agent", "kind: human", "only starts agent workers"),
        ("kind: agent", "kind: copilot", "only starts agent workers"),
        (
            "kind: agent",
            "kind: connector",
            "only starts agent workers",
        ),
        ("max: 3", "max: 3\n  min: 4", "scale.min"),
        ("max: 3", "max: 65", "scale.max"),
        (
            "max: 3",
            "max: 3\n  tasks_per_worker: 0",
            "tasks_per_worker",
        ),
        (
            "max_worker_hours_per_day: 8",
            "max_worker_hours_per_day: 0",
            "hours",
        ),
        ("[release-notes.draft]", "[]", "at least one task type"),
        ("owner: gautier", "owner: ' '", "worker.owner"),
        ("provider: docker", "provider: Docker!", "provider"),
        ("pool: drafters", "pool: Drafters", "pool:"),
        ("net: internal", "'bad key!': internal", "worker.labels"),
        ("memory: 512M", "memory: -1", "resources.memory"),
        ("scale:", "colour: blue\nscale:", "unknown field"),
    ] {
        let text = DRAFTERS.replace(from, to);
        assert_ne!(text, DRAFTERS, "the edit {from} -> {to} applies");
        let err = Pool::from_yaml(&text).unwrap_err();
        assert!(err.contains(says), "{to}: {err}");
    }
    let unknown = Pool::from_yaml(&DRAFTERS.replace("release-notes.draft", "nope")).unwrap();
    assert!(
        unknown
            .check_types(&policies())
            .unwrap_err()
            .contains("unknown task type nope")
    );
}

#[test]
fn pool_names_make_plain_slot_ids() {
    for good in ["drafters", "gpu", "a", "unreal-5"] {
        check_pool_name(good).unwrap();
    }
    for bad in [
        "",
        "-a",
        "a-",
        "Drafters",
        "a_b",
        "a.b",
        "1a",
        &"a".repeat(49),
    ] {
        assert!(check_pool_name(bad).is_err(), "{bad:?}");
    }
}

#[test]
fn a_change_is_a_merge_patch_that_cannot_rename() {
    let pool = Pool::from_yaml(DRAFTERS).unwrap();
    let changed = pool
        .changed(&json!({
            "scale": { "max": 5, "max_worker_hours_per_day": null },
            "worker": { "labels": { "gpu": "true", "model": null } },
        }))
        .unwrap();
    assert_eq!(changed.scale().max, 5);
    assert_eq!(changed.scale().max_worker_hours_per_day, None);
    assert_eq!(
        changed.doc()["worker"]["labels"],
        json!({ "gpu": "true", "net": "internal" })
    );
    // Untouched fields stay.
    assert_eq!(changed.doc()["start"], pool.doc()["start"]);
    assert!(
        pool.changed(&json!({ "pool": "other" }))
            .unwrap_err()
            .contains("cannot change")
    );
    assert!(pool.changed(&json!({ "pool": null })).is_err());
    assert!(pool.changed(&json!([1])).unwrap_err().contains("changes"));

    let mut doc = json!({ "a": { "b": 1, "c": 2 }, "d": 3 });
    merge_patch(
        &mut doc,
        &json!({ "a": { "b": null, "e": [1] }, "d": { "f": 1 } }),
    );
    assert_eq!(doc, json!({ "a": { "c": 2, "e": [1] }, "d": { "f": 1 } }));
}

#[test]
fn a_directory_of_pools_loads_and_each_file_names_its_pool() {
    let dir = tempfile::tempdir().unwrap();
    // No directory, or an empty one: no pools, and no error.
    let none = PoolSet::load_dir(dir.path().join("pools"), &policies()).unwrap();
    assert!(none.is_empty());
    let pools = dir.path().join("pools");
    std::fs::create_dir(&pools).unwrap();
    assert!(PoolSet::load_dir(&pools, &policies()).unwrap().is_empty());

    std::fs::write(pools.join("drafters.yaml"), DRAFTERS).unwrap();
    std::fs::write(pools.join("README.md"), "not a pool").unwrap();
    let set = PoolSet::load_dir(&pools, &policies()).unwrap();
    assert_eq!(set.len(), 1);
    assert!(set.source("drafters").unwrap().ends_with("drafters.yaml"));

    // Every broken file is named, not only the first.
    std::fs::write(pools.join("other.yaml"), DRAFTERS).unwrap();
    std::fs::write(
        pools.join("people.yaml"),
        DRAFTERS
            .replace("pool: drafters", "pool: people")
            .replace("kind: agent", "kind: human"),
    )
    .unwrap();
    let err = PoolSet::load_dir(&pools, &policies()).unwrap_err();
    assert_eq!(err.errors.len(), 2, "{err}");
    let text = err.to_string();
    assert!(
        text.contains("other.yaml") && text.contains("name the file drafters.yaml"),
        "{text}"
    );
    assert!(
        text.contains("people.yaml") && text.contains("agent workers"),
        "{text}"
    );
}
