//! Persistence and transitions for the optional reviewer queue.
use cluster_protocol::{
    ClaimRequest, Report, Resources, ReviewEngine, ReviewReport, ReviewResult, ReviewSeverity,
    ReviewVerdict, WorkerRole,
};
use sqlx::{Postgres, Transaction, types::Json};

use crate::{
    config::ReviewConfig,
    db::{self, Db, TaskRow},
};

pub async fn settings(db: &Db, defaults: &ReviewConfig) -> sqlx::Result<ReviewConfig> {
    let value: Option<Json<ReviewConfig>> = sqlx::query_scalar("SELECT value FROM review_settings")
        .fetch_optional(db)
        .await?;
    Ok(value.map_or_else(|| defaults.clone(), |v| v.0))
}

fn normalized_settings(cfg: &ReviewConfig) -> ReviewConfig {
    let mut cfg = cfg.clone();
    if cfg.effort.as_deref() == Some("") {
        cfg.effort = None;
    }
    cfg
}

fn valid_limits(cfg: &ReviewConfig) -> bool {
    (0..=20).contains(&cfg.max_rounds)
        && (1..=1440).contains(&cfg.timeout_min)
        && (64..=1_048_576).contains(&cfg.memory_mb)
        && (0.01..=1024.0).contains(&cfg.cpus)
        && (5..=100).contains(&cfg.max_steps)
        && cfg
            .effort
            .as_deref()
            .is_none_or(|e| ["low", "medium", "high", "xhigh"].contains(&e))
}

pub async fn save_settings(db: &Db, cfg: &ReviewConfig) -> anyhow::Result<()> {
    let cfg = normalized_settings(cfg);
    anyhow::ensure!(valid_limits(&cfg), "некорректные лимиты пред-ревью");

    if cfg.enabled {
        let valid: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM provider_keys WHERE enabled AND $1 = ANY(models))",
        )
        .bind(&cfg.model)
        .fetch_one(db)
        .await?;
        anyhow::ensure!(valid, "выберите модель включённого ключа");
    }
    sqlx::query("INSERT INTO review_settings VALUES (true, $1) ON CONFLICT (singleton) DO UPDATE SET value = EXCLUDED.value")
        .bind(Json(&cfg)).execute(db).await?;
    Ok(())
}

pub(crate) async fn reviewer_online_tx(
    tx: &mut Transaction<'_, Postgres>,
    offline: i64,
) -> sqlx::Result<bool> {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM workers WHERE role = 'reviewer' AND slots_total > 0 AND last_seen > now() - make_interval(secs => $1))")
        .bind(offline as f64)
        .fetch_one(&mut **tx)
        .await
}

pub(crate) async fn queue_answer_tx(
    tx: &mut Transaction<'_, Postgres>,
    task: &TaskRow,
    report: &Report,
    cfg: &ReviewConfig,
) -> sqlx::Result<()> {
    let head_sha = report
        .head_sha
        .clone()
        .or_else(|| task.head_sha.clone())
        .unwrap_or_default();
    sqlx::query("INSERT INTO reviews (task_id, iteration, head_sha, kind, model, timeout_sec, queue_deadline, memory_mb, cpus, engine, max_steps, effort) VALUES ($1,$2,$3,'answer',$4,$5,now() + interval '6 hours',$6,$7,$8,$9,$10)")
        .bind(task.id)
        .bind(task.iteration)
        .bind(&head_sha)
        .bind(&cfg.model)
        .bind(cfg.timeout_min.clamp(1, 1440) as i32 * 60)
        .bind(cfg.memory_mb.clamp(64, 1_048_576) as i64)
        .bind(cfg.cpus.clamp(0.01, 1024.0))
        .bind(cfg.engine.as_str())
        .bind(cfg.max_steps)
        .bind(&cfg.effort)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
enum AfterPush {
    Direct,
    VerifyRetry,
    VerifyFailed,
    Queue,
    Skip(&'static str),
}

// `queue_deadline` is a fixed 6 hours, not the review timeout: with one slow
// review running, the ones waiting behind it must not expire unstarted. A
// missing reviewer is noticed separately (`reviewers_offline`).
const NO_REVIEWER: &str = "нет воркера-ревьюера онлайн";

fn after_push(
    enabled: bool,
    verified: bool,
    retried: bool,
    online: bool,
    assignable: bool,
) -> AfterPush {
    if !enabled {
        AfterPush::Direct
    } else if !verified {
        if retried {
            AfterPush::VerifyFailed
        } else {
            AfterPush::VerifyRetry
        }
    } else if !online {
        AfterPush::Skip(NO_REVIEWER)
    } else if !assignable {
        AfterPush::Skip("не задана модель или отсутствует head_sha")
    } else {
        AfterPush::Queue
    }
}

fn passed(task: &TaskRow, report: &Report) -> bool {
    report
        .verify
        .as_ref()
        .map_or(task.verify_cmd.is_none(), |v| v.passed)
}

pub async fn after_pr(
    db: &Db,
    task: &TaskRow,
    report: &Report,
    cfg: &ReviewConfig,
    offline: i64,
) -> sqlx::Result<()> {
    let mut tx = db.begin().await?;
    let current: bool = sqlx::query_scalar("SELECT true FROM tasks WHERE id = $1 AND status = 'pre_review' AND iteration = $2 FOR UPDATE")
        .bind(task.id).bind(task.iteration).fetch_optional(&mut *tx).await?.unwrap_or(false);
    if !current {
        return Ok(());
    }
    let online = reviewer_online_tx(&mut tx, offline).await?;
    match after_push(
        cfg.enabled && task.review_enabled,
        passed(task, report),
        task.verify_retry,
        online,
        cfg.model.is_some() && report.head_sha.is_some(),
    ) {
        AfterPush::Direct => promote(&mut tx, task.id, None).await?,
        AfterPush::VerifyFailed => {
            promote(&mut tx, task.id, Some("повторная проверка не прошла")).await?
        }
        AfterPush::Skip(reason) => skip(&mut tx, task.id, reason).await?,
        AfterPush::VerifyRetry => {
            let output = report
                .verify
                .as_ref()
                .map_or("нет результата проверки", |v| {
                    v.output_tail.as_str()
                });
            db::request_changes_tx(
                &mut tx,
                task.id,
                &format!("Автоматическая проверка не прошла. Исправьте причину:\n\n{output}"),
                true,
            )
            .await?;
            sqlx::query("UPDATE tasks SET verify_retry = true WHERE id = $1")
                .bind(task.id)
                .execute(&mut *tx)
                .await?;
        }
        AfterPush::Queue => {
            sqlx::query("INSERT INTO reviews (task_id, iteration, head_sha, model, timeout_sec, queue_deadline, memory_mb, cpus, engine, max_steps, effort) VALUES ($1,$2,$3,$4,$5,now() + interval '6 hours',$6,$7,$8,$9,$10)")
                .bind(task.id).bind(task.iteration).bind(&report.head_sha).bind(&cfg.model)
                .bind(cfg.timeout_min.clamp(1, 1440) as i32 * 60).bind(cfg.memory_mb.clamp(64, 1_048_576) as i64)
                .bind(cfg.cpus.clamp(0.01, 1024.0))
                .bind(cfg.engine.as_str()).bind(cfg.max_steps).bind(&cfg.effort)
                .execute(&mut *tx).await?;
            db::add_event_tx(
                &mut tx,
                task.id,
                "pre_review",
                "пред-ревью поставлено в очередь",
            )
            .await?;
        }
    }
    tx.commit().await
}

async fn promote(
    tx: &mut Transaction<'_, Postgres>,
    task: i64,
    note: Option<&str>,
) -> sqlx::Result<()> {
    sqlx::query("UPDATE tasks SET status = 'review', review_note = $2, updated_at = now(), finished_at = now() WHERE id = $1 AND status = 'pre_review'")
        .bind(task).bind(note).execute(&mut **tx).await?;
    db::add_event_tx(tx, task, "pre_review", note.unwrap_or("готово к ревью")).await
}

async fn skip(tx: &mut Transaction<'_, Postgres>, task: i64, reason: &str) -> sqlx::Result<()> {
    promote(tx, task, Some(&format!("пред-ревью пропущено: {reason}"))).await
}

/// Memory reserved by a claim on the built-in engine, which needs almost none.
pub const BUILTIN_REVIEW_MEMORY_MB: i64 = 128;

#[derive(sqlx::FromRow)]
pub struct ClaimedReview {
    pub id: i64,
    pub task_id: i64,
    pub iteration: i32,
    pub head_sha: String,
    pub kind: String,
    pub attempt: i32,
    pub key_id: i32,
    pub model: String,
    pub max_steps: Option<i32>,
    pub effort: Option<String>,
    timeout_sec: i64,
    memory_mb: i64,
    cpus: f64,
    engine: String,
}

impl ClaimedReview {
    pub fn engine(&self) -> ReviewEngine {
        ReviewEngine::parse(&self.engine).unwrap_or_default()
    }
    pub fn timeout_sec(&self) -> u64 {
        self.timeout_sec.max(1) as u64
    }
    pub fn resources(&self) -> Resources {
        Resources {
            memory_mb: Some(self.memory_mb as u64),
            cpus: Some(self.cpus),
        }
    }
}

pub async fn claim(
    db: &Db,
    req: &ClaimRequest,
    lease: i64,
    offline: i64,
) -> sqlx::Result<Option<ClaimedReview>> {
    if req.role != WorkerRole::Reviewer {
        return Ok(None);
    }
    let mut tx = db.begin().await?;
    // Shared with coder claims so the last slot on a key cannot be taken twice.
    sqlx::query("SELECT pg_advisory_xact_lock(724301)")
        .execute(&mut *tx)
        .await?;
    let job = sqlx::query_as(
        "WITH free AS (SELECT k.id, k.models, k.max_concurrent - (SELECT count(*) FROM active_key_runs b WHERE b.key_id = k.id) AS slots FROM provider_keys k WHERE k.enabled),
         need AS (SELECT r.id, r.memory_mb, CASE WHEN r.engine = 'builtin' AND $6 THEN 'builtin' ELSE 'opencode' END AS engine FROM reviews r WHERE r.status = 'queued'),
         pick AS (SELECT n.id, f.id AS key_id, n.engine,
            CASE WHEN n.engine = 'builtin' THEN $7::bigint ELSE n.memory_mb END AS reserved_mb
           FROM reviews r JOIN need n ON n.id = r.id JOIN tasks t ON t.id = r.task_id
           JOIN workers w ON w.name = $1 AND w.role = 'reviewer' AND w.instance IS NOT DISTINCT FROM NULLIF($2, '')
           CROSS JOIN LATERAL (SELECT id FROM free WHERE slots > 0 AND r.model = ANY(models) ORDER BY slots DESC, id LIMIT 1) f
           WHERE t.status = 'pre_review' AND t.iteration = r.iteration
              AND (CASE WHEN r.kind = 'answer' THEN COALESCE(t.head_sha, '') = r.head_sha
                        ELSE t.head_sha = r.head_sha END)
              AND (r.kind <> 'answer' OR $5)
              AND r.status = 'queued' AND r.queue_deadline > statement_timestamp()
              AND w.last_seen > statement_timestamp() - make_interval(secs => $4)
             AND (SELECT count(*) FROM reviews b WHERE b.worker = w.name AND b.status = 'running') < w.slots_total
             AND (w.memory_capacity_mb IS NULL OR
                 (CASE WHEN n.engine = 'builtin' THEN $7::bigint ELSE n.memory_mb END) <= w.memory_capacity_mb -
                 (SELECT COALESCE(sum(COALESCE(b.reserved_mb, b.memory_mb)), 0) FROM reviews b WHERE b.worker = w.name AND b.status = 'running'))
           ORDER BY r.id LIMIT 1 FOR UPDATE OF r SKIP LOCKED)
          UPDATE reviews r SET status = 'running', worker = $1, instance = $2, lease_until = statement_timestamp() + make_interval(secs => $3),
             attempt = attempt + 1, key_id = pick.key_id, started_at = statement_timestamp(),
             deadline = statement_timestamp() + make_interval(secs => r.timeout_sec),
             reserved_mb = pick.reserved_mb
         FROM pick WHERE r.id = pick.id RETURNING r.id, r.task_id, r.iteration, r.head_sha, r.kind, r.attempt, r.key_id, r.model,
          r.timeout_sec::bigint AS timeout_sec, pick.reserved_mb AS memory_mb, r.cpus,
          pick.engine AS engine, r.max_steps, r.effort")
        .bind(&req.worker).bind(&req.instance).bind(lease as f64).bind(offline as f64).bind(req.answers).bind(req.builtin).bind(BUILTIN_REVIEW_MEMORY_MB).fetch_optional(&mut *tx).await?;
    tx.commit().await?;
    Ok(job)
}

pub async fn git_repo(
    db: &Db,
    req: &cluster_protocol::GitTokenRequest,
) -> sqlx::Result<Option<String>> {
    sqlx::query_scalar("SELECT t.repo FROM reviews r JOIN tasks t ON t.id = r.task_id JOIN workers w ON w.name = r.worker
        WHERE r.id = $1 AND r.attempt = $2 AND r.worker = $3 AND r.instance = $4 AND w.role = 'reviewer'
          AND w.instance IS NOT DISTINCT FROM NULLIF($4, '') AND r.status = 'running' AND r.deadline > now()
          AND r.lease_until > now() AND t.status = 'pre_review' AND t.iteration = r.iteration
          AND (CASE WHEN r.kind = 'answer' THEN COALESCE(t.head_sha, '') = r.head_sha
                    ELSE t.head_sha = r.head_sha END)")
        .bind(req.task_id).bind(req.attempt).bind(&req.worker).bind(&req.instance).fetch_optional(db).await
}

fn needs_changes(result: &ReviewResult) -> bool {
    result.verdict == ReviewVerdict::Changes
        && result
            .findings
            .iter()
            .any(|f| f.severity != ReviewSeverity::Minor)
}

#[derive(Debug, PartialEq, Eq)]
enum AfterReview {
    RequestChanges,
    Promote(Option<String>),
}

fn after_review(result: &ReviewResult, rounds: i64, max_rounds: i32) -> AfterReview {
    if !needs_changes(result) {
        AfterReview::Promote(None)
    } else if rounds < i64::from(max_rounds) {
        AfterReview::RequestChanges
    } else {
        AfterReview::Promote(Some(format!("ревьюер не одобрил после {rounds} кругов")))
    }
}

type FinishJob = (i32, Option<i32>, Option<String>, String, bool);

#[derive(Debug, PartialEq, Eq)]
enum ReapAction {
    Keep,
    Retry,
    Skip(&'static str),
}

fn reap_action(offline: bool, timed_out: bool, lost: bool, attempt: i32) -> ReapAction {
    if timed_out {
        ReapAction::Skip("истёк тайм-аут")
    } else if offline {
        ReapAction::Skip(NO_REVIEWER)
    } else if lost && attempt >= 2 {
        ReapAction::Skip("воркер потерян, попытки исчерпаны")
    } else if lost {
        ReapAction::Retry
    } else {
        ReapAction::Keep
    }
}

pub fn format_findings(findings: &[cluster_protocol::ReviewFinding]) -> String {
    findings
        .iter()
        .map(|f| {
            format!(
                "- [{}] {}:{} — {}. Исправление: {}\n",
                f.severity.as_str(),
                f.file,
                f.line,
                f.issue,
                f.fix
            )
        })
        .collect()
}

pub async fn finish(db: &Db, r: &ReviewReport, max_rounds: i32) -> sqlx::Result<()> {
    let mut tx = db.begin().await?;
    // Always lock the task before its review, as cancellation and the reaper do.
    let task: Option<i64> = sqlx::query_scalar("SELECT t.id FROM tasks t JOIN reviews r ON r.task_id = t.id WHERE r.id = $1 FOR UPDATE OF t")
        .bind(r.review_id).fetch_optional(&mut *tx).await?;
    if let Some(task) = task {
        let job: Option<FinishJob> = sqlx::query_as(
            "SELECT r.iteration, r.key_id, r.model, r.kind,
              r.status = 'running' AND r.deadline > now() AND r.lease_until > now()
              AND t.status = 'pre_review' AND t.iteration = r.iteration
              AND (CASE WHEN r.kind = 'answer' THEN COALESCE(t.head_sha, '') = r.head_sha
                        ELSE t.head_sha IS NOT DISTINCT FROM r.head_sha END)
              AND EXISTS (SELECT 1 FROM workers w WHERE w.name = r.worker AND w.role = 'reviewer'
                  AND w.instance IS NOT DISTINCT FROM NULLIF(r.instance, '')) AS live
             FROM reviews r JOIN tasks t ON t.id = r.task_id WHERE r.id = $1 AND r.attempt = $2 AND r.worker = $3 AND r.instance = $4 FOR UPDATE OF r")
            .bind(r.review_id).bind(r.attempt).bind(&r.worker).bind(&r.instance).fetch_optional(&mut *tx).await?;
        if let Some((iteration, key, model, kind, live)) = job {
            if let Some(u) = &r.usage {
                sqlx::query("INSERT INTO usage (task_id, attempt, iteration, worker, model, cost_micro_usd, input_tokens, output_tokens, reasoning_tokens, cache_read_tokens, cache_write_tokens, key_id, role)
                    VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,'reviewer') ON CONFLICT DO NOTHING")
                    .bind(task).bind(r.attempt).bind(iteration).bind(&r.worker).bind(model)
                    .bind((u.cost_usd * 1e6).round() as i64).bind(u.input_tokens as i64).bind(u.output_tokens as i64)
                    .bind(u.reasoning_tokens as i64).bind(u.cache_read_tokens as i64).bind(u.cache_write_tokens as i64).bind(key)
                    .execute(&mut *tx).await?;
            }
            if live {
                if kind == "answer" {
                    let retry = r.answer.is_none() && r.attempt < 2;
                    let summary = r
                        .answer
                        .as_ref()
                        .map(|a| {
                            if a.answered {
                                a.answer.as_str()
                            } else {
                                a.reason.as_str()
                            }
                        })
                        .or(r.error.as_deref());
                    let status = if retry {
                        "queued"
                    } else if r.answer.is_some() {
                        "done"
                    } else {
                        "failed"
                    };
                    sqlx::query("UPDATE reviews SET status = $2, summary = $3, answer = $4, usage = $5, token_stats = $6,
                        finished_at = CASE WHEN $2 = 'queued' THEN NULL ELSE now() END, lease_until = NULL, activity = NULL,
                        queue_deadline = CASE WHEN $2 = 'queued' THEN now() + interval '6 hours' ELSE queue_deadline END,
                        deadline = CASE WHEN $2 = 'queued' THEN NULL ELSE deadline END WHERE id = $1")
                        .bind(r.review_id)
                        .bind(status)
                        .bind(summary)
                        .bind(r.answer.as_ref().map(Json))
                        .bind(r.usage.as_ref().map(Json))
                        .bind(r.token_stats.as_ref().map(Json))
                        .execute(&mut *tx)
                        .await?;
                    match &r.answer {
                        Some(a) if a.answered && !a.answer.trim().is_empty() => {
                            if db::answer_question_tx(
                                &mut tx,
                                task,
                                a.answer.trim(),
                                "reviewer",
                                "pre_review",
                            )
                            .await?
                            .is_none()
                            {
                                tx.rollback().await?;
                                return Ok(());
                            }
                            db::add_event_tx(
                                &mut tx,
                                task,
                                "answered",
                                "ревьюер ответил на вопрос",
                            )
                            .await?;
                        }
                        Some(a) if !a.answered => {
                            let event = format!("ревьюер не смог ответить: {}", a.reason);
                            answer_needs_input(&mut tx, task, &a.reason, &event).await?;
                        }
                        _ if !retry => {
                            answer_needs_input(
                                &mut tx,
                                task,
                                "ревьюер не ответил",
                                "ревьюер не ответил",
                            )
                            .await?;
                        }
                        _ => {}
                    }
                } else {
                    let verdict = r.result.as_ref().map(|v| {
                        if v.verdict == ReviewVerdict::Approve {
                            "approve"
                        } else {
                            "changes"
                        }
                    });
                    let retry = verdict.is_none() && r.attempt < 2;
                    let summary = r
                        .result
                        .as_ref()
                        .map(|v| v.summary.as_str())
                        .or(r.error.as_deref());
                    sqlx::query("UPDATE reviews SET status = $2, verdict = $3, summary = $4, findings = $5, usage = $6, token_stats = $7,
                        finished_at = CASE WHEN $2 = 'queued' THEN NULL ELSE now() END, lease_until = NULL, activity = NULL,
                        queue_deadline = CASE WHEN $2 = 'queued' THEN now() + interval '6 hours' ELSE queue_deadline END,
                        deadline = CASE WHEN $2 = 'queued' THEN NULL ELSE deadline END WHERE id = $1")
                        .bind(r.review_id).bind(if retry { "queued" } else if verdict.is_some() { "done" } else { "failed" })
                        .bind(verdict).bind(summary).bind(Json(r.result.as_ref().map_or(&[][..], |v| v.findings.as_slice())))
                        .bind(r.usage.as_ref().map(Json)).bind(r.token_stats.as_ref().map(Json)).execute(&mut *tx).await?;
                    if let Some(result) = &r.result {
                        let rounds: i64 = sqlx::query_scalar(
                            "SELECT count(*) FROM reviews WHERE task_id = $1 AND changes_requested",
                        )
                        .bind(task)
                        .fetch_one(&mut *tx)
                        .await?;
                        match after_review(result, rounds, max_rounds) {
                            AfterReview::RequestChanges => {
                                db::request_changes_tx(
                                    &mut tx,
                                    task,
                                    &format!(
                                        "Пред-ревью: {}\n{}",
                                        result.summary,
                                        format_findings(&result.findings)
                                    ),
                                    true,
                                )
                                .await?;
                                sqlx::query(
                                    "UPDATE reviews SET changes_requested = true WHERE id = $1",
                                )
                                .bind(r.review_id)
                                .execute(&mut *tx)
                                .await?;
                            }
                            AfterReview::Promote(note) => {
                                promote(&mut tx, task, note.as_deref()).await?
                            }
                        }
                    } else if !retry {
                        skip(&mut tx, task, "две неудачные попытки ревьюера").await?;
                    }
                }
            }
        }
    }
    tx.commit().await
}

async fn answer_needs_input(
    tx: &mut Transaction<'_, Postgres>,
    task: i64,
    note: &str,
    event: &str,
) -> sqlx::Result<()> {
    sqlx::query("UPDATE task_questions SET reviewer_note = $2 WHERE id = (SELECT id FROM task_questions WHERE task_id = $1 AND answer IS NULL ORDER BY id DESC LIMIT 1)")
        .bind(task)
        .bind(note)
        .execute(&mut **tx)
        .await?;
    sqlx::query("UPDATE tasks SET status = 'needs_input', finished_at = now(), updated_at = now(), activity = NULL WHERE id = $1 AND status = 'pre_review'")
        .bind(task)
        .execute(&mut **tx)
        .await?;
    db::add_event_tx(tx, task, "pre_review", event).await
}

fn reviewers_offline(online: bool, uptime: std::time::Duration, offline_sec: i64) -> bool {
    // Allow one extra default heartbeat (10 s) for workers to reconnect after startup.
    !online && uptime >= std::time::Duration::from_secs(offline_sec.max(0) as u64 + 10)
}

pub async fn reap(db: &Db, offline: i64, uptime: std::time::Duration) -> sqlx::Result<u64> {
    let mut tx = db.begin().await?;
    let (online,): (bool,) = sqlx::query_as("SELECT EXISTS (SELECT 1 FROM workers WHERE role = 'reviewer' AND slots_total > 0 AND last_seen > now() - make_interval(secs => $1))")
        .bind(offline as f64).fetch_one(&mut *tx).await?;
    let offline = reviewers_offline(online, uptime, offline);
    let tasks: Vec<i64> = sqlx::query_scalar("SELECT t.id FROM tasks t WHERE t.status = 'pre_review' AND (
        EXISTS (SELECT 1 FROM reviews r WHERE r.task_id = t.id AND r.iteration = t.iteration AND r.status IN ('queued','running')
           AND ($1 OR (CASE WHEN r.status = 'queued' THEN r.queue_deadline ELSE r.deadline END) <= now()
                   OR (r.status = 'running' AND r.lease_until <= now())))
        OR (t.updated_at < now() - interval '2 minutes' AND NOT EXISTS (SELECT 1 FROM reviews r WHERE r.task_id = t.id AND r.iteration = t.iteration)))
         ORDER BY t.id FOR UPDATE SKIP LOCKED").bind(offline).fetch_all(&mut *tx).await?;
    for &task in &tasks {
        let found: Option<(i64, bool, bool, i32, String)> = sqlx::query_as("SELECT r.id,
            (CASE WHEN r.status = 'queued' THEN r.queue_deadline ELSE r.deadline END) <= now(),
            COALESCE(r.lease_until <= now(), false), r.attempt, r.kind
            FROM reviews r JOIN tasks t ON t.id = r.task_id AND t.iteration = r.iteration WHERE r.task_id = $1 AND r.status IN ('queued','running') FOR UPDATE OF r")
            .bind(task).fetch_optional(&mut *tx).await?;
        if let Some((id, timed_out, lost, attempt, kind)) = found {
            match reap_action(offline, timed_out, lost, attempt) {
                ReapAction::Keep => {}
                ReapAction::Retry => {
                    sqlx::query(
                        "UPDATE reviews SET status = 'queued', lease_until = NULL, deadline = NULL, activity = NULL,
                         queue_deadline = now() + interval '6 hours' WHERE id = $1",
                    )
                    .bind(id)
                    .execute(&mut *tx)
                    .await?;
                }
                ReapAction::Skip(reason) => {
                    sqlx::query("UPDATE reviews SET status = 'failed', summary = $2, finished_at = now(), lease_until = NULL, activity = NULL WHERE id = $1")
                        .bind(id).bind(reason).execute(&mut *tx).await?;
                    if kind == "answer" {
                        answer_needs_input(
                            &mut tx,
                            task,
                            "ревьюер не ответил",
                            "ревьюер не ответил",
                        )
                        .await?;
                    } else {
                        skip(&mut tx, task, reason).await?;
                    }
                }
            }
        } else {
            let is_answer: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM reviews r JOIN tasks t ON t.id = r.task_id AND t.iteration = r.iteration WHERE t.id = $1 AND r.kind = 'answer')")
                .bind(task).fetch_one(&mut *tx).await?;
            if is_answer {
                answer_needs_input(&mut tx, task, "ревьюер не ответил", "ревьюер не ответил")
                    .await?;
            } else {
                skip(&mut tx, task, "не удалось поставить проверку в очередь").await?;
            }
        }
    }
    tx.commit().await?;
    Ok(tasks.len() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use cluster_protocol::ReviewFinding;

    #[test]
    fn settings_normalize_empty_effort_and_validate_limits() {
        let empty = ReviewConfig {
            effort: Some(String::new()),
            ..Default::default()
        };
        let normalized = normalized_settings(&empty);
        assert_eq!(normalized.effort, None);
        assert!(valid_limits(&normalized));
        assert!(valid_limits(&ReviewConfig {
            effort: Some("high".into()),
            ..Default::default()
        }));
        assert!(!valid_limits(&ReviewConfig {
            effort: Some("max".into()),
            ..Default::default()
        }));
        assert!(!valid_limits(&ReviewConfig {
            max_steps: 4,
            ..Default::default()
        }));
        assert!(!valid_limits(&ReviewConfig {
            max_steps: 101,
            ..Default::default()
        }));
    }

    #[test]
    fn state_machine() {
        assert_eq!(
            after_push(false, true, false, true, true),
            AfterPush::Direct
        );
        assert_eq!(
            after_push(true, false, false, true, true),
            AfterPush::VerifyRetry
        );
        assert_eq!(
            after_push(true, false, true, true, true),
            AfterPush::VerifyFailed
        );
        assert_eq!(
            after_push(true, true, true, false, true),
            AfterPush::Skip("нет воркера-ревьюера онлайн")
        );
        assert_eq!(after_push(true, true, true, true, true), AfterPush::Queue);
    }

    #[test]
    fn verdicts_and_round_limit() {
        let mut result = ReviewResult {
            verdict: ReviewVerdict::Approve,
            summary: String::new(),
            findings: vec![ReviewFinding {
                severity: ReviewSeverity::Minor,
                file: "src/main.rs".into(),
                line: 12,
                issue: "issue".into(),
                fix: "fix".into(),
            }],
        };
        assert_eq!(after_review(&result, 0, 2), AfterReview::Promote(None));
        result.verdict = ReviewVerdict::Changes;
        assert_eq!(after_review(&result, 0, 2), AfterReview::Promote(None));
        result.findings[0].severity = ReviewSeverity::Major;
        assert_eq!(after_review(&result, 0, 2), AfterReview::RequestChanges);
        assert_eq!(after_push(true, true, false, true, true), AfterPush::Queue);
        assert_eq!(after_review(&result, 1, 2), AfterReview::RequestChanges);
        assert_eq!(
            after_review(&result, 2, 2),
            AfterReview::Promote(Some("ревьюер не одобрил после 2 кругов".into()))
        );
    }

    #[test]
    fn timeout_overrides_retry_and_offline_skips() {
        assert_eq!(reap_action(false, false, true, 1), ReapAction::Retry);
        assert_eq!(
            reap_action(false, true, true, 1),
            ReapAction::Skip("истёк тайм-аут")
        );
        assert_eq!(
            reap_action(true, false, false, 0),
            ReapAction::Skip(NO_REVIEWER)
        );
        assert_eq!(reap_action(false, false, false, 0), ReapAction::Keep);
    }

    #[test]
    fn startup_grace_allows_reviewers_to_reconnect() {
        use std::time::Duration;

        let action = |uptime, online, timed_out| {
            reap_action(
                reviewers_offline(online, Duration::from_secs(uptime), 45),
                timed_out,
                false,
                1,
            )
        };
        assert_eq!(action(0, false, false), ReapAction::Keep);
        assert_eq!(action(54, false, false), ReapAction::Keep);
        assert_eq!(action(55, false, false), ReapAction::Skip(NO_REVIEWER));
        assert_eq!(action(55, true, false), ReapAction::Keep);
        assert_eq!(action(0, false, true), ReapAction::Skip("истёк тайм-аут"));
    }

    /// Run with `DATABASE_URL=... cargo test -p cluster-master review_engine -- --ignored`.
    #[sqlx::test]
    #[ignore = "requires a PostgreSQL test server"]
    async fn review_engine_capacity(db: Db) -> sqlx::Result<()> {
        sqlx::query("INSERT INTO provider_keys (name,base_url,api_key,models,max_concurrent) VALUES ('key','https://example.invalid','test',ARRAY['cheap'],3)")
            .execute(&db).await?;
        sqlx::query("INSERT INTO workers (name,version,slots_total,slots_busy,role,memory_capacity_mb) VALUES ('coder','test',1,0,'coder',NULL),('reviewer','test',2,0,'reviewer',300),('big','test',1,0,'reviewer',3000),('mid','test',2,0,'reviewer',300)")
            .execute(&db).await?;
        let sha = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        for _ in 0..3 {
            let id: i64 = sqlx::query_scalar("INSERT INTO tasks (title,repo,base_branch,branch,spec,timeout_sec,status,head_sha) VALUES ('test','a/b','main','feature','spec',120,'pre_review',$1) RETURNING id")
                .bind(sha).fetch_one(&db).await?;
            sqlx::query("INSERT INTO reviews (task_id, iteration, head_sha, kind, model, timeout_sec, queue_deadline, memory_mb, cpus, engine, max_steps, effort) VALUES ($1,1,$2,'review','cheap',1200,now() + interval '6 hours',1500,1.0,'builtin',40,'high')")
                .bind(id).bind(sha).execute(&db).await?;
        }
        let req = |worker: &str, builtin: bool| ClaimRequest {
            worker: worker.into(),
            instance: String::new(),
            role: WorkerRole::Reviewer,
            answers: true,
            builtin,
        };
        // A built-in worker with 300 MB and two slots reserves 128 MB per job.
        let a = claim(&db, &req("reviewer", true), 90, 45).await?.unwrap();
        assert_eq!(a.engine(), ReviewEngine::Builtin);
        assert_eq!(a.resources().memory_mb, Some(128));
        assert_eq!(a.max_steps, Some(40));
        assert_eq!(a.effort.as_deref(), Some("high"));
        let b = claim(&db, &req("reviewer", true), 90, 45).await?.unwrap();
        assert_eq!(b.engine(), ReviewEngine::Builtin);
        assert_eq!(b.resources().memory_mb, Some(128));
        assert!(claim(&db, &req("reviewer", true), 90, 45).await?.is_none());
        // An old worker on 300 MB takes none; one on 3000 MB takes one as OpenCode.
        assert!(claim(&db, &req("mid", false), 90, 45).await?.is_none());
        let c = claim(&db, &req("big", false), 90, 45).await?.unwrap();
        assert_eq!(c.engine(), ReviewEngine::Opencode);
        assert_eq!(c.resources().memory_mb, Some(1500));
        assert!(claim(&db, &req("big", false), 90, 45).await?.is_none());
        Ok(())
    }

    /// Run with `DATABASE_URL=... cargo test -p cluster-master review_queue -- --ignored`.
    #[sqlx::test]
    #[ignore = "requires a PostgreSQL test server"]
    async fn review_queue(db: Db) -> sqlx::Result<()> {
        let cfg = ReviewConfig {
            enabled: true,
            model: Some("cheap".into()),
            ..Default::default()
        };
        sqlx::query("INSERT INTO provider_keys (name,base_url,api_key,models) VALUES ('key','https://example.invalid','test',ARRAY['cheap'])").execute(&db).await?;
        sqlx::query("INSERT INTO workers (name,version,slots_total,slots_busy,role) VALUES ('coder','test',1,0,'coder'),('reviewer','test',1,0,'reviewer')").execute(&db).await?;
        let id: i64 = sqlx::query_scalar("INSERT INTO tasks (title,repo,base_branch,branch,spec,timeout_sec) VALUES ('test','a/b','main','feature','spec',120) RETURNING id").fetch_one(&db).await?;
        let req = |role, name: &str| ClaimRequest {
            worker: name.into(),
            instance: String::new(),
            role,
            answers: true,
            builtin: false,
        };
        assert!(db::claim(&db, "reviewer", 90).await?.is_none());
        let coder = req(WorkerRole::Coder, "coder");
        let reviewer = req(WorkerRole::Reviewer, "reviewer");
        for iteration in 1..=3 {
            let task = db::claim(&db, "coder", 90).await?.unwrap();
            assert_eq!(task.iteration, iteration);
            let r: Report = serde_json::from_value(serde_json::json!({
                "task_id":id,"attempt":task.attempt,"iteration":iteration,"worker":"coder","outcome":"pushed",
                "head_sha":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","agent_log_tail":"","files":[],"diff":"",
                "diff_truncated":false,"duration_sec":1,
            })).unwrap();
            assert!(
                db::store_report(
                    &db,
                    &r,
                    None,
                    cluster_protocol::TaskStatus::PreReview,
                    None,
                    None,
                )
                .await?
            );
            after_pr(&db, &task, &r, &cfg, 45).await?;
            assert!(claim(&db, &coder, 90, 45).await?.is_none());
            assert!(db::claim(&db, "coder", 90).await?.is_none());
            // Simulate a job queued for most of its wait window without sleeping.
            sqlx::query("UPDATE reviews SET queue_deadline = now() + interval '30 seconds',
                        created_at = now() + interval '30 seconds' - make_interval(secs => timeout_sec)
                        WHERE task_id = $1 AND iteration = $2")
                .bind(id).bind(iteration).execute(&db).await?;
            let job = claim(&db, &reviewer, 90, 45).await?.unwrap();
            assert_eq!(job.timeout_sec(), cfg.timeout_min * 60);
            let full_run_window: bool = sqlx::query_scalar(
                "SELECT deadline = started_at + make_interval(secs => timeout_sec)
                        AND deadline > queue_deadline FROM reviews WHERE id = $1",
            )
            .bind(job.id)
            .fetch_one(&db)
            .await?;
            assert!(full_run_window);
            sqlx::query(
                "UPDATE reviews SET queue_deadline = now() - interval '1 second' WHERE id = $1",
            )
            .bind(job.id)
            .execute(&db)
            .await?;
            sqlx::query("UPDATE workers SET last_seen = now() - interval '1 minute' WHERE role = 'reviewer'")
                .execute(&db).await?;
            // A newly restarted master must not skip a live run after its queue window.
            assert_eq!(reap(&db, 45, std::time::Duration::ZERO).await?, 0);
            sqlx::query("UPDATE workers SET last_seen = now() WHERE role = 'reviewer'")
                .execute(&db)
                .await?;
            finish(
                &db,
                &ReviewReport {
                    review_id: job.id,
                    worker: "reviewer".into(),
                    instance: String::new(),
                    attempt: job.attempt,
                    result: Some(ReviewResult {
                        verdict: ReviewVerdict::Changes,
                        summary: "found a problem".into(),
                        findings: vec![ReviewFinding {
                            severity: ReviewSeverity::Major,
                            file: "file".into(),
                            line: 1,
                            issue: "problem".into(),
                            fix: "fix".into(),
                        }],
                    }),
                    error: None,
                    usage: None,
                    token_stats: None,
                    answer: None,
                },
                cfg.max_rounds,
            )
            .await?;
            let task = db::get_task(&db, id).await?.unwrap();
            if iteration < 3 {
                assert_eq!(task.status, "queued");
                assert_eq!(db::feedback(&db, id).await?.len(), iteration as usize);
            } else {
                assert_eq!(task.status, "review");
                assert_eq!(
                    task.review_note.as_deref(),
                    Some("ревьюер не одобрил после 2 кругов")
                );
            }
        }
        assert_eq!(db::get_reviews(&db, id).await?.len(), 3);
        Ok(())
    }

    async fn test_state(db: &Db, review: ReviewConfig) -> crate::service::AppState {
        use crate::config::{AdminAuth, Config, Secrets};
        use std::sync::Arc;
        let mut cfg: Config = toml::from_str("").unwrap();
        cfg.review = review;
        let gh = crate::github::GitHub::load(
            db.clone(),
            "https://example.invalid",
            "https://example.invalid",
        )
        .await
        .unwrap();
        crate::service::AppState {
            db: db.clone(),
            cfg: Arc::new(cfg),
            secrets: Arc::new(Secrets {
                mcp_token: "test".into(),
                worker_token: "test".into(),
                admin: AdminAuth::Basic {
                    password: "test".into(),
                },
            }),
            gh,
            queued: Arc::new(tokio::sync::Notify::new()),
            template: Arc::new(crate::prompt::BUILTIN_TEMPLATE.to_string()),
            oauth_states: Default::default(),
            mcp_tasks: rmcp::task_manager::TaskManager::new(),
        }
    }

    async fn question_report(
        st: &crate::service::AppState,
        db: &Db,
    ) -> sqlx::Result<(i64, Report)> {
        sqlx::query("INSERT INTO provider_keys (name,base_url,api_key,models) VALUES ('key','https://example.invalid','test',ARRAY['cheap'])")
            .execute(db)
            .await?;
        sqlx::query("INSERT INTO workers (name,version,slots_total,slots_busy,role) VALUES ('coder','test',1,0,'coder'),('reviewer','test',1,0,'reviewer')")
            .execute(db)
            .await?;
        let id: i64 = sqlx::query_scalar("INSERT INTO tasks (title,repo,base_branch,branch,spec,timeout_sec) VALUES ('test','a/b','main','feature','spec',120) RETURNING id")
            .fetch_one(db)
            .await?;
        let task = db::claim(db, "coder", 90).await?.unwrap();
        let report: Report = serde_json::from_value(serde_json::json!({
            "task_id": id, "attempt": task.attempt, "iteration": task.iteration,
            "worker": "coder", "outcome": "question", "head_sha": null,
            "agent_summary": null, "agent_exit_code": 0, "agent_log_tail": "",
            "files": [], "diff": "", "diff_truncated": false, "verify": null,
            "error": null, "duration_sec": 1, "question": "Which option?"
        }))
        .unwrap();
        st.handle_report(report.clone()).await.unwrap();
        Ok((id, report))
    }

    /// Run with `DATABASE_URL=... cargo test -p cluster-master answer_job -- --ignored`.
    #[sqlx::test]
    #[ignore = "requires a PostgreSQL test server"]
    async fn answer_job_answered_requeues_task(db: Db) -> sqlx::Result<()> {
        let cfg = ReviewConfig {
            enabled: true,
            model: Some("cheap".into()),
            ..Default::default()
        };
        let st = test_state(&db, cfg.clone()).await;
        let (id, _) = question_report(&st, &db).await?;
        let task = db::get_task(&db, id).await?.unwrap();
        assert_eq!(task.status, "pre_review");
        let reviews = db::get_reviews(&db, id).await?;
        assert_eq!(reviews.len(), 1);
        assert_eq!(reviews[0].kind, "answer");
        assert_eq!(reviews[0].head_sha, "");
        let old = ClaimRequest {
            worker: "reviewer".into(),
            role: WorkerRole::Reviewer,
            instance: String::new(),
            answers: false,
            builtin: false,
        };
        assert!(claim(&db, &old, 90, 45).await?.is_none());
        let new = ClaimRequest {
            answers: true,
            builtin: false,
            ..old
        };
        let job = claim(&db, &new, 90, 45).await?.unwrap();
        assert_eq!(job.kind, "answer");
        finish(
            &db,
            &ReviewReport {
                review_id: job.id,
                worker: "reviewer".into(),
                instance: String::new(),
                attempt: job.attempt,
                result: None,
                error: None,
                usage: None,
                token_stats: None,
                answer: Some(cluster_protocol::AnswerResult {
                    answered: true,
                    answer: "Use A".into(),
                    reason: "spec says A".into(),
                }),
            },
            cfg.max_rounds,
        )
        .await?;
        let task = db::get_task(&db, id).await?.unwrap();
        assert_eq!(task.status, "queued");
        assert_eq!(task.iteration, 2);
        let questions = db::questions(&db, id).await?;
        assert_eq!(questions[0].answer.as_deref(), Some("Use A"));
        assert_eq!(questions[0].answered_by.as_deref(), Some("reviewer"));
        Ok(())
    }

    /// Run with `DATABASE_URL=... cargo test -p cluster-master answer_job -- --ignored`.
    #[sqlx::test]
    #[ignore = "requires a PostgreSQL test server"]
    async fn answer_job_unanswered_moves_to_needs_input(db: Db) -> sqlx::Result<()> {
        let cfg = ReviewConfig {
            enabled: true,
            model: Some("cheap".into()),
            ..Default::default()
        };
        let st = test_state(&db, cfg.clone()).await;
        let (id, _) = question_report(&st, &db).await?;
        let new = ClaimRequest {
            worker: "reviewer".into(),
            role: WorkerRole::Reviewer,
            instance: String::new(),
            answers: true,
            builtin: false,
        };
        let job = claim(&db, &new, 90, 45).await?.unwrap();
        finish(
            &db,
            &ReviewReport {
                review_id: job.id,
                worker: "reviewer".into(),
                instance: String::new(),
                attempt: job.attempt,
                result: None,
                error: None,
                usage: None,
                token_stats: None,
                answer: Some(cluster_protocol::AnswerResult {
                    answered: false,
                    answer: String::new(),
                    reason: "нужно решение пользователя".into(),
                }),
            },
            cfg.max_rounds,
        )
        .await?;
        let task = db::get_task(&db, id).await?.unwrap();
        assert_eq!(task.status, "needs_input");
        assert!(task.finished_at.is_some());
        let questions = db::questions(&db, id).await?;
        assert_eq!(
            questions[0].reviewer_note.as_deref(),
            Some("нужно решение пользователя")
        );
        let reviews = db::get_reviews(&db, id).await?;
        assert_eq!(reviews[0].status, "done");
        assert_eq!(
            reviews[0].answer.as_ref().map(|a| a.0.answered),
            Some(false)
        );
        Ok(())
    }
}
