use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

use magent_core::{ActorKind, Autonomy, SpawnLimits, TypePolicy, WorkerId};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The longest claim a policy may set, one day. A worker that needs longer
/// heartbeats.
pub const MAX_LEASE_SECONDS: i64 = 86_400;

/// One task type's policy, checked and with its schemas compiled.
#[derive(Debug)]
pub struct Policy {
    task_type: String,
    autonomy: Autonomy,
    create: CreateRule,
    claim: ClaimRule,
    approve: ApproveRule,
    lease_seconds: i64,
    input_schema: Schema,
    output_schema: Option<Schema>,
    spawn: Option<SpawnRule>,
    review: ReviewRule,
    transcripts: TranscriptsRule,
    intake: IntakeRule,
}

/// Where outside work comes in as tasks of the type (week 3, D10). The
/// connectors read it from `GET /policies`; the board itself only checks
/// that no two types claim the same label.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct IntakeRule {
    /// GitHub issues carrying this label become tasks of the type.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github: Option<GithubIntake>,
}

/// The GitHub intake for one type: a label.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GithubIntake {
    pub label: String,
}

/// How often a person reviews an L3 result (week 3, T2.3): the first result
/// of the type, then one in every `sample_every`, counted per task type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewRule {
    #[serde(default = "ReviewRule::default_sample_every")]
    pub sample_every: u32,
}

impl ReviewRule {
    pub const DEFAULT_SAMPLE_EVERY: u32 = 5;

    fn default_sample_every() -> u32 {
        Self::DEFAULT_SAMPLE_EVERY
    }

    /// Whether the `n`th L3 result of the type (counting from 1) is held
    /// for review: the 1st, then every `sample_every`th after it.
    pub fn samples(&self, n: u64) -> bool {
        n >= 1 && (n - 1).is_multiple_of(u64::from(self.sample_every.max(1)))
    }
}

impl Default for ReviewRule {
    fn default() -> Self {
        ReviewRule {
            sample_every: Self::DEFAULT_SAMPLE_EVERY,
        }
    }
}

/// How long a type's session transcripts are kept, and who may read them
/// (week 3, T2.4, carried over from the week 2 gate review).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TranscriptsRule {
    /// Days from attachment until the sweeper deletes the file and writes
    /// `transcript_expired`.
    #[serde(default = "TranscriptsRule::default_retain_days")]
    pub retain_days: u32,
    /// Who may read them besides admins, the task's creator and the
    /// submitter. Left out, the type's `approve` rule decides.
    #[serde(default)]
    pub read: Option<ReadRule>,
}

impl TranscriptsRule {
    pub const DEFAULT_RETAIN_DAYS: u32 = 90;

    fn default_retain_days() -> u32 {
        Self::DEFAULT_RETAIN_DAYS
    }
}

impl Default for TranscriptsRule {
    fn default() -> Self {
        TranscriptsRule {
            retain_days: Self::DEFAULT_RETAIN_DAYS,
            read: None,
        }
    }
}

/// Who may read a type's transcripts, like `approve`: people only.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadRule {
    #[serde(default = "ApproveRule::default_kinds")]
    pub kinds: Vec<ActorKind>,
    /// The human workers allowed to read. Absent means any person.
    #[serde(default)]
    pub workers: Option<Vec<WorkerId>>,
}

/// What a pipeline type's run may create when its result is applied (week
/// 3, D9). The result is then a plan, which the gate checks against this
/// rule before it creates the children in one transaction.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpawnRule {
    /// The task types a plan may name. Each must be a known type whose
    /// `create.kinds` lets a pipeline create it.
    pub types: Vec<String>,
    /// The most children one run may create; at least 1.
    pub max_children: usize,
    /// How deep the tree may go below a run with no parent; at least 1.
    pub max_depth: u32,
}

impl SpawnRule {
    /// The values `magent_core::plan_children` takes.
    pub fn limits(&self) -> SpawnLimits {
        SpawnLimits {
            types: self.types.clone(),
            max_children: self.max_children,
            max_depth: self.max_depth,
        }
    }
}

/// Who may create a task of the type. Update and cancel do not follow it:
/// since week 2 (change B) only the task's creator, or an admin, may change
/// or withdraw a task.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateRule {
    pub kinds: Vec<ActorKind>,
}

/// Who may claim a task of the type, and so hold its lease.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClaimRule {
    pub kinds: Vec<ActorKind>,
    /// The workers allowed to claim. Absent means any worker whose
    /// capabilities list the type.
    #[serde(default)]
    pub workers: Option<Vec<WorkerId>>,
}

/// Who may approve or reject a result that awaits approval (week 2, the
/// approval gate). Only people: the loader refuses any other kind, and the
/// submitter of a result can never review it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApproveRule {
    #[serde(default = "ApproveRule::default_kinds")]
    pub kinds: Vec<ActorKind>,
    /// The human workers allowed to review. Absent means any person.
    #[serde(default)]
    pub workers: Option<Vec<WorkerId>>,
}

impl ApproveRule {
    fn default_kinds() -> Vec<ActorKind> {
        vec![ActorKind::Human]
    }
}

impl Default for ApproveRule {
    /// A policy with no `approve` block: any person may review.
    fn default() -> Self {
        ApproveRule {
            kinds: ApproveRule::default_kinds(),
            workers: None,
        }
    }
}

/// A JSON Schema from a policy file, compiled once at load.
pub struct Schema {
    source: Value,
    validator: jsonschema::Validator,
}

impl fmt::Debug for Schema {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Schema").field(&self.source).finish()
    }
}

impl Schema {
    /// Compile a schema. The schema itself is checked against its
    /// meta-schema; with no HTTP or file resolver built in, a remote `$ref`
    /// fails here instead of being fetched.
    pub fn compile(source: Value) -> Result<Self, String> {
        if !source.is_object() {
            return Err("must be a mapping (a JSON Schema object)".to_owned());
        }
        let validator = jsonschema::validator_for(&source).map_err(|e| e.to_string())?;
        Ok(Schema { source, validator })
    }

    pub fn source(&self) -> &Value {
        &self.source
    }

    /// Check a value. On failure, the reason lists up to three problems, each
    /// with its JSON pointer (empty for the root).
    pub fn check(&self, value: &Value) -> Result<(), String> {
        const SHOWN: usize = 3;
        let problems: Vec<String> = self
            .validator
            .iter_errors(value)
            .map(|e| {
                let path = e.instance_path().to_string();
                if path.is_empty() {
                    e.to_string()
                } else {
                    format!("{path}: {e}")
                }
            })
            .collect();
        match problems.len() {
            0 => Ok(()),
            n if n <= SHOWN => Err(problems.join("; ")),
            n => Err(format!(
                "{}; and {} more",
                problems[..SHOWN].join("; "),
                n - SHOWN
            )),
        }
    }
}

/// The file as written, before checks.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PolicyFile {
    #[serde(rename = "type")]
    task_type: String,
    autonomy: Autonomy,
    create: CreateRule,
    claim: ClaimRule,
    #[serde(default)]
    approve: ApproveRule,
    lease_seconds: i64,
    input_schema: Value,
    #[serde(default)]
    output_schema: Option<Value>,
    #[serde(default)]
    spawn: Option<SpawnRule>,
    #[serde(default)]
    review: Option<ReviewRule>,
    #[serde(default)]
    transcripts: TranscriptsRule,
    #[serde(default)]
    intake: IntakeRule,
}

impl Policy {
    /// Parse and check one policy file's text. The reason names the key at
    /// fault.
    pub fn from_yaml(text: &str) -> Result<Policy, String> {
        let file: PolicyFile = serde_saphyr::from_str(text).map_err(|e| e.to_string())?;
        if file.task_type.trim().is_empty() {
            return Err("type: must not be empty".to_owned());
        }
        if !(1..=MAX_LEASE_SECONDS).contains(&file.lease_seconds) {
            return Err(format!(
                "lease_seconds: must be between 1 and {MAX_LEASE_SECONDS}, got {}",
                file.lease_seconds
            ));
        }
        if file.create.kinds.is_empty() {
            return Err("create.kinds: must name at least one actor kind".to_owned());
        }
        if file.claim.kinds.is_empty() {
            return Err("claim.kinds: must name at least one actor kind".to_owned());
        }
        // decide() hands a lease only to an actor with a worker record: an
        // agent, or a person acting through a human or copilot worker (week 2
        // change A). Any other kind here could never claim: say so now.
        if let Some(kind) = file
            .claim
            .kinds
            .iter()
            .find(|k| !matches!(k, ActorKind::Agent | ActorKind::Human))
        {
            return Err(format!(
                "claim.kinds: only agents and humans can claim, found {}",
                kind.as_str()
            ));
        }
        if file.claim.workers.as_ref().is_some_and(Vec::is_empty) {
            return Err(
                "claim.workers: must name at least one worker, or be left out to allow any capable worker"
                    .to_owned(),
            );
        }
        // Only humans approve: a model, a pipeline or an intake never signs
        // off on work.
        if file.approve.kinds.is_empty() {
            return Err("approve.kinds: must name at least one actor kind".to_owned());
        }
        if let Some(kind) = file
            .approve
            .kinds
            .iter()
            .find(|k| !matches!(k, ActorKind::Human))
        {
            return Err(format!(
                "approve.kinds: only humans can approve, found {}",
                kind.as_str()
            ));
        }
        if file.approve.workers.as_ref().is_some_and(Vec::is_empty) {
            return Err(
                "approve.workers: must name at least one worker, or be left out to allow any person"
                    .to_owned(),
            );
        }
        if let Some(spawn) = &file.spawn {
            if spawn.types.is_empty() {
                return Err("spawn.types: must name at least one task type".to_owned());
            }
            if let Some(dup) = spawn
                .types
                .iter()
                .enumerate()
                .find(|(n, t)| spawn.types[..*n].contains(t))
                .map(|(_, t)| t)
            {
                return Err(format!("spawn.types: {dup} is listed twice"));
            }
            if spawn.max_children < 1 {
                return Err("spawn.max_children: must be at least 1".to_owned());
            }
            if spawn.max_depth < 1 {
                return Err(format!(
                    "spawn.max_depth: must be at least 1, got {}",
                    spawn.max_depth
                ));
            }
        }
        if let Some(review) = &file.review {
            if file.autonomy != Autonomy::L3 {
                return Err(format!(
                    "review: only an L3 type samples results for review, this type is {:?}",
                    file.autonomy
                ));
            }
            if review.sample_every < 1 {
                return Err("review.sample_every: must be at least 1".to_owned());
            }
        }
        if file.transcripts.retain_days < 1 {
            return Err("transcripts.retain_days: must be at least 1".to_owned());
        }
        if let Some(read) = &file.transcripts.read {
            // Agents and connectors never read a person's session.
            if read.kinds.is_empty() {
                return Err("transcripts.read.kinds: must name at least one actor kind".to_owned());
            }
            if let Some(kind) = read.kinds.iter().find(|k| !matches!(k, ActorKind::Human)) {
                return Err(format!(
                    "transcripts.read.kinds: only humans can read transcripts, found {}",
                    kind.as_str()
                ));
            }
            if read.workers.as_ref().is_some_and(Vec::is_empty) {
                return Err(
                    "transcripts.read.workers: must name at least one worker, or be left out to allow any person"
                        .to_owned(),
                );
            }
        }
        if let Some(github) = &file.intake.github
            && github.label.trim().is_empty()
        {
            return Err("intake.github.label: must not be empty".to_owned());
        }
        let input_schema =
            Schema::compile(file.input_schema).map_err(|e| format!("input_schema: {e}"))?;
        let output_schema = file
            .output_schema
            .map(Schema::compile)
            .transpose()
            .map_err(|e| format!("output_schema: {e}"))?;
        Ok(Policy {
            task_type: file.task_type,
            autonomy: file.autonomy,
            create: file.create,
            claim: file.claim,
            approve: file.approve,
            lease_seconds: file.lease_seconds,
            input_schema,
            output_schema,
            spawn: file.spawn,
            review: file.review.unwrap_or_default(),
            transcripts: file.transcripts,
            intake: file.intake,
        })
    }

    pub fn task_type(&self) -> &str {
        &self.task_type
    }

    pub fn autonomy(&self) -> Autonomy {
        self.autonomy
    }

    pub fn create(&self) -> &CreateRule {
        &self.create
    }

    pub fn claim(&self) -> &ClaimRule {
        &self.claim
    }

    pub fn approve(&self) -> &ApproveRule {
        &self.approve
    }

    pub fn lease_seconds(&self) -> i64 {
        self.lease_seconds
    }

    pub fn input_schema(&self) -> &Schema {
        &self.input_schema
    }

    pub fn output_schema(&self) -> Option<&Schema> {
        self.output_schema.as_ref()
    }

    /// The pipeline rule, for a type whose runs create children.
    pub fn spawn(&self) -> Option<&SpawnRule> {
        self.spawn.as_ref()
    }

    /// How often an L3 result waits for review.
    pub fn review(&self) -> &ReviewRule {
        &self.review
    }

    /// Transcript retention and readers.
    pub fn transcripts(&self) -> &TranscriptsRule {
        &self.transcripts
    }

    /// Where outside work comes in as tasks of the type.
    pub fn intake(&self) -> &IntakeRule {
        &self.intake
    }

    /// The values `magent_core::decide` takes from the policy.
    pub fn type_policy(&self) -> TypePolicy {
        TypePolicy {
            lease_seconds: self.lease_seconds,
            autonomy: self.autonomy,
        }
    }
}

/// One file that failed to load, and why.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{}: {reason}", file.display())]
pub struct PolicyError {
    pub file: PathBuf,
    pub reason: String,
}

/// Every file that failed to load. Startup stops on it.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub struct LoadError {
    pub errors: Vec<PolicyError>,
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "policies failed to load:")?;
        for error in &self.errors {
            write!(f, "\n  {error}")?;
        }
        Ok(())
    }
}

/// Every task type's policy, by type name.
#[derive(Debug, Default)]
pub struct PolicySet {
    policies: BTreeMap<String, Policy>,
}

impl PolicySet {
    /// Load every `*.yaml` (or `*.yml`) file in `dir`, one per task type.
    /// A file's name, less the extension, must equal its `type`, so
    /// `policies/release-notes.draft.yaml` holds `type: release-notes.draft`.
    ///
    /// Fails with every broken file, not only the first, and also when the
    /// directory holds no policy at all.
    pub fn load_dir(dir: impl AsRef<Path>) -> Result<PolicySet, LoadError> {
        let dir = dir.as_ref();
        let fail = |file: &Path, reason: String| LoadError {
            errors: vec![PolicyError {
                file: file.to_owned(),
                reason,
            }],
        };
        let entries = std::fs::read_dir(dir).map_err(|e| fail(dir, e.to_string()))?;
        let mut files = Vec::new();
        for entry in entries {
            let path = entry.map_err(|e| fail(dir, e.to_string()))?.path();
            let is_yaml = path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e == "yaml" || e == "yml");
            if is_yaml && path.is_file() {
                files.push(path);
            }
        }
        if files.is_empty() {
            return Err(fail(dir, "no policy files (*.yaml) found".to_owned()));
        }
        files.sort();

        let mut set = PolicySet::default();
        // Which file defined each type, to name both when one repeats (as
        // `x.yaml` and `x.yml` can).
        let mut defined_in: BTreeMap<String, PathBuf> = BTreeMap::new();
        let mut errors = Vec::new();
        for file in files {
            match load_file(&file) {
                Ok(policy) => match defined_in.get(policy.task_type()) {
                    Some(first) => errors.push(PolicyError {
                        reason: format!(
                            "type {} is already defined in {}",
                            policy.task_type(),
                            first.display()
                        ),
                        file,
                    }),
                    None => {
                        defined_in.insert(policy.task_type.clone(), file);
                        set.policies.insert(policy.task_type.clone(), policy);
                    }
                },
                Err(reason) => errors.push(PolicyError { file, reason }),
            }
        }
        // A spawn rule names other types: check them once every file is in.
        for (task_type, policy) in &set.policies {
            if let Err(reason) = set.check_spawn(policy) {
                errors.push(PolicyError {
                    file: defined_in[task_type].clone(),
                    reason,
                });
            }
        }
        // One GitHub label maps to one type, or an issue would start two.
        let mut labels: BTreeMap<&str, &str> = BTreeMap::new();
        for (task_type, policy) in &set.policies {
            let Some(github) = &policy.intake().github else {
                continue;
            };
            match labels.get(github.label.as_str()) {
                Some(first) => errors.push(PolicyError {
                    file: defined_in[task_type].clone(),
                    reason: format!(
                        "intake.github.label: {} is already the label of {first}",
                        github.label
                    ),
                }),
                None => {
                    labels.insert(&github.label, task_type);
                }
            }
        }
        if errors.is_empty() {
            Ok(set)
        } else {
            errors.sort_by(|a, b| a.file.cmp(&b.file));
            Err(LoadError { errors })
        }
    }

    /// A spawn rule may only name types the set knows, and only types a
    /// pipeline may create.
    fn check_spawn(&self, policy: &Policy) -> Result<(), String> {
        let Some(spawn) = policy.spawn() else {
            return Ok(());
        };
        for child in &spawn.types {
            let Some(target) = self.get(child) else {
                return Err(format!("spawn.types: unknown task type {child}"));
            };
            if !target.create().kinds.contains(&ActorKind::Pipeline) {
                return Err(format!(
                    "spawn.types: {child} does not let a pipeline create it (add pipeline to its create.kinds)"
                ));
            }
        }
        Ok(())
    }

    /// A set from policies already built, for tests and tools.
    pub fn from_policies(policies: impl IntoIterator<Item = Policy>) -> PolicySet {
        PolicySet {
            policies: policies
                .into_iter()
                .map(|p| (p.task_type.clone(), p))
                .collect(),
        }
    }

    pub fn get(&self, task_type: &str) -> Option<&Policy> {
        self.policies.get(task_type)
    }

    /// The task types, in name order.
    pub fn task_types(&self) -> impl Iterator<Item = &str> {
        self.policies.keys().map(String::as_str)
    }

    pub fn len(&self) -> usize {
        self.policies.len()
    }

    pub fn is_empty(&self) -> bool {
        self.policies.is_empty()
    }
}

fn load_file(file: &Path) -> Result<Policy, String> {
    let text = std::fs::read_to_string(file).map_err(|e| e.to_string())?;
    let policy = Policy::from_yaml(&text)?;
    let stem = file
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    if stem != policy.task_type() {
        return Err(format!(
            "type {} does not match the file name; name the file {}.yaml",
            policy.task_type(),
            policy.task_type()
        ));
    }
    Ok(policy)
}
