//! HTTP API for workers. Workers dial out to the master; the master never
//! connects to a worker.

use std::time::Duration;

use axum::{
    Json, Router,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::post,
};
use cluster_protocol::{
    ClaimRequest, GitTokenRequest, GitTokenResponse, Heartbeat, HeartbeatResponse, Report,
    ReviewReport, WorkerRole,
};

use crate::catalog;
use crate::db;
use crate::review;
use crate::service::AppState;

/// How long a claim request is held open when the queue is empty.
const CLAIM_HOLD: Duration = Duration::from_secs(25);

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/heartbeat", post(heartbeat))
        .route("/claim", post(claim))
        .route("/report", post(report))
        .route("/review-report", post(review_report))
        .route("/git-token", post(git_token))
}

struct ApiError(anyhow::Error);

impl<E: Into<anyhow::Error>> From<E> for ApiError {
    fn from(e: E) -> Self {
        ApiError(e.into())
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        tracing::error!("worker api: {:#}", self.0);
        (StatusCode::INTERNAL_SERVER_ERROR, format!("{:#}", self.0)).into_response()
    }
}

/// Refused because another live process is using the same worker name.
struct Refused(String);

impl From<Refused> for Response {
    fn from(r: Refused) -> Response {
        (StatusCode::CONFLICT, r.0).into_response()
    }
}

async fn heartbeat(
    State(st): State<AppState>,
    Json(hb): Json<Heartbeat>,
) -> Result<Response, ApiError> {
    let (cancel, refused) =
        match db::heartbeat(&st.db, &hb, st.cfg.lease_sec, st.cfg.worker_offline_sec).await? {
            db::HeartbeatOutcome::Accepted(cancel) => (cancel, None),
            db::HeartbeatOutcome::Refused(msg) => (Vec::new(), Some(Refused(msg))),
        };
    if let Some(r) = refused {
        tracing::warn!(worker = %hb.worker, "refused heartbeat: {}", r.0);
        return Ok(r.into());
    }
    if !cancel.is_empty() {
        tracing::info!(worker = %hb.worker, ?cancel, "telling worker to stop tasks");
    }
    catalog::record_builds(&st.db, &hb.worker, &hb.builds).await?;
    // Enabled sandboxes: the worker builds their images ahead of the first task.
    let sandboxes = catalog::sandboxes(&st.db)
        .await?
        .iter()
        .filter(|s| s.enabled)
        .map(catalog::Sandbox::spec)
        .collect();
    Ok(Json(HeartbeatResponse { cancel, sandboxes }).into_response())
}

/// Long-poll: returns 200 with an assignment, or 204 after `CLAIM_HOLD`.
async fn claim(
    State(st): State<AppState>,
    Json(req): Json<ClaimRequest>,
) -> Result<Response, ApiError> {
    let deadline = tokio::time::Instant::now() + CLAIM_HOLD;
    loop {
        // Register interest before checking, so a task queued in between is not missed.
        let notified = st.queued.notified();
        // The other process may show up while we are held open: refuse then too.
        if let Some(msg) = db::refused_instance(
            &st.db,
            &req.worker,
            &req.instance,
            st.cfg.worker_offline_sec,
        )
        .await?
        {
            tracing::warn!(worker = %req.worker, "refused claim: {msg}");
            return Ok(Refused(msg).into());
        }
        if req.role == WorkerRole::Reviewer {
            if let Some(job) =
                review::claim(&st.db, &req, st.cfg.lease_sec, st.cfg.worker_offline_sec).await?
            {
                return Ok(Json(st.review_assignment(job).await?).into_response());
            }
        } else if let Some(task) = db::claim(&st.db, &req.worker, st.cfg.lease_sec).await? {
            tracing::info!(task = task.id, worker = %req.worker, "assigned");
            let a = st.assignment(&task).await?;
            return Ok(Json(a).into_response());
        }
        // Also wake up periodically, in case a notification was lost (e.g. reaper requeue).
        let wait = deadline
            .saturating_duration_since(tokio::time::Instant::now())
            .min(Duration::from_secs(5));
        if wait.is_zero() {
            return Ok(StatusCode::NO_CONTENT.into_response());
        }
        let _ = tokio::time::timeout(wait, notified).await;
    }
}

async fn review_report(
    State(st): State<AppState>,
    Json(r): Json<ReviewReport>,
) -> Result<StatusCode, ApiError> {
    let cfg = review::settings(&st.db, &st.cfg.review).await?;
    review::finish(&st.db, &r, cfg.max_rounds).await?;
    st.queued.notify_waiters();
    Ok(StatusCode::NO_CONTENT)
}

async fn report(State(st): State<AppState>, Json(r): Json<Report>) -> Result<StatusCode, ApiError> {
    tracing::info!(task = r.task_id, worker = %r.worker, outcome = ?r.outcome, "report");
    st.handle_report(r).await?;
    // The run freed a worker slot and maybe a key slot: let waiting claims look again.
    st.queued.notify_waiters();
    Ok(StatusCode::NO_CONTENT)
}

/// Mints a short-lived token for the task's repository, but only for the worker
/// that currently runs this attempt.
async fn git_token(
    State(st): State<AppState>,
    Json(r): Json<GitTokenRequest>,
) -> Result<Response, ApiError> {
    if let Some(msg) =
        db::refused_instance(&st.db, &r.worker, &r.instance, st.cfg.worker_offline_sec).await?
    {
        tracing::warn!(worker = %r.worker, "refused git token: {msg}");
        return Ok(Refused(msg).into());
    }
    if r.role == WorkerRole::Reviewer {
        let Some(repo) = review::git_repo(&st.db, &r).await? else {
            return Ok((
                StatusCode::FORBIDDEN,
                "review is not running on this worker",
            )
                .into_response());
        };
        let token = st.gh.worker_token(&repo, true).await?;
        return Ok(Json(GitTokenResponse { token }).into_response());
    }
    let Some(task) = db::get_task(&st.db, r.task_id).await? else {
        return Ok((StatusCode::NOT_FOUND, "no such task").into_response());
    };
    let owns = task.status == "running"
        && task.worker.as_deref() == Some(r.worker.as_str())
        && task.attempt == r.attempt;
    if !owns {
        return Ok((StatusCode::FORBIDDEN, "task is not running on this worker").into_response());
    }
    let token = st.gh.worker_token(&task.repo, false).await?;
    Ok(Json(GitTokenResponse { token }).into_response())
}
