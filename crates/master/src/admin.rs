//! Read-only web admin: one HTML page polling `/api/overview`.

use axum::{
    Json, Router,
    extract::State,
    http::StatusCode,
    middleware,
    response::{Html, IntoResponse},
    routing::{get, post},
};
use chrono::Utc;
use serde_json::{Value, json};

use crate::auth;
use crate::db;
use crate::github_setup;
use crate::service::{AppState, start_of_today};

const PAGE: &str = include_str!("../static/index.html");

/// The admin page and its API (guarded), plus the login routes (public).
pub fn router(st: AppState) -> Router<AppState> {
    let guarded = Router::new()
        .route("/", get(|| async { Html(PAGE) }))
        .route("/api/overview", get(overview))
        .route("/github/connect", get(github_setup::connect))
        .route("/github/callback", get(github_setup::callback))
        .route("/github/setup", get(github_setup::setup))
        .route_layer(middleware::from_fn_with_state(st, auth::require_admin));
    Router::new()
        .route("/login", get(auth::login_page))
        .route("/auth/telegram", get(auth::telegram_callback))
        .route("/logout", post(auth::logout))
        .merge(guarded)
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
    let workers: Vec<Value> = db::list_workers(&st.db)
        .await?
        .into_iter()
        .map(|w| {
            let ago = (now - w.last_seen).num_seconds();
            json!({
                "name": w.name,
                "version": w.version,
                "online": ago <= st.cfg.worker_offline_sec,
                "last_seen_sec": ago,
                "slots_total": w.slots_total,
                "slots_busy": w.slots_busy,
            })
        })
        .collect();
    let counts: serde_json::Map<String, Value> = db::status_counts(&st.db)
        .await?
        .into_iter()
        .map(|(s, n)| (s, json!(n)))
        .collect();
    let rows = db::list_tasks(&st.db, None, 50).await?;
    let ids: Vec<i64> = rows.iter().map(|t| t.id).collect();
    let per_task = db::usage_by_task(&st.db, &ids).await?;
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
            json!({
                "id": t.id,
                "title": t.title,
                "repo": t.repo,
                "status": t.status,
                "failure_reason": t.failure_reason,
                "worker": t.worker,
                "iteration": t.iteration,
                "pr_url": t.pr_url,
                "pr_number": t.pr_number,
                "verify_passed": verify,
                "files": files,
                "duration_sec": duration,
                "cost_usd": usage.map(|u| u.cost_usd()),
                "tokens": usage.map(|u| u.tokens()),
                "updated_at": t.updated_at,
                "created_at": t.created_at,
            })
        })
        .collect();
    let totals = |u: db::UsageTotals| json!({ "cost_usd": u.cost_usd(), "tokens": u.tokens(), "runs": u.runs });
    let usage = json!({
        "today": totals(db::usage_since(&st.db, Some(start_of_today())).await?),
        "week": totals(db::usage_since(&st.db, Some(start_of_today() - chrono::Duration::days(6))).await?),
        "total": totals(db::usage_since(&st.db, None).await?),
    });
    let events: Vec<Value> = db::recent_events(&st.db, 30)
        .await?
        .into_iter()
        .map(|(id, e)| json!({ "task_id": id, "at": e.at, "kind": e.kind, "message": e.message }))
        .collect();
    Ok(
        json!({ "workers": workers, "counts": counts, "tasks": tasks, "events": events, "now": now,
               "telegram_login": auth::telegram_enabled(st), "usage": usage,
               "github": github_setup::overview(st).await }),
    )
}
