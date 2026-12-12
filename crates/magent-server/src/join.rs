//! Week 6, design decision 17: a worker on another machine joins with a
//! one-time code.
//!
//! The admin invites a worker (`POST /workers/{id}/invite`, or `board
//! worker invite`): the board registers it if it is new and answers with a
//! join code instead of a token. The code works once, for
//! [`JOIN_CODE_MINUTES`] minutes, and the board keeps only its hash. On the
//! worker's machine, `board worker join` sends the code to `POST /join`,
//! which needs no token: the board deletes the code, rotates the worker's
//! token and answers with the new one, which the CLI writes straight to a
//! file. The token a register issued is never shown to anyone, and the
//! rotation revokes it.

use std::path::Path;

use magent_core::{Command, Event, NewWorker, Worker, WorkerId, WorkerStatus};
use magent_policy::Scope;
use magent_store::StoreError;
use rustls_pki_types::CertificateDer;
use sha2::{Digest, Sha256};
use time::{Duration, OffsetDateTime};

use crate::app::{App, HandleError, Outcome, Principal, Refusal};
use crate::tokens::{NewToken, hash_token};

/// How long a join code works.
pub const JOIN_CODE_MINUTES: i64 = 15;
/// Every join code starts with this, so a scanner (and the transcript
/// redaction) can spot one.
pub const JOIN_CODE_PREFIX: &str = "mgj_";

/// An invite: the worker, and the code that lets it join, shown once.
#[derive(Clone)]
pub struct Invite {
    pub worker: Worker,
    pub code: String,
    pub expires_at: OffsetDateTime,
    /// What registering a new worker wrote; empty for an existing one.
    pub events: Vec<Event>,
    /// The SHA-256 of the certificate authority the board's TLS proxy
    /// uses, when `board serve --tls-root` names it, so the join can pin
    /// it.
    pub ca_fingerprint: Option<String>,
}

impl std::fmt::Debug for Invite {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Invite")
            .field("worker", &self.worker.id)
            .field("code", &"<redacted>")
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

/// Why an invite was refused.
#[derive(Debug)]
pub enum InviteRefusal {
    /// Only the admin token invites.
    NotAdmin,
    /// No such worker, and nothing to register it with.
    UnknownWorker,
    /// The body asked to register a worker that exists.
    Exists,
    /// A disabled worker gets no code: enable it first.
    Disabled,
    /// Registering the new worker was refused; the refusal is recorded.
    Refused { refusal: Refusal, event: Box<Event> },
}

/// A join: the worker, and its new token, shown once.
#[derive(Clone)]
pub struct Joined {
    pub worker: Worker,
    pub token: String,
    pub events: Vec<Event>,
}

impl std::fmt::Debug for Joined {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Joined")
            .field("worker", &self.worker.id)
            .field("token", &"<redacted>")
            .finish_non_exhaustive()
    }
}

/// Why a join was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JoinRefusal {
    /// Never issued, used already, replaced by a newer invite, or expired:
    /// the answer is the same, so it tells a guesser nothing.
    UnknownCode,
    /// The worker was disabled after the invite. The code is used up.
    Disabled,
}

/// The SHA-256 of the certificate in a PEM file, as lowercase hex, if the
/// file holds exactly one certificate and nothing else.
///
/// One and only one: a joining worker writes this PEM where its Node
/// workers read it (`NODE_EXTRA_CA_CERTS`), and Node trusts every
/// certificate in the file. A fingerprint of only the first one would let
/// someone on the path append a CA of their own behind the real root.
pub fn pem_fingerprint(pem: &[u8]) -> Option<String> {
    let mut rest: &[u8] = pem;
    let mut der = None;
    while let Some((kind, body)) = rustls_pki_types::pem::from_buf(&mut rest).ok()? {
        if kind != rustls_pki_types::pem::SectionKind::Certificate || der.is_some() {
            return None;
        }
        der = Some(CertificateDer::from(body));
    }
    let der = der?;
    Some(
        Sha256::digest(der.as_ref())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect(),
    )
}

impl App {
    /// The PEM of the certificate authority `--tls-root` names, if it is
    /// set and the file is there. Read on each call: the TLS proxy may
    /// create it after the board starts.
    pub fn tls_root(&self) -> Option<Vec<u8>> {
        let path: &Path = self.tls_root_path()?;
        let pem = std::fs::read(path).ok()?;
        pem_fingerprint(&pem).is_some().then_some(pem)
    }

    /// Invite a worker: register it first if `register` describes a new
    /// one, then issue a join code. A newer invite for the same worker
    /// replaces a code still waiting.
    pub async fn invite(
        &self,
        principal: Principal,
        id: &WorkerId,
        register: Option<NewWorker>,
    ) -> Result<Result<Invite, InviteRefusal>, HandleError> {
        if principal.scope != Scope::Admin {
            return Ok(Err(InviteRefusal::NotAdmin));
        }
        let existing = self.store().worker(id).await?;
        let (worker, events) = match (existing, register) {
            (Some(_), Some(_)) => return Ok(Err(InviteRefusal::Exists)),
            (None, None) => return Ok(Err(InviteRefusal::UnknownWorker)),
            (Some(worker), None) => (worker, Vec::new()),
            (None, Some(new)) => {
                let command = Command::RegisterWorker(new);
                match self.handle_as(principal, command).await? {
                    // The register's token is dropped unseen; the join
                    // revokes it.
                    Outcome::WorkerAccepted { worker, events, .. } => (worker, events),
                    Outcome::Refused { refusal, event } => {
                        return Ok(Err(InviteRefusal::Refused {
                            refusal,
                            event: Box::new(event),
                        }));
                    }
                    other => unreachable!("a register answers {other:?}"),
                }
            }
        };
        if worker.status != WorkerStatus::Active {
            return Ok(Err(InviteRefusal::Disabled));
        }
        let (code, expires_at) = self.open_join_code(&worker.id).await?;
        Ok(Ok(Invite {
            worker,
            code,
            expires_at,
            events,
            ca_fingerprint: self.ca_fingerprint(),
        }))
    }

    /// Issue a one-time join code for an active worker: the secret, shown
    /// once, and when it stops working. The board keeps only its hash, and
    /// it replaces any code still waiting for that worker.
    pub(crate) async fn open_join_code(
        &self,
        worker: &WorkerId,
    ) -> Result<(String, OffsetDateTime), StoreError> {
        let code = NewToken::generate_with(JOIN_CODE_PREFIX);
        let now = self.now();
        let expires_at = now + Duration::minutes(JOIN_CODE_MINUTES);
        self.store()
            .open_join_code(&code.hash, worker, now, expires_at)
            .await?;
        Ok((code.secret, expires_at))
    }

    /// The fingerprint of the TLS proxy's certificate authority, for a join
    /// to pin, when `--tls-root` names one.
    pub(crate) fn ca_fingerprint(&self) -> Option<String> {
        self.tls_root().as_deref().and_then(pem_fingerprint)
    }

    /// Trade a join code for the worker's new token. The code is deleted
    /// whatever happens next, so it never works twice.
    pub async fn join(&self, code: &str) -> Result<Result<Joined, JoinRefusal>, HandleError> {
        let Some(id) = self
            .store()
            .take_join_code(&hash_token(code), self.now())
            .await?
        else {
            return Ok(Err(JoinRefusal::UnknownCode));
        };
        let Some(worker) = self.store().worker(&id).await? else {
            return Ok(Err(JoinRefusal::UnknownCode));
        };
        // The rotation is recorded as the worker's own: it is the worker
        // that joined, on the admin's invite.
        let principal = Principal {
            actor: worker.actor(),
            scope: Scope::Admin,
        };
        match self
            .handle_as(principal, Command::RotateToken { worker: id })
            .await?
        {
            Outcome::WorkerAccepted {
                worker,
                events,
                token: Some(token),
                ..
            } => Ok(Ok(Joined {
                worker,
                token,
                events,
            })),
            Outcome::Refused { .. } => Ok(Err(JoinRefusal::Disabled)),
            other => unreachable!("a rotate answers {other:?}"),
        }
    }
}
