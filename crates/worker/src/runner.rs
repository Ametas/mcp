//! One run of one task: clone → agent → commit → verify → push → report.
//!
//! Trust boundary: the agent (and the repository it works on) is untrusted.
//! It runs in a container with only the checkout mounted and never sees the
//! git token. Git commands that run on the host afterwards ignore hooks and
//! use a `.git/config` restored from before the agent ran, so nothing the
//! agent wrote into `.git` executes on the host.

use std::collections::VecDeque;
use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use cluster_protocol::{
    AnswerResult, Assignment, FileStat, GitTokenRequest, GitTokenResponse, Outcome, Report,
    ReviewAssignment, ReviewEngine, ReviewKind, ReviewReport, ReviewResult, Usage, VerifyResult,
    WorkerRole,
};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

use crate::RefusalTracker;
use crate::agent_output::{self, ActivityTracker};
use crate::config::{Config, Isolation, OutputFormat, Secrets, WebSearch};
use crate::images::Images;
use crate::llm::Client;
use crate::memory::{MemoryTracker, container_oom_killed, oom_message};
use crate::repo_tools::RepoTools;
use crate::review_agent;

const LOG_TAIL_BYTES: usize = 48 * 1024;
const SUMMARY_MAX_BYTES: usize = 8 * 1024;
const QUESTION_MAX_BYTES: usize = 4000;

/// How a run should stop when the agent may have asked a question.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum QuestionStop {
    Question,
    Timeout,
    Continue,
}

fn question_stop(timed_out: bool, question: Option<&str>) -> QuestionStop {
    if timed_out {
        QuestionStop::Timeout
    } else if question.is_some_and(|q| !q.trim().is_empty()) {
        QuestionStop::Question
    } else {
        QuestionStop::Continue
    }
}

#[derive(Debug, PartialEq, Eq)]
enum CheckoutRef<'a> {
    Detach(&'a str),
    Base(&'a str),
}

fn checkout_ref<'a>(
    kind: ReviewKind,
    head_sha: &'a str,
    base_branch: &'a str,
) -> Result<CheckoutRef<'a>> {
    if kind == ReviewKind::Answer && head_sha.is_empty() {
        return Ok(CheckoutRef::Base(base_branch));
    }
    anyhow::ensure!(
        matches!(head_sha.len(), 40 | 64) && head_sha.bytes().all(|b| b.is_ascii_hexdigit()),
        "invalid review commit"
    );
    Ok(CheckoutRef::Detach(head_sha))
}

enum ReviewOutput {
    Review(ReviewResult),
    Answer(AnswerResult),
}

/// Why a run stopped early.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stop {
    /// The master cancelled the task.
    Cancelled,
    /// The worker is shutting down: the run is abandoned and the master
    /// re-queues it when the lease expires.
    Shutdown,
}

pub struct Runner<'a> {
    pub cfg: &'a Config,
    pub secrets: &'a Secrets,
    pub http: &'a reqwest::Client,
    /// Id of this worker process, sent with git-token requests.
    pub instance: &'a str,
    pub refusal: &'a RefusalTracker,
    pub a: &'a Assignment,
    pub cancel: CancellationToken,
    pub shutdown: CancellationToken,
    /// Cost and tokens of the agent run, filled while it streams events; kept
    /// even when the run is cancelled or times out (the money is spent anyway).
    pub usage: Arc<Mutex<Usage>>,
    /// Live progress of the run, sent by the worker's heartbeat.
    pub activity: Arc<Mutex<ActivityTracker>>,
    /// Per-step context and per-tool-call token breakdown, filled from events.
    pub token_stats: Arc<Mutex<agent_output::TokenStatsAccumulator>>,
    /// Memory of the agent container (current/peak), sampled by the heartbeat;
    /// `None` when isolation is "none" (there is nothing to sample).
    pub memory: Option<Arc<MemoryTracker>>,
    pub images: &'a Images,
    /// Coder slot index for persistent build directories; `None` for reviewers.
    pub slot: Option<u32>,
}

fn resolve_limits(
    resources: Option<cluster_protocol::Resources>,
    agent_memory_mb: u64,
    agent_cpus: f64,
) -> (u64, f64) {
    let memory_mb = resources
        .and_then(|r| r.memory_mb)
        .unwrap_or(agent_memory_mb);
    let cpus = resources.and_then(|r| r.cpus).unwrap_or(agent_cpus);
    (memory_mb, cpus)
}

/// Stops an agent run that exceeds its token budget or repeats the same tool call.
/// Pure logic, fed with every OpenCode event line.
#[derive(Debug, Clone, Default)]
pub struct RunGuard {
    budget: Option<u64>,
    /// Recent calls as (tool, input, output).
    recent: VecDeque<(String, String, String)>,
    stopped: Option<String>,
}

impl RunGuard {
    const WINDOW: usize = 8;
    const REPEATS: usize = 4;

    pub fn new(budget: Option<u64>) -> Self {
        Self {
            budget,
            recent: VecDeque::with_capacity(Self::WINDOW),
            stopped: None,
        }
    }

    /// The stop reason, once it has tripped.
    pub fn reason(&self) -> Option<String> {
        self.stopped.clone()
    }

    /// Feeds one parsed event. Returns the stop reason once it trips.
    pub fn feed(&mut self, ev: &serde_json::Value, usage: &Usage) -> Option<String> {
        if self.stopped.is_some() {
            return self.stopped.clone();
        }
        if let Some((tool, input)) = agent_output::TokenStatsAccumulator::parse_tool_call(ev) {
            // A call counts as a repeat only with the same result too: re-running a
            // test after an edit is progress when its output changes.
            let output = ev
                .pointer("/part/state/output")
                .or_else(|| ev.pointer("/part/state/error"))
                .map(serde_json::Value::to_string)
                .unwrap_or_default();
            self.record_call(tool, input, output);
        }
        if self.stopped.is_none() {
            self.check_budget(usage);
        }
        self.stopped.clone()
    }

    fn record_call(&mut self, tool: String, input: String, output: String) {
        // `recent` holds the previous WINDOW - 1 calls: REPEATS + 1 identical within WINDOW.
        let repeats = self
            .recent
            .iter()
            .filter(|c| c.0 == tool && c.1 == input && c.2 == output)
            .count();
        if repeats >= Self::REPEATS {
            let shown: String = input.chars().take(120).collect();
            self.stopped = Some(format!(
                "агент остановлен: одно и то же действие повторено {} раз ({tool}: {shown}) — уточни постановку",
                Self::REPEATS + 1
            ));
            return;
        }
        self.recent.push_back((tool, input, output));
        if self.recent.len() > Self::WINDOW - 1 {
            self.recent.pop_front();
        }
    }

    fn check_budget(&mut self, usage: &Usage) {
        let Some(budget) = self.budget else { return };
        let total = usage.input_tokens
            + usage.cache_read_tokens
            + usage.cache_write_tokens
            + usage.output_tokens;
        if total > budget {
            self.stopped = Some(format!(
                "агент остановлен: израсходовано {:.1}M токенов при бюджете {:.1}M — разбей задачу или уточни постановку",
                total as f64 / 1e6,
                budget as f64 / 1e6
            ));
        }
    }
}

impl Runner<'_> {
    /// The memory limit for this run: the master's limit (`resources`) or the
    /// worker's `agent.memory_mb`.
    fn effective_memory_mb(&self) -> u64 {
        resolve_limits(
            self.a.resources,
            self.cfg.agent.memory_mb,
            self.cfg.agent.cpus,
        )
        .0
    }

    /// Returns `None` when the worker is shutting down (no report is sent).
    pub async fn run(&self) -> Option<Report> {
        let started = Instant::now();
        let ws = self
            .cfg
            .workspace_dir
            .join(format!("task-{}-a{}", self.a.task_id, self.a.attempt));
        let mut report = Report {
            task_id: self.a.task_id,
            attempt: self.a.attempt,
            iteration: self.a.iteration,
            worker: self.cfg.name.clone(),
            outcome: Outcome::Error,
            head_sha: None,
            agent_summary: None,
            agent_exit_code: None,
            agent_log_tail: String::new(),
            files: vec![],
            diff: String::new(),
            diff_truncated: false,
            verify: None,
            error: None,
            duration_sec: 0,
            model: None,
            usage: None,
            base_sync: None,
            memory_peak_mb: None,
            token_stats: None,
            question: None,
        };
        let res = self.run_inner(&ws, &mut report).await;
        report.duration_sec = started.elapsed().as_secs();
        if let Some(m) = &self.memory {
            report.memory_peak_mb = m.peak_mb();
        }
        let usage = self.usage.lock().unwrap().clone();
        report.usage = (!usage.is_empty()).then_some(usage);
        report.token_stats = self.token_stats.lock().unwrap().clone().finish();
        // Work that never reached the remote stays on disk, so it can be recovered.
        let unpushed = res.is_err() && !report.files.is_empty() && report.head_sha.is_none();
        if unpushed {
            tracing::warn!(
                task = self.a.task_id,
                "keeping {}: the agent's changes were not pushed",
                ws.display()
            );
        } else if !self.cfg.keep_workspaces
            && let Err(e) = remove_dir(&ws).await
        {
            tracing::warn!(task = self.a.task_id, "cleanup {}: {e:#}", ws.display());
        }
        let res = res.map_err(|e| {
            if unpushed {
                e.context(format!(
                    "изменения агента не отправлены; они в отчёте (get_diff) и на воркере в {}",
                    ws.join("repo").display()
                ))
            } else {
                e
            }
        });
        match res {
            Ok(()) => Some(report),
            Err(e)
                if e.downcast_ref::<StopErr>()
                    .is_some_and(|s| s.0 == Stop::Shutdown) =>
            {
                None
            }
            Err(e) if e.downcast_ref::<StopErr>().is_some() => {
                report.outcome = Outcome::Cancelled;
                Some(report)
            }
            Err(e) => {
                tracing::error!(task = self.a.task_id, "run failed: {e:#}");
                report.outcome = Outcome::Error;
                report.error = Some(format!("{e:#}"));
                Some(report)
            }
        }
    }

    async fn run_inner(&self, ws: &Path, report: &mut Report) -> Result<()> {
        let a = self.a;

        // 0. Sandbox image: built (or taken from cache) before anything else.
        let (image, tools) = match (&a.sandbox, self.cfg.agent.isolation) {
            (Some(spec), Isolation::Docker) => {
                let ready = tokio::select! {
                    r = self.images.ensure(spec) => r.with_context(|| format!("песочница {}", spec.name))?,
                    _ = self.cancel.cancelled() => return Err(StopErr(Stop::Cancelled).into()),
                    _ = self.shutdown.cancelled() => return Err(StopErr(Stop::Shutdown).into()),
                };
                (ready.tag, ready.tools)
            }
            _ => (self.cfg.agent.image.clone(), None),
        };
        // The agent learns what is installed instead of guessing.
        let mut prompt = match &tools {
            Some(t) => format!(
                "{}\n\n# Installed in this sandbox\n\n```\n{t}\n```\n",
                a.prompt.trim_end()
            ),
            None => a.prompt.clone(),
        };

        remove_dir(ws).await?;
        tokio::fs::create_dir_all(ws)
            .await
            .with_context(|| format!("creating {}", ws.display()))?;
        let repo = ws.join("repo");
        // Local git needs no credentials; clone and push get a fresh token each.
        let git = Git {
            token: None,
            cfg: self.cfg,
        };

        // 1. Checkout.
        self.activity.lock().unwrap().set_phase("cloning");
        let url = self.cfg.git.url.replace("{repo}", &a.repo);
        // GitHub sometimes resets the connection: retry like the push does.
        let mut attempt = 0;
        loop {
            attempt += 1;
            let cloned = match self.authed_git().await {
                Ok(g) => {
                    g.run(
                        ws,
                        &["clone", "--no-tags", "--filter=blob:none", &url, "repo"],
                    )
                    .await
                }
                Err(e) => Err(e),
            };
            match cloned {
                Ok(_) => break,
                Err(e) if final_git_error(&e, attempt) => return Err(e),
                Err(e) => {
                    tracing::warn!(task = a.task_id, "clone attempt {attempt} failed: {e:#}");
                    let _ = tokio::fs::remove_dir_all(ws.join("repo")).await;
                    self.pause(Duration::from_secs(15)).await?;
                }
            }
        }
        if a.branch_exists {
            git.run(
                &repo,
                &["checkout", "-B", &a.branch, &format!("origin/{}", a.branch)],
            )
            .await?;
        } else {
            git.run(
                &repo,
                &[
                    "checkout",
                    "-b",
                    &a.branch,
                    &format!("origin/{}", a.base_branch),
                ],
            )
            .await
            .with_context(|| format!("base branch {} not found", a.base_branch))?;
        }
        git.run(&repo, &["config", "user.name", &self.cfg.git.author_name])
            .await?;
        git.run(&repo, &["config", "user.email", &self.cfg.git.author_email])
            .await?;
        // A revision continues an existing branch: bring it up to date with
        // the base branch first, or tell the agent to resolve the conflicts.
        if a.branch_exists {
            self.activity.lock().unwrap().set_phase("syncing");
            let base_ref = format!("origin/{}", a.base_branch);
            // Authenticated: the clone is a partial one and the base branch's
            // blobs are fetched lazily from origin during the merge.
            let sync_git = self.authed_git().await?;
            let sync = sync_base(&sync_git, &repo, &base_ref).await?;
            if let SyncResult::Conflicts { files } = &sync {
                prompt = with_conflict_section(&prompt, &a.base_branch, files);
            }
            report.base_sync = Some(sync.report());
        }
        let start_sha = git
            .run(&repo, &["rev-parse", "HEAD"])
            .await?
            .trim()
            .to_string();

        // Scratch dir for the prompt, the agent's report and its HOME; never committed.
        let scratch = repo.join(".cluster");
        tokio::fs::create_dir_all(scratch.join("home")).await?;
        append(&repo.join(".git/info/exclude"), "\n/.cluster/\n").await?;
        tokio::fs::write(scratch.join("prompt.md"), &prompt).await?;
        let git_config = tokio::fs::read(repo.join(".git/config")).await?;

        // 2. Agent.
        self.activity.lock().unwrap().set_phase("agent");
        // With an endpoint from the master the agent gets a generated OpenCode
        // config for it; otherwise the worker's own agent config applies.
        let model = match &a.llm {
            Some(llm) => {
                let cfg =
                    agent_output::opencode_config(llm, self.cfg.agent.websearch != WebSearch::Off);
                tokio::fs::write(
                    scratch.join("opencode.json"),
                    serde_json::to_vec_pretty(&cfg)?,
                )
                .await?;
                format!("{}/{}", agent_output::PROVIDER, llm.model)
            }
            None => a
                .model
                .clone()
                .unwrap_or_else(|| self.cfg.agent.default_model.clone()),
        };
        let argv: Vec<String> = self
            .cfg
            .agent
            .command
            .iter()
            .map(|s| {
                s.replace("{model}", &model)
                    .replace("{task_id}", &a.task_id.to_string())
                    .replace("{prompt_file}", ".cluster/prompt.md")
                    .replace("{prompt}", &prompt)
            })
            .collect();
        tracing::info!(task = a.task_id, attempt = a.attempt, %model, "agent started");
        if let Some(m) = &self.memory {
            m.set_container(Some(format!(
                "ai-cluster-{}-t{}-a{}-agent",
                self.cfg.name, a.task_id, a.attempt
            )));
        }
        let run = self
            .exec(
                &repo,
                &format!("t{}-a{}-agent", a.task_id, a.attempt),
                &argv,
                Duration::from_secs(a.timeout_sec),
                true,
                &image,
            )
            .await;
        if let Some(m) = &self.memory {
            m.set_container(None);
        }
        let run = run?;
        report.agent_exit_code = run.exit_code;
        report.model = Some(model.clone());
        report.agent_log_tail = run.output;
        tracing::info!(task = a.task_id, exit = ?run.exit_code, timed_out = run.timed_out, "agent finished");

        // Undo anything the agent did to the repository's git config (hooks are
        // disabled separately on every host-side git call). The agent controls
        // the tree, so never follow a symlink it may have planted.
        let dot_git = tokio::fs::symlink_metadata(repo.join(".git")).await?;
        if !dot_git.is_dir() {
            bail!("the agent replaced .git with something that is not a directory");
        }
        let _ = tokio::fs::remove_file(repo.join(".git/config")).await;
        tokio::fs::write(repo.join(".git/config"), &git_config).await?;

        let summary = read_regular_file(&scratch.join("report.md"), SUMMARY_MAX_BYTES).await;
        let question = read_regular_file(&scratch.join("question.md"), QUESTION_MAX_BYTES).await;
        let stop = question_stop(run.timed_out, question.as_deref());
        // The scratch dir holds the agent's HOME (sessions, caches): it must never be
        // committed, whatever the agent did to .git/info/exclude.
        remove_dir(&scratch).await?;
        if let Some(reason) = run.stopped_by_guard {
            report.outcome = Outcome::Error;
            report.error = Some(reason);
            return Ok(());
        }
        if stop == QuestionStop::Timeout {
            report.agent_summary = summary;
            report.outcome = Outcome::TimedOut;
            report.error = Some(format!("agent exceeded {} min", a.timeout_sec / 60));
            return Ok(());
        }
        if stop == QuestionStop::Question {
            report.question = question.map(|q| q.trim().to_string());
            report.agent_summary = None;
        } else {
            report.agent_summary = summary;
        }

        // 3. Commit whatever the agent left (it may also have committed itself).
        git.run(&repo, &["add", "-A"]).await?;
        if !git
            .run(&repo, &["status", "--porcelain"])
            .await?
            .trim()
            .is_empty()
        {
            let msg = format!(
                "#{} {}\n\nIteration {} by {}.",
                a.task_id, a.title, a.iteration, self.cfg.name
            );
            git.run(
                &repo,
                &[
                    "-c",
                    "commit.gpgsign=false",
                    "commit",
                    "-q",
                    "--no-verify",
                    "-m",
                    &msg,
                ],
            )
            .await?;
        }
        let head = git
            .run(&repo, &["rev-parse", "HEAD"])
            .await?
            .trim()
            .to_string();
        if head == start_sha {
            if report.question.is_some() {
                report.outcome = Outcome::Question;
                return Ok(());
            }
            report.outcome = Outcome::NoChanges;
            if run.exit_code != Some(0) {
                report.outcome = Outcome::Error;
                report.error = Some(if run.oom_killed {
                    oom_message(self.effective_memory_mb())
                } else {
                    match run.exit_code {
                        Some(c) => format!("agent exited with code {c} and changed nothing"),
                        None => "agent was killed by a signal and changed nothing".to_string(),
                    }
                });
            }
            return Ok(());
        }

        // 4. Verify (after committing, so build artefacts never get committed).
        if report.question.is_none()
            && let Some(cmd) = &a.verify_cmd
        {
            self.activity.lock().unwrap().set_phase("verify");
            tokio::fs::create_dir_all(scratch.join("home")).await?;
            let argv = vec!["sh".to_string(), "-c".to_string(), cmd.clone()];
            let timeout = Duration::from_secs(self.cfg.agent.verify_timeout_min * 60);
            let v = self
                .exec(
                    &repo,
                    &format!("t{}-a{}-verify", a.task_id, a.attempt),
                    &argv,
                    timeout,
                    false,
                    &image,
                )
                .await?;
            report.verify = Some(VerifyResult {
                command: cmd.clone(),
                exit_code: v.exit_code,
                passed: v.exit_code == Some(0) && !v.timed_out,
                timed_out: v.timed_out,
                output_tail: tail(&v.output, 16 * 1024).to_string(),
            });
        }

        self.activity.lock().unwrap().set_phase("pushing");
        // 5. Describe the change, then push. The description comes first so the
        // agent's work reaches the report even if the push never succeeds.
        // Authenticated too: in a partial clone the merge base's blobs may
        // still have to be fetched from origin for the diff.
        let diff_git = self.authed_git().await?;
        let base = diff_git
            .run(
                &repo,
                &["merge-base", &format!("origin/{}", a.base_branch), "HEAD"],
            )
            .await?;
        let base = base.trim();
        report.files = parse_numstat(
            &diff_git
                .run(&repo, &["diff", "--numstat", base, "HEAD"])
                .await?,
        );
        let diff = diff_git.run(&repo, &["diff", base, "HEAD"]).await?;
        let max = self.cfg.max_diff_kb * 1024;
        report.diff_truncated = diff.len() > max;
        report.diff = truncate(&diff, max).to_string();
        let refspec = format!("HEAD:refs/heads/{}", a.branch);
        let mut attempt = 0;
        loop {
            attempt += 1;
            // A fresh token each time: the previous one may be what failed.
            let pushed = match self.authed_git().await {
                Ok(g) => g.run(&repo, &["push", "-q", "origin", &refspec]).await,
                Err(e) => Err(e),
            };
            match pushed {
                Ok(_) => break,
                // Stopped, refused (the task is no longer ours) or out of attempts: give up.
                Err(e) if final_git_error(&e, attempt) => return Err(e),
                Err(e) => {
                    tracing::warn!(task = a.task_id, "push attempt {attempt} failed: {e:#}");
                    self.pause(Duration::from_secs(15)).await?;
                }
            }
        }
        report.head_sha = Some(head);
        report.outcome = if report.question.is_some() {
            Outcome::Question
        } else {
            Outcome::Pushed
        };
        Ok(())
    }

    /// Sleeps, but gives up early if the run is stopped.
    async fn pause(&self, d: Duration) -> Result<()> {
        tokio::select! {
            _ = tokio::time::sleep(d) => Ok(()),
            _ = self.cancel.cancelled() => Err(StopErr(Stop::Cancelled).into()),
            _ = self.shutdown.cancelled() => Err(StopErr(Stop::Shutdown).into()),
        }
    }

    pub async fn run_review(&self, review: &ReviewAssignment) -> Option<ReviewReport> {
        let ws = self
            .cfg
            .workspace_dir
            .join(format!("review-{}-a{}", review.review_id, self.a.attempt));
        let deadline = tokio::time::Instant::now() + Duration::from_secs(self.a.timeout_sec);
        let result = match review.engine {
            ReviewEngine::Builtin => {
                let res = tokio::select! {
                    _ = self.cancel.cancelled() => Err(anyhow!("review cancelled")),
                    _ = self.shutdown.cancelled() => Err(anyhow!("reviewer shutting down")),
                    res = tokio::time::timeout_at(deadline, self.run_builtin_review(review, &ws)) => match res {
                        Ok(r) => r,
                        Err(_) => Err(anyhow!(
                            "ревьюер не уложился в таймаут {} мин",
                            self.a.timeout_sec / 60
                        )),
                    },
                };
                res
            }
            ReviewEngine::Opencode => {
                let prepared = tokio::select! {
                    _ = self.cancel.cancelled() => Err(anyhow!("review cancelled")),
                    _ = self.shutdown.cancelled() => Err(anyhow!("reviewer shutting down")),
                    res = tokio::time::timeout_at(deadline, self.prepare_review(review, &ws)) => res.unwrap_or_else(|_| Err(anyhow!("review setup timed out"))),
                };
                match prepared {
                    Ok((image, argv)) => {
                        let name = format!("r{}-a{}-agent", review.review_id, self.a.attempt);
                        if let Some(m) = &self.memory {
                            m.set_container(Some(format!("ai-cluster-{}-{name}", self.cfg.name)));
                        }
                        self.activity.lock().unwrap().set_phase("agent");
                        let repo = ws.join("repo");
                        let run = self
                            .exec(
                                &repo,
                                &name,
                                &argv,
                                deadline.saturating_duration_since(tokio::time::Instant::now()),
                                true,
                                &image,
                            )
                            .await;
                        if let Some(m) = &self.memory {
                            m.set_container(None);
                        }
                        match run {
                            Ok(r) if r.exit_code == Some(0) && !r.timed_out => {
                                let scratch = repo.join(".cluster");
                                if tokio::fs::symlink_metadata(&scratch)
                                    .await
                                    .is_ok_and(|m| m.is_dir())
                                {
                                    match review.kind {
                                        ReviewKind::Answer => {
                                            let text =
                                                read_review_file(&scratch.join("answer.json"))
                                                    .await;
                                            parse_answer(text.as_deref()).map(ReviewOutput::Answer)
                                        }
                                        ReviewKind::Review => {
                                            let text =
                                                read_review_file(&scratch.join("review.json"))
                                                    .await;
                                            parse_review(text.as_deref()).map(ReviewOutput::Review)
                                        }
                                    }
                                } else if review.kind == ReviewKind::Answer {
                                    Err(anyhow!("missing answer.json"))
                                } else {
                                    Err(anyhow!("missing review.json"))
                                }
                            }
                            // Say why, so the orchestrator can tell a memory limit from a timeout.
                            Ok(r) if r.oom_killed => Err(anyhow!(
                                "ревьюер: {}",
                                oom_message(self.effective_memory_mb())
                            )),
                            Ok(r) if r.timed_out => Err(anyhow!(
                                "ревьюер не уложился в таймаут {} мин",
                                self.a.timeout_sec / 60
                            )),
                            Ok(r) => Err(anyhow!(
                                "ревьюер завершился с кодом {}",
                                r.exit_code
                                    .map_or_else(|| "?".to_string(), |c| c.to_string())
                            )),
                            Err(_) => Err(anyhow!("review agent did not finish successfully")),
                        }
                    }
                    // Do not send Git or agent command output as an error: it may contain credentials.
                    Err(_) => Err(anyhow!("review setup failed")),
                }
            }
        };
        if let Err(e) = remove_dir(&ws).await {
            tracing::warn!(review = review.review_id, "review workspace cleanup: {e}");
        }
        if self.shutdown.is_cancelled() {
            return None;
        }
        let usage = self.usage.lock().unwrap().clone();
        let redact = |s: &mut String| {
            if let Some(llm) = self.a.llm.as_ref().filter(|llm| !llm.api_key.is_empty()) {
                *s = s.replace(&llm.api_key, "[redacted]");
            }
        };
        let (result, answer, error) = match result {
            Ok(ReviewOutput::Review(mut v)) => {
                redact(&mut v.summary);
                for f in &mut v.findings {
                    redact(&mut f.file);
                    redact(&mut f.issue);
                    redact(&mut f.fix);
                }
                (Some(v), None, None)
            }
            Ok(ReviewOutput::Answer(mut a)) => {
                redact(&mut a.answer);
                redact(&mut a.reason);
                (None, Some(a), None)
            }
            Err(e) => (None, None, Some(e.to_string())),
        };
        let mut token_stats = self.token_stats.lock().unwrap().clone().finish();
        if let Some(stats) = &mut token_stats {
            for call in &mut stats.top_calls {
                redact(&mut call.tool);
                redact(&mut call.label);
            }
            for total in &mut stats.by_tool {
                redact(&mut total.tool);
            }
            for file in &mut stats.rereads {
                redact(&mut file.path);
            }
        }
        Some(ReviewReport {
            review_id: review.review_id,
            worker: self.cfg.name.clone(),
            instance: self.instance.to_owned(),
            attempt: self.a.attempt,
            result,
            error,
            usage: (!usage.is_empty()).then_some(usage),
            token_stats,
            answer,
        })
    }

    async fn run_builtin_review(
        &self,
        review: &ReviewAssignment,
        ws: &Path,
    ) -> Result<ReviewOutput> {
        let setup = async {
            let checkout = checkout_ref(review.kind, &review.head_sha, &review.run.base_branch)?;
            let llm = self.a.llm.as_ref().context("review model missing")?.clone();
            let _git = self.clone_review_repo(review, ws).await?;
            self.activity.lock().unwrap().set_phase("agent");
            let repo = ws.join("repo");
            let base = format!("origin/{}", review.run.base_branch);
            let head = match checkout {
                CheckoutRef::Detach(sha) => sha.to_string(),
                CheckoutRef::Base(branch) => format!("origin/{branch}"),
            };
            let tools = RepoTools::open(&repo, &base, &head).await?;
            let client = Client::new(llm.clone())?;
            Ok::<_, anyhow::Error>((llm, client, tools))
        }
        .await;
        let (llm, client, tools) = match setup {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!(
                    review = review.review_id,
                    "built-in review setup failed: {e:#}"
                );
                return Err(anyhow!("review setup failed"));
            }
        };
        let max_steps = review.max_steps.unwrap_or(40);
        let max_context = llm
            .context_limit
            .map(|c| u64::from(c) * 70 / 100)
            .unwrap_or(180_000);
        let max_diff_chars = (max_context.saturating_mul(4) / 3).min(160_000) as usize;
        let limits = review_agent::Limits {
            max_steps,
            max_context,
            max_diff_chars,
        };
        let buf = Arc::new(Mutex::new(Tail::new(LOG_TAIL_BYTES)));
        let guard = Arc::new(Mutex::new(RunGuard::new(None)));
        let guard_notify = Arc::new(Notify::new());
        let usage = self.usage.clone();
        let activity = self.activity.clone();
        let token_stats = self.token_stats.clone();
        let mut on_event = move |ev: serde_json::Value| {
            let line = ev.to_string();
            handle_event_line(
                &line,
                &buf,
                &usage,
                &activity,
                &token_stats,
                &guard,
                &guard_notify,
            );
        };
        let outcome = match review_agent::run(
            &client,
            &tools,
            review.kind,
            &self.a.prompt,
            &limits,
            &mut on_event,
        )
        .await
        {
            Ok(outcome) => outcome,
            Err(e) => {
                let mut msg = e.to_string();
                if let Some(llm) = self.a.llm.as_ref().filter(|llm| !llm.api_key.is_empty()) {
                    msg = msg.replace(&llm.api_key, "[redacted]");
                }
                let full = if msg.starts_with("ревьюер") {
                    msg
                } else {
                    format!("ревьюер: {msg}")
                };
                return Err(anyhow!("{}", agent_output::cut_chars(&full, 400)));
            }
        };
        Ok(match outcome {
            review_agent::Outcome::Review(v) => ReviewOutput::Review(v),
            review_agent::Outcome::Answer(a) => ReviewOutput::Answer(a),
        })
    }

    async fn clone_review_repo(&self, review: &ReviewAssignment, ws: &Path) -> Result<Git<'_>> {
        remove_dir(ws).await?;
        tokio::fs::create_dir_all(ws).await?;
        self.activity.lock().unwrap().set_phase("cloning");
        // Full clone: git diff inside the sandbox never needs credentials for lazy fetches.
        let url = self.cfg.git.url.replace("{repo}", &self.a.repo);
        let mut attempt = 0;
        let git = loop {
            attempt += 1;
            let cloned = match self.git_for(WorkerRole::Reviewer, review.review_id).await {
                Ok(g) => g
                    .run(
                        ws,
                        &["clone", "--no-checkout", "--no-tags", "--", &url, "repo"],
                    )
                    .await
                    .map(|_| g),
                Err(e) => Err(e),
            };
            match cloned {
                Ok(g) => break g,
                Err(e) if final_git_error(&e, attempt) => return Err(e),
                Err(e) => {
                    tracing::warn!(
                        review = review.review_id,
                        "clone attempt {attempt} failed: {e:#}"
                    );
                    let _ = tokio::fs::remove_dir_all(ws.join("repo")).await;
                    self.pause(Duration::from_secs(15)).await?;
                }
            }
        };
        let repo = ws.join("repo");
        git.run(
            &repo,
            &["remote", "set-url", "origin", "no-remote://review"],
        )
        .await?;
        Ok(git)
    }

    async fn prepare_review(
        &self,
        review: &ReviewAssignment,
        ws: &Path,
    ) -> Result<(String, Vec<String>)> {
        anyhow::ensure!(
            self.cfg.agent.isolation == Isolation::Docker,
            "reviewers require Docker isolation"
        );
        let checkout = checkout_ref(review.kind, &review.head_sha, &review.run.base_branch)?;
        let image = match &self.a.sandbox {
            Some(s) => self.images.ensure(s).await?.tag,
            None => self.cfg.agent.image.clone(),
        };
        let git = self.clone_review_repo(review, ws).await?;
        let repo = ws.join("repo");
        match checkout {
            CheckoutRef::Detach(sha) => {
                git.run(&repo, &["checkout", "--detach", sha]).await?;
            }
            CheckoutRef::Base(branch) => {
                git.run(
                    &repo,
                    &["checkout", "--detach", &format!("origin/{branch}")],
                )
                .await?;
            }
        }
        let scratch = repo.join(".cluster");
        // Never follow scratch paths checked in by the reviewed branch.
        if let Ok(m) = tokio::fs::symlink_metadata(&scratch).await {
            if m.is_dir() {
                remove_dir(&scratch).await?;
            } else {
                tokio::fs::remove_file(&scratch).await?;
            }
        }
        tokio::fs::create_dir_all(scratch.join("home")).await?;
        tokio::fs::write(scratch.join("prompt.md"), &self.a.prompt).await?;
        let llm = self.a.llm.as_ref().context("review model missing")?;
        tokio::fs::write(
            scratch.join("opencode.json"),
            serde_json::to_vec_pretty(&agent_output::opencode_config(
                llm,
                self.cfg.agent.websearch != WebSearch::Off,
            ))?,
        )
        .await?;
        let model = format!("{}/{}", agent_output::PROVIDER, llm.model);
        let argv = self
            .cfg
            .agent
            .command
            .iter()
            .map(|s| {
                s.replace("{model}", &model)
                    .replace("{task_id}", &self.a.task_id.to_string())
                    .replace("{prompt_file}", ".cluster/prompt.md")
                    .replace("{prompt}", &self.a.prompt)
            })
            .collect();
        Ok((image, argv))
    }

    /// Git with a short-lived token from the master (GitHub App, this repository only).
    async fn authed_git(&self) -> Result<Git<'_>> {
        self.git_for(WorkerRole::Coder, self.a.task_id).await
    }

    async fn git_for(&self, role: WorkerRole, id: i64) -> Result<Git<'_>> {
        if !self.cfg.git.token_from_master {
            return Ok(Git {
                token: None,
                cfg: self.cfg,
            });
        }
        let url = format!(
            "{}/api/worker/git-token",
            self.cfg.master_url.trim_end_matches('/')
        );
        let req = GitTokenRequest {
            worker: self.cfg.name.clone(),
            instance: self.instance.to_string(),
            task_id: id,
            attempt: self.a.attempt,
            role,
        };
        // The master may be briefly away (a restart, a network blip): retry for
        // about five minutes rather than throwing away the agent's work.
        let mut delay = Duration::from_secs(2);
        let mut attempt = 0;
        let resp = loop {
            attempt += 1;
            let res = self
                .http
                .post(&url)
                .bearer_auth(&self.secrets.worker_token)
                .timeout(Duration::from_secs(30))
                .json(&req)
                .send()
                .await;
            let retry_reason = match res {
                Ok(r) if r.status().is_success() => break r,
                // Another live process owns this worker name: this run is not ours.
                Ok(r) if r.status() == reqwest::StatusCode::CONFLICT => {
                    self.refusal.note(&self.cfg.name);
                    let msg = format!(
                        "git token: HTTP {}: {}",
                        r.status(),
                        r.text().await.unwrap_or_default()
                    );
                    return Err(anyhow!(TokenRefused).context(msg));
                }
                // The task was cancelled or moved, or the worker is not trusted: final.
                Ok(r) if r.status().is_client_error() => {
                    let msg = format!(
                        "git token: HTTP {}: {}",
                        r.status(),
                        r.text().await.unwrap_or_default()
                    );
                    return Err(anyhow!(TokenRefused).context(msg));
                }
                Ok(r) => format!("HTTP {}", r.status()),
                Err(e) => format!("{e:#}"),
            };
            if attempt >= 9 {
                bail!("asking the master for a git token: {retry_reason} ({attempt} attempts)");
            }
            tracing::warn!(
                task = self.a.task_id,
                "git token attempt {attempt}: {retry_reason}; retrying in {delay:?}"
            );
            self.pause(delay).await?;
            delay = (delay * 2).min(Duration::from_secs(60));
        };
        let t: GitTokenResponse = resp.json().await?;
        Ok(Git {
            token: Some(t.token),
            cfg: self.cfg,
        })
    }

    /// Runs a command in the agent's sandbox, with a time limit, stopping early
    /// on cancel or shutdown. Output is the tail of combined stdout/stderr.
    async fn exec(
        &self,
        repo: &Path,
        name: &str,
        argv: &[String],
        timeout: Duration,
        agent_events: bool,
        image: &str,
    ) -> Result<ExecResult> {
        let ag = &self.cfg.agent;
        // Limits come from the master (the sandbox or a task override); each
        // missing value falls back to the worker's own agent config.
        let (memory_mb, cpus) = resolve_limits(self.a.resources, ag.memory_mb, ag.cpus);
        // The key only for the agent run; verify gets the same image, not the key.
        let llm = self.a.llm.as_ref().filter(|_| agent_events);
        let has_llm = llm.is_some();
        let container = format!("ai-cluster-{}-{name}", self.cfg.name);
        // Caches live on the host, scoped to this repository: create them
        // before Docker so the mount points are owned by the worker user.
        let mut caches = if self.cfg.role == WorkerRole::Reviewer {
            Vec::new()
        } else {
            ag.caches(&self.cfg.workspace_dir, &self.a.repo)
        };
        let slot_caches = match (self.cfg.role, self.slot) {
            (WorkerRole::Coder, Some(slot)) => {
                ag.slot_caches(&self.cfg.workspace_dir, &self.a.repo, slot)
            }
            _ => Vec::new(),
        };
        // Only check before the agent run: verify reuses the agent's build.
        if agent_events {
            let max_bytes = ag.slot_cache_max_gb.saturating_mul(1024 * 1024 * 1024);
            for cache in &slot_caches {
                enforce_slot_cache_cap(&cache.host, max_bytes).await;
            }
        }
        caches.extend(slot_caches);
        for cache in &caches {
            tokio::fs::create_dir_all(&cache.host)
                .await
                .with_context(|| format!("creating cache {}", cache.host.display()))?;
        }
        let mut cmd = match ag.isolation {
            Isolation::Docker => {
                let meta = std::os::unix::fs::MetadataExt::uid(&std::fs::metadata(repo)?);
                let gid = std::os::unix::fs::MetadataExt::gid(&std::fs::metadata(repo)?);
                let args = docker_run_args(
                    ag,
                    self.cfg,
                    &self.a.repo,
                    self.slot,
                    repo,
                    &container,
                    image,
                    argv,
                    has_llm,
                    meta,
                    gid,
                    agent_events,
                    memory_mb,
                    cpus,
                );
                let mut c = Command::new(&ag.docker);
                c.args(&args);
                if let Some(llm) = llm {
                    c.env(agent_output::KEY_ENV, &llm.api_key);
                }
                c
            }
            Isolation::None => {
                let mut c = Command::new(&argv[0]);
                // Own process group, so a stop kills the agent's children too.
                // OpenCode takes its working directory from $PWD, not from the
                // process cwd, so both have to point at the checkout.
                if let Some(llm) = llm {
                    c.env("OPENCODE_CONFIG", repo.join(".cluster/opencode.json"))
                        .env(agent_output::KEY_ENV, &llm.api_key);
                }
                for cache in &caches {
                    c.env(&cache.env, &cache.host);
                }
                c.args(&argv[1..])
                    .current_dir(repo)
                    .env("PWD", repo)
                    .process_group(0);
                c
            }
        };
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let mut child = cmd
            .spawn()
            .with_context(|| format!("starting {}", argv[0]))?;
        let guard = Arc::new(Mutex::new(RunGuard::new(self.a.token_budget.filter(
            |_| agent_events && self.cfg.agent.output == OutputFormat::OpencodeJson,
        ))));
        let guard_notify = Arc::new(Notify::new());

        let buf = Arc::new(Mutex::new(Tail::new(LOG_TAIL_BYTES)));
        let stdout = child.stdout.take().unwrap();
        let readers = [
            if agent_events && self.cfg.agent.output == OutputFormat::OpencodeJson {
                tokio::spawn(pump_events(
                    stdout,
                    buf.clone(),
                    self.usage.clone(),
                    self.activity.clone(),
                    self.token_stats.clone(),
                    guard.clone(),
                    guard_notify.clone(),
                ))
            } else {
                tokio::spawn(pump(stdout, buf.clone()))
            },
            tokio::spawn(pump(child.stderr.take().unwrap(), buf.clone())),
        ];

        let mut stopped: Option<Stop> = None;
        let mut timed_out = false;
        let mut guard_stop: Option<String> = None;
        let status = tokio::select! {
            s = child.wait() => Some(s?),
            _ = tokio::time::sleep(timeout) => { timed_out = true; None }
            _ = self.cancel.cancelled() => { stopped = Some(Stop::Cancelled); None }
            _ = self.shutdown.cancelled() => { stopped = Some(Stop::Shutdown); None }
            _ = guard_notify.notified() => {
                guard_stop = guard.lock().unwrap().reason();
                None
            }
        };
        if status.is_none() {
            match ag.isolation {
                Isolation::Docker => {
                    let mut kill = Command::new(&ag.docker);
                    kill.kill_on_drop(true)
                        .args(["kill", &container])
                        .stdin(Stdio::null());
                    let _ = tokio::time::timeout(Duration::from_secs(10), kill.output()).await;
                }
                Isolation::None => {
                    if let Some(pid) = child.id() {
                        let _ = Command::new("kill")
                            .args(["-KILL", "--", &format!("-{pid}")])
                            .output()
                            .await;
                    }
                }
            }
            let _ = child.start_kill();
            let _ = tokio::time::timeout(Duration::from_secs(20), child.wait()).await;
        }
        for r in readers {
            let _ = tokio::time::timeout(Duration::from_secs(5), r).await;
        }
        // The container is not started with `--rm`, so it is still there to ask
        // whether the kernel killed it for exceeding its memory limit (`OOMKilled`).
        let oom_killed =
            if ag.isolation == Isolation::Docker && status.and_then(|s| s.code()) != Some(0) {
                container_oom_killed(&ag.docker, &container)
                    .await
                    .unwrap_or(false)
            } else {
                false
            };
        if ag.isolation == Isolation::Docker {
            let mut remove = Command::new(&ag.docker);
            remove
                .kill_on_drop(true)
                .args(["rm", "-f", &container])
                .stdin(Stdio::null());
            let _ = tokio::time::timeout(Duration::from_secs(15), remove.output()).await;
        }
        if let Some(s) = stopped {
            return Err(StopErr(s).into());
        }
        let output = buf.lock().unwrap().to_string();
        Ok(ExecResult {
            exit_code: status.and_then(|s| s.code()),
            timed_out,
            oom_killed,
            stopped_by_guard: guard_stop,
            output,
        })
    }
}

struct ExecResult {
    exit_code: Option<i32>,
    timed_out: bool,
    oom_killed: bool,
    stopped_by_guard: Option<String>,
    output: String,
}

/// Arguments for `docker run` of one agent/verify container, with the memory
/// and CPU limit decided by the master (the sandbox) or the worker's fallback.
#[allow(clippy::too_many_arguments)]
fn docker_run_args(
    ag: &crate::config::AgentConfig,
    cfg: &Config,
    repo_name: &str,
    slot: Option<u32>,
    repo: &Path,
    container: &str,
    image: &str,
    argv: &[String],
    has_llm: bool,
    uid: u32,
    gid: u32,
    agent_events: bool,
    memory_mb: u64,
    cpus: f64,
) -> Vec<String> {
    let mut a: Vec<String> = vec![
        "run".into(),
        "--init".into(),
        "--name".into(),
        container.into(),
    ];
    // Label so leftovers from a dead worker can be removed at start-up.
    a.extend(["--label".into(), format!("ai-cluster-worker={}", cfg.name)]);
    a.extend(["--user".into(), format!("{uid}:{gid}")]);
    a.extend(["--cpus".into(), cpus.to_string()]);
    a.extend(["--cpu-shares".into(), ag.cpu_shares.to_string()]);
    a.extend(["--memory".into(), format!("{memory_mb}m")]);
    a.extend(["--oom-score-adj".into(), ag.oom_score_adj.to_string()]);
    a.extend(["--pids-limit".into(), "1024".into()]);
    a.extend(["--security-opt".into(), "no-new-privileges".into()]);
    a.extend(["--cap-drop".into(), "ALL".into()]);
    a.extend(["--network".into(), ag.network.clone()]);
    a.extend(["-v".into(), format!("{}:/workspace", repo.display())]);
    a.extend([
        "-w".into(),
        "/workspace".into(),
        "-e".into(),
        "HOME=/workspace/.cluster/home".into(),
        // OpenCode reads its working directory from $PWD.
        "-e".into(),
        "PWD=/workspace".into(),
    ]);
    if agent_events {
        // OpenCode reads its config dir from $XDG_CONFIG_HOME: the image
        // pre-installs the plugin there, read-only, so a fresh HOME needs
        // no npm install (about a minute and 23 MB per run otherwise).
        a.extend(["-e".into(), "XDG_CONFIG_HOME=/opt/opencode-xdg".into()]);
    }
    if cfg.role == WorkerRole::Coder {
        for var in &ag.env {
            // `-e NAME` makes docker read the value from our environment.
            a.extend(["-e".into(), var.clone()]);
        }
        a.extend(ag.cache_docker_args(&cfg.workspace_dir, repo_name));
        if let Some(slot) = slot {
            a.extend(ag.slot_cache_docker_args(&cfg.workspace_dir, repo_name, slot));
        }
    }
    if has_llm {
        a.extend([
            "-e".into(),
            "OPENCODE_CONFIG=/workspace/.cluster/opencode.json".into(),
            "-e".into(),
            agent_output::KEY_ENV.into(),
        ]);
        if let Some(flag) = ag.websearch.env_flag() {
            a.extend(["-e".into(), flag.into()]);
        }
    }
    a.push(image.to_string());
    a.extend(argv.iter().cloned());
    a
}

/// Whether a failed clone or push must not be retried: the run was stopped,
/// the master refused the token (the task is no longer ours), or this was the
/// last of three attempts.
fn final_git_error(e: &anyhow::Error, attempt: u32) -> bool {
    e.downcast_ref::<StopErr>().is_some()
        || e.downcast_ref::<TokenRefused>().is_some()
        || attempt >= 3
}

/// The master refused a git token: the task was cancelled or moved elsewhere.
#[derive(Debug)]
struct TokenRefused;

impl std::fmt::Display for TokenRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the master refused a git token")
    }
}

impl std::error::Error for TokenRefused {}

#[derive(Debug)]
struct StopErr(Stop);

impl std::fmt::Display for StopErr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "run stopped: {:?}", self.0)
    }
}

impl std::error::Error for StopErr {}

/// Host-side git. The token goes in through environment-provided config, so it
/// is never written to `.git/config` and never visible on a command line.
struct Git<'a> {
    token: Option<String>,
    cfg: &'a Config,
}

impl Git<'_> {
    async fn run(&self, dir: &Path, args: &[&str]) -> Result<String> {
        let mut c = Command::new("git");
        c.current_dir(dir)
            .args([
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "core.fsmonitor=false",
            ])
            .args(args)
            .env("GIT_TERMINAL_PROMPT", "0")
            .kill_on_drop(true)
            .stdin(Stdio::null());
        if let Some(token) = &self.token {
            let basic =
                base64::engine::general_purpose::STANDARD.encode(format!("x-access-token:{token}"));
            c.env("GIT_CONFIG_COUNT", "1")
                .env(
                    "GIT_CONFIG_KEY_0",
                    format!("http.https://{}/.extraheader", self.cfg.git.auth_host),
                )
                .env(
                    "GIT_CONFIG_VALUE_0",
                    format!("Authorization: Basic {basic}"),
                );
        }
        let out = c.output().await.context("running git")?;
        if !out.status.success() {
            bail!(
                "git {} failed: {}",
                args.first().copied().unwrap_or(""),
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        String::from_utf8(out.stdout)
            .map_err(|_| anyhow!("git {} printed non-UTF-8 output", args[0]))
    }
}

enum SyncResult {
    UpToDate,
    Merged,
    Conflicts { files: Vec<String> },
}

impl SyncResult {
    fn report(&self) -> String {
        match self {
            Self::UpToDate => "up to date".to_string(),
            Self::Merged => "merged".to_string(),
            Self::Conflicts { files } => format!("conflicts: {}", files.join(", ")),
        }
    }
}

/// Merges `origin/<base>` into the task branch with the configured author.
/// On conflicts the merge is aborted and the conflicting paths are returned;
/// the working tree is clean either way.
async fn sync_base(git: &Git<'_>, repo: &Path, base_ref: &str) -> Result<SyncResult> {
    let old = git.run(repo, &["rev-parse", "HEAD"]).await?;
    let old = old.trim();
    let res = git
        .run(
            repo,
            &[
                "merge",
                "--no-edit",
                "-m",
                &format!(
                    "Merge {} into {}",
                    base_ref,
                    git.run(repo, &["rev-parse", "--abbrev-ref", "HEAD"])
                        .await?
                        .trim(),
                ),
                base_ref,
            ],
        )
        .await;
    match res {
        Ok(_) => {
            let new = git.run(repo, &["rev-parse", "HEAD"]).await?;
            if new.trim() == old {
                Ok(SyncResult::UpToDate)
            } else {
                Ok(SyncResult::Merged)
            }
        }
        Err(e) => {
            let files = git
                .run(repo, &["diff", "--name-only", "--diff-filter=U"])
                .await
                .unwrap_or_default();
            let files: Vec<String> = files
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(String::from)
                .collect();
            if files.is_empty() {
                // Not a conflict (e.g. unrelated histories or a missing ref):
                // abort just in case and fail the run.
                let _ = git.run(repo, &["merge", "--abort"]).await;
                return Err(e);
            }
            // Abort only after the merge attempt, which ran with credentials:
            // the blobs it fetched stay in the local object store, so the
            // agent's unauthenticated `git merge origin/<base>` can resolve
            // the conflicts without fetching from origin.
            git.run(repo, &["merge", "--abort"]).await?;
            Ok(SyncResult::Conflicts { files })
        }
    }
}

/// Adds the conflict instructions to the prompt (only used on conflicts).
fn with_conflict_section(prompt: &str, base_branch: &str, files: &[String]) -> String {
    format!(
        "{}\n\n## The base branch moved\n\nThe base branch `{base_branch}` has new commits that conflict with this branch in: {}. Start by running `git merge origin/{base_branch}`, resolve the conflicts keeping the intent of both sides, commit the merge, then continue with the task.\n",
        prompt.trim_end(),
        files.join(", ")
    )
}

/// Keeps the last `cap` bytes written.
struct Tail {
    cap: usize,
    buf: std::collections::VecDeque<u8>,
}

impl Tail {
    fn new(cap: usize) -> Self {
        Self {
            cap,
            buf: Default::default(),
        }
    }
    fn push(&mut self, data: &[u8]) {
        self.buf.extend(data);
        let excess = self.buf.len().saturating_sub(self.cap);
        self.buf.drain(..excess);
    }
}

impl std::fmt::Display for Tail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (a, b) = self.buf.as_slices();
        let mut v = a.to_vec();
        v.extend_from_slice(b);
        f.write_str(&String::from_utf8_lossy(&v))
    }
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Handles one JSON event line: usage goes to `usage`, a readable rendering
/// to the log and the live activity record.
#[allow(clippy::too_many_arguments)]
fn handle_event_line(
    line: &str,
    buf: &Arc<Mutex<Tail>>,
    usage: &Arc<Mutex<Usage>>,
    activity: &Arc<Mutex<ActivityTracker>>,
    token_stats: &Arc<Mutex<agent_output::TokenStatsAccumulator>>,
    guard: &Arc<Mutex<RunGuard>>,
    guard_notify: &Arc<Notify>,
) {
    let (rendered, u) = {
        let mut u = usage.lock().unwrap();
        let r = agent_output::opencode_line(line, &mut u);
        token_stats.lock().unwrap().feed(line);
        if let Ok(ev) = serde_json::from_str::<serde_json::Value>(line)
            && guard.lock().unwrap().feed(&ev, &u).is_some()
        {
            guard_notify.notify_one();
        }
        (r, u.clone())
    };
    activity.lock().unwrap().record_event(line, &u);
    if let Some(text) = rendered {
        {
            let mut b = buf.lock().unwrap();
            b.push(text.as_bytes());
            b.push(b"\n");
        }
        activity.lock().unwrap().record(&text, &u, unix_now());
    }
}

/// Reads the agent's JSON event stream line by line: usage goes to `usage`,
/// a readable rendering to the log and the live activity record.
#[allow(clippy::too_many_arguments)]
async fn pump_events(
    r: impl AsyncRead + Unpin,
    buf: Arc<Mutex<Tail>>,
    usage: Arc<Mutex<Usage>>,
    activity: Arc<Mutex<ActivityTracker>>,
    token_stats: Arc<Mutex<agent_output::TokenStatsAccumulator>>,
    guard: Arc<Mutex<RunGuard>>,
    guard_notify: Arc<Notify>,
) {
    use tokio::io::AsyncBufReadExt;
    let mut lines = tokio::io::BufReader::new(r).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        handle_event_line(
            &line,
            &buf,
            &usage,
            &activity,
            &token_stats,
            &guard,
            &guard_notify,
        );
    }
}

async fn pump(mut r: impl AsyncRead + Unpin, buf: Arc<Mutex<Tail>>) {
    let mut chunk = [0u8; 8192];
    while let Ok(n) = r.read(&mut chunk).await {
        if n == 0 {
            break;
        }
        buf.lock().unwrap().push(&chunk[..n]);
    }
}

/// Reads a file the agent wrote, refusing symlinks (they would resolve on the host).
async fn read_regular_file(path: &Path, max: usize) -> Option<String> {
    let meta = tokio::fs::symlink_metadata(path).await.ok()?;
    if !meta.is_file() {
        return None;
    }
    let s = tokio::fs::read_to_string(path).await.ok()?;
    Some(truncate(&s, max).to_string())
}

fn parse_review(text: Option<&str>) -> Result<ReviewResult> {
    let text = text.context("missing review.json")?;
    serde_json::from_str(text).map_err(|e| {
        anyhow!(
            "invalid review.json at line {}, column {}",
            e.line(),
            e.column()
        )
    })
}

fn parse_answer(text: Option<&str>) -> Result<AnswerResult> {
    let text = text.context("missing answer.json")?;
    serde_json::from_str(text).map_err(|e| {
        anyhow!(
            "invalid answer.json at line {}, column {}",
            e.line(),
            e.column()
        )
    })
}

async fn read_review_file(path: &Path) -> Option<String> {
    const LIMIT: u64 = 64 * 1024;
    let meta = tokio::fs::symlink_metadata(path).await.ok()?;
    if !meta.is_file() || meta.len() > LIMIT {
        return None;
    }
    let mut bytes = Vec::new();
    tokio::fs::File::open(path)
        .await
        .ok()?
        .take(LIMIT + 1)
        .read_to_end(&mut bytes)
        .await
        .ok()?;
    if bytes.len() as u64 > LIMIT {
        return None;
    }
    String::from_utf8(bytes).ok()
}

#[cfg(test)]
mod review_tests {
    use super::{CheckoutRef, checkout_ref, parse_answer, parse_review};

    use super::RunGuard;
    use cluster_protocol::{ReviewKind, Usage};
    use serde_json::json;

    fn tool_call(tool: &str, input: serde_json::Value) -> serde_json::Value {
        json!({"type":"tool_use","part":{"tool":tool,"state":{"status":"completed","input":input}}})
    }

    fn usage_with(total: u64) -> Usage {
        Usage {
            input_tokens: total / 2,
            cache_read_tokens: total / 4,
            cache_write_tokens: total / 8,
            output_tokens: total - total / 2 - total / 4 - total / 8,
            ..Usage::default()
        }
    }

    #[test]
    fn guard_budget_trips_only_above_limit() {
        let ev = json!({"type":"step_finish"});
        let mut g = RunGuard::new(Some(1000));
        assert_eq!(g.feed(&ev, &usage_with(990)), None);
        let mut g = RunGuard::new(Some(1000));
        let exact = Usage {
            input_tokens: 400,
            cache_read_tokens: 300,
            cache_write_tokens: 100,
            output_tokens: 200,
            ..Usage::default()
        };
        assert_eq!(g.feed(&ev, &exact), None);
        let over = Usage {
            input_tokens: 401,
            ..exact
        };
        let msg = g.feed(&ev, &over).unwrap();
        assert!(msg.contains("0.0M"), "{msg}");
        assert!(msg.contains("бюджет"), "{msg}");
    }

    #[test]
    fn guard_budget_reason_shows_spent_and_budget() {
        let mut g = RunGuard::new(Some(5_000_000));
        let msg = g
            .feed(&json!({"type":"step_finish"}), &usage_with(7_300_000))
            .unwrap();
        assert!(msg.contains("7.3M"), "{msg}");
        assert!(msg.contains("5.0M"), "{msg}");
    }

    #[test]
    fn guard_repeat_trips_on_five_identical_calls() {
        let call = tool_call("bash", json!({"command":"echo hi"}));
        let mut g = RunGuard::new(None);
        for _ in 0..4 {
            assert_eq!(g.feed(&call, &Usage::default()), None);
        }
        let msg = g.feed(&call, &Usage::default()).unwrap();
        assert!(msg.contains("bash"), "{msg}");
        assert!(msg.contains("echo hi"), "{msg}");
        assert!(msg.contains("5 раз"), "{msg}");
    }

    #[test]
    fn guard_repeat_ignores_interleaved_and_different_inputs() {
        let same = tool_call("bash", json!({"command":"ls"}));
        let mut g = RunGuard::new(None);
        let other_read = |i: i32| tool_call("read", json!({"filePath":format!("f{i}")}));
        // 3 identical, then 4 different calls, then a 4th identical: 4 of the
        // previous 7, still allowed.
        for i in 0..3 {
            assert_eq!(g.feed(&same, &Usage::default()), None);
            assert_eq!(g.feed(&other_read(i), &Usage::default()), None);
        }
        assert_eq!(g.feed(&other_read(3), &Usage::default()), None);
        assert_eq!(g.feed(&same, &Usage::default()), None);
        // 4 identical, then 5 different calls, then a 5th: the first falls out
        // of the 8-call window (only 4 of the previous 7 remain), so no trip.
        let mut g = RunGuard::new(None);
        for i in 0..4 {
            assert_eq!(g.feed(&same, &Usage::default()), None);
            assert_eq!(g.feed(&other_read(i), &Usage::default()), None);
        }
        assert_eq!(g.feed(&other_read(4), &Usage::default()), None);
        assert_eq!(g.feed(&same, &Usage::default()), None);
        // Same tool, different offset: not a repeat.
        let mut g = RunGuard::new(None);
        for off in 0..6 {
            let ev = tool_call("read", json!({"filePath":"a.rs","offset":off}));
            assert_eq!(g.feed(&ev, &Usage::default()), None);
        }
        // A 5th identical right after 4 trips.
        let mut g = RunGuard::new(None);
        for _ in 0..4 {
            assert_eq!(g.feed(&same, &Usage::default()), None);
        }
        let msg = g.feed(&same, &Usage::default()).unwrap();
        assert!(msg.contains("bash"), "{msg}");
    }

    #[test]
    fn guard_repeat_needs_the_same_output() {
        let mut g = RunGuard::new(None);
        for i in 0..8 {
            let ev = json!({"type":"tool_use","part":{"tool":"bash","state":{
                "status":"completed","input":{"command":"cargo test"},"output":format!("{i} failed")}}});
            assert_eq!(g.feed(&ev, &Usage::default()), None);
        }
    }

    #[test]
    fn guard_ignores_unknown_events() {
        let mut g = RunGuard::new(Some(10));
        assert_eq!(
            g.feed(&json!({"type":"step_start"}), &Usage::default()),
            None
        );
        assert_eq!(
            g.feed(
                &json!({"type":"tool_use","part":{"tool":"bash"}}),
                &Usage::default()
            ),
            None
        );
    }

    #[test]
    fn review_json_valid() {
        let r = parse_review(Some(
            r#"{"verdict":"approve","summary":"ok","findings":[]}"#,
        ))
        .unwrap();
        assert_eq!(r.summary, "ok");
    }

    #[test]
    fn review_json_rejects_invalid_and_missing_fields() {
        assert!(parse_review(Some("not json")).is_err());
        assert!(parse_review(Some(r#"{"verdict":"approve"}"#)).is_err());
        assert!(parse_review(None).is_err());
    }

    #[test]
    fn answer_json_parses_answered_and_not_answered() {
        let yes = parse_answer(Some(
            r#"{"answered":true,"answer":"Use A","reason":"spec says A"}"#,
        ))
        .unwrap();
        assert!(yes.answered);
        assert_eq!(yes.answer, "Use A");
        assert_eq!(yes.reason, "spec says A");
        let no = parse_answer(Some(
            r#"{"answered":false,"answer":"","reason":"needs the user"}"#,
        ))
        .unwrap();
        assert!(!no.answered);
        assert_eq!(no.reason, "needs the user");
    }

    #[test]
    fn answer_json_rejects_missing_fields_and_invalid_input() {
        assert!(parse_answer(None).is_err());
        assert!(parse_answer(Some("not json")).is_err());
        assert!(parse_answer(Some(r#"{"answered":true,"answer":"A"}"#)).is_err());
    }

    #[test]
    fn checkout_ref_uses_base_branch_for_empty_answer_sha() {
        assert_eq!(
            checkout_ref(ReviewKind::Answer, "", "main").unwrap(),
            CheckoutRef::Base("main")
        );
        let sha = "a".repeat(40);
        assert_eq!(
            checkout_ref(ReviewKind::Answer, &sha, "main").unwrap(),
            CheckoutRef::Detach(&sha)
        );
        assert_eq!(
            checkout_ref(ReviewKind::Review, &sha, "main").unwrap(),
            CheckoutRef::Detach(&sha)
        );
        assert!(checkout_ref(ReviewKind::Review, "", "main").is_err());
        assert!(checkout_ref(ReviewKind::Answer, "abc", "main").is_err());
    }
}

async fn append(path: &Path, text: &str) -> Result<()> {
    use tokio::io::AsyncWriteExt;
    let mut f = tokio::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .await?;
    f.write_all(text.as_bytes()).await?;
    Ok(())
}

const SLOT_CACHE_MEASURE_TIMEOUT: Duration = Duration::from_secs(30);

fn dir_size(dir: &Path) -> Result<u64> {
    match std::fs::symlink_metadata(dir) {
        Ok(meta) if meta.file_type().is_symlink() => return Ok(0),
        Ok(meta) if !meta.is_dir() => return Ok(0),
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(e).with_context(|| format!("reading {}", dir.display())),
    }
    let mut total = 0u64;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        let entries = match std::fs::read_dir(&current) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e).with_context(|| format!("reading {}", current.display())),
        };
        for entry in entries {
            let entry = entry.with_context(|| format!("reading {}", current.display()))?;
            let file_type = entry
                .file_type()
                .with_context(|| format!("reading {}", entry.path().display()))?;
            if file_type.is_dir() {
                stack.push(entry.path());
            } else if file_type.is_file() {
                let meta = entry
                    .metadata()
                    .with_context(|| format!("reading {}", entry.path().display()))?;
                total = total.saturating_add(meta.len());
            }
            // Symlinks are neither followed nor counted.
        }
    }
    Ok(total)
}

async fn measure_with_timeout<F>(timeout: Duration, measure: F) -> Option<u64>
where
    F: FnOnce() -> Result<u64> + Send + 'static,
{
    match tokio::time::timeout(timeout, tokio::task::spawn_blocking(measure)).await {
        Ok(Ok(Ok(size))) => Some(size),
        Ok(Ok(Err(e))) => {
            tracing::warn!("measuring slot cache: {e:#}; keeping it");
            None
        }
        Ok(Err(e)) => {
            tracing::warn!("measuring slot cache: {e}; keeping it");
            None
        }
        Err(_) => {
            tracing::warn!("measuring slot cache timed out after {timeout:?}; keeping it");
            None
        }
    }
}

async fn enforce_slot_cache_cap(dir: &Path, max_bytes: u64) {
    if max_bytes == 0 {
        return;
    }
    let path = dir.to_path_buf();
    let Some(size) =
        measure_with_timeout(SLOT_CACHE_MEASURE_TIMEOUT, move || dir_size(&path)).await
    else {
        return;
    };
    if size <= max_bytes {
        return;
    }
    tracing::info!(
        path = %dir.display(),
        size_bytes = size,
        max_bytes,
        "slot cache is larger than the limit; clearing it"
    );
    match tokio::fs::remove_dir_all(dir).await {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            tracing::warn!(path = %dir.display(), "clearing slot cache: {e}");
            return;
        }
    }
    if let Err(e) = tokio::fs::create_dir_all(dir).await {
        tracing::warn!(path = %dir.display(), "recreating slot cache: {e}");
    }
}

async fn remove_dir(p: &Path) -> Result<()> {
    match tokio::fs::remove_dir_all(p).await {
        Ok(()) => return Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        // Some tools leave read-only directories behind (Go's module cache is 0555):
        // make the tree writable and try once more.
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            let dir = p.to_path_buf();
            let _ = tokio::task::spawn_blocking(move || make_dirs_writable(&dir)).await;
        }
        Err(e) => return Err(e).with_context(|| format!("removing {}", p.display())),
    }
    match tokio::fs::remove_dir_all(p).await {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e).with_context(|| format!("removing {}", p.display())),
    }
}

/// Adds owner rwx to every directory under `p`. Never follows symlinks.
fn make_dirs_writable(p: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let Ok(meta) = std::fs::symlink_metadata(p) else {
        return;
    };
    if !meta.is_dir() {
        return;
    }
    let mode = meta.permissions().mode();
    if mode & 0o700 != 0o700 {
        let _ = std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode | 0o700));
    }
    if let Ok(entries) = std::fs::read_dir(p) {
        for entry in entries.flatten() {
            make_dirs_writable(&entry.path());
        }
    }
}

fn truncate(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut cut = max;
    while !s.is_char_boundary(cut) {
        cut -= 1;
    }
    &s[..cut]
}

fn tail(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut start = s.len() - max;
    while !s.is_char_boundary(start) {
        start += 1;
    }
    &s[start..]
}

fn parse_numstat(out: &str) -> Vec<FileStat> {
    out.lines()
        .filter_map(|l| {
            let mut it = l.splitn(3, '\t');
            let (a, d, path) = (it.next()?, it.next()?, it.next()?);
            Some(FileStat {
                path: path.to_string(),
                added: a.parse().ok(),
                removed: d.parse().ok(),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn remove_dir_handles_read_only_directories() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("rm-ro-{}", std::process::id()));
        let inner = root.join("go/pkg/mod/example.com/m@v1");
        std::fs::create_dir_all(&inner).unwrap();
        std::fs::write(inner.join("go.mod"), "module m").unwrap();
        for d in [&inner, &root.join("go/pkg/mod/example.com")] {
            std::fs::set_permissions(d, std::fs::Permissions::from_mode(0o555)).unwrap();
        }
        remove_dir(&root).await.unwrap();
        assert!(!root.exists());
    }

    #[test]
    fn question_stop_prefers_timeout_and_ignores_blank_questions() {
        assert_eq!(
            question_stop(false, Some("Which option?")),
            QuestionStop::Question
        );
        assert_eq!(
            question_stop(true, Some("Which option?")),
            QuestionStop::Timeout
        );
        assert_eq!(question_stop(false, Some("  \n")), QuestionStop::Continue);
        assert_eq!(question_stop(false, None), QuestionStop::Continue);
    }

    #[test]
    fn event_line_updates_usage_activity_and_token_stats() {
        let buf = Arc::new(Mutex::new(Tail::new(4096)));
        let usage = Arc::new(Mutex::new(Usage::default()));
        let activity = Arc::new(Mutex::new(ActivityTracker::new()));
        let stats = Arc::new(Mutex::new(agent_output::TokenStatsAccumulator::default()));
        let guard = Arc::new(Mutex::new(RunGuard::new(None)));
        let notify = Arc::new(Notify::new());
        let lines = [
            r#"{"type":"tool_use","part":{"tool":"read","state":{"status":"completed","title":"a.rs","input":{"filePath":"a.rs"},"output":"hello"}}}"#,
            r#"{"type":"step_finish","part":{"cost":0.0012,"tokens":{"input":1000,"output":200,"reasoning":50,"cache":{"read":800,"write":0}}}}"#,
        ];
        for line in lines {
            handle_event_line(line, &buf, &usage, &activity, &stats, &guard, &notify);
        }
        let u = usage.lock().unwrap().clone();
        assert_eq!(u.steps, 1);
        assert_eq!(u.input_tokens, 1000);
        assert_eq!(u.output_tokens, 200);
        assert_eq!(u.reasoning_tokens, 50);
        assert_eq!(u.cache_read_tokens, 800);
        assert!((u.cost_usd - 0.0012).abs() < 1e-12);
        let a = activity.lock().unwrap().snapshot();
        assert_eq!(a.usage.unwrap().steps, 1);
        assert!(
            a.tail.iter().any(|l| l.contains("▸ read a.rs")),
            "{:?}",
            a.tail
        );
        assert!(buf.lock().unwrap().to_string().contains("▸ read a.rs"));
        let stats = stats.lock().unwrap().clone().finish().unwrap();
        assert_eq!(stats.steps, 1);
        assert_eq!(stats.by_tool.len(), 1);
        assert_eq!(stats.by_tool[0].tool, "read");
    }

    #[tokio::test]
    async fn builtin_review_runs_without_docker_or_checkout() {
        use crate::llm::tests::{Reply, spawn_server, sse};
        use cluster_protocol::{ApiFormat, LlmEndpoint};
        use serde_json::json;

        let root = std::env::temp_dir().join(format!(
            "cluster-builtin-review-{}-{}",
            std::process::id(),
            std::thread::current().name().unwrap_or("t")
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let remote = remote_with_branch(&root);
        let cfg = test_cfg(&root, &remote).await;
        let head = git(&root.join("work"), &["rev-parse", "HEAD"])
            .trim()
            .to_string();
        let mut body = sse(&[
            json!({"choices": [{"delta": {"tool_calls": [{
                "index": 0,
                "id": "c1",
                "function": {
                    "name": "submit_review",
                    "arguments": "{\"verdict\":\"approve\",\"summary\":\"ok\",\"findings\":[]}"
                }
            }]}}]}),
            json!({"choices": [{"delta": {}, "finish_reason": "tool_calls"}]}),
            json!({"choices": [], "usage": {"prompt_tokens": 100, "completion_tokens": 20}}),
        ]);
        body.push_str("data: [DONE]\n\n");
        let (base_url, recorded, _server) = spawn_server(vec![Reply::sse(body)]).await;
        let llm = LlmEndpoint {
            key_name: "test".into(),
            api_format: ApiFormat::OpenaiChat,
            base_url,
            api_key: "secret-key".into(),
            model: "m1".into(),
            context_limit: None,
            output_limit: None,
            effort: None,
            price_input: 2.0,
            price_output: 8.0,
        };
        let assignment = Assignment {
            task_id: 1,
            attempt: 1,
            iteration: 1,
            title: "t".into(),
            repo: "r".into(),
            base_branch: "main".into(),
            branch: "task".into(),
            branch_exists: true,
            prompt: "Review it.".into(),
            verify_cmd: None,
            model: Some("m1".into()),
            timeout_sec: 30,
            sandbox: None,
            llm: Some(llm),
            resources: None,
            token_budget: None,
        };
        let review = ReviewAssignment {
            review_id: 7,
            head_sha: head,
            spec: String::new(),
            acceptance: Vec::new(),
            coder_summary: None,
            files: Vec::new(),
            run: assignment,
            kind: ReviewKind::Review,
            engine: ReviewEngine::Builtin,
            max_steps: Some(5),
        };
        let secrets = Secrets {
            worker_token: "x".into(),
        };
        let refusal = RefusalTracker::default();
        let images = Images::new("docker", Duration::from_secs(1), &cfg.workspace_dir);
        let http = reqwest::Client::new();
        let runner = Runner {
            cfg: &cfg,
            secrets: &secrets,
            http: &http,
            instance: "i",
            refusal: &refusal,
            a: &review.run,
            cancel: CancellationToken::new(),
            shutdown: CancellationToken::new(),
            usage: Default::default(),
            activity: Arc::new(Mutex::new(ActivityTracker::new())),
            token_stats: Default::default(),
            memory: None,
            images: &images,
            slot: None,
        };
        let report = runner.run_review(&review).await.unwrap();
        let result = report.result.expect("review result");
        assert_eq!(result.summary, "ok");
        let usage = report.usage.expect("usage");
        assert_eq!(usage.steps, 1);
        assert!(usage.cost_usd > 0.0);
        assert!(report.token_stats.is_some());
        let reqs = recorded.lock().unwrap();
        let user = reqs[0].body["messages"][1]["content"].as_str().unwrap();
        assert!(user.contains("b.txt"), "{user}");
        assert!(user.contains("task"), "{user}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn tail_keeps_last_bytes() {
        let mut t = Tail::new(5);
        t.push(b"hello ");
        t.push(b"world");
        assert_eq!(t.to_string(), "world");
    }

    #[test]
    fn numstat() {
        let f = parse_numstat("3\t1\tsrc/a.rs\n-\t-\timg.png\n");
        assert_eq!(f.len(), 2);
        assert_eq!((f[0].added, f[0].removed), (Some(3), Some(1)));
        assert_eq!(f[1].added, None);
    }

    #[test]
    fn resolves_each_resource_override_independently() {
        use cluster_protocol::Resources;
        let memory_only = Some(Resources {
            memory_mb: Some(4096),
            cpus: None,
        });
        assert_eq!(resolve_limits(memory_only, 2048, 1.5), (4096, 1.5));
        let cpu_only = Some(Resources {
            memory_mb: None,
            cpus: Some(3.0),
        });
        assert_eq!(resolve_limits(cpu_only, 2048, 1.5), (2048, 3.0));
        assert_eq!(resolve_limits(None, 2048, 1.5), (2048, 1.5));
    }

    #[test]
    fn docker_run_uses_assignment_resources() {
        // The master sends the sandbox's memory/CPU in `resources`; the container must
        // get exactly that as --memory (matching tasks.memory_mb) and --cpus.
        let cfg: Config = toml::from_str(
            r#"
name = "w1"
master_url = "http://localhost"
workspace_dir = "/work"
[agent]
default_model = "m"
memory_mb = 2048
cpus = 1.5
"#,
        )
        .unwrap();
        let ag = &cfg.agent;
        let argv = vec!["echo".to_string(), "hi".to_string()];
        let args = docker_run_args(
            ag,
            &cfg,
            "owner/repo",
            None,
            Path::new("/work/ws/repo"),
            "ai-cluster-w1-t1-a1-agent",
            "img",
            &argv,
            false,
            1000,
            1000,
            true,
            3072,
            3.0,
        );
        let pos = |needle: &str| args.iter().position(|a| a == needle);
        let mem = pos("--memory").unwrap();
        assert_eq!(args[mem + 1], "3072m");
        let cpus = pos("--cpus").unwrap();
        assert_eq!(args[cpus + 1], "3");
        assert_eq!(
            args[pos("--name").unwrap() + 1],
            "ai-cluster-w1-t1-a1-agent"
        );
        let label = pos("--label").unwrap();
        assert_eq!(args[label + 1], "ai-cluster-worker=w1");
    }

    fn cfg_with_role(role: &str) -> Config {
        toml::from_str(&format!(
            r#"
name = "w1"
role = "{role}"
master_url = "http://localhost"
workspace_dir = "/work"
[agent]
default_model = "m"
"#
        ))
        .unwrap()
    }

    fn run_args_for(cfg: &Config, slot: Option<u32>) -> Vec<String> {
        let argv = vec!["echo".to_string()];
        docker_run_args(
            &cfg.agent,
            cfg,
            "owner/repo",
            slot,
            Path::new("/work/ws/repo"),
            "ai-cluster-w1-t1-a1-agent",
            "img",
            &argv,
            false,
            1000,
            1000,
            true,
            2048,
            1.5,
        )
    }

    #[test]
    fn coder_run_mounts_slot_caches() {
        let cfg = cfg_with_role("coder");
        let args = run_args_for(&cfg, Some(2));
        let pos = |needle: &str| args.iter().position(|a| a == needle);
        let v = pos("/work/.cache/owner__repo/slot-2/target:/cache/slot/target").unwrap();
        assert_eq!(args[v - 1], "-v");
        let e = pos("CARGO_TARGET_DIR=/cache/slot/target").unwrap();
        assert_eq!(args[e - 1], "-e");
    }

    #[test]
    fn reviewer_run_has_no_slot_caches() {
        let cfg = cfg_with_role("reviewer");
        let args = run_args_for(&cfg, Some(0));
        assert!(!args.iter().any(|a| a.contains("/cache/slot/")));
        assert!(!args.iter().any(|a| a.contains("CARGO_TARGET_DIR")));
    }

    #[tokio::test]
    async fn oversized_slot_cache_is_cleared() {
        let root = std::env::temp_dir().join(format!(
            "cluster-slot-cap-{}-{}",
            std::process::id(),
            std::thread::current().name().unwrap_or("t")
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("nested")).unwrap();
        std::fs::write(root.join("nested/file"), vec![0u8; 200]).unwrap();
        enforce_slot_cache_cap(&root, 100).await;
        assert!(root.is_dir());
        assert!(std::fs::read_dir(&root).unwrap().next().is_none());

        std::fs::write(root.join("small"), b"12345").unwrap();
        enforce_slot_cache_cap(&root, 100).await;
        assert!(root.join("small").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn dir_size_skips_symlink_root() {
        let root = std::env::temp_dir().join(format!(
            "cluster-slot-root-link-{}-{}",
            std::process::id(),
            std::thread::current().name().unwrap_or("t")
        ));
        let outside = std::env::temp_dir().join(format!(
            "cluster-slot-root-outside-{}-{}",
            std::process::id(),
            std::thread::current().name().unwrap_or("t")
        ));
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&outside);
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("big"), vec![0u8; 500]).unwrap();
        std::os::unix::fs::symlink(&outside, &root).unwrap();
        assert_eq!(dir_size(&root).unwrap(), 0);
        assert!(outside.join("big").exists());
        let _ = std::fs::remove_file(&root);
        let _ = std::fs::remove_dir_all(&outside);
    }

    #[tokio::test]
    async fn slot_cache_size_ignores_symlinks() {
        let root = std::env::temp_dir().join(format!(
            "cluster-slot-link-{}-{}",
            std::process::id(),
            std::thread::current().name().unwrap_or("t")
        ));
        let outside = std::env::temp_dir().join(format!(
            "cluster-slot-outside-{}-{}",
            std::process::id(),
            std::thread::current().name().unwrap_or("t")
        ));
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&outside);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("big"), vec![0u8; 500]).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("link")).unwrap();
        enforce_slot_cache_cap(&root, 100).await;
        assert!(root.join("link").exists());
        assert!(outside.join("big").exists());
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&outside);
    }

    #[tokio::test]
    async fn slot_cache_measurement_times_out() {
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let size = measure_with_timeout(Duration::from_millis(20), move || {
            let _ = rx.recv();
            Ok(1)
        })
        .await;
        let _ = tx.send(());
        assert_eq!(size, None);
    }

    #[test]
    fn utf8_safe_cuts() {
        assert_eq!(truncate("привет", 3), "п");
        assert_eq!(tail("привет", 3), "т");
    }

    #[test]
    fn conflict_section_only_when_requested() {
        let files = vec!["a.rs".to_string(), "b.rs".to_string()];
        let p = with_conflict_section("Do the task.\n", "main", &files);
        assert!(p.starts_with("Do the task.\n\n## The base branch moved\n"));
        assert!(p.contains("`main`"));
        assert!(p.contains("a.rs, b.rs"));
        assert!(p.contains("git merge origin/main"));
    }

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .current_dir(dir)
            .args(["-c", "init.defaultBranch=main"])
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {:?}: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }

    async fn test_cfg(root: &Path, remote: &Path) -> Config {
        let remote_url = format!("file://{}", remote.display());
        let text = format!(
            r#"
name = "test"
master_url = "http://localhost"
workspace_dir = "{}"
[git]
url = "{}"
token_from_master = false
author_name = "Cluster"
author_email = "cluster@example.com"
[agent]
isolation = "none"
default_model = "m"
"#,
            root.join("ws").display(),
            remote_url.replace("{repo}", "r")
        );
        toml::from_str(&text).unwrap()
    }

    /// Bare remote with `main` and a task branch `task` diverging from it.
    fn remote_with_branch(root: &Path) -> std::path::PathBuf {
        let remote = root.join("remote.git");
        std::fs::create_dir_all(&remote).unwrap();
        git(&remote, &["init", "--bare", "-q"]);
        let work = root.join("work");
        std::fs::create_dir_all(&work).unwrap();
        let url = remote.to_str().unwrap();
        git(&work, &["init", "-q"]);
        git(&work, &["remote", "add", "origin", url]);
        std::fs::write(work.join("a.txt"), "base\n").unwrap();
        git(&work, &["add", "."]);
        git(&work, &["commit", "-qm", "base"]);
        git(&work, &["push", "-q", "origin", "main"]);
        git(&work, &["checkout", "-qb", "task"]);
        std::fs::write(work.join("b.txt"), "task\n").unwrap();
        git(&work, &["add", "."]);
        git(&work, &["commit", "-qm", "task"]);
        git(&work, &["push", "-q", "origin", "task"]);
        remote
    }

    fn push_main_change(root: &Path, file: &str, content: &str) {
        let clone = root.join("other");
        let url = format!("file://{}", root.join("remote.git").display());
        git(root, &["clone", "-q", &url, "other"]);
        git(&clone, &["checkout", "-q", "main"]);
        std::fs::write(clone.join(file), content).unwrap();
        git(&clone, &["add", "."]);
        git(&clone, &["commit", "-qm", "main change"]);
        git(&clone, &["push", "-q", "origin", "main"]);
    }

    /// Clones like the worker does, checks out the task branch and returns the repo dir.
    async fn checkout_revision(cfg: &Config, remote: &Path, branch: &str) -> std::path::PathBuf {
        let ws = cfg.workspace_dir.join("t");
        std::fs::create_dir_all(&ws).unwrap();
        let url = format!("file://{}", remote.display());
        let dir = ws.join("repo");
        let out = std::process::Command::new("git")
            .current_dir(&ws)
            .args([
                "clone",
                "-q",
                "--no-tags",
                "--filter=blob:none",
                &url,
                "repo",
            ])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        git(
            &dir,
            &["checkout", "-q", "-B", branch, &format!("origin/{branch}")],
        );
        git(&dir, &["config", "user.name", "Cluster"]);
        git(&dir, &["config", "user.email", "cluster@example.com"]);
        dir
    }

    #[tokio::test]
    async fn sync_reports_up_to_date() {
        let root = std::env::temp_dir().join(format!("cluster-sync-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let remote = remote_with_branch(&root);
        let cfg = test_cfg(&root, &remote).await;
        let repo = checkout_revision(&cfg, &remote, "task").await;
        let g = Git {
            token: None,
            cfg: &cfg,
        };
        let res = sync_base(&g, &repo, "origin/main").await.unwrap();
        assert_eq!(res.report(), "up to date");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn sync_merges_cleanly() {
        let root = std::env::temp_dir().join(format!("cluster-sync-m-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let remote = remote_with_branch(&root);
        push_main_change(&root, "a.txt", "base2\n");
        let cfg = test_cfg(&root, &remote).await;
        let repo = checkout_revision(&cfg, &remote, "task").await;
        let before = git(&repo, &["rev-parse", "HEAD"]);
        let g = Git {
            token: None,
            cfg: &cfg,
        };
        let res = sync_base(&g, &repo, "origin/main").await.unwrap();
        assert_eq!(res.report(), "merged");
        let after = git(&repo, &["rev-parse", "HEAD"]);
        assert_ne!(before, after);
        let parents = git(&repo, &["rev-list", "--parents", "-n", "1", "HEAD"]);
        assert_eq!(parents.split_whitespace().count(), 3);
        assert_eq!(git(&repo, &["status", "--porcelain"]).trim(), "");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn sync_aborts_on_conflict() {
        let root = std::env::temp_dir().join(format!("cluster-sync-c-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let remote = remote_with_branch(&root);
        push_main_change(&root, "b.txt", "main\n");
        let cfg = test_cfg(&root, &remote).await;
        let repo = checkout_revision(&cfg, &remote, "task").await;
        let g = Git {
            token: None,
            cfg: &cfg,
        };
        let res = sync_base(&g, &repo, "origin/main").await.unwrap();
        assert_eq!(res.report(), "conflicts: b.txt");
        assert_eq!(git(&repo, &["status", "--porcelain"]).trim(), "");
        let _ = std::fs::remove_dir_all(&root);
    }
}
