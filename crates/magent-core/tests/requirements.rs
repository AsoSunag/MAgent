//! Week 7, design decision 18: task requirements over worker labels. The
//! selector is a pure function; a create joins the type's floor to what its
//! creator adds, and a claim whose worker's labels miss any of them is
//! refused, whichever way the claim came.

mod common;

use common::*;
use magent_core::{
    ClaimTarget, Command, EventKind, Labels, Rejection, Requirement, Selector, SpawnLimits,
    TaskState, plan_children,
};
use serde_json::json;

fn labels(pairs: &[(&str, &str)]) -> Labels {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

fn selector(texts: &[&str]) -> Selector {
    Selector::parse(texts).unwrap()
}

#[test]
fn requirements_parse_and_print_in_one_canonical_form() {
    let cases = [
        ("gpu=true", "gpu=true"),
        (" gpu = true ", "gpu=true"),
        ("region in (fr, eu)", "region in (eu, fr)"),
        ("region in(eu,fr,eu)", "region in (eu, fr)"),
        ("app.unreal in (5.4, 5.5)", "app.unreal in (5.4, 5.5)"),
        ("gpu", "gpu"),
        ("!gpu", "!gpu"),
        ("! gpu", "!gpu"),
        ("example.com/team", "example.com/team"),
    ];
    for (text, canonical) in cases {
        let requirement: Requirement = text.parse().unwrap();
        assert_eq!(requirement.to_string(), canonical, "{text}");
        assert_eq!(canonical.parse::<Requirement>().unwrap(), requirement);
        assert_eq!(
            serde_json::to_value(&requirement).unwrap(),
            json!(canonical)
        );
    }
    let bad = [
        "",
        "!",
        "gpu=",
        "=true",
        "gpu==true",
        "gpu=a b",
        "has space",
        "-gpu",
        "region in eu, fr",
        "region in (eu, fr",
        "region (eu)",
        "region in ()",
        "region in (eu,)",
        "gpu != true",
    ];
    for text in bad {
        assert!(text.parse::<Requirement>().is_err(), "{text:?} parsed");
    }
    let too_many = (0..33)
        .map(|n| format!("v{n}"))
        .collect::<Vec<_>>()
        .join(", ");
    assert!(format!("k in ({too_many})").parse::<Requirement>().is_err());
}

#[test]
fn a_selector_matches_labels_that_meet_every_requirement() {
    let worker = labels(&[("gpu", "true"), ("region", "fr"), ("os", "linux")]);
    let yes = [
        &[][..],
        &["gpu=true"],
        &["gpu"],
        &["!spot"],
        &["region in (eu, fr)"],
        &["gpu=true", "os=linux", "region in (fr)", "!spot"],
    ];
    for texts in yes {
        assert!(selector(texts).matches(&worker), "{texts:?}");
    }
    let no = [
        &["gpu=false"][..],
        &["spot"],
        &["!gpu"],
        &["region in (us, uk)"],
        &["gpu=true", "net=internal"],
    ];
    for texts in no {
        assert!(!selector(texts).matches(&worker), "{texts:?}");
    }
    // The unmet ones, in order, as written.
    let s = selector(&["gpu=true", "net=internal", "region in (eu)", "!os"]);
    let unmet: Vec<String> = s.unmet(&worker).iter().map(ToString::to_string).collect();
    assert_eq!(unmet, ["net=internal", "region in (eu)", "!os"]);
    // No labels meet only absences.
    assert!(selector(&["!gpu"]).matches(&Labels::new()));
    assert!(!selector(&["gpu"]).matches(&Labels::new()));
}

#[test]
fn joining_keeps_the_floor_first_and_each_requirement_once() {
    let floor = selector(&["net=internal", "gpu"]);
    let joined = floor.join(&selector(&["gpu", "region in (fr, eu)"]));
    assert_eq!(joined.to_string(), "net=internal, gpu, region in (eu, fr)");
    // Joining never widens: whatever matches the join matches the floor.
    let worker = labels(&[("net", "internal"), ("gpu", "true"), ("region", "eu")]);
    assert!(joined.matches(&worker) && floor.matches(&worker));
    let elsewhere = labels(&[("net", "internal"), ("gpu", "true"), ("region", "us")]);
    assert!(floor.matches(&elsewhere) && !joined.matches(&elsewhere));
    // Duplicates in one list are kept once.
    assert_eq!(selector(&["gpu", " gpu"]).len(), 1);
}

#[test]
fn a_create_joins_the_type_floor_to_the_creator_requirements() {
    let mut b = Board::new();
    let mut ctx = b.ctx(human());
    ctx.policy.requires = selector(&["net=internal"]);
    let mut new = new_task();
    new.requires = selector(&["gpu", "net=internal"]);
    let kinds = b.run_with(Command::Create(new), ctx).unwrap();
    let EventKind::TaskCreated { task, .. } = &kinds[0] else {
        panic!("{kinds:?}");
    };
    assert_eq!(task.requires.to_string(), "net=internal, gpu");
    assert_eq!(b.task().requires, task.requires);

    // A creator who adds nothing gets the floor alone.
    let mut b = Board::new();
    let mut ctx = b.ctx(human());
    ctx.policy.requires = selector(&["net=internal"]);
    b.run_with(Command::Create(new_task()), ctx).unwrap();
    assert_eq!(b.task().requires.to_string(), "net=internal");
}

#[test]
fn a_create_with_too_many_requirements_is_refused() {
    let mut b = Board::new();
    let mut new = new_task();
    new.requires = Selector::parse((0..33).map(|n| format!("k{n}"))).unwrap();
    let err = b.run(Command::Create(new), human()).unwrap_err();
    assert_eq!(err.rule(), "invalid_input");
}

fn queued_requiring(texts: &[&str]) -> Board {
    let mut b = Board::new();
    let mut new = new_task();
    new.requires = selector(texts);
    b.run(Command::Create(new), human()).unwrap();
    b
}

#[test]
fn a_claim_whose_labels_miss_a_requirement_is_refused_naming_them() {
    let mut b = queued_requiring(&["gpu=true", "net=internal"]);
    let id = b.id;
    let claim = Command::Claim {
        target: ClaimTarget::Task { id },
    };
    // No labels on record: the safe default refuses.
    let err = b.run(claim.clone(), agent(WORKER)).unwrap_err();
    assert_eq!(
        err,
        Rejection::Requirements {
            unmet: vec!["gpu=true".into(), "net=internal".into()],
        }
    );
    assert_eq!(err.rule(), "claim.requirements");
    let mut ctx = b.ctx(agent(WORKER));
    ctx.labels = labels(&[("gpu", "true")]);
    let err = b.run_with(claim.clone(), ctx).unwrap_err();
    assert_eq!(
        err.to_string(),
        "the worker's labels do not meet the task's requirements: net=internal"
    );
    // Each refusal is a command_rejected, and the task is still queued.
    assert_eq!(b.state(), TaskState::Queued);
    assert_eq!(
        b.events
            .iter()
            .filter(|e| matches!(&e.kind, EventKind::CommandRejected { rule, .. } if rule == "claim.requirements"))
            .count(),
        2
    );

    let mut ctx = b.ctx(agent(WORKER));
    ctx.labels = labels(&[("gpu", "true"), ("net", "internal"), ("os", "linux")]);
    b.run_with(claim, ctx).unwrap();
    assert_eq!(b.state(), TaskState::Claimed);
}

#[test]
fn every_claim_target_checks_the_requirements() {
    let targets = |id| {
        [
            ClaimTarget::Task { id },
            ClaimTarget::Next {
                task_type: "release-notes.draft".into(),
            },
            ClaimTarget::Any {
                task_types: vec!["chore".into(), "release-notes.draft".into()],
            },
        ]
    };
    for target in targets(task_id(1)) {
        let mut b = queued_requiring(&["gpu"]);
        let err = b
            .run(
                Command::Claim {
                    target: target.clone(),
                },
                agent(WORKER),
            )
            .unwrap_err();
        assert_eq!(err.rule(), "claim.requirements", "{target:?}");
    }
    // A multi-type claim takes only a task of one of its types.
    let mut b = queued_requiring(&[]);
    let err = b
        .run(
            Command::Claim {
                target: ClaimTarget::Any {
                    task_types: vec!["chore".into()],
                },
            },
            agent(WORKER),
        )
        .unwrap_err();
    assert_eq!(err.rule(), "invalid_input");
}

#[test]
fn a_task_with_no_requirements_is_claimed_by_any_worker() {
    let mut b = queued_requiring(&[]);
    let id = b.id;
    b.run(
        Command::Claim {
            target: ClaimTarget::Task { id },
        },
        agent(WORKER),
    )
    .unwrap();
    assert_eq!(b.state(), TaskState::Claimed);
}

#[test]
fn plan_children_take_their_step_requirements_and_inherit_only_when_asked() {
    let mut run = Board::new();
    let mut new = new_task();
    new.requires = selector(&["net=internal"]);
    run.run(Command::Create(new), human()).unwrap();
    let mut run = run.task().clone();
    run.task_type = "release-notes.run".into();
    let limits = SpawnLimits {
        types: vec!["summarise-pr".into()],
        max_children: 3,
        max_depth: 1,
    };
    let plan = json!({ "children": [
        { "step": "plain", "type": "summarise-pr", "title": "a" },
        { "step": "gpu", "type": "summarise-pr", "title": "b", "requires": ["gpu"] },
        { "step": "inherit", "type": "summarise-pr", "title": "c",
          "requires": ["gpu"], "inherit_requires": true },
    ]});
    let mut n = 100;
    let children = plan_children(&run, &plan, &limits, 0, || {
        n += 1;
        task_id(n)
    })
    .unwrap();
    let requires: Vec<String> = children
        .iter()
        .map(|c| c.task.requires.to_string())
        .collect();
    assert_eq!(requires, ["", "gpu", "net=internal, gpu"]);

    // A bad requirement, or too many, refuses the plan.
    for step in [
        json!({ "step": "x", "type": "summarise-pr", "title": "x", "requires": ["gpu=="] }),
        json!({ "step": "x", "type": "summarise-pr", "title": "x",
                "requires": (0..33).map(|n| format!("k{n}")).collect::<Vec<_>>() }),
    ] {
        let err = plan_children(&run, &json!({ "children": [step] }), &limits, 0, || {
            task_id(1)
        })
        .unwrap_err();
        assert_eq!(err.rule(), "invalid_plan");
    }
}

/// Week 7, day 6: a type's `claim.max_concurrent` bounds its claims, after
/// the requirements, whichever way the claim came.
#[test]
fn a_claim_past_the_types_max_concurrent_is_refused() {
    let mut b = queued_requiring(&[]);
    let id = b.id;
    let claim = Command::Claim {
        target: ClaimTarget::Task { id },
    };
    let mut ctx = b.ctx(agent(WORKER));
    ctx.policy.max_concurrent = Some(2);
    ctx.held_of_type = 2;
    let err = b.run_with(claim.clone(), ctx).unwrap_err();
    assert_eq!(
        err,
        Rejection::Concurrency {
            task_type: b.task().task_type.clone(),
            max: 2,
        }
    );
    assert_eq!(err.rule(), "claim.max_concurrent");
    assert_eq!(b.state(), TaskState::Queued);

    // One under the limit, or no limit at all, and it goes through.
    let mut ctx = b.ctx(agent(WORKER));
    ctx.policy.max_concurrent = Some(2);
    ctx.held_of_type = 1;
    b.run_with(claim, ctx).unwrap();
    assert_eq!(b.state(), TaskState::Claimed);
}
