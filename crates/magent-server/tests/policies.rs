//! Week 6, design decision 16: the policy files seed a new board, and from
//! then on the board runs on the policies its log holds.

mod common;

use std::path::Path;
use std::sync::Arc;

use common::repo;
use magent_core::{Actor, Autonomy, EventKind};
use magent_policy::PolicySet;
use magent_server::{App, Config, FakeClock};
use magent_store::NewEvent;
use tempfile::TempDir;
use time::OffsetDateTime;
use ulid::Ulid;

/// A copy of the repository's policies, so a test can change a file.
fn copy_policies(dir: &TempDir) -> std::path::PathBuf {
    let to = dir.path().join("policies");
    std::fs::create_dir(&to).unwrap();
    for entry in std::fs::read_dir(repo("policies")).unwrap() {
        let path = entry.unwrap().path();
        std::fs::copy(&path, to.join(path.file_name().unwrap())).unwrap();
    }
    to
}

async fn open(dir: &TempDir, policies: &Path) -> App {
    let clock = Arc::new(FakeClock::new(
        OffsetDateTime::from_unix_timestamp(1_796_700_000).unwrap(),
    ));
    let config = Config {
        database: dir.path().join("board.sqlite"),
        data_dir: dir.path().join("board.data"),
        admins: Vec::new(),
        policies: policies.to_path_buf(),
        pools: None,
    };
    App::open(&config, clock).await.unwrap()
}

#[tokio::test]
async fn the_files_seed_a_new_board_once() {
    let dir = tempfile::tempdir().unwrap();
    let policies = copy_policies(&dir);
    let files = PolicySet::load_dir(&policies).unwrap();
    let app = open(&dir, &policies).await;

    // One policy_created per file, by the system, naming its file.
    let log = app.store().log().await.unwrap();
    assert_eq!(log.len(), files.len());
    for event in &log {
        let task_type = event.policy.as_deref().expect("a policy event");
        let EventKind::PolicyCreated { policy, source, .. } = &event.kind else {
            panic!("{event:?}");
        };
        assert_eq!(event.actor, Actor::System);
        assert_eq!(policy, files.get(task_type).unwrap().doc());
        assert_eq!(
            source.as_deref(),
            Some(
                policies
                    .join(format!("{task_type}.yaml"))
                    .display()
                    .to_string()
            )
            .as_deref()
        );
    }
    assert!(app.startup_notes()[0].starts_with(&format!("seeded {} task type(s)", files.len())));
    // The board runs on the log's policies: the same set as the files.
    let set = app.policies();
    let served: Vec<_> = set.task_types().collect();
    assert_eq!(served, files.task_types().collect::<Vec<_>>());
    for policy in app.policies().iter() {
        assert_eq!(policy.doc(), files.get(policy.task_type()).unwrap().doc());
    }
    app.store().close().await;

    // A restart writes nothing and has nothing to say.
    let again = open(&dir, &policies).await;
    assert_eq!(again.store().log().await.unwrap().len(), log.len());
    assert!(
        again.startup_notes().is_empty(),
        "{:?}",
        again.startup_notes()
    );
    again.store().close().await;
}

#[tokio::test]
async fn the_log_wins_over_a_changed_file_and_says_so() {
    let dir = tempfile::tempdir().unwrap();
    let policies = copy_policies(&dir);
    let app = open(&dir, &policies).await;
    // A person moves release-notes.draft up a rung on the board (day 2's
    // route; here, the event it writes).
    let draft = app
        .store()
        .policy("release-notes.draft")
        .await
        .unwrap()
        .unwrap();
    app.store()
        .append_policy(
            "release-notes.draft",
            Some(&draft),
            vec![NewEvent {
                id: Ulid::generate(),
                at: app.now(),
                actor: Actor::human("gautier"),
                kind: EventKind::AutonomyChanged {
                    from: Autonomy::L2,
                    to: Autonomy::L3,
                    reason: "every draft approved".to_owned(),
                    channel: "cli".to_owned(),
                    evidence: None,
                },
            }],
        )
        .await
        .unwrap();
    app.store().close().await;

    // The file still says L2: the board keeps L3 and names the file.
    let again = open(&dir, &policies).await;
    let served = again.policies();
    let policy = served.get("release-notes.draft").unwrap();
    assert_eq!(policy.autonomy(), Autonomy::L3);
    let notes = again.startup_notes();
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(
        notes[0].contains("release-notes.draft.yaml"),
        "{}",
        notes[0]
    );
    assert!(
        notes[0].contains("L2 in the file, L3 on the board"),
        "{}",
        notes[0]
    );

    // Editing a file changes nothing on a board that has the type either.
    let chore = policies.join("chore.yaml");
    let text = std::fs::read_to_string(&chore).unwrap();
    std::fs::write(
        &chore,
        text.replace("lease_seconds: 600", "lease_seconds: 900"),
    )
    .unwrap();
    again.store().close().await;
    let third = open(&dir, &policies).await;
    assert_eq!(third.policies().get("chore").unwrap().lease_seconds(), 600);
    assert!(
        third
            .startup_notes()
            .iter()
            .any(|n| n.contains("chore.yaml") && n.contains("other keys differ")),
        "{:?}",
        third.startup_notes()
    );
    third.store().close().await;
}

#[tokio::test]
async fn a_new_file_joins_a_running_board_on_its_next_start() {
    let dir = tempfile::tempdir().unwrap();
    let policies = copy_policies(&dir);
    let app = open(&dir, &policies).await;
    assert!(app.policies().get("lint").is_none());
    app.store().close().await;

    std::fs::write(
        policies.join("lint.yaml"),
        "type: lint\nautonomy: L0\ncreate: { kinds: [human] }\nclaim: { kinds: [human] }\n\
         lease_seconds: 60\ninput_schema: { type: object }\n",
    )
    .unwrap();
    let again = open(&dir, &policies).await;
    assert_eq!(
        again.policies().get("lint").unwrap().autonomy(),
        Autonomy::L0
    );
    assert_eq!(again.startup_notes().len(), 1);
    assert!(again.startup_notes()[0].contains("lint"));

    // A type that leaves the files stays on the board: the log holds it.
    std::fs::remove_file(policies.join("lint.yaml")).unwrap();
    again.store().close().await;
    let third = open(&dir, &policies).await;
    assert!(third.policies().get("lint").is_some());
    third.store().close().await;
}
