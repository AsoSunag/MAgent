//! T3.1: policy files load, or fail with the file name and the reason.

use std::path::{Path, PathBuf};

use magent_core::{ActorKind, Autonomy, TypePolicy, WorkerId, WorkerKind};
use magent_policy::{MAX_LEASE_SECONDS, Policy, PolicySet, load_workers, parse_workers};
use serde_json::json;

fn fixtures(dir: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(dir)
}

fn repo(path: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(path)
}

#[test]
fn repo_policies_load() {
    let set = PolicySet::load_dir(repo("policies")).expect("policies/ loads");
    assert_eq!(
        set.task_types().collect::<Vec<_>>(),
        ["release-notes.draft"]
    );

    let policy = set.get("release-notes.draft").unwrap();
    assert_eq!(policy.autonomy(), Autonomy::L2);
    assert_eq!(
        policy.type_policy(),
        TypePolicy {
            lease_seconds: 300,
            autonomy: Autonomy::L2
        }
    );
    assert_eq!(
        policy.create().kinds,
        [ActorKind::Human, ActorKind::Pipeline, ActorKind::Connector]
    );
    assert_eq!(policy.claim().kinds, [ActorKind::Agent]);
    assert_eq!(
        policy.claim().workers,
        Some(vec![WorkerId::from("release-notes-agent")])
    );

    // The input schema is compiled and enforced, pattern included.
    let inputs = policy.input_schema();
    assert!(inputs.check(&json!({"range": "v1.2..v1.3"})).is_ok());
    // The dots are literal: the YAML must not have eaten the backslashes.
    assert!(inputs.check(&json!({"range": "v1.2xxv1.3"})).is_err());
    let err = inputs.check(&json!({"range": "main"})).unwrap_err();
    assert!(err.starts_with("/range: "), "{err}");
    let err = inputs.check(&json!({})).unwrap_err();
    assert!(err.contains("range"), "{err}");

    let outputs = policy.output_schema().expect("output_schema is set");
    assert!(outputs.check(&json!({"markdown": "# v1.3"})).is_ok());
    assert!(outputs.check(&json!({"text": "no"})).is_err());
}

#[test]
fn optional_keys_have_defaults_and_other_files_are_ignored() {
    // valid/ also holds a README.md, which the loader skips.
    let set = PolicySet::load_dir(fixtures("valid")).expect("valid/ loads");
    assert_eq!(set.len(), 1);
    let policy = set.get("open-claim").unwrap();
    assert_eq!(policy.claim().workers, None);
    assert!(policy.output_schema().is_none());
    assert_eq!(policy.autonomy(), Autonomy::L4);
}

/// Every broken fixture is reported, each with its file name and a reason
/// that names the problem: startup sees them all at once.
#[test]
fn broken_policies_fail_with_file_and_reason() {
    let err = PolicySet::load_dir(fixtures("broken")).expect_err("broken/ must not load");
    let expected = [
        ("bad-autonomy.yaml", "L9"),
        ("bad-schema.yaml", "input_schema:"),
        (
            "empty-workers.yaml",
            "claim.workers: must name at least one worker",
        ),
        (
            "human-claim.yaml",
            "claim.kinds: only agent actors can claim, found human",
        ),
        (
            "misnamed.yaml",
            "type something-else does not match the file name",
        ),
        ("missing-lease.yaml", "lease_seconds"),
        ("remote-ref.yaml", "input_schema:"),
        ("syntax.yaml", ""),
        ("unknown-key.yaml", "approvers"),
        ("zero-lease.yaml", "lease_seconds: must be between 1 and"),
    ];
    let found: Vec<(String, String)> = err
        .errors
        .iter()
        .map(|e| {
            let name = e.file.file_name().unwrap().to_string_lossy().into_owned();
            (name, e.reason.clone())
        })
        .collect();
    assert_eq!(
        found.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(),
        expected.iter().map(|(n, _)| *n).collect::<Vec<_>>(),
        "one error per broken file, in name order: {err}"
    );
    for ((name, reason), (_, want)) in found.iter().zip(expected) {
        assert!(!reason.is_empty(), "{name}: empty reason");
        assert!(
            reason.contains(want),
            "{name}: {reason:?} should mention {want:?}"
        );
    }

    // The message startup prints names each file and its reason.
    let message = err.to_string();
    for (name, _) in &found {
        assert!(message.contains(name.as_str()), "{message}");
    }
}

#[test]
fn an_empty_or_missing_directory_fails() {
    let empty = tempfile::tempdir().unwrap();
    let err = PolicySet::load_dir(empty.path()).unwrap_err();
    assert_eq!(err.errors.len(), 1);
    assert_eq!(err.errors[0].file, empty.path());
    assert!(err.errors[0].reason.contains("no policy files"));

    let missing = empty.path().join("nope");
    let err = PolicySet::load_dir(&missing).unwrap_err();
    assert_eq!(err.errors[0].file, missing);
}

#[test]
fn a_type_defined_twice_names_both_files() {
    let dir = tempfile::tempdir().unwrap();
    let text = "type: twice\nautonomy: L0\ncreate: {kinds: [human]}\nclaim: {kinds: [agent]}\n\
                lease_seconds: 5\ninput_schema: {type: object}\n";
    std::fs::write(dir.path().join("twice.yaml"), text).unwrap();
    std::fs::write(dir.path().join("twice.yml"), text).unwrap();
    let err = PolicySet::load_dir(dir.path()).unwrap_err();
    assert_eq!(err.errors.len(), 1);
    // Files load in name order, so twice.yaml is first and twice.yml repeats it.
    assert_eq!(err.errors[0].file, dir.path().join("twice.yml"));
    assert!(
        err.errors[0].reason.contains("twice.yaml"),
        "{}",
        err.errors[0].reason
    );
}

#[test]
fn lease_seconds_has_an_upper_bound() {
    let text = |seconds: i64| {
        format!(
            "type: t\nautonomy: L0\ncreate: {{kinds: [human]}}\nclaim: {{kinds: [agent]}}\n\
             lease_seconds: {seconds}\ninput_schema: {{type: object}}\n"
        )
    };
    assert!(Policy::from_yaml(&text(MAX_LEASE_SECONDS)).is_ok());
    let err = Policy::from_yaml(&text(MAX_LEASE_SECONDS + 1)).unwrap_err();
    assert!(err.starts_with("lease_seconds:"), "{err}");
    let err = Policy::from_yaml(&text(-5)).unwrap_err();
    assert!(err.starts_with("lease_seconds:"), "{err}");
}

#[test]
fn a_schema_must_be_a_mapping() {
    let text = "type: t\nautonomy: L0\ncreate: {kinds: [human]}\nclaim: {kinds: [agent]}\n\
                lease_seconds: 5\ninput_schema: true\n";
    let err = Policy::from_yaml(text).unwrap_err();
    assert!(err.starts_with("input_schema: must be a mapping"), "{err}");
}

#[test]
fn dev_workers_fixture_loads() {
    let workers = load_workers(repo("fixtures/workers.dev.yaml")).expect("fixture loads");
    let kinds: Vec<_> = workers.iter().map(|w| (w.id.as_str(), w.kind)).collect();
    assert_eq!(
        kinds,
        [
            ("release-notes-agent", WorkerKind::Agent),
            ("gautier", WorkerKind::Human),
            ("github", WorkerKind::Connector),
        ]
    );
    assert_eq!(workers[0].capabilities, ["release-notes.draft"]);
}

#[test]
fn workers_fixture_is_checked() {
    let one = "  - {id: a, kind: agent, owner: o, capabilities: [], version: '1'}\n";
    let err = parse_workers(&format!("workers:\n{one}{one}")).unwrap_err();
    assert!(err.contains("a is listed twice"), "{err}");

    let err = parse_workers(
        "workers:\n  - {id: a, kind: agent, owner: o, capabilities: [], version: '1', role: x}\n",
    )
    .unwrap_err();
    assert!(err.contains("role"), "{err}");

    let err = parse_workers(
        "workers:\n  - {id: a, kind: agent, owner: o, capabilities: [], version: '1', status: gone}\n",
    )
    .unwrap_err();
    assert!(err.contains("gone"), "{err}");

    let missing = load_workers("no/such/workers.yaml").unwrap_err();
    assert!(missing.to_string().starts_with("no/such/workers.yaml"));
}
