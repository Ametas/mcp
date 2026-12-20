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
        r##"<!DOCTYPE html><html lang="ru"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta name="theme-color" content="#000000"><meta name="color-scheme" content="dark">
<title>{title} — AI Cluster</title>
<style>
:root{{color-scheme:dark;--bg:#000;--surface:#050506;--fg:#ececef;--muted:#7c7c85;--line:#1b1b20;--bad:#ff453a;--info:#0a84ff;--accent:#5e5ce6}}
*{{box-sizing:border-box}}
body{{margin:0;min-height:100vh;display:grid;place-items:center;padding:24px 16px;background:var(--bg);color:var(--fg);
font:15px/1.55 system-ui,-apple-system,"Segoe UI",Roboto,sans-serif;-webkit-font-smoothing:antialiased;
background-image:radial-gradient(600px 300px at 50% -10%,rgba(10,132,255,.10),transparent 70%)}}
.wrap{{width:min(520px,100%);display:flex;flex-direction:column;gap:16px}}
.brand{{display:flex;align-items:center;gap:10px}}
.brand-mark{{width:32px;height:32px;border-radius:9px;display:grid;place-items:center;
background:linear-gradient(135deg,var(--info),var(--accent));box-shadow:0 0 24px rgba(10,132,255,.4)}}
.brand-mark svg{{width:18px;height:18px;color:#fff}}
.brand-name{{font-weight:650;font-size:16px}}
.card{{background:var(--surface);border:1px solid var(--line);border-radius:14px;padding:24px 26px;box-shadow:0 18px 50px rgba(0,0,0,.6)}}
h1{{font-size:18px;margin:0 0 10px;font-weight:620;line-height:1.3}}
p{{color:#b4b4bb;margin:0 0 12px;font-size:14px}} p:last-child{{margin-bottom:0}}
a{{color:var(--info);text-decoration:none}} a:hover{{text-decoration:underline}}
code{{font-family:ui-monospace,SFMono-Regular,Menlo,monospace;font-size:12.5px;background:#0a0a0c;border:1px solid var(--line);
border-radius:5px;padding:1px 5px}}
.err{{color:var(--bad)}}
.back{{color:var(--muted);font-size:13px}}
</style></head><body><div class="wrap">
<div class="brand"><span class="brand-mark" aria-hidden="true">
<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linejoin="round"><path d="M5 19 12 5l7 14"/><path d="M8.5 14h7"/></svg>
</span><span class="brand-name">AI Cluster</span></div>
<div class="card"><h1>{title}</h1>{body}</div>
<p class="back"><a href="/">← в админку</a></p>
</div></body></html>"##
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
        r##"<!DOCTYPE html><html lang="ru"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta name="theme-color" content="#000000"><meta name="color-scheme" content="dark">
<title>GitHub — AI Cluster</title>
<style>
:root{{color-scheme:dark;--bg:#000;--surface:#050506;--fg:#ececef;--muted:#7c7c85;--line:#1b1b20;--info:#0a84ff;--accent:#5e5ce6}}
*{{box-sizing:border-box}}
body{{margin:0;min-height:100vh;display:grid;place-items:center;padding:24px 16px;background:var(--bg);color:var(--fg);
font:15px/1.55 system-ui,-apple-system,"Segoe UI",Roboto,sans-serif;-webkit-font-smoothing:antialiased;
background-image:radial-gradient(600px 300px at 50% -10%,rgba(10,132,255,.10),transparent 70%)}}
.card{{width:min(460px,100%);background:var(--surface);border:1px solid var(--line);border-radius:14px;padding:24px 26px;
text-align:center;box-shadow:0 18px 50px rgba(0,0,0,.6)}}
.spinner{{width:28px;height:28px;margin:0 auto 14px;border-radius:50%;border:2.5px solid var(--line);border-top-color:var(--info);
animation:spin 1s linear infinite}}
@keyframes spin{{to{{transform:rotate(360deg)}}}}
p{{margin:0 0 14px;color:#b4b4bb;font-size:14px}} b{{color:var(--fg)}}
button{{font:inherit;background:var(--info);color:#fff;border:0;border-radius:8px;padding:8px 16px;cursor:pointer}}
</style></head>
<body>
<div class="card"><div class="spinner" aria-hidden="true"></div>
<p>Переходим на GitHub, чтобы создать приложение <b>{name}</b>…</p>
<form id="f" method="post" action="{action}"><input type="hidden" name="manifest" value="{manifest}">
<noscript><button>Продолжить</button></noscript></form>
</div>
<script>document.getElementById("f").submit()</script></body></html>"##,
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
