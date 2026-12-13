//! `board scale` (week 7, design decision 19): the autoscaler.
//!
//! A client of the HTTP API like the GitHub intake, holding a `scaler`
//! token whose capabilities name the pools it may scale. Every few seconds
//! it reads demand and the pools, asks each pool's provider which instances
//! run, and starts or stops instances to bring each pool to the size its
//! queued work wants. Workers still pull from the queue: the scaler never
//! hands a task to anyone, it only makes sure a matching worker exists.
//!
//! - **Starting** takes the lowest free slot, asks the board to bring the
//!   slot's worker in line with the pool and for a one-time join code
//!   (`POST /pools/{name}/slots/{n}/start`), checks the provider has room
//!   (`describe`), and asks it to `start` an instance with the code. The
//!   instance trades the code for its token on its own, so the scaler never
//!   holds a worker's token.
//! - **Stopping** only takes an instance whose worker holds no task and has
//!   been idle for the pool's `idle_seconds`: the provider stops it, with a
//!   grace period, and the board disables its slot, which revokes the token
//!   and would release any claim. An instance that dies mid-task loses its
//!   lease as today, and the task goes back to the queue.
//! - **Cleaning up**: an instance the provider reports as exited is cleared
//!   and its slot disabled; so is an active slot no instance runs in.
//! - Each change of a pool's size is recorded as `pool_scaled`, with the
//!   demand the scaler saw. Starting a process is not board state.
//! - **Limits** (week 7, day 6): each look, the scaler tells the board what
//!   the pool's provider runs and has room for
//!   (`POST /pools/{name}/capacity`). The board answers the size every limit
//!   allows (the pool's `max`, its task types' `claim.max_concurrent`, that
//!   room, the pool's daily budget and the board's `--max-scaled`; the
//!   lowest wins), and records `pool_capped` or `pool_uncapped` when the
//!   limit that binds changes. The scaler aims for that size: it starts up
//!   to it, and stops idle instances above it.
//!
//! The scaler reads no metrics, sends no policy command and never starts a
//! person: a pool only starts `agent` workers.

pub mod config;
pub mod docker;
pub mod protocol;
pub mod providers;

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::path::PathBuf;
use std::process::{ExitCode, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context as _, anyhow, bail};
use magent_policy::Pool;
use reqwest::{Method, StatusCode};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use time::OffsetDateTime;
use tokio::io::AsyncWriteExt;

use crate::args::{Remote, ScaleArgs, ScaleOptions};
use crate::client::{ApiFailure, Client};
use config::{Overrides, ScaleConfig};
use protocol::{Context, Description, Instance, InstanceState, Listed, Request, Resources, Start};

/// How long a provider may take to answer, beyond a stop's grace period.
const PROVIDER_PATIENCE: Duration = Duration::from_secs(60);

/// The file a provider writes its answer to, in the state folder, removed
/// when dropped.
struct AnswerFile(PathBuf);

impl AnswerFile {
    fn new(dir: &std::path::Path) -> anyhow::Result<AnswerFile> {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Ok(AnswerFile(
            dir.join(format!(".answer-{}-{n}.json", std::process::id())),
        ))
    }

    fn writer(&self) -> anyhow::Result<Stdio> {
        let file = std::fs::File::create(&self.0)
            .with_context(|| format!("could not create {}", self.0.display()))?;
        Ok(Stdio::from(file))
    }

    fn read(&self) -> anyhow::Result<Vec<u8>> {
        std::fs::read(&self.0).with_context(|| format!("could not read {}", self.0.display()))
    }
}

impl Drop for AnswerFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// What the scaler needs to run.
#[derive(Debug, Clone)]
pub struct Settings {
    pub remote: Remote,
    pub config: ScaleConfig,
    /// Where providers keep their state.
    pub state_dir: PathBuf,
    /// The board URL instances join and work through.
    pub instance_url: String,
    pub interval: Duration,
    pub grace_seconds: u64,
    /// Scale only these pools; every pool the token may scale if empty.
    pub pools: Vec<String>,
    /// Stop every instance on the way out, as `board up` does.
    pub stop_on_exit: bool,
}

/// Where providers keep their state when `--state-dir` is not given.
pub const DEFAULT_STATE_DIR: &str = ".magent-scale";

/// The scaler's settings from its options.
pub fn settings(
    remote: Remote,
    options: &ScaleOptions,
    instance_url: Option<String>,
    default_state_dir: PathBuf,
    stop_on_exit: bool,
) -> anyhow::Result<Settings> {
    let mut config = ScaleConfig::load(options.config.as_deref())?;
    config.apply(&Overrides {
        max_instances: options.max_instances,
        cpus: options.cpus,
        memory: options.memory.clone(),
    })?;
    Ok(Settings {
        instance_url: instance_url.unwrap_or_else(|| remote.url.clone()),
        remote,
        config,
        state_dir: options.state_dir.clone().unwrap_or(default_state_dir),
        interval: Duration::from_millis(options.interval_ms),
        grace_seconds: options.grace_seconds,
        pools: options.scale_pools.clone(),
        stop_on_exit,
    })
}

/// `board scale`.
pub async fn scale(args: ScaleArgs) -> anyhow::Result<ExitCode> {
    let settings = settings(
        args.remote,
        &args.options,
        args.instance_url,
        PathBuf::from(DEFAULT_STATE_DIR),
        args.stop_on_exit,
    )?;
    let mut scaler = Scaler::new(settings)?;
    if args.once {
        scaler.tick().await?;
        return Ok(ExitCode::SUCCESS);
    }
    eprintln!("scale: watching the queue");
    scaler.run(stop_signal()).await?;
    Ok(ExitCode::SUCCESS)
}

/// Ctrl-C, or SIGTERM where there is one: `docker stop` and a service
/// manager stop the scaler with SIGTERM, and it then stops its instances
/// as it does on Ctrl-C (`--stop-on-exit`).
async fn stop_signal() {
    let ctrl_c = async {
        if tokio::signal::ctrl_c().await.is_err() {
            std::future::pending::<()>().await;
        }
    };
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut term) => {
                tokio::select! {
                    () = ctrl_c => {}
                    _ = term.recv() => {}
                }
            }
            Err(_) => ctrl_c.await,
        }
    }
    #[cfg(not(unix))]
    ctrl_c.await;
}

/// The pool's share of demand, as `GET /demand` gives it.
#[derive(Debug, Clone, Deserialize)]
struct PoolDemand {
    pool: String,
    queued: u64,
    wanted: u32,
    /// What every limit allows: the size to aim for (week 7, day 6). A
    /// board from before day 6 sends none, and `wanted` is the size.
    #[serde(default)]
    size: Option<u32>,
    #[serde(default)]
    capped_by: Option<String>,
}

impl PoolDemand {
    fn size(&self) -> u32 {
        self.size.unwrap_or(self.wanted)
    }
}

/// What `POST /pools/{name}/capacity` answers.
#[derive(Debug, Deserialize)]
struct CapacityReply {
    demand: PoolDemand,
}

#[derive(Debug, Deserialize)]
struct DemandView {
    pools: Vec<PoolDemand>,
}

#[derive(Debug, Deserialize)]
struct PoolView {
    name: String,
    pool: Value,
}

/// One slot, as `GET /pools/{name}/slots` gives it.
#[derive(Debug, Clone, Deserialize)]
pub struct SlotView {
    pub slot: u32,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub held: Vec<Value>,
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub idle_since: Option<OffsetDateTime>,
}

#[derive(Debug, Deserialize)]
struct SlotStarted {
    code: String,
}

/// What one tick decided for one pool.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plan {
    /// Slots to start.
    pub start: Vec<u32>,
    /// Instances to stop, by slot.
    pub stop: Vec<u32>,
}

/// Decide what to start and stop in one pool. `running` are the slots
/// whose instances run; `cooling` says the pool changed less than its
/// `cooldown_seconds` ago.
pub fn plan(
    pool: &Pool,
    wanted: u32,
    running: &BTreeSet<u32>,
    slots: &[SlotView],
    now: OffsetDateTime,
    cooling: bool,
) -> Plan {
    let mut out = Plan::default();
    let have = u32::try_from(running.len()).unwrap_or(u32::MAX);
    if cooling || have == wanted {
        return out;
    }
    let scale = pool.scale();
    if have < wanted {
        out.start = (1..=scale.max)
            .filter(|n| !running.contains(n))
            .take((wanted - have) as usize)
            .collect();
        return out;
    }
    let idle_for = time::Duration::seconds(i64::try_from(scale.idle_seconds).unwrap_or(i64::MAX));
    let by_slot: BTreeMap<u32, &SlotView> = slots.iter().map(|s| (s.slot, s)).collect();
    let idle = |n: &u32| match by_slot.get(n) {
        Some(view) => view.held.is_empty() && view.idle_since.is_none_or(|at| now - at >= idle_for),
        // A slot the board does not know holds nothing.
        None => true,
    };
    // The highest slots first, so the pool shrinks from the top and a slot
    // past a lowered max goes before one within it.
    out.stop = running
        .iter()
        .rev()
        .copied()
        .filter(idle)
        .take((have - wanted) as usize)
        .collect();
    out
}

/// The scaler's state between ticks.
pub struct Scaler {
    settings: Settings,
    client: Client,
    /// When each pool last changed size, for its cooldown.
    changed: BTreeMap<String, Instant>,
    /// Pools this scaler leaves alone, each said once: refused by the board,
    /// or with a provider that could not be run.
    warned: BTreeSet<String>,
    /// The limit holding each capped pool back, as last said.
    capped: BTreeMap<String, String>,
}

impl Scaler {
    pub fn new(settings: Settings) -> anyhow::Result<Scaler> {
        let client = Client::new(&settings.remote)?;
        Ok(Scaler {
            settings,
            client,
            changed: BTreeMap::new(),
            warned: BTreeSet::new(),
            capped: BTreeMap::new(),
        })
    }

    /// Tick until `shutdown` resolves, then stop every instance if asked.
    pub async fn run(&mut self, shutdown: impl Future<Output = ()>) -> anyhow::Result<()> {
        let mut shutdown = std::pin::pin!(shutdown);
        loop {
            if let Err(err) = self.tick().await {
                eprintln!("scale: {err:#}");
            }
            tokio::select! {
                () = &mut shutdown => break,
                () = tokio::time::sleep(self.settings.interval) => {}
            }
        }
        if self.settings.stop_on_exit {
            self.stop_all().await?;
        }
        Ok(())
    }

    fn context(&self, provider: &str) -> Context {
        Context {
            config: self.settings.config.provider(provider),
            state_dir: self.settings.state_dir.clone(),
        }
    }

    /// Call a provider with one request; its answer.
    async fn call<T: DeserializeOwned>(
        &self,
        provider: &str,
        request: Request,
    ) -> anyhow::Result<T> {
        let command = self.settings.config.command(provider)?;
        let what = format!("{request:?}");
        // The answer goes to a file, not a pipe. On Windows a process
        // inherits every inheritable handle of its parent, so the instance a
        // provider starts holds the provider's stdout too; with a pipe, its
        // end would not come until the instance exits, and the scaler would
        // wait for it until it gave up.
        std::fs::create_dir_all(&self.settings.state_dir)
            .with_context(|| format!("could not create {}", self.settings.state_dir.display()))?;
        let answer_file = AnswerFile::new(&self.settings.state_dir)?;
        let mut child = tokio::process::Command::new(&command[0]);
        child
            .args(&command[1..])
            // The scaler's token is its own: no provider sees it.
            .env_remove("BOARD_TOKEN")
            .env_remove("BOARD_TOKEN_FILE")
            .stdin(Stdio::piped())
            .stdout(answer_file.writer()?)
            .stderr(Stdio::inherit())
            .kill_on_drop(true);
        let mut child = child
            .spawn()
            .with_context(|| format!("could not run provider {provider} ({})", command[0]))?;
        let body = serde_json::to_vec(&request)?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(&body).await?;
            stdin.shutdown().await?;
        }
        let patience = PROVIDER_PATIENCE + Duration::from_secs(self.settings.grace_seconds);
        let status = tokio::time::timeout(patience, child.wait())
            .await
            .map_err(|_| anyhow!("provider {provider} did not answer {what} in time"))??;
        let output = std::process::Output {
            status,
            stdout: answer_file.read()?,
            stderr: Vec::new(),
        };
        let answer: Value = serde_json::from_slice(&output.stdout).with_context(|| {
            format!("provider {provider} answered {what} with something that is not JSON")
        })?;
        if let Some(error) = answer.get("error") {
            let error = error
                .as_str()
                .map_or_else(|| error.to_string(), str::to_owned);
            bail!("provider {provider}: {what}: {error}");
        }
        if !output.status.success() {
            bail!("provider {provider}: {what} failed ({})", output.status);
        }
        serde_json::from_value(answer)
            .with_context(|| format!("provider {provider} answered {what} in another shape"))
    }

    /// The pools to look at this tick, checked as files are.
    async fn pools(&self) -> anyhow::Result<Vec<Pool>> {
        let views: Vec<PoolView> =
            serde_json::from_value(self.client.fetch(Method::GET, "/pools", &[], None).await?)?;
        let mut out = Vec::new();
        for view in views {
            if !self.settings.pools.is_empty() && !self.settings.pools.contains(&view.name) {
                continue;
            }
            match Pool::from_value(&view.pool) {
                Ok(pool) => out.push(pool),
                Err(err) => eprintln!("scale: pool {} does not load: {err}", view.name),
            }
        }
        Ok(out)
    }

    fn warn_once(&mut self, pool: &str, message: impl std::fmt::Display) {
        if self.warned.insert(pool.to_owned()) {
            eprintln!("scale: leaving pool {pool} alone: {message}");
        }
    }

    /// One look at every pool, and the changes it calls for.
    pub async fn tick(&mut self) -> anyhow::Result<()> {
        let demand: DemandView =
            serde_json::from_value(self.client.fetch(Method::GET, "/demand", &[], None).await?)?;
        let demand: BTreeMap<String, PoolDemand> = demand
            .pools
            .into_iter()
            .map(|d| (d.pool.clone(), d))
            .collect();
        for pool in self.pools().await? {
            if self.warned.contains(pool.name()) {
                continue;
            }
            let Some(want) = demand.get(pool.name()).cloned() else {
                continue;
            };
            if let Err(err) = self.tick_pool(&pool, &want).await {
                match err.downcast_ref::<ApiFailure>() {
                    Some(f) if f.status == StatusCode::FORBIDDEN => {
                        self.warn_once(pool.name(), f);
                    }
                    _ => eprintln!("scale: pool {}: {err:#}", pool.name()),
                }
            }
        }
        Ok(())
    }

    async fn tick_pool(&mut self, pool: &Pool, want: &PoolDemand) -> anyhow::Result<()> {
        let name = pool.name().to_owned();
        let provider = pool.provider().to_owned();
        // The board refuses this first, with a 403, for a pool the scaler
        // may not scale: then the provider is never asked.
        let slots: Vec<SlotView> = serde_json::from_value(
            self.client
                .fetch(Method::GET, &format!("/pools/{name}/slots"), &[], None)
                .await?,
        )?;
        let listed: Listed = match self
            .call(
                &provider,
                Request::List {
                    context: self.context(&provider),
                    pool: Some(name.clone()),
                },
            )
            .await
        {
            Ok(listed) => listed,
            Err(err) => {
                self.warn_once(&name, format!("{err:#}"));
                return Ok(());
            }
        };

        // Clean up first: an instance that exited, and an active slot no
        // instance runs in, lose their token.
        let mut running: BTreeMap<u32, Instance> = BTreeMap::new();
        for instance in listed.instances {
            match instance.state {
                InstanceState::Running => {
                    running.insert(instance.slot, instance);
                }
                InstanceState::Exited => {
                    eprintln!("scale: {name}: instance {} exited", instance.instance);
                    self.stop_instance(&provider, &instance.instance).await?;
                    self.stop_slot(&name, instance.slot, "its instance exited")
                        .await?;
                }
            }
        }
        for view in &slots {
            if view.status.as_deref() == Some("active") && !running.contains_key(&view.slot) {
                self.stop_slot(&name, view.slot, "no instance runs in it")
                    .await?;
            }
        }

        // Week 7, day 6: tell the board what the provider has room for,
        // and aim for the size every limit allows.
        let want = match self.report(pool, &provider, &running).await {
            Ok(Some(reported)) => reported,
            Ok(None) => want.clone(),
            Err(err) => {
                eprintln!("scale: {name}: could not report its capacity: {err:#}");
                want.clone()
            }
        };
        let want = &want;
        self.note_cap(&name, want.capped_by.as_deref(), want);

        let cooldown = Duration::from_secs(pool.scale().cooldown_seconds);
        let cooling = self
            .changed
            .get(&name)
            .is_some_and(|at| at.elapsed() < cooldown);
        let keys: BTreeSet<u32> = running.keys().copied().collect();
        let plan = plan(
            pool,
            want.size(),
            &keys,
            &slots,
            OffsetDateTime::now_utc(),
            cooling,
        );
        let from = u32::try_from(running.len()).unwrap_or(u32::MAX);
        let mut to = from;
        for slot in &plan.start {
            match self.start(pool, *slot).await {
                Ok(true) => to += 1,
                Ok(false) => break,
                Err(err) => {
                    eprintln!("scale: {name}: could not start slot {slot}: {err:#}");
                    break;
                }
            }
        }
        for slot in &plan.stop {
            let instance = &running[slot].instance;
            self.stop_instance(&provider, instance).await?;
            self.stop_slot(
                &name,
                *slot,
                &format!("idle for {}s", pool.scale().idle_seconds),
            )
            .await?;
            to -= 1;
        }
        if to != from {
            self.changed.insert(name.clone(), Instant::now());
            eprintln!(
                "scale: {name}: {from} -> {to} ({} queued, {} wanted)",
                want.queued, want.wanted
            );
            self.record(&name, from, to, want.queued, want.wanted)
                .await?;
        }
        Ok(())
    }

    /// Ask the pool's provider how many more instances fit, and report it
    /// with the instances running: the pool's share of demand with every
    /// limit applied. `None` from a board that predates the report.
    async fn report(
        &self,
        pool: &Pool,
        provider: &str,
        running: &BTreeMap<u32, Instance>,
    ) -> anyhow::Result<Option<PoolDemand>> {
        let name = pool.name();
        let resources = Resources::of_pool(pool.resources()).map_err(anyhow::Error::msg)?;
        let described: Description = self
            .call(
                provider,
                Request::Describe {
                    context: self.context(provider),
                    pools: BTreeMap::from([(name.to_owned(), resources)]),
                },
            )
            .await?;
        let fits = described.fits.get(name).copied().unwrap_or(0);
        let running = u32::try_from(running.len()).unwrap_or(u32::MAX);
        let reply = self
            .client
            .fetch(
                Method::POST,
                &format!("/pools/{name}/capacity"),
                &[],
                Some(json!({ "running": running, "fits": fits })),
            )
            .await;
        match reply {
            Ok(reply) => Ok(Some(serde_json::from_value::<CapacityReply>(reply)?.demand)),
            Err(err)
                if err.downcast_ref::<ApiFailure>().is_some_and(|f| {
                    matches!(
                        f.status,
                        StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED
                    ) && f.rule != "pool.unknown"
                }) =>
            {
                Ok(None)
            }
            Err(err) => Err(err),
        }
    }

    /// Say once when a limit starts or stops holding a pool back.
    fn note_cap(&mut self, pool: &str, limit: Option<&str>, want: &PoolDemand) {
        let before = self.capped.get(pool).cloned();
        if before.as_deref() == limit {
            return;
        }
        match limit {
            Some(limit) => {
                eprintln!(
                    "scale: {pool}: capped by {} at {} ({} wanted)",
                    crate::client::limit_words(limit),
                    want.size(),
                    want.wanted
                );
                self.capped.insert(pool.to_owned(), limit.to_owned());
            }
            None => {
                eprintln!("scale: {pool}: no longer capped");
                self.capped.remove(pool);
            }
        }
    }

    /// Start slot `slot` of `pool` if its provider has room: `false` if it
    /// has none.
    async fn start(&mut self, pool: &Pool, slot: u32) -> anyhow::Result<bool> {
        let name = pool.name();
        let provider = pool.provider();
        let resources = Resources::of_pool(pool.resources()).map_err(anyhow::Error::msg)?;
        let described: Description = self
            .call(
                provider,
                Request::Describe {
                    context: self.context(provider),
                    pools: BTreeMap::from([(name.to_owned(), resources.clone())]),
                },
            )
            .await?;
        if described.fits.get(name).copied().unwrap_or(0) == 0 {
            eprintln!("scale: {name}: provider {provider} has no room for another instance");
            return Ok(false);
        }
        let started: SlotStarted = serde_json::from_value(
            self.client
                .fetch(
                    Method::POST,
                    &format!("/pools/{name}/slots/{slot}/start"),
                    &[],
                    None,
                )
                .await?,
        )?;
        let request = Request::Start {
            context: self.context(provider),
            start: Start {
                pool: name.to_owned(),
                slot,
                worker: pool.slot_id(slot).to_string(),
                board_url: self.settings.instance_url.clone(),
                join_code: started.code,
                start: pool.start().clone(),
                resources,
            },
        };
        match self.call::<protocol::Started>(provider, request).await {
            Ok(_) => Ok(true),
            Err(err) => {
                // The code is spent or will expire; the slot must not stay
                // open with no instance behind it.
                self.stop_slot(name, slot, "its instance did not start")
                    .await?;
                Err(err)
            }
        }
    }

    async fn stop_instance(&self, provider: &str, instance: &str) -> anyhow::Result<()> {
        let _: protocol::Stopped = self
            .call(
                provider,
                Request::Stop {
                    context: self.context(provider),
                    instance: instance.to_owned(),
                    grace_seconds: self.settings.grace_seconds,
                },
            )
            .await?;
        Ok(())
    }

    async fn stop_slot(&self, pool: &str, slot: u32, reason: &str) -> anyhow::Result<()> {
        self.client
            .send(
                Method::POST,
                &format!("/pools/{pool}/slots/{slot}/stop"),
                &[],
                Some(json!({ "reason": reason })),
            )
            .await?;
        Ok(())
    }

    async fn record(
        &self,
        pool: &str,
        from: u32,
        to: u32,
        queued: u64,
        wanted: u32,
    ) -> anyhow::Result<()> {
        self.client
            .send(
                Method::POST,
                &format!("/pools/{pool}/scaled"),
                &[],
                Some(json!({ "from": from, "to": to, "queued": queued, "wanted": wanted })),
            )
            .await?;
        Ok(())
    }

    /// Stop every instance of every pool this scaler looks after, and
    /// disable their slots: `board up` on its way out.
    pub async fn stop_all(&mut self) -> anyhow::Result<()> {
        let demand: DemandView =
            serde_json::from_value(self.client.fetch(Method::GET, "/demand", &[], None).await?)?;
        let demand: BTreeMap<String, PoolDemand> = demand
            .pools
            .into_iter()
            .map(|d| (d.pool.clone(), d))
            .collect();
        for pool in self.pools().await? {
            let name = pool.name().to_owned();
            if self.warned.contains(&name) {
                continue;
            }
            let provider = pool.provider().to_owned();
            let listed: Listed = match self
                .call(
                    &provider,
                    Request::List {
                        context: self.context(&provider),
                        pool: Some(name.clone()),
                    },
                )
                .await
            {
                Ok(listed) => listed,
                Err(err) => {
                    eprintln!("scale: {name}: {err:#}");
                    continue;
                }
            };
            let running = listed
                .instances
                .iter()
                .filter(|i| i.state == InstanceState::Running)
                .count();
            // All at once, so stopping takes one grace period however many
            // instances run, and fits in the time a service manager gives.
            let stops = listed
                .instances
                .iter()
                .map(|instance| self.stop_instance(&provider, &instance.instance));
            for stopped in futures_util::future::join_all(stops).await {
                stopped?;
            }
            for instance in &listed.instances {
                self.stop_slot(&name, instance.slot, "the scaler stopped")
                    .await?;
            }
            let from = u32::try_from(running).unwrap_or(u32::MAX);
            if from > 0 {
                eprintln!("scale: {name}: {from} -> 0 (the scaler stopped)");
                let (queued, wanted) = demand.get(&name).map_or((0, 0), |d| (d.queued, d.wanted));
                self.record(&name, from, 0, queued, wanted).await?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pool(extra: &str) -> Pool {
        Pool::from_yaml(&format!(
            "pool: drafters\nprovider: fake\nworker:\n  kind: agent\n  owner: gautier\n  \
             capabilities: [release-notes.draft]\nscale:\n  max: 3\n  idle_seconds: 60\n{extra}"
        ))
        .unwrap()
    }

    fn slot(n: u32, held: bool, idle_for: i64, now: OffsetDateTime) -> SlotView {
        SlotView {
            slot: n,
            status: Some("active".into()),
            held: if held {
                vec![json!("task")]
            } else {
                Vec::new()
            },
            idle_since: (!held).then(|| now - time::Duration::seconds(idle_for)),
        }
    }

    #[test]
    fn a_pool_grows_from_its_lowest_free_slot() {
        let pool = pool("");
        let now = OffsetDateTime::now_utc();
        let running = BTreeSet::from([2]);
        let p = plan(&pool, 3, &running, &[], now, false);
        assert_eq!(p.start, vec![1, 3]);
        assert!(p.stop.is_empty());
        // Never past max.
        let p = plan(&pool, 5, &running, &[], now, false);
        assert_eq!(p.start, vec![1, 3]);
    }

    #[test]
    fn a_pool_shrinks_only_by_idle_instances_from_the_top() {
        let pool = pool("");
        let now = OffsetDateTime::now_utc();
        let running = BTreeSet::from([1, 2, 3]);
        let slots = [
            slot(1, false, 600, now),
            slot(2, false, 10, now),
            slot(3, true, 0, now),
        ];
        // Slot 3 holds a task and slot 2 was busy 10 s ago: only 1 goes.
        let p = plan(&pool, 0, &running, &slots, now, false);
        assert_eq!(p.stop, vec![1]);
        let slots = [
            slot(1, false, 600, now),
            slot(2, false, 600, now),
            slot(3, false, 600, now),
        ];
        let p = plan(&pool, 1, &running, &slots, now, false);
        assert_eq!(p.stop, vec![3, 2]);
    }

    #[test]
    fn nothing_changes_while_the_pool_cools_down() {
        let pool = pool("");
        let now = OffsetDateTime::now_utc();
        let p = plan(&pool, 2, &BTreeSet::new(), &[], now, true);
        assert_eq!(p, Plan::default());
    }
}
