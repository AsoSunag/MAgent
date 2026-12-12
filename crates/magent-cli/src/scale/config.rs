//! `scale.yaml` (week 7, design decision 19): what this machine lets the
//! scaler use, read by `board scale` and `board up`.
//!
//! The file describes the machine, not the board: it is not board state and
//! writes no event. The pools' `max` and budget stay the limits a person
//! sets through events; the smaller of the two wins.
//!
//! ```yaml
//! providers:
//!   process:
//!     max_instances: 4     # all pools together on this machine
//!     cpus: 4              # leave the rest for your own work
//!     memory: 6G
//!     resources: { unreal: 1 }
//!   mycloud:
//!     command: [magent-provider-mycloud, --region, eu]
//! ```
//!
//! A provider's block goes to it as `config` with each request. `command`
//! names the executable of a provider that is not built in; without one,
//! `magent-provider-<name>` is looked up on the `PATH`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use serde_json::{Map, Value};

/// The providers built into the `board` binary, run as `board provider
/// <name>`. They speak the same protocol as any other.
pub const BUILT_IN: [&str; 3] = ["process", "docker", "fake"];

/// The file, read.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ScaleConfig {
    /// Each provider's block, by name.
    pub providers: BTreeMap<String, Map<String, Value>>,
}

/// Limits given on the command line for the `process` provider:
/// `--max-instances`, `--cpus`, `--memory`. Each only lowers what the file
/// says.
#[derive(Debug, Clone, Default)]
pub struct Overrides {
    pub max_instances: Option<u32>,
    pub cpus: Option<f64>,
    pub memory: Option<String>,
}

impl ScaleConfig {
    /// Read `path`, or `scale.yaml` in the current folder if it exists, or
    /// nothing. A file named on the command line must exist.
    pub fn load(path: Option<&Path>) -> anyhow::Result<ScaleConfig> {
        let (path, named) = match path {
            Some(path) => (path.to_path_buf(), true),
            None => (PathBuf::from("scale.yaml"), false),
        };
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(err) if !named && err.kind() == std::io::ErrorKind::NotFound => {
                return Ok(ScaleConfig::default());
            }
            Err(err) => {
                return Err(err).with_context(|| format!("could not read {}", path.display()));
            }
        };
        ScaleConfig::parse(&text).with_context(|| format!("{}", path.display()))
    }

    pub fn parse(text: &str) -> anyhow::Result<ScaleConfig> {
        let value: Value = serde_saphyr::from_str(text).context("not YAML")?;
        let mut out = ScaleConfig::default();
        let Some(top) = value.as_object() else {
            if value.is_null() {
                return Ok(out);
            }
            bail!("a mapping with a providers key");
        };
        for key in top.keys() {
            if key != "providers" {
                bail!("{key}: unknown key; the file has providers only");
            }
        }
        let Some(providers) = top.get("providers").filter(|v| !v.is_null()) else {
            return Ok(out);
        };
        let Some(providers) = providers.as_object() else {
            bail!("providers: a mapping of provider name to its settings");
        };
        for (name, block) in providers {
            let block = match block {
                Value::Null => Map::new(),
                Value::Object(map) => map.clone(),
                _ => bail!("providers.{name}: a mapping of settings"),
            };
            check_limits(name, &block)?;
            out.providers.insert(name.clone(), block);
        }
        Ok(out)
    }

    /// Apply command-line limits to the `process` provider: each lowers
    /// the file's figure, never raises it.
    pub fn apply(&mut self, overrides: &Overrides) -> anyhow::Result<()> {
        let block = self.providers.entry("process".to_owned()).or_default();
        if let Some(n) = overrides.max_instances {
            lower(block, "max_instances", Value::from(n), |v| v.as_f64())?;
        }
        if let Some(cpus) = overrides.cpus {
            lower(block, "cpus", Value::from(cpus), |v| v.as_f64())?;
        }
        if let Some(memory) = &overrides.memory {
            let value = Value::from(memory.clone());
            super::protocol::memory("--memory", &value).map_err(anyhow::Error::msg)?;
            lower(block, "memory", value, |v| {
                super::protocol::memory("memory", v).ok().map(|b| b as f64)
            })?;
        }
        Ok(())
    }

    /// A provider's block, empty if the file has none.
    pub fn provider(&self, name: &str) -> Map<String, Value> {
        self.providers.get(name).cloned().unwrap_or_default()
    }

    /// The executable and its arguments for a provider: the `board` binary
    /// itself for a built-in one, the block's `command`, or
    /// `magent-provider-<name>` on the `PATH`.
    pub fn command(&self, name: &str) -> anyhow::Result<Vec<String>> {
        if let Some(command) = self.providers.get(name).and_then(|b| b.get("command")) {
            let parts: Option<Vec<String>> = command.as_array().and_then(|a| {
                a.iter()
                    .map(|v| v.as_str().map(str::to_owned))
                    .collect::<Option<Vec<_>>>()
            });
            return match parts {
                Some(parts) if !parts.is_empty() => Ok(parts),
                _ => bail!("providers.{name}.command: a list of strings, such as [my-provider]"),
            };
        }
        if BUILT_IN.contains(&name) {
            let exe = std::env::current_exe().context("could not find the board binary")?;
            return Ok(vec![
                exe.to_string_lossy().into_owned(),
                "provider".to_owned(),
                name.to_owned(),
            ]);
        }
        Ok(vec![format!("magent-provider-{name}")])
    }
}

/// Set `key` to `value` unless the block already holds something lower.
fn lower(
    block: &mut Map<String, Value>,
    key: &str,
    value: Value,
    as_number: impl Fn(&Value) -> Option<f64>,
) -> anyhow::Result<()> {
    let new = as_number(&value).ok_or_else(|| anyhow::anyhow!("--{key}: not a number"))?;
    let keep = block
        .get(key)
        .and_then(&as_number)
        .is_some_and(|old| old <= new);
    if !keep {
        block.insert(key.to_owned(), value);
    }
    Ok(())
}

/// The limits a block may set are numbers, and amounts of memory.
fn check_limits(name: &str, block: &Map<String, Value>) -> anyhow::Result<()> {
    let at = |key: &str| format!("providers.{name}.{key}");
    if let Some(v) = block.get("max_instances")
        && v.as_u64().is_none()
    {
        bail!("{}: a whole number", at("max_instances"));
    }
    if let Some(v) = block.get("cpus") {
        super::protocol::number(&at("cpus"), v).map_err(anyhow::Error::msg)?;
    }
    if let Some(v) = block.get("memory") {
        super::protocol::memory(&at("memory"), v).map_err(anyhow::Error::msg)?;
    }
    if let Some(resources) = block.get("resources") {
        let Some(resources) = resources.as_object() else {
            bail!("{}: a mapping such as {{ unreal: 1 }}", at("resources"));
        };
        for (key, v) in resources {
            super::protocol::number(&at(&format!("resources.{key}")), v)
                .map_err(anyhow::Error::msg)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_file_names_providers_and_their_limits() {
        let config = ScaleConfig::parse(
            "providers:\n  process:\n    max_instances: 4\n    cpus: 4\n    memory: 6G\n    \
             resources: { unreal: 1 }\n  mycloud:\n    command: [my-provider, --eu]\n",
        )
        .unwrap();
        assert_eq!(config.provider("process")["max_instances"], json!(4));
        assert_eq!(
            config.command("mycloud").unwrap(),
            vec!["my-provider", "--eu"]
        );
        assert_eq!(
            config.command("other").unwrap(),
            vec!["magent-provider-other"]
        );
        let process = config.command("process").unwrap();
        assert_eq!(&process[1..], ["provider", "process"]);
        assert!(ScaleConfig::parse("").unwrap().providers.is_empty());
        assert!(ScaleConfig::parse("pools: []\n").is_err());
        assert!(ScaleConfig::parse("providers:\n  process:\n    memory: lots\n").is_err());
        assert!(ScaleConfig::parse("providers:\n  process:\n    max_instances: -1\n").is_err());
    }

    #[test]
    fn flags_lower_the_files_limits_and_never_raise_them() {
        let mut config =
            ScaleConfig::parse("providers:\n  process:\n    max_instances: 4\n    memory: 6G\n")
                .unwrap();
        config
            .apply(&Overrides {
                max_instances: Some(8),
                cpus: Some(2.0),
                memory: Some("2G".into()),
            })
            .unwrap();
        let process = config.provider("process");
        assert_eq!(process["max_instances"], json!(4));
        assert_eq!(process["cpus"], json!(2.0));
        assert_eq!(process["memory"], json!("2G"));
        config
            .apply(&Overrides {
                max_instances: Some(2),
                ..Overrides::default()
            })
            .unwrap();
        assert_eq!(config.provider("process")["max_instances"], json!(2));
    }
}
