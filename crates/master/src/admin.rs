//! Read-only web admin: one HTML page polling `/api/overview`.

use axum::{
    Json, Router,
    extract::State,
    extract::{Path, Request},
    http::StatusCode,
    http::{HeaderMap, header},
    middleware,
    middleware::Next,
    response::IntoResponse,
    response::Response,
    routing::{get, post, put},
};
use chrono::{DateTime, Utc};
use cluster_protocol::{Activity, TaskStatus};
use serde_json::{Value, json};

use crate::auth;
use crate::catalog::{self, KeyInput, SandboxInput};
use crate::db;
use crate::github::CiStatus;
use crate::github_setup;
use crate::key_check;
use crate::review;
use crate::service::{AppState, activity_idle_sec, stall_warning, start_of_today};
use crate::spec_check;
use crate::ui;

fn usage_json(u: &db::UsageTotals) -> Value {
    json!({
        "cost_usd": u.cost_usd(),
        "tokens": u.tokens(),
        "runs": u.runs,
        "input_tokens": u.input_tokens,
        "cache_read_tokens": u.cache_read_tokens,
        "cache_write_tokens": u.cache_write_tokens,
        "output_tokens": u.output_tokens,
        "reasoning_tokens": u.reasoning_tokens,
        "cache_hit_percent": u.cache_hit_percent(),
    })
}

fn usage_group_json(group: db::UsageGroup) -> Value {
    let mut value = usage_json(&group.totals);
    value["key_name"] = json!(group.key_name);
    value["model"] = json!(group.model);
    value
}

fn activity_json(a: &Activity, now: DateTime<Utc>, stall_warn_min: u64) -> Value {
    json!({
        "phase": a.phase,
        "last_line": a.last_line,
        "last_event_unix": a.last_event_unix,
        "idle_sec": activity_idle_sec(a, now),
        "steps": a.steps,
        "tokens": a.tokens,
        "usage": a.usage,
        "last_step": a.last_step,
        "tail": a.tail,
        "stalled": stall_warning(a, now, stall_warn_min),
        "memory_used_mb": a.memory_used_mb,
        "memory_peak_mb": a.memory_peak_mb,
    })
}

const PAGE: &str = include_str!("../static/index.html");
const ASSETS: &[(&str, &str, &str)] = &[
    (
        "js/core.mjs",
        "text/javascript; charset=utf-8",
        include_str!("../static/js/core.mjs"),
    ),
    (
        "js/main.mjs",
        "text/javascript; charset=utf-8",
        include_str!("../static/js/main.mjs"),
    ),
    (
        "js/md.mjs",
        "text/javascript; charset=utf-8",
        include_str!("../static/js/md.mjs"),
    ),
    (
        "js/keys.mjs",
        "text/javascript; charset=utf-8",
        include_str!("../static/js/keys.mjs"),
    ),
    (
        "js/overview.mjs",
        "text/javascript; charset=utf-8",
        include_str!("../static/js/overview.mjs"),
    ),
    (
        "js/route.mjs",
        "text/javascript; charset=utf-8",
        include_str!("../static/js/route.mjs"),
    ),
    (
        "js/sandboxes.mjs",
        "text/javascript; charset=utf-8",
        include_str!("../static/js/sandboxes.mjs"),
    ),
    (
        "js/settings.mjs",
        "text/javascript; charset=utf-8",
        include_str!("../static/js/settings.mjs"),
    ),
    (
        "js/task.mjs",
        "text/javascript; charset=utf-8",
        include_str!("../static/js/task.mjs"),
    ),
    (
        "js/taskview.mjs",
        "text/javascript; charset=utf-8",
        include_str!("../static/js/taskview.mjs"),
    ),
    (
        "js/tasks.mjs",
        "text/javascript; charset=utf-8",
        include_str!("../static/js/tasks.mjs"),
    ),
    (
        "js/usage.mjs",
        "text/javascript; charset=utf-8",
        include_str!("../static/js/usage.mjs"),
    ),
    (
        "js/workers.mjs",
        "text/javascript; charset=utf-8",
        include_str!("../static/js/workers.mjs"),
    ),
    (
        "js/morph.mjs",
        "text/javascript; charset=utf-8",
        include_str!("../static/js/morph.mjs"),
    ),
    (
        "js/motion.mjs",
        "text/javascript; charset=utf-8",
        include_str!("../static/js/motion.mjs"),
    ),
    (
        "js/ui.mjs",
        "text/javascript; charset=utf-8",
        include_str!("../static/js/ui.mjs"),
    ),
    (
        "js/chips.mjs",
        "text/javascript; charset=utf-8",
        include_str!("../static/js/chips.mjs"),
    ),
    (
        "css/base.css",
        "text/css; charset=utf-8",
        include_str!("../static/css/base.css"),
    ),
    (
        "css/shell.css",
        "text/css; charset=utf-8",
        include_str!("../static/css/shell.css"),
    ),
    (
        "css/ui.css",
        "text/css; charset=utf-8",
        include_str!("../static/css/ui.css"),
    ),
    (
        "css/motion.css",
        "text/css; charset=utf-8",
        include_str!("../static/css/motion.css"),
    ),
    (
        "css/overview.css",
        "text/css; charset=utf-8",
        include_str!("../static/css/overview.css"),
    ),
    (
        "css/tasks.css",
        "text/css; charset=utf-8",
        include_str!("../static/css/tasks.css"),
    ),
    (
        "css/task.css",
        "text/css; charset=utf-8",
        include_str!("../static/css/task.css"),
    ),
    (
        "css/usage.css",
        "text/css; charset=utf-8",
        include_str!("../static/css/usage.css"),
    ),
    (
        "css/workers.css",
        "text/css; charset=utf-8",
        include_str!("../static/css/workers.css"),
    ),
    (
        "css/sandboxes.css",
        "text/css; charset=utf-8",
        include_str!("../static/css/sandboxes.css"),
    ),
    (
        "css/keys.css",
        "text/css; charset=utf-8",
        include_str!("../static/css/keys.css"),
    ),
    (
        "css/settings.css",
        "text/css; charset=utf-8",
        include_str!("../static/css/settings.css"),
    ),
];

fn asset_entry(path: &str) -> Option<(&'static str, &'static str)> {
    let path = path.trim_start_matches('/');
    ASSETS
        .iter()
        .copied()
        .find(|(p, _, _)| *p == path)
        .map(|(_, content_type, body)| (content_type, body))
}

/// The admin page and its API (guarded), plus the login routes (public).
pub fn router(st: AppState) -> Router<AppState> {
    let guarded = Router::new()
        .route(
            "/",
            get(|| async { asset(PAGE, "text/html; charset=utf-8") }),
        )
        .route("/assets/{*path}", get(asset_file))
        .route("/api/overview", get(overview))
        .route("/api/tasks/{id}", get(task_detail))
        .route("/github/connect", get(github_setup::connect))
        .route("/github/callback", get(github_setup::callback))
        .route("/github/setup", get(github_setup::setup))
        .merge(
            Router::new()
                .route("/api/keys", post(create_key))
                .route("/api/review-settings", put(update_review_settings))
                .route("/api/spec-check", post(update_spec_check_settings))
                .route("/api/currency", post(update_currency))
                .route("/api/notice-ttl", post(update_notice_ttl))
                .route("/api/reminder-delay", post(update_reminder_delay))
                .route("/api/keys/{id}", put(update_key).delete(delete_key))
                .route("/api/keys/{id}/check", post(check_key))
                .route("/api/sandboxes", post(create_sandbox))
                .route(
                    "/api/sandboxes/{name}",
                    put(update_sandbox).delete(delete_sandbox),
                )
                .route("/api/sandboxes/{name}/rebuild", post(rebuild_sandbox))
                .route("/api/tasks/{id}/cancel", post(cancel_task))
                .route("/api/tasks/{id}/resolve", post(resolve_task))
                .route_layer(middleware::from_fn(same_origin)),
        )
        .route_layer(middleware::from_fn_with_state(st, auth::require_admin));
    Router::new()
        .route("/login", get(auth::login_page))
        .route("/auth/telegram", get(auth::telegram_callback))
        .route("/logout", post(auth::logout))
        .merge(guarded)
}

async fn update_review_settings(
    State(st): State<AppState>,
    Json(cfg): Json<crate::config::ReviewConfig>,
) -> Response {
    match review::save_settings(&st.db, &cfg).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, e.to_string()).into_response(),
    }
}

async fn update_spec_check_settings(
    State(st): State<AppState>,
    Json(cfg): Json<spec_check::SpecCheckSettings>,
) -> Response {
    match spec_check::save_settings(&st.db, &cfg).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, e.to_string()).into_response(),
    }
}

#[derive(serde::Deserialize)]
struct CurrencyInput {
    currency: String,
}

async fn update_currency(State(st): State<AppState>, Json(input): Json<CurrencyInput>) -> Response {
    match ui::save_currency(&st.db, &input.currency).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, e.to_string()).into_response(),
    }
}

#[derive(serde::Deserialize)]
struct NoticeTtlInput {
    minutes: i64,
}

async fn update_notice_ttl(
    State(st): State<AppState>,
    Json(input): Json<NoticeTtlInput>,
) -> Response {
    match ui::save_notice_ttl(&st.db, input.minutes).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, e.to_string()).into_response(),
    }
}

async fn update_reminder_delay(
    State(st): State<AppState>,
    Json(input): Json<NoticeTtlInput>,
) -> Response {
    match ui::save_reminder_min(&st.db, input.minutes).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, e.to_string()).into_response(),
    }
}

async fn asset_file(Path(path): Path<String>) -> Response {
    match asset_entry(&path) {
        Some((content_type, body)) => asset(body, content_type),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

/// The page and its assets change with every master update: browsers must
/// revalidate them, and a CDN in front (Cloudflare) must not cache them at all.
fn asset(body: &'static str, content_type: &'static str) -> Response {
    (
        [
            (header::CONTENT_TYPE, content_type),
            (header::CACHE_CONTROL, "private, no-cache"),
        ],
        body,
    )
        .into_response()
}

async fn overview(State(st): State<AppState>) -> impl IntoResponse {
    match build(&st).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => {
            tracing::error!("overview: {e:#}");
            (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response()
        }
    }
}

async fn build(st: &AppState) -> anyhow::Result<Value> {
    let now = Utc::now();
    let workers: Vec<Value> = db::list_workers(&st.db, st.cfg.worker_offline_sec)
        .await?
        .into_iter()
        .map(|w| {
            let ago = (now - w.last_seen).num_seconds();
            json!({
                "name": w.name,
                "role": w.role,
                "version": w.version,
                "online": ago <= st.cfg.worker_offline_sec,
                "conflict": w.conflict,
                "last_seen_sec": ago,
                "slots_total": w.slots_total,
                "slots_busy": w.slots_busy,
                "memory_capacity_mb": w.memory_capacity_mb,
                "memory_used_mb": w.memory_used_mb,
                "memory_reserved_mb": w.memory_reserved_mb,
            })
        })
        .collect();
    let counts: serde_json::Map<String, Value> = db::status_counts(&st.db)
        .await?
        .into_iter()
        .map(|(s, n)| (s, json!(n)))
        .collect();
    let (merged_total, integrated_manual) = db::merged_counts(&st.db).await?;
    let rows = db::list_tasks(&st.db, None, 50).await?;
    let ids: Vec<i64> = rows.iter().map(|t| t.id).collect();
    let per_task = db::usage_by_task(&st.db, &ids).await?;
    let pre_review_ids: Vec<i64> = rows
        .iter()
        .filter(|t| t.status() == TaskStatus::PreReview)
        .map(|t| t.id)
        .collect();
    let running_reviews: std::collections::HashMap<i64, db::ReviewRow> =
        db::running_reviews(&st.db, &pre_review_ids)
            .await?
            .into_iter()
            .map(|r| (r.task_id, r))
            .collect();
    let tasks: Vec<Value> = rows
        .into_iter()
        .map(|t| {
            let usage = per_task.get(&t.id);
            let verify = t
                .report
                .as_ref()
                .and_then(|r| r.0.verify.as_ref())
                .map(|v| v.passed);
            let files = t.report.as_ref().map(|r| r.0.files.len());
            let duration = t.report.as_ref().map(|r| r.0.duration_sec);
            let running = t.status() == TaskStatus::Running;
            let pre_review = t.status() == TaskStatus::PreReview;
            let review = pre_review.then(|| running_reviews.get(&t.id)).flatten();
            let activity = if running {
                t.activity
                    .as_ref()
                    .map(|a| activity_json(&a.0, now, st.cfg.stall_warn_min))
            } else if pre_review {
                review
                    .and_then(|r| r.activity.as_ref())
                    .map(|a| activity_json(&a.0, now, st.cfg.stall_warn_min))
            } else {
                None
            };
            let review_worker = review.and_then(|r| r.worker.clone());
            json!({
                "id": t.id,
                "title": t.title,
                "repo": t.repo,
                "batch_id": t.batch_id,
                "model": t.model,
                "effort": t.effort,
                "key_name": t.key_name,
                "status": t.status,
                "resolution": t.resolution,
                "resolution_note": t.resolution_note,
                "resolution_commit": t.resolution_commit,
                "failure_reason": t.failure_reason,
                "review_note": t.review_note,
                "worker": t.worker,
                "review_worker": review_worker,
                "iteration": t.iteration,
                "pr_url": t.pr_url,
                "pr_number": t.pr_number,
                "verify_passed": verify,
                "files": files,
                "duration_sec": duration,
                "cost_usd": usage.map(|u| u.cost_usd()),
                "tokens": usage.map(|u| u.tokens()),
                "activity": activity,
                "memory_mb": t.memory_mb,
                "memory_peak_mb": t.memory_peak_mb,
                "updated_at": t.updated_at,
                "created_at": t.created_at,
            })
        })
        .collect();
    let today = start_of_today();
    let mut usage = serde_json::Map::new();
    for (name, since) in [
        ("today", Some(today)),
        ("week", Some(today - chrono::Duration::days(6))),
        ("total", None),
    ] {
        let totals = db::usage_since(&st.db, since).await?;
        let groups = db::usage_groups_since(&st.db, since)
            .await?
            .into_iter()
            .map(usage_group_json)
            .collect::<Vec<_>>();
        let mut period = usage_json(&totals);
        period["groups"] = json!(groups);
        usage.insert(name.to_string(), period);
    }
    let day_rows = db::usage_by_day(&st.db, Some(today - chrono::Duration::days(13)))
        .await?
        .into_iter()
        .map(|d| (d.day, d.totals))
        .collect::<Vec<_>>();
    let days = db::fill_days(&day_rows, today.date_naive());
    usage.insert("days".to_string(), json!(days));
    let usage = Value::Object(usage);
    let events: Vec<Value> = db::recent_events(&st.db, 30)
        .await?
        .into_iter()
        .map(|(id, e)| json!({ "task_id": id, "at": e.at, "kind": e.kind, "message": e.message }))
        .collect();
    Ok(
        json!({ "workers": workers, "counts": counts, "merged_total": merged_total,
               "integrated_manual": integrated_manual, "tasks": tasks, "events": events, "now": now,
               "telegram_login": auth::telegram_enabled(st), "usage": usage,
               "currency": ui::currency(&st.db, &st.cfg.currency).await?,
               "tg_notice_ttl_min": ui::notice_ttl_min(&st.db).await?,
               "tg_reminder_min": ui::reminder_min(&st.db).await?,
               "tg_bot": st.cfg.telegram.as_ref().is_some_and(|tg| tg.bot),
               "review": review::settings(&st.db, &st.cfg.review).await?,
               "spec_check": spec_check::settings(&st.db).await?,
               "keys": catalog::key_views(&st.db).await?,
               "sandboxes": catalog::sandboxes(&st.db).await?,
               "models": catalog::model_capacity(&st.db).await?,
               "builds": catalog::builds(&st.db, st.cfg.worker_offline_sec).await?,
               "github": github_setup::overview(st).await }),
    )
}

/// Read-only task details for the admin drawer: the full report, changed
/// files, verification output, review feedback, events and live activity.
async fn task_detail(State(st): State<AppState>, Path(id): Path<i64>) -> impl IntoResponse {
    match build_task_detail(&st, id).await {
        Ok(Some(v)) => Json(v).into_response(),
        Ok(None) => (StatusCode::NOT_FOUND, "задача не найдена").into_response(),
        Err(e) => {
            tracing::error!("task {id}: {e:#}");
            (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response()
        }
    }
}

async fn build_task_detail(st: &AppState, id: i64) -> anyhow::Result<Option<Value>> {
    let Some(t) = db::get_task(&st.db, id).await? else {
        return Ok(None);
    };
    let now = Utc::now();
    let running = t.status() == TaskStatus::Running;
    let activity = t
        .activity
        .as_ref()
        .filter(|_| running)
        .map(|a| activity_json(&a.0, now, st.cfg.stall_warn_min));
    let report = t.report.as_ref().map(|r| {
        let r = &r.0;
        json!({
            "iteration": r.iteration,
            "worker": r.worker,
            "outcome": r.outcome,
            "head_sha": r.head_sha,
            "agent_summary": r.agent_summary,
            "agent_exit_code": r.agent_exit_code,
            "agent_log_tail": r.agent_log_tail,
            "files": r.files,
            "diff_truncated": r.diff_truncated,
            "verify": r.verify,
            "error": r.error,
            "duration_sec": r.duration_sec,
            "model": r.model,
            "usage": r.usage,
            "memory_peak_mb": r.memory_peak_mb,
            "token_stats": r.token_stats,
            "question": r.question,
        })
    });
    let usage = db::task_usage(&st.db, id).await?;
    let events: Vec<Value> = db::events(&st.db, id, 200)
        .await?
        .into_iter()
        .map(|e| json!({ "at": e.at, "kind": e.kind, "message": e.message }))
        .collect();
    let questions: Vec<Value> = db::questions(&st.db, id)
        .await?
        .into_iter()
        .map(|q| {
            json!({
                "id": q.id,
                "iteration": q.iteration,
                "question": q.question,
                "answer": q.answer,
                "answered_by": q.answered_by,
                "created_at": q.created_at,
                "answered_at": q.answered_at,
            })
        })
        .collect();
    let feedback: Vec<Value> = db::feedback(&st.db, id)
        .await?
        .into_iter()
        .map(|f| json!({ "iteration": f.iteration, "feedback": f.feedback, "created_at": f.created_at }))
        .collect();
    let reviews: Vec<Value> = db::get_reviews(&st.db, id)
        .await?
        .into_iter()
        .map(|r| {
            let running = r.status == "running";
            let activity = r
                .activity
                .as_ref()
                .filter(|_| running)
                .map(|a| activity_json(&a.0, now, st.cfg.stall_warn_min));
            json!({
                "id": r.id,
                "task_id": r.task_id,
                "iteration": r.iteration,
                "head_sha": r.head_sha,
                "kind": r.kind,
                "status": r.status,
                "worker": r.worker,
                "lease_until": r.lease_until,
                "attempt": r.attempt,
                "verdict": r.verdict,
                "summary": r.summary,
                "findings": r.findings,
                "answer": r.answer,
                "model": r.model,
                "key_name": r.key_name,
                "usage": r.usage,
                "token_stats": r.token_stats,
                "created_at": r.created_at,
                "started_at": r.started_at,
                "finished_at": r.finished_at,
                "activity": activity,
                "memory_peak_mb": r.memory_peak_mb,
            })
        })
        .collect();
    let ci = if matches!(
        t.status(),
        TaskStatus::Review | TaskStatus::PreReview | TaskStatus::Merged
    ) && let Some(sha) = t.head_sha.as_deref()
    {
        Some(match st.gh.ci_status(&t.repo, sha).await {
            Ok(ci) => ci,
            Err(e) => CiStatus::unknown(e.to_string()),
        })
    } else {
        None
    };
    let mut v = json!({
        "id": t.id,
        "title": t.title,
        "repo": t.repo,
        "base_branch": t.base_branch,
        "branch": t.branch,
        "spec": t.spec,
        "acceptance": t.acceptance.0,
        "verify_cmd": t.verify_cmd,
        "model": t.model,
        "effort": t.effort,
        "key_name": t.key_name,
        "timeout_sec": t.timeout_sec,
        "priority": t.priority,
        "status": t.status,
        "failure_reason": t.failure_reason,
        "review_note": t.review_note,
        "reviews": reviews,
        "worker": t.worker,
        "attempt": t.attempt,
        "iteration": t.iteration,
        "lease_until": t.lease_until,
        "head_sha": t.head_sha,
        "ci": ci,
        "pr_number": t.pr_number,
        "pr_url": t.pr_url,
        "merge_sha": t.merge_sha,
        "sandbox": t.sandbox,
        "pinned_worker": t.pinned_worker,
        "created_at": t.created_at,
        "updated_at": t.updated_at,
        "started_at": t.started_at,
        "finished_at": t.finished_at,
        "activity": activity,
        "memory_mb": t.memory_mb,
        "memory_peak_mb": t.memory_peak_mb,
        "report": report,
        "usage": usage_json(&usage),
        "events": events,
        "feedback": feedback,
        "questions": questions,
        "now": now,
    });
    v["batch_id"] = json!(t.batch_id);
    v["resolution"] = json!(t.resolution);
    v["resolution_note"] = json!(t.resolution_note);
    v["resolution_commit"] = json!(t.resolution_commit);
    Ok(Some(v))
}

#[derive(serde::Deserialize)]
struct ResolveInput {
    resolution: String,
    #[serde(default)]
    commit: Option<String>,
    #[serde(default)]
    note: Option<String>,
}

impl ResolveInput {
    fn trimmed(value: Option<&str>) -> Option<&str> {
        value.map(str::trim).filter(|s| !s.is_empty())
    }

    fn commit(&self) -> Option<&str> {
        Self::trimmed(self.commit.as_deref())
    }

    fn note(&self) -> Option<&str> {
        Self::trimmed(self.note.as_deref())
    }
}

async fn resolve_task(
    State(st): State<AppState>,
    Path(id): Path<i64>,
    Json(input): Json<ResolveInput>,
) -> Response {
    match st
        .resolve(id, &input.resolution, input.note(), input.commit(), true)
        .await
    {
        Ok(warning) => Json(json!({ "warning": warning })).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn cancel_task(State(st): State<AppState>, Path(id): Path<i64>) -> Response {
    let reason = "отменено из админки";
    match st.cancel(id, reason).await {
        Ok(()) => {
            st.queued.notify_waiters();
            StatusCode::NO_CONTENT.into_response()
        }
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

/// Changes come only from the admin page itself: the browser's `Origin` must
/// match the host it talks to (stops cross-site requests riding on the cookie
/// or on cached basic-auth credentials).
async fn same_origin(req: Request, next: Next) -> Response {
    if !origin_matches(req.headers()) {
        return (StatusCode::FORBIDDEN, "cross-origin request refused").into_response();
    }
    next.run(req).await
}

fn origin_matches(h: &HeaderMap) -> bool {
    let host = h.get(header::HOST).and_then(|v| v.to_str().ok());
    let origin = h.get(header::ORIGIN).and_then(|v| v.to_str().ok());
    match (host, origin) {
        (Some(host), Some(origin)) => origin
            .split_once("://")
            .is_some_and(|(_, authority)| authority.eq_ignore_ascii_case(host)),
        // Old clients without Origin: accept only an explicit same-origin fetch.
        (Some(_), None) => h
            .get("sec-fetch-site")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v == "same-origin"),
        _ => false,
    }
}

fn result(r: anyhow::Result<()>) -> Response {
    match r {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn create_key(State(st): State<AppState>, Json(k): Json<KeyInput>) -> Response {
    let r = catalog::create_key(&st.db, k).await.map(|_| ());
    if r.is_ok() {
        st.queued.notify_waiters();
    }
    result(r)
}

async fn update_key(
    State(st): State<AppState>,
    Path(id): Path<i32>,
    Json(k): Json<KeyInput>,
) -> Response {
    let r = catalog::update_key(&st.db, id, k).await;
    if r.is_ok() {
        // More slots or a re-enabled key may unblock queued tasks.
        st.queued.notify_waiters();
    }
    result(r)
}

async fn delete_key(State(st): State<AppState>, Path(id): Path<i32>) -> Response {
    result(catalog::delete_key(&st.db, id).await)
}

async fn check_key(State(st): State<AppState>, Path(id): Path<i32>) -> Response {
    match catalog::key(&st.db, id).await {
        Ok(Some(key)) => Json(key_check::check_key(&key).await).into_response(),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "ключ не найден" })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn create_sandbox(State(st): State<AppState>, Json(s): Json<SandboxInput>) -> Response {
    result(catalog::upsert_sandbox(&st.db, None, s).await)
}

async fn update_sandbox(
    State(st): State<AppState>,
    Path(name): Path<String>,
    Json(s): Json<SandboxInput>,
) -> Response {
    result(catalog::upsert_sandbox(&st.db, Some(&name), s).await)
}

async fn delete_sandbox(State(st): State<AppState>, Path(name): Path<String>) -> Response {
    result(catalog::delete_sandbox(&st.db, &name).await)
}

async fn rebuild_sandbox(State(st): State<AppState>, Path(name): Path<String>) -> Response {
    result(catalog::bump_rebuild(&st.db, &name).await.map(|_| ()))
}

#[cfg(test)]
mod tests {
    use super::{
        ASSETS, PAGE, ResolveInput, activity_json, asset_entry, origin_matches, usage_json,
    };
    use crate::db;
    use axum::http::{HeaderMap, HeaderValue, header};
    use chrono::Utc;
    use cluster_protocol::{Activity, StepUsage, Usage};
    use serde_json::json;
    use std::path::{Path as FsPath, PathBuf};

    #[test]
    fn activity_json_includes_live_usage_and_last_step() {
        let activity = Activity {
            usage: Some(Usage {
                input_tokens: 120,
                cache_read_tokens: 800,
                cache_write_tokens: 80,
                output_tokens: 40,
                reasoning_tokens: 5,
                ..Usage::default()
            }),
            last_step: Some(StepUsage {
                input_tokens: 60,
                cache_read_tokens: 400,
                output_tokens: 20,
                ..StepUsage::default()
            }),
            ..Activity::default()
        };

        let value = activity_json(&activity, Utc::now(), 10);
        assert_eq!(value["usage"]["input_tokens"], json!(120));
        assert_eq!(value["usage"]["cache_read_tokens"], json!(800));
        assert_eq!(value["usage"]["cache_write_tokens"], json!(80));
        assert_eq!(value["last_step"]["input_tokens"], json!(60));
        assert_eq!(value["last_step"]["cache_read_tokens"], json!(400));
        assert_eq!(value["last_step"]["output_tokens"], json!(20));
    }

    #[test]
    fn usage_json_keeps_the_shape_the_usage_view_reads() {
        let totals = db::UsageTotals {
            cost_micro_usd: 2_500_000,
            input_tokens: 100,
            output_tokens: 50,
            reasoning_tokens: 10,
            cache_read_tokens: 400,
            cache_write_tokens: 20,
            runs: 3,
        };
        let value = usage_json(&totals);
        assert_eq!(value["cost_usd"], json!(2.5));
        assert_eq!(value["tokens"], json!(580));
        assert_eq!(value["runs"], json!(3));
        assert_eq!(value["cache_hit_percent"], json!(400.0 * 100.0 / 520.0));
    }

    /// The admin runs behind our own proxy and must not fetch anything external.
    #[test]
    fn static_assets_load_no_external_resources() {
        for (name, body) in std::iter::once(("index.html", PAGE))
            .chain(ASSETS.iter().map(|(path, _, body)| (*path, *body)))
        {
            // An http(s) URL may only come from API data at runtime (e.g. PR
            // links), never as a literal in the markup, styles or script.
            for line in body.lines() {
                let line = line.trim();
                let placeholder = line.contains("placeholder=");
                assert!(
                    placeholder || (!line.contains("http://") && !line.contains("https://")),
                    "{name}: external URL in static asset: {line}"
                );
            }
        }
    }

    fn static_dir() -> PathBuf {
        FsPath::new(env!("CARGO_MANIFEST_DIR")).join("static")
    }

    fn walk_files(dir: &FsPath, base: &FsPath, out: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk_files(&path, base, out);
            } else {
                let rel = path.strip_prefix(base).unwrap();
                out.push(rel.to_string_lossy().replace('\\', "/"));
            }
        }
    }

    fn module_imports(src: &str) -> Vec<String> {
        let mut out = Vec::new();
        for needle in ["from \"", "from '", "import \"", "import '"] {
            let quote = needle.chars().last().unwrap();
            let mut rest = src;
            while let Some(idx) = rest.find(needle) {
                let after = &rest[idx + needle.len()..];
                let Some(end) = after.find(quote) else { break };
                out.push(after[..end].to_string());
                rest = &after[end + 1..];
            }
        }
        out
    }

    fn resolve_import(base_file: &str, spec: &str) -> String {
        let mut parts: Vec<&str> = base_file.split('/').collect();
        parts.pop();
        for seg in spec.split('/') {
            match seg {
                "" | "." => {}
                ".." => {
                    parts.pop();
                }
                seg => parts.push(seg),
            }
        }
        parts.join("/")
    }

    #[test]
    fn static_files_and_references_are_in_assets() {
        let base = static_dir();
        let mut files = Vec::new();
        for sub in ["js", "css"] {
            walk_files(&base.join(sub), &base, &mut files);
        }
        assert!(!files.is_empty());
        for file in &files {
            assert!(
                ASSETS.iter().any(|(path, _, _)| path == file),
                "static/{file} is missing from ASSETS"
            );
        }
        for (path, content_type, _) in ASSETS {
            if path.ends_with(".js") || path.ends_with(".mjs") {
                assert_eq!(*content_type, "text/javascript; charset=utf-8");
            } else if path.ends_with(".css") {
                assert_eq!(*content_type, "text/css; charset=utf-8");
            }
        }

        let mut refs = Vec::new();
        let mut rest = PAGE;
        while let Some(idx) = rest.find("assets/") {
            let after = &rest[idx + "assets/".len()..];
            let end = after
                .find(&['"', '\'', ' ', '>', '\n', '\r'][..])
                .unwrap_or(after.len());
            refs.push(after[..end].to_string());
            rest = &after[end..];
        }
        assert!(!refs.is_empty());
        for r in &refs {
            assert!(
                ASSETS.iter().any(|(path, _, _)| path == r),
                "index.html references missing asset assets/{r}"
            );
        }

        for file in files.iter().filter(|f| f.ends_with(".mjs")) {
            let src = std::fs::read_to_string(base.join(file)).unwrap();
            for spec in module_imports(&src) {
                assert!(
                    spec.starts_with("./") || spec.starts_with("../"),
                    "{file}: non-relative import {spec}"
                );
                let resolved = resolve_import(file, &spec);
                assert!(
                    ASSETS.iter().any(|(path, _, _)| path == &resolved),
                    "{file} imports missing module {spec} (resolved to {resolved})"
                );
            }
        }

        assert!(asset_entry("js/core.mjs").is_some());
        assert!(asset_entry("/css/base.css").is_some());
        assert!(asset_entry("js/missing.mjs").is_none());
    }

    fn headers(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            h.insert(*k, HeaderValue::from_static(v));
        }
        h
    }

    #[test]
    fn resolve_input_trims_and_drops_missing_null_and_empty_fields() {
        let parse =
            |value: serde_json::Value| serde_json::from_value::<ResolveInput>(value).unwrap();

        let missing = parse(json!({ "resolution": "integrated" }));
        assert_eq!(missing.commit(), None);
        assert_eq!(missing.note(), None);

        let nulls = parse(json!({
            "resolution": "integrated",
            "commit": null,
            "note": null
        }));
        assert_eq!(nulls.commit(), None);
        assert_eq!(nulls.note(), None);

        let empty = parse(json!({
            "resolution": "integrated",
            "commit": "",
            "note": ""
        }));
        assert_eq!(empty.commit(), None);
        assert_eq!(empty.note(), None);

        let filled = parse(json!({
            "resolution": "integrated",
            "commit": " 27fe1a9 ",
            "note": "  взял кусок  "
        }));
        assert_eq!(filled.commit(), Some("27fe1a9"));
        assert_eq!(filled.note(), Some("взял кусок"));

        let blank = parse(json!({
            "resolution": "rejected",
            "commit": "   ",
            "note": " \n "
        }));
        assert_eq!(blank.commit(), None);
        assert_eq!(blank.note(), None);
    }

    #[test]
    fn origin_check() {
        let _ = header::HOST;
        assert!(origin_matches(&headers(&[
            ("host", "cluster.example.com"),
            ("origin", "https://cluster.example.com")
        ])));
        assert!(origin_matches(&headers(&[
            ("host", "127.0.0.1:8080"),
            ("origin", "http://127.0.0.1:8080")
        ])));
        assert!(!origin_matches(&headers(&[
            ("host", "cluster.example.com"),
            ("origin", "https://evil.example")
        ])));
        assert!(!origin_matches(&headers(&[(
            "host",
            "cluster.example.com"
        )])));
        assert!(origin_matches(&headers(&[
            ("host", "cluster.example.com"),
            ("sec-fetch-site", "same-origin")
        ])));
    }
}
