//! Connecting GitHub from the admin: create the App from a manifest, then
//! install it on the repositories agents may use.
//!
//! 1. `/github/connect` posts the manifest to GitHub (personal account or org).
//! 2. GitHub creates the App and sends the browser to `/github/callback?code=…`;
//!    the master exchanges the code for the App's key and stores it.
//! 3. The browser goes on to the App's installation page, where the user
//!    picks repositories; GitHub then returns to `/github/setup`.

use std::time::{Duration, Instant};

use axum::{
    extract::{Query, State},
    http::StatusCode,
    response::{Html, IntoResponse, Redirect, Response},
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::github;
use crate::service::AppState;

const STATE_TTL: Duration = Duration::from_secs(3600);

#[derive(Deserialize)]
pub struct ConnectParams {
    /// App name on GitHub; must be unique across GitHub.
    name: Option<String>,
    /// Organization login; empty means the personal account.
    org: Option<String>,
}

fn random_hex(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    use std::io::Read;
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut buf))
        .expect("reading /dev/urandom");
    hex::encode(buf)
}

fn page(status: StatusCode, title: &str, body: &str) -> Response {
    let html = format!(
        r#"<!DOCTYPE html><html lang="ru"><head><meta charset="utf-8"><title>{title}</title>
<style>:root{{color-scheme:dark}}body{{font:15px/1.5 system-ui,sans-serif;max-width:560px;margin:15vh auto;padding:0 20px;background:#000;color:#e8e8ea}}
a{{color:#0a84ff}}.err{{color:#ff453a}}</style></head><body><h1>{title}</h1>{body}<p><a href="/">← в админку</a></p></body></html>"#
    );
    (status, Html(html)).into_response()
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn valid_login(s: &str) -> bool {
    !s.is_empty() && s.len() <= 39 && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// Step 1: an auto-submitting form that posts the manifest to GitHub.
pub async fn connect(State(st): State<AppState>, Query(p): Query<ConnectParams>) -> Response {
    let Some(public_url) = st.cfg.public_url.as_deref() else {
        return page(
            StatusCode::BAD_REQUEST,
            "Не задан public_url",
            "<p class=\"err\">Впиши в master.toml <code>public_url = \"https://твой-домен\"</code> и перезапусти мастер: \
             GitHub вернёт браузер на этот адрес.</p>",
        );
    };
    let org = p
        .org
        .map(|o| o.trim().to_string())
        .filter(|o| !o.is_empty());
    if let Some(o) = &org
        && !valid_login(o)
    {
        return page(StatusCode::BAD_REQUEST, "Неверное имя организации", "");
    }
    let name = p
        .name
        .map(|n| n.trim().to_string())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| format!("ai-cluster-{}", random_hex(2)));
    let state = random_hex(16);
    {
        let mut states = st.oauth_states.lock().unwrap();
        states.retain(|_, at| at.elapsed() < STATE_TTL);
        states.insert(state.clone(), Instant::now());
    }
    let action = st.gh.manifest_url(org.as_deref(), &state);
    let manifest = github::manifest(&name, public_url).to_string();
    let html = format!(
        r#"<!DOCTYPE html><html lang="ru"><head><meta charset="utf-8"><title>GitHub…</title></head>
<body style="font:15px system-ui,sans-serif;margin:20vh auto;max-width:480px;background:#000;color:#e8e8ea;color-scheme:dark">
<p>Переходим на GitHub, чтобы создать приложение <b>{name}</b>…</p>
<form id="f" method="post" action="{action}"><input type="hidden" name="manifest" value="{manifest}">
<noscript><button>Продолжить</button></noscript></form>
<script>document.getElementById("f").submit()</script></body></html>"#,
        name = esc(&name),
        action = esc(&action),
        manifest = esc(&manifest),
    );
    Html(html).into_response()
}

#[derive(Deserialize)]
pub struct CallbackParams {
    code: Option<String>,
    state: Option<String>,
}

/// Step 2: GitHub created the App; store its credentials, then go install it.
pub async fn callback(State(st): State<AppState>, Query(p): Query<CallbackParams>) -> Response {
    let known = p
        .state
        .as_deref()
        .and_then(|s| st.oauth_states.lock().unwrap().remove(s))
        .is_some_and(|at| at.elapsed() < STATE_TTL);
    if !known {
        return page(
            StatusCode::BAD_REQUEST,
            "Ссылка устарела",
            "<p class=\"err\">Неизвестный или просроченный state. Начни подключение заново из админки.</p>",
        );
    }
    let Some(code) = p
        .code
        .filter(|c| c.chars().all(|c| c.is_ascii_alphanumeric()))
    else {
        return page(StatusCode::BAD_REQUEST, "Нет кода от GitHub", "");
    };
    match st.gh.convert_manifest(&code).await {
        Ok(app) => Redirect::to(&st.gh.install_url(&app.slug)).into_response(),
        Err(e) => {
            tracing::error!("GitHub App conversion: {e:#}");
            page(
                StatusCode::BAD_GATEWAY,
                "GitHub не отдал ключи приложения",
                &format!("<p class=\"err\">{}</p>", esc(&e.to_string())),
            )
        }
    }
}

/// Step 3: GitHub returns here after the App was installed or its repositories changed.
pub async fn setup(State(st): State<AppState>) -> Response {
    st.gh.invalidate().await;
    Redirect::to("/").into_response()
}

/// The GitHub part of `/api/overview`.
pub async fn overview(st: &AppState) -> Value {
    let Some(app) = st.gh.app_info().await else {
        return json!({ "connected": false, "public_url_set": st.cfg.public_url.is_some() });
    };
    let install_url = st.gh.install_url(&app.slug);
    match st.gh.snapshot().await {
        Ok((insts, repos)) => json!({
            "connected": true,
            "app": app,
            "install_url": install_url,
            "installations": insts,
            "repos": repos,
        }),
        Err(e) => json!({
            "connected": true,
            "app": app,
            "install_url": install_url,
            "error": e.to_string(),
        }),
    }
}
