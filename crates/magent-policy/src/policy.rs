use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

use magent_core::{ActorKind, Autonomy, NewTaskType, Selector, SpawnLimits, TypePolicy, WorkerId};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The longest claim a policy may set, one day. A worker that needs longer
/// heartbeats.
pub const MAX_LEASE_SECONDS: i64 = 86_400;

/// One task type's policy, checked and with its schemas compiled.
#[derive(Debug)]
pub struct Policy {
    task_type: String,
    description: Option<String>,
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
    /// The policy in the shape of a policy file, every default filled in:
    /// what `policy_created` records and `board policy export` writes.
    doc: Value,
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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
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
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TranscriptsRule {
    /// Days from attachment until the sweeper deletes the file and writes
    /// `transcript_expired`.
    #[serde(default = "TranscriptsRule::default_retain_days")]
    pub retain_days: u32,
    /// Who may read them besides admins, the task's creator and the
    /// submitter. Left out, the type's `approve` rule decides.
    #[serde(default, skip_serializing_if = "Option::is_none")]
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
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReadRule {
    #[serde(default = "ApproveRule::default_kinds")]
    pub kinds: Vec<ActorKind>,
    /// The human workers allowed to read. Absent means any person.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workers: Option<Vec<WorkerId>>,
}

/// What a pipeline type's run may create when its result is applied (week
/// 3, D9). The result is then a plan, which the gate checks against this
/// rule before it creates the children in one transaction.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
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
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CreateRule {
    pub kinds: Vec<ActorKind>,
}

/// Who may claim a task of the type, and so hold its lease.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ClaimRule {
    pub kinds: Vec<ActorKind>,
    /// The workers allowed to claim. Absent means any worker whose
    /// capabilities list the type.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workers: Option<Vec<WorkerId>>,
    /// What every task of the type requires of the claiming worker's labels
    /// (week 7, design decision 18), such as `[net=internal]`. A task's
    /// creator, or a plan, may add to it, never take away.
    #[serde(default, skip_serializing_if = "Selector::is_empty")]
    pub requires: Selector,
    /// How many tasks of the type may be claimed at once, whoever claims
    /// them (week 7, day 6), such as 2 for a type that calls a rate-limited
    /// API. No limit if absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_concurrent: Option<u32>,
}

/// Who may approve or reject a result that awaits approval (week 2, the
/// approval gate). Only people: the loader refuses any other kind, and the
/// submitter of a result can never review it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ApproveRule {
    #[serde(default = "ApproveRule::default_kinds")]
    pub kinds: Vec<ActorKind>,
    /// The human workers allowed to review. Absent means any person.
    #[serde(default, skip_serializing_if = "Option::is_none")]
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

/// The file as written, before checks. Serialised, with every default
/// filled in, it is the policy's document: the keys in file order, and
/// optional blocks left out when absent.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct PolicyFile {
    #[serde(rename = "type")]
    task_type: String,
    /// What the type is for, in a sentence (week 6): shown by the UI and
    /// the MCP server. Optional; seed files may leave it out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    description: Option<String>,
    autonomy: Autonomy,
    create: CreateRule,
    claim: ClaimRule,
    #[serde(default)]
    approve: ApproveRule,
    lease_seconds: i64,
    input_schema: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    output_schema: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    spawn: Option<SpawnRule>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    review: Option<ReviewRule>,
    #[serde(default)]
    transcripts: TranscriptsRule,
    #[serde(default, skip_serializing_if = "IntakeRule::is_empty")]
    intake: IntakeRule,
}

impl IntakeRule {
    /// No intake at all: the type takes no outside work.
    pub fn is_empty(&self) -> bool {
        self.github.is_none()
    }
}

/// The longest `description` a policy may hold.
pub const MAX_DESCRIPTION_CHARS: usize = 500;

/// The lease a type created on the board starts with: the chore's.
pub const TEMPLATE_LEASE_SECONDS: i64 = 600;

/// Whether `name` may name a new task type: 1 to 64 characters, lowercase
/// letters, digits, `-`, `_` and `.`, starting with a letter or a digit, so
/// it is also a safe file name for `board policy export`.
pub fn check_type_name(name: &str) -> Result<(), String> {
    let ok = (1..=64).contains(&name.len())
        && name
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_' | '.'))
        && !name.contains("..");
    if ok {
        Ok(())
    } else {
        Err(format!(
            "type: {name:?} is not a task type name: use 1 to 64 lowercase letters, digits, \
             '-', '_' and '.', starting with a letter or a digit"
        ))
    }
}

/// A rung above L2 applies results without a person, so the board must be
/// able to check them: such a type needs an output schema (week 6, design
/// decision 16). Checked when a person creates a type or moves it up, not
/// when a file is loaded, so no existing policy stops loading.
pub fn check_rung(autonomy: Autonomy, has_output_schema: bool) -> Result<(), String> {
    if autonomy > Autonomy::L2 && !has_output_schema {
        Err(format!(
            "output_schema: a type at {autonomy:?} applies results without a person, so it needs an \
             output schema; L0 to L2 do not"
        ))
    } else {
        Ok(())
    }
}

/// The header `board policy export` writes above each file.
const EXPORT_HEADER: &str = "# Exported from the board's event log by `board policy export`.\n\
# The board's log is the policy: editing this file changes a new board, not this one.\n";

impl Policy {
    /// Parse and check one policy file's text. The reason names the key at
    /// fault.
    pub fn from_yaml(text: &str) -> Result<Policy, String> {
        let file: PolicyFile = serde_saphyr::from_str(text).map_err(|e| e.to_string())?;
        Policy::from_file(file)
    }

    /// Parse and check a policy document, as `policy_created` holds it and
    /// the `policies` table keeps it (week 6, design decision 16): the same
    /// checks as a file.
    pub fn from_value(doc: &Value) -> Result<Policy, String> {
        let file: PolicyFile = serde_json::from_value(doc.clone()).map_err(|e| e.to_string())?;
        Policy::from_file(file)
    }

    /// The policy as a policy file, for `board policy export`. Loading it
    /// back gives the same document.
    pub fn to_yaml(&self) -> String {
        let file: PolicyFile =
            serde_json::from_value(self.doc.clone()).expect("a checked document is a policy file");
        let body = serde_saphyr::to_string(&file).expect("a policy file serialises to YAML");
        format!("{EXPORT_HEADER}{body}")
    }

    /// A new type from the chore template (week 6, design decision 16):
    /// people create it, a person (or their copilot) claims it, any other
    /// person approves it, and a claim lasts ten minutes. The person picks
    /// the name, the description, the rung and the schemas. Checked like a
    /// file, plus [`check_type_name`] and [`check_rung`].
    pub fn from_template(new: &NewTaskType) -> Result<Policy, String> {
        check_type_name(&new.name)?;
        check_rung(new.autonomy, new.output_schema.is_some())?;
        let mut doc = serde_json::json!({
            "type": new.name,
            "autonomy": new.autonomy,
            "create": { "kinds": ["human"] },
            "claim": { "kinds": ["human"] },
            "approve": { "kinds": ["human"] },
            "lease_seconds": TEMPLATE_LEASE_SECONDS,
            "input_schema": new
                .input_schema
                .clone()
                .unwrap_or_else(|| serde_json::json!({ "type": "object" })),
        });
        let fields = doc.as_object_mut().expect("an object");
        if let Some(description) = new.description.as_deref().map(str::trim)
            && !description.is_empty()
        {
            fields.insert("description".into(), description.into());
        }
        if let Some(output) = &new.output_schema {
            fields.insert("output_schema".into(), output.clone());
        }
        Policy::from_value(&doc)
    }

    fn from_file(file: PolicyFile) -> Result<Policy, String> {
        let doc = serde_json::to_value(&file).map_err(|e| e.to_string())?;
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
        // A scaler starts workers; it never creates work (design decision
        // 19), and its token could not anyway.
        if file.create.kinds.contains(&ActorKind::Scaler) {
            return Err("create.kinds: a scaler never creates tasks".to_owned());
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
        file.claim
            .requires
            .check_len()
            .map_err(|reason| format!("claim.{reason}"))?;
        if file.claim.max_concurrent == Some(0) {
            return Err("claim.max_concurrent: at least 1, or left out for no limit".to_owned());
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
        if file
            .description
            .as_ref()
            .is_some_and(|d| d.chars().count() > MAX_DESCRIPTION_CHARS)
        {
            return Err(format!(
                "description: must be at most {MAX_DESCRIPTION_CHARS} characters"
            ));
        }
        Ok(Policy {
            task_type: file.task_type,
            description: file.description,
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
            doc,
        })
    }

    /// The policy in the shape of a policy file, every default filled in.
    pub fn doc(&self) -> &Value {
        &self.doc
    }

    pub fn task_type(&self) -> &str {
        &self.task_type
    }

    /// What the type is for, if its policy says.
    pub fn description(&self) -> Option<&str> {
        self.description.as_deref()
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
            requires: self.claim.requires.clone(),
            max_concurrent: self.claim.max_concurrent,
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
    /// Where each type was defined: its file, or `board:<type>` for a set
    /// read from the board's log.
    sources: BTreeMap<String, PathBuf>,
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
        let loaded = files
            .into_iter()
            .map(|file| {
                let policy = load_file(&file);
                (file, policy)
            })
            .collect();
        PolicySet::assemble(loaded)
    }

    /// The set the board's log holds (week 6, design decision 16): each
    /// task type's policy document, checked as a file would be, and the set
    /// checked as a directory would be. A broken document names the type
    /// as `board:<type>` in place of a file.
    pub fn from_docs<'a>(
        docs: impl IntoIterator<Item = (&'a str, &'a Value)>,
    ) -> Result<PolicySet, LoadError> {
        let loaded = docs
            .into_iter()
            .map(|(task_type, doc)| {
                let policy = Policy::from_value(doc).and_then(|policy| {
                    if policy.task_type() == task_type {
                        Ok(policy)
                    } else {
                        Err(format!(
                            "type {} is stored as {task_type}",
                            policy.task_type()
                        ))
                    }
                });
                (PathBuf::from(format!("board:{task_type}")), policy)
            })
            .collect();
        PolicySet::assemble(loaded)
    }

    /// Check a set: each policy on its own first, then the rules between
    /// them. Fails with every problem, each under the file it came from.
    fn assemble(loaded: Vec<(PathBuf, Result<Policy, String>)>) -> Result<PolicySet, LoadError> {
        let mut set = PolicySet::default();
        // Which file defined each type, to name both when one repeats (as
        // `x.yaml` and `x.yml` can).
        let mut defined_in: BTreeMap<String, PathBuf> = BTreeMap::new();
        let mut errors = Vec::new();
        for (file, loaded) in loaded {
            match loaded {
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
            set.sources = defined_in;
            Ok(set)
        } else {
            errors.sort_by(|a, b| a.file.cmp(&b.file));
            Err(LoadError { errors })
        }
    }

    /// Where a type was defined: its file, or `board:<type>` for a set read
    /// from the board's log. `None` for an unknown type or a set built with
    /// [`PolicySet::from_policies`].
    pub fn source(&self, task_type: &str) -> Option<&Path> {
        self.sources.get(task_type).map(PathBuf::as_path)
    }

    /// Every policy, in type order.
    pub fn iter(&self) -> impl Iterator<Item = &Policy> {
        self.policies.values()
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
            sources: BTreeMap::new(),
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
