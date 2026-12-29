//! What the agent is told: where the api is, how often to report, and what
//! to leave alone. All of it comes from mounted files, so that an
//! environment sets it the way it sets anything else.

use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};

/// The ConfigMap the build generates from src/configmap is mounted here.
const CONFIG_DIR: &str = "/configmap";
/// The Secret the build generates from src/secret.template is mounted here.
const SECRET_DIR: &str = "/secret";
/// How long a token is: as long as a SHA-256 written in hex. One is made
/// with, for example, `openssl rand -hex 32`.
const TOKEN_LENGTH: usize = 64;
/// Where a pod finds the namespace it runs in.
const NAMESPACE_FILE: &str = "/var/run/secrets/kubernetes.io/serviceaccount/namespace";

pub struct Config {
    /// The environment, which is the namespace the agent runs in.
    pub namespace: String,
    /// Where reports go, without a path: https://dashboard.example.com
    pub api_url: String,
    /// What the agent presents to the api to say which environment it is.
    pub token: String,
    /// What the agent presents to whatever stands in front of the api, where
    /// something does and asks for a key. None where nothing does.
    pub edge_key: Option<String>,
    pub sample_period_seconds: u64,
    pub retention_days: u64,
    /// Services never to open a connection to, by name.
    pub do_not_probe: Vec<String>,
    /// Whether a restarted container's termination message goes in the report.
    pub record_termination_message_on_restart: bool,
    /// An extra certificate authority to trust for the api, as PEM.
    pub api_ca_pem: Option<Vec<u8>>,
    /// How many threads the agent does its work on.
    pub worker_threads: usize,
    /// The agent's own version, for the report.
    pub version: String,
    /// The agent's own pod, so that it can find its labels and address.
    pub pod_name: Option<String>,
    pub health_port: u16,
}

impl Config {
    /// Read everything, failing with what is missing or malformed. The
    /// folders can be moved with DASHBOARD_AGENT_CONFIG_DIR and
    /// DASHBOARD_AGENT_SECRET_DIR, and the namespace given with
    /// DASHBOARD_AGENT_NAMESPACE, for running outside a pod.
    pub fn load() -> Result<Config> {
        let config_dir = PathBuf::from(env_or("DASHBOARD_AGENT_CONFIG_DIR", CONFIG_DIR));
        let secret_dir = PathBuf::from(env_or("DASHBOARD_AGENT_SECRET_DIR", SECRET_DIR));

        let namespace = match std::env::var("DASHBOARD_AGENT_NAMESPACE") {
            Ok(value) if !value.trim().is_empty() => value.trim().to_string(),
            _ => read_trimmed(Path::new(NAMESPACE_FILE))
                .context("no namespace: not in a pod, and DASHBOARD_AGENT_NAMESPACE is not set")?,
        };

        let api_url = read_trimmed(&config_dir.join("api-url"))?
            .trim_end_matches('/')
            .to_string();
        if !(api_url.starts_with("https://") || api_url.starts_with("http://")) {
            bail!("api-url must start with https:// or http://, and is: {api_url}");
        }

        let sample_period_seconds = read_number(&config_dir.join("sample-period-seconds"))?;
        if sample_period_seconds == 0 {
            bail!("sample-period-seconds must be at least 1");
        }
        let retention_days = read_number(&config_dir.join("retention-days"))?;
        if retention_days == 0 {
            bail!("retention-days must be at least 1");
        }

        // One Service name to a line. The word "none" alone means an empty list.
        let do_not_probe = read_trimmed(&config_dir.join("do-not-probe"))?
            .split(|c: char| c == ',' || c.is_whitespace())
            .map(str::trim)
            .filter(|name| !name.is_empty() && *name != "none")
            .map(str::to_string)
            .collect();

        let record_file = config_dir.join("record-termination-message-on-restart");
        let record_termination_message_on_restart = match read_trimmed(&record_file)?.as_str() {
            "true" => true,
            "false" => false,
            other => bail!("{} must hold true or false, and holds: {other}", record_file.display()),
        };

        let worker_threads = read_number(&config_dir.join("worker-threads"))? as usize;
        if worker_threads == 0 {
            bail!("worker-threads must be at least 1");
        }

        let token = read_trimmed(&secret_dir.join("token"))?;
        if token.is_empty() {
            bail!("the token in {} is empty", secret_dir.join("token").display());
        }
        // The api keeps only a digest of the token, which protects a token
        // that is long and random and not one a person made up. So only one
        // shape of token is taken: 256 bits, in hex.
        if token.len() != TOKEN_LENGTH || !token.chars().all(|c| c.is_ascii_hexdigit()) {
            bail!(
                "the token in {} must be {TOKEN_LENGTH} hex characters, the length of a SHA-256, and is {} characters",
                secret_dir.join("token").display(),
                token.chars().count()
            );
        }

        // The edge key is for whatever stands in front of the api, where
        // something does. Empty means there is nothing to present, and so
        // does the word "none" alone, for where a secret cannot be empty.
        // So does no file at all.
        let edge_key = match std::fs::read_to_string(secret_dir.join("edge-key")) {
            Ok(text) => Some(text.trim().to_string()).filter(|key| !key.is_empty() && key != "none"),
            Err(_) => None,
        };

        // Empty, or the word "none" alone, means there is no extra authority.
        let api_ca_pem = match std::fs::read(config_dir.join("api-ca.pem")) {
            Ok(bytes) => {
                let text = String::from_utf8_lossy(&bytes);
                let text = text.trim();
                if text.is_empty() || text == "none" { None } else { Some(bytes) }
            }
            Err(_) => None,
        };

        Ok(Config {
            namespace,
            api_url,
            token,
            edge_key,
            sample_period_seconds,
            retention_days,
            do_not_probe,
            record_termination_message_on_restart,
            api_ca_pem,
            worker_threads,
            version: env_or("DASHBOARD_AGENT_VERSION", "unknown"),
            pod_name: std::env::var("HOSTNAME").ok().filter(|name| !name.is_empty()),
            health_port: 8080,
        })
    }
}

fn env_or(name: &str, default: &str) -> String {
    match std::env::var(name) {
        Ok(value) if !value.trim().is_empty() => value.trim().to_string(),
        _ => default.to_string(),
    }
}

fn read_trimmed(path: &Path) -> Result<String> {
    let text = std::fs::read_to_string(path).with_context(|| format!("could not read {}", path.display()))?;
    Ok(text.trim().to_string())
}

fn read_number(path: &Path) -> Result<u64> {
    let text = read_trimmed(path)?;
    text.parse::<u64>()
        .with_context(|| format!("{} must hold a whole number, and holds: {text}", path.display()))
}
