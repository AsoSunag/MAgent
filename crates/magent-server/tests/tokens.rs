//! The dev tokens file: each bearer token maps to one actor, never System.

use std::path::Path;

use magent_core::{Actor, WorkerId};
use magent_server::Tokens;

#[test]
fn the_dev_fixture_loads() {
    let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/tokens.dev.yaml");
    let tokens = Tokens::load(file).unwrap();
    assert_eq!(
        tokens.actor("dev-human-gautier"),
        Some(&Actor::Human {
            id: "gautier".to_owned()
        })
    );
    assert_eq!(
        tokens.actor("dev-agent-release-notes"),
        Some(&Actor::Agent {
            worker: WorkerId::from("release-notes-agent"),
            version: "0.1.0".to_owned(),
        })
    );
    assert_eq!(tokens.actor("unknown"), None);
}

#[test]
fn bad_token_files_are_refused() {
    let cases = [
        (
            "tokens:\n  - token: t\n    actor: { kind: system }\n",
            "system",
        ),
        (
            "tokens:\n  - token: t\n    actor: { kind: human, id: a }\n  - token: t\n    actor: { kind: human, id: b }\n",
            "twice",
        ),
        (
            "tokens:\n  - token: ''\n    actor: { kind: human, id: a }\n",
            "non-empty",
        ),
        (
            "tokens:\n  - token: 'a b'\n    actor: { kind: human, id: a }\n",
            "no spaces",
        ),
        (
            "tokens:\n  - token: t\n    actor: { kind: robot }\n",
            "robot",
        ),
        (
            "tokens:\n  - token: t\n    actor: { kind: human, id: a }\n    extra: 1\n",
            "extra",
        ),
    ];
    for (text, expected) in cases {
        let err = Tokens::parse(text).unwrap_err();
        assert!(err.contains(expected), "{expected}: {err}");
    }
}

#[test]
fn a_missing_file_names_itself() {
    let err = Tokens::load("no/such/tokens.yaml").unwrap_err();
    assert!(err.to_string().contains("tokens.yaml"), "{err}");
}
