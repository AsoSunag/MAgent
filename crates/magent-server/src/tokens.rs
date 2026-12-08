//! T1.2: bearer tokens. A token is 32 random bytes, shown once; the board
//! keeps only its SHA-256 hash, in the tokens table.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use magent_core::WorkerId;
use serde::Deserialize;
use sha2::{Digest, Sha256};

/// Every token the board issues starts with this, so a scanner (and the
/// Day 6 transcript redaction) can spot one.
pub const TOKEN_PREFIX: &str = "mgt_";

/// A freshly issued token: the secret to show once, and the hash to store.
#[derive(Clone)]
pub struct NewToken {
    pub secret: String,
    pub hash: String,
}

impl std::fmt::Debug for NewToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NewToken")
            .field("secret", &"<redacted>")
            .field("hash", &self.hash)
            .finish()
    }
}

impl NewToken {
    /// 32 bytes from the operating system's random source, hex encoded
    /// after the prefix.
    pub fn generate() -> NewToken {
        let mut bytes = [0u8; 32];
        // Without a working random source no token can be safe, and the
        // board has nothing better to do than stop.
        getrandom::fill(&mut bytes).expect("the OS random source works");
        let secret = format!("{TOKEN_PREFIX}{}", hex(&bytes));
        let hash = hash_token(&secret);
        NewToken { secret, hash }
    }
}

/// The SHA-256 of a token, hex encoded: what the tokens table stores and
/// what a request's bearer token is looked up by.
pub fn hash_token(token: &str) -> String {
    hex(&Sha256::digest(token.as_bytes()))
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut out, b| {
            let _ = write!(out, "{b:02x}");
            out
        })
}

/// Why the dev tokens file failed to load.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{}: {reason}", file.display())]
pub struct TokensError {
    pub file: PathBuf,
    pub reason: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TokensFile {
    tokens: Vec<DevToken>,
}

/// One entry of the dev tokens file: a fixed token for one worker.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DevToken {
    pub token: String,
    pub worker: WorkerId,
}

/// Read and check the dev tokens file (`fixtures/tokens.dev.yaml`).
pub fn load_dev_tokens(file: impl AsRef<Path>) -> Result<Vec<DevToken>, TokensError> {
    let file = file.as_ref();
    let fail = |reason: String| TokensError {
        file: file.to_owned(),
        reason,
    };
    let text = std::fs::read_to_string(file).map_err(|e| fail(e.to_string()))?;
    parse_dev_tokens(&text).map_err(fail)
}

/// Parse and check a dev tokens file's text: tokens non-blank with no
/// spaces, each token and each worker listed once (a second token for the
/// same worker would revoke the first).
pub fn parse_dev_tokens(text: &str) -> Result<Vec<DevToken>, String> {
    let parsed: TokensFile = serde_saphyr::from_str(text).map_err(|e| e.to_string())?;
    let mut tokens = HashSet::new();
    let mut workers = HashSet::new();
    for (n, entry) in parsed.tokens.iter().enumerate() {
        if entry.token.trim().is_empty() || entry.token.chars().any(char::is_whitespace) {
            return Err(format!(
                "tokens[{n}]: a token must be non-empty, with no spaces"
            ));
        }
        if !tokens.insert(entry.token.as_str()) {
            return Err(format!("tokens[{n}]: this token is listed twice"));
        }
        if !workers.insert(entry.worker.as_str()) {
            return Err(format!(
                "tokens[{n}]: worker {} already has a token",
                entry.worker
            ));
        }
    }
    Ok(parsed.tokens)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_token_is_32_random_bytes_and_hashes_to_its_hash() {
        let a = NewToken::generate();
        let b = NewToken::generate();
        assert_ne!(a.secret, b.secret);
        assert!(a.secret.starts_with(TOKEN_PREFIX));
        assert_eq!(a.secret.len(), TOKEN_PREFIX.len() + 64);
        assert_eq!(hash_token(&a.secret), a.hash);
        assert_eq!(a.hash.len(), 64);
        assert!(!format!("{a:?}").contains(&a.secret));
    }

    #[test]
    fn the_hash_is_sha256() {
        assert_eq!(
            hash_token("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
