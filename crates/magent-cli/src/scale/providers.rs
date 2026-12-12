//! The providers built into the `board` binary (week 7, design decision
//! 19), run as `board provider process`, `board provider docker` (in
//! [`super::docker`]) and `board provider fake`. Each
//! reads one request on stdin and writes one answer on stdout, the same
//! protocol an external provider speaks ([`super::protocol`]).
//!
//! - `process` runs each instance as a child process on this machine, with
//!   no Docker. It detects the machine at `describe`: the CPU cores less
//!   one, and half the free memory, each lowered by `scale.yaml`, never
//!   raised; named resources such as `unreal: 1` come from `scale.yaml`
//!   only. Each instance gets a folder under the state folder holding its
//!   record, its token and its log. At `start` the provider trades the join
//!   code for the slot's token itself, writes it to that folder, readable
//!   by this user only, and starts the pool's `start.command` with
//!   `BOARD_URL` and `BOARD_TOKEN_FILE` naming it: the token goes from the
//!   board to the instance's file and nowhere else.
//! - `fake` starts nothing. It keeps its instances in one file, for tests:
//!   with `join: true` in its block it also trades the code for the slot's
//!   token and keeps it beside that file, so a test can act as the
//!   instance would.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use anyhow::{Context as _, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::protocol::{
    Capacity, Context, Description, Instance, InstanceState, Listed, Request, Resources, Start,
    Started, Stopped,
};

/// `board provider NAME`: answer one request from stdin.
pub async fn run(name: &str) -> anyhow::Result<ExitCode> {
    let mut input = String::new();
    std::io::stdin()
        .read_to_string(&mut input)
        .context("could not read the request")?;
    let answer = match serde_json::from_str::<Request>(&input) {
        Ok(request) => match name {
            "process" => process(request).await,
            "fake" => fake(request).await,
            "docker" => super::docker::docker(request).await,
            other => Err(anyhow::anyhow!("no built-in provider named {other}")),
        },
        Err(err) => Err(anyhow::anyhow!(
            "the request is not one this provider reads: {err}"
        )),
    };
    match answer {
        Ok(value) => {
            println!("{value}");
            Ok(ExitCode::SUCCESS)
        }
        Err(err) => {
            println!("{}", json!({ "error": format!("{err:#}") }));
            Ok(ExitCode::FAILURE)
        }
    }
}

/// An instance's id, by its pool and slot: a start of a slot whose
/// instance runs answers with the same one.
pub(crate) fn instance_id(pool: &str, slot: u32) -> String {
    format!("{pool}-{slot}")
}

/// The board URL's settings an instance and a join need: `insecure` and
/// `ca_cert` from the provider's block, else from the environment.
pub(crate) fn board_settings(config: &Map<String, Value>) -> (bool, Option<PathBuf>) {
    let insecure = config
        .get("insecure")
        .and_then(Value::as_bool)
        .unwrap_or_else(|| {
            std::env::var("BOARD_INSECURE").is_ok_and(|v| matches!(v.as_str(), "1" | "true"))
        });
    let ca = config
        .get("ca_cert")
        .and_then(Value::as_str)
        .map(PathBuf::from)
        .or_else(crate::net::ca_from_env);
    (insecure, ca)
}

// ---- process ---------------------------------------------------------------

/// What the process provider keeps about one instance, in its folder.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct ProcessRecord {
    instance: String,
    pool: String,
    slot: u32,
    pid: u32,
    /// The process's start time, as the system reports it, so a reused pid
    /// is never taken for the instance.
    started: u64,
    resources: Resources,
}

fn process_root(context: &Context) -> PathBuf {
    context.state_dir.join("process")
}

fn process_dir(context: &Context, instance: &str) -> PathBuf {
    process_root(context).join(instance)
}

/// Every instance record under the state folder.
fn process_records(context: &Context) -> anyhow::Result<Vec<(PathBuf, ProcessRecord)>> {
    let root = process_root(context);
    let entries = match std::fs::read_dir(&root) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(err).with_context(|| format!("could not read {}", root.display())),
    };
    let mut out = Vec::new();
    for entry in entries {
        let dir = entry?.path();
        let file = dir.join("instance.json");
        let Ok(text) = std::fs::read_to_string(&file) else {
            continue;
        };
        let record: ProcessRecord = serde_json::from_str(&text)
            .with_context(|| format!("{} is not an instance record", file.display()))?;
        out.push((dir, record));
    }
    out.sort_by(|a, b| a.1.instance.cmp(&b.1.instance));
    Ok(out)
}

/// A view of this machine's processes and memory.
fn system() -> anyhow::Result<sysinfo::System> {
    sysinfo::System::new().map_err(|err| anyhow::anyhow!("could not read the system: {err}"))
}

/// The instance's process, if it still runs: the same pid with the same
/// start time, and not a zombie.
fn alive(system: &mut sysinfo::System, record: &ProcessRecord) -> bool {
    let pid = sysinfo::Pid::from_u32(record.pid);
    system.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[pid]), true);
    system.process(pid).is_some_and(|p| {
        p.start_time() == record.started && p.status() != sysinfo::ProcessStatus::Zombie
    })
}

async fn process(request: Request) -> anyhow::Result<Value> {
    match request {
        Request::Describe { context, pools } => {
            Ok(serde_json::to_value(process_describe(&context, &pools)?)?)
        }
        Request::Start { context, start } => {
            Ok(serde_json::to_value(process_start(&context, start).await?)?)
        }
        Request::Stop {
            context,
            instance,
            grace_seconds,
        } => Ok(serde_json::to_value(process_stop(
            &context,
            &instance,
            grace_seconds,
        )?)?),
        Request::List { context, pool } => Ok(serde_json::to_value(process_list(
            &context,
            pool.as_deref(),
        )?)?),
    }
}

/// What this machine lets the provider use: detected, then lowered by its
/// block.
fn process_capacity(config: &Map<String, Value>) -> anyhow::Result<Capacity> {
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
    let detected_cpus = (cores.saturating_sub(1)).max(1) as f64;
    let mut system = system()?;
    system.refresh_memory();
    let detected_memory = system.available_memory() / 2;
    let cpus = match config.get("cpus") {
        Some(v) => super::protocol::number("cpus", v)
            .map_err(anyhow::Error::msg)?
            .min(detected_cpus),
        None => detected_cpus,
    };
    let memory = match config.get("memory") {
        Some(v) => super::protocol::memory("memory", v)
            .map_err(anyhow::Error::msg)?
            .min(detected_memory),
        None => detected_memory,
    };
    let instances = config
        .get("max_instances")
        .and_then(Value::as_u64)
        .map(|n| u32::try_from(n).unwrap_or(u32::MAX));
    let mut named = BTreeMap::new();
    if let Some(resources) = config.get("resources").and_then(Value::as_object) {
        for (key, v) in resources {
            named.insert(
                key.clone(),
                super::protocol::number(key, v).map_err(anyhow::Error::msg)?,
            );
        }
    }
    Ok(Capacity {
        instances,
        cpus: Some(cpus),
        memory: Some(memory),
        named,
    })
}

/// What `capacity` leaves once `used` is taken, and how many instances
/// needing `one` still fit in that.
pub(crate) fn fits(free: &Capacity, one: &Resources) -> u32 {
    let mut n = free.instances.unwrap_or(u32::MAX);
    let by = |have: f64, need: f64| -> u32 {
        if need <= 0.0 {
            u32::MAX
        } else {
            let k = (have / need + 1e-9).floor();
            if k <= 0.0 {
                0
            } else {
                k.min(f64::from(u32::MAX)) as u32
            }
        }
    };
    if let Some(cpus) = free.cpus {
        n = n.min(by(cpus, one.cpus));
    }
    if let Some(memory) = free.memory {
        n = n.min(by(memory as f64, one.memory as f64));
    }
    for (key, need) in &one.named {
        let have = free.named.get(key).copied().unwrap_or(0.0);
        n = n.min(by(have, *need));
    }
    n
}

/// Take what the running instances use from the capacity.
pub(crate) fn free_of(capacity: &Capacity, used: &[Resources]) -> Capacity {
    let mut free = capacity.clone();
    let count = u32::try_from(used.len()).unwrap_or(u32::MAX);
    free.instances = free.instances.map(|n| n.saturating_sub(count));
    let cpus: f64 = used.iter().map(|r| r.cpus).sum();
    free.cpus = free.cpus.map(|c| (c - cpus).max(0.0));
    let memory: u64 = used.iter().map(|r| r.memory).sum();
    free.memory = free.memory.map(|m| m.saturating_sub(memory));
    for (key, have) in &mut free.named {
        let taken: f64 = used.iter().filter_map(|r| r.named.get(key)).sum();
        *have = (*have - taken).max(0.0);
    }
    free
}

fn process_describe(
    context: &Context,
    pools: &BTreeMap<String, Resources>,
) -> anyhow::Result<Description> {
    let capacity = process_capacity(&context.config)?;
    let mut system = system()?;
    let used: Vec<Resources> = process_records(context)?
        .into_iter()
        .filter(|(_, r)| alive(&mut system, r))
        .map(|(_, r)| r.resources)
        .collect();
    let free = free_of(&capacity, &used);
    Ok(Description {
        name: "process".to_owned(),
        fits: pools
            .iter()
            .map(|(pool, one)| (pool.clone(), fits(&free, one)))
            .collect(),
        capacity,
        free,
        cost_per_hour: 0.0,
        labels: Vec::new(),
    })
}

/// What a pool's start block tells the process provider.
struct StartBlock {
    command: Vec<String>,
    env: Vec<(String, String)>,
    cwd: Option<PathBuf>,
}

/// The pool's `start.command`, `start.env` and `start.cwd`.
fn start_block(start: &Map<String, Value>) -> anyhow::Result<StartBlock> {
    let command: Vec<String> = start
        .get("command")
        .and_then(Value::as_array)
        .and_then(|a| {
            a.iter()
                .map(|v| v.as_str().map(str::to_owned))
                .collect::<Option<Vec<_>>>()
        })
        .filter(|c| !c.is_empty())
        .ok_or_else(|| {
            anyhow::anyhow!(
                "start.command: the process provider needs a command, as a list of strings"
            )
        })?;
    let mut env = Vec::new();
    if let Some(vars) = start.get("env") {
        let Some(vars) = vars.as_object() else {
            bail!("start.env: a mapping of variable to value");
        };
        for (key, value) in vars {
            if SCRUBBED.contains(&key.as_str()) {
                bail!("start.env.{key}: the instance's token comes from its join, not the pool");
            }
            let value = match value {
                Value::String(s) => s.clone(),
                Value::Number(_) | Value::Bool(_) => value.to_string(),
                _ => bail!("start.env.{key}: a string"),
            };
            env.push((key.clone(), value));
        }
    }
    let cwd = start.get("cwd").and_then(Value::as_str).map(PathBuf::from);
    Ok(StartBlock { command, env, cwd })
}

/// The variables an instance must not inherit from the scaler: its token is
/// the scaler's, never the instance's.
pub(crate) const SCRUBBED: [&str; 2] = ["BOARD_TOKEN", "BOARD_TOKEN_FILE"];

async fn process_start(context: &Context, start: Start) -> anyhow::Result<Started> {
    let id = instance_id(&start.pool, start.slot);
    let dir = process_dir(context, &id);
    let mut system = system()?;
    if let Ok(text) = std::fs::read_to_string(dir.join("instance.json"))
        && let Ok(record) = serde_json::from_str::<ProcessRecord>(&text)
        && alive(&mut system, &record)
    {
        return Ok(Started { instance: id });
    }
    let StartBlock { command, env, cwd } = start_block(&start.start)?;
    // A record left by an instance that exited goes, with its token.
    if dir.exists() {
        std::fs::remove_dir_all(&dir)
            .with_context(|| format!("could not clear {}", dir.display()))?;
    }
    let (insecure, ca) = board_settings(&context.config);
    let token = dir.join("token");
    crate::remote::join_to_file(
        &start.board_url,
        insecure,
        ca.as_deref(),
        &start.join_code,
        &token,
    )
    .await
    .context("the instance's join failed")?;

    let log = dir.join("log");
    let out = std::fs::File::create(&log)
        .with_context(|| format!("could not create {}", log.display()))?;
    let err = out.try_clone()?;
    let mut child = std::process::Command::new(&command[0]);
    child
        .args(&command[1..])
        .stdin(std::process::Stdio::null())
        .stdout(out)
        .stderr(err);
    for var in SCRUBBED {
        child.env_remove(var);
    }
    child
        .env("BOARD_URL", &start.board_url)
        .env("BOARD_TOKEN_FILE", &token)
        .env("MAGENT_POOL", &start.pool)
        .env("MAGENT_SLOT", start.slot.to_string())
        .env("MAGENT_WORKER", &start.worker);
    if insecure {
        child.env("BOARD_INSECURE", "1");
    }
    if let Some(ca) = &ca {
        child
            .env("BOARD_CA_CERT", ca)
            .env("NODE_EXTRA_CA_CERTS", ca);
    }
    for (key, value) in &env {
        child.env(key, value);
    }
    if let Some(cwd) = &cwd {
        child.current_dir(cwd);
    }
    detach(&mut child);
    let spawned = match child.spawn() {
        Ok(spawned) => spawned,
        Err(err) => {
            let _ = std::fs::remove_dir_all(&dir);
            return Err(err).with_context(|| format!("could not start {}", command[0]));
        }
    };
    let pid = spawned.id();
    // The child runs on after this provider exits: it is not waited for.
    drop(spawned);
    let spid = sysinfo::Pid::from_u32(pid);
    system.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[spid]), true);
    let started = system.process(spid).map_or(0, sysinfo::Process::start_time);
    let record = ProcessRecord {
        instance: id.clone(),
        pool: start.pool,
        slot: start.slot,
        pid,
        started,
        resources: start.resources,
    };
    std::fs::write(
        dir.join("instance.json"),
        serde_json::to_vec_pretty(&record)?,
    )?;
    Ok(Started { instance: id })
}

/// Start the child in a process group of its own, so a Ctrl-C at the
/// scaler's terminal is not also the instance's: the scaler stops it.
#[cfg(unix)]
fn detach(command: &mut std::process::Command) {
    use std::os::unix::process::CommandExt;
    command.process_group(0);
}

/// Start the child in a process group of its own, with no console window.
#[cfg(windows)]
fn detach(command: &mut std::process::Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    command.creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
}

#[cfg(not(any(unix, windows)))]
fn detach(_command: &mut std::process::Command) {}

fn process_stop(context: &Context, instance: &str, grace_seconds: u64) -> anyhow::Result<Stopped> {
    if instance.contains(['/', '\\']) || instance.starts_with('.') {
        bail!("{instance:?} is not an instance this provider started");
    }
    let dir = process_dir(context, instance);
    let record = std::fs::read_to_string(dir.join("instance.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<ProcessRecord>(&text).ok());
    if let Some(record) = record {
        let mut system = system()?;
        if alive(&mut system, &record) {
            let pid = sysinfo::Pid::from_u32(record.pid);
            // SIGTERM first, where there is one: the reference worker
            // stops between claims on it.
            let asked = system
                .process(pid)
                .and_then(|p| p.kill_with(sysinfo::Signal::Term))
                .unwrap_or(false);
            let deadline =
                Instant::now() + Duration::from_secs(if asked { grace_seconds } else { 0 });
            while alive(&mut system, &record) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(100));
            }
            if alive(&mut system, &record)
                && let Some(process) = system.process(pid)
            {
                process.kill();
                let deadline = Instant::now() + Duration::from_secs(5);
                while alive(&mut system, &record) && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
            if alive(&mut system, &record) {
                bail!("{instance} (pid {}) did not stop", record.pid);
            }
        }
    }
    // The token goes with the record.
    if dir.exists() {
        std::fs::remove_dir_all(&dir)
            .with_context(|| format!("could not remove {}", dir.display()))?;
    }
    Ok(Stopped { stopped: true })
}

fn process_list(context: &Context, pool: Option<&str>) -> anyhow::Result<Listed> {
    let mut system = system()?;
    let instances = process_records(context)?
        .into_iter()
        .filter(|(_, r)| pool.is_none_or(|p| r.pool == p))
        .map(|(_, r)| Instance {
            state: if alive(&mut system, &r) {
                InstanceState::Running
            } else {
                InstanceState::Exited
            },
            instance: r.instance,
            pool: r.pool,
            slot: r.slot,
        })
        .collect();
    Ok(Listed { instances })
}

// ---- fake ------------------------------------------------------------------

/// The fake provider's whole state: its instances, by id.
#[derive(Debug, Default, Serialize, Deserialize)]
struct FakeState {
    instances: BTreeMap<String, Instance>,
}

fn fake_file(context: &Context) -> PathBuf {
    context.state_dir.join("fake").join("instances.json")
}

fn fake_load(context: &Context) -> anyhow::Result<FakeState> {
    match std::fs::read_to_string(fake_file(context)) {
        Ok(text) => Ok(serde_json::from_str(&text)?),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(FakeState::default()),
        Err(err) => Err(err.into()),
    }
}

fn fake_save(context: &Context, state: &FakeState) -> anyhow::Result<()> {
    let file = fake_file(context);
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(&file, serde_json::to_vec_pretty(state)?)?;
    Ok(())
}

/// Where the fake keeps a slot's token when its block says `join: true`.
pub fn fake_token(state_dir: &Path, instance: &str) -> PathBuf {
    state_dir.join("fake").join(format!("{instance}.token"))
}

async fn fake(request: Request) -> anyhow::Result<Value> {
    match request {
        Request::Describe { context, pools } => {
            let state = fake_load(&context)?;
            let capacity = Capacity {
                instances: Some(
                    context
                        .config
                        .get("max_instances")
                        .and_then(Value::as_u64)
                        .map_or(8, |n| u32::try_from(n).unwrap_or(u32::MAX)),
                ),
                ..Capacity::default()
            };
            let running = state
                .instances
                .values()
                .filter(|i| i.state == InstanceState::Running)
                .count();
            let free = Capacity {
                instances: capacity
                    .instances
                    .map(|n| n.saturating_sub(u32::try_from(running).unwrap_or(u32::MAX))),
                ..Capacity::default()
            };
            let description = Description {
                name: "fake".to_owned(),
                fits: pools
                    .keys()
                    .map(|pool| (pool.clone(), free.instances.unwrap_or(0)))
                    .collect(),
                capacity,
                free,
                cost_per_hour: 0.0,
                labels: Vec::new(),
            };
            Ok(serde_json::to_value(description)?)
        }
        Request::Start { context, start } => {
            let mut state = fake_load(&context)?;
            let id = instance_id(&start.pool, start.slot);
            let running = state
                .instances
                .get(&id)
                .is_some_and(|i| i.state == InstanceState::Running);
            if !running {
                if context.config.get("join").and_then(Value::as_bool) == Some(true) {
                    let (insecure, ca) = board_settings(&context.config);
                    crate::remote::join_to_file(
                        &start.board_url,
                        insecure,
                        ca.as_deref(),
                        &start.join_code,
                        &fake_token(&context.state_dir, &id),
                    )
                    .await
                    .context("the instance's join failed")?;
                }
                state.instances.insert(
                    id.clone(),
                    Instance {
                        instance: id.clone(),
                        pool: start.pool,
                        slot: start.slot,
                        state: InstanceState::Running,
                    },
                );
                fake_save(&context, &state)?;
            }
            Ok(serde_json::to_value(Started { instance: id })?)
        }
        Request::Stop {
            context, instance, ..
        } => {
            let mut state = fake_load(&context)?;
            if state.instances.remove(&instance).is_some() {
                fake_save(&context, &state)?;
            }
            let _ = std::fs::remove_file(fake_token(&context.state_dir, &instance));
            Ok(serde_json::to_value(Stopped { stopped: true })?)
        }
        Request::List { context, pool } => {
            let state = fake_load(&context)?;
            let instances = state
                .instances
                .into_values()
                .filter(|i| pool.as_deref().is_none_or(|p| i.pool == p))
                .collect();
            Ok(serde_json::to_value(Listed { instances })?)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_fits_is_the_scarcest_resource() {
        let free = Capacity {
            instances: Some(4),
            cpus: Some(3.0),
            memory: Some(2 * 1024 * 1024 * 1024),
            named: BTreeMap::from([("unreal".to_owned(), 1.0)]),
        };
        let small = Resources {
            cpus: 0.5,
            memory: 512 * 1024 * 1024,
            named: BTreeMap::new(),
        };
        assert_eq!(fits(&free, &small), 4, "memory allows 4, instances 4");
        let big = Resources {
            cpus: 2.0,
            ..small.clone()
        };
        assert_eq!(fits(&free, &big), 1, "three CPUs hold one of two");
        let editor = Resources {
            named: BTreeMap::from([("unreal".to_owned(), 1.0)]),
            ..small.clone()
        };
        assert_eq!(fits(&free, &editor), 1, "one editor at a time");
        let gpu = Resources {
            named: BTreeMap::from([("gpu".to_owned(), 1.0)]),
            ..small
        };
        assert_eq!(
            fits(&free, &gpu),
            0,
            "a resource the machine lacks fits none"
        );
    }

    #[test]
    fn running_instances_take_their_share() {
        let capacity = Capacity {
            instances: Some(4),
            cpus: Some(2.0),
            memory: None,
            named: BTreeMap::from([("unreal".to_owned(), 1.0)]),
        };
        let one = Resources {
            cpus: 0.5,
            memory: 0,
            named: BTreeMap::from([("unreal".to_owned(), 1.0)]),
        };
        let free = free_of(&capacity, std::slice::from_ref(&one));
        assert_eq!(free.instances, Some(3));
        assert_eq!(free.cpus, Some(1.5));
        assert_eq!(free.named["unreal"], 0.0);
        assert_eq!(fits(&free, &one), 0);
    }

    #[test]
    fn a_start_block_cannot_set_the_instance_token() {
        for key in SCRUBBED {
            let mut start = Map::new();
            start.insert("command".into(), json!(["agent"]));
            start.insert("env".into(), json!({ key: "secret" }));
            let err = start_block(&start).err().expect("refused before the join");
            assert!(err.to_string().contains(key), "{err}");
        }
    }

    #[test]
    fn the_detected_machine_is_only_ever_lowered() {
        let detected = process_capacity(&Map::new()).unwrap();
        let mut config = Map::new();
        config.insert("cpus".into(), json!(100_000));
        config.insert("memory".into(), json!("1G"));
        config.insert("max_instances".into(), json!(2));
        let lowered = process_capacity(&config).unwrap();
        assert_eq!(lowered.cpus, detected.cpus, "a higher figure is ignored");
        assert!(lowered.memory.unwrap() <= 1024 * 1024 * 1024);
        assert_eq!(lowered.instances, Some(2));
    }
}
