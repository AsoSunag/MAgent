# Concepts

MAgent is a task board. Agents, people working with an agent and people on their own all take work from it the same way, and rules in code decide who may take what and whose result is applied without a person looking at it. This page defines the words the rest of the docs use. [design-decisions.md](design-decisions.md) says why it is built this way, and [development.md](development.md) has the API and CLI reference.

## Task

A unit of work: a type, a title, inputs, an optional list of tasks it depends on (`deps`), a priority and, once it is finished, a result. Every task is created and changed through one write path, a command sent to the board's HTTP API, whether it comes from a person at the CLI, a pipeline or a GitHub issue.

A task moves through these states:

```text
blocked ──(last dep done)──▶ queued ──claim──▶ claimed ──first heartbeat──▶ in_progress
                               ▲                  │                              │
                               │     release, lease expiry or worker disabled    │
                               └──────────────────┴──────────────────────────────┤
                               │                                               submit
                               │                                                 ▼
                               └────────reject (with feedback)───────── awaiting_approval ──approve──▶ done
                                                                    (L3 and L4 skip it: applied on submit)

cancelled: from blocked, queued, claimed or in_progress, by the task's creator or an admin
```

The task row is a projection: it is rebuilt exactly by replaying the task's events, and each event bumps the task's `version`. A change sent with a stale `expected_version` is refused with 409, so two writers never overwrite each other.

## Task type

A YAML file in `policies/`, one per type. It is the policy for every task of that type: who may create it, who may claim it, its autonomy level, who may approve its results, its lease length, how long attached transcripts are kept, and the JSON Schemas its inputs and results must match. The board reads the files at startup and refuses to start if one is broken. The files seed a new board: each type is written to the event log as `policy_created`, and from then on the log, not the file, is the type's policy (`board policy export` writes it back to the files). See [Defining a task type](../README.md#defining-a-task-type).

## Worker

Anything that claims tasks. A worker is registered by an admin (`board worker register`) and gets a token bound to its record. There are five kinds:

- `agent`: a program, such as the reference worker on the Claude Agent SDK.
- `human`: a person, working the task however they like.
- `copilot`: a person working with an assistant. They claim like a person, but cannot approve through this record.
- `connector`: an intake such as the GitHub one. It may create, update, cancel and comment, and never claim, submit or approve.
- `scaler`: the autoscaler. It reads demand and starts and stops the workers of the pools it may scale, and does nothing else.

A claim checks both sides: the worker lists the type in its capabilities, and the type's `claim` rule allows the worker. An admin can also give a worker labels, `key=value` facts such as `gpu=true` or `net=internal`, with `--label` at registration or `board worker labels`; a worker never sets its own (design decision 18). A task can require labels, such as `gpu=true`, `region in (eu, fr)`, `gpu` or `!gpu`: the type's `claim.requires` sets the floor, and whoever creates a task, or a plan step, can only add to it. A claim succeeds only if the worker's labels meet every requirement; a claim of the next task skips the tasks the worker cannot take, and a task no worker can take is shown as unmatched. Since week 7 a board can also hold pools: kinds of agent worker, with their labels and limits, that a scaler may start when matching tasks wait. Pools are seeded from `pools/*.yaml` and only an admin person changes one; `board demand` shows the waiting work and which workers and pools could take it (design decision 19; [laptop.md](laptop.md) shows one grow and shrink). A person may also claim an agent worker as their copilot for one task: the worker proposes a result in a chat on the task page, and only the person submits it (design decision 20). Each worker reports a version (for an agent, the package version, the model and a hash of the prompt), and every result records the version that produced it.

## Lease

A claim is a lease, not a lock. The worker renews it with heartbeats; if it stops (a crash, a lost network, a hung model call), the lease expires after the type's `lease_seconds` and the board's sweeper puts the task back in the queue. Only one worker holds a task at a time, and a cancelled task's lease answers the holder's next call with 410, so it stops instead of retrying.

## Autonomy ladder

Each task type sits on one rung. The rung says who is accountable for the result, not which tools are used:

| Rung | Who claims | What happens to the result | In the demo |
|---|---|---|---|
| L0 | A person, with any tools they like | A person approves it | `sign-off` |
| L1 | A person, from an agent's draft | A person approves it | |
| L2 | An agent | A person approves each result | `release-notes.draft` |
| L3 | An agent | Applied on submit, except a deterministic sample a person reviews: the type's first result, then one in every `review.sample_every` | `translate` |
| L4 | An agent | Applied on submit | `summarise-pr`, `release-notes.run` |

A type moves up the ladder when a person decides, on the evidence of its metrics. The change is an `autonomy_changed` event on the type's policy, with who made it, why and the type's counts at that moment.

## Approval gate

The code that applies a result. At L0 to L2, and for a sampled L3 result, the task waits in `awaiting_approval` until a person approves it (it is done) or rejects it with feedback (it goes back to the queue, feedback attached, for the next attempt). Only people approve: a policy that lists an agent, a pipeline or a connector as an approver stops the board at startup, and nobody may approve a result they submitted, unless they use the admin token, so one person can run a board on their own.

## Pipeline

A task type whose result is a plan: a list of child tasks with their deps. The worker only proposes the plan; the approval gate checks it against the type's `spawn` rule (allowed types, `max_children`, `max_depth`, no cycles) and creates every child in one transaction, or none. A child waits `blocked` until its deps are done, and its claim carries their results. `release-notes.run` is the demo's pipeline: one run shows L4, L3, L2 and L0.

## Event log

Every change is an event, appended to a table that refuses updates and deletes: task created, claimed, heartbeat, submitted, approved, rejected, cancelled, worker registered, token rotated, and every refused command too (`command_rejected`), so the log shows what was attempted as well as what happened. The tasks and workers tables are folds of it (`board replay --check` proves they match), and the ladder metrics are counted from it.

## Metrics

`board metrics` counts, per task type and per worker version, the results submitted, applied without review, approved and rejected by a person, and resubmitted after a rejection, and prints two rates: the approval rate (approved over reviewed) and the rework rate (reworked over submitted). They are the evidence for moving a type up, or back down after a new model or prompt.

## Session transcript

When a person works a task with Claude Code, the session's transcript can go with the result, so the reviewer sees how it was made. The CLI redacts it before upload, the person confirms each session on submit, and the board keeps it for the type's `transcripts.retain_days`, readable only by the people the policy names. See [design-decisions.md](design-decisions.md#10-personal-agent-sessions-are-part-of-the-task-record) for what that means in a workplace.

## Intake

A connector that turns events in another tool into task commands. The GitHub intake turns an issue with a label a policy lists (such as `task:release-notes`) into a task, writes the task's state back as one status comment and a label, and closes the issue when the run ships. It holds a connector token, so it can do nothing a person at the CLI could not.
