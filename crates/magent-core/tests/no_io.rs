//! T1.3: magent-core stays pure. Its sources may not reach for the file
//! system, the network, processes, threads, the clock or an async runtime.

use std::fs;
use std::path::{Path, PathBuf};

/// Modules of `std` that do I/O. A source may not name them, whether as a
/// plain path (`std::fs::read`) or inside a grouped import
/// (`use std::{fs, net::TcpStream};`).
const FORBIDDEN_MODULES: [&str; 5] = [
    "std::fs",
    "std::net",
    "std::process",
    "std::thread",
    "std::env",
];

/// Words that may not appear anywhere in a core source.
const FORBIDDEN_WORDS: [&str; 9] = [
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

/// Collapse the whitespace that may sit inside a path or a use tree, so
/// `std :: { fs , net }` reads as `std::{fs,net}`. Other runs of whitespace
/// become one space, which keeps `fs as f` apart.
fn normalise(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut pending_space = false;
    for c in text.chars() {
        if c.is_whitespace() {
            pending_space = true;
            continue;
        }
        let tight = |c: char| matches!(c, ':' | '{' | '}' | ',' | ';');
        if pending_space && !out.is_empty() && !tight(c) && !out.ends_with(tight) {
            out.push(' ');
        }
        pending_space = false;
        out.push(c);
    }
    out
}

/// Split `a,b::{c,d},e` at its top-level commas.
fn split_top_level(list: &str) -> Vec<&str> {
    let mut items = Vec::new();
    let (mut depth, mut start) = (0usize, 0usize);
    for (i, c) in list.char_indices() {
        match c {
            '{' => depth += 1,
            '}' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                items.push(&list[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    items.push(&list[start..]);
    items.into_iter().filter(|s| !s.is_empty()).collect()
}

/// Expand a use tree into the flat paths it imports:
/// `std::{fs,net::{TcpStream}}` gives `std::fs` and `std::net::TcpStream`.
fn expand(tree: &str) -> Vec<String> {
    let tree = tree.trim_start_matches("::");
    let Some(open) = tree.find('{') else {
        return vec![tree.to_owned()];
    };
    let Some(close) = tree.rfind('}').filter(|&close| close > open) else {
        return vec![tree.to_owned()];
    };
    let prefix = &tree[..open];
    split_top_level(&tree[open + 1..close])
        .into_iter()
        .flat_map(expand)
        .map(|path| match path.as_str() {
            // `use std::{self}` imports the prefix itself.
            "self" => prefix.trim_end_matches("::").to_owned(),
            _ => format!("{prefix}{path}"),
        })
        .collect()
}

/// The trees of every `use` item in a normalised source.
fn use_trees(text: &str) -> Vec<&str> {
    let mut trees = Vec::new();
    let mut rest = text;
    let ident = |c: char| c.is_alphanumeric() || c == '_';
    while let Some(at) = rest.find("use") {
        let before = rest[..at].chars().next_back();
        let after = &rest[at + 3..];
        // The keyword alone: not `reuse`, not `user`.
        if before.is_some_and(ident) || after.chars().next().is_some_and(ident) {
            rest = after;
            continue;
        }
        let end = after.find(';').unwrap_or(after.len());
        trees.push(after[..end].trim());
        rest = &after[end..];
    }
    trees
}

/// Whether `path` is `module` or something inside it.
fn names_module(path: &str, module: &str) -> bool {
    path.strip_prefix(module)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with("::") || rest.starts_with(' '))
}

/// Whether `text` names `module` as a whole path segment, so `std::env`
/// matches `std::env::var` but not `std::environment`.
fn mentions_module(text: &str, module: &str) -> bool {
    let ident = |c: char| c.is_alphanumeric() || c == '_';
    text.match_indices(module).any(|(at, _)| {
        let before = text[..at].chars().next_back();
        let after = text[at + module.len()..].chars().next();
        !before.is_some_and(ident) && !after.is_some_and(ident)
    })
}

/// Everything forbidden that a source names, plain or inside a use tree.
fn violations(text: &str) -> Vec<String> {
    let text = normalise(text);
    let mut found: Vec<String> = FORBIDDEN_WORDS
        .iter()
        .filter(|word| text.contains(*word))
        .chain(
            FORBIDDEN_MODULES
                .iter()
                .filter(|m| mentions_module(&text, m)),
        )
        .map(|word| (*word).to_owned())
        .collect();
    for tree in use_trees(&text) {
        for path in expand(tree) {
            for module in FORBIDDEN_MODULES {
                if names_module(&path, module) && !found.iter().any(|f| f == module) {
                    found.push(module.to_owned());
                }
            }
        }
    }
    found
}

#[test]
fn core_sources_do_no_io() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    rust_files(&src, &mut files);
    for path in &files {
        let text = fs::read_to_string(path).unwrap();
        let found = violations(&text);
        assert!(found.is_empty(), "{} uses {found:?}", path.display());
    }
    assert!(
        files.len() >= 6,
        "expected the core modules, found {} files",
        files.len()
    );
}

#[test]
fn the_guard_catches_grouped_and_spaced_imports() {
    let cases = [
        ("use std::fs;", "std::fs"),
        ("use std::{fs, net};", "std::net"),
        ("use std::{fs, net};", "std::fs"),
        (
            "use std::{collections::HashMap, net::{TcpStream}};",
            "std::net",
        ),
        (
            "use std :: {\n    io,\n    process::Command,\n};",
            "std::process",
        ),
        ("pub(crate) use ::std::{env as e};", "std::env"),
        ("use std::{self, thread};", "std::thread"),
        ("fn f() { std::fs::read(\"x\").unwrap(); }", "std::fs"),
        ("use std::{time::{Duration, SystemTime}};", "SystemTime"),
    ];
    for (source, expected) in cases {
        let found = violations(source);
        assert!(
            found.iter().any(|f| f == expected),
            "{source:?} should be flagged for {expected}, found {found:?}"
        );
    }
}

#[test]
fn the_guard_allows_pure_imports() {
    for source in [
        "use std::fmt;",
        "use std::{fmt, str::FromStr};",
        "use std::collections::{BTreeMap, HashMap};",
        "use time::{Duration, OffsetDateTime};",
        "let reuse = 1; let fuse_fs = 2;",
        "use std::fmt::{self, Display};",
        "// env and fs are words, std::environment is not a module",
    ] {
        let found = violations(source);
        assert!(found.is_empty(), "{source:?} flagged for {found:?}");
    }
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
