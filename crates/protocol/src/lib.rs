//! Wire types shared by `cluster-master` and `cluster-worker`.
//!
//! Workers only ever talk to the master over HTTP (they dial out, the master
//! never connects to them), so everything that crosses that link lives here.

use serde::{Deserialize, Serialize};

/// Lifecycle of a task. Kept deliberately small: *why* something failed lives
/// in `failure_reason`, not in extra states.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    /// Waiting for a free worker slot.
    Queued,
    /// A worker is running the agent.
    Running,
    /// A separate worker is reviewing the pushed commit.
    PreReview,
    /// The agent finished and a PR is open; waiting for the orchestrator.
    Review,
    /// The orchestrator merged the PR.
    Merged,
    /// The run failed (see `failure_reason`); can be re-queued with feedback.
    Failed,
    /// The agent stopped and asked a question; waiting for an answer.
    NeedsInput,
    /// Cancelled by the orchestrator.
    Cancelled,
    /// Closed without a merge: integrated by hand, superseded or rejected.
    Resolved,
}

impl TaskStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            TaskStatus::Queued => "queued",
            TaskStatus::Running => "running",
            TaskStatus::PreReview => "pre_review",
            TaskStatus::Review => "review",
            TaskStatus::Merged => "merged",
            TaskStatus::Failed => "failed",
            TaskStatus::NeedsInput => "needs_input",
            TaskStatus::Cancelled => "cancelled",
            TaskStatus::Resolved => "resolved",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "queued" => TaskStatus::Queued,
            "running" => TaskStatus::Running,
            "pre_review" => TaskStatus::PreReview,
            "review" => TaskStatus::Review,
            "merged" => TaskStatus::Merged,
            "failed" => TaskStatus::Failed,
            "needs_input" => TaskStatus::NeedsInput,
            "cancelled" => TaskStatus::Cancelled,
            "resolved" => TaskStatus::Resolved,
            _ => return None,
        })
    }

    /// Still in flight: the orchestrator has nothing to look at yet.
    pub fn is_active(self) -> bool {
        matches!(
            self,
            TaskStatus::Queued | TaskStatus::Running | TaskStatus::PreReview
        )
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkerRole {
    #[default]
    Coder,
    Reviewer,
}

impl WorkerRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Coder => "coder",
            Self::Reviewer => "reviewer",
        }
    }
}

/// Sent by a worker every few seconds.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Heartbeat {
    pub worker: String,
    #[serde(default)]
    pub role: WorkerRole,
    /// Random id of this worker process: two processes with the same `worker`
    /// name are told apart by it. Empty for old workers.
    #[serde(default)]
    pub instance: String,
    pub version: String,
    pub slots_total: u32,
    /// Runs this worker is executing, as `(id, attempt)`. IDs are from the
    /// task queue for coders and the review queue for reviewers.
    pub running: Vec<RunningTask>,
    /// State of this worker's sandbox images.
    #[serde(default)]
    pub builds: Vec<BuildStatus>,
    /// Memory this worker can give to agents: its RAM minus the reserve for
    /// the system. The master only assigns tasks whose memory fits.
    #[serde(default)]
    pub memory_capacity_mb: Option<u64>,
    /// Memory per agent for tasks without a sandbox (`agent.memory_mb`).
    #[serde(default)]
    pub default_memory_mb: Option<u64>,
}

/// Limits for one agent container, decided by the master (from the sandbox and
/// per-task overrides). Each limit is optional and falls back to the worker's
/// agent config when absent.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Resources {
    #[serde(default)]
    pub memory_mb: Option<u64>,
    #[serde(default)]
    pub cpus: Option<f64>,
}

/// How a sandbox's image is obtained on a worker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxSpec {
    pub name: String,
    /// A ready-made image to use as is. `None`: the worker builds one from its
    /// base agent image plus `setup_script`.
    pub image: Option<String>,
    /// Bash run as root while building the image (install toolchains etc.).
    #[serde(default)]
    pub setup_script: String,
    /// Bumped by the master to force a rebuild even when the script is unchanged.
    #[serde(default)]
    pub rebuild: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BuildState {
    Ready,
    Building,
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BuildStatus {
    pub sandbox: String,
    /// Identifies the spec the image was built from (changes with the script).
    pub hash: String,
    pub state: BuildState,
    /// Last lines of the build output when it failed.
    pub error: Option<String>,
    /// Tools found in the image, one `name: version` per line.
    pub tools: Option<String>,
    /// Unix seconds when the build started, while it is building.
    #[serde(default)]
    pub started_at_unix: Option<u64>,
    /// How long the build took, once it is ready or failed.
    #[serde(default)]
    pub duration_sec: Option<u64>,
    /// Last line of the build output while it is building.
    #[serde(default)]
    pub last_line: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunningTask {
    pub task_id: i64,
    pub attempt: i32,
    /// Live progress of the run; `None` for old workers that do not report it.
    #[serde(default)]
    pub activity: Option<Activity>,
}

/// Live progress of one running task, sent with every heartbeat.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Activity {
    /// `building image`, `cloning`, `agent`, `verify` or `pushing`.
    pub phase: String,
    /// Last rendered log line (tool call, message or reasoning).
    pub last_line: Option<String>,
    /// Unix time (seconds) of the last agent event.
    pub last_event_unix: Option<i64>,
    /// `step_finish` events so far.
    pub steps: u32,
    /// Tokens so far, summed as in [`Usage`]. Kept for old masters/workers.
    pub tokens: u64,
    /// Running sum of all `step_finish` events, including cost and token split.
    #[serde(default)]
    pub usage: Option<Usage>,
    /// Token split of the latest step; its input plus cache tokens are the context size.
    #[serde(default)]
    pub last_step: Option<StepUsage>,
    /// Last ~30 rendered lines, each cut to 300 chars.
    #[serde(default)]
    pub tail: Vec<String>,
    /// Memory the task's agent container is using right now, in MB (sampled
    /// by the worker). `None`: not sampled (isolation "none", no container yet,
    /// or an old worker).
    #[serde(default)]
    pub memory_used_mb: Option<u64>,
    /// Peak memory the task's agent container used during this run, in MB.
    #[serde(default)]
    pub memory_peak_mb: Option<u64>,
}

/// Token usage of one `step_finish` event.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepUsage {
    /// Вход: input tokens not read from cache.
    pub input_tokens: u64,
    /// Из кэша: cached input tokens read by the provider.
    pub cache_read_tokens: u64,
    /// Запись в кэш: input tokens written to the provider's cache.
    pub cache_write_tokens: u64,
    /// Output tokens, excluding reasoning.
    pub output_tokens: u64,
    /// Reasoning tokens; выход is `output_tokens + reasoning_tokens`.
    pub reasoning_tokens: u64,
}

impl StepUsage {
    /// Context size of this step: вход + из кэша + запись в кэш.
    pub fn context_tokens(&self) -> u64 {
        self.input_tokens + self.cache_read_tokens + self.cache_write_tokens
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HeartbeatResponse {
    /// Runs the worker must stop (cancelled, or no longer assigned to it).
    pub cancel: Vec<i64>,
    /// Enabled sandboxes, so the worker can build their images ahead of time.
    #[serde(default)]
    pub sandboxes: Vec<SandboxSpec>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClaimRequest {
    pub worker: String,
    #[serde(default)]
    pub role: WorkerRole,
    /// Random id of this worker process (see [`Heartbeat::instance`]).
    #[serde(default)]
    pub instance: String,
    /// The worker understands answer jobs (`ReviewKind::Answer`).
    #[serde(default)]
    pub answers: bool,
    /// The worker has the built-in reviewer (`ReviewEngine::Builtin`).
    #[serde(default)]
    pub builtin: bool,
}

/// Everything a worker needs to execute one run of a task. The master builds
/// the prompt, so the worker stays a dumb executor.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Assignment {
    pub task_id: i64,
    pub attempt: i32,
    pub iteration: i32,
    pub title: String,
    /// `owner/name` on GitHub.
    pub repo: String,
    pub base_branch: String,
    pub branch: String,
    /// True when the branch already exists on the remote (a revision run):
    /// the worker continues from it instead of branching off `base_branch`.
    pub branch_exists: bool,
    pub prompt: String,
    pub verify_cmd: Option<String>,
    /// Model override; `None` means the worker's configured default.
    pub model: Option<String>,
    pub timeout_sec: u64,
    /// The task's sandbox; `None`: the worker's own image and agent config.
    #[serde(default)]
    pub sandbox: Option<SandboxSpec>,
    /// Model endpoint and key for this run; `None`: the worker's own agent config.
    #[serde(default)]
    pub llm: Option<LlmEndpoint>,
    /// Container limits; `None`: the worker's own `agent.memory_mb` / `agent.cpus`.
    #[serde(default)]
    pub resources: Option<Resources>,
    /// Stop the agent run once input + cache read + cache write + output tokens
    /// exceed this; `None`: no limit.
    #[serde(default)]
    pub token_budget: Option<u64>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewKind {
    #[default]
    Review,
    Answer,
}

impl ReviewKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Review => "review",
            Self::Answer => "answer",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "review" => Self::Review,
            "answer" => Self::Answer,
            _ => return None,
        })
    }
}

/// What runs a review on the worker.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewEngine {
    /// OpenCode in a container of the task's sandbox. Also what an old master means.
    #[default]
    Opencode,
    /// A model loop inside the worker with read-only repository tools: no
    /// container, no shell, little memory.
    Builtin,
}

impl ReviewEngine {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Opencode => "opencode",
            Self::Builtin => "builtin",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "opencode" => Self::Opencode,
            "builtin" => Self::Builtin,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewAssignment {
    pub review_id: i64,
    pub head_sha: String,
    pub spec: String,
    pub acceptance: Vec<String>,
    pub coder_summary: Option<String>,
    pub files: Vec<FileStat>,
    pub run: Assignment,
    #[serde(default)]
    pub kind: ReviewKind,
    #[serde(default)]
    pub engine: ReviewEngine,
    /// Model requests the built-in reviewer may make; `None`: its own default.
    #[serde(default)]
    pub max_steps: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewVerdict {
    Approve,
    Changes,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewSeverity {
    Blocker,
    Major,
    Minor,
}

impl ReviewSeverity {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Blocker => "blocker",
            Self::Major => "major",
            Self::Minor => "minor",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewFinding {
    pub severity: ReviewSeverity,
    pub file: String,
    pub line: u32,
    pub issue: String,
    pub fix: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewResult {
    pub verdict: ReviewVerdict,
    pub summary: String,
    pub findings: Vec<ReviewFinding>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnswerResult {
    pub answered: bool,
    pub answer: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewReport {
    pub review_id: i64,
    pub worker: String,
    pub instance: String,
    pub attempt: i32,
    pub result: Option<ReviewResult>,
    pub error: Option<String>,
    pub usage: Option<Usage>,
    pub token_stats: Option<TokenStats>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<AnswerResult>,
}

/// An OpenAI-compatible endpoint the agent uses for one run. The key is only
/// valid while the task runs on this worker: the master tracks its slots.
#[derive(Clone, Serialize, Deserialize)]
pub struct LlmEndpoint {
    pub key_name: String,
    /// The API the endpoint speaks.
    #[serde(default)]
    pub api_format: ApiFormat,
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    pub context_limit: Option<u32>,
    pub output_limit: Option<u32>,
    /// Reasoning effort for this run: `low`, `medium`, `high` or `xhigh`.
    /// `None`: nothing is sent and the provider's default applies.
    #[serde(default)]
    pub effort: Option<String>,
    /// Price per 1M tokens, in the cluster's currency (0 = unknown).
    pub price_input: f64,
    pub price_output: f64,
}

/// Wire format of a model endpoint.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ApiFormat {
    /// OpenAI chat completions (`<base>/chat/completions`); most resellers.
    #[default]
    OpenaiChat,
    /// OpenAI Responses API (`<base>/responses`).
    OpenaiResponses,
    /// Anthropic Messages API (`<base>/v1/messages`).
    Anthropic,
}

impl ApiFormat {
    pub fn as_str(self) -> &'static str {
        match self {
            ApiFormat::OpenaiChat => "openai-chat",
            ApiFormat::OpenaiResponses => "openai-responses",
            ApiFormat::Anthropic => "anthropic",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "openai-chat" => ApiFormat::OpenaiChat,
            "openai-responses" => ApiFormat::OpenaiResponses,
            "anthropic" => ApiFormat::Anthropic,
            _ => return None,
        })
    }
}

impl std::fmt::Debug for LlmEndpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LlmEndpoint")
            .field("key_name", &self.key_name)
            .field("base_url", &self.base_url)
            .field("api_key", &"<redacted>")
            .field("model", &self.model)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// Changes were committed and pushed to `branch`.
    Pushed,
    /// The agent ran but left the tree unchanged.
    NoChanges,
    /// Infrastructure or agent failure; see `error`.
    Error,
    /// The agent hit `timeout_sec`.
    TimedOut,
    /// The run was stopped because the master cancelled the task.
    Cancelled,
    /// The agent stopped to ask a question (`.cluster/question.md`).
    Question,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileStat {
    pub path: String,
    /// `None` for binary files.
    pub added: Option<u32>,
    pub removed: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerifyResult {
    pub command: String,
    pub exit_code: Option<i32>,
    pub passed: bool,
    pub timed_out: bool,
    /// Last few KiB of combined stdout/stderr.
    pub output_tail: String,
}

/// What a worker sends back when a run ends, whatever the outcome.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Report {
    pub task_id: i64,
    pub attempt: i32,
    #[serde(default)]
    pub iteration: i32,
    pub worker: String,
    pub outcome: Outcome,
    /// HEAD of `branch` after the push.
    pub head_sha: Option<String>,
    /// The agent's own short report (`.cluster/report.md`), if it wrote one.
    pub agent_summary: Option<String>,
    pub agent_exit_code: Option<i32>,
    /// Last few KiB of the agent's output.
    pub agent_log_tail: String,
    /// Files changed between `base_branch` and `head_sha`.
    pub files: Vec<FileStat>,
    /// Full diff against the merge base, truncated to the worker's limit.
    pub diff: String,
    pub diff_truncated: bool,
    pub verify: Option<VerifyResult>,
    pub error: Option<String>,
    pub duration_sec: u64,
    /// Model the agent ran with.
    #[serde(default)]
    pub model: Option<String>,
    /// Tokens and cost as reported by the agent, if it reports them.
    #[serde(default)]
    pub usage: Option<Usage>,
    /// How a revision synced with its base branch: "up to date", "merged" or
    /// "conflicts: a.rs, b.rs". `None` for the first iteration.
    #[serde(default)]
    pub base_sync: Option<String>,
    /// Peak memory the agent container used during the run, in MB (sampled
    /// by the worker); `None` when not measured or with isolation "none".
    #[serde(default)]
    pub memory_peak_mb: Option<u64>,
    /// Where the run's context tokens went (per tool call); `None` for old
    /// workers or runs without tool events.
    #[serde(default)]
    pub token_stats: Option<TokenStats>,
    /// The question the agent asked, when `outcome` is `Question`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question: Option<String>,
}

/// Context growth and tool output cost of one agent run.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TokenStats {
    /// Number of `step_finish` events seen.
    pub steps: u32,
    /// Context size of the first step (system prompt + task + tool defs).
    pub base_context: u64,
    /// Largest context size of any step.
    pub max_context: u64,
    /// Average context size over the steps.
    pub avg_context: u64,
    /// Tool calls with the highest estimated paid tokens (up to 10).
    #[serde(default)]
    pub top_calls: Vec<ToolCallStat>,
    /// Totals per tool name.
    #[serde(default)]
    pub by_tool: Vec<ToolTotal>,
    /// Files read more than once.
    #[serde(default)]
    pub rereads: Vec<RereadFile>,
}

/// One tool call: its output's size and the tokens it cost to carry.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ToolCallStat {
    pub tool: String,
    /// Short description (command, file path, pattern, title), ≤ 120 chars.
    pub label: String,
    /// Output size in characters.
    pub chars: u64,
    /// Estimated tokens of the output (`chars / 4`).
    pub est_tokens: u64,
    /// Step index (0-based) at which the call happened.
    pub step: u32,
    /// Steps after the call.
    pub carried_steps: u32,
    /// `est_tokens * max(carried_steps, 1)`.
    pub est_paid_tokens: u64,
}

/// Totals for one tool name.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ToolTotal {
    pub tool: String,
    pub calls: u32,
    pub chars: u64,
    pub est_paid_tokens: u64,
}

/// A file that was read more than once.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RereadFile {
    pub path: String,
    pub count: u32,
    /// All reads had an explicit `limit` (the file was read in parts).
    #[serde(default)]
    pub partial: bool,
}

/// Token usage and cost of one agent run (summed over its steps).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    pub cost_usd: f64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub reasoning_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub steps: u32,
}

impl Usage {
    pub fn is_empty(&self) -> bool {
        self.steps == 0 && self.cost_usd == 0.0
    }

    /// Выход, including reasoning tokens.
    pub fn output_with_reasoning(&self) -> u64 {
        self.output_tokens + self.reasoning_tokens
    }

    /// Кэш-хит: cache_read / (input + cache_read + cache_write), in percent.
    /// This remains meaningful when a provider bills cache reads as normal input.
    pub fn cache_hit_percent(&self) -> Option<f64> {
        cache_hit_percent(
            self.input_tokens,
            self.cache_read_tokens,
            self.cache_write_tokens,
        )
    }
}

/// Кэш-хит in percent, or `None` when the run had no context tokens.
pub fn cache_hit_percent(input: u64, cache_read: u64, cache_write: u64) -> Option<f64> {
    let context = input + cache_read + cache_write;
    (context > 0).then(|| cache_read as f64 * 100.0 / context as f64)
}

/// A worker asks for a git token right before it clones or pushes, so a long
/// run never ends up holding an expired one.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitTokenRequest {
    pub worker: String,
    /// Random id of this worker process (see [`Heartbeat::instance`]).
    #[serde(default)]
    pub instance: String,
    pub task_id: i64,
    pub attempt: i32,
    #[serde(default)]
    pub role: WorkerRole,
}

/// Valid for about an hour for the task's repository contents only; read-only for reviewers.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitTokenResponse {
    pub token: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sandbox_spec_without_rebuild_decodes_as_zero() {
        let spec: SandboxSpec =
            serde_json::from_str(r#"{"name":"rust","image":null,"setup_script":""}"#).unwrap();
        assert_eq!(spec.rebuild, 0);
    }

    #[test]
    fn older_workers_default_to_coders() {
        let claim: ClaimRequest = serde_json::from_str(r#"{"worker":"old"}"#).unwrap();
        assert_eq!(claim.role, WorkerRole::Coder);
        let hb: Heartbeat = serde_json::from_str(
            r#"{"worker":"old","version":"0.1","slots_total":1,"running":[]}"#,
        )
        .unwrap();
        assert_eq!(hb.role, WorkerRole::Coder);
    }

    #[test]
    fn old_heartbeat_activity_uses_empty_live_usage_defaults() {
        let old = r#"{
            "worker":"w1","version":"1","slots_total":1,
            "running":[{"task_id":7,"attempt":2,"activity":{
                "phase":"agent","last_line":null,"last_event_unix":123,
                "steps":3,"tokens":1200
            }}]
        }"#;
        let heartbeat: Heartbeat = serde_json::from_str(old).unwrap();
        let activity = heartbeat.running[0].activity.as_ref().unwrap();
        assert_eq!(activity.usage, None);
        assert_eq!(activity.last_step, None);
        assert_eq!(activity.tokens, 1200);
    }

    #[test]
    fn old_report_without_live_usage_fields_still_parses() {
        let activity: Activity = serde_json::from_str(
            r#"{"phase":"agent","last_line":null,"last_event_unix":null,"steps":0,"tokens":0}"#,
        )
        .unwrap();
        assert_eq!(activity.usage, None);
        assert_eq!(activity.last_step, None);
    }

    #[test]
    fn assignment_without_token_budget_parses_as_none() {
        let old = r#"{
            "task_id":1,"attempt":1,"iteration":1,"title":"t","repo":"o/r",
            "base_branch":"main","branch":"b","branch_exists":false,"prompt":"p",
            "verify_cmd":null,"model":null,"timeout_sec":600
        }"#;
        let a: Assignment = serde_json::from_str(old).unwrap();
        assert_eq!(a.token_budget, None);
    }

    #[test]
    fn cache_hit_uses_the_whole_context_as_denominator() {
        assert_eq!(cache_hit_percent(100, 800, 100), Some(80.0));
        assert_eq!(cache_hit_percent(0, 0, 0), None);
    }

    #[test]
    fn old_report_without_question_still_parses() {
        let old = r#"{
            "task_id": 7, "attempt": 1, "worker": "w1", "outcome": "pushed",
            "head_sha": "abc", "agent_summary": "done", "agent_exit_code": 0,
            "agent_log_tail": "", "files": [], "diff": "", "diff_truncated": false,
            "verify": null, "error": null, "duration_sec": 5
        }"#;
        let report: Report = serde_json::from_str(old).unwrap();
        assert_eq!(report.task_id, 7);
        assert_eq!(report.question, None);
    }

    #[test]
    fn old_assignment_without_new_optional_fields_still_parses() {
        let old = r#"{
            "task_id": 3, "attempt": 1, "iteration": 1, "title": "t",
            "repo": "o/r", "base_branch": "main", "branch": "agent/task-3",
            "branch_exists": false, "prompt": "p", "verify_cmd": null,
            "model": null, "timeout_sec": 60
        }"#;
        let a: Assignment = serde_json::from_str(old).unwrap();
        assert_eq!(a.task_id, 3);
        assert!(a.sandbox.is_none());
        assert!(a.llm.is_none());
        assert!(a.resources.is_none());
    }

    #[test]
    fn resolved_status_round_trips_and_is_not_active() {
        assert_eq!(TaskStatus::Resolved.as_str(), "resolved");
        assert_eq!(TaskStatus::parse("resolved"), Some(TaskStatus::Resolved));
        assert!(!TaskStatus::Resolved.is_active());
    }

    #[test]
    fn old_review_types_without_kind_answer_or_answers_still_parse() {
        let assignment: ReviewAssignment = serde_json::from_str(
            r#"{
            "review_id": 1, "head_sha": "abc", "spec": "s", "acceptance": [],
            "coder_summary": null, "files": [],
            "run": {
                "task_id": 1, "attempt": 1, "iteration": 1, "title": "t",
                "repo": "o/r", "base_branch": "main", "branch": "b",
                "branch_exists": true, "prompt": "p", "verify_cmd": null,
                "model": null, "timeout_sec": 60
            }
        }"#,
        )
        .unwrap();
        assert_eq!(assignment.kind, ReviewKind::Review);
        let report: ReviewReport = serde_json::from_str(
            r#"{
            "review_id": 1, "worker": "w", "instance": "i", "attempt": 1,
            "result": null, "error": null, "usage": null, "token_stats": null
        }"#,
        )
        .unwrap();
        assert!(report.answer.is_none());
        let claim: ClaimRequest =
            serde_json::from_str(r#"{"worker":"w","role":"reviewer","instance":"i"}"#).unwrap();
        assert!(!claim.answers);
        assert_eq!(ReviewKind::default(), ReviewKind::Review);
    }

    #[test]
    fn answer_result_round_trips() {
        let a = AnswerResult {
            answered: true,
            answer: "Use A".into(),
            reason: "spec says so".into(),
        };
        let text = serde_json::to_string(&a).unwrap();
        assert_eq!(serde_json::from_str::<AnswerResult>(&text).unwrap(), a);
    }

    #[test]
    fn question_outcome_and_needs_input_status_round_trip() {
        let outcome: Outcome = serde_json::from_str("\"question\"").unwrap();
        assert_eq!(outcome, Outcome::Question);
        assert_eq!(
            serde_json::to_string(&Outcome::Question).unwrap(),
            "\"question\""
        );
        let status: TaskStatus = serde_json::from_str("\"needs_input\"").unwrap();
        assert_eq!(status, TaskStatus::NeedsInput);
        assert_eq!(status.as_str(), "needs_input");
        assert_eq!(
            TaskStatus::parse("needs_input"),
            Some(TaskStatus::NeedsInput)
        );
        assert!(!TaskStatus::NeedsInput.is_active());
    }
}
