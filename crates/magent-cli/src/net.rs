//! Week 6, design decision 17: how the CLI reaches a board on another
//! machine.
//!
//! - A board URL must be `https://`, or `http://` on loopback. Plain HTTP
//!   to anywhere else carries the token in the clear, so it is refused
//!   unless `--insecure` (or `BOARD_INSECURE`) says the network is trusted,
//!   as a Compose network on one machine is.
//! - TLS is verified against the operating system's roots, plus the
//!   certificate authority in `--ca-cert` (or `BOARD_CA_CERT`) when the
//!   board's TLS proxy has its own, as Caddy does on a LAN. `board worker
//!   join` pins that authority on first use.

use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, anyhow, bail};
use reqwest::Url;

/// Install the TLS crypto provider (ring) for the whole process. Called
/// once, before any client is built; a second call changes nothing.
pub fn install_crypto() {
    // rustls marks ring deprecated because it lacks post-quantum key
    // exchange. It is kept for now because it builds with a plain C
    // compiler on every CI runner, where aws-lc needs more; classical
    // X25519 is fine for a team's board. Revisit with aws-lc or a
    // pure-Rust provider.
    #[allow(deprecated)]
    let provider = rustls::crypto::ring::default_provider();
    let _ = provider.install_default();
}

/// Whether a URL's host is this machine: `localhost`, a `*.localhost`
/// name, or a loopback address.
pub fn is_loopback(url: &Url) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    let host = host.trim_start_matches('[').trim_end_matches(']');
    match host.parse::<IpAddr>() {
        Ok(ip) => ip.is_loopback(),
        Err(_) => {
            let name = host.trim_end_matches('.').to_ascii_lowercase();
            name == "localhost" || name.ends_with(".localhost")
        }
    }
}

/// Parse a board URL and refuse one that would send a token in the clear
/// beyond this machine, unless `insecure`.
pub fn check_url(raw: &str, insecure: bool) -> anyhow::Result<Url> {
    let url = Url::parse(raw.trim()).with_context(|| format!("{raw:?} is not a board URL"))?;
    match url.scheme() {
        "https" => Ok(url),
        "http" if insecure || is_loopback(&url) => Ok(url),
        "http" => bail!(
            "refusing plain http:// to {raw}: it is not this machine, and tokens would cross the \
             network in the clear. Use the board's https:// address (docs/remote-workers.md), \
             or pass --insecure (BOARD_INSECURE=1) if this network is private to you"
        ),
        other => bail!("{raw:?}: a board URL is http:// or https://, not {other}://"),
    }
}

/// The certificate authority `BOARD_CA_CERT` names, if any.
pub fn ca_from_env() -> Option<PathBuf> {
    std::env::var_os("BOARD_CA_CERT")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// Read a PEM certificate authority file.
pub fn read_ca(path: &Path) -> anyhow::Result<reqwest::Certificate> {
    let pem = std::fs::read(path).with_context(|| {
        format!(
            "could not read the certificate authority {}",
            path.display()
        )
    })?;
    reqwest::Certificate::from_pem(&pem)
        .with_context(|| format!("{}: not a PEM certificate", path.display()))
}

/// An HTTP client for a board at `url`: verifying TLS against the system's
/// roots, and also against `ca` when one is given.
///
/// For a plain `http://` board no root is loaded at all, so a machine with
/// no system certificates (the board's own slim image, where `board
/// health` runs) still works; a redirect to `https://` then fails rather
/// than going anywhere unverified. A machine with no system certificates
/// and a `ca` trusts that authority alone.
pub fn client(url: &str, ca: Option<&Path>) -> anyhow::Result<reqwest::Client> {
    let ca = ca.map(read_ca).transpose()?;
    let plain = url.trim_start().to_ascii_lowercase().starts_with("http://");
    let built = if plain {
        reqwest::Client::builder().tls_certs_only(ca).build()
    } else {
        match reqwest::Client::builder()
            .tls_certs_merge(ca.clone())
            .build()
        {
            Err(_) if ca.is_some() => reqwest::Client::builder().tls_certs_only(ca).build(),
            built => built,
        }
    };
    built.context("could not set up the HTTP client (no system certificates? pass --ca-cert)")
}

/// An HTTP client that trusts only the certificate authority in `pem`: a
/// board pinned by its fingerprint.
pub fn pinned_client(pem: &[u8]) -> anyhow::Result<reqwest::Client> {
    let ca = reqwest::Certificate::from_pem(pem).context("the pinned certificate is not PEM")?;
    reqwest::Client::builder()
        .tls_certs_only([ca])
        .build()
        .context("could not set up the HTTP client")
}

/// Fetch the board's certificate authority from `GET /tls/root.pem`
/// without verifying the connection. Nothing secret is sent, and the
/// answer is trusted only once its fingerprint matches one the person
/// checked.
pub async fn fetch_root(base: &Url) -> anyhow::Result<Vec<u8>> {
    let http = reqwest::Client::builder()
        .tls_danger_accept_invalid_certs(true)
        .timeout(Duration::from_secs(10))
        .build()
        .context("could not set up the HTTP client")?;
    let url = base
        .join("tls/root.pem")
        .context("could not build the certificate URL")?;
    let response = http
        .get(url)
        .send()
        .await
        .with_context(|| format!("could not reach the board at {base}"))?;
    let status = response.status();
    if !status.is_success() {
        return Err(anyhow!(
            "the board at {base} serves no certificate authority ({status}); is its TLS proxy \
             using a public certificate, or is BOARD_TLS_ROOT unset?"
        ));
    }
    Ok(response.bytes().await?.to_vec())
}

/// A fingerprint as `board worker invite` prints it: SHA-256, lowercase
/// hex. Colons and case in what a person typed are ignored.
pub fn normalise_fingerprint(raw: &str) -> String {
    raw.chars()
        .filter(char::is_ascii_hexdigit)
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_http_is_refused_beyond_loopback() {
        for ok in [
            "http://127.0.0.1:7700",
            "http://127.9.9.9",
            "http://localhost:7700/",
            "http://LOCALHOST",
            "http://board.localhost",
            "http://[::1]:7700",
            "https://board.example.com",
            "https://192.168.1.20",
        ] {
            assert!(check_url(ok, false).is_ok(), "{ok}");
        }
        for refused in [
            "http://192.168.1.20:7700",
            "http://board:7700",
            "http://board.example.com",
            "http://localhost.example.com",
            "http://[::2]",
            "http://0.0.0.0:7700",
        ] {
            let err = check_url(refused, false).unwrap_err().to_string();
            assert!(err.contains("refusing plain http://"), "{refused}: {err}");
            assert!(
                check_url(refused, true).is_ok(),
                "{refused} with --insecure"
            );
        }
        assert!(check_url("ftp://board", true).is_err());
        assert!(check_url("not a url", true).is_err());
    }

    #[test]
    fn fingerprints_compare_without_colons_or_case() {
        assert_eq!(normalise_fingerprint("AB:cd:01"), "abcd01");
        assert_eq!(normalise_fingerprint(" abcd01 "), "abcd01");
    }
}
