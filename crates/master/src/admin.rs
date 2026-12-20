//! Read-only web admin: one HTML page polling `/api/overview`.

use axum::{
    Json, Router,
    extract::State,
    extract::{Path, Request},
    http::StatusCode,
    http::{HeaderMap, header},
    middleware,
    middleware::Next,
    response::Response,
    response::{Html, IntoResponse},
    routing::{get, post, put},
};
use chrono::Utc;
use serde_json::{Value, json};

use crate::auth;
use crate::catalog::{self, KeyInput, SandboxInput};
use crate::db;
use crate::github_setup;
use crate::service::{AppState, activity_idle_sec, stall_warning, start_of_today};

const PAGE: &str = include_str!("../static/index.html");

/// The admin page and its API (guarded), plus the login routes (public).
pub fn router(st: AppState) -> Router<AppState> {
    let guarded = Router::new()
        .route("/", get(|| async { Html(PAGE) }))
        .route("/api/overview", get(overview))
        .route("/github/connect", get(github_setup::connect))
        .route("/github/callback", get(github_setup::callback))
        .route("/github/setup", get(github_setup::setup))
        .merge(
            Router::new()
                .route("/api/keys", post(create_key))
                .route("/api/keys/{id}", put(update_key).delete(delete_key))
                .route("/api/sandboxes", post(create_sandbox))
                .route(
                    "/api/sandboxes/{name}",
                    put(update_sandbox).delete(delete_sandbox),
                )
                .route_layer(middleware::from_fn(same_origin)),
        )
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
    let workers: Vec<Value> = db::list_workers(&st.db, st.cfg.worker_offline_sec)
        .await?
        .into_iter()
        .map(|w| {
            let ago = (now - w.last_seen).num_seconds();
            json!({
                "name": w.name,
                "version": w.version,
                "online": ago <= st.cfg.worker_offline_sec,
                "conflict": w.conflict,
                "last_seen_sec": ago,
                "slots_total": w.slots_total,
                "slots_busy": w.slots_busy,
                "memory_capacity_mb": w.memory_capacity_mb,
                "memory_used_mb": w.memory_used_mb,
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
            let running = t.status() == cluster_protocol::TaskStatus::Running;
            let activity = t.activity.as_ref().filter(|_| running).map(|a| {
                let a = &a.0;
                json!({
                    "phase": a.phase,
                    "last_line": a.last_line,
                    "last_event_unix": a.last_event_unix,
                    "idle_sec": activity_idle_sec(a, now),
                    "steps": a.steps,
                    "tokens": a.tokens,
                    "tail": a.tail,
                    "stalled": stall_warning(a, now, st.cfg.stall_warn_min),
                })
            });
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
                "activity": activity,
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
               "currency": st.cfg.currency,
               "keys": catalog::key_views(&st.db).await?,
               "sandboxes": catalog::sandboxes(&st.db).await?,
               "models": catalog::model_capacity(&st.db).await?,
               "builds": catalog::builds(&st.db, st.cfg.worker_offline_sec).await?,
               "github": github_setup::overview(st).await }),
    )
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

#[cfg(test)]
mod tests {
    use super::origin_matches;
    use axum::http::{HeaderMap, HeaderValue, header};

    fn headers(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            h.insert(*k, HeaderValue::from_static(v));
        }
        h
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
