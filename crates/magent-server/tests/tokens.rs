//! Week 2 T1.2, T1.3 and T2.1: tokens are stored as hashes, the first
//! start issues one admin token, registration issues a worker its token
//! once, and a token binds to its worker's actor.

mod common;

use std::sync::Arc;

use common::{AGENT, register_workers, repo};
use magent_core::{Actor, Command, WorkerId};
use magent_policy::Scope;
use magent_server::{ADMIN_ACTOR_ID, App, Config, FakeClock, Outcome, Principal, TOKEN_PREFIX};
use sqlx::{Connection, SqliteConnection};
use tempfile::TempDir;
use time::OffsetDateTime;

fn config(dir: &TempDir) -> Config {
    Config {
        database: dir.path().join("board.sqlite"),
        data_dir: dir.path().join("board.data"),
        admins: Vec::new(),
        policies: repo("policies"),
        pools: None,
    }
}

async fn open(dir: &TempDir) -> App {
    let clock = Arc::new(FakeClock::new(
        OffsetDateTime::from_unix_timestamp(1_796_700_000).unwrap(),
    ));
    App::open(&config(dir), clock).await.unwrap()
}

#[tokio::test]
async fn registered_tokens_bind_to_their_workers_actors() {
    let dir = tempfile::tempdir().unwrap();
    let app = open(&dir).await;
    let tokens = register_workers(&app).await;
    for token in [&tokens.agent, &tokens.human, &tokens.connector] {
        assert!(token.starts_with(TOKEN_PREFIX), "{token}");
        assert_eq!(token.len(), TOKEN_PREFIX.len() + 64);
    }
    let principal = |token: &str| {
        let app = app.clone();
        let token = token.to_owned();
        async move { app.authenticate(&token).await.unwrap() }
    };
    assert_eq!(
        principal(&tokens.human).await,
        Some(Principal {
            actor: Actor::Human {
                id: "gautier".to_owned(),
                worker: Some(WorkerId::from("gautier")),
            },
            scope: Scope::Worker,
        })
    );
    assert_eq!(
        principal(&tokens.agent).await,
        Some(Principal {
            actor: Actor::Agent {
                worker: WorkerId::from(AGENT),
                version: "0.1.0".to_owned(),
            },
            scope: Scope::Worker,
        })
    );
    assert_eq!(
        principal(&tokens.connector).await,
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
async fn the_board_keeps_only_hashes() {
    let dir = tempfile::tempdir().unwrap();
    let app = open(&dir).await;
    let admin = app.bootstrap_admin().await.unwrap().expect("first start");
    let tokens = register_workers(&app).await;
    let log = app.store().log().await.unwrap();
    // Three workers registered, three tokens issued, all by the admin.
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
    assert!(
        log.iter()
            .filter(|e| e.worker_id.is_some())
            .all(|e| e.actor == Actor::human(ADMIN_ACTOR_ID))
    );
    app.store().close().await;

    // A restart registers and issues nothing: there is no fixture to read,
    // and the policies were seeded on the first start.
    let again = open(&dir).await;
    assert_eq!(again.store().log().await.unwrap().len(), log.len());
    again.store().close().await;

    // No secret in the tokens table or the log: only hashes, in the table.
    let url = format!("sqlite://{}", dir.path().join("board.sqlite").display());
    let mut conn = SqliteConnection::connect(&url).await.unwrap();
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM tokens")
        .fetch_one(&mut conn)
        .await
        .unwrap();
    assert_eq!(count, 4, "one admin token and three worker tokens");
    let dump: Vec<String> = sqlx::query_scalar(
        "SELECT payload || actor FROM events UNION ALL SELECT id || hash FROM tokens",
    )
    .fetch_all(&mut conn)
    .await
    .unwrap();
    for token in [&admin, &tokens.agent, &tokens.human, &tokens.connector] {
        assert!(dump.iter().all(|row| !row.contains(token.as_str())));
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
        Some(Principal::admin())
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
    let tokens = register_workers(&app).await;
    let rotate = Command::RotateToken {
        worker: WorkerId::from(AGENT),
    };
    let fresh = match app.handle_as(Principal::admin(), rotate).await.unwrap() {
        Outcome::WorkerAccepted {
            token: Some(token),
            worker,
            ..
        } => {
            assert_eq!(worker.revision, 3, "registered, issued, rotated");
            token
        }
        other => panic!("{other:?}"),
    };
    assert_ne!(fresh, tokens.agent);
    assert_eq!(app.authenticate(&tokens.agent).await.unwrap(), None);
    assert!(app.authenticate(&fresh).await.unwrap().is_some());
    // The other workers' tokens are untouched.
    assert!(app.authenticate(&tokens.human).await.unwrap().is_some());
}
