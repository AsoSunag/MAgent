//! Week 6, design decision 16: task types' policies as board state.
//!
//! Each task type has a stream of its own in the log. `policy_created`
//! holds the whole policy, in the shape of a policy file with every default
//! filled in, and `autonomy_changed` moves it to another rung.
//! [`apply_policy`] folds them into a [`PolicyRecord`], the row of the
//! `policies` table, the same way [`crate::apply_worker`] folds a worker.
//! Checking that a policy makes sense (its rules, its schemas) is
//! `magent-policy`'s job; this fold only keeps the stream consistent.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::event::{Event, EventKind, Stream};
use crate::machine::ApplyError;
use crate::task::Autonomy;

/// One task type's policy as the log folds it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PolicyRecord {
    pub task_type: String,
    /// The rung, the same as `policy["autonomy"]`.
    pub autonomy: Autonomy,
    /// The policy in the shape of a policy file, every default filled in.
    pub policy: Value,
    /// The number of events in the type's stream.
    pub revision: u64,
}

/// The autonomy a policy document names, if it names a valid one.
fn autonomy_of(policy: &Value) -> Option<Autonomy> {
    serde_json::from_value(policy.get("autonomy")?.clone()).ok()
}

/// Fold one event into a task type's policy: the policy stream's
/// [`crate::apply`]. Used after each policy append and by replay, so the
/// `policies` table is always exactly the fold of the log.
///
/// Checks the stream, the type, the version and that the event fits: one
/// creation per type, whose policy names that type and a rung, and rung
/// changes that start from the rung on record and go somewhere else.
pub fn apply_policy(
    record: Option<PolicyRecord>,
    event: &Event,
) -> Result<Option<PolicyRecord>, ApplyError> {
    let name = event.kind.name();
    if event.stream() != Stream::Policy
        || event
            .kind
            .stream()
            .is_some_and(|stream| stream != Stream::Policy)
    {
        return Err(ApplyError::WrongStream {
            event: name,
            stream: "policy",
        });
    }
    let bad = |reason: &str| ApplyError::InvalidPolicyEvent {
        event: name,
        reason: reason.to_owned(),
    };
    let Some(task_type) = event.policy.as_deref() else {
        return Err(bad("names no task type"));
    };
    let check_version = |expected: u64| {
        if event.version == Some(expected) {
            Ok(())
        } else {
            Err(ApplyError::VersionGap {
                expected: Some(expected),
                found: event.version,
            })
        }
    };
    match (&event.kind, record) {
        (EventKind::PolicyCreated { policy, .. }, None) => {
            check_version(1)?;
            if policy.get("type").and_then(Value::as_str) != Some(task_type) {
                return Err(bad("the policy's type is not the stream's"));
            }
            let autonomy = autonomy_of(policy).ok_or_else(|| bad("the policy names no rung"))?;
            Ok(Some(PolicyRecord {
                task_type: task_type.to_owned(),
                autonomy,
                policy: policy.clone(),
                revision: 1,
            }))
        }
        (EventKind::PolicyCreated { .. }, Some(_)) => Err(bad("the type already has a policy")),
        (EventKind::CommandRejected { .. }, record) => {
            if event.version.is_some() {
                return Err(ApplyError::VersionGap {
                    expected: None,
                    found: event.version,
                });
            }
            if record.as_ref().is_some_and(|r| r.task_type != task_type) {
                return Err(bad("the event is for another task type"));
            }
            Ok(record)
        }
        (_, None) => Err(bad("the type has no policy yet")),
        (EventKind::AutonomyChanged { from, to, .. }, Some(mut record)) => {
            if record.task_type != task_type {
                return Err(bad("the event is for another task type"));
            }
            check_version(record.revision + 1)?;
            if *from != record.autonomy {
                return Err(bad("from is not the rung on record"));
            }
            if from == to {
                return Err(bad("from and to are the same rung"));
            }
            let Some(doc) = record.policy.as_object_mut() else {
                return Err(bad("the policy on record is not an object"));
            };
            doc.insert(
                "autonomy".to_owned(),
                serde_json::to_value(to).expect("a rung serialises"),
            );
            // Only an L3 type samples results for review: leaving L3 drops
            // the sampling rule, so the policy stays one a file could hold.
            if *to != Autonomy::L3 {
                doc.remove("review");
            }
            record.autonomy = *to;
            record.revision += 1;
            Ok(Some(record))
        }
        (EventKind::MaxConcurrentChanged { from, to, .. }, Some(mut record)) => {
            if record.task_type != task_type {
                return Err(bad("the event is for another task type"));
            }
            check_version(record.revision + 1)?;
            if from == to {
                return Err(bad("from and to are the same limit"));
            }
            if *to == Some(0) {
                return Err(bad(
                    "a limit of 0 claims would stop the type: clear it instead",
                ));
            }
            let Some(claim) = record
                .policy
                .get_mut("claim")
                .and_then(serde_json::Value::as_object_mut)
            else {
                return Err(bad("the policy on record has no claim rule"));
            };
            let on_record = claim
                .get("max_concurrent")
                .and_then(serde_json::Value::as_u64)
                .and_then(|n| u32::try_from(n).ok());
            if *from != on_record {
                return Err(bad("from is not the limit on record"));
            }
            match to {
                Some(max) => claim.insert("max_concurrent".to_owned(), (*max).into()),
                None => claim.remove("max_concurrent"),
            };
            record.revision += 1;
            Ok(Some(record))
        }
        (_, Some(_)) => Err(ApplyError::WrongStream {
            event: name,
            stream: "policy",
        }),
    }
}
