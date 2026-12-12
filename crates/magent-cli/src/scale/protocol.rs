//! The provider protocol (week 7, design decision 19).
//!
//! A provider is an executable that reads one JSON request on stdin and
//! writes one JSON answer on stdout, like a git credential helper, then
//! exits: 0 with the answer, or non-zero with `{"error": "..."}`. Any
//! language works, and nothing is compiled into the board. The scaler
//! calls it by the name a pool gives:
//!
//! | `call`     | Request                                              | Answer |
//! |------------|------------------------------------------------------|--------|
//! | `describe` | the resources one instance of each pool needs        | capacity, what is free, how many more of each pool fit, cost per instance-hour, labels it can honour |
//! | `start`    | pool, slot, worker id, board URL, join code, start block, resources | the instance id |
//! | `stop`     | instance id, grace seconds                           | done |
//! | `list`     | a pool, or none for every pool                       | the instances it runs, with their state |
//!
//! `start` and `stop` are idempotent by slot: a second start of a slot
//! whose instance runs answers with the same instance, and a stop of an
//! instance that is gone succeeds. `list` lets the scaler rebuild its view
//! after a restart. Every request carries `config`, the provider's block of
//! `scale.yaml`, and `state_dir`, a folder the provider may keep its state
//! in.
//!
//! The join code is the only secret a request carries. The instance trades
//! it for its token on its own (the process provider does it for the child
//! it starts, writing the token where only the child reads it), so neither
//! the scaler nor a provider's answer ever holds a worker's token.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// One request to a provider.
#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "call", rename_all = "snake_case")]
pub enum Request {
    Describe {
        #[serde(flatten)]
        context: Context,
        /// What one instance of each pool needs, by pool name.
        #[serde(default)]
        pools: BTreeMap<String, Resources>,
    },
    Start {
        #[serde(flatten)]
        context: Context,
        #[serde(flatten)]
        start: Start,
    },
    Stop {
        #[serde(flatten)]
        context: Context,
        instance: String,
        grace_seconds: u64,
    },
    List {
        #[serde(flatten)]
        context: Context,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pool: Option<String>,
    },
}

impl std::fmt::Debug for Request {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never the join code.
        match self {
            Request::Describe { pools, .. } => write!(f, "describe {pools:?}"),
            Request::Start { start, .. } => write!(f, "start {}-{}", start.pool, start.slot),
            Request::Stop { instance, .. } => write!(f, "stop {instance}"),
            Request::List { pool, .. } => write!(f, "list {pool:?}"),
        }
    }
}

/// What every request carries.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Context {
    /// The provider's block of `scale.yaml`, as it is there.
    #[serde(default)]
    pub config: Map<String, Value>,
    /// A folder the provider may keep its state in.
    pub state_dir: PathBuf,
}

/// What a start needs.
#[derive(Clone, Serialize, Deserialize)]
pub struct Start {
    pub pool: String,
    pub slot: u32,
    /// The slot's worker id, such as `drafters-1`.
    pub worker: String,
    /// Where the instance reaches the board.
    pub board_url: String,
    /// The one-time code the instance trades for its token.
    pub join_code: String,
    /// The pool's start block, as the board holds it.
    #[serde(default)]
    pub start: Map<String, Value>,
    /// What the instance needs from the machine.
    #[serde(default)]
    pub resources: Resources,
}

/// What one instance needs, or what a machine has: CPUs, memory in bytes,
/// and named resources such as `unreal: 1`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Resources {
    #[serde(default)]
    pub cpus: f64,
    /// Bytes.
    #[serde(default)]
    pub memory: u64,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub named: BTreeMap<String, f64>,
}

/// CPUs one instance needs when its pool does not say.
pub const DEFAULT_CPUS: f64 = 0.5;
/// Memory one instance needs when its pool does not say: 512 MiB.
pub const DEFAULT_MEMORY: u64 = 512 * 1024 * 1024;

impl Resources {
    /// What one instance of a pool needs, from its `resources` block:
    /// `cpus` and `memory` default to half a CPU and 512 MiB, and every
    /// other key is a named resource.
    pub fn of_pool(block: &BTreeMap<String, Value>) -> Result<Resources, String> {
        let mut out = Resources {
            cpus: DEFAULT_CPUS,
            memory: DEFAULT_MEMORY,
            named: BTreeMap::new(),
        };
        for (key, value) in block {
            match key.as_str() {
                "cpus" => out.cpus = number(key, value)?,
                "memory" => out.memory = memory(key, value)?,
                _ => {
                    out.named.insert(key.clone(), number(key, value)?);
                }
            }
        }
        Ok(out)
    }
}

/// A positive number, written as a number or a string.
pub fn number(key: &str, value: &Value) -> Result<f64, String> {
    let n = match value {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse::<f64>().ok(),
        _ => None,
    };
    n.filter(|n| n.is_finite() && *n >= 0.0)
        .ok_or_else(|| format!("{key}: a number, not {value}"))
}

/// An amount of memory: a number of bytes, or a string such as `512M`,
/// `6G` or `1.5Gi` (K, M, G and T count in 1024s).
pub fn memory(key: &str, value: &Value) -> Result<u64, String> {
    let bad = || format!("{key}: an amount of memory such as 512M or 6G, not {value}");
    match value {
        Value::Number(n) => n.as_u64().ok_or_else(bad),
        Value::String(s) => parse_memory(s).ok_or_else(bad),
        _ => Err(bad()),
    }
}

/// `512M`, `6G`, `1.5Gi`, `1024`: bytes.
pub fn parse_memory(text: &str) -> Option<u64> {
    let text = text.trim();
    let digits = text
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(text.len());
    let (number, unit) = text.split_at(digits);
    let number: f64 = number.parse().ok()?;
    let unit = unit.trim().trim_end_matches(['i', 'B', 'b']);
    let scale: f64 = match unit.to_ascii_uppercase().as_str() {
        "" => 1.0,
        "K" => 1024.0,
        "M" => 1024.0 * 1024.0,
        "G" => 1024.0 * 1024.0 * 1024.0,
        "T" => 1024.0 * 1024.0 * 1024.0 * 1024.0,
        _ => return None,
    };
    let bytes = number * scale;
    (bytes.is_finite() && bytes >= 0.0).then_some(bytes as u64)
}

/// What `describe` answers.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Description {
    pub name: String,
    /// What the provider may use in all: on a laptop, what was detected,
    /// lowered by `scale.yaml`.
    pub capacity: Capacity,
    /// What its running instances leave free.
    pub free: Capacity,
    /// How many more instances of each pool asked about fit now.
    #[serde(default)]
    pub fits: BTreeMap<String, u32>,
    /// What one instance-hour costs, in the provider's currency; 0 on a
    /// laptop.
    #[serde(default)]
    pub cost_per_hour: f64,
    /// Labels the provider can honour, such as `gpu`.
    #[serde(default)]
    pub labels: Vec<String>,
}

/// An amount of capacity: instances, CPUs, memory and named resources.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Capacity {
    /// No limit when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instances: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpus: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory: Option<u64>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub named: BTreeMap<String, f64>,
}

/// What `start` answers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Started {
    pub instance: String,
}

/// What `stop` answers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Stopped {
    pub stopped: bool,
}

/// What `list` answers.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Listed {
    pub instances: Vec<Instance>,
}

/// One instance a provider runs, or ran.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Instance {
    pub instance: String,
    pub pool: String,
    pub slot: u32,
    pub state: InstanceState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstanceState {
    /// Started and still running.
    Running,
    /// Started, and no longer running: it exited or was killed. A stop
    /// clears it.
    Exited,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn memory_reads_bytes_and_binary_units() {
        assert_eq!(parse_memory("1024"), Some(1024));
        assert_eq!(parse_memory("512M"), Some(512 * 1024 * 1024));
        assert_eq!(parse_memory("6G"), Some(6 * 1024 * 1024 * 1024));
        assert_eq!(parse_memory("1.5Gi"), Some(3 * 512 * 1024 * 1024));
        assert_eq!(parse_memory("2GB"), Some(2 * 1024 * 1024 * 1024));
        assert_eq!(parse_memory("lots"), None);
        assert_eq!(parse_memory("5X"), None);
    }

    #[test]
    fn a_pool_needs_half_a_cpu_and_512m_unless_it_says() {
        let none = Resources::of_pool(&BTreeMap::new()).unwrap();
        assert_eq!(none.cpus, DEFAULT_CPUS);
        assert_eq!(none.memory, DEFAULT_MEMORY);
        let block: BTreeMap<String, Value> = serde_json::from_value(json!({
            "cpus": 2, "memory": "1G", "unreal": 1
        }))
        .unwrap();
        let some = Resources::of_pool(&block).unwrap();
        assert_eq!(some.cpus, 2.0);
        assert_eq!(some.memory, 1024 * 1024 * 1024);
        assert_eq!(some.named, BTreeMap::from([("unreal".to_owned(), 1.0)]));
        let bad: BTreeMap<String, Value> =
            serde_json::from_value(json!({ "memory": "plenty" })).unwrap();
        assert!(Resources::of_pool(&bad).is_err());
    }

    #[test]
    fn a_request_is_one_json_object_tagged_by_its_call() {
        let request = Request::Stop {
            context: Context {
                config: Map::new(),
                state_dir: PathBuf::from("/tmp/x"),
            },
            instance: "drafters-1".into(),
            grace_seconds: 10,
        };
        let value = serde_json::to_value(&request).unwrap();
        assert_eq!(
            value,
            json!({ "call": "stop", "config": {}, "state_dir": "/tmp/x",
                    "instance": "drafters-1", "grace_seconds": 10 })
        );
        let start = Request::Start {
            context: Context::default(),
            start: Start {
                pool: "drafters".into(),
                slot: 1,
                worker: "drafters-1".into(),
                board_url: "http://127.0.0.1:7700".into(),
                join_code: "mgj_secret".into(),
                start: Map::new(),
                resources: Resources::default(),
            },
        };
        assert!(!format!("{start:?}").contains("mgj_secret"));
    }
}
