//! Week 6, day 2 (design decision 16): the policy commands. A person
//! creates a task type from the chore template, or moves a type to another
//! rung, and the running board works with the new policy at once.
//!
//! Only an admin person may ([`authorize_policy`]): the admin token, or a
//! person `board serve --admin` names, at the CLI, signed in to the UI, or
//! through their copilot over MCP. Agents and connectors are refused 403.
//! Each change is one event on the type's policy stream, with who made it,
//! the channel, the reason and, for a rung change, the type's counts at that
//! moment. A refusal is a `command_rejected` on the same stream.

use magent_core::{Actor, Autonomy, Command, Counts, EventKind, NewTask, Rejection, Source};
use magent_policy::{
    Decision, Denial, Policy, PolicySet, Scope, authorize_as, authorize_policy, check_rung,
    check_scope,
};
use magent_store::{NewEvent, StoreError};
use serde_json::Value;
use time::OffsetDateTime;
use ulid::Ulid;

use crate::app::{App, HandleError, Outcome, Principal, Refusal};

/// The type's `claim.max_concurrent` in a policy document.
pub(crate) fn max_concurrent_of(doc: &Value) -> Option<u32> {
    doc.get("claim")?
        .get("max_concurrent")?
        .as_u64()
        .and_then(|n| u32::try_from(n).ok())
}

/// A policy document with its `claim.max_concurrent` set to `max`, or
/// taken away: what `max_concurrent_changed` folds to.
fn limited_doc(doc: &Value, max: Option<u32>) -> Value {
    let mut doc = doc.clone();
    if let Some(claim) = doc.get_mut("claim").and_then(Value::as_object_mut) {
        match max {
            Some(n) => claim.insert("max_concurrent".to_owned(), n.into()),
            None => claim.remove("max_concurrent"),
        };
    }
    doc
}

/// The channels a policy change may come through.
pub const CHANNELS: [&str; 3] = ["cli", "ui", "mcp"];

impl App {
    /// Run a policy command: an admin person, a valid result, the whole set
    /// still valid with it, then one append and the swap.
    pub(crate) async fn handle_policy(
        &self,
        scope: Scope,
        actor: Actor,
        command: Command,
        now: OffsetDateTime,
    ) -> Result<Outcome, HandleError> {
        if let Err(denial) = authorize_policy(&actor, scope, self.admins()) {
            return self
                .refuse_policy(&actor, &command, Refusal::Policy(denial), now)
                .await;
        }
        let task_type = command
            .policy_type()
            .expect("a policy command names a type")
            .to_owned();

        // One policy command at a time: the set checked below is the set
        // swapped in after the append.
        let _writing = self.policy_write_lock().await;
        let current = self.store().policy(&task_type).await?;
        let invalid = |reason: String| Refusal::Policy(Denial::invalid_policy(reason));

        let (reason, channel) = match &command {
            Command::CreateTaskType {
                reason, channel, ..
            }
            | Command::SetRung {
                reason, channel, ..
            }
            | Command::SetMaxConcurrent {
                reason, channel, ..
            } => (reason.trim(), channel.as_str()),
            _ => unreachable!("a policy command"),
        };
        if reason.is_empty() {
            let refusal = invalid("reason: say why, for the type's history".to_owned());
            return self.refuse_policy(&actor, &command, refusal, now).await;
        }
        if !CHANNELS.contains(&channel) {
            let refusal = invalid(format!(
                "channel: must be one of {}, got {channel:?}",
                CHANNELS.join(", ")
            ));
            return self.refuse_policy(&actor, &command, refusal, now).await;
        }

        let (kind, doc) = match &command {
            Command::CreateTaskType { new, .. } => {
                if current.is_some() {
                    let refusal = Refusal::State(Rejection::AlreadyExists);
                    return self.refuse_policy(&actor, &command, refusal, now).await;
                }
                let policy = match Policy::from_template(new) {
                    Ok(policy) => policy,
                    Err(reason) => {
                        return self
                            .refuse_policy(&actor, &command, invalid(reason), now)
                            .await;
                    }
                };
                let doc = policy.doc().clone();
                let kind = EventKind::PolicyCreated {
                    policy: doc.clone(),
                    source: None,
                    reason: Some(reason.to_owned()),
                    channel: Some(channel.to_owned()),
                };
                (kind, doc)
            }
            Command::SetRung {
                to,
                expected_revision,
                ..
            } => {
                let Some(record) = &current else {
                    let refusal = Refusal::Policy(Denial::unknown_task_type(&task_type));
                    return self.refuse_policy(&actor, &command, refusal, now).await;
                };
                if let Some(expected) = *expected_revision
                    && expected != record.revision
                {
                    let refusal = Refusal::State(Rejection::VersionConflict {
                        expected,
                        actual: record.revision,
                    });
                    return self.refuse_policy(&actor, &command, refusal, now).await;
                }
                if record.autonomy == *to {
                    let refusal = invalid(format!("{task_type} is already at {to:?}"));
                    return self.refuse_policy(&actor, &command, refusal, now).await;
                }
                let has_output = record
                    .policy
                    .get("output_schema")
                    .is_some_and(|v| !v.is_null());
                if let Err(reason) = check_rung(*to, has_output) {
                    return self
                        .refuse_policy(&actor, &command, invalid(reason), now)
                        .await;
                }
                let kind = EventKind::AutonomyChanged {
                    from: record.autonomy,
                    to: *to,
                    reason: reason.to_owned(),
                    channel: channel.to_owned(),
                    evidence: Some(self.counts_of(&task_type).await?),
                };
                (kind, moved_doc(&record.policy, *to))
            }
            Command::SetMaxConcurrent {
                max,
                expected_revision,
                ..
            } => {
                let Some(record) = &current else {
                    let refusal = Refusal::Policy(Denial::unknown_task_type(&task_type));
                    return self.refuse_policy(&actor, &command, refusal, now).await;
                };
                if let Some(expected) = *expected_revision
                    && expected != record.revision
                {
                    let refusal = Refusal::State(Rejection::VersionConflict {
                        expected,
                        actual: record.revision,
                    });
                    return self.refuse_policy(&actor, &command, refusal, now).await;
                }
                if *max == Some(0) {
                    let refusal = invalid(
                        "max: at least 1; clear the limit to let any number of claims run"
                            .to_owned(),
                    );
                    return self.refuse_policy(&actor, &command, refusal, now).await;
                }
                let from = max_concurrent_of(&record.policy);
                if from == *max {
                    let refusal = invalid(match max {
                        Some(n) => format!("{task_type} already allows {n} claim(s) at once"),
                        None => format!("{task_type} has no claim.max_concurrent to clear"),
                    });
                    return self.refuse_policy(&actor, &command, refusal, now).await;
                }
                let kind = EventKind::MaxConcurrentChanged {
                    from,
                    to: *max,
                    reason: reason.to_owned(),
                    channel: channel.to_owned(),
                };
                (kind, limited_doc(&record.policy, *max))
            }
            _ => unreachable!("a policy command"),
        };

        // The whole set as it will be: spawn rules and intake labels are
        // checked across types, as at startup.
        let mut records = self.store().policies().await?;
        records.retain(|r| r.task_type != task_type);
        let set = match PolicySet::from_docs(
            records
                .iter()
                .map(|r| (r.task_type.as_str(), &r.policy))
                .chain(std::iter::once((task_type.as_str(), &doc))),
        ) {
            Ok(set) => set,
            Err(err) => {
                let reasons = err
                    .errors
                    .iter()
                    .map(|e| e.reason.as_str())
                    .collect::<Vec<_>>()
                    .join("; ");
                return self
                    .refuse_policy(&actor, &command, invalid(reasons), now)
                    .await;
            }
        };

        let event = NewEvent {
            id: Ulid::generate(),
            at: now,
            actor,
            kind,
        };
        let appended = self
            .store()
            .append_policy(&task_type, current.as_ref(), vec![event])
            .await?;
        let policy = appended
            .policy
            .expect("an accepted policy command leaves a policy");
        debug_assert_eq!(policy.policy, doc, "the fold and the check agree");
        self.set_policies(set);
        tracing::info!(
            task_type,
            autonomy = ?policy.autonomy,
            revision = policy.revision,
            "policy changed"
        );
        Ok(Outcome::PolicyAccepted {
            events: appended.events,
            policy,
        })
    }

    /// Record a refused policy command on the type's policy stream.
    pub(crate) async fn refuse_policy(
        &self,
        actor: &Actor,
        command: &Command,
        refusal: Refusal,
        now: OffsetDateTime,
    ) -> Result<Outcome, HandleError> {
        let task_type = command
            .policy_type()
            .expect("a policy command names a type");
        let event = NewEvent {
            id: Ulid::generate(),
            at: now,
            actor: actor.clone(),
            kind: refusal.to_event(command),
        };
        // A refusal bumps no version, so only a concurrent creation of the
        // same type can conflict: read again and retry once.
        for _ in 0..2 {
            let current = self.store().policy(task_type).await?;
            match self
                .store()
                .append_policy(task_type, current.as_ref(), vec![event.clone()])
                .await
            {
                Ok(mut appended) => {
                    let event = appended
                        .events
                        .pop()
                        .expect("append returns the event it wrote");
                    return Ok(Outcome::Refused { refusal, event });
                }
                Err(StoreError::PolicyConflict { .. }) => continue,
                Err(err) => return Err(err.into()),
            }
        }
        Err(StoreError::PolicyConflict {
            task_type: task_type.to_owned(),
        }
        .into())
    }

    /// The type's counts over every worker version, as the ladder shows
    /// them now: the evidence a rung change records.
    async fn counts_of(&self, task_type: &str) -> Result<Counts, StoreError> {
        let report = self.store().ladder_metrics().await?;
        Ok(report
            .by_type
            .into_iter()
            .find(|row| row.task_type == task_type)
            .map(|row| row.counts)
            .unwrap_or_default())
    }

    /// The task types `principal` may create, by the same checks a create
    /// would meet ([`check_scope`], then [`authorize_as`]), less the inputs,
    /// which the form fills in: `can_create` in `GET /policies`, computed
    /// like the inbox.
    pub async fn can_create(&self, principal: &Principal) -> Result<Vec<String>, StoreError> {
        let worker = match principal.actor.worker() {
            Some(id) => self.store().worker(id).await?,
            None => None,
        };
        let policies = self.policies();
        Ok(policies
            .iter()
            .filter(|policy| {
                let command = Command::Create(probe_task(policy.task_type()));
                check_scope(principal.scope, &command).is_ok()
                    && match authorize_as(
                        &command,
                        &principal.actor,
                        principal.scope,
                        None,
                        policy,
                        worker.as_ref(),
                    ) {
                        Decision::Allow => true,
                        // Who may create is settled; only the empty inputs
                        // failed, and the form fills them in.
                        Decision::Deny(denial) => denial.rule.is_invalid_input(),
                    }
            })
            .map(|policy| policy.task_type().to_owned())
            .collect())
    }
}

/// The policy document after a move to `to`: the fold of
/// `autonomy_changed` (`magent_core::apply_policy`), done ahead of the
/// append so the set can be checked first.
fn moved_doc(policy: &Value, to: Autonomy) -> Value {
    let mut doc = policy.clone();
    if let Some(fields) = doc.as_object_mut() {
        fields.insert(
            "autonomy".to_owned(),
            serde_json::to_value(to).expect("a rung serialises"),
        );
        if to != Autonomy::L3 {
            fields.remove("review");
        }
    }
    doc
}

/// A create of `task_type` with empty inputs, to ask the policy who may
/// create it.
fn probe_task(task_type: &str) -> NewTask {
    NewTask {
        task_type: task_type.to_owned(),
        title: "probe".to_owned(),
        inputs: Value::Object(serde_json::Map::new()),
        deps: Vec::new(),
        parent: None,
        priority: 0,
        source: Source {
            system: "probe".to_owned(),
            external_id: None,
            url: None,
        },
        idempotency_key: None,
        requires: Default::default(),
    }
}
