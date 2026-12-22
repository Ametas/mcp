//! MCP server for the orchestrator (Claude Code), served at `/mcp` over
//! Streamable HTTP.
//!
//! Every tool returns quickly. Long work is asynchronous: `submit_task` returns
//! an id, `wait_tasks` blocks for a bounded time, the rest only read or change
//! state. Outputs are short text on purpose: the orchestrator's context is the
//! scarce resource, so diffs and logs are only sent when asked for.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::time::Duration;

use chrono::{DateTime, Utc};
use cluster_protocol::TaskStatus;
use rmcp::{
    ErrorData, ServerHandler,
    handler::server::tool::ToolCallContext,
    handler::server::{router::tool::ToolRouter, wrapper::Parameters},
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, CancelTaskParams, ContentBlock,
        CreateTaskResult, GetTaskParams, GetTaskResult, ProgressNotificationParam, ProgressToken,
        UpdateTaskParams,
    },
    model::{Implementation, ServerCapabilities, ServerConfig},
    service::{Peer, RequestContext, RoleServer},
    task_manager::{TaskExit, TaskOptions},
    tool, tool_handler, tool_router,
};
use schemars::JsonSchema;
use serde::Deserialize;

use crate::catalog;
use crate::db::{self, NewTask, TaskRow};
use crate::github::{CiOverall, CiStatus};
use crate::pending::{self, Pending};
use crate::service::{
    AppState, activity_idle_sec, activity_suffix, activity_tokens, activity_usage_suffix, fmt_cost,
    fmt_tokens, memory_used_reserved, report_markdown, stall_warning, start_of_today, tail_lines,
    task_memory_suffix, totals_split,
};
use crate::spec_check::{self, CheckOutcome, SpecInput};
use crate::ui;

const INSTRUCTIONS: &str = "\
AI cluster: delegate coding tasks to agents running on worker servers.
You are the orchestrator. Agents never merge: each finished task is a PR that you review.
Start with list_repos and list_sandboxes: a task runs in a sandbox (stack image) with one of its models;
it waits while all keys of that model are busy, tasks for other models go ahead.
Loop: submit_task (one focused change, with acceptance criteria and a verify_cmd) → wait_tasks →
get_task (agent report, files, verification) → get_diff for the files you need →
merge_task, or request_changes with concrete feedback. Run independent tasks in parallel.
A task in needs_input asks a question: read it with get_task and reply with answer_task.
At the start of a session, and again after your context was compacted or summarized, call `guide`: the full rules (model choice, how to write a spec, how to review).
Before you end your turn, and after a break, call `get_pending_actions`: finished tasks wait for you, nobody else handles them.
Clients without MCP Tasks get `wait_tasks` back after at most {max_wait_sec} seconds and should call it again until the tasks leave queued/running/pre_review.
Pass `timeout_sec` below the client's own tool-call timeout.";

/// Served by the `guide` tool, so projects need not copy it.
const GUIDE: &str = include_str!("../../../docs/orchestrator/ORCHESTRATOR.md");

fn instructions(max_wait_sec: u64) -> String {
    INSTRUCTIONS.replace("{max_wait_sec}", &max_wait_sec.to_string())
}

#[derive(Clone)]
pub struct ClusterMcp {
    st: AppState,
    tool_router: ToolRouter<Self>,
    instructions: String,
}

type ToolResult = Result<String, String>;

fn err(e: impl std::fmt::Display) -> String {
    format!("Ошибка: {e:#}")
}

fn check_memory_fits_workers(
    memory_mb: i64,
    max_online_memory_mb: Option<i64>,
    who: &str,
    hint: &str,
) -> Result<(), String> {
    if let Some(max) = max_online_memory_mb
        && memory_mb > max
    {
        return Err(format!(
            "{who} нужно {memory_mb} МБ на агента, а у воркеров онлайн максимум {max} МБ: {hint}"
        ));
    }
    Ok(())
}

fn checked_memory_mb(m: u64) -> Result<i64, String> {
    i64::try_from(m).map_err(|_| format!("memory_mb слишком большой: {m}"))
}

fn validate_resource_request(
    memory_mb: Option<u64>,
    cpus: Option<f64>,
    max_online_memory_mb: Option<i64>,
) -> Result<(), String> {
    if let Some(m) = memory_mb {
        if m < 256 {
            return Err(format!("memory_mb должен быть не меньше 256, а не {m}"));
        }
        check_memory_fits_workers(
            checked_memory_mb(m)?,
            max_online_memory_mb,
            "задаче",
            "уменьши memory_mb",
        )?;
    }
    if let Some(c) = cpus
        && !(c.is_finite() && c > 0.0)
    {
        return Err(format!("cpus должен быть положительным числом, а не {c}"));
    }
    Ok(())
}

fn check_sandbox_memory_fits(
    sandbox_name: &str,
    sandbox_memory_mb: i64,
    memory_request_mb: Option<i64>,
    max_online_memory_mb: Option<i64>,
) -> Result<(), String> {
    if let Some(m) = memory_request_mb {
        check_memory_fits_workers(m, max_online_memory_mb, "задаче", "уменьши memory_mb")
    } else {
        check_memory_fits_workers(
            sandbox_memory_mb,
            max_online_memory_mb,
            &format!("песочнице {sandbox_name}"),
            "уменьши память песочницы",
        )
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SubmitTask {
    /// Short title, becomes the PR title and part of the branch name.
    pub title: String,
    /// Full task for the agent, which sees only this text and the repository.
    /// Write markdown sections: ## Goal (what and why), ## Context (files,
    /// functions, tables to change or reuse; external API facts verbatim),
    /// ## What to do (numbered steps; behaviour on errors and edge cases),
    /// ## Constraints (what not to touch, compatibility), ## Tests (what to
    /// test). One focused change per task: split bundles. The master checks the
    /// structure with a cheap model and rejects a spec that fails.
    pub spec: String,
    /// Checkable results that define done, one per item (not prohibitions).
    #[serde(default)]
    pub acceptance: Vec<String>,
    /// Command run after the agent finishes, at least as strict as CI for the
    /// touched part (build, lint, tests), e.g.
    /// `cargo clippy -p NAME --all-targets -- -D warnings && cargo test -p NAME`.
    pub verify_cmd: Option<String>,
    /// Repository as owner/name (see list_repos). May be omitted when only one is available.
    pub repo: Option<String>,
    /// Branch to start from and to open the PR against. Default: the repository's default branch.
    pub base_branch: Option<String>,
    /// Pin the task to one worker by name (see cluster_status); it then waits for that worker only.
    pub worker: Option<String>,
    /// Sandbox (stack environment) to run in, see list_sandboxes. May be omitted when only one exists.
    pub sandbox: Option<String>,
    /// Model override for the agent, e.g. "deepseek/deepseek-v4-pro" for harder tasks.
    pub model: Option<String>,
    /// Reasoning effort of the model: low, medium, high or xhigh. Use a higher
    /// effort for hard or risky changes and a lower one for mechanical ones.
    pub effort: Option<String>,
    /// Time limit for one agent run, in minutes.
    pub timeout_min: Option<u64>,
    /// Override the sandbox's memory limit for this task only, in MB. From 256
    /// up to the largest memory capacity among online workers.
    pub memory_mb: Option<u64>,
    /// Override the sandbox's CPU limit for this task only. Must be positive.
    pub cpus: Option<f64>,
    /// Higher runs first. Default 0.
    pub priority: Option<i32>,
    /// If a task with this key already exists, it is returned instead of creating a new one.
    pub idempotency_key: Option<String>,
    /// Run the optional automatic pre-review (default true when omitted).
    #[serde(default = "default_review")]
    pub review: bool,
    /// Skip the spec check. Only for trivial edits or when the user asked; the
    /// skip is recorded.
    pub skip_spec_check: Option<bool>,
    /// Groups related tasks, e.g. `anime-digest-dec22`. Use one id for all tasks of one piece of work, then pass it to wait_tasks, list_tasks and get_pending_actions instead of keeping task ids.
    pub batch_id: Option<String>,
}

/// Validates an optional `batch_id`: empty means none, otherwise 1–64
/// characters from `A-Z a-z 0-9 . _ : -`.
fn parse_batch_id(raw: Option<&str>) -> Result<Option<String>, String> {
    let Some(v) = raw.map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    if v.len() > 64 {
        return Err(err(format!(
            "batch_id слишком длинный: {} символов, максимум 64",
            v.len()
        )));
    }
    if let Some(bad) = v
        .chars()
        .find(|c| !(c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ':' | '-')))
    {
        return Err(err(format!(
            "batch_id содержит недопустимый символ {bad:?}: можно буквы A-Z a-z, цифры 0-9 и . _ : -"
        )));
    }
    Ok(Some(v.to_string()))
}

fn default_review() -> bool {
    true
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct GetTask {
    pub id: i64,
    /// Include the last lines of the agent's output (useful when a run failed).
    #[serde(default)]
    pub include_log: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct GetSandbox {
    /// Sandbox name, see list_sandboxes.
    pub name: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct RebuildSandbox {
    /// Sandbox name, see list_sandboxes.
    pub name: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ListTasks {
    /// queued, running, pre_review, review, merged, failed, needs_input, cancelled or resolved. Omit for all.
    pub status: Option<String>,
    /// Repository as owner/name. Omit for all repositories.
    pub repo: Option<String>,
    /// Only tasks of this group, see submit_task.
    pub batch_id: Option<String>,
    /// Default 20.
    pub limit: Option<i64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct GetPendingActions {
    /// Repository as owner/name. Omit for all repositories.
    pub repo: Option<String>,
    /// Only tasks of this group, see submit_task.
    pub batch_id: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct WaitTasks {
    /// Tasks to wait for. Choose exactly one way: ids, or batch_id (with or without repo), or repo alone (all its active tasks).
    pub ids: Option<Vec<i64>>,
    /// Wait for all tasks of this group (newest first, at most 100), see submit_task.
    pub batch_id: Option<String>,
    /// Wait for all active tasks of this repository (owner/name). Omit together with ids and batch_id.
    pub repo: Option<String>,
    /// Tasks you already handled; they no longer end the wait. Without it `any` returns at once when one of the selected tasks is finished.
    pub known: Option<Vec<i64>>,
    /// "any" (default): return as soon as one leaves queued/running/pre_review. "all": wait for all.
    pub until: Option<String>,
    /// Seconds to wait at most; capped by the server (a few minutes). Keep it below the client's tool-call timeout.
    pub timeout_sec: Option<u64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct GetDiff {
    pub id: i64,
    /// Only files whose path starts with this prefix.
    pub path: Option<String>,
    /// Truncate the output to this many bytes. Default 40000.
    pub max_bytes: Option<usize>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct RequestChanges {
    pub id: i64,
    /// What to fix, concretely. Sent to the agent along with the original spec;
    /// the agent continues on the same branch and the PR is updated.
    pub feedback: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct AnswerTask {
    pub id: i64,
    /// The answer to the agent's question, deciding the options it listed.
    pub answer: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct MergeTask {
    pub id: i64,
    /// Head commit you reviewed (as shown by get_task). If the branch moved since, the merge is refused.
    pub sha: Option<String>,
    /// squash (default), merge or rebase.
    pub method: Option<String>,
    /// Merge even if CI is failing or still running. Only for failures unrelated to the change.
    pub force: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct CancelTask {
    pub id: i64,
    pub reason: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ResolveTask {
    pub id: i64,
    /// integrated (used in your own commit), superseded or rejected.
    pub resolution: String,
    /// The commit that used the result, 7–40 hex chars; only with integrated.
    pub commit: Option<String>,
    /// Why, up to 1000 characters.
    pub note: Option<String>,
    /// Close the PR after commenting the resolution. Default true.
    pub close_pr: Option<bool>,
}

#[tool_router(router = tool_router)]
impl ClusterMcp {
    pub fn new(st: AppState) -> Self {
        let instructions = instructions(st.cfg.max_wait_sec);
        Self {
            st,
            tool_router: Self::tool_router(),
            instructions,
        }
    }

    /// Largest reported memory capacity among online workers.
    async fn max_online_memory_mb(&self) -> Result<Option<i64>, String> {
        let workers = db::list_workers(&self.st.db, self.st.cfg.worker_offline_sec)
            .await
            .map_err(err)?;
        let now = chrono::Utc::now();
        Ok(workers
            .iter()
            .filter(|w| (now - w.last_seen).num_seconds() <= self.st.cfg.worker_offline_sec)
            .filter_map(|w| w.memory_capacity_mb)
            .max())
    }

    /// Resolves the task's sandbox and model; `(None, model)` without sandboxes
    /// (the worker's own agent config is used then).
    async fn pick_sandbox(
        &self,
        sandbox: Option<String>,
        model: Option<String>,
        memory_request_mb: Option<i64>,
    ) -> Result<(Option<String>, Option<String>), String> {
        let all = catalog::sandboxes(&self.st.db).await.map_err(err)?;
        let enabled: Vec<&catalog::Sandbox> = all.iter().filter(|s| s.enabled).collect();
        let sb = match sandbox.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(name) => match all.iter().find(|s| s.name == name) {
                Some(s) if s.enabled => s,
                Some(_) => return Err(err(format!("песочница {name} выключена"))),
                None => {
                    let names: Vec<&str> = enabled.iter().map(|s| s.name.as_str()).collect();
                    return Err(err(format!(
                        "нет песочницы {name}, есть: {}",
                        names.join(", ")
                    )));
                }
            },
            None if all.is_empty() => return Ok((None, model)),
            None => match enabled.as_slice() {
                [only] => *only,
                [] => return Err(err("все песочницы выключены")),
                many => {
                    let names: Vec<&str> = many.iter().map(|s| s.name.as_str()).collect();
                    return Err(err(format!("укажи sandbox, есть: {}", names.join(", "))));
                }
            },
        };
        let model = model
            .map(|m| m.trim().to_string())
            .filter(|m| !m.is_empty())
            .unwrap_or_else(|| sb.default_model.clone());
        if !sb.models.contains(&model) {
            return Err(err(format!(
                "модели {model} нет в песочнице {}, есть: {}",
                sb.name,
                sb.models.join(", ")
            )));
        }
        let cap = catalog::model_capacity(&self.st.db).await.map_err(err)?;
        if cap.get(&model).is_none_or(|c| c.keys == 0) {
            return Err(err(format!(
                "для модели {model} нет ни одного включённого ключа: добавь его в админке"
            )));
        }
        // A task that fits on no online worker would wait forever.
        let max_memory = self.max_online_memory_mb().await?;
        check_sandbox_memory_fits(&sb.name, sb.memory_mb as i64, memory_request_mb, max_memory)
            .map_err(err)?;
        Ok((Some(sb.name.clone()), Some(model)))
    }

    async fn ci_statuses(&self, rows: &[TaskRow]) -> HashMap<i64, CiStatus> {
        let mut ci = HashMap::new();
        let mut to_fetch = Vec::new();
        for (id, repo, sha) in rows
            .iter()
            .filter(|t| t.status() == TaskStatus::Review)
            .filter_map(|t| {
                t.head_sha
                    .as_ref()
                    .map(|sha| (t.id, t.repo.clone(), sha.clone()))
            })
        {
            if let Some(status) = self.st.gh.cached_ci(&repo, &sha).await {
                ci.insert(id, status);
            } else {
                to_fetch.push((id, repo, sha));
            }
        }
        let mut jobs = tokio::task::JoinSet::new();
        for (id, repo, sha) in to_fetch.into_iter().take(20) {
            let gh = self.st.gh.clone();
            jobs.spawn(async move { (id, gh.ci_status(&repo, &sha).await.ok()) });
        }
        while let Some(res) = jobs.join_next().await {
            if let Ok((id, Some(status))) = res {
                ci.insert(id, status);
            }
        }
        ci
    }

    #[tool(
        description = "The orchestrator guide: how to choose models, write exhaustive specs, wait, review, \
        send back and merge. Call it once at the start of a session; it is updated with the server."
    )]
    async fn guide(&self) -> ToolResult {
        Ok(GUIDE.to_string())
    }

    #[tool(
        description = "Cluster overview: workers (online, busy slots), task counts by status, active tasks."
    )]
    async fn cluster_status(&self) -> ToolResult {
        let workers = db::list_workers(&self.st.db, self.st.cfg.worker_offline_sec)
            .await
            .map_err(err)?;
        let counts = db::status_counts(&self.st.db).await.map_err(err)?;
        let currency = ui::currency(&self.st.db, &self.st.cfg.currency)
            .await
            .map_err(err)?;
        let mut s = String::from("Воркеры:\n");
        if workers.is_empty() {
            s.push_str("  (ни один воркер ещё не подключался)\n");
        }
        let now = Utc::now();
        for w in &workers {
            let ago = (now - w.last_seen).num_seconds();
            let online = ago <= self.st.cfg.worker_offline_sec;
            let _ = writeln!(
                s,
                "  {} — {} · занято {}/{}{} · heartbeat {ago} c назад · v{}{}",
                w.name,
                if online { "online" } else { "OFFLINE" },
                w.slots_busy,
                w.slots_total,
                w.memory_capacity_mb
                    .map(|c| {
                        format!(
                            " · память агентов: {} из {c} МБ",
                            memory_used_reserved(w.memory_used_mb, w.memory_reserved_mb)
                        )
                    })
                    .unwrap_or_else(|| {
                        format!(
                            " · память агентов: {}",
                            memory_used_reserved(w.memory_used_mb, w.memory_reserved_mb)
                        )
                    }),
                w.version,
                if w.conflict {
                    " · КОНФЛИКТ ИМЁН"
                } else {
                    ""
                }
            );
        }
        let today = db::usage_since(&self.st.db, Some(start_of_today()))
            .await
            .map_err(err)?;
        let _ = writeln!(
            s,
            "Затраты сегодня (UTC): {} · {} токенов",
            fmt_cost(today.cost_usd(), &currency),
            fmt_tokens(today.tokens())
        );
        let groups = db::usage_groups_since(&self.st.db, Some(start_of_today()))
            .await
            .map_err(err)?;
        if !groups.is_empty() {
            s.push_str("Расход сегодня по ключам и моделям:\n");
            for group in groups {
                let _ = writeln!(
                    s,
                    "  {} / {} — прогонов {} · {} · {}",
                    group.key_name.as_deref().unwrap_or("без ключа"),
                    group.model.as_deref().unwrap_or("модель не указана"),
                    group.totals.runs,
                    totals_split(&group.totals),
                    fmt_cost(group.totals.cost_usd(), &currency)
                );
            }
        }
        let keys = catalog::key_views(&self.st.db).await.map_err(err)?;
        if !keys.is_empty() {
            s.push_str("Ключи моделей:\n");
            for k in &keys {
                let _ = writeln!(
                    s,
                    "  {} — {}занято {}/{} · {}",
                    k.name,
                    if k.enabled {
                        ""
                    } else {
                        "ВЫКЛЮЧЕН · "
                    },
                    k.busy,
                    k.max_concurrent,
                    k.models.join(", ")
                );
            }
        }
        s.push_str("Задачи: ");
        let c: Vec<String> = counts.iter().map(|(st, n)| format!("{st} {n}")).collect();
        s.push_str(if c.is_empty() { "нет" } else { "" });
        s.push_str(&c.join(", "));
        s.push('\n');
        let mut active = db::list_tasks(&self.st.db, Some("running"), 50)
            .await
            .map_err(err)?;
        active.extend(
            db::list_tasks(&self.st.db, Some("queued"), 50)
                .await
                .map_err(err)?,
        );
        active.extend(
            db::list_tasks(&self.st.db, Some("review"), 50)
                .await
                .map_err(err)?,
        );
        active.extend(
            db::list_tasks(&self.st.db, Some("pre_review"), 50)
                .await
                .map_err(err)?,
        );
        active.extend(
            db::list_tasks(&self.st.db, Some("needs_input"), 50)
                .await
                .map_err(err)?,
        );
        let pre_ids: Vec<i64> = active
            .iter()
            .filter(|t| t.status() == TaskStatus::PreReview)
            .map(|t| t.id)
            .collect();
        let reviews: std::collections::HashMap<i64, db::ReviewRow> =
            db::running_reviews(&self.st.db, &pre_ids)
                .await
                .map_err(err)?
                .into_iter()
                .map(|r| (r.task_id, r))
                .collect();
        for t in &active {
            s.push_str(&task_line(
                t,
                reviews.get(&t.id),
                None,
                now,
                self.st.cfg.stall_warn_min,
            ));
        }
        Ok(s)
    }

    #[tool(
        description = "Repositories agents can work on: those the GitHub App installation has access to."
    )]
    async fn list_repos(&self) -> ToolResult {
        let repos = self.st.gh.repos().await.map_err(err)?;
        if repos.is_empty() {
            return Ok(
                "Нет доступных репозиториев: выбери их в админке (GitHub → «Выбрать репозитории»)."
                    .into(),
            );
        }
        Ok(repos
            .iter()
            .map(|r| {
                format!(
                    "{} (ветка по умолчанию {}{})\n",
                    r.full_name,
                    r.default_branch,
                    if r.private { ", private" } else { "" }
                )
            })
            .collect())
    }

    #[tool(
        description = "Sandboxes (stack environments) agents run in: image, allowed models with the default \
        marked, resources (defaults; submit_task can override them per task), and per model the key slots in use and tasks waiting. A task waits while all keys of its model are busy."
    )]
    async fn list_sandboxes(&self) -> ToolResult {
        let sandboxes = catalog::sandboxes(&self.st.db).await.map_err(err)?;
        if sandboxes.is_empty() {
            return Ok("Песочниц нет: задачи идут на агента из конфига воркера. Песочницы и ключи добавляются в админке.".into());
        }
        let cap = catalog::model_capacity(&self.st.db).await.map_err(err)?;
        let builds = catalog::builds(&self.st.db, self.st.cfg.worker_offline_sec)
            .await
            .map_err(err)?;
        let mut s = String::new();
        for sb in sandboxes {
            let _ = writeln!(
                s,
                "{}{} — {}{}",
                sb.name,
                if sb.enabled {
                    ""
                } else {
                    " (выключена)"
                },
                if sb.image.is_empty() {
                    "образ собирается из скрипта".to_string()
                } else {
                    format!("образ {}", sb.image)
                },
                if sb.description.is_empty() {
                    String::new()
                } else {
                    format!(" · {}", sb.description)
                }
            );
            let _ = writeln!(s, "  ресурсы агента: {} МБ, {} CPU", sb.memory_mb, sb.cpus);
            let mine: Vec<&catalog::BuildRow> =
                builds.iter().filter(|b| b.sandbox == sb.name).collect();
            if !mine.is_empty() {
                let states: Vec<String> = mine
                    .iter()
                    .map(|b| {
                        let st = match b.state.as_str() {
                            "ready" => "готов",
                            "building" => "собирается",
                            _ => "ОШИБКА СБОРКИ",
                        };
                        format!("{} {st}", b.worker)
                    })
                    .collect();
                let _ = writeln!(s, "  образ: {}", states.join(", "));
                // While building: the latest build line, so a stuck build is visible.
                for b in mine.iter().filter(|b| b.state == "building") {
                    if let Some(line) = b.last_line.as_deref().filter(|l| !l.trim().is_empty()) {
                        let _ = writeln!(s, "  {} собирает: {}", b.worker, line_cut(line, 200));
                    }
                }
                // Failed builds: the tail of the build output, once per distinct error.
                let mut shown: Vec<&str> = Vec::new();
                for b in mine.iter().filter(|b| b.state == "failed") {
                    let Some(e) = b.error.as_deref().map(str::trim).filter(|e| !e.is_empty())
                    else {
                        continue;
                    };
                    if shown.contains(&e) {
                        continue;
                    }
                    shown.push(e);
                    let workers: Vec<&str> = mine
                        .iter()
                        .filter(|o| {
                            o.state == "failed" && o.error.as_deref().map(str::trim) == Some(e)
                        })
                        .map(|o| o.worker.as_str())
                        .collect();
                    let _ = writeln!(
                        s,
                        "  ошибка сборки ({}):\n{}",
                        workers.join(", "),
                        fenced_block(&tail_chars(&crate::service::tail_lines(e, 40), 4000))
                    );
                }
                if let Some(tools) = mine.iter().find_map(|b| b.tools.as_deref()) {
                    let names: Vec<&str> =
                        tools.lines().filter_map(|l| l.split(':').next()).collect();
                    let _ = writeln!(s, "  инструменты: {}", names.join(", "));
                }
            }
            for m in &sb.models {
                let _ = writeln!(s, "{}", model_capacity_line(&sb, m, &cap));
            }
        }
        let _ = writeln!(s, "подробности и скрипт: get_sandbox");
        Ok(s)
    }

    #[tool(
        description = "Everything about one sandbox: image or setup script, resources, models and key \
        capacity, instructions, review checklist, and per worker the build state, duration, latest line, \
        full build error and tool versions."
    )]
    async fn get_sandbox(&self, Parameters(p): Parameters<GetSandbox>) -> ToolResult {
        let Some(sb) = catalog::sandbox(&self.st.db, p.name.trim())
            .await
            .map_err(err)?
        else {
            return Err(err(format!("песочница {} не найдена", p.name)));
        };
        let cap = catalog::model_capacity(&self.st.db).await.map_err(err)?;
        let builds = catalog::builds(&self.st.db, self.st.cfg.worker_offline_sec)
            .await
            .map_err(err)?;
        Ok(render_sandbox(&sb, &cap, &builds, Utc::now()))
    }

    #[tool(
        description = "Request a rebuild of a sandbox image. Workers rebuild an enabled sandbox within \
        ~30 seconds even if the setup script has not changed; a disabled one rebuilds once enabled."
    )]
    async fn rebuild_sandbox(&self, Parameters(p): Parameters<RebuildSandbox>) -> ToolResult {
        catalog::bump_rebuild(&self.st.db, p.name.trim())
            .await
            .map_err(err)?;
        Ok(
            "пересборка запрошена: воркеры включённых песочниц начнут сборку в течение ~30 с \
            (выключенная — после включения); смотри list_sandboxes / get_sandbox"
                .into(),
        )
    }

    #[tool(
        description = "Queue a coding task for an agent. Returns the task id immediately; the agent works \
        on its own branch and the result comes back as a PR for you to review. One focused change per task. \
        Set effort (low, medium, high, xhigh) to pick the model's reasoning effort: higher for hard or \
        risky changes, lower for mechanical ones. memory_mb and cpus override the sandbox's resources \
        for this task only."
    )]
    async fn submit_task(&self, Parameters(p): Parameters<SubmitTask>) -> ToolResult {
        let cfg = &self.st.cfg;
        let repo = match p.repo.or_else(|| cfg.default_repo.clone()) {
            Some(r) => self.st.gh.repo(&r).await.map_err(err)?,
            None => {
                let repos = self.st.gh.repos().await.map_err(err)?;
                match repos.as_slice() {
                    [only] => only.clone(),
                    _ => {
                        let names: Vec<&str> = repos.iter().map(|r| r.full_name.as_str()).collect();
                        return Err(err(format!("укажи repo, доступны: {}", names.join(", "))));
                    }
                }
            }
        };
        if p.title.trim().is_empty() || p.spec.trim().is_empty() {
            return Err(err("title и spec обязательны"));
        }
        let batch_id = parse_batch_id(p.batch_id.as_deref()).map_err(err)?;
        let effort = match p.effort.as_deref().map(str::trim).filter(|e| !e.is_empty()) {
            None => None,
            Some(e @ ("low" | "medium" | "high" | "xhigh")) => Some(e.to_string()),
            Some(other) => {
                return Err(err(format!(
                    "effort должен быть low, medium, high или xhigh, а не {other}"
                )));
            }
        };
        let max_memory = if p.memory_mb.is_some() {
            self.max_online_memory_mb().await?
        } else {
            None
        };
        validate_resource_request(p.memory_mb, p.cpus, max_memory).map_err(err)?;
        let memory_request_mb = p
            .memory_mb
            .map(checked_memory_mb)
            .transpose()
            .map_err(err)?;
        let (sandbox, model) = self
            .pick_sandbox(p.sandbox, p.model, memory_request_mb)
            .await?;
        let pinned_worker = match p.worker.as_deref().map(str::trim).filter(|w| !w.is_empty()) {
            Some(w) => {
                let known = db::list_workers(&self.st.db, self.st.cfg.worker_offline_sec)
                    .await
                    .map_err(err)?;
                if !known.iter().any(|k| k.name == w) {
                    let names: Vec<&str> = known.iter().map(|k| k.name.as_str()).collect();
                    return Err(err(format!("нет воркера {w}, есть: {}", names.join(", "))));
                }
                Some(w.to_string())
            }
            None => None,
        };
        let timeout_min = p
            .timeout_min
            .unwrap_or(cfg.default_timeout_min)
            .clamp(1, cfg.max_timeout_min);
        let verify_cmd = p.verify_cmd.filter(|c| !c.trim().is_empty());
        let spec_input = SpecInput {
            title: p.title.trim().to_string(),
            spec: p.spec.clone(),
            acceptance: p.acceptance.clone(),
            verify_cmd: verify_cmd.clone(),
            repo: repo.full_name.clone(),
        };
        let existing_idem = match p.idempotency_key.as_deref() {
            Some(key) => db::task_id_by_idempotency_key(&self.st.db, key)
                .await
                .map_err(err)?,
            None => None,
        };
        let mut check_id = None;
        let mut check_outcome = None;
        let mut check_model = None;
        if existing_idem.is_none() {
            if p.skip_spec_check == Some(true) {
                check_id =
                    spec_check::record_skip(&self.st.db, &spec_input, "orchestrator", None).await;
                check_outcome = Some(CheckOutcome::Skipped {
                    reason: "orchestrator".to_string(),
                });
            } else {
                match spec_check::settings(&self.st.db).await {
                    Ok(settings) => {
                        check_model = settings.model.clone();
                        let recorded =
                            spec_check::run_check(&self.st.db, &settings, &spec_input).await;
                        check_id = recorded.check_id;
                        check_outcome = Some(recorded.outcome);
                    }
                    Err(e) => {
                        tracing::warn!("spec_check: failed to load settings: {e}");
                        check_id = spec_check::record_skip(
                            &self.st.db,
                            &spec_input,
                            "settings unavailable",
                            None,
                        )
                        .await;
                        check_outcome = Some(CheckOutcome::Skipped {
                            reason: "settings unavailable".to_string(),
                        });
                    }
                }
            }
            if let Some(CheckOutcome::Fail { problems }) = check_outcome.as_ref() {
                let model = check_model.as_deref().unwrap_or("");
                return Err(spec_check::failure_message(model, problems));
            }
        }
        let (task, created) = db::insert_task(
            &self.st.db,
            NewTask {
                title: p.title.trim().to_string(),
                base_branch: p.base_branch.unwrap_or_else(|| repo.default_branch.clone()),
                repo: repo.full_name,
                branch_prefix: cfg.branch_prefix.clone(),
                spec: p.spec,
                acceptance: p.acceptance,
                verify_cmd,
                model,
                effort,
                sandbox,
                pinned_worker,
                timeout_sec: (timeout_min * 60) as i32,
                priority: p.priority.unwrap_or(0),
                idempotency_key: p.idempotency_key,
                review_enabled: p.review,
                memory_request_mb,
                cpus_request: p.cpus,
                batch_id,
            },
        )
        .await
        .map_err(err)?;
        if created {
            if let Some(id) = check_id
                && let Err(e) = spec_check::set_task_id(&self.st.db, id, task.id).await
            {
                tracing::warn!("spec_check: failed to attach task {}: {e}", task.id);
            }
            if let Some(outcome) = &check_outcome {
                let message = match outcome {
                    CheckOutcome::Pass { notes } if !notes.is_empty() => format!(
                        "проверка постановки пройдена с замечаниями: {}",
                        spec_check::problem_lines(notes)
                    ),
                    CheckOutcome::Pass { .. } => "проверка постановки пройдена".to_string(),
                    CheckOutcome::Skipped { reason } => {
                        format!("проверка постановки пропущена: {reason}")
                    }
                    CheckOutcome::Fail { .. } => String::new(),
                };
                if !message.is_empty()
                    && let Err(e) =
                        db::add_event(&self.st.db, task.id, "spec_check", &message).await
                {
                    tracing::warn!("spec_check: failed to add event: {e}");
                }
            }
            self.st.queued.notify_waiters();
            let mut text = format!(
                "Задача #{} создана, ветка {}. Жди через wait_tasks.",
                task.id, task.branch
            );
            if let Some(b) = &task.batch_id {
                text.push_str(&format!(" Группа: {b}."));
            }
            if let Some(outcome) = &check_outcome {
                match outcome {
                    CheckOutcome::Pass { notes } if !notes.is_empty() => {
                        text.push_str(&format!(
                            "\n\nПроверка постановки: замечания\n{}",
                            spec_check::problem_lines(notes)
                        ));
                    }
                    CheckOutcome::Skipped { reason } if reason != "disabled" => {
                        text.push_str(&format!("\n\nПроверка постановки не выполнена: {reason}"));
                    }
                    _ => {}
                }
            }
            Ok(text)
        } else {
            Ok(format!(
                "Задача с таким idempotency_key уже есть: #{} ({})",
                task.id, task.status
            ))
        }
    }

    #[tool(description = "List tasks, newest first. Optional filters: status, repo, batch_id.")]
    async fn list_tasks(&self, Parameters(p): Parameters<ListTasks>) -> ToolResult {
        if let Some(s) = &p.status
            && TaskStatus::parse(s).is_none()
        {
            return Err(err(format!("неизвестный статус {s}")));
        }
        let repo = p.repo.as_deref().map(str::trim).filter(|r| !r.is_empty());
        let batch_id = p
            .batch_id
            .as_deref()
            .map(str::trim)
            .filter(|b| !b.is_empty());
        let rows = db::list_tasks_filtered(
            &self.st.db,
            p.status.as_deref(),
            repo,
            batch_id,
            p.limit.unwrap_or(20).clamp(1, 200),
        )
        .await
        .map_err(err)?;
        if rows.is_empty() {
            return Ok("Задач нет.".into());
        }
        let now = Utc::now();
        let pre_ids: Vec<i64> = rows
            .iter()
            .filter(|t| t.status() == TaskStatus::PreReview)
            .map(|t| t.id)
            .collect();
        let reviews: std::collections::HashMap<i64, db::ReviewRow> =
            db::running_reviews(&self.st.db, &pre_ids)
                .await
                .map_err(err)?
                .into_iter()
                .map(|r| (r.task_id, r))
                .collect();
        let ci = self.ci_statuses(&rows).await;
        Ok(rows
            .iter()
            .map(|t| {
                task_line(
                    t,
                    reviews.get(&t.id),
                    ci.get(&t.id),
                    now,
                    self.st.cfg.stall_warn_min,
                )
            })
            .collect())
    }

    #[tool(
        description = "What waits for your decision right now, computed from the tasks' state: questions, reviews, \
        failed CI, failed runs. Call it at the start of a session, after your context was compacted, and before you \
        end your turn. Filter by repo and/or batch_id. Handle only tasks of your own project."
    )]
    async fn get_pending_actions(
        &self,
        Parameters(p): Parameters<GetPendingActions>,
    ) -> ToolResult {
        let repo = p.repo.as_deref().map(str::trim).filter(|r| !r.is_empty());
        let batch_id = p
            .batch_id
            .as_deref()
            .map(str::trim)
            .filter(|b| !b.is_empty());
        let rows = pending::waiting_filtered(&self.st.db, repo, batch_id)
            .await
            .map_err(err)?;
        let running = db::active_task_count_filtered(&self.st.db, repo, batch_id)
            .await
            .map_err(err)?;
        let ids: Vec<i64> = rows.iter().map(|t| t.id).collect();
        let questions: HashMap<i64, String> = db::pending_questions(&self.st.db, &ids)
            .await
            .map_err(err)?
            .into_iter()
            .collect();
        let verdicts: HashMap<i64, String> = db::pending_verdicts(&self.st.db, &ids)
            .await
            .map_err(err)?
            .into_iter()
            .collect();
        let ci = self.ci_statuses(&rows).await;
        let pending: Vec<Pending> = rows
            .iter()
            .filter_map(|t| {
                pending::classify(
                    t,
                    questions.get(&t.id).map(String::as_str),
                    verdicts.get(&t.id).map(String::as_str),
                    ci.get(&t.id),
                )
            })
            .collect();
        Ok(render_pending_actions(&pending, running, Utc::now()))
    }

    #[tool(
        description = "Wait until tasks leave queued/running/pre_review (any or all of them). Choose one way to \
        select tasks: ids, or batch_id (with or without repo), or repo alone (all its active tasks). \
        Pass known with tasks you already handled so they no longer end the wait. With MCP Tasks support it \
        runs in the background until they finish (up to a few hours) and you are told when it is done; \
        otherwise it waits a few minutes at most, then call it again. Keep timeout_sec below the client's \
        tool-call timeout. Returns each task's status line."
    )]
    async fn wait_tasks(
        &self,
        Parameters(p): Parameters<WaitTasks>,
        context: RequestContext<RoleServer>,
    ) -> ToolResult {
        // Blocking form, for clients without the Tasks extension (see call_tool).
        let (ids, all) = match wait_selection(&self.st.db, &p).await {
            Ok(Ok(v)) => v,
            Ok(Err(text)) => return Ok(text),
            Err(e) => return Err(e),
        };
        let max = Duration::from_secs(self.st.cfg.max_wait_sec);
        let timeout = p
            .timeout_sec
            .map(Duration::from_secs)
            .map_or(max, |t| t.min(max));
        match context.meta.get_progress_token() {
            Some(token) => {
                wait_with_progress(&self.st, &ids, all, timeout, token, context.peer.clone()).await
            }
            None => wait_for(&self.st, &ids, all, timeout, |_| {}).await,
        }
    }

    #[tool(
        description = "Task details: status, PR, head commit, the agent's report, changed files, \
        verification result, review history. Shows per-task resource overrides when set. Does not include the diff (see get_diff)."
    )]
    async fn get_task(&self, Parameters(p): Parameters<GetTask>) -> ToolResult {
        let t = db::get_task(&self.st.db, p.id)
            .await
            .map_err(err)?
            .ok_or_else(|| err("задача не найдена"))?;
        let reviews = db::get_reviews(&self.st.db, t.id).await.map_err(err)?;
        let questions = db::questions(&self.st.db, t.id).await.map_err(err)?;
        let active_review = (t.status() == TaskStatus::PreReview)
            .then(|| reviews.iter().find(|r| r.status == "running"))
            .flatten();
        let mut s = String::new();
        let _ = writeln!(s, "#{} {} — {}", t.id, t.title, t.status);
        if let Some(b) = &t.batch_id {
            let _ = writeln!(s, "Группа: {b}");
        }
        if t.status() == TaskStatus::Resolved
            && let Some(res) = &t.resolution
        {
            let _ = writeln!(
                s,
                "Итог: {}",
                db::resolution_text(
                    res,
                    t.resolution_note.as_deref(),
                    t.resolution_commit.as_deref()
                )
            );
        }
        if let Some(r) = &t.failure_reason {
            let _ = writeln!(s, "Причина: {r}");
        }
        if let Some(note) = &t.review_note {
            let _ = writeln!(s, "{note}");
        }
        if t.status() == TaskStatus::NeedsInput
            && let Some(q) = questions.iter().rev().find(|q| q.answer.is_none())
        {
            let _ = writeln!(s, "Вопрос агента (итерация {}):", q.iteration);
            let _ = writeln!(s, "{}", fenced_block(q.question.trim()));
            if let Some(note) = &q.reviewer_note {
                let _ = writeln!(s, "Ревьюер: {note}");
            }
        }
        let _ = writeln!(
            s,
            "Репозиторий {} · ветка {} → {} · итерация {}",
            t.repo, t.branch, t.base_branch, t.iteration
        );
        if let Some(line) = model_key_effort_line(
            t.model.as_deref(),
            t.key_name.as_deref(),
            t.effort.as_deref(),
        ) {
            let _ = writeln!(s, "{line}");
        }
        if t.memory_request_mb.is_some() || t.cpus_request.is_some() {
            let sb = match &t.sandbox {
                Some(name) => catalog::sandbox(&self.st.db, name).await.map_err(err)?,
                None => None,
            };
            let memory = t
                .memory_request_mb
                .or_else(|| sb.as_ref().map(|s| s.memory_mb as i64));
            let cpus = t.cpus_request.or_else(|| sb.as_ref().map(|s| s.cpus));
            match (memory, cpus) {
                (Some(m), Some(c)) => {
                    let _ = writeln!(s, "ресурсы: {m} МБ, {c} CPU (задано задачей)");
                }
                (Some(m), None) => {
                    let _ = writeln!(s, "ресурсы: {m} МБ (задано задачей)");
                }
                (None, Some(c)) => {
                    let _ = writeln!(s, "ресурсы: {c} CPU (задано задачей)");
                }
                (None, None) => {}
            }
        }
        if let Some(w) = &t.worker {
            let _ = writeln!(s, "Воркер {w}, попытка {}", t.attempt);
        }
        if let Some(r) = active_review
            && let Some(w) = &r.worker
        {
            let _ = writeln!(s, "Ревьюер {w}, попытка {}", r.attempt);
        }
        if let Some(url) = &t.pr_url {
            let _ = writeln!(s, "PR: {url}");
        }
        if let Some(sha) = &t.head_sha {
            let _ = writeln!(s, "Head: {sha}");
        }
        if let Some(sha) = &t.merge_sha {
            let _ = writeln!(s, "Merge commit: {sha}");
        }
        if matches!(
            t.status(),
            TaskStatus::Review | TaskStatus::PreReview | TaskStatus::Merged
        ) && let Some(sha) = &t.head_sha
        {
            match self.st.gh.ci_status(&t.repo, sha).await {
                Ok(ci) => {
                    let (logs, log_hint) = if ci.overall == CiOverall::Failure {
                        self.st.gh.failed_job_logs(&t.repo, &ci).await
                    } else {
                        (Vec::new(), None)
                    };
                    let _ = writeln!(s, "CI: {}", ci.label());
                    for c in ci
                        .checks
                        .iter()
                        .filter(|c| c.state == "failure" || c.state == "pending")
                    {
                        let mark = if c.state == "failure" { "✗" } else { "…" };
                        match &c.url {
                            Some(url) => {
                                let _ = writeln!(s, "  {mark} {} — {url}", c.name);
                            }
                            None => {
                                let _ = writeln!(s, "  {mark} {}", c.name);
                            }
                        }
                    }
                    if let Some(hint) = log_hint {
                        let _ = writeln!(s, "  логи недоступны: {hint}");
                    }
                    for log in logs {
                        let _ = writeln!(s, "\n### Лог CI: {}\n```\n{}\n```", log.name, log.text);
                    }
                }
                Err(e) => {
                    let _ = writeln!(s, "CI: неизвестно ({e})");
                }
            }
        }
        let now = Utc::now();
        let current = if t.status() == TaskStatus::Running {
            t.activity
                .as_ref()
                .map(|a| (&a.0, t.memory_mb.map(i64::from), t.memory_peak_mb))
        } else {
            active_review.and_then(|r| r.activity.as_ref().map(|a| (&a.0, None, r.memory_peak_mb)))
        };
        if let Some((a, reserved, memory_peak_mb)) = current {
            s.push_str("\nСейчас: ");
            let _ = write!(s, "{}", a.phase);
            if let Some(l) = &a.last_line {
                let _ = write!(s, " · {}", l.trim());
            }
            let _ = write!(
                s,
                " · шаг {} · {} токенов",
                a.steps,
                fmt_tokens(activity_tokens(a))
            );
            s.push_str(&activity_usage_suffix(a));
            if let Some(idle) = activity_idle_sec(a, now) {
                let _ = write!(s, " · {idle} с назад");
            }
            if let Some(reserved) = reserved {
                let _ = write!(
                    s,
                    " · {}",
                    memory_used_reserved(a.memory_used_mb.map(|v| v as i64), reserved)
                );
                if let Some(peak) = a.memory_peak_mb.map(|v| v as i64).or(memory_peak_mb) {
                    let _ = write!(s, ", пик {peak} МБ");
                }
            } else {
                if let Some(used) = a.memory_used_mb {
                    let _ = write!(s, " · используется {used} МБ");
                }
                if let Some(peak) = memory_peak_mb.or(a.memory_peak_mb.map(|v| v as i64)) {
                    let _ = write!(s, ", пик {peak} МБ");
                }
            }
            s.push('\n');
            if let Some(warn) = stall_warning(a, now, self.st.cfg.stall_warn_min) {
                let _ = writeln!(s, "⚠ {warn}");
            }
            if p.include_log && !a.tail.is_empty() {
                let _ = writeln!(
                    s,
                    "\n### Лог агента (сейчас)\n```\n{}\n```",
                    a.tail.join("\n")
                );
            }
        }
        let currency = ui::currency(&self.st.db, &self.st.cfg.currency)
            .await
            .map_err(err)?;
        let usage = db::task_usage(&self.st.db, t.id).await.map_err(err)?;
        if usage.runs > 0 {
            let _ = writeln!(
                s,
                "Затраты по задаче: {} · {} · прогонов {}",
                fmt_cost(usage.cost_usd(), &currency),
                totals_split(&usage),
                usage.runs
            );
        }
        if let Some(r) = &t.report {
            s.push('\n');
            let api_format = match t.key_id {
                Some(id) => catalog::key(&self.st.db, id)
                    .await
                    .map_err(err)?
                    .map(|k| k.api_format),
                None => None,
            };
            s.push_str(&report_markdown(&t, &r.0, &currency, api_format.as_deref()));
            if let Some(e) = &r.0.error {
                let _ = writeln!(s, "\nОшибка: {e}");
            }
            if p.include_log {
                let _ = writeln!(
                    s,
                    "\n### Лог агента (хвост)\n```\n{}\n```",
                    tail_lines(&r.0.agent_log_tail, 80)
                );
            }
        } else if t.iteration == 1 {
            let _ = writeln!(s, "\nПостановка:\n{}", t.spec.trim());
        }
        for r in reviews {
            if r.kind == "answer" {
                let model = r.model.as_deref().unwrap_or("—");
                let _ = writeln!(
                    s,
                    "\n### Ответ на вопрос, итерация {} · {} · {model}",
                    r.iteration, r.status
                );
                if let Some(a) = &r.answer {
                    if a.0.answered {
                        let _ = writeln!(s, "{}", a.0.answer.trim());
                    } else {
                        let _ = writeln!(s, "{}", a.0.reason.trim());
                    }
                } else if let Some(summary) = &r.summary {
                    let _ = writeln!(s, "{summary}");
                }
                continue;
            }
            let model_key = task_model_key(r.model.as_deref(), r.key_name.as_deref())
                .map(|mk| format!(" · {mk}"))
                .unwrap_or_default();
            let engine = if r.engine.as_deref() == Some("builtin") {
                " · встроенный"
            } else {
                ""
            };
            let timing = review_timing(r.created_at, r.started_at, r.finished_at);
            let _ = writeln!(
                s,
                "\n### Пред-ревью, итерация {} · {}{model_key}{engine}{timing}",
                r.iteration,
                r.verdict.as_deref().unwrap_or(&r.status)
            );
            if let Some(summary) = r.summary {
                let _ = writeln!(s, "{summary}");
            }
            s.push_str(&crate::review::format_findings(&r.findings.0));
        }
        let feedback = db::feedback(&self.st.db, t.id).await.map_err(err)?;
        if !feedback.is_empty() {
            s.push_str("\n### Замечания ревью\n");
            for f in feedback {
                let _ = writeln!(s, "- после итерации {}: {}", f.iteration, f.feedback.trim());
            }
        }
        let answered: Vec<_> = questions.iter().filter(|q| q.answer.is_some()).collect();
        if !answered.is_empty() {
            s.push_str("\n### Вопросы и ответы\n");
            for q in answered {
                let by = q
                    .answered_by
                    .as_deref()
                    .map(|b| format!(" ({b})"))
                    .unwrap_or_default();
                let _ = writeln!(
                    s,
                    "\n**Вопрос (итерация {})**\n{}\n\n**Ответ{}:** {}",
                    q.iteration,
                    fenced_block(q.question.trim()),
                    by,
                    q.answer.as_deref().unwrap_or("").trim()
                );
            }
        }
        let events = db::events(&self.st.db, t.id, 8).await.map_err(err)?;
        s.push_str("\n### События\n");
        for e in events {
            let _ = writeln!(s, "- {} {}", e.at.format("%m-%d %H:%M:%S"), e.message);
        }
        Ok(s)
    }

    #[tool(
        description = "The task's diff against its base branch (whole PR, all iterations). \
        Filter by path prefix and keep max_bytes small to save context."
    )]
    async fn get_diff(&self, Parameters(p): Parameters<GetDiff>) -> ToolResult {
        let diff = db::get_diff(&self.st.db, p.id)
            .await
            .map_err(err)?
            .ok_or_else(|| err("диффа нет"))?;
        let diff = match &p.path {
            Some(prefix) => filter_diff(&diff, prefix),
            None => diff,
        };
        if diff.is_empty() {
            return Ok("Пусто: нет изменений по этому пути.".into());
        }
        let max = p.max_bytes.unwrap_or(40_000).max(1000);
        if diff.len() <= max {
            return Ok(diff);
        }
        let mut cut = max;
        while !diff.is_char_boundary(cut) {
            cut -= 1;
        }
        Ok(format!(
            "{}\n\n… обрезано: показано {cut} из {} байт. Сузь path.",
            &diff[..cut],
            diff.len()
        ))
    }

    #[tool(
        description = "Answer the question of a task in needs_input (see get_task). The task continues \
        with a new iteration on the same branch. Answer the question and decide the options it lists; \
        do not change the task's scope here."
    )]
    async fn answer_task(&self, Parameters(p): Parameters<AnswerTask>) -> ToolResult {
        let answer = p.answer.trim();
        if answer.is_empty() {
            return Err(err("ответ пуст"));
        }
        match db::answer_question(&self.st.db, p.id, answer, "orchestrator")
            .await
            .map_err(err)?
        {
            Some(it) => {
                self.st.queued.notify_waiters();
                Ok(format!("#{} снова в очереди, итерация {it}.", p.id))
            }
            None => Err(err("задача не ждёт ответа (нужен статус needs_input)")),
        }
    }

    #[tool(
        description = "Send the task back to an agent with review feedback. Works for tasks in review or \
        failed. The agent continues on the same branch, the PR gets updated."
    )]
    async fn request_changes(&self, Parameters(p): Parameters<RequestChanges>) -> ToolResult {
        if p.feedback.trim().is_empty() {
            return Err(err("feedback пуст"));
        }
        match db::request_changes(&self.st.db, p.id, &p.feedback)
            .await
            .map_err(err)?
        {
            Some(it) => {
                self.st.queued.notify_waiters();
                Ok(format!("#{} снова в очереди, итерация {it}.", p.id))
            }
            None => Err(err(
                "доработку можно запросить только для задачи в review или failed",
            )),
        }
    }

    #[tool(
        description = "Merge the task's PR into its base branch. Only you decide this. \
        Pass the head sha you reviewed so nothing unreviewed gets merged."
    )]
    async fn merge_task(&self, Parameters(p): Parameters<MergeTask>) -> ToolResult {
        let (sha, ci_unknown) = self
            .st
            .merge(
                p.id,
                p.sha.as_deref(),
                p.method.as_deref().unwrap_or("squash"),
                p.force.unwrap_or(false),
            )
            .await
            .map_err(err)?;
        let mut out = format!("#{} смержена, коммит {sha}.", p.id);
        if ci_unknown {
            out.push_str("\nCI неизвестно, мерж без проверки CI");
        }
        Ok(out)
    }

    #[tool(
        description = "Cancel a task: stops the agent if it is running and closes the PR if there is one."
    )]
    async fn cancel_task(&self, Parameters(p): Parameters<CancelTask>) -> ToolResult {
        let reason = p.reason.unwrap_or_else(|| "отменено оркестратором".into());
        self.st.cancel(p.id, &reason).await.map_err(err)?;
        Ok(format!("#{} отменена.", p.id))
    }

    #[tool(
        description = "Close a finished task without merging its PR: `integrated` (you used the result in your own commit), `superseded` (replaced by another solution), `rejected` (the result is not usable). Use it instead of cancel_task when the agent finished its work; also for failed tasks that will not be repeated. Works on a cancelled task too, to correct the record."
    )]
    async fn resolve_task(&self, Parameters(p): Parameters<ResolveTask>) -> ToolResult {
        let note = p.note.as_deref().map(str::trim).filter(|n| !n.is_empty());
        let commit = p.commit.as_deref();
        crate::service::validate_resolution(&p.resolution, commit, note).map_err(err)?;
        let warning = self
            .st
            .resolve(
                p.id,
                &p.resolution,
                note,
                commit,
                p.close_pr.unwrap_or(true),
            )
            .await
            .map_err(err)?;
        let mut out = format!(
            "#{} закрыта: {}.",
            p.id,
            db::resolution_text(&p.resolution, note, commit)
        );
        if let Some(w) = warning {
            let _ = write!(out, "\nGitHub: {w}");
        }
        Ok(out)
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for ClusterMcp {
    /// `wait_tasks` becomes an MCP background task for clients that support the
    /// Tasks extension: the client polls it with short `tasks/get` requests (no
    /// proxy timeout applies) and is told when it completes. Everything else, and
    /// clients without the extension, go through the tool router as usual.
    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let background = request.name == "wait_tasks"
            && context
                .client_capabilities()
                .is_some_and(|c| c.supports_tasks());
        if !background {
            let tool = request.name.to_string();
            let args = request.arguments.clone().unwrap_or_default();
            let skip = footer_skip_ids_for(&self.st, &tool, &args).await;
            let tcc = ToolCallContext::new(self, request, context);
            let response = self.tool_router.call(tcc).await?;
            return Ok(match response {
                CallToolResponse::Complete(result) => {
                    CallToolResponse::Complete(add_footer(&self.st, &tool, &skip, result).await)
                }
                other => other,
            });
        }
        let p: WaitTasks = serde_json::from_value(serde_json::Value::Object(
            request.arguments.unwrap_or_default(),
        ))
        .map_err(|e| ErrorData::invalid_params(e.to_string(), None))?;
        let (ids, all) = match wait_selection(&self.st.db, &p).await {
            Ok(Ok(v)) => v,
            Ok(Err(text)) => {
                let result = CallToolResult::success(vec![ContentBlock::text(text)]);
                return Ok(CallToolResponse::Complete(
                    add_footer(&self.st, "wait_tasks", &[], result).await,
                ));
            }
            Err(e) => return Ok(CallToolResult::error(vec![ContentBlock::text(e)]).into()),
        };
        let max = Duration::from_secs(self.st.cfg.max_task_wait_min * 60);
        let timeout = p
            .timeout_sec
            .map(Duration::from_secs)
            .map_or(max, |t| t.min(max));
        let st = self.st.clone();
        let footer_ids = ids.clone();
        let log_ids = ids.clone();
        let options = TaskOptions::new()
            // Kept a while after the wait ends, so the client can still fetch the result.
            .with_ttl_ms((timeout + Duration::from_secs(1800)).as_millis() as u64)
            .with_poll_interval_ms(5000)
            .with_status_message("ждём задачи кластера");
        let task = self.st.mcp_tasks.spawn(options, move |ctx| {
            Box::pin(async move {
                tokio::select! {
                    _ = ctx.cancelled() => Err(TaskExit::Cancelled),
                    r = wait_for(&st, &ids, all, timeout, |m| ctx.set_status_message(m)) => Ok(match r {
                        Ok(text) => add_footer(
                            &st,
                            "wait_tasks",
                            &footer_ids,
                            CallToolResult::success(vec![ContentBlock::text(text)]),
                        ).await,
                        Err(e) => CallToolResult::error(vec![ContentBlock::text(e)]),
                    }),
                }
            })
        });
        tracing::info!(task_id = %task.task_id, ?log_ids, "wait_tasks running as an MCP task");
        Ok(CallToolResponse::Task(CreateTaskResult::new(task)))
    }

    async fn get_task(
        &self,
        request: GetTaskParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<GetTaskResult, ErrorData> {
        Ok(GetTaskResult::new(
            self.st.mcp_tasks.get_task(&request.task_id)?,
        ))
    }

    async fn update_task(
        &self,
        request: UpdateTaskParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<(), ErrorData> {
        self.st
            .mcp_tasks
            .update_task(&request.task_id, request.input_responses)
    }

    async fn cancel_task(
        &self,
        request: CancelTaskParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<(), ErrorData> {
        self.st.mcp_tasks.cancel_task(&request.task_id)
    }

    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_tasks()
                .build(),
        )
        .with_server_info(Implementation::new("ai-cluster", env!("CARGO_PKG_VERSION")))
        .with_instructions(self.instructions.clone())
    }
}

/// How `wait_tasks` picks its tasks.
#[derive(Debug, Clone, PartialEq, Eq)]
enum WaitSelect {
    Ids(Vec<i64>),
    Batch {
        batch_id: String,
        repo: Option<String>,
    },
    Repo(String),
}

/// Picks exactly one selection way for `wait_tasks` and validates `until`.
/// `batch_id` may be combined with `repo`; `repo` alone selects all active
/// tasks of the repository.
fn wait_args(p: &WaitTasks) -> Result<(WaitSelect, bool), String> {
    let repo = p
        .repo
        .as_deref()
        .map(str::trim)
        .filter(|r| !r.is_empty())
        .map(str::to_string);
    let batch_id = p
        .batch_id
        .as_deref()
        .map(str::trim)
        .filter(|b| !b.is_empty())
        .map(str::to_string);
    let ids = p.ids.clone().filter(|ids| !ids.is_empty());
    let select = match (ids, batch_id, repo) {
        (Some(ids), None, None) => WaitSelect::Ids(ids),
        (None, Some(batch_id), repo) => WaitSelect::Batch { batch_id, repo },
        (None, None, Some(repo)) => WaitSelect::Repo(repo),
        (None, None, None) => {
            return Err(err(
                "выбери одно: ids, или batch_id (с repo или без), или repo без остальных",
            ));
        }
        (Some(_), b, r) => {
            let mut ways = vec!["ids"];
            if b.is_some() {
                ways.push("batch_id");
            }
            if r.is_some() {
                ways.push("repo");
            }
            return Err(err(format!(
                "несколько способов выбора сразу ({}): выбери одно — ids, batch_id (с repo или без) или repo без остальных",
                ways.join(", ")
            )));
        }
    };
    let all = match p.until.as_deref() {
        None | Some("any") => false,
        Some("all") => true,
        Some(o) => return Err(err(format!("until: any или all, а не {o}"))),
    };
    Ok((select, all))
}

/// Result of resolving the `wait_tasks` selection: tasks to wait for, or an
/// answer to return at once.
#[derive(Debug, PartialEq, Eq)]
enum WaitPlan {
    Wait(Vec<i64>),
    Answer(String),
}

/// Pure part of the `wait_tasks` selection rules.
fn plan_wait(
    select: &WaitSelect,
    ids: Vec<i64>,
    known: &[i64],
    statuses: &[(i64, String)],
) -> Result<WaitPlan, String> {
    let active = |id: i64| {
        statuses
            .iter()
            .find(|(sid, _)| *sid == id)
            .is_some_and(|(_, s)| TaskStatus::parse(s).is_some_and(TaskStatus::is_active))
    };
    if ids.is_empty() {
        return match select {
            WaitSelect::Batch { batch_id, .. } => {
                Err(err(format!("в группе {batch_id} нет задач")))
            }
            WaitSelect::Repo(_) => Ok(WaitPlan::Answer("Активных задач нет.".to_string())),
            WaitSelect::Ids(_) => Err(err("ids пуст")),
        };
    }
    let selected: Vec<i64> = ids
        .into_iter()
        .filter(|id| !known.contains(id) || active(*id))
        .collect();
    if selected.is_empty() {
        return Ok(WaitPlan::Answer(
            "Новых завершённых задач нет, активных тоже нет.".to_string(),
        ));
    }
    Ok(WaitPlan::Wait(selected))
}

/// Resolves the selection of `wait_tasks` against the database. Shared by the
/// blocking and the background forms.
async fn wait_selection(
    db: &db::Db,
    p: &WaitTasks,
) -> Result<Result<(Vec<i64>, bool), String>, String> {
    let (select, all) = wait_args(p)?;
    let ids = match &select {
        WaitSelect::Ids(ids) => ids.clone(),
        WaitSelect::Batch { batch_id, repo } => {
            db::batch_task_ids(db, batch_id, repo.as_deref(), 100)
                .await
                .map_err(err)?
        }
        WaitSelect::Repo(repo) => db::active_repo_task_ids(db, repo, 100).await.map_err(err)?,
    };
    let statuses = if ids.is_empty() {
        Vec::new()
    } else {
        db::statuses(db, &ids).await.map_err(err)?
    };
    let known = p.known.as_deref().unwrap_or_default();
    match plan_wait(&select, ids, known, &statuses) {
        Ok(WaitPlan::Wait(ids)) => Ok(Ok((ids, all))),
        Ok(WaitPlan::Answer(text)) => Ok(Err(text)),
        Err(e) => Err(e),
    }
}

const PROGRESS_HEARTBEAT: Duration = Duration::from_secs(20);
const PROGRESS_SEND_TIMEOUT: Duration = Duration::from_secs(5);
const PROGRESS_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, Copy)]
struct ProgressTiming {
    heartbeat: Duration,
    send_timeout: Duration,
    shutdown_timeout: Duration,
}

impl Default for ProgressTiming {
    fn default() -> Self {
        Self {
            heartbeat: PROGRESS_HEARTBEAT,
            send_timeout: PROGRESS_SEND_TIMEOUT,
            shutdown_timeout: PROGRESS_SHUTDOWN_TIMEOUT,
        }
    }
}

struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl AbortOnDrop {
    async fn finish(mut self, timeout: Duration) {
        if tokio::time::timeout(timeout, &mut self.0).await.is_err() {
            self.0.abort();
            let _ = tokio::time::timeout(timeout, &mut self.0).await;
        }
    }
}

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Blocking wait that reports the same summary as the Tasks path via MCP
/// progress notifications, with a heartbeat while the summary is unchanged.
async fn wait_with_progress(
    st: &AppState,
    ids: &[i64],
    all: bool,
    timeout: Duration,
    token: ProgressToken,
    peer: Peer<RoleServer>,
) -> ToolResult {
    wait_with_progress_core(
        |tx| {
            wait_for(st, ids, all, timeout, move |m| {
                let _ = tx.send(m.to_string());
            })
        },
        token,
        ProgressTiming::default(),
        move |param| {
            let peer = peer.clone();
            async move {
                let _ = peer.notify_progress(param).await;
            }
        },
    )
    .await
}

async fn wait_with_progress_core<M, W, S, Fut>(
    make_wait: M,
    token: ProgressToken,
    timing: ProgressTiming,
    notify: S,
) -> ToolResult
where
    M: FnOnce(tokio::sync::mpsc::UnboundedSender<String>) -> W,
    W: Future<Output = ToolResult>,
    S: FnMut(ProgressNotificationParam) -> Fut + Send + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    let forward = AbortOnDrop(tokio::spawn(forward_progress(rx, token, timing, notify)));
    let mut wait = Box::pin(make_wait(tx));
    let result = (&mut wait).await;
    drop(wait);
    forward.finish(timing.shutdown_timeout).await;
    result
}

async fn forward_progress<S, Fut>(
    mut rx: tokio::sync::mpsc::UnboundedReceiver<String>,
    token: ProgressToken,
    timing: ProgressTiming,
    mut notify: S,
) where
    S: FnMut(ProgressNotificationParam) -> Fut + Send + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    let mut progress = 0.0;
    let mut last: Option<String> = None;
    let mut next_heartbeat = tokio::time::Instant::now() + timing.heartbeat;
    loop {
        let message = match &last {
            Some(previous) => {
                let sleep = tokio::time::sleep_until(next_heartbeat);
                tokio::pin!(sleep);
                tokio::select! {
                    biased;
                    msg = rx.recv() => match msg {
                        Some(message) => {
                            next_heartbeat = tokio::time::Instant::now() + timing.heartbeat;
                            message
                        }
                        None => break,
                    },
                    _ = &mut sleep => {
                        next_heartbeat += timing.heartbeat;
                        previous.clone()
                    }
                }
            }
            None => match rx.recv().await {
                Some(message) => {
                    next_heartbeat = tokio::time::Instant::now() + timing.heartbeat;
                    message
                }
                None => break,
            },
        };
        progress += 1.0;
        last = Some(message.clone());
        let notification =
            ProgressNotificationParam::new(token.clone(), progress).with_message(message);
        let _ = tokio::time::timeout(timing.send_timeout, notify(notification)).await;
    }
}

/// Waits until any/all of `ids` stop being active or `timeout` passes, then
/// describes them. `progress` gets a one-line summary whenever it changes.
async fn wait_for(
    st: &AppState,
    ids: &[i64],
    all: bool,
    timeout: Duration,
    progress: impl Fn(&str),
) -> ToolResult {
    let deadline = tokio::time::Instant::now() + timeout;
    let mut last = String::new();
    loop {
        let rows = db::statuses(&st.db, ids).await.map_err(err)?;
        if rows.len() != ids.len() {
            let missing: Vec<_> = ids
                .iter()
                .filter(|i| !rows.iter().any(|(r, _)| r == *i))
                .collect();
            return Err(err(format!("нет задач {missing:?}")));
        }
        let done = rows
            .iter()
            .filter(|(_, s)| !TaskStatus::parse(s).is_some_and(TaskStatus::is_active))
            .count();
        let summary: Vec<String> = rows.iter().map(|(id, s)| format!("#{id} {s}")).collect();
        let summary = summary.join(" · ");
        if summary != last {
            progress(&summary);
            last = summary;
        }
        let finished = if all { done == rows.len() } else { done > 0 };
        if finished || tokio::time::Instant::now() >= deadline {
            let mut s = String::new();
            if !finished {
                s.push_str("Время ожидания вышло, задачи ещё в работе.\n");
            }
            for id in ids {
                match db::get_task(&st.db, *id).await.map_err(err)? {
                    Some(t) => {
                        let review = if t.status() == TaskStatus::PreReview {
                            db::running_reviews(&st.db, &[t.id])
                                .await
                                .map_err(err)?
                                .into_iter()
                                .next()
                        } else {
                            None
                        };
                        s.push_str(&task_line(
                            &t,
                            review.as_ref(),
                            None,
                            Utc::now(),
                            st.cfg.stall_warn_min,
                        ));
                    }
                    None => {
                        let _ = writeln!(s, "#{id}: нет такой задачи");
                    }
                }
            }
            return Ok(s);
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

fn fmt_wait(secs: i64) -> String {
    let secs = secs.max(0);
    if secs < 60 {
        format!("{secs} с")
    } else {
        format!("{} мин", secs / 60)
    }
}

fn review_timing(
    created_at: chrono::DateTime<chrono::Utc>,
    started_at: Option<chrono::DateTime<chrono::Utc>>,
    finished_at: Option<chrono::DateTime<chrono::Utc>>,
) -> String {
    let Some(st) = started_at else {
        return match finished_at {
            Some(f) => format!(
                " · не запускалось, ждало {}",
                fmt_wait((f - created_at).num_seconds())
            ),
            None => String::new(),
        };
    };
    let waited = fmt_wait((st - created_at).num_seconds());
    match finished_at {
        Some(f) => format!(
            " · ждало {waited}, шло {}",
            fmt_wait((f - st).num_seconds())
        ),
        None => format!(" · ждало {waited}"),
    }
}

fn render_pending_actions(items: &[Pending], running: i64, now: DateTime<Utc>) -> String {
    if items.is_empty() {
        return format!("Решений не требуется. В работе: {running}.");
    }
    let mut s = format!("Требуют решения: {} · в работе: {}\n", items.len(), running);
    for item in items {
        let _ = write!(
            s,
            "#{} {} · ждёт {} · {}",
            item.task_id,
            item.action,
            pending::wait_text(item.since, now),
            item.repo
        );
        if let Some(pr) = item.pr {
            let _ = write!(s, " · PR #{pr}");
        }
        if let Some(sha) = &item.head_sha {
            let short: String = sha.chars().take(7).collect();
            let _ = write!(s, " · head {short}");
        }
        let _ = writeln!(s, " · {} — {}", item.reason, item.title);
    }
    let actions: Vec<&str> = [
        ("answer_question", "answer_question → answer_task"),
        (
            "manual_review",
            "manual_review → get_task, get_diff, затем merge_task, request_changes или resolve_task (PR не нужен)",
        ),
        ("merge", "merge → merge_task"),
        (
            "resolve_ci_failure",
            "resolve_ci_failure → get_task, затем request_changes",
        ),
        (
            "decide_failed",
            "decide_failed → request_changes (повторить) или resolve_task (закрыть)",
        ),
    ]
    .into_iter()
    .filter(|(action, _)| items.iter().any(|i| i.action == *action))
    .map(|(_, help)| help)
    .collect();
    if !actions.is_empty() {
        s.push('\n');
        s.push_str(&actions.join("; "));
    }
    s
}

const FOOTER_TOOLS: &[&str] = &[
    "cluster_status",
    "list_tasks",
    "submit_task",
    "wait_tasks",
    "answer_task",
    "request_changes",
    "merge_task",
    "cancel_task",
    "resolve_task",
];

fn footer_skip_ids(tool: &str, args: &serde_json::Map<String, serde_json::Value>) -> Vec<i64> {
    if tool == "wait_tasks" {
        let p: WaitTasks = match serde_json::from_value(serde_json::Value::Object(args.clone())) {
            Ok(p) => p,
            Err(_) => return Vec::new(),
        };
        return match wait_args(&p) {
            Ok((WaitSelect::Ids(ids), _)) => ids,
            _ => Vec::new(),
        };
    }
    args.get("id")
        .and_then(serde_json::Value::as_i64)
        .into_iter()
        .collect()
}

/// The ids of the final `wait_tasks` selection for the reminder footer. Async
/// because resolving a batch or repository selection needs the database.
async fn footer_skip_ids_for(
    st: &AppState,
    tool: &str,
    args: &serde_json::Map<String, serde_json::Value>,
) -> Vec<i64> {
    if tool != "wait_tasks" {
        return footer_skip_ids(tool, args);
    }
    let p: WaitTasks = match serde_json::from_value(serde_json::Value::Object(args.clone())) {
        Ok(p) => p,
        Err(_) => return Vec::new(),
    };
    let needs_db =
        p.ids.as_ref().is_none_or(Vec::is_empty) || p.known.as_ref().is_some_and(|k| !k.is_empty());
    if !needs_db {
        return footer_skip_ids(tool, args);
    }
    match wait_selection(&st.db, &p).await {
        Ok(Ok((ids, _))) => ids,
        _ => Vec::new(),
    }
}

async fn add_footer(
    st: &AppState,
    tool: &str,
    skip: &[i64],
    mut result: CallToolResult,
) -> CallToolResult {
    if !FOOTER_TOOLS.contains(&tool) || result.is_error == Some(true) {
        return result;
    }
    let tasks = match pending::waiting(&st.db, None).await {
        Ok(tasks) => tasks,
        Err(e) => {
            tracing::warn!("pending footer: {e}");
            return result;
        }
    };
    if let Some(line) = pending::footer(&tasks, skip, Utc::now()) {
        result.content.push(ContentBlock::text(line));
    }
    result
}

fn task_model_key(model: Option<&str>, key_name: Option<&str>) -> Option<String> {
    match (model, key_name) {
        (Some(m), Some(k)) => Some(format!("{m} @ {k}")),
        (Some(m), None) => Some(m.to_string()),
        (None, Some(k)) => Some(format!("ключ {k}")),
        (None, None) => None,
    }
}

fn model_key_effort_line(
    model: Option<&str>,
    key_name: Option<&str>,
    effort: Option<&str>,
) -> Option<String> {
    let mut parts = Vec::new();
    if let Some(m) = model {
        parts.push(format!("Модель: {m}"));
    }
    if let Some(k) = key_name {
        parts.push(format!("ключ {k}"));
    }
    if let Some(e) = effort {
        parts.push(format!("effort {e}"));
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

fn task_line(
    t: &TaskRow,
    review: Option<&db::ReviewRow>,
    ci: Option<&CiStatus>,
    now: chrono::DateTime<Utc>,
    stall_warn_min: u64,
) -> String {
    let mut s = format!("#{} [{}] {}", t.id, t.status, t.title);
    if let Some(w) = &t.worker
        && t.status() == TaskStatus::Running
    {
        if let Some(mk) = task_model_key(t.model.as_deref(), t.key_name.as_deref()) {
            let _ = write!(s, " · {mk}");
        }
        let _ = write!(s, " · {w}");
        s.push_str(&task_memory_suffix(t));
        if let Some(a) = &t.activity {
            s.push_str(&activity_suffix(&a.0, now, stall_warn_min));
        }
    }
    if t.status() == TaskStatus::PreReview
        && let Some(r) = review
    {
        if let Some(mk) = task_model_key(r.model.as_deref(), r.key_name.as_deref()) {
            let _ = write!(s, " · {mk}");
        }
        if let Some(w) = &r.worker {
            let _ = write!(s, " · {w}");
        }
        if let Some(a) = &r.activity {
            s.push_str(&activity_suffix(&a.0, now, stall_warn_min));
        }
    }
    if t.status() == TaskStatus::NeedsInput {
        s.push_str(" · вопрос");
    }
    if t.iteration > 1 {
        let _ = write!(s, " · итерация {}", t.iteration);
    }
    if let Some(w) = &t.pinned_worker
        && t.status() == TaskStatus::Queued
    {
        let _ = write!(s, " · ждёт {w}");
    }
    if let Some(v) = t.report.as_ref().and_then(|r| r.0.verify.as_ref())
        && t.status() == TaskStatus::Review
    {
        s.push_str(if v.passed {
            " · проверка ✓"
        } else {
            " · проверка ✗"
        });
    }
    if t.status() == TaskStatus::Review
        && let Some(ci) = ci
    {
        let mark = match ci.overall {
            CiOverall::Success => "✓",
            CiOverall::Failure => "✗",
            CiOverall::Pending => "…",
            _ => "",
        };
        if !mark.is_empty() {
            let _ = write!(s, " · CI {mark}");
        }
    }
    if let Some(r) = &t.failure_reason {
        let _ = write!(s, " · {r}");
    }
    s.push('\n');
    s
}

fn model_capacity_line(
    sb: &catalog::Sandbox,
    m: &str,
    cap: &HashMap<String, catalog::ModelCapacity>,
) -> String {
    let c = cap.get(m).cloned().unwrap_or_default();
    let mark = if m == sb.default_model {
        " (по умолчанию)"
    } else {
        ""
    };
    if c.keys == 0 {
        format!("  {m}{mark}: нет включённых ключей, задачи не запустятся")
    } else {
        format!(
            "  {m}{mark}: занято {}/{} слотов ключей, в очереди {}",
            c.busy, c.slots, c.queued
        )
    }
}

fn ago_text(secs: i64) -> String {
    let secs = secs.max(0);
    if secs < 60 {
        format!("{secs} с назад")
    } else if secs < 3600 {
        format!("{} мин назад", secs / 60)
    } else if secs < 86400 {
        format!("{} ч назад", secs / 3600)
    } else {
        format!("{} дн назад", secs / 86400)
    }
}

/// Renders `get_sandbox` from plain catalog data, without touching the database.
fn render_sandbox(
    sb: &catalog::Sandbox,
    cap: &HashMap<String, catalog::ModelCapacity>,
    builds: &[catalog::BuildRow],
    now: chrono::DateTime<Utc>,
) -> String {
    let mut s = String::new();
    let _ = writeln!(
        s,
        "Песочница {} ({})",
        sb.name,
        if sb.enabled {
            "включена"
        } else {
            "выключена"
        }
    );
    if !sb.description.is_empty() {
        let _ = writeln!(s, "описание: {}", sb.description);
    }
    let _ = writeln!(
        s,
        "образ: {}",
        if sb.image.is_empty() {
            "образ из скрипта".to_string()
        } else {
            sb.image.clone()
        }
    );
    let _ = writeln!(s, "ресурсы агента: {} МБ, {} CPU", sb.memory_mb, sb.cpus);
    let _ = writeln!(
        s,
        "модель по умолчанию: {}",
        if sb.default_model.is_empty() {
            "—"
        } else {
            &sb.default_model
        }
    );
    let _ = writeln!(s, "модели:");
    for m in &sb.models {
        let _ = writeln!(s, "{}", model_capacity_line(sb, m, cap));
    }
    if !sb.instructions.trim().is_empty() {
        let _ = writeln!(s, "инструкции:\n{}", fenced_block(&sb.instructions));
    }
    if !sb.review_checklist.trim().is_empty() {
        let _ = writeln!(s, "чек-лист ревью:\n{}", fenced_block(&sb.review_checklist));
    }
    let _ = writeln!(s, "скрипт установки:\n{}", fenced_block(&sb.setup_script));

    let mine: Vec<&catalog::BuildRow> = builds.iter().filter(|b| b.sandbox == sb.name).collect();
    if mine.is_empty() {
        let _ = writeln!(s, "сборки: воркеры ещё не присылали отчёт");
    } else {
        let _ = writeln!(s, "сборки:");
        for b in mine {
            let state = match b.state.as_str() {
                "ready" => "готов",
                "building" => "собирается",
                _ => "ОШИБКА СБОРКИ",
            };
            let ago = (now - b.updated_at).num_seconds();
            let mut line = format!("  {}: {state} · обновлено {}", b.worker, ago_text(ago));
            if let Some(d) = b.duration_sec {
                let _ = write!(line, " · сборка {d} с");
            }
            let _ = writeln!(s, "{line}");
            if b.state == "building"
                && let Some(last) = b.last_line.as_deref().filter(|l| !l.trim().is_empty())
            {
                let _ = writeln!(s, "    последняя строка: {}", line_cut(last, 500));
            }
            if b.state == "failed"
                && let Some(e) = b.error.as_deref().map(str::trim).filter(|e| !e.is_empty())
            {
                let _ = writeln!(s, "    ошибка:\n{}", fenced_block(&tail_chars(e, 12000)));
            }
            if b.state == "ready"
                && let Some(tools) = b.tools.as_deref().filter(|t| !t.trim().is_empty())
            {
                let _ = writeln!(s, "    инструменты:");
                for tool_line in tools.lines() {
                    let _ = writeln!(s, "    {}", tool_line.trim_end());
                }
            }
        }
    }
    s
}

/// Keeps the `diff --git` sections whose path starts with `prefix`.
/// One line cut to `max` characters, with `…` when cut.
fn line_cut(s: &str, max: usize) -> String {
    let s = s.trim();
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max).collect();
    out.push('…');
    out
}

/// A Markdown fenced block whose fence is longer than any backtick run in
/// `text`, so payloads containing fences cannot close it early.
fn fenced_block(text: &str) -> String {
    let mut longest = 0usize;
    let mut run = 0usize;
    for b in text.bytes() {
        if b == b'`' {
            run += 1;
            longest = longest.max(run);
        } else {
            run = 0;
        }
    }
    let fence = "`".repeat(longest.max(2) + 1);
    format!("{fence}\n{text}\n{fence}")
}

/// The last `max` characters of `s`, with `…` in front when cut.
fn tail_chars(s: &str, max: usize) -> String {
    let n = s.chars().count();
    if n <= max {
        return s.to_string();
    }
    let mut out = String::from("…");
    out.extend(s.chars().skip(n - max));
    out
}

fn filter_diff(diff: &str, prefix: &str) -> String {
    let mut out = String::new();
    let mut keep = false;
    for line in diff.split_inclusive('\n') {
        if let Some(rest) = line.strip_prefix("diff --git a/") {
            keep = rest.starts_with(prefix) || rest.contains(&format!(" b/{prefix}"));
        }
        if keep {
            out.push_str(line);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    };
    use std::time::Duration;

    use rmcp::model::{NumberOrString, ProgressNotificationParam, ProgressToken};
    use tokio::sync::mpsc;

    use super::{
        ProgressTiming, ToolResult, WaitPlan, WaitSelect, WaitTasks, check_sandbox_memory_fits,
        fenced_block, filter_diff, forward_progress, instructions, model_key_effort_line,
        parse_batch_id, plan_wait, render_pending_actions, render_sandbox, task_model_key,
        validate_resource_request, wait_args, wait_with_progress_core,
    };

    fn progress_token() -> ProgressToken {
        ProgressToken(NumberOrString::Number(7))
    }

    #[test]
    fn validates_resource_overrides() {
        assert!(validate_resource_request(None, None, Some(8192)).is_ok());
        assert!(validate_resource_request(Some(256), Some(0.5), Some(8192)).is_ok());
        assert!(validate_resource_request(Some(8192), Some(4.0), Some(8192)).is_ok());
        assert!(validate_resource_request(Some(8193), None, Some(8192)).is_err());
        let too_much = validate_resource_request(Some(8193), None, Some(8192)).unwrap_err();
        assert!(too_much.contains("максимум 8192"));
        let too_little = validate_resource_request(Some(128), None, Some(8192)).unwrap_err();
        assert!(too_little.contains("256"));
        assert!(validate_resource_request(None, Some(0.0), None).is_err());
        assert!(validate_resource_request(None, Some(-1.0), None).is_err());
        assert!(validate_resource_request(None, Some(f64::NAN), None).is_err());
        assert!(validate_resource_request(None, Some(f64::INFINITY), None).is_err());
        assert!(validate_resource_request(Some(4096), None, None).is_ok());
        let huge = validate_resource_request(Some(u64::MAX), None, Some(8192)).unwrap_err();
        assert!(huge.contains("memory_mb"));
    }

    #[test]
    fn sandbox_memory_check_uses_override_when_present() {
        assert!(check_sandbox_memory_fits("big", 8192, Some(4096), Some(4096)).is_ok());
        assert!(check_sandbox_memory_fits("big", 8192, None, Some(4096)).is_err());
        assert!(check_sandbox_memory_fits("big", 8192, Some(8192), Some(4096)).is_err());
    }

    #[test]
    fn instructions_include_configured_max_wait() {
        let text = instructions(123);
        assert!(text.contains("123 seconds"));
        assert!(text.contains("MCP Tasks"));
        assert!(text.contains("call it again"));
        assert!(text.contains("timeout_sec"));
    }

    #[test]
    fn task_lines_show_model_and_key() {
        assert_eq!(
            task_model_key(Some("deepseek-v4.1-flash-1214"), Some("cheap")).as_deref(),
            Some("deepseek-v4.1-flash-1214 @ cheap")
        );
        assert_eq!(
            task_model_key(Some("deepseek-v4.1-flash-1214"), None).as_deref(),
            Some("deepseek-v4.1-flash-1214")
        );
        assert_eq!(task_model_key(None, None), None);
        assert_eq!(
            model_key_effort_line(
                Some("deepseek-v4.1-flash-1214"),
                Some("cheap"),
                Some("medium")
            )
            .as_deref(),
            Some("Модель: deepseek-v4.1-flash-1214 · ключ cheap · effort medium")
        );
        assert_eq!(
            model_key_effort_line(Some("m"), None, None).as_deref(),
            Some("Модель: m")
        );
        assert_eq!(model_key_effort_line(None, None, None), None);
    }

    #[test]
    fn review_timing_shows_wait_and_run() {
        let t = |m: i64| chrono::DateTime::from_timestamp(m * 60, 0).unwrap();
        assert_eq!(
            review_timing(t(0), Some(t(4)), Some(t(7))),
            " · ждало 4 мин, шло 3 мин"
        );
        assert_eq!(
            review_timing(
                t(0),
                Some(chrono::DateTime::from_timestamp(45, 0).unwrap()),
                Some(chrono::DateTime::from_timestamp(105, 0).unwrap())
            ),
            " · ждало 45 с, шло 1 мин"
        );
        assert_eq!(
            review_timing(t(0), None, Some(t(30))),
            " · не запускалось, ждало 30 мин"
        );
        assert_eq!(review_timing(t(0), None, None), "");
    }

    #[test]
    fn filters_diff_by_path() {
        let d = "diff --git a/src/a.rs b/src/a.rs\n+a\ndiff --git a/README.md b/README.md\n+r\n";
        assert_eq!(
            filter_diff(d, "src/"),
            "diff --git a/src/a.rs b/src/a.rs\n+a\n"
        );
        assert_eq!(
            filter_diff(d, "README"),
            "diff --git a/README.md b/README.md\n+r\n"
        );
        assert_eq!(filter_diff(d, "nope"), "");
    }

    #[tokio::test(start_paused = true)]
    async fn token_wait_returns_result_and_early_error() {
        let timing = ProgressTiming {
            heartbeat: Duration::from_secs(20),
            send_timeout: Duration::from_secs(5),
            shutdown_timeout: Duration::from_secs(3600),
        };
        let (events_tx, mut events_rx) = mpsc::unbounded_channel::<ProgressNotificationParam>();
        let result = tokio::time::timeout(
            Duration::from_secs(1),
            wait_with_progress_core(
                |tx| async move {
                    tx.send("#1 running".into()).unwrap();
                    Ok("готово".to_string())
                },
                progress_token(),
                timing,
                move |param| {
                    let events_tx = events_tx.clone();
                    async move {
                        let _ = events_tx.send(param);
                    }
                },
            ),
        )
        .await
        .expect("blocking wait with a progress token returns its result");
        assert_eq!(result, Ok("готово".to_string()));
        let note = events_rx.try_recv().expect("summary notification");
        assert_eq!(note.message.as_deref(), Some("#1 running"));
        assert!(events_rx.try_recv().is_err());

        let (events_tx, mut events_rx) = mpsc::unbounded_channel::<ProgressNotificationParam>();
        let result = tokio::time::timeout(
            Duration::from_secs(1),
            wait_with_progress_core(
                |_tx| async move { Err("Ошибка: нет задач".to_string()) },
                progress_token(),
                timing,
                move |param| {
                    let events_tx = events_tx.clone();
                    async move {
                        let _ = events_tx.send(param);
                    }
                },
            ),
        )
        .await
        .expect("blocking wait with a progress token returns an early error");
        assert_eq!(result, Err("Ошибка: нет задач".to_string()));
        assert!(events_rx.try_recv().is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn progress_forwarder_sends_summary_changes_and_heartbeats() {
        let timing = ProgressTiming {
            heartbeat: Duration::from_secs(20),
            send_timeout: Duration::from_secs(5),
            shutdown_timeout: Duration::from_secs(1),
        };
        let (tx, rx) = mpsc::unbounded_channel::<String>();
        let (events_tx, mut events_rx) = mpsc::unbounded_channel::<ProgressNotificationParam>();
        let forward = tokio::spawn(forward_progress(
            rx,
            progress_token(),
            timing,
            move |param| {
                let events_tx = events_tx.clone();
                async move {
                    let _ = events_tx.send(param);
                }
            },
        ));

        tx.send("#1 running".into()).unwrap();
        let first = events_rx.recv().await.unwrap();
        assert_eq!(first.progress, 1.0);
        assert_eq!(first.message.as_deref(), Some("#1 running"));

        tx.send("#1 review".into()).unwrap();
        let second = events_rx.recv().await.unwrap();
        assert_eq!(second.progress, 2.0);
        assert_eq!(second.message.as_deref(), Some("#1 review"));

        tokio::time::advance(Duration::from_secs(20)).await;
        let heartbeat = events_rx.recv().await.unwrap();
        assert_eq!(heartbeat.progress, 3.0);
        assert_eq!(heartbeat.message.as_deref(), Some("#1 review"));

        drop(tx);
        tokio::time::timeout(Duration::from_secs(1), forward)
            .await
            .expect("forwarder stops after the wait ends")
            .unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn heartbeat_keeps_its_schedule_when_a_send_is_slow() {
        let timing = ProgressTiming {
            heartbeat: Duration::from_secs(20),
            send_timeout: Duration::from_secs(60),
            shutdown_timeout: Duration::from_secs(1),
        };
        let (tx, rx) = mpsc::unbounded_channel::<String>();
        let (calls_tx, mut calls_rx) = mpsc::unbounded_channel::<ProgressNotificationParam>();
        let (done_tx, mut done_rx) = mpsc::unbounded_channel::<()>();
        let release = Arc::new(tokio::sync::Notify::new());
        let calls = Arc::new(AtomicUsize::new(0));
        let forward = tokio::spawn(forward_progress(rx, progress_token(), timing, {
            let release = release.clone();
            move |param| {
                let call = calls.fetch_add(1, Ordering::SeqCst);
                let release = release.clone();
                let calls_tx = calls_tx.clone();
                let done_tx = done_tx.clone();
                async move {
                    let _ = calls_tx.send(param);
                    if call == 0 {
                        release.notified().await;
                        let _ = done_tx.send(());
                    }
                }
            }
        }));

        tx.send("running".into()).unwrap();
        let first = calls_rx.recv().await.unwrap();
        assert_eq!(first.progress, 1.0);

        tokio::time::advance(Duration::from_secs(10)).await;
        release.notify_one();
        done_rx.recv().await.unwrap();

        tokio::time::advance(Duration::from_secs(9)).await;
        tokio::task::yield_now().await;
        assert!(calls_rx.try_recv().is_err());

        tokio::time::advance(Duration::from_secs(1)).await;
        let heartbeat = tokio::time::timeout(Duration::from_secs(1), calls_rx.recv())
            .await
            .expect("heartbeat fires on its intended deadline")
            .unwrap();
        assert_eq!(heartbeat.progress, 2.0);
        assert_eq!(heartbeat.message.as_deref(), Some("running"));

        drop(tx);
        tokio::time::timeout(Duration::from_secs(1), forward)
            .await
            .expect("forwarder stops after the wait ends")
            .unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn stalled_progress_send_is_bounded_and_loop_recovers() {
        let timing = ProgressTiming {
            heartbeat: Duration::from_secs(20),
            send_timeout: Duration::from_secs(5),
            shutdown_timeout: Duration::from_secs(1),
        };
        let (tx, rx) = mpsc::unbounded_channel::<String>();
        let (started_tx, mut started_rx) = mpsc::unbounded_channel::<()>();
        let (events_tx, mut events_rx) = mpsc::unbounded_channel::<ProgressNotificationParam>();
        let calls = Arc::new(AtomicUsize::new(0));
        let forward = tokio::spawn(forward_progress(rx, progress_token(), timing, {
            let calls = calls.clone();
            move |param| {
                let call = calls.fetch_add(1, Ordering::SeqCst);
                let started_tx = started_tx.clone();
                let events_tx = events_tx.clone();
                async move {
                    if call == 0 {
                        let _ = started_tx.send(());
                        std::future::pending::<()>().await;
                    } else {
                        let _ = events_tx.send(param);
                    }
                }
            }
        }));

        tx.send("first".into()).unwrap();
        started_rx.recv().await.unwrap();
        tokio::time::advance(Duration::from_secs(5)).await;
        tx.send("second".into()).unwrap();
        let second = tokio::time::timeout(Duration::from_secs(1), events_rx.recv())
            .await
            .expect("stalled send times out and the loop continues")
            .unwrap();
        assert_eq!(second.progress, 2.0);
        assert_eq!(second.message.as_deref(), Some("second"));

        drop(tx);
        tokio::time::timeout(Duration::from_secs(1), forward)
            .await
            .expect("forwarder stops after the wait ends")
            .unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn token_wait_returns_result_when_progress_send_stalls() {
        struct DropFlag(Arc<AtomicBool>);
        impl Drop for DropFlag {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }

        let timing = ProgressTiming {
            heartbeat: Duration::from_secs(20),
            send_timeout: Duration::from_secs(30),
            shutdown_timeout: Duration::from_secs(1),
        };
        let send_started = Arc::new(AtomicBool::new(false));
        let send_dropped = Arc::new(AtomicBool::new(false));
        let result = tokio::time::timeout(
            Duration::from_secs(2),
            wait_with_progress_core(
                |tx| async move {
                    tx.send("#1 running".into()).unwrap();
                    Ok("готово".to_string())
                },
                progress_token(),
                timing,
                {
                    let send_started = send_started.clone();
                    let send_dropped = send_dropped.clone();
                    move |_param| {
                        let send_started = send_started.clone();
                        let send_dropped = send_dropped.clone();
                        async move {
                            let _guard = DropFlag(send_dropped);
                            send_started.store(true, Ordering::SeqCst);
                            std::future::pending::<()>().await;
                        }
                    }
                },
            ),
        )
        .await
        .expect("blocking wait returns even if a progress send stalls");
        assert_eq!(result, Ok("готово".to_string()));
        assert!(send_started.load(Ordering::SeqCst));
        assert!(send_dropped.load(Ordering::SeqCst));
    }

    #[tokio::test(start_paused = true)]
    async fn cancelling_token_wait_aborts_progress_forwarder() {
        struct DropFlag(Arc<AtomicBool>);
        impl Drop for DropFlag {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }

        let timing = ProgressTiming {
            heartbeat: Duration::from_secs(20),
            send_timeout: Duration::from_secs(30),
            shutdown_timeout: Duration::from_secs(1),
        };
        let dropped = Arc::new(AtomicBool::new(false));
        let (started_tx, mut started_rx) = mpsc::unbounded_channel::<()>();
        let wait = tokio::spawn(wait_with_progress_core(
            |tx| async move {
                tx.send("#1 running".into()).unwrap();
                std::future::pending::<ToolResult>().await
            },
            progress_token(),
            timing,
            {
                let dropped = dropped.clone();
                move |_param| {
                    let dropped = dropped.clone();
                    let started_tx = started_tx.clone();
                    async move {
                        let _guard = DropFlag(dropped);
                        let _ = started_tx.send(());
                        std::future::pending::<()>().await;
                    }
                }
            },
        ));
        started_rx.recv().await.unwrap();
        wait.abort();
        let _ = wait.await;
        tokio::time::timeout(Duration::from_secs(1), async {
            while !dropped.load(Ordering::SeqCst) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("cancelling the wait aborts the forwarder");
    }

    #[test]
    fn fenced_block_outgrows_backticks_in_payload() {
        let text = "echo '```'\n````";
        let block = fenced_block(text);
        assert!(block.starts_with("`````\n"));
        assert!(block.ends_with("\n`````"));
        assert!(block.contains(text));
        assert_eq!(fenced_block("plain"), "```\nplain\n```");
    }

    #[test]
    fn get_sandbox_renders_script_and_full_error_in_fences() {
        use crate::catalog::{BuildRow, Sandbox};
        use chrono::Utc;
        use std::collections::HashMap;

        let sb = Sandbox {
            name: "rust".into(),
            image: String::new(),
            description: "Rust stack".into(),
            models: vec!["m".into()],
            default_model: "m".into(),
            enabled: true,
            setup_script: "apt-get install -y cargo\necho done".into(),
            instructions: "be careful".into(),
            review_checklist: "tests pass".into(),
            memory_mb: 3072,
            cpus: 2.0,
            rebuild_seq: 0,
        };
        let big_error = format!("HEAD-MARKER\n{}TAIL-MARKER", "x".repeat(20000));
        let now = Utc::now();
        let builds = vec![
            BuildRow {
                worker: "w1".into(),
                sandbox: "rust".into(),
                hash: "h".into(),
                state: "failed".into(),
                error: Some(big_error),
                tools: None,
                started_at_unix: None,
                duration_sec: Some(7),
                last_line: None,
                updated_at: now - chrono::Duration::seconds(5),
            },
            BuildRow {
                worker: "w2".into(),
                sandbox: "rust".into(),
                hash: "h".into(),
                state: "ready".into(),
                error: None,
                tools: Some("git: git version 2\ncargo: cargo 1.0".into()),
                started_at_unix: None,
                duration_sec: Some(12),
                last_line: None,
                updated_at: now,
            },
        ];
        let text = render_sandbox(&sb, &HashMap::new(), &builds, now);
        assert!(text.contains("```\napt-get install -y cargo\necho done\n```"));
        assert!(text.contains("```\nbe careful\n```"));
        assert!(text.contains("```\n")); // fences for instructions/script
        assert!(text.contains("ресурсы агента: 3072 МБ"));
        assert!(text.contains("w1: ОШИБКА СБОРКИ"));
        assert!(text.contains("TAIL-MARKER"));
        assert!(!text.contains("HEAD-MARKER"));
        assert!(text.contains("    git: git version 2\n    cargo: cargo 1.0"));
        assert!(text.contains("сборка 7 с"));
    }

    #[test]
    fn pending_actions_text_lists_two_tasks_and_present_actions() {
        use crate::pending::Pending;
        use chrono::{TimeZone, Utc};

        let now = Utc.with_ymd_and_hms(2026, 12, 22, 12, 0, 0).unwrap();
        let items = vec![
            Pending {
                task_id: 29,
                repo: "Ametas/anime-digest".into(),
                title: "feat(admin): add editorial controls".into(),
                action: "manual_review",
                reason: "ревьюер не одобрил после 2 кругов".into(),
                since: now - chrono::Duration::hours(10),
                pr: Some(119),
                head_sha: Some("99fd145abcdef".into()),
            },
            Pending {
                task_id: 27,
                repo: "Ametas/anime-digest".into(),
                title: "feat(cover): …".into(),
                action: "decide_failed",
                reason: "error: …".into(),
                since: now - chrono::Duration::hours(11),
                pr: None,
                head_sha: None,
            },
        ];
        let text = render_pending_actions(&items, 1, now);
        assert_eq!(
            text,
            "Требуют решения: 2 · в работе: 1\n\
#29 manual_review · ждёт 10 ч · Ametas/anime-digest · PR #119 · head 99fd145 · ревьюер не одобрил после 2 кругов — feat(admin): add editorial controls\n\
#27 decide_failed · ждёт 11 ч · Ametas/anime-digest · error: … — feat(cover): …\n\n\
manual_review → get_task, get_diff, затем merge_task, request_changes или resolve_task (PR не нужен); decide_failed → request_changes (повторить) или resolve_task (закрыть)"
        );
        assert!(!text.contains("answer_question →"));
        assert!(!text.contains("merge →"));
        assert!(!text.contains("resolve_ci_failure →"));
    }

    #[test]
    fn pending_actions_text_with_nothing_waiting_shows_running_count() {
        use chrono::{TimeZone, Utc};

        let now = Utc.with_ymd_and_hms(2026, 12, 22, 12, 0, 0).unwrap();
        assert_eq!(
            render_pending_actions(&[], 3, now),
            "Решений не требуется. В работе: 3."
        );
    }

    #[test]
    fn batch_id_validation() {
        assert_eq!(parse_batch_id(None), Ok(None));
        assert_eq!(parse_batch_id(Some("")), Ok(None));
        assert_eq!(parse_batch_id(Some("   ")), Ok(None));
        assert_eq!(
            parse_batch_id(Some("  anime-digest-dec22  ")),
            Ok(Some("anime-digest-dec22".to_string()))
        );
        assert_eq!(
            parse_batch_id(Some("A_z.0:9-")),
            Ok(Some("A_z.0:9-".to_string()))
        );
        let long = "a".repeat(64);
        assert_eq!(parse_batch_id(Some(&long)), Ok(Some(long)));
        let too_long = "a".repeat(65);
        assert!(parse_batch_id(Some(&too_long)).unwrap_err().contains("64"));
        let bad = parse_batch_id(Some("bad group")).unwrap_err();
        assert!(bad.contains("недопустимый символ"), "{bad}");
        assert!(
            parse_batch_id(Some("группа"))
                .unwrap_err()
                .contains("недопустимый символ")
        );
    }

    #[test]
    fn wait_selection_rules() {
        let wait = |json: serde_json::Value| -> Result<(WaitSelect, bool), String> {
            let p: WaitTasks = serde_json::from_value(json).unwrap();
            wait_args(&p)
        };
        let ids = wait(serde_json::json!({ "ids": [1, 2] })).unwrap();
        assert_eq!(ids, (WaitSelect::Ids(vec![1, 2]), false));
        let batch = wait(serde_json::json!({ "batch_id": "g1" })).unwrap();
        assert_eq!(
            batch,
            (
                WaitSelect::Batch {
                    batch_id: "g1".into(),
                    repo: None
                },
                false
            )
        );
        let batch_repo =
            wait(serde_json::json!({ "batch_id": "g1", "repo": "a/b", "until": "all" })).unwrap();
        assert_eq!(
            batch_repo,
            (
                WaitSelect::Batch {
                    batch_id: "g1".into(),
                    repo: Some("a/b".into())
                },
                true
            )
        );
        assert_eq!(
            wait(serde_json::json!({ "repo": "a/b" })).unwrap(),
            (WaitSelect::Repo("a/b".into()), false)
        );
        let two = wait(serde_json::json!({ "ids": [1], "batch_id": "g1" })).unwrap_err();
        assert!(two.contains("ids") && two.contains("batch_id"), "{two}");
        let two = wait(serde_json::json!({ "ids": [1], "repo": "a/b" })).unwrap_err();
        assert!(two.contains("ids") && two.contains("repo"), "{two}");
        let two = wait(serde_json::json!({ "batch_id": "g1", "repo": "a/b" })).is_ok();
        assert!(two);
        let three =
            wait(serde_json::json!({ "ids": [1], "batch_id": "g1", "repo": "a/b" })).unwrap_err();
        assert!(
            three.contains("batch_id") && three.contains("repo"),
            "{three}"
        );
        let none = wait(serde_json::json!({})).unwrap_err();
        assert!(
            none.contains("ids") && none.contains("batch_id") && none.contains("repo"),
            "{none}"
        );
        let none = wait(serde_json::json!({ "ids": [] })).unwrap_err();
        assert!(
            none.contains("ids") && none.contains("batch_id") && none.contains("repo"),
            "{none}"
        );
        let bad = wait(serde_json::json!({ "ids": [1], "until": "x" })).unwrap_err();
        assert!(bad.contains("until"));
    }

    fn st(id: i64, status: &str) -> (i64, String) {
        (id, status.to_string())
    }

    #[test]
    fn plan_wait_known_drops_finished_and_keeps_active() {
        let select = WaitSelect::Ids(vec![1, 2, 3]);
        let statuses = vec![st(1, "running"), st(2, "review"), st(3, "merged")];
        // 2 is finished and known -> dropped; 1 is active and known -> kept; 3 is not known.
        assert_eq!(
            plan_wait(&select, vec![1, 2, 3], &[1, 2], &statuses).unwrap(),
            WaitPlan::Wait(vec![1, 3])
        );
        assert_eq!(
            plan_wait(&select, vec![1, 2, 3], &[], &statuses).unwrap(),
            WaitPlan::Wait(vec![1, 2, 3])
        );
        // All handled and nothing active -> answer at once.
        let statuses = vec![st(1, "review"), st(2, "merged"), st(3, "failed")];
        assert_eq!(
            plan_wait(&select, vec![1, 2, 3], &[1, 2, 3], &statuses).unwrap(),
            WaitPlan::Answer("Новых завершённых задач нет, активных тоже нет.".into())
        );
    }

    #[test]
    fn plan_wait_by_batch_and_repo() {
        let select = WaitSelect::Batch {
            batch_id: "g1".into(),
            repo: None,
        };
        let statuses = vec![st(3, "running"), st(2, "merged"), st(1, "queued")];
        // Finished tasks stay in the selection unless they are known.
        assert_eq!(
            plan_wait(&select, vec![3, 2, 1], &[], &statuses).unwrap(),
            WaitPlan::Wait(vec![3, 2, 1])
        );
        // A known finished task is dropped; a known active one stays.
        assert_eq!(
            plan_wait(&select, vec![3, 2, 1], &[2, 3], &statuses).unwrap(),
            WaitPlan::Wait(vec![3, 1])
        );
        // Batch with only a finished known task -> answer at once.
        let statuses = vec![st(2, "merged")];
        assert_eq!(
            plan_wait(&select, vec![2], &[2], &statuses).unwrap(),
            WaitPlan::Answer("Новых завершённых задач нет, активных тоже нет.".into())
        );
        let empty = plan_wait(&select, vec![], &[], &[]).unwrap_err();
        assert_eq!(empty, "Ошибка: в группе g1 нет задач");
        let repo = WaitSelect::Repo("a/b".into());
        assert_eq!(
            plan_wait(&repo, vec![], &[], &[]).unwrap(),
            WaitPlan::Answer("Активных задач нет.".into())
        );
        assert_eq!(
            plan_wait(&repo, vec![5], &[], &[st(5, "running")]).unwrap(),
            WaitPlan::Wait(vec![5])
        );
    }
}
