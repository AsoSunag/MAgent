use std::collections::HashMap;
use std::path::{Path, PathBuf};

use magent_core::Actor;
use serde::Deserialize;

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
    tokens: Vec<TokenEntry>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TokenEntry {
    token: String,
    actor: Actor,
}

/// Bearer tokens and the actor each one acts as.
///
/// Week 1 reads them from a dev fixture (`fixtures/tokens.dev.yaml`); D5
/// replaces it with scoped tokens issued by the worker registry. No token
/// maps to the `System` actor: only the server itself (the lease sweeper)
/// acts as System.
#[derive(Debug, Clone, Default)]
pub struct Tokens {
    actors: HashMap<String, Actor>,
}

impl Tokens {
    /// Read and check the dev tokens file.
    pub fn load(file: impl AsRef<Path>) -> Result<Tokens, TokensError> {
        let file = file.as_ref();
        let fail = |reason: String| TokensError {
            file: file.to_owned(),
            reason,
        };
        let text = std::fs::read_to_string(file).map_err(|e| fail(e.to_string()))?;
        Tokens::parse(&text).map_err(fail)
    }

    /// Parse and check a tokens file's text: tokens unique and not blank,
    /// none for System.
    pub fn parse(text: &str) -> Result<Tokens, String> {
        let parsed: TokensFile = serde_saphyr::from_str(text).map_err(|e| e.to_string())?;
        Tokens::from_pairs(parsed.tokens.into_iter().map(|e| (e.token, e.actor)))
    }

    /// Build the table from `(token, actor)` pairs, with the same checks as
    /// [`Tokens::parse`].
    pub fn from_pairs(pairs: impl IntoIterator<Item = (String, Actor)>) -> Result<Tokens, String> {
        let mut actors = HashMap::new();
        for (n, (token, actor)) in pairs.into_iter().enumerate() {
            if token.trim().is_empty() || token.chars().any(char::is_whitespace) {
                return Err(format!(
                    "tokens[{n}]: a token must be non-empty, with no spaces"
                ));
            }
            if actor == Actor::System {
                return Err(format!("tokens[{n}]: no token may act as system"));
            }
            if actors.insert(token, actor).is_some() {
                return Err(format!("tokens[{n}]: this token is listed twice"));
            }
        }
        Ok(Tokens { actors })
    }

    /// The actor a bearer token acts as.
    pub fn actor(&self, token: &str) -> Option<&Actor> {
        self.actors.get(token)
    }
}
