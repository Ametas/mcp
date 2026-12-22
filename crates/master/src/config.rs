use std::path::Path;

use anyhow::{Context, Result, bail};
use cluster_protocol::ReviewEngine;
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

    /// Public address of the master, e.g. `https://cluster.example.com`. Used
    /// for the GitHub App's callback URLs.
    pub public_url: Option<String>,
    /// Used when `submit_task` names no repository. Repositories themselves are
    /// whatever the GitHub App installation has access to.
    pub default_repo: Option<String>,
    #[serde(default)]
    pub review: ReviewConfig,
    /// Prefix of the branches agents push to: `<prefix>/task-<id>-<slug>`.
    #[serde(default = "default_branch_prefix")]
    pub branch_prefix: String,

    #[serde(default = "default_timeout_min")]
    pub default_timeout_min: u64,
    #[serde(default = "default_max_timeout_min")]
    pub max_timeout_min: u64,
    /// Token budget of a coder run in millions (input + cache + output); 0 disables.
    #[serde(default = "default_agent_token_budget_m")]
    pub agent_token_budget_m: f64,
    /// How many times a run is retried when its worker disappears.
    #[serde(default = "default_max_attempts")]
    pub max_attempts: i32,
    /// A running task whose worker has not heartbeated for this long is re-queued.
    #[serde(default = "default_lease_sec")]
    pub lease_sec: i64,
    /// A worker is shown offline after this long without a heartbeat.
    #[serde(default = "default_worker_offline_sec")]
    pub worker_offline_sec: i64,
    /// A running task with no agent event for this many minutes is marked stalled.
    #[serde(default = "default_stall_warn_min")]
    pub stall_warn_min: u64,
    /// Upper bound for a blocking `wait_tasks`, so a tool call never outlives the
    /// client's (or a proxy's) timeout.
    #[serde(default = "default_max_wait_sec")]
    pub max_wait_sec: u64,
    /// Upper bound for `wait_tasks` run as an MCP background task (clients with
    /// the Tasks extension poll it with short requests, so it can be long).
    #[serde(default = "default_max_task_wait_min")]
    pub max_task_wait_min: u64,

    /// `Host` values accepted on `/mcp`. Empty disables the check (the bearer
    /// token still applies).
    #[serde(default)]
    pub mcp_allowed_hosts: Vec<String>,

    /// Currency of key prices and spend, as shown in the admin and reports.
    #[serde(default = "default_currency")]
    pub currency: String,

    #[serde(default = "default_github_api")]
    pub github_api: String,
    #[serde(default = "default_github_web")]
    pub github_web: String,
    /// Delete the agent branch after a successful merge.
    #[serde(default = "default_true")]
    pub delete_branch_on_merge: bool,

    /// Optional path to a prompt template replacing the built-in one.
    pub prompt_template: Option<String>,

    /// Telegram login for the web admin. Without this section the admin uses
    /// HTTP basic auth with `CLUSTER_ADMIN_PASSWORD`.
    pub telegram: Option<TelegramConfig>,
}

#[derive(Debug, Clone, Deserialize, serde::Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct ReviewConfig {
    pub enabled: bool,
    pub max_rounds: i32,
    pub timeout_min: u64,
    pub model: Option<String>,
    pub memory_mb: u64,
    pub cpus: f64,
    pub engine: ReviewEngine,
    pub max_steps: i32,
    pub effort: Option<String>,
}

impl Default for ReviewConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            max_rounds: 2,
            timeout_min: 20,
            model: None,
            memory_mb: 1536,
            cpus: 1.0,
            engine: ReviewEngine::Builtin,
            max_steps: 40,
            effort: None,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TelegramConfig {
    /// The login bot's username, without `@`. Its domain must be set in
    /// @BotFather (`/setdomain`) to the admin's public domain.
    pub bot_username: String,
    /// Telegram user ids allowed into the admin.
    pub allowed_ids: Vec<i64>,
    #[serde(default = "default_session_days")]
    pub session_days: i64,
    /// Run the chat bot (live cluster anchor and task notices) in the same bot.
    #[serde(default = "default_true")]
    pub bot: bool,
}

fn default_session_days() -> i64 {
    7
}

fn default_listen() -> String {
    "0.0.0.0:8080".into()
}
fn default_branch_prefix() -> String {
    "agent".into()
}
fn default_timeout_min() -> u64 {
    30
}
fn default_agent_token_budget_m() -> f64 {
    10.0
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
fn default_stall_warn_min() -> u64 {
    10
}
fn default_max_task_wait_min() -> u64 {
    180
}
fn default_max_wait_sec() -> u64 {
    240
}
fn default_github_api() -> String {
    "https://api.github.com".into()
}
fn default_currency() -> String {
    "$".into()
}
fn default_github_web() -> String {
    "https://github.com".into()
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
        if let Some(tg) = &cfg.telegram
            && tg.allowed_ids.is_empty()
        {
            bail!("[telegram] allowed_ids is empty: nobody could log in");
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
    pub admin: AdminAuth,
}

#[derive(Clone)]
pub enum AdminAuth {
    /// HTTP basic auth (any user name, this password).
    Basic { password: String },
    /// Telegram login; sessions are signed with `session_key`.
    Telegram {
        bot_token: String,
        session_key: String,
    },
}

fn need(name: &str, min_len: usize) -> Result<String> {
    let v = std::env::var(name).with_context(|| format!("{name} is not set"))?;
    let v = v.trim().to_string();
    if v.len() < min_len {
        bail!("{name} must be at least {min_len} characters");
    }
    Ok(v)
}

impl Secrets {
    pub fn from_env(cfg: &Config) -> Result<Self> {
        let admin = if cfg.telegram.is_some() {
            AdminAuth::Telegram {
                bot_token: need("TELEGRAM_BOT_TOKEN", 20)?,
                session_key: need("CLUSTER_SESSION_SECRET", 32)?,
            }
        } else {
            AdminAuth::Basic {
                password: need("CLUSTER_ADMIN_PASSWORD", 16)?,
            }
        };
        Ok(Self {
            mcp_token: need("CLUSTER_MCP_TOKEN", 16)?,
            worker_token: need("CLUSTER_WORKER_TOKEN", 16)?,
            admin,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn review_config_old_json_loads_defaults() {
        let cfg: ReviewConfig = serde_json::from_str(
            r#"{"enabled":true,"max_rounds":2,"timeout_min":20,"model":"m","memory_mb":1536,"cpus":1.0}"#,
        )
        .unwrap();
        assert_eq!(cfg.engine, ReviewEngine::Builtin);
        assert_eq!(cfg.max_steps, 40);
        assert_eq!(cfg.effort, None);
    }

    #[test]
    fn review_config_new_fields_round_trip() {
        let cfg = ReviewConfig {
            engine: ReviewEngine::Opencode,
            max_steps: 10,
            effort: Some("high".into()),
            ..Default::default()
        };
        let back: ReviewConfig =
            serde_json::from_str(&serde_json::to_string(&cfg).unwrap()).unwrap();
        assert_eq!(back.engine, ReviewEngine::Opencode);
        assert_eq!(back.max_steps, 10);
        assert_eq!(back.effort.as_deref(), Some("high"));
    }
}
