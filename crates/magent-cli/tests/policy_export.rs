//! Week 6, design decision 16: `board policy export` writes the policies the
//! board's log holds back as policy files, and loading those files gives
//! the same policies.

use std::path::{Path, PathBuf};
use std::process::{Command as Process, Output};
use std::sync::Arc;

use magent_core::{Actor, Autonomy, EventKind};
use magent_policy::PolicySet;
use magent_server::{App, Config, SystemClock};
use magent_store::NewEvent;
use ulid::Ulid;

const BOARD: &str = env!("CARGO_BIN_EXE_board");

fn board(args: &[&str]) -> Output {
    let out = Process::new(BOARD).args(args).output().unwrap();
    assert!(
        out.status.success(),
        "board {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    out
}

fn repo(path: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(path)
}

/// A board seeded from the repository's policies, with translate moved
/// down a rung on the board, then closed.
async fn seeded_board(dir: &Path) -> PathBuf {
    let db = dir.join("board.sqlite");
    let config = Config {
        database: db.clone(),
        data_dir: dir.join("board.data"),
        admins: Vec::new(),
        policies: repo("policies"),
        pools: None,
    };
    let app = App::open(&config, Arc::new(SystemClock)).await.unwrap();
    let translate = app.store().policy("translate").await.unwrap().unwrap();
    app.store()
        .append_policy(
            "translate",
            Some(&translate),
            vec![NewEvent {
                id: Ulid::generate(),
                at: app.now(),
                actor: Actor::human("gautier"),
                kind: EventKind::AutonomyChanged {
                    from: Autonomy::L3,
                    to: Autonomy::L2,
                    reason: "a bad translation slipped through".to_owned(),
                    channel: "cli".to_owned(),
                    evidence: None,
                },
            }],
        )
        .await
        .unwrap();
    app.store().close().await;
    db
}

#[tokio::test]
async fn export_writes_what_the_log_holds_and_loads_back_the_same() {
    let dir = tempfile::tempdir().unwrap();
    let db = seeded_board(dir.path()).await;
    let out_dir = dir.path().join("exported");
    let (db_arg, out_arg) = (db.to_str().unwrap(), out_dir.to_str().unwrap());

    let first = board(&["policy", "export", "--db", db_arg, "--dir", out_arg]);
    let stdout = String::from_utf8_lossy(&first.stdout);
    assert!(stdout.contains("created"), "{stdout}");

    // The exported files load, and each is the board's policy exactly.
    let exported = PolicySet::load_dir(&out_dir).unwrap();
    let files = PolicySet::load_dir(repo("policies")).unwrap();
    assert_eq!(
        exported.task_types().collect::<Vec<_>>(),
        files.task_types().collect::<Vec<_>>()
    );
    for policy in exported.iter() {
        let original = files.get(policy.task_type()).unwrap();
        if policy.task_type() == "translate" {
            // The rung the board moved it to, and no review sample below L3.
            assert_eq!(policy.autonomy(), Autonomy::L2);
            let mut expected = original.doc().clone();
            expected["autonomy"] = "L2".into();
            expected.as_object_mut().unwrap().remove("review");
            assert_eq!(policy.doc(), &expected);
        } else {
            assert_eq!(policy.doc(), original.doc(), "{}", policy.task_type());
        }
    }
    let translate = std::fs::read_to_string(out_dir.join("translate.yaml")).unwrap();
    assert!(
        translate.starts_with("# Exported from the board's event log"),
        "{translate}"
    );

    // A second export finds nothing to change.
    let second = board(&["policy", "export", "--db", db_arg, "--dir", out_arg]);
    let stdout = String::from_utf8_lossy(&second.stdout);
    assert!(
        stdout.lines().all(|l| l.starts_with("unchanged")),
        "{stdout}"
    );

    // One type to stdout.
    let one = board(&[
        "policy", "export", "--db", db_arg, "--dir", "-", "--type", "chore",
    ]);
    let yaml = String::from_utf8_lossy(&one.stdout);
    assert!(yaml.contains("type: chore"), "{yaml}");
    assert!(!yaml.contains("---"), "{yaml}");

    // A type the board does not have is an error, not an empty export.
    let missing = Process::new(BOARD)
        .args([
            "policy", "export", "--db", db_arg, "--dir", "-", "--type", "nope",
        ])
        .output()
        .unwrap();
    assert!(!missing.status.success());
}
