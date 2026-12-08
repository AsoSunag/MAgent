//! Week 2, T6.1: the claim context. A person's claim leaves
//! `.magent/claim.json` in the directory they claimed from: which board,
//! which task and lease, and the upload token scoped to that claim. The
//! SessionEnd hook finds it from the session's directory, looking upward as
//! git does, and uploads with it; nothing else is needed.

use std::path::{Path, PathBuf};

use anyhow::Context;
use magent_core::{LeaseId, TaskId};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

/// The directory the claim context lives in.
pub const DIR: &str = ".magent";
/// The claim context file, in [`DIR`].
pub const FILE: &str = "claim.json";

/// What `.magent/claim.json` holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaimFile {
    /// The board's base URL.
    pub board: String,
    pub task: TaskId,
    pub lease: LeaseId,
    /// Uploads transcripts for this claim and does nothing else.
    pub upload_token: String,
    #[serde(with = "time::serde::rfc3339")]
    pub expires_at: OffsetDateTime,
}

/// Write the claim context in `dir`, replacing any earlier one, with a
/// `.gitignore` so the token is never committed. Returns the file's path.
pub fn write(dir: &Path, claim: &ClaimFile) -> anyhow::Result<PathBuf> {
    let magent = dir.join(DIR);
    std::fs::create_dir_all(&magent)
        .with_context(|| format!("{}: could not create", magent.display()))?;
    std::fs::write(magent.join(".gitignore"), "*\n")
        .with_context(|| format!("{}: could not write .gitignore", magent.display()))?;
    let path = magent.join(FILE);
    let text = serde_json::to_string_pretty(claim)?;
    std::fs::write(&path, text + "\n")
        .with_context(|| format!("{}: could not write", path.display()))?;
    restrict(&path);
    Ok(path)
}

/// Only the owner may read the token, where the platform says so.
#[cfg(unix)]
fn restrict(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
}

#[cfg(not(unix))]
fn restrict(_path: &Path) {}

/// The nearest claim context at or above `start`.
pub fn find(start: &Path) -> anyhow::Result<Option<(PathBuf, ClaimFile)>> {
    for dir in start.ancestors() {
        let path = dir.join(DIR).join(FILE);
        if path.is_file() {
            return read(&path).map(|claim| Some((path, claim)));
        }
    }
    Ok(None)
}

pub fn read(path: &Path) -> anyhow::Result<ClaimFile> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("{}: could not read", path.display()))?;
    serde_json::from_str(&text).with_context(|| format!("{}: not a claim context", path.display()))
}

/// Remove the claim context at or above `start` if it is for `lease`: the
/// claim ended. Returns the removed file's path.
pub fn forget(start: &Path, lease: LeaseId) -> Option<PathBuf> {
    match find(start) {
        Ok(Some((path, claim))) if claim.lease == lease => {
            std::fs::remove_file(&path).ok().map(|()| path)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::datetime;

    fn claim() -> ClaimFile {
        ClaimFile {
            board: "http://127.0.0.1:7700".into(),
            task: "01ARZ3NDEKTSV4RRFFQ69G5FAV".parse().unwrap(),
            lease: "01ARZ3NDEKTSV4RRFFQ69G5FAW".parse().unwrap(),
            upload_token: format!("mgu_{}", "0".repeat(64)),
            expires_at: datetime!(2026-12-08 22:00 UTC),
        }
    }

    #[test]
    fn found_from_below_and_forgotten_for_its_lease_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(dir.path(), &claim()).unwrap();
        assert!(dir.path().join(".magent/.gitignore").is_file());
        let below = dir.path().join("src/deep");
        std::fs::create_dir_all(&below).unwrap();
        let (found, read) = find(&below).unwrap().unwrap();
        assert_eq!(found, path);
        assert_eq!(read, claim());

        let other: LeaseId = "01ARZ3NDEKTSV4RRFFQ69G5FAX".parse().unwrap();
        assert_eq!(forget(&below, other), None);
        assert_eq!(forget(&below, claim().lease), Some(path));
        assert!(find(&below).unwrap().is_none());
    }
}
