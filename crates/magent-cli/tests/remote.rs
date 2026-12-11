//! Week 6, design decision 17, through the binary: a worker on "another
//! machine" joins a board behind a TLS proxy with its own certificate
//! authority, as Caddy has on a LAN, then claims and submits over HTTPS.
//!
//! The proxy here is a few lines of tokio-rustls in the test process, in
//! front of a real `board serve`; the "other machine" is a separate home
//! folder. The join refuses to trust the proxy's certificate until it is
//! given the fingerprint the invite showed, pins the authority next to the
//! token, and never prints the token.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use assert_cmd::assert::Assert;
use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, DnType, IsCa, KeyPair};
use serde_json::Value;
use std::io::{BufRead, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::ServerConfig;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};

const BOARD: &str = env!("CARGO_BIN_EXE_board");
const TYPE: &str = "release-notes.draft";
const PATIENCE: Duration = Duration::from_secs(30);

fn repo(path: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(path)
}

/// A certificate authority and a leaf for 127.0.0.1 and localhost.
struct Pki {
    ca_pem: String,
    leaf: CertificateDer<'static>,
    key: PrivateKeyDer<'static>,
}

fn pki() -> Pki {
    let mut ca = CertificateParams::new(Vec::<String>::new()).unwrap();
    ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca.distinguished_name
        .push(DnType::CommonName, "MAgent test local authority");
    let ca = CertifiedIssuer::self_signed(ca, KeyPair::generate().unwrap()).unwrap();
    let leaf_key = KeyPair::generate().unwrap();
    let leaf = CertificateParams::new(vec!["127.0.0.1".to_owned(), "localhost".to_owned()])
        .unwrap()
        .signed_by(&leaf_key, &ca)
        .unwrap();
    Pki {
        ca_pem: ca.pem(),
        leaf: leaf.der().clone(),
        key: PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(leaf_key.serialize_der())),
    }
}

/// Terminate TLS on a free loopback port and pass the bytes to `board`.
/// Returns the proxy's address; it runs until the test process ends.
fn tls_proxy(pki: &Pki, board: SocketAddr) -> SocketAddr {
    let provider = Arc::new(tokio_rustls::rustls::crypto::aws_lc_rs::default_provider());
    let config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![pki.leaf.clone()], pki.key.clone_key())
        .unwrap();
    let acceptor = TlsAcceptor::from(Arc::new(config));
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async move {
                let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
                tx.send(listener.local_addr().unwrap()).unwrap();
                loop {
                    let Ok((stream, _)) = listener.accept().await else {
                        continue;
                    };
                    let acceptor = acceptor.clone();
                    tokio::spawn(async move {
                        // A client that refuses the certificate ends here.
                        let Ok(mut tls) = acceptor.accept(stream).await else {
                            return;
                        };
                        let Ok(mut upstream) = TcpStream::connect(board).await else {
                            return;
                        };
                        let _ = tokio::io::copy_bidirectional(&mut tls, &mut upstream).await;
                    });
                }
            });
    });
    rx.recv_timeout(PATIENCE).unwrap()
}

struct Served {
    child: Child,
    url: String,
    admin: String,
}

impl Drop for Served {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn serve(dir: &Path, tls_root: &Path) -> Served {
    let mut child = Command::new(BOARD)
        .arg("serve")
        .arg("--db")
        .arg(dir.join("board.sqlite"))
        .arg("--policies")
        .arg(repo("policies"))
        .arg("--tls-root")
        .arg(tls_root)
        .args(["--addr", "127.0.0.1:0"])
        .env("RUST_LOG", "warn")
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let stderr = child.stderr.take().unwrap();
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            eprintln!("[serve] {line}");
            if line.starts_with("board: admin token") || line.starts_with("board: serving ") {
                let _ = tx.send(line);
            }
        }
    });
    let mut admin = None;
    let url = loop {
        let line = rx.recv_timeout(PATIENCE).expect("board serve starts");
        match line.strip_prefix("board: serving ") {
            Some(url) => break url.to_owned(),
            None => admin = line.rsplit(' ').next().map(str::to_owned),
        }
    };
    Served {
        child,
        url,
        admin: admin.expect("a new board prints its admin token"),
    }
}

/// A `board` command with a clean environment: no BOARD_* from the shell,
/// and `home` as the user's home folder.
fn board(home: &Path, args: &[&str]) -> assert_cmd::Command {
    let mut cmd = assert_cmd::Command::new(BOARD);
    for var in [
        "BOARD_URL",
        "BOARD_TOKEN",
        "BOARD_TOKEN_FILE",
        "BOARD_CA_CERT",
        "BOARD_INSECURE",
    ] {
        cmd.env_remove(var);
    }
    cmd.env("HOME", home)
        .env("USERPROFILE", home)
        .current_dir(home)
        .args(args)
        .timeout(PATIENCE);
    cmd
}

fn output(out: &Assert) -> (String, String) {
    let o = out.get_output();
    (
        String::from_utf8_lossy(&o.stdout).into_owned(),
        String::from_utf8_lossy(&o.stderr).into_owned(),
    )
}

fn json(out: &Assert) -> Value {
    serde_json::from_slice(&out.get_output().stdout).unwrap()
}

#[test]
fn a_worker_on_another_machine_joins_over_https_then_claims_and_submits() {
    let pki = pki();
    let board_dir = tempfile::tempdir().unwrap();
    let root = board_dir.path().join("root.crt");
    std::fs::write(&root, &pki.ca_pem).unwrap();
    let served = serve(board_dir.path(), &root);
    let board_addr: SocketAddr = served.url.trim_start_matches("http://").parse().unwrap();
    let proxy = tls_proxy(&pki, board_addr);
    let https = format!("https://{proxy}");
    let admin_home = board_dir.path();
    let local = |token: &str, args: &[&str]| {
        let mut all = args.to_vec();
        all.extend(["--url", served.url.as_str(), "--token", token]);
        board(admin_home, &all)
    };

    // On the board's machine: a person to create work, and the invite.
    let human = json(
        &local(
            &served.admin,
            &[
                "worker", "register", "--id", "gautier", "--kind", "human", "--owner", "gautier",
                "--json",
            ],
        )
        .assert()
        .success(),
    )["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let invite = local(
        &served.admin,
        &[
            "worker",
            "invite",
            "release-notes-agent",
            "--kind",
            "agent",
            "--owner",
            "gautier",
            "--can",
            TYPE,
            "--join-url",
            &https,
        ],
    )
    .assert()
    .success();
    let (said, _) = output(&invite);
    let join_line = said
        .lines()
        .find(|l| l.trim_start().starts_with("board worker join"))
        .unwrap_or_else(|| panic!("the invite prints the join command: {said}"))
        .trim()
        .to_owned();
    let words: Vec<&str> = join_line.split_whitespace().collect();
    let after = |flag: &str| {
        let at = words.iter().position(|w| *w == flag).unwrap();
        words[at + 1].to_owned()
    };
    let code = after("--code");
    let fingerprint = after("--fingerprint");
    assert_eq!(after("--url"), https);
    assert!(code.starts_with("mgj_"));
    assert!(!said.contains("mgt_"), "an invite shows no token: {said}");

    // On the worker's machine, its own home folder.
    let laptop = tempfile::tempdir().unwrap();
    let home = laptop.path();

    // Plain http:// to another machine is refused before anything is sent.
    let refused = board(
        home,
        &[
            "inbox",
            "--url",
            "http://192.0.2.1:7700",
            "--token",
            "mgt_x",
        ],
    )
    .assert()
    .failure();
    assert!(output(&refused).1.contains("refusing plain http://"));

    // The machine does not trust the proxy's authority: the join says what
    // it is, and does not use the code.
    let untrusted = board(home, &["worker", "join", "--url", &https, "--code", &code])
        .assert()
        .failure();
    let (_, err) = output(&untrusted);
    assert!(err.contains(&fingerprint), "{err}");
    assert!(err.contains("--fingerprint"), "{err}");

    // A fingerprint that is not the board's: refused, code still unused.
    let wrong = "ab".repeat(32);
    let mismatch = board(
        home,
        &[
            "worker",
            "join",
            "--url",
            &https,
            "--code",
            &code,
            "--fingerprint",
            &wrong,
        ],
    )
    .assert()
    .failure();
    assert!(output(&mismatch).1.contains("Someone may be in the way"));

    // A --ca-cert does not skip the fingerprint: the file must match it.
    let other_ca = home.join("other-ca.pem");
    std::fs::write(&other_ca, self::pki().ca_pem).unwrap();
    let wrong_file = board(
        home,
        &[
            "worker",
            "join",
            "--url",
            &https,
            "--code",
            &code,
            "--fingerprint",
            &fingerprint,
            "--ca-cert",
            other_ca.to_str().unwrap(),
        ],
    )
    .assert()
    .failure();
    let (_, err) = output(&wrong_file);
    assert!(err.contains("not the one you were given"), "{err}");
    assert!(err.contains("The code was not used"), "{err}");

    // The right one:the authority is pinned and the token is saved, unseen.
    let joined = board(
        home,
        &[
            "worker",
            "join",
            "--url",
            &https,
            "--code",
            &code,
            "--fingerprint",
            &fingerprint.to_uppercase(),
        ],
    )
    .assert()
    .success();
    let (out, err) = output(&joined);
    assert!(out.contains("joined as release-notes-agent"), "{out}");
    assert!(!out.contains("mgt_") && !err.contains("mgt_"), "{out}{err}");
    let token_file = home.join(".magent").join("release-notes-agent.token");
    let ca_file = home.join(".magent").join("release-notes-agent.ca.pem");
    let token = std::fs::read_to_string(&token_file).unwrap();
    assert!(token.starts_with("mgt_"));
    assert_eq!(std::fs::read_to_string(&ca_file).unwrap(), pki.ca_pem);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&token_file).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    // The code worked once.
    let reused = board(
        home,
        &[
            "worker",
            "join",
            "--url",
            &https,
            "--code",
            &code,
            "--fingerprint",
            &fingerprint,
        ],
    )
    .assert()
    .failure();
    assert!(output(&reused).1.contains("join.invalid_code"));

    // Work arrives on the board's machine...
    let task = json(
        &local(
            &human,
            &[
                "task",
                "create",
                "--type",
                TYPE,
                "--input",
                "range=v1.0..v1.1",
                "--json",
            ],
        )
        .assert()
        .success(),
    )["task"]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    // ...and the worker claims and submits it over HTTPS, with the files
    // the join wrote.
    let remote = |args: &[&str]| {
        let mut cmd = board(home, args);
        cmd.env("BOARD_URL", &https)
            .env("BOARD_TOKEN_FILE", &token_file)
            .env("BOARD_CA_CERT", &ca_file);
        cmd
    };
    let claimed = json(
        &remote(&["claim", "--type", TYPE, "--json"])
            .assert()
            .success(),
    );
    assert_eq!(claimed["task"]["id"], task.as_str());
    let lease = claimed["lease"]["id"].as_str().unwrap().to_owned();
    remote(&["submit", &lease, "--result", r##"{"markdown":"# v1.1"}"##])
        .assert()
        .success();

    let history = json(
        &local(
            &human,
            &["worker", "tasks", "release-notes-agent", "--json"],
        )
        .assert()
        .success(),
    );
    assert_eq!(history["past"][0]["task"], task.as_str());
    assert_eq!(history["past"][0]["outcome"], "awaiting_approval");
    let table = local(&human, &["worker", "tasks", "release-notes-agent"])
        .assert()
        .success();
    assert!(output(&table).0.contains("awaiting_approval"));

    // Without the pinned authority, the same machine does not trust it.
    let unpinned = board(home, &["inbox", "--url", &https])
        .env("BOARD_TOKEN_FILE", &token_file)
        .assert()
        .failure();
    assert!(output(&unpinned).1.contains("could not reach the board"));
}

/// Compose sets `BOARD_INSECURE: "1"`, so the flag takes the same truthy
/// words as the TypeScript clients, and a falsey word keeps the refusal.
#[test]
fn board_insecure_takes_truthy_and_falsey_words() {
    let home = tempfile::tempdir().unwrap();
    let url = "http://board.invalid:7700";
    for word in ["1", "true", "yes", "on"] {
        let out = board(home.path(), &["inbox", "--url", url, "--token", "x"])
            .env("BOARD_INSECURE", word)
            .assert()
            .failure();
        let (_, err) = output(&out);
        assert!(!err.contains("invalid value"), "{word}: {err}");
        assert!(!err.contains("refusing plain http"), "{word}: {err}");
    }
    for word in ["0", "false", "no", "off"] {
        let out = board(home.path(), &["inbox", "--url", url, "--token", "x"])
            .env("BOARD_INSECURE", word)
            .assert()
            .failure();
        let (_, err) = output(&out);
        assert!(err.contains("refusing plain http"), "{word}: {err}");
    }
}
