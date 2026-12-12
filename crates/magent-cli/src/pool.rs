//! `board pool` (week 7, design decision 19): the pools of workers a scaler
//! may start. `list`, `show` and `change` are clients of the HTTP API;
//! `export` writes the pools the board's log holds back to pool files for
//! git. Like `board policy export`, it opens the database read-only and
//! never migrates it, so it runs beside the server.

use std::path::Path;
use std::process::ExitCode;

use anyhow::{Context, bail};
use magent_policy::Pool;
use magent_store::Store;

use crate::args::{PoolArgs, PoolCommand, PoolExportArgs};

pub async fn pool(args: PoolArgs) -> anyhow::Result<ExitCode> {
    match args.command {
        PoolCommand::List(remote) => crate::client::pool_list(remote).await,
        PoolCommand::Show(args) => crate::client::pool_show(args).await,
        PoolCommand::Change(args) => crate::client::pool_change(args).await,
        PoolCommand::Export(args) => export(args).await,
    }
}

async fn export(args: PoolExportArgs) -> anyhow::Result<ExitCode> {
    // Opening a missing file would create an empty board with no pools.
    if !args.db.is_file() {
        bail!("{}: no such database", args.db.display());
    }
    let store = Store::open_read_only(&args.db)
        .await
        .with_context(|| format!("{}: could not open", args.db.display()))?;
    let records = store.pools().await;
    store.close().await;
    let mut records = records?;
    if let Some(only) = &args.pool {
        records.retain(|r| &r.name == only);
        if records.is_empty() {
            bail!("the board has no pool {only}");
        }
    }
    let mut files = Vec::with_capacity(records.len());
    for record in &records {
        let pool = Pool::from_value(&record.pool)
            .map_err(|reason| anyhow::anyhow!("pool {}: {reason}", record.name))?;
        files.push((record.name.as_str(), pool.to_yaml()));
    }
    if args.dir == Path::new("-") {
        for (n, (_, yaml)) in files.iter().enumerate() {
            if n > 0 {
                println!("---");
            }
            print!("{yaml}");
        }
        return Ok(ExitCode::SUCCESS);
    }
    if files.is_empty() {
        println!("the board has no pools");
        return Ok(ExitCode::SUCCESS);
    }
    std::fs::create_dir_all(&args.dir)
        .with_context(|| format!("could not create {}", args.dir.display()))?;
    for (name, yaml) in &files {
        let path = args.dir.join(format!("{name}.yaml"));
        let before = std::fs::read_to_string(&path).ok();
        if before.as_deref() == Some(yaml.as_str()) {
            println!("unchanged {}", path.display());
            continue;
        }
        std::fs::write(&path, yaml)
            .with_context(|| format!("could not write {}", path.display()))?;
        println!(
            "{} {}",
            if before.is_some() { "wrote" } else { "created" },
            path.display()
        );
    }
    Ok(ExitCode::SUCCESS)
}

/// The merge patch a `board pool change` sends: the size flags under
/// `scale`, then each `--set PATH=VALUE` at its dotted path. A VALUE that
/// is valid JSON is read as JSON, else as text; a label's value is always
/// text, so `worker.labels.gpu=true` sets `gpu=true`, and `null` removes.
pub fn changes(
    min: Option<u32>,
    max: Option<u32>,
    tasks_per_worker: Option<u32>,
    idle_seconds: Option<u64>,
    sets: &[String],
) -> anyhow::Result<serde_json::Value> {
    use serde_json::{Map, Value};
    let mut patch = Value::Object(Map::new());
    let mut put = |path: &str, value: Value| -> anyhow::Result<()> {
        let keys: Vec<&str> = path.split('.').collect();
        if keys.iter().any(|k| k.is_empty()) {
            bail!("--set {path}: a dotted path such as scale.max");
        }
        let mut at = &mut patch;
        for key in &keys[..keys.len() - 1] {
            let fields = at.as_object_mut().expect("only objects are walked");
            at = fields
                .entry((*key).to_owned())
                .or_insert_with(|| Value::Object(Map::new()));
            if !at.is_object() {
                bail!("--set {path}: {key} is set to a value above");
            }
        }
        at.as_object_mut()
            .expect("only objects are walked")
            .insert(keys[keys.len() - 1].to_owned(), value);
        Ok(())
    };
    if let Some(min) = min {
        put("scale.min", min.into())?;
    }
    if let Some(max) = max {
        put("scale.max", max.into())?;
    }
    if let Some(n) = tasks_per_worker {
        put("scale.tasks_per_worker", n.into())?;
    }
    if let Some(n) = idle_seconds {
        put("scale.idle_seconds", n.into())?;
    }
    for set in sets {
        let Some((path, value)) = set.split_once('=') else {
            bail!("--set {set}: write PATH=VALUE, such as scale.max=5");
        };
        let path = path.trim();
        let value = match serde_json::from_str::<Value>(value) {
            Ok(Value::Null) => Value::Null,
            _ if path.starts_with("worker.labels.") => Value::String(value.to_owned()),
            Ok(json) => json,
            Err(_) => Value::String(value.to_owned()),
        };
        put(path, value)?;
    }
    Ok(patch)
}

#[cfg(test)]
mod tests {
    use super::changes;
    use serde_json::json;

    #[test]
    fn the_flags_and_sets_make_one_merge_patch() {
        let sets = [
            "worker.labels.gpu=true".to_owned(),
            "scale.cooldown_seconds=60".to_owned(),
            "description=null".to_owned(),
            "worker.labels.model=opus".to_owned(),
        ];
        let patch = changes(Some(1), Some(4), None, None, &sets).unwrap();
        assert_eq!(
            patch,
            json!({
                "scale": { "min": 1, "max": 4, "cooldown_seconds": 60 },
                "worker": { "labels": { "gpu": "true", "model": "opus" } },
                "description": null
            })
        );
        assert!(changes(None, None, None, None, &["scale".to_owned()]).is_err());
        assert!(changes(None, None, None, None, &["scale..max=1".to_owned()]).is_err());
        assert!(changes(Some(1), None, None, None, &["scale.min.x=2".to_owned()]).is_err());
    }
}
