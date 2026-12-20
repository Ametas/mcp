use std::path::Path;

use anyhow::{Context, Result, bail};
use serde::Deserialize;

/// `master.toml`. Secrets never live here: they come from the environment
/// (see [`Secrets`]).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default = "default_listen")]
    pub listen: String,
    /// Falls back to the `DATABASE_URL` environment variable.
    pub database_url: Option<String>,

    /// Repositories agents may work on, as `owner/name`. Anything else is refused.
    pub repos: Vec<String>,
    /// Used when `submit_task` names no repository.
    pub default_repo: Option<String>,
    #[serde(default = "default_base_branch")]
    pub default_base_branch: String,
    /// Prefix of the branches agents push to: `<prefix>/task-<id>-<slug>`.
    #[serde(default = "default_branch_prefix")]
    pub branch_prefix: String,

    #[serde(default = "default_timeout_min")]
    pub default_timeout_min: u64,
    #[serde(default = "default_max_timeout_min")]
    pub max_timeout_min: u64,
    /// How many times a run is retried when its worker disappears.
    #[serde(default = "default_max_attempts")]
    pub max_attempts: i32,
    /// A running task whose worker has not heartbeated for this long is re-queued.
    #[serde(default = "default_lease_sec")]
    pub lease_sec: i64,
    /// A worker is shown offline after this long without a heartbeat.
    #[serde(default = "default_worker_offline_sec")]
    pub worker_offline_sec: i64,
    /// Upper bound for `wait_tasks`, so a tool call never outlives the client's timeout.
    #[serde(default = "default_max_wait_sec")]
    pub max_wait_sec: u64,

    /// `Host` values accepted on `/mcp`. Empty disables the check (the bearer
    /// token still applies).
    #[serde(default)]
    pub mcp_allowed_hosts: Vec<String>,

    #[serde(default = "default_github_api")]
    pub github_api: String,
    /// Delete the agent branch after a successful merge.
    #[serde(default = "default_true")]
    pub delete_branch_on_merge: bool,

    /// Optional path to a prompt template replacing the built-in one.
    pub prompt_template: Option<String>,
}

fn default_listen() -> String {
    "0.0.0.0:8080".into()
}
fn default_base_branch() -> String {
    "main".into()
}
fn default_branch_prefix() -> String {
    "agent".into()
}
fn default_timeout_min() -> u64 {
    30
}
fn default_max_timeout_min() -> u64 {
    120
}
fn default_max_attempts() -> i32 {
    2
}
fn default_lease_sec() -> i64 {
    90
}
fn default_worker_offline_sec() -> i64 {
    45
}
fn default_max_wait_sec() -> u64 {
    240
}
fn default_github_api() -> String {
    "https://api.github.com".into()
}
fn default_true() -> bool {
    true
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let raw =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        let cfg: Config =
            toml::from_str(&raw).with_context(|| format!("parsing {}", path.display()))?;
        if cfg.repos.is_empty() {
            bail!("`repos` must list at least one owner/name repository");
        }
        if let Some(d) = &cfg.default_repo
            && !cfg.repos.contains(d)
        {
            bail!("default_repo {d} is not in `repos`");
        }
        Ok(cfg)
    }

    pub fn database_url(&self) -> Result<String> {
        match &self.database_url {
            Some(u) => Ok(u.clone()),
            None => std::env::var("DATABASE_URL")
                .context("database_url is not set in config or DATABASE_URL"),
        }
    }
}

/// Credentials, read from the environment only.
#[derive(Clone)]
pub struct Secrets {
    /// Bearer token Claude Code sends to `/mcp`.
    pub mcp_token: String,
    /// Bearer token workers send to `/api/worker/*`.
    pub worker_token: String,
    /// Password for the web admin (HTTP basic auth, any user name).
    pub admin_password: String,
    /// Token used to open, comment on and merge PRs. Workers never see it.
    pub github_token: String,
}

impl Secrets {
    pub fn from_env() -> Result<Self> {
        fn need(name: &str) -> Result<String> {
            let v = std::env::var(name).with_context(|| format!("{name} is not set"))?;
            if v.trim().len() < 16 && name != "GITHUB_TOKEN" {
                bail!("{name} must be at least 16 characters");
            }
            Ok(v.trim().to_string())
        }
        Ok(Self {
            mcp_token: need("CLUSTER_MCP_TOKEN")?,
            worker_token: need("CLUSTER_WORKER_TOKEN")?,
            admin_password: need("CLUSTER_ADMIN_PASSWORD")?,
            github_token: need("GITHUB_TOKEN")?,
        })
    }
}
