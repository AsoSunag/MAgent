//! The command handler and the HTTP API.
//!
//! [`App::handle`] is the one path every command takes: it loads the task,
//! asks the policy ([`magent_policy::authorize`]) whether the actor may issue
//! the command, asks the state machine ([`magent_core::decide`]) what it
//! does, and appends the result. A refused command, by either, appends a
//! single `command_rejected` event and nothing else. The HTTP routes
//! ([`router`]) and the lease sweeper ([`spawn_sweeper`]) call in here.

mod app;
mod clock;
mod copilot;
mod http;
mod inbox;
mod join;
mod limits;
mod policies;
mod pools;
mod presence;
pub mod redact;
mod sessions;
mod sweeper;
mod tokens;
mod trace;
mod transcripts;
mod ui;

pub use app::{
    ADMIN_ACTOR_ID, App, Config, DepResult, HandleError, MAX_ATTEMPTS, Outcome, Principal, Refusal,
    StartError,
};
pub use clock::{Clock, FakeClock, SystemClock};
pub use http::{ApiError, refusal_status, router};
pub use inbox::{Inbox, TaskView, unmatched};
pub use join::{
    Invite, InviteRefusal, JOIN_CODE_MINUTES, JOIN_CODE_PREFIX, JoinRefusal, Joined,
    pem_fingerprint,
};
pub use limits::{Cidr, FAILED_TOKENS_PER_MINUTE, JOIN_TRIES_PER_MINUTE, Limiter, Limits};
pub use policies::CHANNELS;
pub use pools::{Demand, DemandGroup, PoolDemand, SLOT_VERSION, SlotJoin, SlotView, demand};
pub use presence::{Presence, Seen};
pub use sessions::{
    CSRF_HEADER, LiveSession, SESSION_COOKIE, SESSION_HOURS, SESSION_PREFIX, SignInRefusal,
    SignedIn, csrf_for,
};
pub use sweeper::{Sweep, spawn_sweeper};
pub use tokens::{NewToken, TOKEN_PREFIX, hash_token};
pub use trace::{ClaimTrace, TRACEPARENT, attr, parse_traceparent, traceparent};
pub use transcripts::{
    MAX_TRANSCRIPT_BYTES, UPLOAD_TOKEN_HOURS, UPLOAD_TOKEN_PREFIX, UploadRefusal, UploadToken,
};
pub use ui::{UI_CSP, UI_PATH, ui_asset, ui_built};
