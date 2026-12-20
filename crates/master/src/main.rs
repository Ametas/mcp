mod admin;
mod config;
mod db;
mod github;
mod mcp;
mod prompt;
mod service;
mod worker_api;

use std::{path::PathBuf, sync::Arc, time::Duration};

use anyhow::{Context, Result};
use axum::{
    Router,
    extract::{Request, State},
    http::{HeaderMap, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
};
use base64::Engine;
use rmcp::transport::streamable_http_server::{
    StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;
use tracing_subscriber::EnvFilter;

use crate::config::{Config, Secrets};
use crate::service::AppState;

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .init();

    let path = std::env::args()
        .nth(1)
        .or_else(|| std::env::var("CLUSTER_CONFIG").ok())
        .unwrap_or_else(|| "/etc/ai-cluster/master.toml".into());
    let cfg = Config::load(&PathBuf::from(&path))?;
    let secrets = Secrets::from_env()?;

    let db = sqlx::postgres::PgPoolOptions::new()
        .max_connections(20)
        .acquire_timeout(Duration::from_secs(10))
        .connect(&cfg.database_url()?)
        .await
        .context("connecting to PostgreSQL")?;
    sqlx::migrate!("./migrations")
        .run(&db)
        .await
        .context("running migrations")?;

    let template = match &cfg.prompt_template {
        Some(p) => {
            std::fs::read_to_string(p).with_context(|| format!("reading prompt template {p}"))?
        }
        None => prompt::BUILTIN_TEMPLATE.to_string(),
    };
    let gh = github::GitHub::new(&cfg.github_api, &secrets.github_token)?;
    let st = AppState {
        db,
        cfg: Arc::new(cfg),
        secrets: Arc::new(secrets),
        gh,
        queued: Arc::new(Notify::new()),
        template: Arc::new(template),
    };

    let shutdown = CancellationToken::new();
    tokio::spawn(reaper(st.clone(), shutdown.clone()));

    let app = app(st.clone(), shutdown.clone());
    let listener = tokio::net::TcpListener::bind(&st.cfg.listen)
        .await
        .with_context(|| format!("binding {}", st.cfg.listen))?;
    tracing::info!("cluster-master listening on {}", st.cfg.listen);
    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            let _ = tokio::signal::ctrl_c().await;
            tracing::info!("shutting down");
            shutdown.cancel();
        })
        .await?;
    Ok(())
}

fn app(st: AppState, shutdown: CancellationToken) -> Router {
    let mut mcp_cfg = StreamableHttpServerConfig::default()
        // Stateless JSON responses: a master restart never breaks the client's session.
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .with_cancellation_token(shutdown.child_token());
    mcp_cfg = if st.cfg.mcp_allowed_hosts.is_empty() {
        mcp_cfg.disable_allowed_hosts()
    } else {
        mcp_cfg.with_allowed_hosts(st.cfg.mcp_allowed_hosts.clone())
    };
    let mcp_state = st.clone();
    let mcp = StreamableHttpService::new(
        move || Ok(mcp::ClusterMcp::new(mcp_state.clone())),
        Arc::new(LocalSessionManager::default()),
        mcp_cfg,
    );

    let mcp_routes =
        Router::new()
            .route_service("/mcp", mcp)
            .route_layer(middleware::from_fn_with_state(
                st.clone(),
                require_mcp_token,
            ));
    let worker_routes = Router::new()
        .nest("/api/worker", worker_api::router())
        .route_layer(middleware::from_fn_with_state(
            st.clone(),
            require_worker_token,
        ));
    let admin_routes =
        admin::router().route_layer(middleware::from_fn_with_state(st.clone(), require_admin));

    Router::new()
        .route("/healthz", get(|| async { "ok" }))
        .merge(mcp_routes)
        .merge(worker_routes)
        .merge(admin_routes)
        .with_state(st)
}

/// Every 15 s: re-queue running tasks whose worker stopped heartbeating.
async fn reaper(st: AppState, shutdown: CancellationToken) {
    let mut tick = tokio::time::interval(Duration::from_secs(15));
    loop {
        tokio::select! {
            _ = shutdown.cancelled() => return,
            _ = tick.tick() => {}
        }
        match db::reap_expired(&st.db, st.cfg.max_attempts).await {
            Ok(0) => {}
            Ok(n) => {
                tracing::warn!("reaper: {n} task(s) lost their worker");
                st.queued.notify_waiters();
            }
            Err(e) => tracing::error!("reaper: {e:#}"),
        }
    }
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn bearer(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ")
}

async fn require_mcp_token(State(st): State<AppState>, req: Request, next: Next) -> Response {
    match bearer(req.headers()) {
        Some(t) if ct_eq(t.as_bytes(), st.secrets.mcp_token.as_bytes()) => next.run(req).await,
        _ => StatusCode::UNAUTHORIZED.into_response(),
    }
}

async fn require_worker_token(State(st): State<AppState>, req: Request, next: Next) -> Response {
    match bearer(req.headers()) {
        Some(t) if ct_eq(t.as_bytes(), st.secrets.worker_token.as_bytes()) => next.run(req).await,
        _ => StatusCode::UNAUTHORIZED.into_response(),
    }
}

/// HTTP basic auth; the user name is ignored.
async fn require_admin(State(st): State<AppState>, req: Request, next: Next) -> Response {
    let ok = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Basic "))
        .and_then(|b| base64::engine::general_purpose::STANDARD.decode(b).ok())
        .and_then(|raw| String::from_utf8(raw).ok())
        .and_then(|s| s.split_once(':').map(|(_, p)| p.to_string()))
        .is_some_and(|p| ct_eq(p.as_bytes(), st.secrets.admin_password.as_bytes()));
    if ok {
        next.run(req).await
    } else {
        (
            StatusCode::UNAUTHORIZED,
            [(
                header::WWW_AUTHENTICATE,
                "Basic realm=\"ai-cluster\", charset=\"UTF-8\"",
            )],
        )
            .into_response()
    }
}
