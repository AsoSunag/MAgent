//! Pipeline plans (week 3, D9).
//!
//! A pipeline type's result is a plan: the children the run wants, each with
//! a step name, a type, a title, inputs and the steps it waits on. When the
//! run's result is applied, the handler calls [`plan_children`] to check the
//! plan against the type's spawn rule and turn it into one `task_created`
//! per child, then writes them all in one transaction. The check is pure,
//! like [`crate::decide`]: ids come from the caller.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::event::EventKind;
use crate::ids::TaskId;
use crate::machine::Rejection;
use crate::selector::Selector;
use crate::task::{NewTask, Source, Task, TaskState};

/// The `source.system` of a task a pipeline created.
pub const PIPELINE_SOURCE: &str = "pipeline";

/// The longest step name: it goes into the child's idempotency key.
pub const MAX_STEP_LEN: usize = 64;

/// What a pipeline type may spawn, from its policy's `spawn` block. Core has
/// no defaults: the caller reads them from the policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpawnLimits {
    /// The task types a plan may name.
    pub types: Vec<String>,
    /// The most children one run may create.
    pub max_children: usize,
    /// How deep the tree may go: a run with no parent is at depth 0 and its
    /// children at depth 1, so `max_depth: 1` allows children but no
    /// grandchildren.
    pub max_depth: u32,
}

/// A pipeline run's result, as its type's `output_schema` describes it.
/// Keys other than `children` are kept in the result but ignored here.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Plan {
    pub children: Vec<PlanStep>,
}

/// One child in a plan.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlanStep {
    /// Unique within the plan; other steps name it in `deps`.
    pub step: String,
    #[serde(rename = "type")]
    pub task_type: String,
    pub title: String,
    #[serde(default)]
    pub inputs: Value,
    /// Step names this child waits on.
    #[serde(default)]
    pub deps: Vec<String>,
    /// What the child adds to its type's `claim.requires` (week 7, design
    /// decision 18). Like a creator's, it can only narrow who may claim.
    #[serde(default, skip_serializing_if = "Selector::is_empty")]
    pub requires: Selector,
    /// Whether the child also takes its run's requirements. A child does
    /// not, unless the plan says so here.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub inherit_requires: bool,
}

/// A child the gate will create.
#[derive(Debug, Clone, PartialEq)]
pub struct Child {
    pub id: TaskId,
    pub step: String,
    pub task: NewTask,
    /// `blocked` when it has deps (its siblings, all new), else `queued`.
    pub state: TaskState,
}

impl Child {
    /// The `task_created` event that creates it.
    pub fn event(&self) -> EventKind {
        EventKind::TaskCreated {
            task: self.task.clone(),
            state: self.state,
        }
    }
}

/// The idempotency key of a run's child: `<run id>:<step>`.
pub fn child_key(run: TaskId, step: &str) -> String {
    format!("{run}:{step}")
}

/// Check a run's plan and turn it into the children to create.
///
/// `run_depth` is the run's own depth (0 for a task with no parent). The
/// checks, in order: the result parses as a plan; it has at most
/// `max_children` children; they would sit no deeper than `max_depth`; each
/// step has a valid, unique name, a type the spawn rule lists and a title;
/// each dep names another step of the plan, once; and the deps have no
/// cycle. Any failure is [`Rejection::InvalidPlan`] and nothing is created.
///
/// `mint` gives each child its id, in plan order. Each child gets the run as
/// parent, the run's priority, source `pipeline` with the key as external
/// id, and the idempotency key [`child_key`]. Its `requires` are the
/// step's, after the run's when the step sets `inherit_requires`; the
/// caller joins them to the child type's `claim.requires`.
pub fn plan_children(
    run: &Task,
    result: &Value,
    limits: &SpawnLimits,
    run_depth: u32,
    mut mint: impl FnMut() -> TaskId,
) -> Result<Vec<Child>, Rejection> {
    let plan: Plan = serde_json::from_value(result.clone())
        .map_err(|e| bad(format!("the result is not a plan: {e}")))?;
    let steps = &plan.children;
    if steps.len() > limits.max_children {
        return Err(bad(format!(
            "{} children, the {} spawn rule allows at most {}",
            steps.len(),
            run.task_type,
            limits.max_children
        )));
    }
    let depth = run_depth.saturating_add(1);
    if !steps.is_empty() && depth > limits.max_depth {
        return Err(bad(format!(
            "children would be at depth {depth}, the {} spawn rule allows at most {}",
            run.task_type, limits.max_depth
        )));
    }

    let mut index = BTreeMap::new();
    for (n, step) in steps.iter().enumerate() {
        check_step_name(&step.step)?;
        if index.insert(step.step.as_str(), n).is_some() {
            return Err(bad(format!("step {:?} appears twice", step.step)));
        }
        if !limits.types.contains(&step.task_type) {
            return Err(bad(format!(
                "step {:?}: the {} spawn rule does not allow type {:?}",
                step.step, run.task_type, step.task_type
            )));
        }
        if step.title.trim().is_empty() {
            return Err(bad(format!("step {:?}: title is empty", step.step)));
        }
        if let Err(reason) = step.requires.check_len() {
            return Err(bad(format!("step {:?}: {reason}", step.step)));
        }
    }
    for step in steps {
        let mut seen = BTreeSet::new();
        for dep in &step.deps {
            if dep == &step.step {
                return Err(bad(format!("step {:?} depends on itself", step.step)));
            }
            if !index.contains_key(dep.as_str()) {
                return Err(bad(format!(
                    "step {:?} depends on {dep:?}, which is not a step of the plan",
                    step.step
                )));
            }
            if !seen.insert(dep.as_str()) {
                return Err(bad(format!(
                    "step {:?} lists {dep:?} twice in deps",
                    step.step
                )));
            }
        }
    }
    if let Some(step) = first_in_cycle(steps, &index) {
        return Err(bad(format!(
            "the deps form a cycle through step {:?}",
            step
        )));
    }

    let ids: Vec<TaskId> = steps.iter().map(|_| mint()).collect();
    Ok(steps
        .iter()
        .zip(&ids)
        .map(|(step, id)| {
            let key = child_key(run.id, &step.step);
            let deps: Vec<TaskId> = step.deps.iter().map(|d| ids[index[d.as_str()]]).collect();
            let state = if deps.is_empty() {
                TaskState::Queued
            } else {
                TaskState::Blocked
            };
            Child {
                id: *id,
                step: step.step.clone(),
                task: NewTask {
                    task_type: step.task_type.clone(),
                    title: step.title.clone(),
                    inputs: step.inputs.clone(),
                    deps,
                    parent: Some(run.id),
                    priority: run.priority,
                    source: Source {
                        system: PIPELINE_SOURCE.to_owned(),
                        external_id: Some(key.clone()),
                        url: None,
                    },
                    idempotency_key: Some(key),
                    // The child's type's floor goes first: the handler
                    // joins this to it, as for any create.
                    requires: if step.inherit_requires {
                        run.requires.join(&step.requires)
                    } else {
                        step.requires.clone()
                    },
                },
                state,
            }
        })
        .collect())
}

/// A step name goes into an idempotency key: 1 to 64 letters, digits, `.`,
/// `_` or `-`.
fn check_step_name(step: &str) -> Result<(), Rejection> {
    let valid = !step.is_empty()
        && step.len() <= MAX_STEP_LEN
        && step
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if valid {
        Ok(())
    } else {
        Err(bad(format!(
            "step name {step:?} must be 1 to {MAX_STEP_LEN} letters, digits, dots, dashes or underscores"
        )))
    }
}

/// A step that sits on a cycle of deps, if any (Kahn's algorithm: whatever
/// cannot be ordered is on or behind a cycle).
fn first_in_cycle<'p>(steps: &'p [PlanStep], index: &BTreeMap<&str, usize>) -> Option<&'p str> {
    let mut waiting: Vec<usize> = steps.iter().map(|s| s.deps.len()).collect();
    let mut dependants: Vec<Vec<usize>> = vec![Vec::new(); steps.len()];
    for (n, step) in steps.iter().enumerate() {
        for dep in &step.deps {
            dependants[index[dep.as_str()]].push(n);
        }
    }
    let mut ready: Vec<usize> = (0..steps.len()).filter(|&n| waiting[n] == 0).collect();
    let mut ordered = 0;
    while let Some(n) = ready.pop() {
        ordered += 1;
        for &d in &dependants[n] {
            waiting[d] -= 1;
            if waiting[d] == 0 {
                ready.push(d);
            }
        }
    }
    if ordered == steps.len() {
        return None;
    }
    (0..steps.len())
        .find(|&n| waiting[n] > 0)
        .map(|n| steps[n].step.as_str())
}

fn bad(reason: String) -> Rejection {
    Rejection::InvalidPlan { reason }
}
