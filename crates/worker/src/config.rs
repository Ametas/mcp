use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Unique worker name, shown in the admin.
    pub name: String,
    #[serde(default)]
    pub role: cluster_protocol::WorkerRole,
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

/// Which web search OpenCode gets (OpenCode 1.x enables it by environment flag).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WebSearch {
    #[default]
    Parallel,
    Exa,
    Off,
}

impl WebSearch {
    /// The OpenCode environment flag that turns this provider on.
    pub fn env_flag(self) -> Option<&'static str> {
        match self {
            Self::Parallel => Some("OPENCODE_ENABLE_PARALLEL=1"),
            Self::Exa => Some("OPENCODE_ENABLE_EXA=1"),
            Self::Off => None,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentConfig {
    /// Web search for the agent: `parallel` (default, no key), `exa` (free tier,
    /// rate-limited) or `off`. `webfetch` is allowed whenever search is on.
    #[serde(default)]
    pub websearch: WebSearch,
    #[serde(default = "default_isolation")]
    pub isolation: Isolation,
    /// Docker image with the agent and the project's toolchain.
    #[serde(default = "default_image")]
    pub image: String,
    /// Agent command. Placeholders: `{prompt}` (the prompt text), `{prompt_file}`
    /// (path to it, relative to the repo), `{model}`, `{task_id}`.
    #[serde(default = "default_command")]
    pub command: Vec<String>,
    #[serde(default = "default_agent_model")]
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
    /// Per-repository caches on this worker: cache name to the environment
    /// variable that points the tool at its cache directory. Defaults to
    /// cargo, go (GOCACHE, GOMODCACHE), npm and pip; `caches = {}` disables caching.
    #[serde(default = "default_caches")]
    pub caches: BTreeMap<String, String>,
    /// Per-slot persistent build directories for coder tasks: cache name to the
    /// environment variable that points the tool at its build directory.
    /// Defaults to `target` -> `CARGO_TARGET_DIR`; `slot_caches = {}` disables.
    #[serde(default = "default_slot_caches")]
    pub slot_caches: BTreeMap<String, String>,
    /// Delete a slot cache before a run when it is larger than this many GB.
    /// 0 disables the limit.
    #[serde(default = "default_slot_cache_max_gb")]
    pub slot_cache_max_gb: u64,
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
fn default_agent_model() -> String {
    "deepseek/deepseek-flash".into()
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
fn default_caches() -> BTreeMap<String, String> {
    BTreeMap::from([
        ("cargo".to_string(), "CARGO_HOME".to_string()),
        ("go".to_string(), "GOCACHE".to_string()),
        ("gomod".to_string(), "GOMODCACHE".to_string()),
        ("npm".to_string(), "npm_config_cache".to_string()),
        ("pip".to_string(), "PIP_CACHE_DIR".to_string()),
    ])
}
fn default_slot_caches() -> BTreeMap<String, String> {
    BTreeMap::from([("target".to_string(), "CARGO_TARGET_DIR".to_string())])
}
fn default_slot_cache_max_gb() -> u64 {
    15
}
fn default_verify_timeout_min() -> u64 {
    15
}

/// A tool cache kept by this worker for one repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cache {
    /// Cache name: on the host the directory is
    /// `<workspace_dir>/.cache/<repo>/<name>`.
    pub name: String,
    /// Environment variable the tool reads its cache directory from.
    pub env: String,
    /// Host directory of the cache.
    pub host: PathBuf,
    /// Where the cache is mounted inside the container.
    pub container: String,
}

/// Directory name a repository's caches live under: `owner/name` → `owner__name`.
/// `None` when it could escape `<workspace_dir>/.cache`.
fn repo_cache_dir(repo: &str) -> Option<String> {
    let dir = repo.replace('/', "__");
    let ok = !dir.is_empty()
        && !dir.starts_with('.')
        && dir
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    ok.then_some(dir)
}

impl AgentConfig {
    /// Caches for one repository's tasks, in name order. Caches are scoped
    /// per repository, so one repository's agent can never poison another's.
    pub fn caches(&self, workspace_dir: &Path, repo: &str) -> Vec<Cache> {
        let Some(dir) = repo_cache_dir(repo) else {
            tracing::warn!(
                repo,
                "repository name has unexpected characters: no dependency caches for this run"
            );
            return Vec::new();
        };
        self.caches
            .iter()
            .map(|(name, env)| Cache {
                name: name.clone(),
                env: env.clone(),
                host: workspace_dir.join(".cache").join(&dir).join(name),
                container: format!("/cache/{name}"),
            })
            .collect()
    }

    /// Docker arguments that mount the caches and point the tools at them.
    pub fn cache_docker_args(&self, workspace_dir: &Path, repo: &str) -> Vec<String> {
        cache_docker_args(&self.caches(workspace_dir, repo))
    }

    /// Per-slot build caches for one repository's coder task, in name order.
    pub fn slot_caches(&self, workspace_dir: &Path, repo: &str, slot: u32) -> Vec<Cache> {
        let Some(dir) = repo_cache_dir(repo) else {
            tracing::warn!(
                repo,
                "repository name has unexpected characters: no slot caches for this run"
            );
            return Vec::new();
        };
        self.slot_caches
            .iter()
            .map(|(name, env)| Cache {
                name: name.clone(),
                env: env.clone(),
                host: workspace_dir
                    .join(".cache")
                    .join(&dir)
                    .join(format!("slot-{slot}"))
                    .join(name),
                container: format!("/cache/slot/{name}"),
            })
            .collect()
    }

    /// Docker arguments that mount the slot build caches and point the tools
    /// at them.
    pub fn slot_cache_docker_args(
        &self,
        workspace_dir: &Path,
        repo: &str,
        slot: u32,
    ) -> Vec<String> {
        cache_docker_args(&self.slot_caches(workspace_dir, repo, slot))
    }

    fn validate_caches(&self) -> Result<()> {
        validate_cache_map("agent.caches", &self.caches)?;
        validate_cache_map("agent.slot_caches", &self.slot_caches)?;
        Ok(())
    }
}

fn cache_docker_args(caches: &[Cache]) -> Vec<String> {
    caches
        .iter()
        .flat_map(|c| {
            [
                "-v".to_string(),
                format!("{}:{}", c.host.display(), c.container),
                "-e".to_string(),
                format!("{}={}", c.env, c.container),
            ]
        })
        .collect()
}

fn validate_cache_map(field: &str, caches: &BTreeMap<String, String>) -> Result<()> {
    for (name, var) in caches {
        let name_ok = !name.is_empty()
            && name.len() <= 64
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        if !name_ok {
            bail!("{field}: bad cache name {name:?} (letters, digits, '-', '_' only)");
        }
        let mut chars = var.chars();
        let var_ok = chars
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
            && chars.all(|c| c.is_ascii_alphanumeric() || c == '_');
        if !var_ok {
            bail!("{field}: bad environment variable name {var:?} for {name:?}");
        }
    }
    Ok(())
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
        cfg.agent.validate_caches()?;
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

#[cfg(test)]
mod tests {
    use super::*;

    fn agent(extra: &str) -> AgentConfig {
        toml::from_str(&format!("default_model = \"m\"\n{extra}")).unwrap()
    }

    #[test]
    fn default_caches() {
        let ag = agent("");
        let names: Vec<&str> = ag.caches.keys().map(|k| k.as_str()).collect();
        assert_eq!(names, ["cargo", "go", "gomod", "npm", "pip"]);
    }

    #[test]
    fn cache_docker_args() {
        let ag = agent("[caches]\ncargo = \"CARGO_HOME\"\nnpm = \"npm_config_cache\"\n");
        let args = ag.cache_docker_args(Path::new("/work"), "owner/name");
        let expected = [
            "-v",
            "/work/.cache/owner__name/cargo:/cache/cargo",
            "-e",
            "CARGO_HOME=/cache/cargo",
            "-v",
            "/work/.cache/owner__name/npm:/cache/npm",
            "-e",
            "npm_config_cache=/cache/npm",
        ];
        assert_eq!(args, expected);
    }

    #[test]
    fn caches_are_per_repository() {
        let ag = agent("[caches]\ncargo = \"CARGO_HOME\"\n");
        let a = ag.caches(Path::new("/work"), "alice/one");
        let b = ag.caches(Path::new("/work"), "alice/two");
        assert_ne!(a[0].host, b[0].host);
        assert_eq!(a[0].host, Path::new("/work/.cache/alice__one/cargo"));
        assert_eq!(b[0].host, Path::new("/work/.cache/alice__two/cargo"));
        assert_eq!(a[0].container, "/cache/cargo");
    }

    #[test]
    fn bad_repository_gets_no_caches() {
        let ag = agent("[caches]\ncargo = \"CARGO_HOME\"\n");
        for repo in [".hidden/repo", "owner/na me", "owner/naïve", ""] {
            assert!(ag.caches(Path::new("/work"), repo).is_empty(), "{repo:?}");
            assert!(ag.cache_docker_args(Path::new("/work"), repo).is_empty());
        }
    }

    #[test]
    fn no_caches() {
        let ag = agent("caches = {}\n");
        assert!(ag.caches(Path::new("/work"), "owner/name").is_empty());
        assert!(
            ag.cache_docker_args(Path::new("/work"), "owner/name")
                .is_empty()
        );
    }

    #[test]
    fn cache_validation() {
        assert!(agent("").validate_caches().is_ok());
        assert!(
            agent("[caches]\ncargo = \"CARGO_HOME\"\n")
                .validate_caches()
                .is_ok()
        );
        assert!(
            agent("[caches]\n\"../x\" = \"CARGO_HOME\"\n")
                .validate_caches()
                .is_err()
        );
        assert!(
            agent("[caches]\ncargo = \"1BAD\"\n")
                .validate_caches()
                .is_err()
        );
        assert!(
            agent("[slot_caches]\n\"../x\" = \"CARGO_TARGET_DIR\"\n")
                .validate_caches()
                .is_err()
        );
    }

    #[test]
    fn default_slot_caches() {
        let ag = agent("");
        assert_eq!(
            ag.slot_caches.get("target").map(String::as_str),
            Some("CARGO_TARGET_DIR")
        );
        assert_eq!(ag.slot_cache_max_gb, 15);
    }

    #[test]
    fn slot_cache_docker_args() {
        let ag = agent("[slot_caches]\ntarget = \"CARGO_TARGET_DIR\"\n");
        let args = ag.slot_cache_docker_args(Path::new("/work"), "owner/name", 3);
        let expected = [
            "-v",
            "/work/.cache/owner__name/slot-3/target:/cache/slot/target",
            "-e",
            "CARGO_TARGET_DIR=/cache/slot/target",
        ];
        assert_eq!(args, expected);
    }

    #[test]
    fn slot_caches_are_per_repository_and_slot() {
        let ag = agent("[slot_caches]\ntarget = \"CARGO_TARGET_DIR\"\n");
        let a = ag.slot_caches(Path::new("/work"), "alice/one", 0);
        let b = ag.slot_caches(Path::new("/work"), "alice/one", 1);
        let c = ag.slot_caches(Path::new("/work"), "alice/two", 0);
        assert_eq!(
            a[0].host,
            Path::new("/work/.cache/alice__one/slot-0/target")
        );
        assert_ne!(a[0].host, b[0].host);
        assert_ne!(a[0].host, c[0].host);
        assert_eq!(a[0].container, "/cache/slot/target");
    }

    #[test]
    fn bad_repository_gets_no_slot_caches() {
        let ag = agent("[slot_caches]\ntarget = \"CARGO_TARGET_DIR\"\n");
        for repo in [".hidden/repo", "owner/na me", "owner/naïve", ""] {
            assert!(ag.slot_caches(Path::new("/work"), repo, 0).is_empty());
            assert!(
                ag.slot_cache_docker_args(Path::new("/work"), repo, 0)
                    .is_empty()
            );
        }
    }

    #[test]
    fn no_slot_caches() {
        let ag = agent("slot_caches = {}\n");
        assert!(
            ag.slot_caches(Path::new("/work"), "owner/name", 0)
                .is_empty()
        );
    }
}
