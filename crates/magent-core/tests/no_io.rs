//! T1.3: magent-core stays pure. Its sources may not reach for the file
//! system, the network, processes, threads, the clock or an async runtime.

use std::fs;
use std::path::{Path, PathBuf};

const FORBIDDEN: [&str; 14] = [
    "std::fs",
    "std::net",
    "std::process",
    "std::thread",
    "std::env",
    "SystemTime",
    "OffsetDateTime::now",
    "tokio",
    "sqlx",
    "Ulid::new",
    "Ulid::generate",
    "Ulid::with_source",
    "rand::",
    "Instant::now",
];

/// Every `.rs` file under `dir`, subdirectories included.
fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

#[test]
fn core_sources_do_no_io() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    rust_files(&src, &mut files);
    for path in &files {
        let text = fs::read_to_string(path).unwrap();
        for word in FORBIDDEN {
            assert!(!text.contains(word), "{} uses {word}", path.display());
        }
    }
    assert!(
        files.len() >= 6,
        "expected the core modules, found {} files",
        files.len()
    );
}

#[test]
fn core_depends_on_no_io_crates() {
    let manifest =
        fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml")).unwrap();
    for name in [
        "tokio",
        "sqlx",
        "axum",
        "reqwest",
        "magent-store",
        "magent-server",
    ] {
        assert!(
            !manifest.contains(name),
            "magent-core must not depend on {name}"
        );
    }
}
