//! T1.3: magent-core stays pure. Its sources may not reach for the file
//! system, the network, processes, threads, the clock or an async runtime.

use std::fs;
use std::path::Path;

const FORBIDDEN: [&str; 9] = [
    "std::fs",
    "std::net",
    "std::process",
    "std::thread",
    "std::env",
    "SystemTime",
    "OffsetDateTime::now",
    "tokio",
    "sqlx",
];

#[test]
fn core_sources_do_no_io() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut checked = 0;
    for entry in fs::read_dir(&src).unwrap() {
        let path = entry.unwrap().path();
        let text = fs::read_to_string(&path).unwrap();
        for word in FORBIDDEN {
            assert!(!text.contains(word), "{} uses {word}", path.display());
        }
        checked += 1;
    }
    assert!(
        checked >= 6,
        "expected the core modules, found {checked} files"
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
