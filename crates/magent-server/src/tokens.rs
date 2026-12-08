//! T1.2: bearer tokens. A token is 32 random bytes, shown once; the board
//! keeps only its SHA-256 hash, in the tokens table.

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
        NewToken::generate_with(TOKEN_PREFIX)
    }

    /// [`NewToken::generate`] with another prefix, such as an upload
    /// token's `mgu_`.
    pub fn generate_with(prefix: &str) -> NewToken {
        let mut bytes = [0u8; 32];
        // Without a working random source no token can be safe, and the
        // board has nothing better to do than stop.
        getrandom::fill(&mut bytes).expect("the OS random source works");
        let secret = format!("{prefix}{}", hex(&bytes));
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
