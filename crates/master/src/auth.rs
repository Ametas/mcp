//! Authentication for the web admin: Telegram Login Widget with a signed
//! session cookie, or HTTP basic auth when Telegram is not configured.
//!
//! Telegram check: <https://core.telegram.org/widgets/login#checking-authorization>.
//! The session is stateless: `tg_session=<id>.<expires>.<hmac>`, signed with
//! `CLUSTER_SESSION_SECRET`. Removing an id from `allowed_ids` (and restarting)
//! revokes it, since the id is checked on every request.

use std::collections::BTreeMap;

use axum::{
    extract::{Query, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::Next,
    response::{Html, IntoResponse, Redirect, Response},
};
use base64::Engine;
use hmac::{Hmac, KeyInit, Mac};
use sha2::{Digest, Sha256};

use crate::config::AdminAuth;
use crate::service::AppState;

type HmacSha256 = Hmac<Sha256>;

const COOKIE: &str = "tg_session";
/// A Telegram login is accepted for this long after Telegram signed it.
const MAX_LOGIN_AGE_SEC: i64 = 24 * 3600;

pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn hmac_hex(key: &[u8], msg: &[u8]) -> String {
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC accepts any key length");
    mac.update(msg);
    hex::encode(mac.finalize().into_bytes())
}

/// Checks a Telegram Login Widget payload. Returns the Telegram user id.
pub fn verify_telegram(
    params: &BTreeMap<String, String>,
    bot_token: &str,
    now: i64,
) -> Result<i64, &'static str> {
    let hash = params.get("hash").ok_or("нет подписи")?;
    // data-check-string: all fields but `hash`, sorted by key, `key=value`, joined by \n.
    // BTreeMap iterates in key order already.
    let check: Vec<String> = params
        .iter()
        .filter(|(k, _)| k.as_str() != "hash")
        .map(|(k, v)| format!("{k}={v}"))
        .collect();
    let secret = Sha256::digest(bot_token.as_bytes());
    let expected = hmac_hex(&secret, check.join("\n").as_bytes());
    if !ct_eq(expected.as_bytes(), hash.to_ascii_lowercase().as_bytes()) {
        return Err("подпись Telegram не сошлась");
    }
    let auth_date: i64 = params
        .get("auth_date")
        .and_then(|d| d.parse().ok())
        .ok_or("нет auth_date")?;
    if now - auth_date > MAX_LOGIN_AGE_SEC || auth_date - now > 300 {
        return Err("вход устарел, попробуй ещё раз");
    }
    params
        .get("id")
        .and_then(|i| i.parse().ok())
        .ok_or("нет id")
}

pub fn make_session(key: &str, id: i64, expires: i64) -> String {
    let payload = format!("{id}.{expires}");
    let sig = hmac_hex(key.as_bytes(), payload.as_bytes());
    format!("{payload}.{sig}")
}

/// Returns the user id if the session is authentic and not expired.
pub fn check_session(key: &str, value: &str, now: i64) -> Option<i64> {
    let (payload, sig) = value.rsplit_once('.')?;
    let expected = hmac_hex(key.as_bytes(), payload.as_bytes());
    if !ct_eq(expected.as_bytes(), sig.as_bytes()) {
        return None;
    }
    let (id, expires) = payload.split_once('.')?;
    let expires: i64 = expires.parse().ok()?;
    (expires > now).then_some(())?;
    id.parse().ok()
}

fn cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|kv| kv.trim().split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v)
}

/// Guards the admin page and its API.
pub async fn require_admin(State(st): State<AppState>, req: Request, next: Next) -> Response {
    let now = chrono::Utc::now().timestamp();
    match &st.secrets.admin {
        AdminAuth::Basic { password } => {
            let ok = req
                .headers()
                .get(header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.strip_prefix("Basic "))
                .and_then(|b| base64::engine::general_purpose::STANDARD.decode(b).ok())
                .and_then(|raw| String::from_utf8(raw).ok())
                .and_then(|s| s.split_once(':').map(|(_, p)| p.to_string()))
                .is_some_and(|p| ct_eq(p.as_bytes(), password.as_bytes()));
            if ok {
                return next.run(req).await;
            }
            (
                StatusCode::UNAUTHORIZED,
                [(
                    header::WWW_AUTHENTICATE,
                    "Basic realm=\"ai-cluster\", charset=\"UTF-8\"",
                )],
            )
                .into_response()
        }
        AdminAuth::Telegram { session_key, .. } => {
            let allowed = &st
                .cfg
                .telegram
                .as_ref()
                .expect("telegram config")
                .allowed_ids;
            let user = cookie(req.headers(), COOKIE)
                .and_then(|v| check_session(session_key, v, now))
                .filter(|id| allowed.contains(id));
            match user {
                Some(_) => next.run(req).await,
                None if req.uri().path().starts_with("/api/") => {
                    StatusCode::UNAUTHORIZED.into_response()
                }
                None => Redirect::to("/login").into_response(),
            }
        }
    }
}

/// Is the admin behind Telegram login (used by the page to show "log out").
pub fn telegram_enabled(st: &AppState) -> bool {
    matches!(st.secrets.admin, AdminAuth::Telegram { .. })
}

pub async fn login_page(State(st): State<AppState>) -> Response {
    let Some(tg) = &st.cfg.telegram else {
        return Redirect::to("/").into_response();
    };
    let bot = html_escape(&tg.bot_username);
    Html(LOGIN_PAGE.replace("{{bot}}", &bot)).into_response()
}

/// Telegram redirects here with the signed user data in the query string.
pub async fn telegram_callback(
    State(st): State<AppState>,
    Query(params): Query<BTreeMap<String, String>>,
) -> Response {
    let (
        AdminAuth::Telegram {
            bot_token,
            session_key,
        },
        Some(tg),
    ) = (&st.secrets.admin, &st.cfg.telegram)
    else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let now = chrono::Utc::now().timestamp();
    let id = match verify_telegram(&params, bot_token, now) {
        Ok(id) => id,
        Err(e) => return message(StatusCode::UNAUTHORIZED, e),
    };
    if !tg.allowed_ids.contains(&id) {
        tracing::warn!(
            telegram_id = id,
            "admin login refused: id not in allowed_ids"
        );
        return message(
            StatusCode::FORBIDDEN,
            &format!(
                "Доступа нет. Твой Telegram ID: {id} — добавь его в telegram.allowed_ids, если это ты."
            ),
        );
    }
    tracing::info!(telegram_id = id, "admin login");
    let max_age = tg.session_days * 86400;
    let value = make_session(session_key, id, now + max_age);
    let set =
        format!("{COOKIE}={value}; Path=/; Max-Age={max_age}; HttpOnly; Secure; SameSite=Lax");
    let mut resp = Redirect::to("/").into_response();
    resp.headers_mut().insert(
        header::SET_COOKIE,
        HeaderValue::from_str(&set).expect("ascii cookie"),
    );
    resp
}

pub async fn logout() -> Response {
    let mut resp = Redirect::to("/login").into_response();
    resp.headers_mut().insert(
        header::SET_COOKIE,
        HeaderValue::from_static("tg_session=; Path=/; Max-Age=0; HttpOnly; Secure; SameSite=Lax"),
    );
    resp
}

fn message(code: StatusCode, text: &str) -> Response {
    let body = LOGIN_PAGE.replace("{{bot}}", "").replace(
        "<!--msg-->",
        &format!(
            "<p class=\"err\">{}</p><p><a href=\"/login\">Попробовать снова</a></p>",
            html_escape(text)
        ),
    );
    (code, Html(body)).into_response()
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

const LOGIN_PAGE: &str = r#"<!DOCTYPE html>
<html lang="ru"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
<title>AI Cluster — вход</title>
<style>
  :root { color-scheme: light dark; --bg:#f6f7f9; --card:#fff; --fg:#1d2330; --muted:#6b7385; --line:#e3e6ec; --bad:#c53030; }
  @media (prefers-color-scheme: dark) { :root { --bg:#111418; --card:#1a1e24; --fg:#e4e7ec; --muted:#8c94a5; --line:#2a3039; --bad:#fc8181; } }
  body { margin:0; min-height:100vh; display:grid; place-items:center; background:var(--bg); color:var(--fg);
         font:15px/1.5 system-ui,-apple-system,"Segoe UI",sans-serif; }
  .card { background:var(--card); border:1px solid var(--line); border-radius:10px; padding:28px 32px; text-align:center; max-width:380px; }
  h1 { font-size:20px; margin:0 0 6px; } p { color:var(--muted); margin:0 0 18px; } .err { color:var(--bad); }
  a { color:inherit; }
</style></head>
<body><div class="card">
  <h1>AI Cluster</h1>
  <p>Вход через Telegram</p>
  <!--msg-->
  <script async src="https://telegram.org/js/telegram-widget.js?22" data-telegram-login="{{bot}}"
          data-size="large" data-userpic="false" data-auth-url="/auth/telegram"></script>
</div></body></html>
"#;

#[cfg(test)]
mod tests {
    use super::*;

    fn signed(bot_token: &str, fields: &[(&str, &str)]) -> BTreeMap<String, String> {
        let mut m: BTreeMap<String, String> = fields
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        let check: Vec<String> = m.iter().map(|(k, v)| format!("{k}={v}")).collect();
        let secret = Sha256::digest(bot_token.as_bytes());
        m.insert(
            "hash".into(),
            hmac_hex(&secret, check.join("\n").as_bytes()),
        );
        m
    }

    #[test]
    fn telegram_payload() {
        let token = "123456:TEST-token";
        let now = 1_800_000_000;
        let p = signed(
            token,
            &[
                ("id", "42"),
                ("first_name", "Аня"),
                ("auth_date", "1800000000"),
            ],
        );
        assert_eq!(verify_telegram(&p, token, now), Ok(42));
        assert!(verify_telegram(&p, "other:token", now).is_err());
        assert!(verify_telegram(&p, token, now + MAX_LOGIN_AGE_SEC + 1).is_err());
        let mut tampered = p.clone();
        tampered.insert("id".into(), "43".into());
        assert!(verify_telegram(&tampered, token, now).is_err());
    }

    #[test]
    fn sessions() {
        let s = make_session("k".repeat(32).as_str(), 42, 1000);
        assert_eq!(check_session(&"k".repeat(32), &s, 999), Some(42));
        assert_eq!(check_session(&"k".repeat(32), &s, 1000), None);
        assert_eq!(check_session(&"x".repeat(32), &s, 999), None);
        assert_eq!(
            check_session(&"k".repeat(32), &s.replacen("42", "43", 1), 999),
            None
        );
    }
}
