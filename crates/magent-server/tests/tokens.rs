//! Week 2 T1.2 and T1.3: tokens are stored as hashes, the first start
//! issues one admin token, and a token binds to its worker's actor.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use magent_core::{Actor, EventKind, TokenId, WorkerId};
use magent_policy::Scope;
use magent_server::{
    ADMIN_ACTOR_ID, App, Config, FakeClock, Principal, TOKEN_PREFIX, hash_token, load_dev_tokens,
    parse_dev_tokens,
};
use magent_store::NewEvent;
use sqlx::{Connection, SqliteConnection};
use tempfile::TempDir;
use time::OffsetDateTime;
use ulid::Ulid;

fn repo(path: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(path)
}

fn config(dir: &TempDir) -> Config {
    Config {
        database: dir.path().join("board.sqlite"),
        policies: repo("policies"),
        workers: Some(repo("fixtures/workers.dev.yaml")),
        tokens: Some(repo("fixtures/tokens.dev.yaml")),
    }
}

async fn open(dir: &TempDir) -> App {
    let clock = Arc::new(FakeClock::new(
        OffsetDateTime::from_unix_timestamp(1_796_700_000).unwrap(),
    ));
    App::open(&config(dir), clock).await.unwrap()
}

#[tokio::test]
async fn dev_tokens_bind_to_their_workers_actors() {
    let dir = tempfile::tempdir().unwrap();
    let app = open(&dir).await;
    let principal = |token: &str| {
        let app = app.clone();
        let token = token.to_owned();
        async move { app.authenticate(&token).await.unwrap() }
    };
    assert_eq!(
        principal("dev-human-gautier").await,
        Some(Principal {
            actor: Actor::Human {
                id: "gautier".to_owned(),
                worker: Some(WorkerId::from("gautier")),
            },
            scope: Scope::Worker,
        })
    );
    assert_eq!(
        principal("dev-agent-release-notes").await,
        Some(Principal {
            actor: Actor::Agent {
                worker: WorkerId::from("release-notes-agent"),
                version: "0.1.0".to_owned(),
            },
            scope: Scope::Worker,
        })
    );
    assert_eq!(
        principal("dev-connector-github").await,
        Some(Principal {
            actor: Actor::Connector {
                name: "github".to_owned(),
            },
            scope: Scope::Connector,
        })
    );
    assert_eq!(principal("unknown").await, None);
}

#[tokio::test]
async fn the_board_keeps_only_hashes_and_seeds_once() {
    let dir = tempfile::tempdir().unwrap();
    let app = open(&dir).await;
    let log = app.store().log().await.unwrap();
    // Three workers registered, three tokens issued, all as System.
    let names: Vec<_> = log.iter().map(|e| e.kind.name()).collect();
    assert_eq!(
        names.iter().filter(|n| **n == "worker_registered").count(),
        3
    );
    assert_eq!(
        names
            .iter()
            .filter(|n| **n == "worker_token_rotated")
            .count(),
        3
    );
    assert!(log.iter().all(|e| e.actor == Actor::System));
    app.store().close().await;

    // A restart registers and issues nothing new.
    let again = open(&dir).await;
    assert_eq!(again.store().log().await.unwrap().len(), log.len());
    again.store().close().await;

    // No secret in the tokens table or the log: only hashes, in the table.
    let url = format!("sqlite://{}", dir.path().join("board.sqlite").display());
    let mut conn = SqliteConnection::connect(&url).await.unwrap();
    let hashes: Vec<String> = sqlx::query_scalar("SELECT hash FROM tokens ORDER BY hash")
        .fetch_all(&mut conn)
        .await
        .unwrap();
    let dev = load_dev_tokens(repo("fixtures/tokens.dev.yaml")).unwrap();
    let mut expected: Vec<String> = dev.iter().map(|t| hash_token(&t.token)).collect();
    expected.sort();
    assert_eq!(hashes, expected);
    let dump: Vec<String> = sqlx::query_scalar(
        "SELECT payload || actor FROM events UNION ALL SELECT id || hash FROM tokens",
    )
    .fetch_all(&mut conn)
    .await
    .unwrap();
    for token in &dev {
        assert!(dump.iter().all(|row| !row.contains(&token.token)));
    }
}

#[tokio::test]
async fn the_first_start_issues_one_admin_token() {
    let dir = tempfile::tempdir().unwrap();
    let app = open(&dir).await;
    let token = app.bootstrap_admin().await.unwrap().expect("first start");
    assert!(token.starts_with(TOKEN_PREFIX));
    assert_eq!(app.bootstrap_admin().await.unwrap(), None, "second call");
    assert_eq!(
        app.authenticate(&token).await.unwrap(),
        Some(Principal {
            actor: Actor::human(ADMIN_ACTOR_ID),
            scope: Scope::Admin,
        })
    );
    app.store().close().await;
    let again = open(&dir).await;
    assert_eq!(again.bootstrap_admin().await.unwrap(), None, "restart");
    assert!(again.authenticate(&token).await.unwrap().is_some());
}

#[tokio::test]
async fn a_rotated_token_stops_working() {
    let dir = tempfile::tempdir().unwrap();
    let app = open(&dir).await;
    let id = WorkerId::from("release-notes-agent");
    let worker = app.store().worker(&id).await.unwrap().unwrap();
    let event = NewEvent {
        id: Ulid::generate(),
        at: OffsetDateTime::from_unix_timestamp(1_796_700_100).unwrap(),
        actor: Actor::System,
        kind: EventKind::WorkerTokenRotated {
            token: TokenId(Ulid::generate()),
        },
    };
    app.store()
        .append_worker(
            &id,
            Some(&worker),
            vec![event],
            Some(&hash_token("new-one")),
        )
        .await
        .unwrap();
    assert_eq!(
        app.authenticate("dev-agent-release-notes").await.unwrap(),
        None
    );
    assert!(app.authenticate("new-one").await.unwrap().is_some());
}

#[test]
fn bad_dev_token_files_are_refused() {
    let cases = [
        (
            "tokens:\n  - {token: t, worker: a}\n  - {token: t, worker: b}\n",
            "twice",
        ),
        (
            "tokens:\n  - {token: t, worker: a}\n  - {token: u, worker: a}\n",
            "already has a token",
        ),
        ("tokens:\n  - {token: '', worker: a}\n", "non-empty"),
        ("tokens:\n  - {token: 'a b', worker: a}\n", "no spaces"),
        (
            "tokens:\n  - {token: t, actor: {kind: human, id: a}}\n",
            "actor",
        ),
        ("tokens:\n  - {token: t, worker: a, extra: 1}\n", "extra"),
    ];
    for (text, expected) in cases {
        let err = parse_dev_tokens(text).unwrap_err();
        assert!(err.contains(expected), "{expected}: {err}");
    }
    let err = load_dev_tokens("no/such/tokens.yaml").unwrap_err();
    assert!(err.to_string().contains("tokens.yaml"), "{err}");
}

#[tokio::test]
async fn a_token_for_an_unregistered_worker_stops_startup() {
    let dir = tempfile::tempdir().unwrap();
    let tokens = dir.path().join("tokens.yaml");
    std::fs::write(&tokens, "tokens:\n  - {token: t, worker: nobody}\n").unwrap();
    let config = Config {
        tokens: Some(tokens),
        ..config(&dir)
    };
    let clock = Arc::new(FakeClock::new(OffsetDateTime::UNIX_EPOCH));
    let err = App::open(&config, clock).await.unwrap_err();
    assert!(err.to_string().contains("nobody"), "{err}");
}
