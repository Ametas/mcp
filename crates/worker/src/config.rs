use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Unique worker name, shown in the admin.
    pub name: String,
    /// e.g. `http://ai-master:8080` (over Tailscale).
    pub master_url: String,
    /// Upper bound on agents running at once on this server. The real limit is
    /// memory: the master only assigns tasks that fit (see `reserve_mb`).
    #[serde(default = "default_slots")]
    pub slots: u32,
    /// Memory kept for the system and Docker. The rest of the server's RAM is
    /// what the master may give to agents (each task takes its sandbox's memory).
    #[serde(default = "default_reserve_mb")]
    pub reserve_mb: u64,
    /// Each run gets a fresh directory under here.
    pub workspace_dir: PathBuf,
    /// Keep the workspace after a run (for debugging). Default: delete.
    #[serde(default)]
    pub keep_workspaces: bool,
    #[serde(default = "default_heartbeat_sec")]
    pub heartbeat_sec: u64,
    /// Diffs larger than this are truncated in the report.
    #[serde(default = "default_max_diff_kb")]
    pub max_diff_kb: usize,

    #[serde(default)]
    pub git: GitConfig,
    pub agent: AgentConfig,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitConfig {
    /// Clone URL template; `{repo}` is `owner/name`.
    #[serde(default = "default_git_url")]
    pub url: String,
    /// Host the push token is sent to. Never sent anywhere else.
    #[serde(default = "default_git_host")]
    pub auth_host: String,
    /// Ask the master for a short-lived GitHub App token before clone and push.
    /// Off only for local test repositories that need no auth.
    #[serde(default = "default_true")]
    pub token_from_master: bool,
    #[serde(default = "default_author_name")]
    pub author_name: String,
    #[serde(default = "default_author_email")]
    pub author_email: String,
}

impl Default for GitConfig {
    fn default() -> Self {
        Self {
            url: default_git_url(),
            auth_host: default_git_host(),
            token_from_master: true,
            author_name: default_author_name(),
            author_email: default_author_email(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Isolation {
    /// Run the agent in a fresh Docker container (normal mode).
    Docker,
    /// Run the agent directly on the host. No isolation at all: development only.
    None,
}

/// What the agent prints on stdout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum OutputFormat {
    /// Plain text, kept as is in the log.
    Text,
    /// `opencode run --format json` events: gives cost and tokens.
    OpencodeJson,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentConfig {
    #[serde(default = "default_isolation")]
    pub isolation: Isolation,
    /// Docker image with the agent and the project's toolchain.
    #[serde(default = "default_image")]
    pub image: String,
    /// Agent command. Placeholders: `{prompt}` (the prompt text), `{prompt_file}`
    /// (path to it, relative to the repo), `{model}`, `{task_id}`.
    #[serde(default = "default_command")]
    pub command: Vec<String>,
    pub default_model: String,
    /// How to read the agent's stdout; must match `command`.
    #[serde(default = "default_output")]
    pub output: OutputFormat,
    /// Names of environment variables passed from the worker into the agent
    /// (API keys for the model provider). Values never appear on a command line.
    #[serde(default)]
    pub env: Vec<String>,
    /// Hard CPU cap per agent container (cores).
    #[serde(default = "default_cpus")]
    pub cpus: f64,
    /// CPU weight under contention (Docker default for other containers: 1024).
    /// Lower = the server's own processes win when CPU is scarce; when it is
    /// idle the agent still gets up to `cpus`.
    #[serde(default = "default_cpu_shares")]
    pub cpu_shares: u32,
    /// Hard memory cap per agent container. Keep `slots * memory_mb` well below
    /// the server's RAM.
    #[serde(default = "default_memory_mb")]
    pub memory_mb: u64,
    /// OOM priority of agent processes (-1000..1000). Positive: if the server
    /// runs out of memory, the kernel kills agents before the server's own processes.
    #[serde(default = "default_oom_score_adj")]
    pub oom_score_adj: i32,
    /// Docker network for agent containers.
    #[serde(default = "default_network")]
    pub network: String,
    /// Time limit for `verify_cmd`.
    #[serde(default = "default_verify_timeout_min")]
    pub verify_timeout_min: u64,
    /// Docker CLI to call.
    #[serde(default = "default_docker")]
    pub docker: String,
    /// Time limit for building one sandbox image.
    #[serde(default = "default_build_timeout_min")]
    pub build_timeout_min: u64,
    /// Build sandbox images as soon as the master announces them, not only
    /// when the first task needs one.
    #[serde(default = "default_true")]
    pub prebuild: bool,
}

fn default_slots() -> u32 {
    2
}
fn default_reserve_mb() -> u64 {
    2048
}
fn default_heartbeat_sec() -> u64 {
    10
}
fn default_max_diff_kb() -> usize {
    1024
}
fn default_git_url() -> String {
    "https://github.com/{repo}.git".into()
}
fn default_git_host() -> String {
    "github.com".into()
}
fn default_true() -> bool {
    true
}
fn default_author_name() -> String {
    "ai-cluster agent".into()
}
fn default_author_email() -> String {
    "ai-cluster@localhost".into()
}
fn default_isolation() -> Isolation {
    Isolation::Docker
}
fn default_image() -> String {
    "ai-cluster-agent:latest".into()
}
fn default_command() -> Vec<String> {
    [
        "opencode",
        "run",
        "--format",
        "json",
        "--auto",
        "--title",
        "task-{task_id}",
        "--model",
        "{model}",
        "{prompt}",
    ]
    .map(String::from)
    .to_vec()
}
fn default_output() -> OutputFormat {
    OutputFormat::OpencodeJson
}
fn default_cpus() -> f64 {
    1.5
}
fn default_cpu_shares() -> u32 {
    256
}
fn default_oom_score_adj() -> i32 {
    500
}
fn default_memory_mb() -> u64 {
    2048
}
fn default_network() -> String {
    "bridge".into()
}
fn default_docker() -> String {
    "docker".into()
}
fn default_build_timeout_min() -> u64 {
    30
}
fn default_verify_timeout_min() -> u64 {
    15
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let raw =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        let cfg: Config =
            toml::from_str(&raw).with_context(|| format!("parsing {}", path.display()))?;
        if cfg.slots == 0 {
            bail!("slots must be at least 1");
        }
        if !(2..=262_144).contains(&cfg.agent.cpu_shares) {
            bail!("agent.cpu_shares must be between 2 and 262144");
        }
        if !(-1000..=1000).contains(&cfg.agent.oom_score_adj) {
            bail!("agent.oom_score_adj must be between -1000 and 1000");
        }
        if cfg.agent.command.is_empty() {
            bail!("agent.command is empty");
        }
        if cfg.agent.isolation == Isolation::None {
            tracing::warn!(
                "agent.isolation = \"none\": agents run directly on this host, development only"
            );
        }
        Ok(cfg)
    }
}

#[derive(Clone)]
pub struct Secrets {
    pub worker_token: String,
}

impl Secrets {
    pub fn from_env() -> Result<Self> {
        Ok(Self {
            worker_token: std::env::var("CLUSTER_WORKER_TOKEN")
                .context("CLUSTER_WORKER_TOKEN is not set")?,
        })
    }
}
