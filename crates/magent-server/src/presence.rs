//! Week 6, day 5: when each worker last reached the board, and from where.
//!
//! The Workers tab shows where a worker runs and when it was last heard
//! from. Neither is board state: nothing here is an event or a row, so it
//! starts empty when the board starts and a replay never sees it. Each
//! request that a worker's token or a person's session carries updates its
//! worker's entry: the time, the client address (the TCP peer, or what a
//! trusted proxy names) and whether it came through TLS at the proxy (as
//! a trusted proxy says in `X-Forwarded-Proto`; anyone else's is ignored).

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Mutex, PoisonError};

use magent_core::{Actor, WorkerId};
use serde::Serialize;
use time::OffsetDateTime;

/// The last request a worker made, since the board started.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Seen {
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
    /// The client's address; absent for a caller in the same process.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub address: Option<IpAddr>,
    /// Whether the address is this machine's own (loopback).
    pub local: bool,
    /// Whether the request came through TLS at the board's proxy: only a
    /// `--trusted-proxy` peer is believed.
    pub tls: bool,
}

/// Every worker's last request.
#[derive(Debug, Default)]
pub struct Presence {
    seen: Mutex<HashMap<WorkerId, Seen>>,
}

impl Presence {
    /// Note a request by `actor`. The admin token, a pipeline and the
    /// board itself are no worker and are not noted.
    pub fn note(&self, actor: &Actor, at: OffsetDateTime, address: Option<IpAddr>, tls: bool) {
        let Some(worker) = worker_of(actor) else {
            return;
        };
        let local = address.is_none_or(|ip| ip.is_loopback());
        let seen = Seen {
            at,
            address,
            local,
            tls,
        };
        self.seen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(worker, seen);
    }

    /// The worker's last request, if it made one since the board started.
    pub fn get(&self, worker: &WorkerId) -> Option<Seen> {
        self.seen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(worker)
            .cloned()
    }
}

/// The worker whose token or session acts as `actor`.
fn worker_of(actor: &Actor) -> Option<WorkerId> {
    match actor {
        Actor::Agent { worker, .. } => Some(worker.clone()),
        Actor::Human {
            worker: Some(worker),
            ..
        } => Some(worker.clone()),
        Actor::Connector { name } => Some(WorkerId::from(name.as_str())),
        _ => None,
    }
}
