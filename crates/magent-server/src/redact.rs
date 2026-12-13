//! Week 2, T6.2: secrets come out of a transcript before it leaves the
//! machine (D8). A Claude Code session's transcript is redacted by the CLI,
//! never on the board, so the board only ever receives the redacted text.
//! Week 7, day 7: a copilot claim's chat already passed through the board,
//! so the board redacts it with the same passes when the person attaches it
//! as the claim's transcript. The module lives here so both use one copy.
//!
//! Four passes, in this order:
//!
//! 1. The values of this process's environment variables whose names look
//!    secret (`ANTHROPIC_API_KEY`, `BOARD_TOKEN`, `DB_PASSWORD`...), wherever
//!    they appear, as written or JSON-escaped.
//! 2. Known token formats: Anthropic, GitHub, AWS access key ids, Slack,
//!    bearer headers, private key blocks, passwords in URLs, and the board's
//!    own `mgt_`, `mgu_` and `mgs_` (web UI session) tokens, and `mgj_` join codes.
//! 3. Assignments to secret-looking names, as in `DB_PASSWORD=...` or
//!    `"client_secret": "..."`, also inside JSON-escaped text.
//! 4. Long high-entropy strings: 32 characters or more of a token alphabet,
//!    with letters and digits, whose Shannon entropy is at least
//!    [`ENTROPY_BITS`] per character. Plain hex (git commits, hashes) is left
//!    alone: hex secrets are caught by their format or their name.
//!
//! Each secret becomes `[REDACTED:<kind>]`, which holds no quote or
//! backslash, so a JSON lines transcript stays valid JSON lines.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use regex::{Captures, Regex};

/// Bits per character from which a long token-like string counts as a
/// secret. Random base64 or alphanumerics of 32 or more characters sit
/// above it; English words, identifiers and paths below.
pub const ENTROPY_BITS: f64 = 4.2;

/// The shortest string the entropy pass looks at.
pub const ENTROPY_MIN_LEN: usize = 32;

/// Environment values shorter than this are not hunted for: they would
/// match ordinary text.
pub const ENV_MIN_LEN: usize = 8;

/// The redacted text and how many secrets of each kind came out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Redacted {
    pub text: String,
    pub counts: BTreeMap<&'static str, usize>,
}

impl Redacted {
    pub fn total(&self) -> usize {
        self.counts.values().sum()
    }

    /// "3 (2 github, 1 env)", or "0".
    pub fn summary(&self) -> String {
        if self.counts.is_empty() {
            return "0".to_owned();
        }
        let kinds: Vec<String> = self
            .counts
            .iter()
            .map(|(kind, n)| format!("{n} {kind}"))
            .collect();
        format!("{} ({})", self.total(), kinds.join(", "))
    }
}

fn marker(kind: &str) -> String {
    format!("[REDACTED:{kind}]")
}

/// Known formats: (kind, pattern). A pattern with a group named `secret`
/// replaces only that group; otherwise the whole match goes.
static FORMATS: LazyLock<Vec<(&'static str, Regex)>> = LazyLock::new(|| {
    let rules: [(&str, &str); 9] = [
        // Private keys first: their body would otherwise be cut up below.
        (
            "private_key",
            r"(?s)-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----.*?-----END [A-Z0-9 ]*PRIVATE KEY-----",
        ),
        ("anthropic", r"sk-ant-[A-Za-z0-9_\-]{16,}"),
        (
            "github",
            r"(?:gh[pousr]_[A-Za-z0-9]{30,}|github_pat_[A-Za-z0-9_]{30,})",
        ),
        ("aws", r"(?:AKIA|ASIA|ABIA|ACCA)[A-Z0-9]{16}"),
        ("slack", r"xox[abposr]-[A-Za-z0-9\-]{10,}"),
        ("board", r"mg[tusj]_[0-9a-f]{64}"),
        // The secret after "Bearer"; short words ("bearer token") stay. No
        // \b before it, nor before the patterns below: in a JSON string the
        // word may follow the letter of an escape, as in \nBearer.
        (
            "bearer",
            r"(?i)bearer\s+(?P<secret>[A-Za-z0-9._~+/\-]{16,}=*)",
        ),
        // A password in a URL: scheme://user:PASSWORD@host.
        (
            "url_password",
            r"(?i)\b[a-z][a-z0-9+.\-]*://[^\s:/@]+:(?P<secret>[^\s@/]+)@",
        ),
        // An API key sent as a header.
        (
            "auth_header",
            r"(?i)(?:x-api-key|api-key|x-auth-token)\s*:\s*(?P<secret>[A-Za-z0-9._~+/\-]{8,})",
        ),
    ];
    rules
        .into_iter()
        .map(|(kind, re)| (kind, Regex::new(re).expect("a redaction pattern compiles")))
        .collect()
});

/// The words that make a name look secret. Matched case-insensitively.
const SECRET_WORDS: &str = r"secret|token|passw(?:or)?d|api[_\-]?key|private[_\-]?key|access[_\-]?key|credential|session[_\-]?key";

/// `NAME=value` and `NAME: value`, the name in upper snake case as
/// environment variables are, quotes and JSON escapes allowed around the
/// value.
static ENV_ASSIGNMENT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r#"(?P<name>[A-Z][A-Z0-9_]*(?i:{SECRET_WORDS})[A-Z0-9_]*)(?P<sep>\\?["']?\s*[:=]\s*\\?["']?)(?P<secret>[^\s"'\\,;&}}\])]+)"#
    ))
    .expect("the assignment pattern compiles")
});

/// `"name": "value"`, any case, as JSON or JSON inside a JSON string.
static KEY_ASSIGNMENT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r#"(?P<name>\\?"[A-Za-z0-9_\-]*(?i:{SECRET_WORDS})[A-Za-z0-9_\-]*\\?")(?P<sep>\s*:\s*\\?")(?P<secret>[^"\\]+)"#
    ))
    .expect("the key pattern compiles")
});

static TOKEN_LIKE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(r"[A-Za-z0-9+/_=\-]{{{ENTROPY_MIN_LEN},}}"))
        .expect("the token pattern compiles")
});

/// Whether an environment variable's name looks like it holds a secret.
/// `PWD` and `OLDPWD` are directories, not passwords.
pub fn secret_name(name: &str) -> bool {
    static NAME: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(r"(?i)(?:{SECRET_WORDS}|auth)")).expect("the name pattern compiles")
    });
    let upper = name.to_ascii_uppercase();
    upper != "PWD" && upper != "OLDPWD" && NAME.is_match(name)
}

/// Shannon entropy of the string, in bits per character.
pub fn entropy(s: &str) -> f64 {
    let mut counts: BTreeMap<char, usize> = BTreeMap::new();
    let mut len = 0usize;
    for c in s.chars() {
        *counts.entry(c).or_default() += 1;
        len += 1;
    }
    if len == 0 {
        return 0.0;
    }
    let len = len as f64;
    counts
        .values()
        .map(|&n| {
            let p = n as f64 / len;
            -p * p.log2()
        })
        .sum()
}

/// Whether a long token-like string is likely a secret. Identifiers built
/// from short words, UUIDs and hex (`mcp__1a59c906-04da-..._create`,
/// commit ids) are not: a secret has at least one run of 16 or more
/// characters between separators that is not plain hex.
fn high_entropy(candidate: &str) -> bool {
    if candidate.len() < ENTROPY_MIN_LEN {
        return false;
    }
    let has_digit = candidate.chars().any(|c| c.is_ascii_digit());
    let has_letter = candidate.chars().any(|c| c.is_ascii_alphabetic());
    let long_run = candidate
        .split(['_', '-', '/', '+', '='])
        .any(|run| run.len() >= 16 && !run.chars().all(|c| c.is_ascii_hexdigit()));
    has_digit && has_letter && long_run && entropy(candidate) >= ENTROPY_BITS
}

/// The redaction rules and the secret values to hunt for.
/// `Redactor::default()` hunts formats, names and entropy only, with no
/// environment values.
#[derive(Debug, Clone, Default)]
pub struct Redactor {
    /// (name, value) of each secret-looking environment variable.
    env: Vec<(String, String)>,
}

impl Redactor {
    /// Also hunt for the values of these variables whose names look secret
    /// and whose values are at least [`ENV_MIN_LEN`] long.
    pub fn with_env(vars: impl IntoIterator<Item = (String, String)>) -> Redactor {
        let mut env: Vec<(String, String)> = vars
            .into_iter()
            .filter(|(name, value)| secret_name(name) && value.trim().len() >= ENV_MIN_LEN)
            .collect();
        // The longest first, so a value that contains another goes whole.
        env.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then_with(|| a.0.cmp(&b.0)));
        Redactor { env }
    }

    /// [`Redactor::with_env`] over this process's environment.
    pub fn from_process_env() -> Redactor {
        Redactor::with_env(std::env::vars())
    }

    /// The names of the environment variables whose values are hunted.
    pub fn env_names(&self) -> impl Iterator<Item = &str> {
        self.env.iter().map(|(name, _)| name.as_str())
    }

    pub fn redact(&self, text: &str) -> Redacted {
        let mut counts: BTreeMap<&'static str, usize> = BTreeMap::new();
        let mut text = text.to_owned();

        // 1. Environment values, as written and as JSON escapes them.
        for (_, value) in &self.env {
            let escaped = serde_json::to_string(value)
                .map(|s| s[1..s.len() - 1].to_owned())
                .unwrap_or_else(|_| value.clone());
            for needle in [value.as_str(), escaped.as_str()] {
                let n = text.matches(needle).count();
                if n > 0 {
                    text = text.replace(needle, &marker("env"));
                    *counts.entry("env").or_default() += n;
                }
            }
        }

        // 2. Known formats.
        for (kind, re) in FORMATS.iter() {
            let mut n = 0;
            let replaced = re.replace_all(&text, |caps: &Captures| {
                n += 1;
                match caps.name("secret") {
                    Some(secret) => {
                        let whole = caps.get(0).expect("group 0 is the match");
                        let start = secret.start() - whole.start();
                        let end = secret.end() - whole.start();
                        let s = whole.as_str();
                        format!("{}{}{}", &s[..start], marker(kind), &s[end..])
                    }
                    None => marker(kind),
                }
            });
            if n > 0 {
                text = replaced.into_owned();
                *counts.entry(kind).or_default() += n;
            }
        }

        // 3. Assignments to secret-looking names. A value already redacted,
        // too short, a number or a JSON literal stays: token counts are
        // everywhere in a transcript ("output_tokens": 120).
        for re in [&*ENV_ASSIGNMENT, &*KEY_ASSIGNMENT] {
            let mut n = 0;
            let replaced = re.replace_all(&text, |caps: &Captures| {
                let secret = &caps["secret"];
                let keep = secret.starts_with("[REDACTED")
                    || secret.len() < ENV_MIN_LEN
                    || secret.chars().all(|c| c.is_ascii_digit() || c == '.')
                    || matches!(secret, "true" | "false" | "null" | "undefined");
                if keep {
                    caps[0].to_owned()
                } else {
                    n += 1;
                    format!("{}{}{}", &caps["name"], &caps["sep"], marker("assignment"))
                }
            });
            if n > 0 {
                text = replaced.into_owned();
                *counts.entry("assignment").or_default() += n;
            }
        }

        // 4. Long high-entropy strings.
        // A match right after a backslash starts with the letter of a JSON
        // escape (the n of \n): that letter stays, or the line would break.
        let mut n = 0;
        let mut out = String::with_capacity(text.len());
        let mut last = 0;
        for m in TOKEN_LIKE.find_iter(&text) {
            let (mut start, end) = (m.start(), m.end());
            if text[..start].ends_with('\\') {
                start += 1;
            }
            if high_entropy(&text[start..end]) {
                out.push_str(&text[last..start]);
                out.push_str(&marker("entropy"));
                last = end;
                n += 1;
            }
        }
        if n > 0 {
            out.push_str(&text[last..]);
            text = out;
            *counts.entry("entropy").or_default() += n;
        }

        Redacted { text, counts }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn redact(text: &str) -> Redacted {
        Redactor::default().redact(text)
    }

    // Fake secrets are built from pieces, so no scanner mistakes this file
    // for a leak.
    const GITHUB: &str = concat!("gh", "p_0123456789abcdefghijABCDEFGHIJ012345");

    #[test]
    fn known_formats_go() {
        let cases = [
            (
                concat!("key sk-", "ant-api03-AbCdEfGhIjKlMnOpQrStUvWx_yz0123456789"),
                "anthropic",
            ),
            (GITHUB, "github"),
            (
                concat!("github_", "pat_11ABCDEFG0123456789_abcdefghijklmnopqrstuv"),
                "github",
            ),
            (concat!("id AKIA", "IOSFODNN7EXAMPLE here"), "aws"),
            (concat!("xo", "xb-1234567890-abcdefghij"), "slack"),
            (&format!("mgt_{}", "ab12".repeat(16)), "board"),
            (&format!("mgu_{}", "0f".repeat(32)), "board"),
            (&format!("mgs_{}", "9e".repeat(32)), "board"),
            (&format!("mgj_{}", "7c".repeat(32)), "board"),
            (
                "Authorization: Bearer eyJhbGciOiJIUzI1NiJ9.e30.sig",
                "bearer",
            ),
            ("https://bob:hunter2hunter2@example.com/x", "url_password"),
        ];
        for (text, kind) in cases {
            let out = redact(text);
            assert_eq!(out.counts.get(kind), Some(&1), "{text} -> {}", out.text);
            assert!(out.text.contains(&marker(kind)), "{}", out.text);
        }
    }

    #[test]
    fn a_private_key_block_goes_whole() {
        let text =
            r#"{"t":"-----BEGIN RSA PRIVATE KEY-----\nMIIEow\n-----END RSA PRIVATE KEY-----"}"#;
        let out = redact(text);
        assert_eq!(out.text, r#"{"t":"[REDACTED:private_key]"}"#);
    }

    #[test]
    fn assignments_to_secret_names_go_but_counts_stay() {
        let text = r#"DB_PASSWORD=correct-horse-battery and "client_secret": "s3cr3t-value-here", \"api_key\": \"abcdefgh12\" "output_tokens":1234 TOKEN_COUNT=12 "max_tokens": 32000"#;
        let out = redact(text);
        assert!(!out.text.contains("correct-horse-battery"), "{}", out.text);
        assert!(!out.text.contains("s3cr3t-value-here"), "{}", out.text);
        assert!(!out.text.contains("abcdefgh12"), "{}", out.text);
        assert!(out.text.contains(r#""output_tokens":1234"#), "{}", out.text);
        assert!(out.text.contains("TOKEN_COUNT=12"), "{}", out.text);
        assert!(out.text.contains(r#""max_tokens": 32000"#), "{}", out.text);
        assert_eq!(out.counts.get("assignment"), Some(&3));
    }

    #[test]
    fn environment_values_go_as_written_and_escaped() {
        let redactor = Redactor::with_env([
            ("MY_API_KEY".to_owned(), "plain\"quoted\"value".to_owned()),
            ("SHORT_TOKEN".to_owned(), "abc".to_owned()),
            ("PWD".to_owned(), "/home/gautier/work".to_owned()),
            ("HOME".to_owned(), "/home/gautier".to_owned()),
        ]);
        assert_eq!(redactor.env_names().collect::<Vec<_>>(), ["MY_API_KEY"]);
        let text =
            r#"raw plain"quoted"value and json "plain\"quoted\"value" in /home/gautier/work"#;
        let out = redactor.redact(text);
        assert_eq!(out.counts.get("env"), Some(&2), "{}", out.text);
        assert!(out.text.contains("/home/gautier/work"));
    }

    #[test]
    fn high_entropy_strings_go_but_ordinary_text_stays() {
        let secret = "q8Zt2LmX9vR4pK7wN3bY6cH1sD5fG0jA";
        let out = redact(&format!("x={secret};"));
        assert_eq!(out.counts.get("entropy"), Some(&1), "{}", out.text);
        let ordinary = [
            "00283b7c1f2e3d4c5b6a79881726354433221100",
            "01KC9ZQ7H3M2N4P5R6S7T8V9W0",
            "4f0c2b1e-9a7d-4c11-8f3e-1d2c3b4a5f60",
            "crates/magent-cli/src/redact.rs",
            "workers/release-notes-agent/src/claude-drafter.ts",
            "human_rejects_with_feedback_then_approves_through_the_binary",
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        ];
        for text in ordinary {
            let out = redact(text);
            assert_eq!(out.text, text, "{:?}", out.counts);
        }
    }

    #[test]
    fn json_escapes_stay_whole() {
        // Each secret follows a \n escape inside a JSON string.
        let secret = "q8Zt2LmX9vR4pK7wN3bY6cH1sD5fG0jA";
        let line = format!(
            r#"{{"t":"a\n{secret}\nDB_PASSWORD=correct-horse-battery\nBearer abcdefghijklmnop0123\nmcp__1a59c906-04da-521d-bda7-7f71b9f9e01c__create"}}"#
        );
        let out = redact(&line);
        let value: serde_json::Value = serde_json::from_str(&out.text).expect(&out.text);
        let text = value["t"].as_str().unwrap();
        assert!(!text.contains(secret), "{text}");
        assert!(!text.contains("correct-horse-battery"), "{text}");
        assert!(!text.contains("abcdefghijklmnop0123"), "{text}");
        let tool = "mcp__1a59c906-04da-521d-bda7-7f71b9f9e01c__create";
        assert!(text.contains(tool), "{text}");
        assert_eq!(out.total(), 3, "{:?}", out.counts);
    }

    #[test]
    fn json_lines_stay_json() {
        let line = format!(
            r#"{{"message":{{"content":"export GITHUB_TOKEN={GITHUB} and Bearer abcdefghijklmnop0123"}}}}"#
        );
        let out = redact(&line);
        let value: serde_json::Value = serde_json::from_str(&out.text).unwrap();
        assert!(
            value["message"]["content"]
                .as_str()
                .unwrap()
                .contains("[REDACTED:github]")
        );
        assert_eq!(out.total(), 2, "{:?}", out.counts);
    }

    #[test]
    fn names_that_look_secret() {
        for name in [
            "ANTHROPIC_API_KEY",
            "BOARD_TOKEN",
            "DB_PASSWORD",
            "AWS_SECRET_ACCESS_KEY",
            "GH_AUTH",
        ] {
            assert!(secret_name(name), "{name}");
        }
        for name in ["PATH", "HOME", "PWD", "OLDPWD", "BOARD_URL"] {
            assert!(!secret_name(name), "{name}");
        }
    }
}
