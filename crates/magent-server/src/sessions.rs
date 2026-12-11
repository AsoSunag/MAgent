//! Week 6, design decision 13: people sign in to the web UI.
//!
//! A person pastes the token of their `human` worker once. The board swaps
//! it for a session: a random secret in an `HttpOnly`, `SameSite=Strict`
//! cookie that page script cannot read, kept by the board only as a hash,
//! for 12 hours at most. Every other token is refused: an agent's, a
//! copilot's, a connector's and the admin token, so only people sign in.
//! A session acts as the token it was opened with, so rotating or revoking
//! that token (disabling the worker does) ends the session.
//!
//! A request carried by the cookie and not by a bearer token must send the
//! session's CSRF token in the `X-CSRF-Token` header on every write. The
//! CSRF token is derived from the session's secret, so the board stores
//! nothing more; the page gets it in the sign-in answer and from
//! `GET /session`, which another origin's script cannot read.

use magent_core::{Worker, WorkerKind, WorkerStatus};
use magent_policy::Scope;
use magent_store::{StoreError, TokenOwner};
use time::{Duration, OffsetDateTime};

use crate::app::{App, Principal};
use crate::tokens::{NewToken, hash_token};

/// The cookie that carries a session's secret.
pub const SESSION_COOKIE: &str = "magent_session";
/// How long a session lasts from sign-in. It is not extended by use.
pub const SESSION_HOURS: i64 = 12;
/// Every session secret starts with this, so a scanner (and the transcript
/// redaction's high-entropy rule) can spot one.
pub const SESSION_PREFIX: &str = "mgs_";
/// The header a cookie-borne write must carry.
pub const CSRF_HEADER: &str = "x-csrf-token";

/// A session just opened. `secret` goes in the cookie and nowhere else.
#[derive(Clone)]
pub struct SignedIn {
    pub secret: String,
    pub csrf: String,
    pub worker: Worker,
    pub expires_at: OffsetDateTime,
}

impl std::fmt::Debug for SignedIn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SignedIn")
            .field("secret", &"<redacted>")
            .field("worker", &self.worker.id)
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

/// Why a sign-in was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignInRefusal {
    /// No live token: never issued, rotated away or revoked.
    UnknownToken,
    /// A live token that is not a person's own: what it belongs to, such as
    /// "an agent worker" or "the admin token".
    NotAPerson(String),
}

/// A live session, as a request carried it.
#[derive(Debug, Clone)]
pub struct LiveSession {
    pub principal: Principal,
    pub worker: Worker,
    pub csrf: String,
    pub expires_at: OffsetDateTime,
}

/// The CSRF token of a session: a hash of its secret under its own label,
/// so it reveals nothing about the secret and needs no storage.
pub fn csrf_for(secret: &str) -> String {
    hash_token(&format!("csrf:{secret}"))
}

fn principal_for(worker: &Worker) -> Principal {
    Principal {
        actor: worker.actor(),
        scope: Scope::Worker,
    }
}

impl App {
    /// Swap a person's worker token for a session (design decision 13).
    /// Only a live token of an active `human` worker is accepted.
    pub async fn sign_in(
        &self,
        token: &str,
    ) -> Result<Result<SignedIn, SignInRefusal>, StoreError> {
        let Some(stored) = self.store().token(&hash_token(token)).await? else {
            return Ok(Err(SignInRefusal::UnknownToken));
        };
        let worker_id = match stored.owner {
            TokenOwner::Admin => {
                return Ok(Err(SignInRefusal::NotAPerson("the admin token".to_owned())));
            }
            TokenOwner::Worker(id) => id,
        };
        let Some(worker) = self.store().worker(&worker_id).await? else {
            return Ok(Err(SignInRefusal::UnknownToken));
        };
        if worker.status != WorkerStatus::Active {
            return Ok(Err(SignInRefusal::UnknownToken));
        }
        if worker.kind != WorkerKind::Human {
            return Ok(Err(SignInRefusal::NotAPerson(format!(
                "a {} worker's token ({})",
                worker.kind.as_str(),
                worker.id
            ))));
        }
        let session = NewToken::generate_with(SESSION_PREFIX);
        let now = self.now();
        let expires_at = now + Duration::hours(SESSION_HOURS);
        self.store()
            .open_session(&session.hash, stored.id, &worker.id, now, expires_at)
            .await?;
        Ok(Ok(SignedIn {
            csrf: csrf_for(&session.secret),
            secret: session.secret,
            worker,
            expires_at,
        }))
    }

    /// The session a cookie's secret names, if it is live and its token and
    /// worker still are.
    pub async fn session(&self, secret: &str) -> Result<Option<LiveSession>, StoreError> {
        let Some(stored) = self
            .store()
            .session(&hash_token(secret), self.now())
            .await?
        else {
            return Ok(None);
        };
        let Some(worker) = self.store().worker(&stored.worker).await? else {
            return Ok(None);
        };
        if worker.status != WorkerStatus::Active || worker.kind != WorkerKind::Human {
            return Ok(None);
        }
        Ok(Some(LiveSession {
            principal: principal_for(&worker),
            worker,
            csrf: csrf_for(secret),
            expires_at: stored.expires_at,
        }))
    }

    /// End the session a cookie's secret names. Returns whether there was
    /// one.
    pub async fn sign_out(&self, secret: &str) -> Result<bool, StoreError> {
        self.store().close_session(&hash_token(secret)).await
    }
}
