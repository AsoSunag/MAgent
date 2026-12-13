//! T3.1: policy files load, or fail with the file name and the reason.

use std::path::{Path, PathBuf};

use magent_core::{ActorKind, Autonomy, TypePolicy, WorkerId};
use magent_policy::{IntakeRule, MAX_LEASE_SECONDS, Policy, PolicySet};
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
        [
            "chore",
            "classify-task",
            "plan",
            "plan.step",
            "release-notes.draft",
            "release-notes.run",
            "sign-off",
            "summarise-pr",
            "translate"
        ]
    );

    let policy = set.get("release-notes.draft").unwrap();
    assert_eq!(policy.autonomy(), Autonomy::L2);
    assert_eq!(
        policy.type_policy(),
        TypePolicy {
            requires: magent_core::Selector::EMPTY,
            max_concurrent: None,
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
    assert!(policy.spawn().is_none());
}

/// Week 3, T1.2: the release-notes pipeline. The run spawns the four child
/// types; its output_schema is the plan.
#[test]
fn repo_pipeline_policies_load() {
    let set = PolicySet::load_dir(repo("policies")).expect("policies/ loads");
    let run = set.get("release-notes.run").unwrap();
    assert_eq!(run.autonomy(), Autonomy::L4);
    let spawn = run.spawn().expect("the run has a spawn rule");
    assert_eq!(
        spawn.types,
        [
            "summarise-pr",
            "release-notes.draft",
            "translate",
            "sign-off"
        ]
    );
    assert_eq!(spawn.max_depth, 1);
    assert!(spawn.max_children >= 4);
    let limits = spawn.limits();
    assert_eq!(limits.types, spawn.types);

    let plan = json!({"children": [
        {"step": "pr-12", "type": "summarise-pr", "title": "Summarise #12", "inputs": {"pr": 12, "range": "v0.1..v0.2"}},
        {"step": "draft", "type": "release-notes.draft", "title": "Draft", "inputs": {"range": "v0.1..v0.2", "language": "fr"}, "deps": ["pr-12"]}
    ]});
    let outputs = run.output_schema().unwrap();
    assert!(outputs.check(&plan).is_ok());
    assert!(outputs.check(&json!({"markdown": "# no"})).is_err());
    assert!(
        outputs
            .check(&json!({"children": [{"step": "a b", "type": "x", "title": "t"}]}))
            .is_err()
    );

    // D10: a labelled issue starts a run; no other type has an intake.
    assert_eq!(
        run.intake().github.as_ref().map(|g| g.label.as_str()),
        Some("task:release-notes")
    );
    for other in set.task_types().filter(|t| *t != "release-notes.run") {
        assert_eq!(
            set.get(other).unwrap().intake(),
            &IntakeRule::default(),
            "{other}"
        );
    }

    for (task_type, autonomy) in [
        ("summarise-pr", Autonomy::L4),
        ("translate", Autonomy::L3),
        ("sign-off", Autonomy::L0),
    ] {
        let policy = set.get(task_type).unwrap();
        assert_eq!(policy.autonomy(), autonomy, "{task_type}");
        assert_eq!(policy.create().kinds, [ActorKind::Pipeline], "{task_type}");
    }
    assert_eq!(
        set.get("sign-off").unwrap().claim().kinds,
        [ActorKind::Human]
    );
}

/// A spawn rule may only name types a pipeline may create.
#[test]
fn a_spawn_type_must_let_a_pipeline_create_it() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("run.yaml"),
        "type: run\nautonomy: L4\ncreate: {kinds: [human]}\nclaim: {kinds: [agent]}\n\
         lease_seconds: 5\nspawn: {types: [step], max_children: 2, max_depth: 1}\n\
         input_schema: {type: object}\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("step.yaml"),
        "type: step\nautonomy: L4\ncreate: {kinds: [human]}\nclaim: {kinds: [agent]}\n\
         lease_seconds: 5\ninput_schema: {type: object}\n",
    )
    .unwrap();
    let err = PolicySet::load_dir(dir.path()).unwrap_err();
    assert_eq!(err.errors.len(), 1);
    assert_eq!(err.errors[0].file, dir.path().join("run.yaml"));
    assert!(
        err.errors[0]
            .reason
            .starts_with("spawn.types: step does not let a pipeline create it"),
        "{}",
        err.errors[0].reason
    );
}

#[test]
fn a_spawn_rule_needs_types_and_limits() {
    let text = |spawn: &str| {
        format!(
            "type: t\nautonomy: L4\ncreate: {{kinds: [human]}}\nclaim: {{kinds: [agent]}}\n\
             lease_seconds: 5\nspawn: {spawn}\ninput_schema: {{type: object}}\n"
        )
    };
    Policy::from_yaml(&text("{types: [t], max_children: 1, max_depth: 1}")).unwrap();
    for (spawn, want) in [
        (
            "{types: [], max_children: 1, max_depth: 1}",
            "spawn.types: must name",
        ),
        (
            "{types: [a, a], max_children: 1, max_depth: 1}",
            "listed twice",
        ),
        (
            "{types: [a], max_children: 0, max_depth: 1}",
            "spawn.max_children",
        ),
        (
            "{types: [a], max_children: 1, max_depth: 0}",
            "spawn.max_depth",
        ),
        ("{types: [a], max_children: 1}", "max_depth"),
        (
            "{types: [a], max_children: 1, max_depth: 1, depth: 2}",
            "depth",
        ),
    ] {
        let err = Policy::from_yaml(&text(spawn)).unwrap_err();
        assert!(err.contains(want), "{spawn}: {err}");
    }
}

/// Week 3, T2.3 and T2.4: the review sample and the transcript rule have
/// defaults (one L3 result in five, 90 days, readers by the approve rule),
/// and the loader refuses values that make no sense.
#[test]
fn review_and_transcript_rules_are_checked() {
    let text = |autonomy: &str, extra: &str| {
        format!(
            "type: t\nautonomy: {autonomy}\ncreate: {{kinds: [human]}}\n\
             claim: {{kinds: [agent]}}\nlease_seconds: 5\n{extra}input_schema: {{type: object}}\n"
        )
    };
    let plain = Policy::from_yaml(&text("L3", "")).unwrap();
    assert_eq!(plain.review().sample_every, 5);
    assert_eq!(plain.transcripts().retain_days, 90);
    assert_eq!(plain.transcripts().read, None);
    let set = Policy::from_yaml(&text(
        "L3",
        "review: {sample_every: 2}\ntranscripts: {retain_days: 7, read: {workers: [dana-cli]}}\n",
    ))
    .unwrap();
    assert_eq!(set.review().sample_every, 2);
    assert!(set.review().samples(1) && !set.review().samples(2) && set.review().samples(3));
    assert_eq!(set.transcripts().retain_days, 7);
    let read = set.transcripts().read.as_ref().unwrap();
    assert_eq!(read.kinds, [ActorKind::Human]);
    assert_eq!(read.workers, Some(vec![WorkerId::from("dana-cli")]));

    for (autonomy, extra, want) in [
        ("L2", "review: {sample_every: 5}\n", "only an L3 type"),
        ("L3", "review: {sample_every: 0}\n", "review.sample_every"),
        ("L3", "review: {every: 5}\n", "every"),
        (
            "L2",
            "transcripts: {retain_days: 0}\n",
            "transcripts.retain_days",
        ),
        (
            "L2",
            "transcripts: {read: {kinds: [agent]}}\n",
            "only humans",
        ),
        (
            "L2",
            "transcripts: {read: {kinds: [connector]}}\n",
            "only humans",
        ),
        (
            "L2",
            "transcripts: {read: {kinds: []}}\n",
            "transcripts.read.kinds",
        ),
        (
            "L2",
            "transcripts: {read: {workers: []}}\n",
            "transcripts.read.workers",
        ),
        ("L2", "transcripts: {keep: 5}\n", "keep"),
    ] {
        let err = Policy::from_yaml(&text(autonomy, extra)).unwrap_err();
        assert!(err.contains(want), "{extra}: {err}");
    }
}

#[test]
fn optional_keys_have_defaults_and_other_files_are_ignored() {
    // valid/ also holds a README.md, which the loader skips.
    let set = PolicySet::load_dir(fixtures("valid")).expect("valid/ loads");
    assert_eq!(set.len(), 1);
    let policy = set.get("open-claim").unwrap();
    assert_eq!(policy.claim().workers, None);
    assert_eq!(policy.claim().kinds, [ActorKind::Agent, ActorKind::Human]);
    assert!(policy.output_schema().is_none());
    assert_eq!(policy.autonomy(), Autonomy::L4);
}

/// Every broken fixture is reported, each with its file name and a reason
/// that names the problem: startup sees them all at once.
#[test]
fn broken_policies_fail_with_file_and_reason() {
    let err = PolicySet::load_dir(fixtures("broken")).expect_err("broken/ must not load");
    let expected = [
        (
            "approve-agent.yaml",
            "approve.kinds: only humans can approve, found agent",
        ),
        ("bad-autonomy.yaml", "L9"),
        ("bad-schema.yaml", "input_schema:"),
        (
            "connector-claim.yaml",
            "claim.kinds: only agents and humans can claim, found connector",
        ),
        (
            "empty-workers.yaml",
            "claim.workers: must name at least one worker",
        ),
        (
            "misnamed.yaml",
            "type something-else does not match the file name",
        ),
        ("missing-lease.yaml", "lease_seconds"),
        ("remote-ref.yaml", "input_schema:"),
        (
            "spawn-depth-zero.yaml",
            "spawn.max_depth: must be at least 1, got 0",
        ),
        (
            "spawn-unknown-type.yaml",
            "spawn.types: unknown task type summarise-everything",
        ),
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

/// Week 3, T4.2: an intake label maps to one type. Two types listing the
/// same label stop startup, naming the second file and the first type.
#[test]
fn an_intake_label_belongs_to_one_type() {
    let text = |task_type: &str, label: &str| {
        format!(
            "type: {task_type}\nautonomy: L4\ncreate: {{kinds: [connector]}}\n\
             claim: {{kinds: [agent]}}\nlease_seconds: 5\n\
             intake: {{github: {{label: \"{label}\"}}}}\ninput_schema: {{type: object}}\n"
        )
    };
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.yaml"), text("a", "task:x")).unwrap();
    std::fs::write(dir.path().join("b.yaml"), text("b", "task:y")).unwrap();
    let set = PolicySet::load_dir(dir.path()).expect("distinct labels load");
    assert_eq!(
        set.get("b")
            .unwrap()
            .intake()
            .github
            .as_ref()
            .unwrap()
            .label,
        "task:y"
    );

    std::fs::write(dir.path().join("c.yaml"), text("c", "task:x")).unwrap();
    let err = PolicySet::load_dir(dir.path()).unwrap_err();
    assert_eq!(err.errors.len(), 1, "{err}");
    assert_eq!(err.errors[0].file, dir.path().join("c.yaml"));
    assert_eq!(
        err.errors[0].reason,
        "intake.github.label: task:x is already the label of a"
    );

    // A blank label, or an unknown intake, is refused at parse.
    let err = Policy::from_yaml(&text("d", " ")).unwrap_err();
    assert!(
        err.contains("intake.github.label: must not be empty"),
        "{err}"
    );
    let err = Policy::from_yaml(&text("d", "x").replace("github:", "gitlab:")).unwrap_err();
    assert!(err.contains("gitlab"), "{err}");
}

/// Week 7, design decision 18: `claim.requires` is the floor of every
/// task's requirements. It is checked like every other key, written back as
/// text by export, and absent from a policy that has none.
#[test]
fn claim_requires_loads_checks_and_exports() {
    let file = |requires: &str| {
        format!(
            "type: release-notes.draft\nautonomy: L2\ncreate:\n  kinds: [human]\n\
             claim:\n  kinds: [agent]\n  requires: {requires}\nlease_seconds: 300\n\
             input_schema:\n  type: object\n"
        )
    };
    let policy = Policy::from_yaml(&file("[net=internal, \"region in (fr, eu)\", \"!spot\"]"))
        .expect("loads");
    assert_eq!(
        policy.claim().requires.to_string(),
        "net=internal, region in (eu, fr), !spot"
    );
    assert_eq!(policy.type_policy().requires, policy.claim().requires);
    assert_eq!(
        policy.doc()["claim"]["requires"],
        json!(["net=internal", "region in (eu, fr)", "!spot"])
    );
    let again = Policy::from_yaml(&policy.to_yaml()).expect("an export loads back");
    assert_eq!(again.doc(), policy.doc());

    for (requires, names) in [
        ("[\"gpu==true\"]", "gpu==true"),
        ("[\"has space\"]", "has space"),
    ] {
        let err = Policy::from_yaml(&file(requires)).unwrap_err();
        assert!(err.contains(names), "{err}");
    }
    let many = (0..33)
        .map(|n| format!("k{n}"))
        .collect::<Vec<_>>()
        .join(", ");
    let err = Policy::from_yaml(&file(&format!("[{many}]"))).unwrap_err();
    assert!(err.contains("claim.requires"), "{err}");

    // The seed policies require nothing, and their documents say nothing.
    let set = PolicySet::load_dir(repo("policies")).expect("policies/ loads");
    for task_type in set.task_types() {
        let policy = set.get(task_type).unwrap();
        assert!(policy.claim().requires.is_empty(), "{task_type}");
        assert!(
            policy.doc()["claim"].get("requires").is_none(),
            "{task_type}"
        );
    }
}

/// Week 7, design decision 19: a scaler starts workers and never creates
/// work, so no policy lets one create a task, and none lets one claim.
#[test]
fn a_scaler_never_creates_or_claims_a_task() {
    let file = |create: &str, claim: &str| {
        format!(
            "type: chore\nautonomy: L2\ncreate:\n  kinds: [{create}]\n\
             claim:\n  kinds: [{claim}]\nlease_seconds: 300\n\
             input_schema:\n  type: object\n"
        )
    };
    Policy::from_yaml(&file("human", "agent")).expect("loads");
    let err = Policy::from_yaml(&file("human, scaler", "agent")).unwrap_err();
    assert!(err.contains("create.kinds"), "{err}");
    let err = Policy::from_yaml(&file("human", "agent, scaler")).unwrap_err();
    assert!(err.contains("claim.kinds"), "{err}");
}

/// Week 7, day 6: `claim.max_concurrent` caps a type's claims at once. It
/// loads into the type policy the claim decision reads, is written back by
/// export, is absent from a policy that has none, and is at least 1.
#[test]
fn claim_max_concurrent_loads_checks_and_exports() {
    let file = |max: &str| {
        format!(
            "type: release-notes.collect\nautonomy: L2\ncreate:\n  kinds: [human]\n\
             claim:\n  kinds: [agent]\n{max}lease_seconds: 300\n\
             input_schema:\n  type: object\n"
        )
    };
    let policy = Policy::from_yaml(&file("  max_concurrent: 2\n")).expect("loads");
    assert_eq!(policy.claim().max_concurrent, Some(2));
    assert_eq!(policy.type_policy().max_concurrent, Some(2));
    assert_eq!(policy.doc()["claim"]["max_concurrent"], json!(2));
    assert!(policy.to_yaml().contains("max_concurrent: 2"));
    let none = Policy::from_yaml(&file("")).expect("loads");
    assert_eq!(none.type_policy().max_concurrent, None);
    assert!(none.doc()["claim"].get("max_concurrent").is_none());
    let err = Policy::from_yaml(&file("  max_concurrent: 0\n")).unwrap_err();
    assert!(err.contains("claim.max_concurrent"), "{err}");
}
