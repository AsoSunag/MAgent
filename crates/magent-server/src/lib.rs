//! The command handler: the one path every command takes.
//!
//! [`App::handle`] loads the task, asks the policy ([`magent_policy::authorize`])
//! whether the actor may issue the command, asks the state machine
//! ([`magent_core::decide`]) what it does, and appends the result. A refused
//! command, by either, appends a single `command_rejected` event and nothing
//! else. HTTP routes (Day 4) and the lease sweeper (Day 5) call in here.

mod app;
mod clock;

pub use app::{App, Config, HandleError, Outcome, Refusal, StartError};
pub use clock::{Clock, FakeClock, SystemClock};
