//! All SQL lives here. Queries are checked at runtime (no `query!` macros), so
//! the project builds without a live database.

use chrono::{DateTime, Utc};
use cluster_protocol::{Activity, Heartbeat, TaskStatus};
use serde::Serialize;
use sqlx::{FromRow, PgPool, types::Json};

pub type Db = PgPool;

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct TaskRow {
    pub id: i64,
    pub title: String,
    pub repo: String,
    pub base_branch: String,
    pub branch: String,
    pub spec: String,
    pub acceptance: Json<Vec<String>>,
    pub verify_cmd: Option<String>,
    pub model: Option<String>,
    /// Reasoning effort of the agent's model: `low`, `medium`, `high` or
    /// `xhigh`; `None`: the provider's default.
    pub effort: Option<String>,
    pub timeout_sec: i32,
    pub priority: i32,
    pub status: String,
    pub failure_reason: Option<String>,
    pub worker: Option<String>,
    pub attempt: i32,
    pub iteration: i32,
    pub lease_until: Option<DateTime<Utc>>,
    pub head_sha: Option<String>,
    pub pr_number: Option<i32>,
    pub pr_url: Option<String>,
    pub merge_sha: Option<String>,
    pub report: Option<Json<cluster_protocol::Report>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub started_at: Option<DateTime<Utc>>,
    pub finished_at: Option<DateTime<Utc>>,
    /// `None`: legacy task, the worker's own agent config decides the model.
    pub sandbox: Option<String>,
    /// The key whose slot the task holds while running.
    pub key_id: Option<i32>,
    /// Name of `key_id`, filled by `get_task`/`list_tasks`.
    #[sqlx(default)]
    pub key_name: Option<String>,
    /// Only this worker may run the task.
    pub pinned_worker: Option<String>,
    pub review_enabled: bool,
    pub verify_retry: bool,
    pub review_note: Option<String>,
    /// Live progress while the task is running.
    pub activity: Option<Json<Activity>>,
    /// Memory reserved for the task when it was claimed (the task's override,
    /// the sandbox's `memory_mb`, or the worker's default for tasks without a
    /// sandbox).
    pub memory_mb: Option<i32>,
    /// Per-task memory override requested at submit time; `None`: use the sandbox.
    pub memory_request_mb: Option<i64>,
    /// Per-task CPU override requested at submit time; `None`: use the sandbox.
    pub cpus_request: Option<f64>,
    /// Peak memory the agent container used, in MB (from the report or the
    /// running task's samples); `None` when not measured.
    pub memory_peak_mb: Option<i64>,
    /// How a resolved task was closed: `integrated`, `superseded` or `rejected`.
    pub resolution: Option<String>,
    pub resolution_note: Option<String>,
    /// The commit that used the result (`integrated` only).
    pub resolution_commit: Option<String>,
    /// Optional group of related tasks, e.g. `anime-digest-dec22`.
    pub batch_id: Option<String>,
}

impl TaskRow {
    pub fn status(&self) -> TaskStatus {
        TaskStatus::parse(&self.status).unwrap_or(TaskStatus::Failed)
    }
}

/// Every column except the (potentially large) `diff`.
const TASK_COLS: &str = "id, title, repo, base_branch, branch, spec, acceptance, verify_cmd, model, \
    timeout_sec, priority, status, failure_reason, worker, attempt, iteration, lease_until, head_sha, \
    pr_number, pr_url, merge_sha, report, created_at, updated_at, started_at, finished_at, \
    sandbox, key_id, pinned_worker, review_enabled, verify_retry, review_note, activity, memory_mb, memory_peak_mb, effort, memory_request_mb, cpus_request, \
    resolution, resolution_note, resolution_commit, batch_id";

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct WorkerRow {
    pub name: String,
    pub role: String,
    pub version: String,
    pub slots_total: i32,
    pub slots_busy: i32,
    pub first_seen: DateTime<Utc>,
    pub last_seen: DateTime<Utc>,
    /// `None`: an old worker that does not report memory.
    pub memory_capacity_mb: Option<i64>,
    /// Memory this worker's running tasks are actually using right now, in MB
    /// (summed from the workers' container samples). `None` when no task on
    /// this worker reported usage (isolation "none" or an old worker).
    pub memory_used_mb: Option<i64>,
    /// Memory reserved by this worker's running tasks (`SUM(tasks.memory_mb)`).
    pub memory_reserved_mb: i64,
    /// Two live processes recently used this name.
    pub conflict: bool,
}

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct EventRow {
    pub at: DateTime<Utc>,
    pub kind: String,
    pub message: String,
}

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct FeedbackRow {
    pub iteration: i32,
    pub feedback: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct QuestionRow {
    pub id: i64,
    pub iteration: i32,
    pub question: String,
    pub answer: Option<String>,
    pub answered_by: Option<String>,
    pub reviewer_note: Option<String>,
    pub created_at: DateTime<Utc>,
    pub answered_at: Option<DateTime<Utc>>,
}

pub struct NewTask {
    pub title: String,
    pub repo: String,
    pub base_branch: String,
    pub branch_prefix: String,
    pub spec: String,
    pub acceptance: Vec<String>,
    pub verify_cmd: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub sandbox: Option<String>,
    pub pinned_worker: Option<String>,
    pub timeout_sec: i32,
    pub priority: i32,
    pub idempotency_key: Option<String>,
    pub review_enabled: bool,
    pub memory_request_mb: Option<i64>,
    pub cpus_request: Option<f64>,
    pub batch_id: Option<String>,
}

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct ReviewRow {
    pub id: i64,
    pub task_id: i64,
    pub iteration: i32,
    pub head_sha: String,
    pub kind: String,
    pub status: String,
    pub worker: Option<String>,
    pub lease_until: Option<DateTime<Utc>>,
    pub attempt: i32,
    pub verdict: Option<String>,
    pub summary: Option<String>,
    pub findings: Json<Vec<cluster_protocol::ReviewFinding>>,
    pub answer: Option<Json<cluster_protocol::AnswerResult>>,
    pub model: Option<String>,
    pub key_id: Option<i32>,
    #[sqlx(default)]
    pub key_name: Option<String>,
    pub usage: Option<Json<cluster_protocol::Usage>>,
    pub token_stats: Option<Json<cluster_protocol::TokenStats>>,
    pub created_at: DateTime<Utc>,
    pub started_at: Option<DateTime<Utc>>,
    pub finished_at: Option<DateTime<Utc>>,
    pub activity: Option<Json<Activity>>,
    pub memory_peak_mb: Option<i64>,
    #[sqlx(default)]
    pub engine: Option<String>,
}

const REVIEW_COLS: &str = "id, task_id, iteration, head_sha, kind, status, worker, lease_until, attempt, verdict, summary, findings, answer, model, key_id, usage, token_stats, created_at, started_at, finished_at, activity, memory_peak_mb, engine";

pub async fn get_reviews(db: &Db, task_id: i64) -> sqlx::Result<Vec<ReviewRow>> {
    sqlx::query_as(&format!(
        "SELECT {REVIEW_COLS}, (SELECT k.name FROM provider_keys k WHERE k.id = reviews.key_id) AS key_name \
         FROM reviews WHERE task_id = $1 ORDER BY iteration, id"
    ))
    .bind(task_id)
    .fetch_all(db)
    .await
}

pub async fn running_reviews(db: &Db, task_ids: &[i64]) -> sqlx::Result<Vec<ReviewRow>> {
    if task_ids.is_empty() {
        return Ok(Vec::new());
    }
    sqlx::query_as(&format!(
        "SELECT {REVIEW_COLS}, (SELECT k.name FROM provider_keys k WHERE k.id = reviews.key_id) AS key_name \
         FROM reviews WHERE task_id = ANY($1) AND status = 'running' ORDER BY id"
    ))
    .bind(task_ids)
    .fetch_all(db)
    .await
}

pub async fn task_id_by_idempotency_key(db: &Db, key: &str) -> sqlx::Result<Option<i64>> {
    sqlx::query_scalar("SELECT id FROM tasks WHERE idempotency_key = $1")
        .bind(key)
        .fetch_optional(db)
        .await
}

/// Inserts a task, or returns the existing one with the same idempotency key.
/// The bool is `true` when a new task was created.
pub async fn create_task(db: &Db, t: NewTask) -> sqlx::Result<(TaskRow, bool)> {
    if let Some(key) = &t.idempotency_key {
        let existing: Option<TaskRow> = sqlx::query_as(&format!(
            "SELECT {TASK_COLS} FROM tasks WHERE idempotency_key = $1"
        ))
        .bind(key)
        .fetch_optional(db)
        .await?;
        if let Some(row) = existing {
            return Ok((row, false));
        }
    }
    let mut tx = db.begin().await?;
    let id: i64 = sqlx::query_scalar("SELECT nextval(pg_get_serial_sequence('tasks', 'id'))")
        .fetch_one(&mut *tx)
        .await?;
    let branch = format!("{}/task-{}-{}", t.branch_prefix, id, slug(&t.title));
    let row: TaskRow = sqlx::query_as(&format!(
        "INSERT INTO tasks (id, title, repo, base_branch, branch, spec, acceptance, verify_cmd, model, \
          timeout_sec, priority, idempotency_key, sandbox, pinned_worker, review_enabled, effort, \
          memory_request_mb, cpus_request, batch_id) \
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19) RETURNING {TASK_COLS}"
    ))
    .bind(id)
    .bind(&t.title)
    .bind(&t.repo)
    .bind(&t.base_branch)
    .bind(&branch)
    .bind(&t.spec)
    .bind(Json(&t.acceptance))
    .bind(&t.verify_cmd)
    .bind(&t.model)
    .bind(t.timeout_sec)
    .bind(t.priority)
    .bind(&t.idempotency_key)
    .bind(&t.sandbox)
    .bind(&t.pinned_worker)
    .bind(t.review_enabled)
    .bind(&t.effort)
    .bind(t.memory_request_mb)
    .bind(t.cpus_request)
    .bind(&t.batch_id)
    .fetch_one(&mut *tx)
    .await?;
    add_event_tx(&mut tx, id, "created", &format!("в очереди: {}", t.title)).await?;
    tx.commit().await?;
    Ok((row, true))
}

pub use create_task as insert_task;

fn slug(title: &str) -> String {
    let mut s = String::new();
    for c in title.chars() {
        if c.is_ascii_alphanumeric() {
            s.push(c.to_ascii_lowercase());
        } else if !s.ends_with('-') && !s.is_empty() {
            s.push('-');
        }
        if s.len() >= 40 {
            break;
        }
    }
    let s = s.trim_end_matches('-').to_string();
    if s.is_empty() { "change".into() } else { s }
}

pub async fn get_task(db: &Db, id: i64) -> sqlx::Result<Option<TaskRow>> {
    sqlx::query_as(&format!(
        "SELECT {TASK_COLS}, (SELECT k.name FROM provider_keys k WHERE k.id = tasks.key_id) AS key_name \
         FROM tasks WHERE id = $1"
    ))
        .bind(id)
        .fetch_optional(db)
        .await
}

pub async fn get_diff(db: &Db, id: i64) -> sqlx::Result<Option<String>> {
    sqlx::query_scalar("SELECT diff FROM tasks WHERE id = $1")
        .bind(id)
        .fetch_optional(db)
        .await
        .map(Option::flatten)
}

pub async fn list_tasks(db: &Db, status: Option<&str>, limit: i64) -> sqlx::Result<Vec<TaskRow>> {
    list_tasks_filtered(db, status, None, None, limit).await
}

/// Tasks with optional status, repository and batch filters, newest first.
pub async fn list_tasks_filtered(
    db: &Db,
    status: Option<&str>,
    repo: Option<&str>,
    batch_id: Option<&str>,
    limit: i64,
) -> sqlx::Result<Vec<TaskRow>> {
    sqlx::query_as(&format!(
        "SELECT {TASK_COLS}, (SELECT k.name FROM provider_keys k WHERE k.id = tasks.key_id) AS key_name \
         FROM tasks WHERE ($1::text IS NULL OR status = $1) \
           AND ($2::text IS NULL OR repo = $2) \
           AND ($3::text IS NULL OR batch_id = $3) \
         ORDER BY id DESC LIMIT $4"
    ))
    .bind(status)
    .bind(repo)
    .bind(batch_id)
    .bind(limit)
    .fetch_all(db)
    .await
}

pub async fn pending_tasks(db: &Db, repo: Option<&str>) -> sqlx::Result<Vec<TaskRow>> {
    pending_tasks_filtered(db, repo, None).await
}

/// Tasks waiting for a decision, optionally filtered by repository and batch.
pub async fn pending_tasks_filtered(
    db: &Db,
    repo: Option<&str>,
    batch_id: Option<&str>,
) -> sqlx::Result<Vec<TaskRow>> {
    sqlx::query_as(&format!(
        "SELECT {TASK_COLS}, (SELECT k.name FROM provider_keys k WHERE k.id = tasks.key_id) AS key_name \
         FROM tasks WHERE status IN ('review', 'failed', 'needs_input') \
           AND ($1::text IS NULL OR repo = $1) \
           AND ($2::text IS NULL OR batch_id = $2) \
         ORDER BY COALESCE(finished_at, updated_at), id LIMIT 100"
    ))
    .bind(repo)
    .bind(batch_id)
    .fetch_all(db)
    .await
}

#[allow(dead_code)]
pub async fn active_task_count(db: &Db, repo: Option<&str>) -> sqlx::Result<i64> {
    active_task_count_filtered(db, repo, None).await
}

/// Active (`queued`, `running`, `pre_review`) tasks with optional repository
/// and batch filters.
pub async fn active_task_count_filtered(
    db: &Db,
    repo: Option<&str>,
    batch_id: Option<&str>,
) -> sqlx::Result<i64> {
    sqlx::query_scalar(
        "SELECT count(*) FROM tasks WHERE status IN ('queued', 'running', 'pre_review') \
           AND ($1::text IS NULL OR repo = $1) \
           AND ($2::text IS NULL OR batch_id = $2)",
    )
    .bind(repo)
    .bind(batch_id)
    .fetch_one(db)
    .await
}

/// Ids of the newest tasks of a batch, at most `limit`.
pub async fn batch_task_ids(
    db: &Db,
    batch_id: &str,
    repo: Option<&str>,
    limit: i64,
) -> sqlx::Result<Vec<i64>> {
    sqlx::query_scalar(
        "SELECT id FROM tasks WHERE batch_id = $1 AND ($2::text IS NULL OR repo = $2) \
         ORDER BY id DESC LIMIT $3",
    )
    .bind(batch_id)
    .bind(repo)
    .bind(limit)
    .fetch_all(db)
    .await
}

/// Ids of tasks of a repository that are active now, newest first.
pub async fn active_repo_task_ids(db: &Db, repo: &str, limit: i64) -> sqlx::Result<Vec<i64>> {
    sqlx::query_scalar(
        "SELECT id FROM tasks WHERE repo = $1 AND status IN ('queued', 'running', 'pre_review') \
         ORDER BY id DESC LIMIT $2",
    )
    .bind(repo)
    .bind(limit)
    .fetch_all(db)
    .await
}

pub async fn statuses(db: &Db, ids: &[i64]) -> sqlx::Result<Vec<(i64, String)>> {
    sqlx::query_as("SELECT id, status FROM tasks WHERE id = ANY($1) ORDER BY id")
        .bind(ids)
        .fetch_all(db)
        .await
}

/// Atomically hands the oldest queued task to `worker`.
/// Atomically hands the next runnable task to `worker`.
///
/// A task is runnable when (1) for a sandboxed task, an enabled key serving its
/// model has a free slot, and (2) its memory (the task's override, the
/// sandbox's `memory_mb`, or the worker's own default for tasks without a
/// sandbox) fits into what this worker has left: its reported capacity minus
/// the memory of its running tasks.
/// Among runnable tasks the order is priority, then FIFO. While a model's keys
/// are busy its tasks wait and tasks for other models go ahead; tasks of one
/// sandbox keep their order, but a lighter sandbox's task can pass a heavier
/// one while memory is short. Workers that report no capacity are not limited.
pub async fn claim(db: &Db, worker: &str, lease_sec: i64) -> sqlx::Result<Option<TaskRow>> {
    let mut tx = db.begin().await?;
    // Key slots are counted, not locked: serialize claims so two workers never
    // take the last slot of the same key.
    sqlx::query("SELECT pg_advisory_xact_lock(724301)")
        .execute(&mut *tx)
        .await?;
    let pick: Option<(i64, Option<i32>, Option<i32>)> = sqlx::query_as(
        "WITH busy AS ( \
              SELECT key_id, count(*)::int AS n FROM active_key_runs GROUP BY key_id), \
         free AS ( \
             SELECT k.id, k.models, k.max_concurrent - COALESCE(b.n, 0) AS free \
             FROM provider_keys k LEFT JOIN busy b ON b.key_id = k.id \
             WHERE k.enabled AND k.max_concurrent - COALESCE(b.n, 0) > 0) \
         SELECT t.id, \
             CASE WHEN t.sandbox IS NULL THEN NULL ELSE \
                 (SELECT f.id FROM free f WHERE t.model = ANY(f.models) ORDER BY f.free DESC, f.id LIMIT 1) \
             END, \
             COALESCE(t.memory_request_mb, s.memory_mb, w.default_memory_mb)::int \
         FROM tasks t \
         LEFT JOIN sandboxes s ON s.name = t.sandbox \
         LEFT JOIN workers w ON w.name = $1 \
          WHERE t.status = 'queued' \
            AND COALESCE(w.role, 'coder') = 'coder' \
           AND (t.pinned_worker IS NULL OR t.pinned_worker = $1) \
           AND (t.sandbox IS NULL OR EXISTS (SELECT 1 FROM free f WHERE t.model = ANY(f.models))) \
           AND (w.memory_capacity_mb IS NULL \
                OR COALESCE(t.memory_request_mb, s.memory_mb, w.default_memory_mb, 0) <= w.memory_capacity_mb - \
                   (SELECT COALESCE(SUM(r.memory_mb), 0) FROM tasks r \
                    WHERE r.status = 'running' AND r.worker = $1)) \
         ORDER BY t.priority DESC, t.id LIMIT 1",
    )
    .bind(worker)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((task_id, key_id, memory_mb)) = pick else {
        tx.commit().await?;
        return Ok(None);
    };
    let row: Option<TaskRow> = sqlx::query_as(&format!(
        "UPDATE tasks SET status = 'running', worker = $1, attempt = attempt + 1, key_id = $4, memory_mb = $5, \
             started_at = now(), updated_at = now(), failure_reason = NULL, activity = NULL, \
             memory_peak_mb = NULL, \
             lease_until = now() + make_interval(secs => $2) \
         WHERE id = $3 AND status = 'queued' \
         RETURNING {TASK_COLS}"
    ))
    .bind(worker)
    .bind(lease_sec as f64)
    .bind(task_id)
    .bind(key_id)
    .bind(memory_mb)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some(t) = &row {
        add_event_tx(
            &mut tx,
            t.id,
            "started",
            &format!("{worker}: итерация {}, попытка {}", t.iteration, t.attempt),
        )
        .await?;
    }
    tx.commit().await?;
    Ok(row)
}

/// Which process is the worker behind a name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstanceDecision {
    /// This instance owns the name (an old worker without an id always does).
    Accept,
    /// This instance becomes the current one.
    TakeOver,
    /// This instance was here first and is alive again: take the name back.
    Restore,
    /// Another process owns the name: the sender is refused.
    Refuse,
}

/// What the `workers` row currently knows about a name's instances.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Instances<'a> {
    /// The instance that owns the name.
    pub current: Option<&'a str>,
    /// The instance that owned the name before `current`.
    pub previous: Option<&'a str>,
    /// The instance refused because two processes used this name.
    pub rejected: Option<&'a str>,
    /// The current instance heartbeated within `worker_offline_sec`.
    pub current_alive: bool,
}

/// Decides what a heartbeat, claim or git-token request from `instance`
/// means for `st`. A restart (a new process after the old one stopped
/// heartbeating) is a takeover, never a conflict; two live processes with
/// one name are a conflict that refuses the newcomer.
pub fn decide_instance(instance: &str, st: Instances<'_>) -> InstanceDecision {
    if instance.is_empty() || st.current == Some(instance) {
        return InstanceDecision::Accept;
    }
    if st.current.is_none() || !st.current_alive {
        return InstanceDecision::TakeOver;
    }
    if st.rejected == Some(instance) {
        return InstanceDecision::Refuse;
    }
    if st.previous == Some(instance) {
        return InstanceDecision::Restore;
    }
    InstanceDecision::TakeOver
}

#[derive(Debug, FromRow)]
struct InstanceStateRow {
    instance: Option<String>,
    previous_instance: Option<String>,
    rejected_instance: Option<String>,
    current_alive: bool,
}

impl InstanceStateRow {
    fn instances(&self) -> Instances<'_> {
        Instances {
            current: self.instance.as_deref(),
            previous: self.previous_instance.as_deref(),
            rejected: self.rejected_instance.as_deref(),
            current_alive: self.current_alive,
        }
    }
}

const INSTANCE_STATE_SQL: &str = "SELECT instance, previous_instance, rejected_instance, \
     last_seen > now() - make_interval(secs => $2) AS current_alive \
     FROM workers WHERE name = $1";

fn refusal(worker: &str) -> String {
    format!(
        "another worker named {worker} is running; this instance is refused, fix `name` in worker.toml"
    )
}

/// Returns the refusal message when `instance` was refused for this worker
/// name. Old workers without an instance are never refused.
pub async fn refused_instance(
    db: &Db,
    worker: &str,
    instance: &str,
    offline_sec: i64,
) -> sqlx::Result<Option<String>> {
    if instance.is_empty() {
        return Ok(None);
    }
    let state: Option<InstanceStateRow> = sqlx::query_as(INSTANCE_STATE_SQL)
        .bind(worker)
        .bind(offline_sec as f64)
        .fetch_optional(db)
        .await?;
    let Some(s) = state else { return Ok(None) };
    Ok(
        (decide_instance(instance, s.instances()) == InstanceDecision::Refuse)
            .then(|| refusal(worker)),
    )
}

/// What a heartbeat did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HeartbeatOutcome {
    /// Normal heartbeat: leases were extended, `cancel` tasks must stop.
    Accepted(Vec<i64>),
    /// Another process holds this worker name; nothing was extended.
    Refused(String),
}

/// Records the heartbeat, extends leases of tasks the worker still owns and
/// returns the ones it should stop. A heartbeat from a refused instance does
/// not update `last_seen` or leases: its tasks are re-queued by the reaper.
pub async fn heartbeat(
    db: &Db,
    hb: &Heartbeat,
    lease_sec: i64,
    offline_sec: i64,
) -> sqlx::Result<HeartbeatOutcome> {
    let mut tx = db.begin().await?;
    // Serialize heartbeats of one name so two live processes cannot both win.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1))")
        .bind(&hb.worker)
        .execute(&mut *tx)
        .await?;
    let state: Option<InstanceStateRow> = sqlx::query_as(INSTANCE_STATE_SQL)
        .bind(&hb.worker)
        .bind(offline_sec as f64)
        .fetch_optional(&mut *tx)
        .await?;
    let instances = state
        .as_ref()
        .map(InstanceStateRow::instances)
        .unwrap_or_default();
    let decision = decide_instance(&hb.instance, instances);
    if decision == InstanceDecision::Refuse {
        // Keep the conflict mark fresh for the admin, but touch neither
        // `last_seen` nor leases: this process does not keep the name alive.
        sqlx::query(
            "UPDATE workers SET conflict_at = now() WHERE name = $1 AND rejected_instance = $2",
        )
        .bind(&hb.worker)
        .bind(&hb.instance)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        return Ok(HeartbeatOutcome::Refused(refusal(&hb.worker)));
    }
    let new_instance = (!hb.instance.is_empty()).then_some(hb.instance.as_str());
    sqlx::query(
        "INSERT INTO workers (name, version, slots_total, slots_busy, memory_capacity_mb, \
              default_memory_mb, instance, role) \
          VALUES ($1,$2,$3,$4,$5,$6,$7,$8) \
         ON CONFLICT (name) DO UPDATE SET version = $2, slots_total = $3, slots_busy = $4, \
              memory_capacity_mb = $5, default_memory_mb = $6, role = $8, last_seen = now()",
    )
    .bind(&hb.worker)
    .bind(&hb.version)
    .bind(hb.slots_total as i32)
    .bind(hb.running.len() as i32)
    .bind(hb.memory_capacity_mb.map(|v| v as i64))
    .bind(hb.default_memory_mb.map(|v| v as i32))
    .bind(new_instance)
    .bind(hb.role.as_str())
    .execute(&mut *tx)
    .await?;
    match decision {
        InstanceDecision::TakeOver => {
            sqlx::query(
                "UPDATE workers SET instance = $2, previous_instance = $3, \
                     rejected_instance = NULL, conflict_at = NULL WHERE name = $1",
            )
            .bind(&hb.worker)
            .bind(new_instance)
            .bind(instances.current)
            .execute(&mut *tx)
            .await?;
        }
        InstanceDecision::Restore => {
            sqlx::query(
                "UPDATE workers SET instance = $2, previous_instance = $3, rejected_instance = $3, \
                     conflict_at = now() WHERE name = $1",
            )
            .bind(&hb.worker)
            .bind(new_instance)
            .bind(instances.current)
            .execute(&mut *tx)
            .await?;
        }
        InstanceDecision::Accept | InstanceDecision::Refuse => {}
    }

    let ids: Vec<i64> = hb.running.iter().map(|r| r.task_id).collect();
    let attempts: Vec<i32> = hb.running.iter().map(|r| r.attempt).collect();
    let activities: Vec<Option<Json<Activity>>> = hb
        .running
        .iter()
        .map(|r| r.activity.clone().map(Json))
        .collect();
    if hb.role == cluster_protocol::WorkerRole::Reviewer {
        // For reviewers the heartbeat IDs are review IDs, not task IDs.
        let cancel = sqlx::query_scalar(
            "WITH alive AS (UPDATE reviews j SET lease_until = now() + make_interval(secs => $3), \
                 activity = COALESCE(r.activity, j.activity), \
                 memory_peak_mb = GREATEST(j.memory_peak_mb, \
                     NULLIF(r.activity->>'memory_peak_mb', '')::bigint) \
              FROM unnest($4::bigint[], $5::int[], $6::jsonb[]) AS r(id, attempt, activity) \
              WHERE j.id = r.id AND j.attempt = r.attempt AND j.worker = $1 AND j.instance = $2 \
                AND j.status = 'running' AND j.deadline > now() AND j.lease_until > now() \
                AND EXISTS (SELECT 1 FROM tasks t WHERE t.id = j.task_id AND t.status = 'pre_review') \
              RETURNING j.id) SELECT unnest($4::bigint[]) EXCEPT SELECT id FROM alive",
        )
        .bind(&hb.worker)
        .bind(&hb.instance)
        .bind(lease_sec as f64)
        .bind(&ids)
        .bind(&attempts)
        .bind(&activities)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        return Ok(HeartbeatOutcome::Accepted(cancel));
    }
    // Extend leases where the worker still owns the run, and store live
    // progress when the worker reports it (old workers send none). The peak
    // memory in the activity is kept on the task itself, so it survives the
    // activity being cleared.
    sqlx::query(
        "UPDATE tasks t SET lease_until = now() + make_interval(secs => $2), \
             activity = COALESCE(r.activity, t.activity), \
             memory_peak_mb = GREATEST(t.memory_peak_mb, \
                 NULLIF(r.activity->>'memory_peak_mb', '')::bigint) \
         FROM unnest($3::bigint[], $4::int[], $5::jsonb[]) AS r(id, attempt, activity) \
         WHERE t.id = r.id AND t.attempt = r.attempt AND t.worker = $1 AND t.status = 'running'",
    )
    .bind(&hb.worker)
    .bind(lease_sec as f64)
    .bind(&ids)
    .bind(&attempts)
    .bind(&activities)
    .execute(&mut *tx)
    .await?;
    // Anything else the worker is running is no longer its job.
    let cancel: Vec<i64> = sqlx::query_scalar(
        "SELECT r.id FROM unnest($2::bigint[], $3::int[]) AS r(id, attempt) \
         LEFT JOIN tasks t ON t.id = r.id \
         WHERE t.id IS NULL OR t.status <> 'running' OR t.worker <> $1 OR t.attempt <> r.attempt",
    )
    .bind(&hb.worker)
    .bind(&ids)
    .bind(&attempts)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(HeartbeatOutcome::Accepted(cancel))
}

/// Gives every running task a fresh lease (used at master start-up).
pub async fn extend_all_leases(db: &Db, lease_sec: i64) -> sqlx::Result<u64> {
    let mut tx = db.begin().await?;
    let tasks = sqlx::query(
        "UPDATE tasks SET lease_until = now() + make_interval(secs => $1) WHERE status = 'running'",
    )
    .bind(lease_sec as f64)
    .execute(&mut *tx)
    .await?;
    let reviews = sqlx::query(
        "UPDATE reviews SET lease_until = now() + make_interval(secs => $1) WHERE status = 'running' AND deadline > now()",
    )
    .bind(lease_sec as f64)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(tasks.rows_affected() + reviews.rows_affected())
}

/// Re-queues (or fails) running tasks whose lease expired. Returns how many.
pub async fn reap_expired(db: &Db, max_attempts: i32) -> sqlx::Result<u64> {
    let mut tx = db.begin().await?;
    let rows: Vec<(i64, String, Option<String>)> = sqlx::query_as(
        "UPDATE tasks SET \
             status = CASE WHEN attempt >= $1 THEN 'failed' ELSE 'queued' END, \
             failure_reason = CASE WHEN attempt >= $1 THEN 'worker_lost' ELSE NULL END, \
             finished_at = CASE WHEN attempt >= $1 THEN now() ELSE NULL END, \
             lease_until = NULL, activity = NULL, updated_at = now() \
         WHERE status = 'running' AND lease_until < now() \
         RETURNING id, status, worker",
    )
    .bind(max_attempts)
    .fetch_all(&mut *tx)
    .await?;
    for (id, status, worker) in &rows {
        let w = worker.as_deref().unwrap_or("?");
        let msg = if status == "queued" {
            format!("воркер {w} пропал, задача вернулась в очередь")
        } else {
            format!("воркер {w} пропал, попытки исчерпаны")
        };
        add_event_tx(&mut tx, *id, "lease_expired", &msg).await?;
    }
    tx.commit().await?;
    Ok(rows.len() as u64)
}

pub async fn list_workers(db: &Db, offline_sec: i64) -> sqlx::Result<Vec<WorkerRow>> {
    sqlx::query_as(
        "SELECT w.name, w.role, w.version, w.slots_total, w.first_seen, w.last_seen, w.memory_capacity_mb, \
            (w.rejected_instance IS NOT NULL \
                AND w.conflict_at > now() - make_interval(secs => $1)) AS conflict, \
             ((SELECT count(*) FROM tasks t WHERE t.worker = w.name AND t.status = 'running') + \
              (SELECT count(*) FROM reviews r WHERE r.worker = w.name AND r.status = 'running'))::int AS slots_busy, \
            (SELECT COALESCE(SUM(t.memory_mb), 0) FROM tasks t \
                WHERE t.worker = w.name AND t.status = 'running')::bigint + \
              (SELECT COALESCE(SUM(COALESCE(r.reserved_mb, r.memory_mb)), 0)::bigint FROM reviews r \
                WHERE r.worker = w.name AND r.status = 'running') AS memory_reserved_mb, \
            (SELECT SUM(used)::bigint FROM ( \
                SELECT COALESCE((t.activity->>'memory_used_mb')::bigint, 0) AS used \
                  FROM tasks t WHERE t.worker = w.name AND t.status = 'running' \
                     AND t.activity->>'memory_used_mb' IS NOT NULL \
                UNION ALL \
                SELECT COALESCE((r.activity->>'memory_used_mb')::bigint, 0) \
                  FROM reviews r WHERE r.worker = w.name AND r.status = 'running' \
                     AND r.activity->>'memory_used_mb' IS NOT NULL) u) AS memory_used_mb \
         FROM workers w ORDER BY w.name",
    )
    .bind(offline_sec as f64)
    .fetch_all(db)
    .await
}

pub async fn status_counts(db: &Db) -> sqlx::Result<Vec<(String, i64)>> {
    sqlx::query_as("SELECT status, count(*) FROM tasks GROUP BY status")
        .fetch_all(db)
        .await
}

/// The overview tile: merged tasks count together with `resolved` ones whose
/// resolution is `integrated`; `manual` is the integrated part.
pub async fn merged_counts(db: &Db) -> sqlx::Result<(i64, i64)> {
    let (merged, integrated): (i64, i64) = sqlx::query_as(
        "SELECT count(*) FILTER (WHERE status = 'merged'), \
                count(*) FILTER (WHERE status = 'resolved' AND resolution = 'integrated') \
         FROM tasks",
    )
    .fetch_one(db)
    .await?;
    Ok((merged + integrated, integrated))
}

pub async fn add_event(db: &Db, task_id: i64, kind: &str, message: &str) -> sqlx::Result<()> {
    sqlx::query("INSERT INTO task_events (task_id, kind, message) VALUES ($1,$2,$3)")
        .bind(task_id)
        .bind(kind)
        .bind(message)
        .execute(db)
        .await?;
    Ok(())
}

pub(crate) async fn add_event_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    task_id: i64,
    kind: &str,
    message: &str,
) -> sqlx::Result<()> {
    sqlx::query("INSERT INTO task_events (task_id, kind, message) VALUES ($1,$2,$3)")
        .bind(task_id)
        .bind(kind)
        .bind(message)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

pub async fn events(db: &Db, task_id: i64, limit: i64) -> sqlx::Result<Vec<EventRow>> {
    let mut rows: Vec<EventRow> = sqlx::query_as(
        "SELECT at, kind, message FROM task_events WHERE task_id = $1 ORDER BY id DESC LIMIT $2",
    )
    .bind(task_id)
    .bind(limit)
    .fetch_all(db)
    .await?;
    rows.reverse();
    Ok(rows)
}

pub async fn recent_events(db: &Db, limit: i64) -> sqlx::Result<Vec<(i64, EventRow)>> {
    let rows: Vec<(i64, DateTime<Utc>, String, String)> = sqlx::query_as(
        "SELECT task_id, at, kind, message FROM task_events ORDER BY id DESC LIMIT $1",
    )
    .bind(limit)
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(id, at, kind, message)| (id, EventRow { at, kind, message }))
        .collect())
}

pub async fn feedback(db: &Db, task_id: i64) -> sqlx::Result<Vec<FeedbackRow>> {
    sqlx::query_as(
        "SELECT iteration, feedback, created_at FROM task_feedback WHERE task_id = $1 ORDER BY id",
    )
    .bind(task_id)
    .fetch_all(db)
    .await
}

pub async fn questions(db: &Db, task_id: i64) -> sqlx::Result<Vec<QuestionRow>> {
    sqlx::query_as(
        "SELECT id, iteration, question, answer, answered_by, reviewer_note, created_at, answered_at \
         FROM task_questions WHERE task_id = $1 ORDER BY id",
    )
    .bind(task_id)
    .fetch_all(db)
    .await
}

pub async fn pending_questions(db: &Db, task_ids: &[i64]) -> sqlx::Result<Vec<(i64, String)>> {
    if task_ids.is_empty() {
        return Ok(Vec::new());
    }
    sqlx::query_as(
        "SELECT DISTINCT ON (task_id) task_id, question FROM task_questions \
         WHERE task_id = ANY($1) AND answer IS NULL ORDER BY task_id, id DESC",
    )
    .bind(task_ids)
    .fetch_all(db)
    .await
}

pub async fn pending_verdicts(db: &Db, task_ids: &[i64]) -> sqlx::Result<Vec<(i64, String)>> {
    if task_ids.is_empty() {
        return Ok(Vec::new());
    }
    sqlx::query_as(
        "SELECT DISTINCT ON (r.task_id) r.task_id, r.verdict \
         FROM reviews r JOIN tasks t ON t.id = r.task_id \
         WHERE r.task_id = ANY($1) AND r.iteration = t.iteration AND r.verdict IS NOT NULL \
         ORDER BY r.task_id, r.id DESC",
    )
    .bind(task_ids)
    .fetch_all(db)
    .await
}

/// Stores a finished run. Only accepted if the worker still owns this attempt.
/// Returns false when the report is stale (task re-queued or cancelled meanwhile).
/// A question is inserted in the same transaction as the accepted report.
#[allow(dead_code)]
pub async fn store_report(
    db: &Db,
    report: &cluster_protocol::Report,
    diff: Option<&str>,
    new_status: TaskStatus,
    failure_reason: Option<&str>,
    question: Option<&str>,
) -> sqlx::Result<bool> {
    let mut tx = db.begin().await?;
    let stored =
        store_report_tx(&mut tx, report, diff, new_status, failure_reason, question).await?;
    if stored {
        tx.commit().await?;
    }
    Ok(stored)
}

pub(crate) async fn store_report_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    report: &cluster_protocol::Report,
    diff: Option<&str>,
    new_status: TaskStatus,
    failure_reason: Option<&str>,
    question: Option<&str>,
) -> sqlx::Result<bool> {
    let terminal = !new_status.is_active();
    let res = sqlx::query(
        "UPDATE tasks SET status = $1, failure_reason = $2, report = $3, \
             diff = CASE WHEN $4::text IS NULL THEN diff ELSE $4 END, \
             head_sha = COALESCE($5, head_sha), lease_until = NULL, activity = NULL, updated_at = now(), \
             memory_peak_mb = GREATEST(memory_peak_mb, $9), review_note = NULL, \
             finished_at = CASE WHEN $8 THEN now() ELSE NULL END \
         WHERE id = $6 AND attempt = $7 AND status = 'running' AND worker = $10 \
           AND ($11 <= 0 OR iteration = $11)",
    )
    .bind(new_status.as_str())
    .bind(failure_reason)
    .bind(Json(report))
    .bind(diff)
    .bind(&report.head_sha)
    .bind(report.task_id)
    .bind(report.attempt)
    .bind(terminal)
    .bind(report.memory_peak_mb.map(|v| v as i64))
    .bind(&report.worker)
    .bind(report.iteration)
    .execute(&mut **tx)
    .await?;
    if res.rows_affected() != 1 {
        return Ok(false);
    }
    if let Some(question) = question {
        sqlx::query("INSERT INTO task_questions (task_id, iteration, question) VALUES ($1,$2,$3)")
            .bind(report.task_id)
            .bind(report.iteration)
            .bind(question)
            .execute(&mut **tx)
            .await?;
    }
    Ok(true)
}

pub async fn set_pr(db: &Db, id: i64, number: i32, url: &str) -> sqlx::Result<()> {
    sqlx::query("UPDATE tasks SET pr_number = $2, pr_url = $3, updated_at = now() WHERE id = $1")
        .bind(id)
        .bind(number)
        .bind(url)
        .execute(db)
        .await?;
    Ok(())
}

pub async fn fail(db: &Db, id: i64, reason: &str) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE tasks SET status = 'failed', failure_reason = $2, finished_at = now(), updated_at = now(), activity = NULL \
         WHERE id = $1",
    )
    .bind(id)
    .bind(reason)
    .execute(db)
    .await?;
    Ok(())
}

/// review|failed → queued, with the orchestrator's feedback for the next iteration.
pub async fn request_changes(db: &Db, id: i64, feedback: &str) -> sqlx::Result<Option<i32>> {
    let mut tx = db.begin().await?;
    let iteration = request_changes_tx(&mut tx, id, feedback, false).await?;
    tx.commit().await?;
    Ok(iteration)
}

pub(crate) async fn request_changes_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    id: i64,
    feedback: &str,
    automatic: bool,
) -> sqlx::Result<Option<i32>> {
    let iteration: Option<i32> = sqlx::query_scalar(
        "UPDATE tasks SET status = 'queued', iteration = iteration + 1, attempt = 0, failure_reason = NULL, \
             worker = NULL, finished_at = NULL, activity = NULL, updated_at = now(), review_note = NULL \
         WHERE id = $1 AND (CASE WHEN $2 THEN status = 'pre_review' \
                              ELSE status IN ('review', 'failed') END) RETURNING iteration",
    )
    .bind(id)
    .bind(automatic)
    .fetch_optional(&mut **tx)
    .await?;
    if let Some(it) = iteration {
        // Feedback belongs to the iteration it was written about.
        sqlx::query("INSERT INTO task_feedback (task_id, iteration, feedback) VALUES ($1,$2,$3)")
            .bind(id)
            .bind(it - 1)
            .bind(feedback)
            .execute(&mut **tx)
            .await?;
        add_event_tx(
            tx,
            id,
            "changes_requested",
            &format!("доработка, итерация {it}"),
        )
        .await?;
    }
    Ok(iteration)
}

/// needs_input → queued, answering the latest unanswered question.
pub async fn answer_question(
    db: &Db,
    task_id: i64,
    answer: &str,
    answered_by: &str,
) -> sqlx::Result<Option<i32>> {
    let mut tx = db.begin().await?;
    let iteration =
        answer_question_tx(&mut tx, task_id, answer, answered_by, "needs_input").await?;
    if iteration.is_none() {
        tx.rollback().await?;
        return Ok(None);
    }
    tx.commit().await?;
    Ok(iteration)
}

/// Re-queues a task waiting on a question from `from_status`, recording the
/// answer on its latest unanswered question.
pub(crate) async fn answer_question_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    task_id: i64,
    answer: &str,
    answered_by: &str,
    from_status: &str,
) -> sqlx::Result<Option<i32>> {
    let iteration: Option<i32> = sqlx::query_scalar(
        "UPDATE tasks SET status = 'queued', iteration = iteration + 1, attempt = 0, \
             failure_reason = NULL, worker = NULL, finished_at = NULL, activity = NULL, \
             updated_at = now(), review_note = NULL \
         WHERE id = $1 AND status = $2 RETURNING iteration",
    )
    .bind(task_id)
    .bind(from_status)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(it) = iteration else {
        return Ok(None);
    };
    let updated = sqlx::query(
        "UPDATE task_questions SET answer = $2, answered_by = $3, answered_at = now() \
         WHERE id = (SELECT id FROM task_questions \
                     WHERE task_id = $1 AND answer IS NULL ORDER BY id DESC LIMIT 1)",
    )
    .bind(task_id)
    .bind(answer)
    .bind(answered_by)
    .execute(&mut **tx)
    .await?;
    if updated.rows_affected() == 0 {
        return Ok(None);
    }
    add_event_tx(
        tx,
        task_id,
        "answered",
        &format!("ответ на вопрос ({answered_by})"),
    )
    .await?;
    Ok(Some(it))
}

pub async fn mark_merged(db: &Db, id: i64, merge_sha: &str) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE tasks SET status = 'merged', merge_sha = $2, finished_at = now(), updated_at = now(), activity = NULL \
         WHERE id = $1",
    )
    .bind(id)
    .bind(merge_sha)
    .execute(db)
    .await?;
    add_event(db, id, "merged", &format!("смержено ({merge_sha})")).await
}

/// Cancels a task that is not already finished. Returns the row before cancelling.
pub async fn cancel(db: &Db, id: i64, reason: &str) -> sqlx::Result<Option<TaskRow>> {
    let mut tx = db.begin().await?;
    let before = sqlx::query_as(&format!(
        "SELECT {TASK_COLS} FROM tasks WHERE id = $1 FOR UPDATE"
    ))
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    let res = sqlx::query(
        "UPDATE tasks SET status = 'cancelled', failure_reason = $2, lease_until = NULL, \
             finished_at = now(), updated_at = now(), activity = NULL \
         WHERE id = $1 AND status IN ('queued', 'running', 'pre_review', 'review', 'failed', 'needs_input')",
    )
    .bind(id)
    .bind(reason)
    .execute(&mut *tx)
    .await?;
    if res.rows_affected() == 0 {
        return Ok(None);
    }
    sqlx::query("UPDATE reviews SET status = 'failed', summary = $2, finished_at = now(), lease_until = NULL, \
                     activity = NULL WHERE task_id = $1 AND status IN ('queued', 'running')")
        .bind(id).bind(reason).execute(&mut *tx).await?;
    add_event_tx(&mut tx, id, "cancelled", reason).await?;
    tx.commit().await?;
    Ok(before)
}

/// Closes a task without merging it. Returns the row before the change.
/// `note` is already validated; the event text is built here.
pub async fn resolve(
    db: &Db,
    id: i64,
    resolution: &str,
    note: Option<&str>,
    commit: Option<&str>,
) -> sqlx::Result<Option<TaskRow>> {
    let mut tx = db.begin().await?;
    let before = sqlx::query_as(&format!(
        "SELECT {TASK_COLS} FROM tasks WHERE id = $1 FOR UPDATE"
    ))
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    let res = sqlx::query(
        "UPDATE tasks SET status = 'resolved', resolution = $2, resolution_note = $3, \
             resolution_commit = $4, finished_at = COALESCE(finished_at, now()), \
             updated_at = now(), activity = NULL, lease_until = NULL \
         WHERE id = $1 AND status IN ('review', 'failed', 'needs_input', 'cancelled')",
    )
    .bind(id)
    .bind(resolution)
    .bind(note)
    .bind(commit)
    .execute(&mut *tx)
    .await?;
    if res.rows_affected() == 0 {
        return Ok(None);
    }
    sqlx::query(
        "UPDATE reviews SET status = 'failed', finished_at = now(), lease_until = NULL, \
                     activity = NULL WHERE task_id = $1 AND status IN ('queued', 'running')",
    )
    .bind(id)
    .execute(&mut *tx)
    .await?;
    add_event_tx(
        &mut tx,
        id,
        "resolved",
        &resolution_text(resolution, note, commit),
    )
    .await?;
    tx.commit().await?;
    Ok(before)
}

/// The event text and the PR comment of a resolution.
pub fn resolution_text(resolution: &str, note: Option<&str>, commit: Option<&str>) -> String {
    let mut s = match resolution {
        "integrated" => match commit {
            Some(c) => format!("использовано в {c}"),
            None => "использовано".to_string(),
        },
        "superseded" => "заменено".to_string(),
        _ => "отклонено".to_string(),
    };
    if let Some(n) = note {
        s.push_str(" — ");
        s.push_str(n);
    }
    s
}

#[cfg(test)]
mod tests {
    use super::{InstanceDecision, Instances, decide_instance, slug};

    fn inst<'a>(
        current: Option<&'a str>,
        previous: Option<&'a str>,
        rejected: Option<&'a str>,
        current_alive: bool,
    ) -> Instances<'a> {
        Instances {
            current,
            previous,
            rejected,
            current_alive,
        }
    }

    #[test]
    fn slugs() {
        assert_eq!(slug("Add /health endpoint!"), "add-health-endpoint");
        assert_eq!(slug("Починить логин"), "change");
        assert_eq!(slug("fix: login (v2)"), "fix-login-v2");
    }

    #[test]
    fn first_instance_takes_the_name() {
        assert_eq!(
            decide_instance("a", inst(None, None, None, false)),
            InstanceDecision::TakeOver
        );
    }

    #[test]
    fn same_instance_is_accepted() {
        assert_eq!(
            decide_instance("a", inst(Some("a"), None, None, true)),
            InstanceDecision::Accept
        );
        assert_eq!(
            decide_instance("a", inst(Some("a"), Some("b"), Some("b"), true)),
            InstanceDecision::Accept
        );
        assert_eq!(
            decide_instance("a", inst(Some("a"), Some("b"), Some("b"), false)),
            InstanceDecision::Accept
        );
    }

    #[test]
    fn old_worker_without_instance_is_always_accepted() {
        let states = [
            inst(None, None, None, false),
            inst(Some("a"), Some("b"), Some("b"), true),
            inst(Some("a"), Some("b"), Some(""), true),
        ];
        for st in states {
            assert_eq!(decide_instance("", st), InstanceDecision::Accept);
        }
    }

    #[test]
    fn restart_after_stop_is_a_takeover_not_a_conflict() {
        // A stopped heartbeating: its row is stale, B takes over.
        assert_eq!(
            decide_instance("b", inst(Some("a"), None, None, false)),
            InstanceDecision::TakeOver
        );
        // A stale current never gets a conflict mark either.
        assert_eq!(
            decide_instance("b", inst(Some("a"), Some("a"), None, false)),
            InstanceDecision::TakeOver
        );
    }

    #[test]
    fn two_live_workers_with_one_name() {
        // A is alive and current, B starts: B becomes current, A goes to previous.
        assert_eq!(
            decide_instance("b", inst(Some("a"), None, None, true)),
            InstanceDecision::TakeOver
        );
        // A heartbeats again: it was first, so it takes the name back.
        let after_takeover = inst(Some("b"), Some("a"), None, true);
        assert_eq!(
            decide_instance("a", after_takeover),
            InstanceDecision::Restore
        );
        // B, the newcomer, is now refused while A is alive.
        let after_restore = inst(Some("a"), Some("b"), Some("b"), true);
        assert_eq!(
            decide_instance("b", after_restore),
            InstanceDecision::Refuse
        );
        assert_eq!(
            decide_instance("a", after_restore),
            InstanceDecision::Accept
        );
        // A third new process takes over while the current one is alive.
        assert_eq!(
            decide_instance("c", after_restore),
            InstanceDecision::TakeOver
        );
    }

    #[test]
    fn rejected_instance_recovers_once_the_other_is_gone() {
        let conflict = inst(Some("a"), Some("b"), Some("b"), true);
        assert_eq!(decide_instance("b", conflict), InstanceDecision::Refuse);
        let gone = inst(Some("a"), Some("b"), Some("b"), false);
        assert_eq!(decide_instance("b", gone), InstanceDecision::TakeOver);
    }

    /// Run with `DATABASE_URL=... cargo test -p cluster-master claim_uses_task_memory_override -- --ignored`.
    #[sqlx::test]
    #[ignore = "requires a PostgreSQL test server"]
    async fn claim_uses_task_memory_override(db: crate::db::Db) -> sqlx::Result<()> {
        use super::{claim, request_changes};

        sqlx::query(
            "INSERT INTO workers (name,version,slots_total,slots_busy,role,memory_capacity_mb,default_memory_mb) \
             VALUES ('coder','test',1,0,'coder',8192,2048)",
        )
        .execute(&db)
        .await?;
        let too_heavy: i64 = sqlx::query_scalar(
            "INSERT INTO tasks (title,repo,base_branch,branch,spec,timeout_sec,priority,memory_request_mb) \
             VALUES ('heavy','a/b','main','feature','spec',120,10,9000) RETURNING id",
        )
        .fetch_one(&db)
        .await?;
        let overridden: i64 = sqlx::query_scalar(
            "INSERT INTO tasks (title,repo,base_branch,branch,spec,timeout_sec,memory_request_mb,cpus_request) \
             VALUES ('override','a/b','main','feature','spec',120,4096,3.5) RETURNING id",
        )
        .fetch_one(&db)
        .await?;
        let plain: i64 = sqlx::query_scalar(
            "INSERT INTO tasks (title,repo,base_branch,branch,spec,timeout_sec) \
             VALUES ('plain','a/b','main','feature','spec',120) RETURNING id",
        )
        .fetch_one(&db)
        .await?;

        let t = claim(&db, "coder", 90).await?.unwrap();
        assert_eq!(t.id, overridden);
        assert_eq!(t.memory_mb, Some(4096));
        assert_eq!(t.memory_request_mb, Some(4096));
        assert_eq!(t.cpus_request, Some(3.5));

        sqlx::query("UPDATE tasks SET status = 'review' WHERE id = $1")
            .bind(overridden)
            .execute(&db)
            .await?;
        assert_eq!(request_changes(&db, overridden, "fix").await?, Some(2));
        let t = claim(&db, "coder", 90).await?.unwrap();
        assert_eq!(t.id, overridden);
        assert_eq!(t.memory_mb, Some(4096));
        assert_eq!(t.cpus_request, Some(3.5));

        let p = claim(&db, "coder", 90).await?.unwrap();
        assert_eq!(p.id, plain);
        assert_eq!(p.memory_mb, Some(2048));
        assert_eq!(p.memory_request_mb, None);
        assert_eq!(p.cpus_request, None);

        // The over-capacity task stays queued.
        let heavy = super::get_task(&db, too_heavy).await?.unwrap();
        assert_eq!(heavy.status, "queued");
        Ok(())
    }

    /// Run with `DATABASE_URL=... cargo test -p cluster-master reviewer_heartbeat -- --ignored`.
    #[sqlx::test]
    #[ignore = "requires a PostgreSQL test server"]
    async fn reviewer_heartbeat_stores_and_clears_activity(db: crate::db::Db) -> sqlx::Result<()> {
        use super::{HeartbeatOutcome, get_reviews, heartbeat};
        use cluster_protocol::{Activity, Heartbeat, ReviewReport, RunningTask, WorkerRole};

        let task_id: i64 = sqlx::query_scalar(
            "INSERT INTO tasks (title,repo,base_branch,branch,spec,timeout_sec,status,head_sha) \
             VALUES ('test','a/b','main','feature','spec',120,'pre_review','aaaaaaaa') RETURNING id",
        )
        .fetch_one(&db)
        .await?;
        let review_id: i64 = sqlx::query_scalar(
            "INSERT INTO reviews (task_id,iteration,head_sha,status,worker,instance,attempt,timeout_sec, \
                 queue_deadline,deadline,memory_mb,cpus,lease_until) \
             VALUES ($1,1,'aaaaaaaa','running','reviewer','inst',1,120,now(),now() + interval '5 minutes', \
                 512,1.0,now() + interval '5 minutes') RETURNING id",
        )
        .bind(task_id)
        .fetch_one(&db)
        .await?;
        let activity = |used, peak| Activity {
            phase: "agent".into(),
            steps: 3,
            memory_used_mb: Some(used),
            memory_peak_mb: Some(peak),
            ..Activity::default()
        };
        let hb = |a| Heartbeat {
            worker: "reviewer".into(),
            role: WorkerRole::Reviewer,
            instance: "inst".into(),
            version: "test".into(),
            slots_total: 1,
            running: vec![RunningTask {
                task_id: review_id,
                attempt: 1,
                activity: Some(a),
            }],
            builds: vec![],
            memory_capacity_mb: None,
            default_memory_mb: None,
        };
        assert!(matches!(
            heartbeat(&db, &hb(activity(200, 300)), 90, 45).await?,
            HeartbeatOutcome::Accepted(_)
        ));
        let review = get_reviews(&db, task_id).await?.remove(0);
        assert_eq!(
            review.activity.as_ref().and_then(|a| a.0.memory_used_mb),
            Some(200)
        );
        assert_eq!(review.memory_peak_mb, Some(300));

        assert!(matches!(
            heartbeat(&db, &hb(activity(250, 350)), 90, 45).await?,
            HeartbeatOutcome::Accepted(_)
        ));
        let review = get_reviews(&db, task_id).await?.remove(0);
        assert_eq!(
            review.activity.as_ref().and_then(|a| a.0.memory_used_mb),
            Some(250)
        );
        assert_eq!(review.memory_peak_mb, Some(350));

        crate::review::finish(
            &db,
            &ReviewReport {
                review_id,
                worker: "reviewer".into(),
                instance: "inst".into(),
                attempt: 1,
                result: None,
                error: None,
                usage: None,
                token_stats: None,
                answer: None,
            },
            2,
        )
        .await?;
        let review = get_reviews(&db, task_id).await?.remove(0);
        assert_eq!(review.status, "queued");
        assert!(review.activity.is_none());
        assert_eq!(review.memory_peak_mb, Some(350));
        Ok(())
    }

    /// Run with `DATABASE_URL=... cargo test -p cluster-master answer_question_requeues -- --ignored`.
    #[sqlx::test]
    #[ignore = "requires a PostgreSQL test server"]
    async fn answer_question_requeues_and_stores_answer(db: crate::db::Db) -> sqlx::Result<()> {
        use super::answer_question;

        let id: i64 = sqlx::query_scalar(
            "INSERT INTO tasks (title,repo,base_branch,branch,spec,timeout_sec,status,iteration,attempt) \
             VALUES ('q','a/b','main','feature','spec',120,'needs_input',1,1) RETURNING id",
        )
        .fetch_one(&db)
        .await?;
        sqlx::query("INSERT INTO task_questions (task_id, iteration, question) VALUES ($1,1,$2)")
            .bind(id)
            .bind("Which option?")
            .execute(&db)
            .await?;

        assert_eq!(
            answer_question(&db, id, "Option A", "orchestrator").await?,
            Some(2)
        );
        let t = super::get_task(&db, id).await?.unwrap();
        assert_eq!(t.status, "queued");
        assert_eq!(t.iteration, 2);
        assert_eq!(t.attempt, 0);
        let (answer, by): (Option<String>, Option<String>) =
            sqlx::query_as("SELECT answer, answered_by FROM task_questions WHERE task_id = $1")
                .bind(id)
                .fetch_one(&db)
                .await?;
        assert_eq!(answer.as_deref(), Some("Option A"));
        assert_eq!(by.as_deref(), Some("orchestrator"));
        assert_eq!(
            answer_question(&db, id, "Again", "orchestrator").await?,
            None
        );
        Ok(())
    }
}

/// Summed cost and tokens.
#[derive(Debug, Clone, Default, PartialEq, FromRow, Serialize)]
pub struct UsageTotals {
    pub cost_micro_usd: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub reasoning_tokens: i64,
    pub cache_read_tokens: i64,
    pub cache_write_tokens: i64,
    pub runs: i64,
}

impl UsageTotals {
    pub fn cost_usd(&self) -> f64 {
        self.cost_micro_usd as f64 / 1e6
    }
    /// Every token the provider counted. OpenCode reports cached prompt
    /// tokens separately from `input`, so they are added back here: providers
    /// that sell token packages usually bill them too.
    pub fn tokens(&self) -> i64 {
        self.input_tokens
            + self.cache_read_tokens
            + self.cache_write_tokens
            + self.output_tokens
            + self.reasoning_tokens
    }

    /// Кэш-хит: cache_read / (input + cache_read + cache_write), in percent.
    pub fn cache_hit_percent(&self) -> Option<f64> {
        let context = self.input_tokens + self.cache_read_tokens + self.cache_write_tokens;
        (context > 0).then(|| self.cache_read_tokens as f64 * 100.0 / context as f64)
    }
}

#[derive(Debug, Clone, FromRow)]
pub struct UsageGroup {
    pub key_name: Option<String>,
    pub model: Option<String>,
    #[sqlx(flatten)]
    pub totals: UsageTotals,
}

const USAGE_SUMS: &str = "COALESCE(SUM(cost_micro_usd),0)::bigint AS cost_micro_usd, \
    COALESCE(SUM(input_tokens),0)::bigint AS input_tokens, \
    COALESCE(SUM(output_tokens),0)::bigint AS output_tokens, \
    COALESCE(SUM(reasoning_tokens),0)::bigint AS reasoning_tokens, \
    COALESCE(SUM(cache_read_tokens),0)::bigint AS cache_read_tokens, \
    COALESCE(SUM(cache_write_tokens),0)::bigint AS cache_write_tokens, \
    count(*) AS runs";

/// Records one run's usage. Idempotent per (task, attempt, iteration), so a
/// retried report is not counted twice.
pub async fn record_usage(
    db: &Db,
    task_id: i64,
    iteration: i32,
    key_id: Option<i32>,
    report: &cluster_protocol::Report,
) -> sqlx::Result<()> {
    let Some(u) = &report.usage else {
        return Ok(());
    };
    sqlx::query(
        "INSERT INTO usage (task_id, attempt, iteration, worker, model, cost_micro_usd, input_tokens, \
             output_tokens, reasoning_tokens, cache_read_tokens, cache_write_tokens, key_id) \
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12) ON CONFLICT DO NOTHING",
    )
    .bind(task_id)
    .bind(report.attempt)
    .bind(iteration)
    .bind(&report.worker)
    .bind(&report.model)
    .bind((u.cost_usd * 1e6).round() as i64)
    .bind(u.input_tokens as i64)
    .bind(u.output_tokens as i64)
    .bind(u.reasoning_tokens as i64)
    .bind(u.cache_read_tokens as i64)
    .bind(u.cache_write_tokens as i64)
    .bind(key_id)
    .execute(db)
    .await?;
    Ok(())
}

pub async fn task_usage(db: &Db, task_id: i64) -> sqlx::Result<UsageTotals> {
    sqlx::query_as(&format!(
        "SELECT {USAGE_SUMS} FROM usage WHERE task_id = $1"
    ))
    .bind(task_id)
    .fetch_one(db)
    .await
}

pub async fn usage_by_task(
    db: &Db,
    ids: &[i64],
) -> sqlx::Result<std::collections::HashMap<i64, UsageTotals>> {
    #[derive(FromRow)]
    struct Row {
        task_id: i64,
        #[sqlx(flatten)]
        totals: UsageTotals,
    }
    let rows: Vec<Row> = sqlx::query_as(&format!(
        "SELECT task_id, {USAGE_SUMS} FROM usage WHERE task_id = ANY($1) GROUP BY task_id"
    ))
    .bind(ids)
    .fetch_all(db)
    .await?;
    Ok(rows.into_iter().map(|r| (r.task_id, r.totals)).collect())
}

/// Totals since a moment (`None`: all time).
pub async fn usage_since(db: &Db, since: Option<DateTime<Utc>>) -> sqlx::Result<UsageTotals> {
    sqlx::query_as(&format!(
        "SELECT {USAGE_SUMS} FROM usage WHERE $1::timestamptz IS NULL OR at >= $1"
    ))
    .bind(since)
    .fetch_one(db)
    .await
}

/// Totals per provider key and model since a moment (`None`: all time).
pub async fn usage_groups_since(
    db: &Db,
    since: Option<DateTime<Utc>>,
) -> sqlx::Result<Vec<UsageGroup>> {
    sqlx::query_as(&format!(
        "SELECT k.name AS key_name, usage.model, {USAGE_SUMS} \
         FROM usage LEFT JOIN provider_keys k ON k.id = usage.key_id \
         WHERE $1::timestamptz IS NULL OR at >= $1 \
         GROUP BY k.name, usage.model ORDER BY k.name NULLS LAST, usage.model NULLS LAST"
    ))
    .bind(since)
    .fetch_all(db)
    .await
}

/// A day of the usage chart, serialised as section 12 of the design:
/// `{ day, cost_usd, tokens, runs }`.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct UsageDayOut {
    pub day: String,
    pub cost_usd: f64,
    pub tokens: i64,
    pub runs: i64,
}

/// 14 ascending UTC days ending at `today`; days missing from `rows` are zero.
pub fn fill_days(
    rows: &[(chrono::NaiveDate, UsageTotals)],
    today: chrono::NaiveDate,
) -> Vec<UsageDayOut> {
    let first = today - chrono::Duration::days(13);
    (0..14)
        .map(|i| {
            let day = first + chrono::Duration::days(i);
            let totals = rows
                .iter()
                .find(|(d, _)| *d == day)
                .map(|(_, t)| t)
                .cloned()
                .unwrap_or_default();
            UsageDayOut {
                day: day.format("%Y-%m-%d").to_string(),
                cost_usd: totals.cost_usd(),
                tokens: totals.tokens(),
                runs: totals.runs,
            }
        })
        .collect()
}

/// One UTC day of usage.
#[derive(Debug, Clone, PartialEq, FromRow)]
pub struct UsageDay {
    pub day: chrono::NaiveDate,
    #[sqlx(flatten)]
    pub totals: UsageTotals,
}

/// Totals per UTC day since a moment (`None`: all time), ascending by day.
/// Days without runs are absent.
pub async fn usage_by_day(db: &Db, since: Option<DateTime<Utc>>) -> sqlx::Result<Vec<UsageDay>> {
    sqlx::query_as(&format!(
        "SELECT (at AT TIME ZONE 'UTC')::date AS day, {USAGE_SUMS} \
         FROM usage WHERE $1::timestamptz IS NULL OR at >= $1 \
         GROUP BY 1 ORDER BY 1"
    ))
    .bind(since)
    .fetch_all(db)
    .await
}

#[cfg(test)]
mod usage_tests {
    use super::{UsageTotals, fill_days};
    use chrono::NaiveDate;

    fn day(text: &str) -> NaiveDate {
        NaiveDate::parse_from_str(text, "%Y-%m-%d").unwrap()
    }

    fn row(text: &str, cost: f64, runs: i64) -> (NaiveDate, UsageTotals) {
        (
            day(text),
            UsageTotals {
                cost_micro_usd: (cost * 1e6).round() as i64,
                runs,
                ..UsageTotals::default()
            },
        )
    }

    #[test]
    fn fill_days_has_fourteen_ascending_days_ending_today() {
        let out = fill_days(&[], day("2026-12-21"));
        assert_eq!(out.len(), 14);
        assert_eq!(out.first().unwrap().day, "2026-12-08");
        assert_eq!(out.last().unwrap().day, "2026-12-21");
        for (i, d) in out.iter().enumerate() {
            let expected = (day("2026-12-08") + chrono::Duration::days(i as i64))
                .format("%Y-%m-%d")
                .to_string();
            assert_eq!(d.day, expected);
            assert_eq!(d.cost_usd, 0.0);
            assert_eq!(d.tokens, 0);
            assert_eq!(d.runs, 0);
        }
    }

    #[test]
    fn fill_days_keeps_values_and_zeros_the_gaps() {
        let rows = vec![row("2026-12-08", 1.5, 2), row("2026-12-21", 0.25, 1)];
        let out = fill_days(&rows, day("2026-12-21"));
        assert_eq!(out.len(), 14);
        assert_eq!(out[0].day, "2026-12-08");
        assert_eq!(out[0].cost_usd, 1.5);
        assert_eq!(out[0].runs, 2);
        assert_eq!(out[13].day, "2026-12-21");
        assert_eq!(out[13].cost_usd, 0.25);
        assert_eq!(out[13].runs, 1);
        for d in &out[1..13] {
            assert_eq!(d.cost_usd, 0.0, "{}", d.day);
            assert_eq!(d.runs, 0, "{}", d.day);
        }
    }

    #[test]
    fn fill_days_drops_days_outside_the_window() {
        let rows = vec![row("2026-12-01", 1.0, 1), row("2026-12-14", 2.0, 3)];
        let out = fill_days(&rows, day("2026-12-21"));
        assert_eq!(out.len(), 14);
        assert_eq!(out[6].day, "2026-12-14");
        assert_eq!(out[6].runs, 3);
        assert_eq!(out.iter().map(|d| d.runs).sum::<i64>(), 3);
    }

    /// Run with `DATABASE_URL=... cargo test -p cluster-master usage_by_day_splits_on_utc_midnight -- --ignored`.
    #[sqlx::test]
    #[ignore = "requires a PostgreSQL test server"]
    async fn usage_by_day_splits_on_utc_midnight(db: crate::db::Db) -> sqlx::Result<()> {
        use super::usage_by_day;

        let task_id: i64 = sqlx::query_scalar(
            "INSERT INTO tasks (title,repo,base_branch,branch,spec,timeout_sec) \
             VALUES ('t','a/b','main','feature','spec',120) RETURNING id",
        )
        .fetch_one(&db)
        .await?;
        for (at, cost, iteration) in [
            ("2026-12-19 23:59:59+00", 1_000_000_i64, 1),
            ("2026-12-20 00:00:00+00", 2_000_000, 2),
            ("2026-12-20 23:59:59+00", 3_000_000, 3),
            ("2026-12-21 00:00:00+00", 4_000_000, 4),
        ] {
            sqlx::query(
                "INSERT INTO usage (task_id, attempt, iteration, worker, model, at, cost_micro_usd, \
                     input_tokens, output_tokens, reasoning_tokens, cache_read_tokens, cache_write_tokens) \
                 VALUES ($1, 1, $2, 'w', 'm', $3::timestamptz, $4, 10, 0, 0, 0, 0)",
            )
            .bind(task_id)
            .bind(iteration)
            .bind(at)
            .bind(cost)
            .execute(&db)
            .await?;
        }

        let rows = usage_by_day(&db, None).await?;
        let days: Vec<_> = rows
            .iter()
            .map(|r| (r.day.to_string(), r.totals.cost_micro_usd, r.totals.runs))
            .collect();
        assert_eq!(
            days,
            vec![
                ("2026-12-19".to_string(), 1_000_000, 1),
                ("2026-12-20".to_string(), 5_000_000, 2),
                ("2026-12-21".to_string(), 4_000_000, 1),
            ]
        );

        let since = chrono::DateTime::parse_from_rfc3339("2026-12-20T00:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let rows = usage_by_day(&db, Some(since)).await?;
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].day.to_string(), "2026-12-20");
        assert_eq!(rows[1].day.to_string(), "2026-12-21");
        Ok(())
    }

    /// Run with `DATABASE_URL=... cargo test -p cluster-master pending_queries -- --ignored`.
    #[sqlx::test]
    #[ignore = "requires a PostgreSQL test server"]
    async fn pending_queries_order_filter_verdict_and_question(
        db: crate::db::Db,
    ) -> sqlx::Result<()> {
        use super::{pending_questions, pending_tasks, pending_verdicts};

        let insert = |title: &'static str,
                      repo: &'static str,
                      status: &'static str,
                      finished: Option<&'static str>,
                      updated: &'static str,
                      iteration: i32| {
            let db = db.clone();
            async move {
                sqlx::query_scalar(
                    "INSERT INTO tasks (title, repo, base_branch, branch, spec, timeout_sec, status, \
                         finished_at, updated_at, iteration) \
                     VALUES ($1, $2, 'main', 'feature', 'spec', 120, $3, $4::timestamptz, $5::timestamptz, $6) \
                     RETURNING id",
                )
                .bind(title)
                .bind(repo)
                .bind(status)
                .bind(finished)
                .bind(updated)
                .bind(iteration)
                .fetch_one(&db)
                .await
            }
        };

        let t1 = insert(
            "one",
            "a/b",
            "review",
            Some("2026-01-01 10:00:00+00"),
            "2026-01-01 10:00:00+00",
            2,
        )
        .await?;
        let t2 = insert("two", "a/b", "failed", None, "2026-01-01 11:00:00+00", 2).await?;
        let t3 = insert(
            "three",
            "c/d",
            "needs_input",
            Some("2026-01-01 09:00:00+00"),
            "2026-01-01 09:00:00+00",
            1,
        )
        .await?;
        let _merged = insert(
            "merged",
            "a/b",
            "merged",
            Some("2026-01-01 08:00:00+00"),
            "2026-01-01 08:00:00+00",
            1,
        )
        .await?;
        let _queued = insert("queued", "a/b", "queued", None, "2026-01-01 07:00:00+00", 1).await?;
        let t5 = insert(
            "five",
            "c/d",
            "review",
            Some("2026-01-01 12:00:00+00"),
            "2026-01-01 12:00:00+00",
            2,
        )
        .await?;

        let all: Vec<i64> = pending_tasks(&db, None)
            .await?
            .into_iter()
            .map(|t| t.id)
            .collect();
        assert_eq!(all, vec![t3, t1, t2, t5]);
        let filtered: Vec<i64> = pending_tasks(&db, Some("a/b"))
            .await?
            .into_iter()
            .map(|t| t.id)
            .collect();
        assert_eq!(filtered, vec![t1, t2]);
        assert_eq!(super::active_task_count(&db, Some("a/b")).await?, 1);

        // t1: current iteration 2 has "changes"; iteration 1's "approve" must be ignored.
        // t5: only iteration 1 has a verdict, so current iteration 2 has none.
        for (task, iteration, sha, verdict) in [
            (t1, 1, "aaa", "approve"),
            (t1, 2, "bbb", "changes"),
            (t5, 1, "ccc", "approve"),
        ] {
            sqlx::query(
                "INSERT INTO reviews (task_id, iteration, head_sha, status, verdict, timeout_sec, \
                     queue_deadline, memory_mb, cpus) \
                 VALUES ($1, $2, $3, 'done', $4, 120, now(), 512, 1.0)",
            )
            .bind(task)
            .bind(iteration)
            .bind(sha)
            .bind(verdict)
            .execute(&db)
            .await?;
        }
        let verdicts: std::collections::HashMap<i64, String> =
            pending_verdicts(&db, &[t1, t2, t3, t5])
                .await?
                .into_iter()
                .collect();
        assert_eq!(verdicts.get(&t1).map(String::as_str), Some("changes"));
        assert_eq!(verdicts.get(&t5), None);

        // t3 has an answered older question and an unanswered one; only the latter counts.
        sqlx::query(
            "INSERT INTO task_questions (task_id, iteration, question, answer, answered_at) \
             VALUES ($1, 1, 'old', 'yes', now()), ($1, 1, 'new', NULL, NULL)",
        )
        .bind(t3)
        .execute(&db)
        .await?;
        let questions: std::collections::HashMap<i64, String> =
            pending_questions(&db, &[t1, t2, t3, t5])
                .await?
                .into_iter()
                .collect();
        assert_eq!(questions.get(&t3).map(String::as_str), Some("new"));
        assert_eq!(questions.get(&t1), None);
        Ok(())
    }

    #[test]
    fn totals_compute_output_and_cache_hit_without_changing_cost() {
        let totals = UsageTotals {
            cost_micro_usd: 12_345,
            input_tokens: 100,
            output_tokens: 30,
            reasoning_tokens: 20,
            cache_read_tokens: 800,
            cache_write_tokens: 100,
            runs: 2,
        };
        assert_eq!(totals.tokens(), 1050);
        assert_eq!(totals.cache_hit_percent(), Some(80.0));
        assert_eq!(totals.cost_usd(), 0.012345);
        assert_eq!(UsageTotals::default().cache_hit_percent(), None);
    }

    #[sqlx::test]
    #[ignore = "requires a PostgreSQL test server"]
    async fn resolve_closes_open_tasks_and_counts_integrated(
        db: crate::db::Db,
    ) -> sqlx::Result<()> {
        use super::{events, get_task, merged_counts, resolve};

        let mk = |status: &str| {
            let db = &db;
            let status = status.to_string();
            async move {
                sqlx::query_scalar::<_, i64>(
                    "INSERT INTO tasks (title,repo,base_branch,branch,spec,timeout_sec,status) \
                     VALUES ('t','a/b','main','b','s',120,$1) RETURNING id",
                )
                .bind(status)
                .fetch_one(db)
                .await
            }
        };

        let review = mk("review").await?;
        let failed = mk("failed").await?;
        let cancelled = mk("cancelled").await?;
        let merged = mk("merged").await?;
        let running = mk("running").await?;

        let before = resolve(
            &db,
            review,
            "integrated",
            Some("взял руками"),
            Some("27fe1a9"),
        )
        .await?
        .unwrap();
        assert_eq!(before.status, "review");
        let t = get_task(&db, review).await?.unwrap();
        assert_eq!(t.status, "resolved");
        assert_eq!(t.resolution.as_deref(), Some("integrated"));
        assert_eq!(t.resolution_note.as_deref(), Some("взял руками"));
        assert_eq!(t.resolution_commit.as_deref(), Some("27fe1a9"));
        assert!(t.finished_at.is_some());
        assert!(t.lease_until.is_none());
        let ev = events(&db, review, 5).await?;
        assert_eq!(ev.last().unwrap().kind, "resolved");
        assert_eq!(
            ev.last().unwrap().message,
            "использовано в 27fe1a9 — взял руками"
        );

        assert!(
            resolve(&db, failed, "superseded", None, None)
                .await?
                .is_some()
        );
        assert_eq!(
            events(&db, failed, 5).await?.last().unwrap().message,
            "заменено"
        );
        assert!(
            resolve(&db, cancelled, "rejected", Some("не то"), None)
                .await?
                .is_some()
        );
        assert_eq!(
            events(&db, cancelled, 5).await?.last().unwrap().message,
            "отклонено — не то"
        );

        assert!(
            resolve(&db, running, "rejected", None, None)
                .await?
                .is_none()
        );
        assert!(
            resolve(&db, merged, "rejected", None, None)
                .await?
                .is_none()
        );
        assert!(
            resolve(&db, review, "rejected", None, None)
                .await?
                .is_none()
        );

        sqlx::query("INSERT INTO tasks (title,repo,base_branch,branch,spec,timeout_sec,status) VALUES ('m','a/b','main','b','s',120,'merged')")
            .execute(&db)
            .await?;
        assert_eq!(merged_counts(&db).await?, (3, 1));
        Ok(())
    }

    /// Run with `DATABASE_URL=... cargo test -p cluster-master task_batch -- --ignored`.
    #[sqlx::test]
    #[ignore = "requires a PostgreSQL test server"]
    async fn task_batch_filters_and_wait_selection(db: crate::db::Db) -> sqlx::Result<()> {
        use super::{
            NewTask, active_repo_task_ids, active_task_count_filtered, batch_task_ids, create_task,
            list_tasks_filtered, pending_tasks_filtered, statuses,
        };

        let new =
            |title: &'static str, repo: &'static str, batch_id: Option<&'static str>| NewTask {
                title: title.into(),
                repo: repo.into(),
                base_branch: "main".into(),
                branch_prefix: "agent".into(),
                spec: "spec".into(),
                acceptance: vec![],
                verify_cmd: None,
                model: None,
                effort: None,
                sandbox: None,
                pinned_worker: None,
                timeout_sec: 120,
                priority: 0,
                idempotency_key: None,
                review_enabled: true,
                memory_request_mb: None,
                cpus_request: None,
                batch_id: batch_id.map(str::to_string),
            };
        let (a, created) = create_task(&db, new("a", "x/y", Some("grp"))).await?;
        assert!(created);
        assert_eq!(a.batch_id.as_deref(), Some("grp"));
        let (b, _) = create_task(&db, new("b", "x/y", Some("grp"))).await?;
        let (c, _) = create_task(&db, new("c", "x/y", None)).await?;
        assert_eq!(c.batch_id, None);
        let (d, _) = create_task(&db, new("d", "z/w", Some("grp"))).await?;
        let (e, _) = create_task(&db, new("e", "x/y", Some("other"))).await?;

        sqlx::query("UPDATE tasks SET status = 'running' WHERE id = $1")
            .bind(a.id)
            .execute(&db)
            .await?;
        sqlx::query("UPDATE tasks SET status = 'review' WHERE id = $1")
            .bind(b.id)
            .execute(&db)
            .await?;
        sqlx::query("UPDATE tasks SET status = 'failed' WHERE id = $1")
            .bind(c.id)
            .execute(&db)
            .await?;
        sqlx::query("UPDATE tasks SET status = 'queued' WHERE id = $1")
            .bind(d.id)
            .execute(&db)
            .await?;
        sqlx::query("UPDATE tasks SET status = 'queued' WHERE id = $1")
            .bind(e.id)
            .execute(&db)
            .await?;

        let ids =
            |rows: Vec<crate::db::TaskRow>| rows.into_iter().map(|t| t.id).collect::<Vec<_>>();
        // list_tasks filters by repo and batch_id, newest first.
        assert_eq!(
            ids(list_tasks_filtered(&db, None, Some("x/y"), None, 50).await?),
            vec![e.id, c.id, b.id, a.id]
        );
        assert_eq!(
            ids(list_tasks_filtered(&db, None, None, Some("grp"), 50).await?),
            vec![d.id, b.id, a.id]
        );
        assert_eq!(
            ids(list_tasks_filtered(&db, None, Some("x/y"), Some("grp"), 50).await?),
            vec![b.id, a.id]
        );
        assert_eq!(
            ids(list_tasks_filtered(&db, Some("running"), Some("x/y"), Some("grp"), 50).await?),
            vec![a.id]
        );
        // pending_tasks filters by repo and batch_id, combined.
        assert_eq!(
            ids(pending_tasks_filtered(&db, None, None).await?),
            vec![c.id, b.id]
        );
        assert_eq!(
            ids(pending_tasks_filtered(&db, Some("x/y"), None).await?),
            vec![c.id, b.id]
        );
        assert_eq!(
            ids(pending_tasks_filtered(&db, None, Some("grp")).await?),
            vec![b.id]
        );
        assert_eq!(
            ids(pending_tasks_filtered(&db, Some("z/w"), Some("grp")).await?),
            Vec::<i64>::new()
        );
        assert_eq!(
            ids(pending_tasks_filtered(&db, Some("x/y"), Some("grp")).await?),
            vec![b.id]
        );
        // The running count uses the same filters.
        assert_eq!(active_task_count_filtered(&db, None, None).await?, 3);
        assert_eq!(active_task_count_filtered(&db, Some("x/y"), None).await?, 2);
        assert_eq!(active_task_count_filtered(&db, None, Some("grp")).await?, 2);
        assert_eq!(
            active_task_count_filtered(&db, Some("x/y"), Some("grp")).await?,
            1
        );
        // Selection for wait_tasks by batch (newest first) and by repository.
        assert_eq!(
            batch_task_ids(&db, "grp", None, 100).await?,
            vec![d.id, b.id, a.id]
        );
        assert_eq!(
            batch_task_ids(&db, "grp", Some("x/y"), 100).await?,
            vec![b.id, a.id]
        );
        assert_eq!(
            batch_task_ids(&db, "grp", Some("x/y"), 1).await?,
            vec![b.id]
        );
        assert!(batch_task_ids(&db, "missing", None, 100).await?.is_empty());
        assert_eq!(
            active_repo_task_ids(&db, "x/y", 100).await?,
            vec![e.id, a.id]
        );
        assert_eq!(active_repo_task_ids(&db, "z/w", 100).await?, vec![d.id]);
        assert!(
            active_repo_task_ids(&db, "none/none", 100)
                .await?
                .is_empty()
        );
        let st: Vec<(i64, String)> = statuses(&db, &[a.id, b.id]).await?;
        assert_eq!(st.len(), 2);
        Ok(())
    }
}
