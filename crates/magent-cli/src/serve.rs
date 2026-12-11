//! `board serve`: the HTTP API and the lease sweeper over one database.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use magent_server::{App, Config, SystemClock, router, spawn_sweeper};
use tracing_subscriber::EnvFilter;

use crate::args::ServeArgs;

pub async fn serve(args: ServeArgs) -> anyhow::Result<ExitCode> {
    // Logs go to stderr; RUST_LOG overrides the level.
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .with_writer(std::io::stderr)
        .init();

    // Every policy file is checked before the database is opened or the
    // port bound, so a broken one stops the server at once; the files then
    // seed the log with the types it does not know yet. Workers are not read
    // from any file: the admin registers them with `board worker register`.
    let config = Config {
        database: args.db.clone(),
        policies: args.policies.clone(),
        data_dir: args
            .data_dir
            .clone()
            .unwrap_or_else(|| args.db.with_extension("data")),
        admins: args
            .admins
            .iter()
            .map(|a| a.trim().to_owned())
            .filter(|a| !a.is_empty())
            .collect(),
    };
    let app = App::open(&config, Arc::new(SystemClock))
        .await
        .context("could not start the board")?;
    // The types seeded into the log, and the files that differ from it: the
    // log is the policy, so a changed file needs saying (week 6, DD 16).
    for note in app.startup_notes() {
        eprintln!("board: {note}");
    }
    let listener = tokio::net::TcpListener::bind(args.addr)
        .await
        .with_context(|| format!("could not listen on {}", args.addr))?;
    let addr = listener.local_addr()?;

    // The first start on a database issues the admin token. It is shown
    // here once and never again: the board keeps only its hash. With
    // --admin-token-file it goes to that file instead, whose directory is
    // checked first: a token issued and then not written would be lost.
    let token_file = args.admin_token_file.as_deref().map(TokenFile::new);
    if let Some(file) = &token_file {
        file.check_writable()?;
    }
    match (
        app.bootstrap_admin().await.context("admin token")?,
        &token_file,
    ) {
        (Some(token), None) => {
            eprintln!("board: admin token (shown once, keep it safe): {token}")
        }
        (Some(token), Some(file)) => match file.write(&token) {
            Ok(()) => eprintln!(
                "board: wrote the admin token to {}, readable by this user only",
                file.path.display()
            ),
            // The board already keeps the token's hash, and no later start
            // issues another: print it rather than lose it.
            Err(err) => {
                eprintln!("board: {err:#}");
                eprintln!("board: admin token (shown once, keep it safe): {token}");
            }
        },
        (None, Some(file)) if !file.path.exists() => eprintln!(
            "board: this database issued its admin token on an earlier start; {} does not hold it",
            file.path.display()
        ),
        (None, _) => {}
    }

    let sweeper = spawn_sweeper(app.clone(), Duration::from_millis(args.sweep_ms));
    // A plain line, not a log record: scripts and the end-to-end tests read
    // the port from it when started with port 0.
    eprintln!("board: serving http://{addr}");

    let served = axum::serve(listener, router(app.clone()))
        .with_graceful_shutdown(async {
            // If the signal handler cannot be installed, serve until killed.
            if tokio::signal::ctrl_c().await.is_err() {
                std::future::pending::<()>().await;
            }
        })
        .await;
    sweeper.abort();
    app.store().close().await;
    served.context("server error")?;
    eprintln!("board: stopped");
    Ok(ExitCode::SUCCESS)
}

/// Where `--admin-token-file` puts the token: written whole or not at all
/// (a temporary file renamed over it), readable by its owner only on Unix.
struct TokenFile {
    path: PathBuf,
    temp: PathBuf,
}

impl TokenFile {
    fn new(path: &Path) -> TokenFile {
        let mut name = path.file_name().unwrap_or_default().to_os_string();
        name.push(".tmp");
        TokenFile {
            path: path.to_path_buf(),
            temp: path.with_file_name(name),
        }
    }

    /// A new, empty temporary file. A leftover one is removed first, so the
    /// mode below always applies and a symlink there is not followed.
    fn create_temp(&self) -> anyhow::Result<File> {
        match fs::remove_file(&self.temp) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(e).with_context(|| format!("could not remove {}", self.temp.display()));
            }
            _ => {}
        }
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        options.open(&self.temp).with_context(|| {
            format!(
                "could not write the admin token file {}",
                self.temp.display()
            )
        })
    }

    /// Fail before the token is issued if it could not be written.
    fn check_writable(&self) -> anyhow::Result<()> {
        drop(self.create_temp()?);
        fs::remove_file(&self.temp)
            .with_context(|| format!("could not remove {}", self.temp.display()))
    }

    fn write(&self, token: &str) -> anyhow::Result<()> {
        let mut file = self.create_temp()?;
        file.write_all(token.as_bytes())?;
        file.sync_all()?;
        drop(file);
        fs::rename(&self.temp, &self.path).with_context(|| {
            format!(
                "could not write the admin token file {}",
                self.path.display()
            )
        })
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};

    use super::TokenFile;

    #[test]
    fn a_leftover_temp_file_does_not_keep_its_mode() {
        let dir = tempfile::tempdir().unwrap();
        let file = TokenFile::new(&dir.path().join("admin.token"));
        fs::write(&file.temp, "stale").unwrap();
        fs::set_permissions(&file.temp, fs::Permissions::from_mode(0o644)).unwrap();

        file.write("mgt_new").unwrap();

        let mode = fs::metadata(&file.path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        assert_eq!(fs::read_to_string(&file.path).unwrap(), "mgt_new");
        assert!(!file.temp.exists());
    }

    #[test]
    fn a_symlink_at_the_temp_path_is_not_followed() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("elsewhere");
        fs::write(&target, "untouched").unwrap();
        let file = TokenFile::new(&dir.path().join("admin.token"));
        symlink(&target, &file.temp).unwrap();

        file.write("mgt_new").unwrap();

        assert_eq!(fs::read_to_string(&target).unwrap(), "untouched");
        assert_eq!(fs::read_to_string(&file.path).unwrap(), "mgt_new");
    }
}
