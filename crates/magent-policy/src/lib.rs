//! YAML policy loader, input schemas and [`authorize`].
//!
//! One YAML file per task type under `policies/` says who may create the
//! type, who may claim it, how long a claim lasts, its autonomy level and the
//! JSON Schemas its inputs and results must meet. [`PolicySet::load_dir`]
//! reads and checks them all at startup, compiling each schema once, and
//! fails with every broken file and the reason. [`authorize`] then answers,
//! for one command, whether the actor may do it at all; `magent_core::decide`
//! answers whether the task's state allows it.
//!
//! Depends only on `magent-core`: no storage, no HTTP.

mod authorize;
mod policy;
mod pool;

pub use authorize::{
    Decision, Denial, DenyRule, Scope, authorize, authorize_as, authorize_policy, authorize_pool,
    authorize_scaler, check_scope, check_transcript_read, may_claim,
};
pub use policy::{
    ApproveRule, ClaimRule, CreateRule, GithubIntake, IntakeRule, LoadError, MAX_DESCRIPTION_CHARS,
    MAX_LEASE_SECONDS, Policy, PolicyError, PolicySet, ReadRule, ReviewRule, Schema, SpawnRule,
    TEMPLATE_LEASE_SECONDS, TranscriptsRule, check_rung, check_type_name,
};
pub use pool::{
    MAX_POOL_NAME, MAX_POOL_SIZE, Pool, PoolLoadError, PoolSet, ScaleRule, WorkerTemplate,
    check_pool_name, merge_patch,
};
