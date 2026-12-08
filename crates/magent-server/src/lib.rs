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
mod http;
mod sweeper;
mod tokens;

pub use app::{
    ADMIN_ACTOR_ID, App, Config, HandleError, MAX_ATTEMPTS, Outcome, Principal, Refusal, StartError,
};
pub use clock::{Clock, FakeClock, SystemClock};
pub use http::{ApiError, refusal_status, router};
pub use sweeper::{Sweep, spawn_sweeper};
pub use tokens::{
    DevToken, NewToken, TOKEN_PREFIX, TokensError, hash_token, load_dev_tokens, parse_dev_tokens,
};
