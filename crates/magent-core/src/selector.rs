//! Week 7, design decision 18: what a task requires of the worker that
//! claims it.
//!
//! A [`Selector`] is a list of [`Requirement`]s over a worker's labels, in
//! the shape Kubernetes uses: `gpu=true` (the key has that value),
//! `region in (eu, fr)` (one of these values), `gpu` (the key is there) and
//! `!gpu` (it is not). A worker matches when its labels meet every one.
//! Each requirement reads and writes as that text, so a policy file, a
//! `task_created` event and the API all hold the same strings.

use std::collections::BTreeSet;
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::worker::{Labels, check_label_key, check_label_value};

/// The most requirements a policy, a task's creator or a plan step may set.
/// A task's effective requirements join the policy's and the creator's, so
/// they may hold up to twice as many.
pub const MAX_REQUIREMENTS: usize = 32;

/// One condition on a worker's labels.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Requirement {
    /// `key=value`: the worker has the key, with this value.
    Equals { key: String, value: String },
    /// `key in (a, b)`: the worker has the key, with one of these values.
    /// Kept sorted, so the same set always reads the same way.
    In {
        key: String,
        values: BTreeSet<String>,
    },
    /// `key`: the worker has the key, whatever its value.
    Exists { key: String },
    /// `!key`: the worker does not have the key.
    Absent { key: String },
}

impl Requirement {
    /// The label key the requirement is about.
    pub fn key(&self) -> &str {
        match self {
            Requirement::Equals { key, .. }
            | Requirement::In { key, .. }
            | Requirement::Exists { key }
            | Requirement::Absent { key } => key,
        }
    }

    /// Do these labels meet it?
    pub fn matches(&self, labels: &Labels) -> bool {
        match self {
            Requirement::Equals { key, value } => labels.get(key) == Some(value),
            Requirement::In { key, values } => labels.get(key).is_some_and(|v| values.contains(v)),
            Requirement::Exists { key } => labels.contains_key(key),
            Requirement::Absent { key } => !labels.contains_key(key),
        }
    }
}

impl fmt::Display for Requirement {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Requirement::Equals { key, value } => write!(f, "{key}={value}"),
            Requirement::In { key, values } => {
                let values: Vec<&str> = values.iter().map(String::as_str).collect();
                write!(f, "{key} in ({})", values.join(", "))
            }
            Requirement::Exists { key } => f.write_str(key),
            Requirement::Absent { key } => write!(f, "!{key}"),
        }
    }
}

impl FromStr for Requirement {
    type Err = String;

    /// Parse one requirement. Keys and values follow the label rules
    /// ([`crate::check_labels`]); the answer names the text at fault.
    fn from_str(raw: &str) -> Result<Self, String> {
        let text = raw.trim();
        let bad = |why: String| format!("requirement {raw:?}: {why}");
        if let Some(key) = text.strip_prefix('!') {
            let key = key.trim();
            check_label_key(key).map_err(bad)?;
            return Ok(Requirement::Absent {
                key: key.to_owned(),
            });
        }
        if let Some(open) = text.find('(') {
            let head = text[..open].trim_end();
            let key = head
                .strip_suffix(" in")
                .or_else(|| head.strip_suffix("\tin"))
                .map(str::trim)
                .ok_or_else(|| bad("a set reads `key in (a, b)`".to_owned()))?;
            let body = text[open + 1..]
                .strip_suffix(')')
                .ok_or_else(|| bad("a set ends with `)`".to_owned()))?;
            check_label_key(key).map_err(bad)?;
            let mut values = BTreeSet::new();
            for value in body.split(',').map(str::trim) {
                check_label_value(key, value).map_err(bad)?;
                values.insert(value.to_owned());
            }
            if values.len() > MAX_REQUIREMENTS {
                return Err(bad(format!(
                    "a set holds at most {MAX_REQUIREMENTS} values"
                )));
            }
            return Ok(Requirement::In {
                key: key.to_owned(),
                values,
            });
        }
        if let Some((key, value)) = text.split_once('=') {
            let (key, value) = (key.trim(), value.trim());
            check_label_key(key).map_err(bad)?;
            check_label_value(key, value).map_err(bad)?;
            return Ok(Requirement::Equals {
                key: key.to_owned(),
                value: value.to_owned(),
            });
        }
        check_label_key(text).map_err(bad)?;
        Ok(Requirement::Exists {
            key: text.to_owned(),
        })
    }
}

impl Serialize for Requirement {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Requirement {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        text.parse().map_err(serde::de::Error::custom)
    }
}

/// A task's requirements: a worker may claim it only if its labels meet
/// every one. Empty requires nothing, so every worker matches. Each
/// requirement appears once, in the order first given.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct Selector(Vec<Requirement>);

impl Selector {
    /// Requires nothing: every worker matches.
    pub const EMPTY: Selector = Selector(Vec::new());

    /// A selector of these requirements, each kept once.
    pub fn new(requirements: impl IntoIterator<Item = Requirement>) -> Self {
        let mut selector = Selector::default();
        for requirement in requirements {
            selector.push(requirement);
        }
        selector
    }

    /// Parse each text as a [`Requirement`].
    pub fn parse<S: AsRef<str>>(texts: impl IntoIterator<Item = S>) -> Result<Self, String> {
        texts
            .into_iter()
            .map(|t| t.as_ref().parse())
            .collect::<Result<Vec<_>, _>>()
            .map(Selector::new)
    }

    fn push(&mut self, requirement: Requirement) {
        if !self.0.contains(&requirement) {
            self.0.push(requirement);
        }
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn iter(&self) -> impl Iterator<Item = &Requirement> {
        self.0.iter()
    }

    /// Do these labels meet every requirement?
    pub fn matches(&self, labels: &Labels) -> bool {
        self.0.iter().all(|r| r.matches(labels))
    }

    /// The requirements these labels do not meet, in order.
    pub fn unmet<'s>(&'s self, labels: &Labels) -> Vec<&'s Requirement> {
        self.0.iter().filter(|r| !r.matches(labels)).collect()
    }

    /// These requirements and then `more`'s: a task's effective
    /// requirements are its policy's floor joined with what its creator
    /// adds. Joining only ever narrows who matches.
    pub fn join(&self, more: &Selector) -> Selector {
        let mut joined = self.clone();
        for requirement in more.iter() {
            joined.push(requirement.clone());
        }
        joined
    }

    /// At most [`MAX_REQUIREMENTS`], for what a person or a plan writes.
    pub fn check_len(&self) -> Result<(), String> {
        if self.0.len() > MAX_REQUIREMENTS {
            Err(format!(
                "requires: at most {MAX_REQUIREMENTS} requirements, found {}",
                self.0.len()
            ))
        } else {
            Ok(())
        }
    }
}

impl<'de> Deserialize<'de> for Selector {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Vec::<Requirement>::deserialize(deserializer).map(Selector::new)
    }
}

impl fmt::Display for Selector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (n, requirement) in self.0.iter().enumerate() {
            if n > 0 {
                f.write_str(", ")?;
            }
            write!(f, "{requirement}")?;
        }
        Ok(())
    }
}
