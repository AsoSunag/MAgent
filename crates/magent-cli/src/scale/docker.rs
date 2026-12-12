//! The `docker` provider (week 7, day 5, design decision 19), run as
//! `board provider docker`: one container per slot, on the Docker Engine
//! the provider reaches.
//!
//! It speaks the Engine's HTTP API itself, over a Unix socket or plain TCP,
//! and uses four calls only, so a socket proxy can allow exactly those and
//! nothing else:
//!
//! | Call                         | For                                      |
//! |------------------------------|------------------------------------------|
//! | `GET /containers/json`       | `list`, `describe`, and finding a slot's container |
//! | `POST /containers/create`    | `start`                                  |
//! | `POST /containers/{id}/start`| `start`                                  |
//! | `POST /containers/{id}/stop` | `stop`                                   |
//!
//! It never pulls an image, removes a container, mounts anything or
//! execs into one: the image must be on the Docker host already, and each
//! container is created with `AutoRemove`, so Docker removes it when it
//! stops. Each container runs with no capabilities, `no-new-privileges`,
//! an init process, and the CPUs and memory its pool asks for.
//!
//! The provider keeps no state of its own: Docker labels say which pool,
//! slot and scope a container belongs to (`org.magent.*`), so `list`
//! rebuilds the view after a restart.
//!
//! **The token.** The container gets the slot's one-time join code in
//! `BOARD_JOIN_CODE`, with `BOARD_URL`, and its entrypoint trades the code
//! for the slot's token itself (`board worker join`; the demo image's
//! `/magent/scripts/instance-entrypoint.sh` does it). The token goes from
//! the board to the container and nowhere else; the code works once, so a
//! copy of it read later from `docker inspect` is spent.
//!
//! **Settings**, from the provider's block of `scale.yaml`, else from the
//! environment the scaler runs in:
//!
//! - `host`: the Engine, as `unix:///var/run/docker.sock` (the default) or
//!   `tcp://socket-proxy:2375`; else `DOCKER_HOST`.
//! - `image`: the image of a pool whose `start` block names none; else
//!   `MAGENT_DOCKER_IMAGE`.
//! - `network`: the network every container joins, which must reach the
//!   board; else `MAGENT_DOCKER_NETWORK`; else Docker's default bridge.
//! - `scope`: a name that keeps this scaler's containers apart from
//!   another's on the same Docker host; else `MAGENT_DOCKER_SCOPE`; else
//!   `magent`.
//! - `max_instances`, `cpus`, `memory` and `resources`, as for the
//!   `process` provider: what all the containers together may use. There is
//!   no detection (the proxy allows no `GET /info`), so with none set only
//!   the pools' own limits apply.
//!
//! **A pool's `start` block** for this provider: `image`, `entrypoint` and
//! `command` (lists of strings), `cwd`, `env` (variables and their values,
//! never a secret: the block is in the log) and `pass_env` (names of
//! variables copied from the scaler's environment, such as
//! `ANTHROPIC_API_KEY`). Any other key is refused, so a pool cannot ask for
//! a mount, a port or a privilege.

use std::collections::BTreeMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, anyhow, bail};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use super::protocol::{
    Capacity, Context, Description, Instance, InstanceState, Listed, Request, Resources, Start,
    Started, Stopped,
};
use super::providers::{SCRUBBED, board_settings, fits, free_of, instance_id};

/// Every container this provider starts carries this label.
const PROVIDER_LABEL: &str = "org.magent.provider";
const SCOPE_LABEL: &str = "org.magent.scope";
const POOL_LABEL: &str = "org.magent.pool";
const SLOT_LABEL: &str = "org.magent.slot";
const WORKER_LABEL: &str = "org.magent.worker";
const INSTANCE_LABEL: &str = "org.magent.instance";
/// What the container was given, as JSON, so `describe` can count it.
const RESOURCES_LABEL: &str = "org.magent.resources";

/// The variable the container's entrypoint reads the join code from: the
/// one `board worker join` reads.
pub const JOIN_CODE_VAR: &str = "BOARD_JOIN_CODE";

/// The keys a pool's `start` block may hold for this provider.
const START_KEYS: [&str; 6] = ["image", "entrypoint", "command", "cwd", "env", "pass_env"];

/// How long one call to the Engine may take, beyond a stop's grace period.
const ENGINE_PATIENCE: Duration = Duration::from_secs(30);

pub async fn docker(request: Request) -> anyhow::Result<Value> {
    match request {
        Request::Describe { context, pools } => {
            let settings = Settings::of(&context)?;
            let capacity = capacity(&context.config)?;
            let used: Vec<Resources> = settings
                .containers(None, None)
                .await?
                .into_iter()
                .filter(Container::running)
                .map(|c| c.resources())
                .collect();
            let free = free_of(&capacity, &used);
            Ok(serde_json::to_value(Description {
                name: "docker".to_owned(),
                fits: pools
                    .iter()
                    .map(|(pool, one)| (pool.clone(), fits(&free, one)))
                    .collect(),
                capacity,
                free,
                cost_per_hour: 0.0,
                labels: Vec::new(),
            })?)
        }
        Request::Start { context, start } => {
            let settings = Settings::of(&context)?;
            Ok(serde_json::to_value(
                settings.start(&context, start).await?,
            )?)
        }
        Request::Stop {
            context,
            instance,
            grace_seconds,
        } => {
            let settings = Settings::of(&context)?;
            for container in settings.containers(None, Some(&instance)).await? {
                if container.running() {
                    settings.stop(&container.id, grace_seconds).await?;
                }
            }
            Ok(serde_json::to_value(Stopped { stopped: true })?)
        }
        Request::List { context, pool } => {
            let settings = Settings::of(&context)?;
            let mut by_instance: BTreeMap<String, Instance> = BTreeMap::new();
            for container in settings.containers(pool.as_deref(), None).await? {
                let Some(instance) = container.instance() else {
                    continue;
                };
                // A running container wins over an exited one of the same
                // slot that Docker has not removed yet.
                let keep = by_instance
                    .get(&instance.instance)
                    .is_some_and(|i| i.state == InstanceState::Running);
                if !keep {
                    by_instance.insert(instance.instance.clone(), instance);
                }
            }
            Ok(serde_json::to_value(Listed {
                instances: by_instance.into_values().collect(),
            })?)
        }
    }
}

// ---- settings ----------------------------------------------------------------

/// Where the Engine is.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Endpoint {
    Unix(String),
    Tcp(String),
}

impl Endpoint {
    fn parse(host: &str) -> anyhow::Result<Endpoint> {
        let host = host.trim();
        if let Some(path) = host.strip_prefix("unix://") {
            if path.is_empty() {
                bail!("host: unix:// needs the socket's path, such as unix:///var/run/docker.sock");
            }
            return Ok(Endpoint::Unix(path.to_owned()));
        }
        if let Some(rest) = host
            .strip_prefix("tcp://")
            .or_else(|| host.strip_prefix("http://"))
        {
            let authority = rest.trim_end_matches('/');
            if authority.is_empty() || authority.contains('/') {
                bail!("host: {host} is not tcp://HOST:PORT");
            }
            let authority = if authority
                .rsplit_once(':')
                .is_some_and(|(_, p)| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
            {
                authority.to_owned()
            } else {
                format!("{authority}:2375")
            };
            return Ok(Endpoint::Tcp(authority));
        }
        bail!(
            "host: {host} is not one the docker provider reaches: give unix://PATH or \
             tcp://HOST:PORT (a socket proxy); TLS, ssh:// and npipe:// are not supported"
        )
    }
}

/// The provider's settings for one request.
struct Settings {
    endpoint: Endpoint,
    image: Option<String>,
    network: Option<String>,
    scope: String,
    patience: Duration,
}

fn setting(config: &Map<String, Value>, key: &str, var: &str) -> anyhow::Result<Option<String>> {
    match config.get(key) {
        Some(Value::String(s)) if !s.trim().is_empty() => Ok(Some(s.trim().to_owned())),
        Some(Value::Null) | None => Ok(std::env::var(var)
            .ok()
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())),
        Some(other) => bail!("providers.docker.{key}: a string, not {other}"),
    }
}

impl Settings {
    fn of(context: &Context) -> anyhow::Result<Settings> {
        let config = &context.config;
        let host = setting(config, "host", "DOCKER_HOST")?
            .unwrap_or_else(|| "unix:///var/run/docker.sock".to_owned());
        let scope =
            setting(config, "scope", "MAGENT_DOCKER_SCOPE")?.unwrap_or_else(|| "magent".to_owned());
        if !valid_name(&scope) {
            bail!(
                "providers.docker.scope: {scope:?} is not a name: letters, digits, `.`, `_` and \
                 `-`, starting with a letter or digit"
            );
        }
        Ok(Settings {
            endpoint: Endpoint::parse(&host)?,
            image: setting(config, "image", "MAGENT_DOCKER_IMAGE")?,
            network: setting(config, "network", "MAGENT_DOCKER_NETWORK")?,
            scope,
            patience: ENGINE_PATIENCE,
        })
    }

    /// Call the Engine: the status and the body.
    async fn call(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
        grace: Duration,
    ) -> anyhow::Result<(u16, Vec<u8>)> {
        let body = body.map(serde_json::to_vec).transpose()?;
        let what = format!("{method} {}", path.split('?').next().unwrap_or(path));
        let exchange = async {
            match &self.endpoint {
                Endpoint::Tcp(authority) => {
                    let stream = tokio::net::TcpStream::connect(authority)
                        .await
                        .with_context(|| {
                            format!("could not reach the Docker Engine at {authority}")
                        })?;
                    exchange(stream, method, path, body.as_deref()).await
                }
                #[cfg(unix)]
                Endpoint::Unix(socket) => {
                    let stream =
                        tokio::net::UnixStream::connect(socket)
                            .await
                            .with_context(|| {
                                format!("could not reach the Docker Engine at {socket}")
                            })?;
                    exchange(stream, method, path, body.as_deref()).await
                }
                #[cfg(not(unix))]
                Endpoint::Unix(socket) => {
                    bail!("unix://{socket}: this system has no Unix sockets; give tcp://HOST:PORT")
                }
            }
        };
        tokio::time::timeout(self.patience + grace, exchange)
            .await
            .map_err(|_| anyhow!("the Docker Engine did not answer {what} in time"))?
            .with_context(|| what)
    }

    /// The containers of this scope, of one pool or one instance, running
    /// or not.
    async fn containers(
        &self,
        pool: Option<&str>,
        instance: Option<&str>,
    ) -> anyhow::Result<Vec<Container>> {
        let mut labels = vec![
            format!("{PROVIDER_LABEL}=docker"),
            format!("{SCOPE_LABEL}={}", self.scope),
        ];
        if let Some(pool) = pool {
            labels.push(format!("{POOL_LABEL}={pool}"));
        }
        if let Some(instance) = instance {
            labels.push(format!("{INSTANCE_LABEL}={instance}"));
        }
        let filters = json!({ "label": labels }).to_string();
        let path = format!("/containers/json?all=1&filters={}", encode(&filters));
        let (status, body) = self.call("GET", &path, None, Duration::ZERO).await?;
        if status != 200 {
            bail!("listing containers: {}", engine_error(status, &body));
        }
        serde_json::from_slice(&body).context("the Docker Engine's list is not one this reads")
    }

    async fn start(&self, context: &Context, start: Start) -> anyhow::Result<Started> {
        let id = instance_id(&start.pool, start.slot);
        let existing = self.containers(None, Some(&id)).await?;
        // A slot's container that runs is its instance: a second start
        // answers with it, and spends nothing.
        if existing.iter().any(Container::running) {
            return Ok(Started { instance: id });
        }
        // A container an earlier start created but never started (its
        // start never reached the daemon, or the scaler stopped in
        // between) is not removed by AutoRemove, and the proxy allows no
        // DELETE. Its join code is dead: the board dropped it when it
        // opened this start's code for the same worker. So start it: the
        // join is refused, it exits and AutoRemove removes it.
        for leftover in existing.iter().filter(|c| c.state == "created") {
            if let Err(err) = self.start_leftover(&leftover.id).await {
                eprintln!(
                    "docker: {id}: could not clear the never-started container {}: {err:#}",
                    leftover.id
                );
            }
        }
        let block = StartBlock::of(&start.start)?;
        let image = block
            .image
            .clone()
            .or_else(|| self.image.clone())
            .ok_or_else(|| {
                anyhow!(
                    "start.image: the docker provider needs an image, in the pool's start block or \
                 as providers.docker.image (MAGENT_DOCKER_IMAGE)"
                )
            })?;
        let (insecure, _) = board_settings(&context.config);
        let mut env = vec![
            format!("BOARD_URL={}", start.board_url),
            format!("{JOIN_CODE_VAR}={}", start.join_code),
            format!("MAGENT_POOL={}", start.pool),
            format!("MAGENT_SLOT={}", start.slot),
            format!("MAGENT_WORKER={}", start.worker),
        ];
        if insecure {
            env.push("BOARD_INSECURE=1".to_owned());
        }
        for (key, value) in &block.env {
            env.push(format!("{key}={value}"));
        }
        for key in &block.pass_env {
            if let Ok(value) = std::env::var(key) {
                env.push(format!("{key}={value}"));
            }
        }
        let resources = &start.resources;
        let labels = json!({
            PROVIDER_LABEL: "docker",
            SCOPE_LABEL: self.scope,
            POOL_LABEL: start.pool,
            SLOT_LABEL: start.slot.to_string(),
            WORKER_LABEL: start.worker,
            INSTANCE_LABEL: id,
            RESOURCES_LABEL: serde_json::to_string(resources)?,
        });
        let mut host = json!({
            // Docker removes the container once it stops: nothing to
            // clean up, and no DELETE through the proxy.
            "AutoRemove": true,
            "Init": true,
            "CapDrop": ["ALL"],
            "SecurityOpt": ["no-new-privileges:true"],
        });
        if resources.cpus > 0.0 {
            host["NanoCpus"] = json!((resources.cpus * 1e9).round() as u64);
        }
        if resources.memory > 0 {
            host["Memory"] = json!(resources.memory);
        }
        if let Some(network) = &self.network {
            host["NetworkMode"] = json!(network);
        }
        let mut body = json!({
            "Image": image,
            "Env": env,
            "Labels": labels,
            "HostConfig": host,
        });
        if let Some(entrypoint) = &block.entrypoint {
            body["Entrypoint"] = json!(entrypoint);
        }
        if let Some(command) = &block.command {
            body["Cmd"] = json!(command);
        }
        if let Some(cwd) = &block.cwd {
            body["WorkingDir"] = json!(cwd);
        }
        let name = format!("{}-{id}-{}", self.scope, suffix());
        let (status, answer) = self
            .call(
                "POST",
                &format!("/containers/create?name={}", encode(&name)),
                Some(&body),
                Duration::ZERO,
            )
            .await?;
        if status == 404 {
            bail!(
                "image {image} is not on this Docker host, and the docker provider never pulls: \
                 pull or build it there first ({})",
                engine_error(status, &answer)
            );
        }
        if status != 201 {
            bail!("creating {id}: {}", engine_error(status, &answer));
        }
        #[derive(Deserialize)]
        struct Created {
            #[serde(rename = "Id")]
            id: String,
        }
        let created: Created =
            serde_json::from_slice(&answer).context("the Docker Engine's create answer")?;
        let (status, answer) = self
            .call(
                "POST",
                &format!("/containers/{}/start", created.id),
                None,
                Duration::ZERO,
            )
            .await?;
        if status != 204 && status != 304 {
            // A start the daemon tried and failed removes the container
            // (AutoRemove). One that never reached it leaves the container
            // created: the next start of the slot clears it (above).
            bail!("starting {id}: {}", engine_error(status, &answer));
        }
        Ok(Started { instance: id })
    }

    /// Start a never-started container of a slot so that it exits on its
    /// dead join code and Docker removes it.
    async fn start_leftover(&self, container: &str) -> anyhow::Result<()> {
        let (status, answer) = self
            .call(
                "POST",
                &format!("/containers/{container}/start"),
                None,
                Duration::ZERO,
            )
            .await?;
        // 304: already started; 404: already gone.
        match status {
            204 | 304 | 404 => Ok(()),
            _ => bail!("{}", engine_error(status, &answer)),
        }
    }

    async fn stop(&self, container: &str, grace_seconds: u64) -> anyhow::Result<()> {
        let (status, answer) = self
            .call(
                "POST",
                &format!("/containers/{container}/stop?t={grace_seconds}"),
                None,
                Duration::from_secs(grace_seconds),
            )
            .await?;
        // 304: already stopped; 404: already gone (AutoRemove).
        match status {
            204 | 304 | 404 => Ok(()),
            _ => bail!("stopping {container}: {}", engine_error(status, &answer)),
        }
    }
}

/// Letters, digits, `.`, `_` and `-`, starting with a letter or digit: a
/// part of a container name Docker accepts.
fn valid_name(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// A few hex digits that keep a new container's name apart from one of
/// the same slot that Docker has not removed yet.
fn suffix() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos() ^ (d.as_secs() as u32));
    format!("{:06x}", (nanos ^ std::process::id()) & 0xff_ffff)
}

/// What this machine lets the provider use: only what its block says.
fn capacity(config: &Map<String, Value>) -> anyhow::Result<Capacity> {
    let cpus = config
        .get("cpus")
        .map(|v| super::protocol::number("cpus", v).map_err(anyhow::Error::msg))
        .transpose()?;
    let memory = config
        .get("memory")
        .map(|v| super::protocol::memory("memory", v).map_err(anyhow::Error::msg))
        .transpose()?;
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
        cpus,
        memory,
        named,
    })
}

// ---- a pool's start block ---------------------------------------------------------

/// What a pool's start block tells the docker provider.
#[derive(Debug, Default, PartialEq)]
struct StartBlock {
    image: Option<String>,
    entrypoint: Option<Vec<String>>,
    command: Option<Vec<String>>,
    cwd: Option<String>,
    env: Vec<(String, String)>,
    pass_env: Vec<String>,
}

/// The variables the provider sets itself: Docker keeps the last of two
/// with one name, so a pool's own would win over them.
const PROVIDED: [&str; 5] = [
    "BOARD_URL",
    "BOARD_INSECURE",
    "MAGENT_POOL",
    "MAGENT_SLOT",
    "MAGENT_WORKER",
];

/// A variable the pool may not set or pass: the instance's token, and the
/// code it is traded for, come from the join only, and the board it joins,
/// and whether that board's certificate is checked, from the scaler.
fn reserved(key: &str) -> bool {
    SCRUBBED.contains(&key) || key == JOIN_CODE_VAR || PROVIDED.contains(&key)
}

fn strings(key: &str, value: &Value) -> anyhow::Result<Vec<String>> {
    value
        .as_array()
        .and_then(|a| {
            a.iter()
                .map(|v| v.as_str().map(str::to_owned))
                .collect::<Option<Vec<_>>>()
        })
        .ok_or_else(|| anyhow!("start.{key}: a list of strings"))
}

impl StartBlock {
    fn of(start: &Map<String, Value>) -> anyhow::Result<StartBlock> {
        for key in start.keys() {
            if !START_KEYS.contains(&key.as_str()) {
                bail!(
                    "start.{key}: the docker provider reads {} only; it never mounts, publishes \
                     a port or grants a privilege",
                    START_KEYS.join(", ")
                );
            }
        }
        let mut block = StartBlock::default();
        if let Some(image) = start.get("image") {
            let image = image
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| anyhow!("start.image: an image name, such as ghcr.io/x/y:1.0"))?;
            block.image = Some(image.to_owned());
        }
        if let Some(v) = start.get("entrypoint") {
            block.entrypoint = Some(strings("entrypoint", v)?);
        }
        if let Some(v) = start.get("command") {
            block.command = Some(strings("command", v)?);
        }
        if let Some(v) = start.get("cwd") {
            block.cwd = Some(
                v.as_str()
                    .ok_or_else(|| anyhow!("start.cwd: a path in the container"))?
                    .to_owned(),
            );
        }
        if let Some(vars) = start.get("env") {
            let Some(vars) = vars.as_object() else {
                bail!("start.env: a mapping of variable to value");
            };
            for (key, value) in vars {
                if reserved(key) {
                    bail!(
                        "start.env.{key}: the provider sets it (the instance's board, slot and \
                         join), not the pool"
                    );
                }
                let value = match value {
                    Value::String(s) => s.clone(),
                    Value::Number(_) | Value::Bool(_) => value.to_string(),
                    _ => bail!("start.env.{key}: a string"),
                };
                block.env.push((key.clone(), value));
            }
        }
        if let Some(v) = start.get("pass_env") {
            for key in strings("pass_env", v)? {
                if reserved(&key) {
                    bail!(
                        "start.pass_env: {key}: the provider sets it (the instance's board, slot \
                         and join), not the scaler's environment"
                    );
                }
                block.pass_env.push(key);
            }
        }
        Ok(block)
    }
}

// ---- the Engine's answers ---------------------------------------------------------

/// One container, as `GET /containers/json` lists it.
#[derive(Debug, Clone, Deserialize)]
struct Container {
    #[serde(rename = "Id")]
    id: String,
    #[serde(rename = "State", default)]
    state: String,
    #[serde(rename = "Labels", default)]
    labels: BTreeMap<String, String>,
}

impl Container {
    /// The container is its slot's instance: it holds the slot and its
    /// CPUs and memory. A paused one does too, so a start makes no second
    /// container beside it, and a stop stops it.
    fn running(&self) -> bool {
        matches!(self.state.as_str(), "running" | "restarting" | "paused")
    }

    fn instance(&self) -> Option<Instance> {
        Some(Instance {
            instance: self.labels.get(INSTANCE_LABEL)?.clone(),
            pool: self.labels.get(POOL_LABEL)?.clone(),
            slot: self.labels.get(SLOT_LABEL)?.parse().ok()?,
            state: if self.running() {
                InstanceState::Running
            } else {
                InstanceState::Exited
            },
        })
    }

    fn resources(&self) -> Resources {
        self.labels
            .get(RESOURCES_LABEL)
            .and_then(|r| serde_json::from_str(r).ok())
            .unwrap_or_default()
    }
}

/// The Engine's `{"message": ...}`, or the status.
fn engine_error(status: u16, body: &[u8]) -> String {
    let message = serde_json::from_slice::<Value>(body)
        .ok()
        .and_then(|v| v.get("message").and_then(Value::as_str).map(str::to_owned))
        .unwrap_or_else(|| String::from_utf8_lossy(body).trim().to_owned());
    if message.is_empty() {
        format!("the Docker Engine answered {status}")
    } else {
        format!("the Docker Engine answered {status}: {message}")
    }
}

/// Percent-encode a query value.
fn encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len() * 3);
    for b in value.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

// ---- HTTP/1.0 over a stream ------------------------------------------------------

/// One request and its answer on a new connection. HTTP/1.0, so the
/// Engine answers with the whole body and closes; a chunked answer is read
/// too.
async fn exchange<S: AsyncRead + AsyncWrite + Unpin>(
    mut stream: S,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
) -> anyhow::Result<(u16, Vec<u8>)> {
    let mut head = format!("{method} {path} HTTP/1.0\r\nHost: docker\r\nConnection: close\r\n");
    match body {
        Some(body) => head.push_str(&format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n\r\n",
            body.len()
        )),
        None => head.push_str("Content-Length: 0\r\n\r\n"),
    }
    stream.write_all(head.as_bytes()).await?;
    if let Some(body) = body {
        stream.write_all(body).await?;
    }
    stream.flush().await?;
    let mut answer = Vec::new();
    stream.read_to_end(&mut answer).await?;
    parse_answer(&answer)
}

fn parse_answer(answer: &[u8]) -> anyhow::Result<(u16, Vec<u8>)> {
    let split = answer
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| anyhow!("the Docker Engine's answer has no end of headers"))?;
    let head = std::str::from_utf8(&answer[..split]).context("the answer's headers")?;
    let body = &answer[split + 4..];
    let mut lines = head.split("\r\n");
    let status_line = lines.next().unwrap_or_default();
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| anyhow!("the Docker Engine's answer starts {status_line:?}"))?;
    let chunked = lines.any(|line| {
        line.split_once(':').is_some_and(|(k, v)| {
            k.trim().eq_ignore_ascii_case("transfer-encoding")
                && v.trim().eq_ignore_ascii_case("chunked")
        })
    });
    let body = if chunked {
        dechunk(body)?
    } else {
        body.to_vec()
    };
    Ok((status, body))
}

fn dechunk(mut body: &[u8]) -> anyhow::Result<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let end = body
            .windows(2)
            .position(|w| w == b"\r\n")
            .ok_or_else(|| anyhow!("a chunk without its size line"))?;
        let size = std::str::from_utf8(&body[..end])?;
        let size = size.split(';').next().unwrap_or_default().trim();
        let size = usize::from_str_radix(size, 16).context("a chunk's size")?;
        body = &body[end + 2..];
        if size == 0 {
            return Ok(out);
        }
        if body.len() < size {
            bail!("a chunk cut short");
        }
        out.extend_from_slice(&body[..size]);
        body = body.get(size + 2..).unwrap_or_default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    use axum::Router;
    use axum::body::Bytes;
    use axum::extract::{Path, Query, State};
    use axum::http::StatusCode;
    use axum::response::IntoResponse;
    use axum::routing::{get, post};

    /// A Docker Engine that holds containers in memory and records every
    /// call, at a TCP address, as the socket proxy would be.
    #[derive(Default)]
    struct Engine {
        calls: Vec<String>,
        containers: Vec<(String, String, Value)>, // id, state, create body
        images: Vec<String>,
        /// Starts that fail before they reach the daemon, leaving the
        /// container created.
        lost_starts: u32,
    }

    type Shared = Arc<Mutex<Engine>>;

    async fn list(
        State(engine): State<Shared>,
        Query(q): Query<BTreeMap<String, String>>,
    ) -> impl IntoResponse {
        let mut engine = engine.lock().unwrap();
        engine.calls.push("GET /containers/json".into());
        let wanted: Vec<String> = q
            .get("filters")
            .and_then(|f| serde_json::from_str::<Value>(f).ok())
            .and_then(|f| serde_json::from_value(f["label"].clone()).ok())
            .unwrap_or_default();
        let out: Vec<Value> = engine
            .containers
            .iter()
            .filter(|(_, _, body)| {
                wanted.iter().all(|w| {
                    let (k, v) = w.split_once('=').unwrap();
                    body["Labels"][k].as_str() == Some(v)
                })
            })
            .map(|(id, state, body)| json!({ "Id": id, "State": state, "Labels": body["Labels"] }))
            .collect();
        axum::Json(out)
    }

    async fn create(State(engine): State<Shared>, body: Bytes) -> impl IntoResponse {
        let mut engine = engine.lock().unwrap();
        engine.calls.push("POST /containers/create".into());
        let body: Value = serde_json::from_slice(&body).unwrap();
        let image = body["Image"].as_str().unwrap().to_owned();
        if !engine.images.contains(&image) {
            return (
                StatusCode::NOT_FOUND,
                axum::Json(json!({ "message": format!("No such image: {image}") })),
            );
        }
        let id = format!("c{}", engine.containers.len() + 1);
        engine.containers.push((id.clone(), "created".into(), body));
        (
            StatusCode::CREATED,
            axum::Json(json!({ "Id": id, "Warnings": [] })),
        )
    }

    async fn act(
        State(engine): State<Shared>,
        Path((id, verb)): Path<(String, String)>,
        Query(q): Query<BTreeMap<String, String>>,
    ) -> StatusCode {
        let mut engine = engine.lock().unwrap();
        engine.calls.push(format!(
            "POST /containers/{id}/{verb}{}",
            q.get("t").map(|t| format!("?t={t}")).unwrap_or_default()
        ));
        let Some(at) = engine.containers.iter().position(|(c, _, _)| *c == id) else {
            return StatusCode::NOT_FOUND;
        };
        match verb.as_str() {
            "start" if engine.lost_starts > 0 => {
                engine.lost_starts -= 1;
                StatusCode::INTERNAL_SERVER_ERROR
            }
            "start" => {
                engine.containers[at].1 = "running".into();
                StatusCode::NO_CONTENT
            }
            "stop" => {
                // AutoRemove: gone once stopped.
                engine.containers.remove(at);
                StatusCode::NO_CONTENT
            }
            _ => StatusCode::NOT_FOUND,
        }
    }

    async fn engine() -> (Shared, Context) {
        let shared: Shared = Arc::default();
        shared
            .lock()
            .unwrap()
            .images
            .push("magent-demo:test".into());
        let app = Router::new()
            .route("/containers/json", get(list))
            .route("/containers/create", post(create))
            .route("/containers/{id}/{verb}", post(act))
            .with_state(shared.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let mut config = Map::new();
        config.insert("host".into(), json!(format!("tcp://{addr}")));
        config.insert("network".into(), json!("magent-workers"));
        config.insert("scope".into(), json!("test"));
        config.insert("insecure".into(), json!(true));
        (
            shared,
            Context {
                config,
                state_dir: PathBuf::from("/nonexistent"),
            },
        )
    }

    fn start(slot: u32, block: Value) -> Start {
        Start {
            pool: "planners".into(),
            slot,
            worker: format!("planners-{slot}"),
            board_url: "http://board:7700".into(),
            join_code: format!("mgj_code{slot}"),
            start: serde_json::from_value(block).unwrap(),
            resources: Resources {
                cpus: 0.5,
                memory: 512 * 1024 * 1024,
                named: BTreeMap::new(),
            },
        }
    }

    fn block() -> Value {
        json!({
            "image": "magent-demo:test",
            "entrypoint": ["/magent/scripts/instance-entrypoint.sh"],
            "command": ["node", "dist/main.js", "--role", "plan"],
            "cwd": "/magent/workers/release-notes-agent",
            "env": { "MAGENT_FAKE_MODELS": 1 },
        })
    }

    #[tokio::test]
    async fn a_start_creates_one_locked_down_container_per_slot() {
        let (engine, context) = engine().await;
        let answer = docker(Request::Start {
            context: context.clone(),
            start: start(1, block()),
        })
        .await
        .unwrap();
        assert_eq!(answer, json!({ "instance": "planners-1" }));
        // A second start of the running slot answers the same instance and
        // creates nothing.
        let again = docker(Request::Start {
            context: context.clone(),
            start: start(1, block()),
        })
        .await
        .unwrap();
        assert_eq!(again, answer);

        let engine = engine.lock().unwrap();
        assert_eq!(
            engine.calls,
            [
                "GET /containers/json",
                "POST /containers/create",
                "POST /containers/c1/start",
                "GET /containers/json",
            ]
        );
        assert_eq!(engine.containers.len(), 1);
        let body = &engine.containers[0].2;
        let env: Vec<&str> = body["Env"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert!(env.contains(&"BOARD_URL=http://board:7700"));
        assert!(env.contains(&"BOARD_JOIN_CODE=mgj_code1"));
        assert!(env.contains(&"MAGENT_WORKER=planners-1"));
        assert!(env.contains(&"BOARD_INSECURE=1"));
        assert!(env.contains(&"MAGENT_FAKE_MODELS=1"));
        assert!(!env.iter().any(|e| e.starts_with("BOARD_TOKEN")));
        assert_eq!(body["Labels"][INSTANCE_LABEL], "planners-1");
        assert_eq!(body["Labels"][SCOPE_LABEL], "test");
        assert_eq!(
            body["Entrypoint"][0],
            "/magent/scripts/instance-entrypoint.sh"
        );
        assert_eq!(body["WorkingDir"], "/magent/workers/release-notes-agent");
        let host = &body["HostConfig"];
        assert_eq!(host["AutoRemove"], true);
        assert_eq!(host["CapDrop"], json!(["ALL"]));
        assert_eq!(host["SecurityOpt"], json!(["no-new-privileges:true"]));
        assert_eq!(host["NetworkMode"], "magent-workers");
        assert_eq!(host["NanoCpus"], 500_000_000u64);
        assert_eq!(host["Memory"], 512u64 * 1024 * 1024);
        for never in ["Binds", "Mounts", "Privileged", "PortBindings", "CapAdd"] {
            assert!(host.get(never).is_none(), "{never}");
        }
    }

    #[tokio::test]
    async fn a_never_started_container_is_cleared_by_the_slots_next_start() {
        let (engine, context) = engine().await;
        engine.lock().unwrap().lost_starts = 1;
        let failed = docker(Request::Start {
            context: context.clone(),
            start: start(1, block()),
        })
        .await
        .unwrap_err();
        assert!(
            format!("{failed:#}").contains("starting planners-1"),
            "{failed:#}"
        );
        assert_eq!(engine.lock().unwrap().containers[0].1, "created");

        docker(Request::Start {
            context: context.clone(),
            start: start(1, block()),
        })
        .await
        .unwrap();
        let engine = engine.lock().unwrap();
        assert_eq!(
            engine.calls,
            [
                "GET /containers/json",
                "POST /containers/create",
                "POST /containers/c1/start",
                "GET /containers/json",
                // The leftover, started so that it exits on its dead code.
                "POST /containers/c1/start",
                "POST /containers/create",
                "POST /containers/c2/start",
            ]
        );
        assert!(
            engine
                .containers
                .iter()
                .all(|(_, state, _)| state != "created")
        );
    }

    #[tokio::test]
    async fn a_paused_container_is_still_its_slots_instance() {
        let (engine, context) = engine().await;
        docker(Request::Start {
            context: context.clone(),
            start: start(1, block()),
        })
        .await
        .unwrap();
        engine.lock().unwrap().containers[0].1 = "paused".into();

        // A start answers the paused container and creates no second one.
        docker(Request::Start {
            context: context.clone(),
            start: start(1, block()),
        })
        .await
        .unwrap();
        assert_eq!(engine.lock().unwrap().containers.len(), 1);
        let listed: Listed = serde_json::from_value(
            docker(Request::List {
                context: context.clone(),
                pool: Some("planners".into()),
            })
            .await
            .unwrap(),
        )
        .unwrap();
        assert_eq!(listed.instances[0].state, InstanceState::Running);

        docker(Request::Stop {
            context: context.clone(),
            instance: "planners-1".into(),
            grace_seconds: 5,
        })
        .await
        .unwrap();
        assert!(engine.lock().unwrap().containers.is_empty());
    }

    #[tokio::test]
    async fn list_describe_and_stop_go_by_the_containers_labels() {
        let (engine, context) = engine().await;
        for slot in [1, 2] {
            docker(Request::Start {
                context: context.clone(),
                start: start(slot, block()),
            })
            .await
            .unwrap();
        }
        // Another scope's container is not this provider's.
        let mut other = context.clone();
        other.config.insert("scope".into(), json!("elsewhere"));
        docker(Request::Start {
            context: other.clone(),
            start: start(1, block()),
        })
        .await
        .unwrap();

        let listed: Listed = serde_json::from_value(
            docker(Request::List {
                context: context.clone(),
                pool: Some("planners".into()),
            })
            .await
            .unwrap(),
        )
        .unwrap();
        let ids: Vec<&str> = listed
            .instances
            .iter()
            .map(|i| i.instance.as_str())
            .collect();
        assert_eq!(ids, ["planners-1", "planners-2"]);
        assert!(
            listed
                .instances
                .iter()
                .all(|i| i.state == InstanceState::Running)
        );

        let mut limited = context.clone();
        limited.config.insert("max_instances".into(), json!(3));
        limited.config.insert("memory".into(), json!("2G"));
        let one = Resources {
            cpus: 0.5,
            memory: 512 * 1024 * 1024,
            named: BTreeMap::new(),
        };
        let described: Description = serde_json::from_value(
            docker(Request::Describe {
                context: limited,
                pools: BTreeMap::from([("planners".to_owned(), one)]),
            })
            .await
            .unwrap(),
        )
        .unwrap();
        assert_eq!(described.free.instances, Some(1), "two of three run");
        assert_eq!(described.free.memory, Some(1024 * 1024 * 1024));
        assert_eq!(described.fits["planners"], 1);

        let stopped = docker(Request::Stop {
            context: context.clone(),
            instance: "planners-2".into(),
            grace_seconds: 7,
        })
        .await
        .unwrap();
        assert_eq!(stopped, json!({ "stopped": true }));
        // Stopping what is gone succeeds.
        docker(Request::Stop {
            context: context.clone(),
            instance: "planners-2".into(),
            grace_seconds: 7,
        })
        .await
        .unwrap();
        let engine = engine.lock().unwrap();
        assert!(
            engine
                .calls
                .contains(&"POST /containers/c2/stop?t=7".to_owned())
        );
        assert_eq!(
            engine
                .calls
                .iter()
                .filter(|c| c.ends_with("/stop?t=7"))
                .count(),
            1
        );
        assert_eq!(
            engine.containers.len(),
            2,
            "planners-1 here, and the other scope's"
        );
    }

    #[tokio::test]
    async fn an_image_the_host_lacks_is_never_pulled() {
        let (engine, context) = engine().await;
        let mut b = block();
        b["image"] = json!("ghcr.io/nowhere/nothing:1");
        let err = docker(Request::Start {
            context,
            start: start(1, b),
        })
        .await
        .unwrap_err();
        assert!(err.to_string().contains("never pulls"), "{err}");
        assert!(engine.lock().unwrap().containers.is_empty());
    }

    #[test]
    fn a_start_block_asks_for_nothing_but_a_process() {
        let of = |v: Value| StartBlock::of(&serde_json::from_value(v).unwrap());
        assert!(of(block()).is_ok());
        for key in ["volumes", "privileged", "ports", "mounts", "network"] {
            let mut b = block();
            b[key] = json!(true);
            let err = of(b).unwrap_err().to_string();
            assert!(err.contains(&format!("start.{key}")), "{err}");
        }
        for key in [
            "BOARD_TOKEN",
            "BOARD_TOKEN_FILE",
            "BOARD_JOIN_CODE",
            "BOARD_URL",
            "BOARD_INSECURE",
            "MAGENT_POOL",
            "MAGENT_SLOT",
            "MAGENT_WORKER",
        ] {
            let mut b = block();
            b["env"] = json!({ key: "x" });
            assert!(of(b).unwrap_err().to_string().contains(key));
            let mut b = block();
            b["pass_env"] = json!([key]);
            assert!(of(b).unwrap_err().to_string().contains(key));
        }
        let passed = of(json!({ "pass_env": ["ANTHROPIC_API_KEY"] })).unwrap();
        assert_eq!(passed.pass_env, ["ANTHROPIC_API_KEY"]);
    }

    #[test]
    fn the_engine_is_a_unix_socket_or_plain_tcp() {
        assert_eq!(
            Endpoint::parse("unix:///var/run/docker.sock").unwrap(),
            Endpoint::Unix("/var/run/docker.sock".into())
        );
        assert_eq!(
            Endpoint::parse("tcp://socket-proxy:2375").unwrap(),
            Endpoint::Tcp("socket-proxy:2375".into())
        );
        assert_eq!(
            Endpoint::parse("tcp://socket-proxy").unwrap(),
            Endpoint::Tcp("socket-proxy:2375".into())
        );
        assert!(Endpoint::parse("ssh://me@host").is_err());
        assert!(Endpoint::parse("npipe:////./pipe/docker_engine").is_err());
        assert!(Endpoint::parse("https://host:2376").is_err());
    }

    #[test]
    fn answers_are_read_whole_or_chunked() {
        let plain = b"HTTP/1.0 200 OK\r\nContent-Type: application/json\r\n\r\n[]";
        assert_eq!(parse_answer(plain).unwrap(), (200, b"[]".to_vec()));
        let chunked =
            b"HTTP/1.1 201 Created\r\nTransfer-Encoding: chunked\r\n\r\n4\r\n{\"a\"\r\n3\r\n:1}\r\n0\r\n\r\n";
        assert_eq!(parse_answer(chunked).unwrap(), (201, b"{\"a\":1}".to_vec()));
        assert!(parse_answer(b"garbage").is_err());
        assert_eq!(
            encode("{\"label\":[\"a=b\"]}"),
            "%7B%22label%22%3A%5B%22a%3Db%22%5D%7D"
        );
    }
}
