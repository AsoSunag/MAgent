//! Week 7, design decision 19: pool files.
//!
//! A pool describes one kind of worker the scaler may start: its
//! capabilities and labels, how a provider starts it, and its limits. One
//! YAML file per pool under `pools/` seeds a new board as `pool_created`;
//! from then on the log holds the pool and only an admin person changes it
//! (`pool_changed`). [`Pool`] checks a file or a stored document the same
//! way, and [`PoolSet::load_dir`] reads a directory of them.
//!
//! A pool may only start `agent` workers: a person is never started by a
//! scaler, so the loader refuses a pool that names `human`, `copilot` or
//! `connector`.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

use magent_core::{Labels, Worker, WorkerId, WorkerKind, WorkerStatus, check_labels};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::policy::{PolicyError, PolicySet};

/// The most slots, and so instances, one pool may have.
pub const MAX_POOL_SIZE: u32 = 64;

/// The longest pool name: its slots' worker ids add `-` and a number.
pub const MAX_POOL_NAME: usize = 48;

/// The header `board pool export` writes above each file.
const EXPORT_HEADER: &str = "# Exported from the board's event log by `board pool export`.\n\
# The board's log is the pool: editing this file changes a new board, not this one.\n";

/// A pool file, field for field: the shape `pool_created` and
/// `pool_changed` hold, every default filled in.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct PoolFile {
    pool: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    description: Option<String>,
    /// The provider that starts the pool's instances, by name: `process`,
    /// `docker`, `fake`, or an external provider.
    provider: String,
    /// What the provider needs to start one instance, such as an image and
    /// a command. The board keeps it as it is; the provider reads it. It is
    /// in the log for good and any valid token reads it (`GET /pools`), so
    /// it must never hold a secret: name an environment variable or a file
    /// the provider reads instead.
    #[serde(default)]
    start: Map<String, Value>,
    worker: WorkerTemplate,
    /// What one instance needs from the machine, such as `cpus: 0.5`,
    /// `memory: 512M` or `unreal: 1`. Kept for the provider (day 4).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    resources: BTreeMap<String, Value>,
    scale: ScaleRule,
}

/// The worker every slot of the pool is registered as.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerTemplate {
    /// Always `agent`.
    pub kind: WorkerKind,
    pub owner: String,
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub labels: Labels,
}

/// How many instances, and when to change them.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ScaleRule {
    #[serde(default)]
    pub min: u32,
    pub max: u32,
    /// Queued tasks one instance is expected to take on.
    #[serde(default = "ScaleRule::default_tasks_per_worker")]
    pub tasks_per_worker: u32,
    /// Stop an instance idle this long.
    #[serde(default = "ScaleRule::default_idle_seconds")]
    pub idle_seconds: u64,
    /// Between two changes to the pool.
    #[serde(default = "ScaleRule::default_cooldown_seconds")]
    pub cooldown_seconds: u64,
    /// The pool's budget: instance-hours per day. No budget if absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_worker_hours_per_day: Option<f64>,
}

impl ScaleRule {
    fn default_tasks_per_worker() -> u32 {
        1
    }
    fn default_idle_seconds() -> u64 {
        300
    }
    fn default_cooldown_seconds() -> u64 {
        30
    }
}

/// One pool, checked.
#[derive(Debug, Clone, PartialEq)]
pub struct Pool {
    file: PoolFile,
    /// The pool as a document, every default filled in: what the log holds.
    doc: Value,
}

/// Whether `name` may name a pool: 1 to [`MAX_POOL_NAME`] lowercase letters,
/// digits and `-`, starting with a letter and ending with a letter or a
/// digit, so its slots' worker ids (`drafters-1`) and its file name are
/// plain.
pub fn check_pool_name(name: &str) -> Result<(), String> {
    let ok = (1..=MAX_POOL_NAME).contains(&name.len())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && name.starts_with(|c: char| c.is_ascii_lowercase())
        && !name.ends_with('-');
    if ok {
        Ok(())
    } else {
        Err(format!(
            "pool: {name:?} must be 1 to {MAX_POOL_NAME} lowercase letters, digits or dashes, \
             starting with a letter and not ending with a dash"
        ))
    }
}

/// A provider's name: the same rule as a pool's.
fn check_provider(name: &str) -> Result<(), String> {
    check_pool_name(name).map_err(|_| {
        format!("provider: {name:?} must be lowercase letters, digits or dashes, such as process")
    })
}

impl Pool {
    /// Parse and check one pool file's text. The reason names the key at
    /// fault.
    pub fn from_yaml(text: &str) -> Result<Pool, String> {
        let file: PoolFile = serde_saphyr::from_str(text).map_err(|e| e.to_string())?;
        Pool::from_file(file)
    }

    /// Parse and check a pool document, as `pool_created` and
    /// `pool_changed` hold it: the same checks as a file.
    pub fn from_value(doc: &Value) -> Result<Pool, String> {
        let file: PoolFile = serde_json::from_value(doc.clone()).map_err(|e| e.to_string())?;
        Pool::from_file(file)
    }

    fn from_file(file: PoolFile) -> Result<Pool, String> {
        check_pool_name(&file.pool)?;
        check_provider(&file.provider)?;
        if let Some(description) = &file.description
            && description.chars().count() > crate::policy::MAX_DESCRIPTION_CHARS
        {
            return Err(format!(
                "description: at most {} characters",
                crate::policy::MAX_DESCRIPTION_CHARS
            ));
        }
        let worker = &file.worker;
        if worker.kind != WorkerKind::Agent {
            return Err(format!(
                "worker.kind: a pool only starts agent workers, not {}: a scaler never starts a \
                 person or an intake",
                worker.kind.as_str()
            ));
        }
        if worker.owner.trim().is_empty() {
            return Err("worker.owner: name the person answerable for the pool's workers".into());
        }
        if worker.capabilities.is_empty() {
            return Err("worker.capabilities: list at least one task type".into());
        }
        let mut seen = std::collections::BTreeSet::new();
        for capability in &worker.capabilities {
            if !seen.insert(capability) {
                return Err(format!("worker.capabilities: {capability} is listed twice"));
            }
        }
        check_labels(&worker.labels).map_err(|e| format!("worker.labels: {e}"))?;
        for key in file.resources.keys() {
            check_labels(&Labels::from([(key.clone(), "1".to_owned())]))
                .map_err(|_| format!("resources: {key:?} is not a plain name"))?;
        }
        for (key, value) in &file.resources {
            let ok = match value {
                Value::Number(n) => n.as_f64().is_some_and(|n| n > 0.0),
                Value::String(s) => !s.trim().is_empty(),
                _ => false,
            };
            if !ok {
                return Err(format!(
                    "resources.{key}: a positive number or an amount such as 512M"
                ));
            }
        }
        let scale = &file.scale;
        if scale.max > MAX_POOL_SIZE {
            return Err(format!("scale.max: at most {MAX_POOL_SIZE}"));
        }
        if scale.min > scale.max {
            return Err(format!(
                "scale.min: {} is above scale.max {}",
                scale.min, scale.max
            ));
        }
        if scale.tasks_per_worker == 0 {
            return Err("scale.tasks_per_worker: at least 1".into());
        }
        if let Some(hours) = scale.max_worker_hours_per_day
            && !(hours.is_finite() && hours > 0.0)
        {
            return Err("scale.max_worker_hours_per_day: a positive number of hours".into());
        }
        let doc = serde_json::to_value(&file).expect("a pool file serialises");
        Ok(Pool { file, doc })
    }

    /// The pool after an admin person's change: `changes` is a JSON merge
    /// patch (RFC 7396) over [`Pool::doc`], checked like a file. The name
    /// cannot change.
    pub fn changed(&self, changes: &Value) -> Result<Pool, String> {
        if !changes.is_object() {
            return Err(
                "changes: a mapping of the fields to change, such as {\"scale\": {\"max\": 5}}"
                    .into(),
            );
        }
        let mut doc = self.doc.clone();
        merge_patch(&mut doc, changes);
        if doc.get("pool").and_then(Value::as_str) != Some(self.name()) {
            return Err("pool: a pool's name cannot change".into());
        }
        Pool::from_value(&doc)
    }

    /// The pool as a pool file, for `board pool export`. Loading it back
    /// gives the same document.
    pub fn to_yaml(&self) -> String {
        let body = serde_saphyr::to_string(&self.file).expect("a pool file serialises to YAML");
        format!("{EXPORT_HEADER}{body}")
    }

    /// The pool as the log holds it, every default filled in.
    pub fn doc(&self) -> &Value {
        &self.doc
    }

    pub fn name(&self) -> &str {
        &self.file.pool
    }

    pub fn description(&self) -> Option<&str> {
        self.file.description.as_deref()
    }

    pub fn provider(&self) -> &str {
        &self.file.provider
    }

    pub fn worker(&self) -> &WorkerTemplate {
        &self.file.worker
    }

    pub fn scale(&self) -> &ScaleRule {
        &self.file.scale
    }

    /// What the provider needs to start one instance, as the pool holds it.
    pub fn start(&self) -> &Map<String, Value> {
        &self.file.start
    }

    /// What one instance needs from the machine, such as `cpus: 0.5`,
    /// `memory: 512M` or `unreal: 1`; empty for the provider's default.
    pub fn resources(&self) -> &BTreeMap<String, Value> {
        &self.file.resources
    }

    /// Whether an instance of the pool could take tasks of `task_type`.
    pub fn can_do(&self, task_type: &str) -> bool {
        self.file.worker.capabilities.iter().any(|c| c == task_type)
    }

    /// The worker id of slot `n`, counted from 1: `drafters-1`.
    pub fn slot_id(&self, n: u32) -> WorkerId {
        WorkerId(format!("{}-{n}", self.name()))
    }

    /// The worker slot `n` is registered as, active: what the board checks
    /// a task against when it asks whether the pool could serve it.
    pub fn slot_worker(&self, n: u32) -> Worker {
        let template = &self.file.worker;
        Worker {
            id: self.slot_id(n),
            kind: template.kind,
            owner: template.owner.clone(),
            capabilities: template.capabilities.clone(),
            labels: template.labels.clone(),
            version: String::new(),
            status: WorkerStatus::Active,
            revision: 0,
        }
    }

    /// Every task type the pool's workers list is one `policies` knows.
    pub fn check_types(&self, policies: &PolicySet) -> Result<(), String> {
        for capability in &self.file.worker.capabilities {
            if policies.get(capability).is_none() {
                return Err(format!(
                    "worker.capabilities: unknown task type {capability}"
                ));
            }
        }
        Ok(())
    }
}

/// RFC 7396: `null` removes a key, a mapping merges, anything else
/// replaces.
pub fn merge_patch(target: &mut Value, patch: &Value) {
    let Value::Object(patch) = patch else {
        *target = patch.clone();
        return;
    };
    if !target.is_object() {
        *target = Value::Object(Map::new());
    }
    let fields = target.as_object_mut().expect("made an object above");
    for (key, value) in patch {
        if value.is_null() {
            fields.remove(key);
        } else {
            merge_patch(fields.entry(key.clone()).or_insert(Value::Null), value);
        }
    }
}

/// Every pool file that failed to load. Startup stops on it.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub struct PoolLoadError {
    pub errors: Vec<PolicyError>,
}

impl fmt::Display for PoolLoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "pools failed to load:")?;
        for error in &self.errors {
            write!(f, "\n  {error}")?;
        }
        Ok(())
    }
}

/// Pools, by name.
#[derive(Debug, Default)]
pub struct PoolSet {
    pools: BTreeMap<String, Pool>,
    sources: BTreeMap<String, PathBuf>,
}

impl PoolSet {
    /// Load every `*.yaml` (or `*.yml`) file in `dir`, one per pool. A
    /// file's name, less the extension, must equal its `pool`. A missing or
    /// empty directory is no pools: a board need not scale. Every capability
    /// must be a task type of `policies`. Fails with every broken file.
    pub fn load_dir(dir: impl AsRef<Path>, policies: &PolicySet) -> Result<PoolSet, PoolLoadError> {
        let dir = dir.as_ref();
        let fail = |file: &Path, reason: String| PoolLoadError {
            errors: vec![PolicyError {
                file: file.to_owned(),
                reason,
            }],
        };
        let entries = match std::fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(PoolSet::default()),
            Err(e) => return Err(fail(dir, e.to_string())),
        };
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
        files.sort();
        let mut set = PoolSet::default();
        let mut errors = Vec::new();
        for file in files {
            let loaded = load_file(&file).and_then(|pool| {
                pool.check_types(policies)?;
                Ok(pool)
            });
            match loaded {
                Ok(pool) => match set.sources.get(pool.name()) {
                    Some(first) => errors.push(PolicyError {
                        reason: format!(
                            "pool {} is already defined in {}",
                            pool.name(),
                            first.display()
                        ),
                        file,
                    }),
                    None => {
                        set.sources.insert(pool.name().to_owned(), file);
                        set.pools.insert(pool.name().to_owned(), pool);
                    }
                },
                Err(reason) => errors.push(PolicyError { file, reason }),
            }
        }
        if errors.is_empty() {
            Ok(set)
        } else {
            Err(PoolLoadError { errors })
        }
    }

    /// The pools the board's log holds, each checked as a file would be.
    /// One that no longer loads is left out and named in the error list,
    /// so a damaged pool never stops the board answering.
    pub fn from_docs<'a>(
        docs: impl IntoIterator<Item = (&'a str, &'a Value)>,
    ) -> (PoolSet, Vec<String>) {
        let mut set = PoolSet::default();
        let mut errors = Vec::new();
        for (name, doc) in docs {
            match Pool::from_value(doc) {
                Ok(pool) if pool.name() == name => {
                    set.sources
                        .insert(name.to_owned(), PathBuf::from(format!("board:{name}")));
                    set.pools.insert(name.to_owned(), pool);
                }
                Ok(pool) => errors.push(format!(
                    "board:{name}: pool {} is stored as {name}",
                    pool.name()
                )),
                Err(reason) => errors.push(format!("board:{name}: {reason}")),
            }
        }
        (set, errors)
    }

    /// Where a pool was defined: its file, or `board:<name>`.
    pub fn source(&self, name: &str) -> Option<&Path> {
        self.sources.get(name).map(PathBuf::as_path)
    }

    pub fn get(&self, name: &str) -> Option<&Pool> {
        self.pools.get(name)
    }

    /// Every pool, in name order.
    pub fn iter(&self) -> impl Iterator<Item = &Pool> {
        self.pools.values()
    }

    pub fn len(&self) -> usize {
        self.pools.len()
    }

    pub fn is_empty(&self) -> bool {
        self.pools.is_empty()
    }
}

fn load_file(file: &Path) -> Result<Pool, String> {
    let text = std::fs::read_to_string(file).map_err(|e| e.to_string())?;
    let pool = Pool::from_yaml(&text)?;
    let stem = file
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    if stem != pool.name() {
        return Err(format!(
            "pool {} does not match the file name; name the file {}.yaml",
            pool.name(),
            pool.name()
        ));
    }
    Ok(pool)
}
