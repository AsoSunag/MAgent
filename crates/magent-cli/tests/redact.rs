//! Week 2, T6.2: `planted_secrets_are_redacted`. The fixture is a Claude
//! Code transcript (JSON lines) with a secret of every format the plan
//! lists planted in it; `board transcript redact` must print it back with
//! none of them left, still valid JSON lines, and the ordinary text intact.
//!
//! The secrets are fake and built here from pieces, so the repository holds
//! nothing a secret scanner would flag.

use std::path::Path;

use assert_cmd::Command;
use serde_json::Value;

const BOARD: &str = env!("CARGO_BIN_EXE_board");

/// The environment variable whose value is planted, as a person's shell
/// would hold it.
const ENV_NAME: &str = "PLANTED_SERVICE_TOKEN";

/// (placeholder, fake secret)
fn planted() -> Vec<(&'static str, String)> {
    let hex64 = "0123456789abcdef".repeat(4);
    vec![
        (
            "ANTHROPIC",
            [
                "sk-",
                "ant-api03-",
                "Q2x1ZGVTZWNyZXRLZXlGb3JUZXN0aW5nT25seQ-AA",
            ]
            .concat(),
        ),
        (
            "GITHUB_CLASSIC",
            ["gh", "p_", "R4nd0mT0k3nF0rT3st1ngPurp0s3sOnly42"].concat(),
        ),
        (
            "GITHUB_FINE",
            [
                "github_",
                "pat_",
                "11AAAAAAA0abcdefghijklm_NOPQRSTUVWXYZ0123456789abcdef",
            ]
            .concat(),
        ),
        (
            "BEARER",
            [
                "eyJhbGciOiJIUzI1NiJ9",
                ".eyJzdWIiOiJnYXV0aWVyIn0",
                ".c2lnbmF0dXJl",
            ]
            .concat(),
        ),
        ("AWS_ID", ["AK", "IA", "ZXCVBNMASDFGHJKL"].concat()),
        (
            "AWS_SECRET",
            ["wJalrXUtnFEMI/K7MDENG", "/bPxRfiCYzEXAMPLEKEY"].concat(),
        ),
        ("BOARD_ADMIN", format!("mgt_{hex64}")),
        ("BOARD_UPLOAD", format!("mgu_{hex64}")),
        ("SLACK", ["xo", "xb-", "2048-4096-AbCdEfGhIjKl"].concat()),
        ("DB_PASSWORD", "correct-horse-battery-staple".to_owned()),
        ("CLIENT_SECRET", "cs-live-9fQ2Lr7Xw".to_owned()),
        ("URL_PASSWORD", "hunter2hunter2".to_owned()),
        (
            "PRIVATE_KEY_BODY",
            ["b3BlbnNzaC1rZXktdjEAAAAA", "BG5vbmUAAAAEbm9uZQAAAA"].concat(),
        ),
        ("ENV_VALUE", "plain-env-value-1234".to_owned()),
        ("ENTROPY", "q8Zt2LmX9vR4pK7wN3bY6cH1sD5fG0jA".to_owned()),
    ]
}

fn fixture(dir: &Path) -> std::path::PathBuf {
    let template = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/planted_secrets.jsonl"),
    )
    .unwrap();
    let mut text = template;
    for (placeholder, secret) in planted() {
        let marker = format!("{{{{{placeholder}}}}}");
        assert!(text.contains(&marker), "the fixture plants {placeholder}");
        text = text.replace(&marker, &secret);
    }
    assert!(!text.contains("{{"), "every placeholder is filled");
    let file = dir.join("session.jsonl");
    std::fs::write(&file, text).unwrap();
    file
}

#[test]
fn planted_secrets_are_redacted() {
    let dir = tempfile::tempdir().unwrap();
    let file = fixture(dir.path());
    let env_value = planted()
        .into_iter()
        .find(|(name, _)| *name == "ENV_VALUE")
        .unwrap()
        .1;

    let out = Command::new(BOARD)
        .args(["transcript", "redact"])
        .arg(&file)
        .env(ENV_NAME, &env_value)
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).unwrap();
    let stderr = String::from_utf8_lossy(&out.get_output().stderr).into_owned();

    // Not one planted secret is left.
    for (name, secret) in planted() {
        assert!(!stdout.contains(&secret), "{name} survived: {stdout}");
    }
    // Still JSON lines, one per input line.
    let lines: Vec<Value> = stdout
        .lines()
        .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("{e}: {l}")))
        .collect();
    assert_eq!(lines.len(), 9);
    // Every format left its marker.
    for kind in [
        "anthropic",
        "github",
        "bearer",
        "aws",
        "board",
        "slack",
        "assignment",
        "url_password",
        "private_key",
        "env",
        "entropy",
    ] {
        assert!(
            stdout.contains(&format!("[REDACTED:{kind}]")),
            "no {kind} marker: {stdout}"
        );
    }
    // Ordinary text and token counts stay.
    for kept in [
        "00283b7c1f2e3d4c5b6a79881726354433221100",
        "01KC9ZQ7H3M2N4P5R6S7T8V9W0",
        "crates/magent-cli/src/redact.rs",
        "human_rejects_with_feedback_then_approves_through_the_binary",
        "4f0c2b1e-9a7d-4c11-8f3e-1d2c3b4a5f60",
        "\"output_tokens\":120",
        "AsoSunag/MAgent",
    ] {
        assert!(stdout.contains(kept), "{kept} was redacted: {stdout}");
    }
    assert!(stderr.contains(ENV_NAME), "{stderr}");
    assert!(stderr.contains("redactions"), "{stderr}");
}

/// Fails closed: a transcript that is not UTF-8 text is not redacted, so
/// nothing is printed (or, for `attach` and `hook`, sent).
#[test]
fn a_transcript_that_is_not_text_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("binary.jsonl");
    std::fs::write(&file, [0xff, 0xfe, 0x00, 0x41]).unwrap();
    let out = Command::new(BOARD)
        .args(["transcript", "redact"])
        .arg(&file)
        .assert()
        .failure();
    assert!(out.get_output().stdout.is_empty());
    assert!(String::from_utf8_lossy(&out.get_output().stderr).contains("not UTF-8"));
}

/// Week 4, T2.1: `redact_cli_masks_planted_tokens`. `board redact` masks a
/// demo result piped through it: board, GitHub and Anthropic tokens and a
/// secret environment value go; the rest, line endings and accents
/// included, comes back byte for byte.
#[test]
fn redact_cli_masks_planted_tokens() {
    let admin = format!("mgt_{}", "0123456789abcdef".repeat(4));
    let github = ["gh", "p_", "R4nd0mT0k3nF0rT3st1ngPurp0s3sOnly42"].concat();
    let anthropic = [
        "sk-",
        "ant-api03-",
        "Q2x1ZGVTZWNyZXRLZXlGb3JUZXN0aW5nT25seQ-AA",
    ]
    .concat();
    let env_value = "plain-env-value-1234";
    let text = format!(
        "# Notes de version v0.2..v0.3\r\n\r\n- #17 Réclamer est plus rapide ({admin})\r\n\
         - #18 git push with {github}\r\n- #19 key {anthropic} and {env_value}\r\n\
         - commit 00283b7c1f2e3d4c5b6a79881726354433221100\r\n"
    );

    let out = Command::new(BOARD)
        .arg("redact")
        .env(ENV_NAME, env_value)
        .write_stdin(text.clone())
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).unwrap();
    for secret in [&admin, &github, &anthropic, &env_value.to_owned()] {
        assert!(
            !stdout.contains(secret.as_str()),
            "{secret} survived: {stdout}"
        );
    }
    for kind in ["board", "github", "anthropic", "env"] {
        assert!(stdout.contains(&format!("[REDACTED:{kind}]")), "{stdout}");
    }
    let expected = text
        .replace(&admin, "[REDACTED:board]")
        .replace(&github, "[REDACTED:github]")
        .replace(&anthropic, "[REDACTED:anthropic]")
        .replace(env_value, "[REDACTED:env]");
    assert_eq!(stdout, expected);
    // Quiet by default, so a script can pipe through it.
    assert!(out.get_output().stderr.is_empty());

    // With --summary, the counts go to stderr.
    let out = Command::new(BOARD)
        .args(["redact", "--summary"])
        .write_stdin(format!("token {admin}\n"))
        .assert()
        .success();
    assert_eq!(
        String::from_utf8_lossy(&out.get_output().stdout),
        "token [REDACTED:board]\n"
    );
    assert!(String::from_utf8_lossy(&out.get_output().stderr).contains("1 (1 board) redactions"));

    // Text with nothing secret passes unchanged.
    Command::new(BOARD)
        .arg("redact")
        .write_stdin("nothing to hide\n")
        .assert()
        .success()
        .stdout("nothing to hide\n");

    // Fails closed: input that is not UTF-8 prints nothing.
    let out = Command::new(BOARD)
        .arg("redact")
        .write_stdin(vec![0xff, 0xfe, 0x00, 0x41])
        .assert()
        .failure();
    assert!(out.get_output().stdout.is_empty());
    assert!(String::from_utf8_lossy(&out.get_output().stderr).contains("not UTF-8"));
}
