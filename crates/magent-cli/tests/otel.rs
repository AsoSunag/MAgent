//! Week 6, design decision 14: `board serve` with tracing on, on a machine
//! with no system certificates, as in the board's slim image under Compose's
//! `--profile otel`.

use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};

const BOARD: &str = env!("CARGO_BIN_EXE_board");

/// A plain `http://` collector needs no TLS root: the board must start, not
/// fail to build the exporter's HTTP client. Nothing listens at the
/// endpoint; spans are sent in batches, after startup.
#[test]
fn a_plain_http_collector_needs_no_system_certificates() {
    let dir = tempfile::tempdir().unwrap();
    let certs = dir.path().join("certs");
    std::fs::create_dir(&certs).unwrap();
    let no_roots = dir.path().join("no-roots.pem");
    std::fs::write(&no_roots, "").unwrap();
    let mut child = Command::new(BOARD)
        .arg("serve")
        .arg("--db")
        .arg(dir.path().join("board.sqlite"))
        .arg("--policies")
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/../../policies"))
        .arg("--admin-token-file")
        .arg(dir.path().join("admin.token"))
        .args(["--addr", "127.0.0.1:0"])
        // Where rustls looks for the system's roots on Linux: nothing there.
        .env("SSL_CERT_FILE", &no_roots)
        .env("SSL_CERT_DIR", &certs)
        .env("OTEL_EXPORTER_OTLP_ENDPOINT", "http://127.0.0.1:9")
        .env_remove("OTEL_EXPORTER_OTLP_TRACES_ENDPOINT")
        .env("RUST_LOG", "warn")
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut said = Vec::new();
    for line in BufReader::new(child.stderr.take().unwrap()).lines() {
        let line = line.unwrap();
        let serving = line.starts_with("board: serving ");
        said.push(line);
        if serving {
            break;
        }
    }
    child.kill().ok();
    child.wait().ok();
    assert!(
        said.iter()
            .any(|l| l.contains("exporting traces over OTLP")),
        "{said:#?}"
    );
    assert!(
        said.iter().any(|l| l.starts_with("board: serving ")),
        "the board did not start: {said:#?}"
    );
}
