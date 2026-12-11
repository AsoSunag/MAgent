//! Embeds the web UI (week 6, design decision 13) in the board binary.
//!
//! `web/` builds static files with Vite into `web/dist`. This script lists
//! them in `$OUT_DIR/ui_assets.rs` as `include_bytes!`, so `board serve`
//! serves them at `/ui` with no files on disk and no build step at run time.
//! `MAGENT_WEB_DIST` names another directory. A tree with no build (a plain
//! `cargo build` with no `npm run build` first) embeds nothing, and `/ui`
//! answers with a page that says how to build it.

use std::env;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

fn main() {
    println!("cargo:rerun-if-env-changed=MAGENT_WEB_DIST");
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("set by cargo"));
    let dist = env::var_os("MAGENT_WEB_DIST")
        .map(PathBuf::from)
        .unwrap_or_else(|| manifest.join("../../web/dist"));
    // Watching the directory catches a build that appears or goes away;
    // each file below is watched too, for a rebuild that only changes one.
    println!("cargo:rerun-if-changed={}", dist.display());

    let mut files = Vec::new();
    if dist.is_dir() {
        collect(&dist, &dist, &mut files);
    }
    files.sort();

    let mut out = String::from(
        "/// The built web UI: (path under /ui/, content type, bytes).\n\
         pub static ASSETS: &[(&str, &str, &[u8])] = &[\n",
    );
    for (path, file) in &files {
        println!("cargo:rerun-if-changed={}", file.display());
        let canonical = file.canonicalize().expect("a listed file exists");
        writeln!(
            out,
            "    ({path:?}, {:?}, include_bytes!({:?})),",
            content_type(path),
            canonical.display().to_string()
        )
        .expect("writing to a String");
    }
    out.push_str("];\n");
    let target = PathBuf::from(env::var("OUT_DIR").expect("set by cargo")).join("ui_assets.rs");
    fs::write(target, out).expect("writing ui_assets.rs");
}

/// Every file under `dir`, as (its path relative to `root` with `/`
/// separators, its path on disk).
fn collect(root: &Path, dir: &Path, files: &mut Vec<(String, PathBuf)>) {
    println!("cargo:rerun-if-changed={}", dir.display());
    let mut entries: Vec<_> = fs::read_dir(dir)
        .expect("reading the web UI build")
        .map(|e| e.expect("a directory entry").path())
        .collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            collect(root, &path, files);
        } else if path.is_file() {
            let relative = path
                .strip_prefix(root)
                .expect("under the root")
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            files.push((relative, path));
        }
    }
}

fn content_type(path: &str) -> &'static str {
    let ext = path.rsplit_once('.').map(|(_, e)| e).unwrap_or_default();
    match ext.to_ascii_lowercase().as_str() {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        "txt" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}
