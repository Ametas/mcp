//! One-shot check of a model key: a minimal request to its provider.

use std::collections::HashSet;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use cluster_protocol::ApiFormat;
use reqwest::Method;
use serde::Serialize;
use serde_json::{Value, json};

use crate::catalog::KeyRow;

const TIMEOUT_SECS: u64 = 20;
const MAX_MESSAGE_CHARS: usize = 300;

#[derive(Debug, Clone)]
pub struct CheckRequest {
    pub method: Method,
    pub url: String,
    pub headers: Vec<(&'static str, String)>,
    pub body: Option<Value>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CheckResult {
    pub ok: bool,
    pub status: u16,
    pub latency_ms: u64,
    pub message: String,
    pub models_missing: Vec<String>,
}

pub(crate) fn http_client_with_timeout(timeout_secs: u64) -> reqwest::Client {
    reqwest::Client::builder()
        .user_agent("ai-cluster-master")
        .timeout(Duration::from_secs(timeout_secs))
        .build()
        .expect("failed to build HTTP client")
}

fn http_client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| http_client_with_timeout(TIMEOUT_SECS))
}

pub(crate) fn bearer_headers(api_key: &str) -> Vec<(&'static str, String)> {
    vec![("authorization", format!("Bearer {api_key}"))]
}

pub(crate) fn json_bearer_headers(api_key: &str) -> Vec<(&'static str, String)> {
    vec![
        ("authorization", format!("Bearer {api_key}")),
        ("content-type", "application/json".to_string()),
    ]
}

pub(crate) fn anthropic_headers(api_key: &str) -> Vec<(&'static str, String)> {
    vec![
        ("content-type", "application/json".to_string()),
        ("x-api-key", api_key.to_string()),
        ("anthropic-version", "2023-06-01".to_string()),
        ("authorization", format!("Bearer {api_key}")),
    ]
}

pub(crate) fn anthropic_base(base_url: &str) -> String {
    let base = base_url.trim_end_matches('/');
    if base.ends_with("/v1") {
        base.to_string()
    } else {
        format!("{base}/v1")
    }
}

/// The primary request for an api_format. `openai-chat` starts with `/models`
/// and falls back to `chat_fallback_request`; the other formats make their one
/// minimal inference request directly.
pub fn build_request(
    format: ApiFormat,
    base_url: &str,
    api_key: &str,
    model: Option<&str>,
) -> Option<CheckRequest> {
    let base = base_url.trim_end_matches('/');
    match format {
        ApiFormat::OpenaiChat => Some(CheckRequest {
            method: Method::GET,
            url: format!("{base}/models"),
            headers: bearer_headers(api_key),
            body: None,
        }),
        ApiFormat::OpenaiResponses => {
            let model = model?;
            Some(CheckRequest {
                method: Method::POST,
                url: format!("{base}/responses"),
                headers: json_bearer_headers(api_key),
                body: Some(json!({
                    "model": model,
                    "input": "ping",
                    "max_output_tokens": 16,
                })),
            })
        }
        ApiFormat::Anthropic => {
            let model = model?;
            Some(CheckRequest {
                method: Method::POST,
                url: format!("{}/messages", anthropic_base(base)),
                headers: anthropic_headers(api_key),
                body: Some(json!({
                    "model": model,
                    "max_tokens": 1,
                    "messages": [{ "role": "user", "content": "ping" }],
                })),
            })
        }
    }
}

pub fn chat_fallback_request(base_url: &str, api_key: &str, model: &str) -> CheckRequest {
    let base = base_url.trim_end_matches('/');
    CheckRequest {
        method: Method::POST,
        url: format!("{base}/chat/completions"),
        headers: json_bearer_headers(api_key),
        body: Some(json!({
            "model": model,
            "messages": [{ "role": "user", "content": "ping" }],
            "max_tokens": 1,
        })),
    }
}

pub(crate) struct Answer {
    pub(crate) status: reqwest::StatusCode,
    pub(crate) body: String,
}

pub(crate) async fn send(
    client: &reqwest::Client,
    req: &CheckRequest,
    api_key: &str,
) -> Result<Answer, String> {
    let mut builder = client.request(req.method.clone(), &req.url);
    for (name, value) in &req.headers {
        builder = builder.header(*name, value);
    }
    if let Some(body) = &req.body {
        builder = builder.json(body);
    }
    match builder.send().await {
        Ok(resp) => {
            let status = resp.status();
            match resp.text().await {
                Ok(body) => Ok(Answer { status, body }),
                Err(e) => Err(truncate(&sanitize(
                    &format!("ошибка запроса: {e}"),
                    api_key,
                ))),
            }
        }
        Err(e) => Err(truncate(&sanitize(
            &format!("ошибка запроса: {e}"),
            api_key,
        ))),
    }
}

pub(crate) fn sanitize(text: &str, api_key: &str) -> String {
    if api_key.is_empty() {
        text.to_string()
    } else {
        text.replace(api_key, "***")
    }
}

fn truncate(text: &str) -> String {
    text.chars().take(MAX_MESSAGE_CHARS).collect()
}

pub(crate) fn provider_error(answer: &Answer, api_key: &str) -> String {
    let raw = if let Ok(v) = serde_json::from_str::<Value>(&answer.body) {
        [
            v.pointer("/error/message"),
            v.get("error"),
            v.get("message"),
            v.get("detail"),
        ]
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::trim)
        .find(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| answer.body.trim().to_string())
    } else {
        answer.body.trim().to_string()
    };
    let raw = if raw.is_empty() {
        format!("HTTP {}", answer.status.as_u16())
    } else {
        raw
    };
    truncate(&sanitize(&raw, api_key))
}

fn missing_models(configured: &[String], body: &str) -> Vec<String> {
    let Ok(value) = serde_json::from_str::<Value>(body) else {
        return Vec::new();
    };
    let Some(data) = value.get("data").and_then(Value::as_array) else {
        return Vec::new();
    };
    let listed: HashSet<&str> = data
        .iter()
        .filter_map(|m| m.get("id").and_then(Value::as_str))
        .collect();
    configured
        .iter()
        .filter(|model| !listed.contains(model.as_str()))
        .cloned()
        .collect()
}

async fn single_check(
    client: &reqwest::Client,
    req: &CheckRequest,
    api_key: &str,
) -> (bool, u16, String) {
    match send(client, req, api_key).await {
        Ok(answer) if answer.status.is_success() => {
            (true, answer.status.as_u16(), "ключ работает".to_string())
        }
        Ok(answer) => (
            false,
            answer.status.as_u16(),
            provider_error(&answer, api_key),
        ),
        Err(message) => (false, 0, message),
    }
}

pub async fn check_key(key: &KeyRow) -> CheckResult {
    let started = Instant::now();
    let format = ApiFormat::parse(&key.api_format).unwrap_or_default();
    let client = http_client();
    let model = key.models.first().map(String::as_str);
    let mut models_missing = Vec::new();

    let (ok, status, message) = match format {
        ApiFormat::OpenaiChat => {
            let req = build_request(format, &key.base_url, &key.api_key, model)
                .expect("openai-chat primary request always exists");
            match send(client, &req, &key.api_key).await {
                Ok(answer) if answer.status.is_success() => {
                    models_missing = missing_models(&key.models, &answer.body);
                    (true, answer.status.as_u16(), "ключ работает".to_string())
                }
                first => match model {
                    Some(model) => {
                        let fallback = chat_fallback_request(&key.base_url, &key.api_key, model);
                        single_check(client, &fallback, &key.api_key).await
                    }
                    None => match first {
                        Ok(answer) => (
                            false,
                            answer.status.as_u16(),
                            provider_error(&answer, &key.api_key),
                        ),
                        Err(message) => (false, 0, message),
                    },
                },
            }
        }
        ApiFormat::OpenaiResponses | ApiFormat::Anthropic => {
            match build_request(format, &key.base_url, &key.api_key, model) {
                Some(req) => single_check(client, &req, &key.api_key).await,
                None => (false, 0, "у ключа не заданы модели".to_string()),
            }
        }
    };

    CheckResult {
        ok,
        status,
        latency_ms: started.elapsed().as_millis() as u64,
        message,
        models_missing,
    }
}

#[cfg(test)]
mod tests {
    use super::{
        CheckRequest, build_request, chat_fallback_request, check_key, missing_models, sanitize,
    };
    use crate::catalog::KeyRow;
    use cluster_protocol::ApiFormat;
    use reqwest::Method;
    use serde_json::json;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    fn header<'a>(req: &'a CheckRequest, name: &str) -> Option<&'a str> {
        req.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    #[test]
    fn builds_openai_chat_requests() {
        let req = build_request(
            ApiFormat::OpenaiChat,
            "https://api.example.com/",
            "sk-test",
            Some("m1"),
        )
        .unwrap();
        assert_eq!(req.method, Method::GET);
        assert_eq!(req.url, "https://api.example.com/models");
        assert_eq!(header(&req, "authorization"), Some("Bearer sk-test"));
        assert!(req.body.is_none());

        let fallback = chat_fallback_request("https://api.example.com/", "sk-test", "m1");
        assert_eq!(fallback.method, Method::POST);
        assert_eq!(fallback.url, "https://api.example.com/chat/completions");
        assert_eq!(header(&fallback, "authorization"), Some("Bearer sk-test"));
        assert_eq!(
            fallback.body,
            Some(json!({
                "model": "m1",
                "messages": [{ "role": "user", "content": "ping" }],
                "max_tokens": 1,
            }))
        );
    }

    #[test]
    fn builds_openai_responses_request() {
        let req = build_request(
            ApiFormat::OpenaiResponses,
            "https://api.example.com/",
            "sk-test",
            Some("m1"),
        )
        .unwrap();
        assert_eq!(req.method, Method::POST);
        assert_eq!(req.url, "https://api.example.com/responses");
        assert_eq!(header(&req, "authorization"), Some("Bearer sk-test"));
        assert_eq!(header(&req, "content-type"), Some("application/json"));
        assert_eq!(
            req.body,
            Some(json!({
                "model": "m1",
                "input": "ping",
                "max_output_tokens": 16,
            }))
        );
        assert!(
            build_request(
                ApiFormat::OpenaiResponses,
                "https://api.example.com",
                "sk-test",
                None
            )
            .is_none()
        );
    }

    #[test]
    fn builds_anthropic_request() {
        for base in ["https://api.example.com/", "https://api.example.com/v1"] {
            let req = build_request(ApiFormat::Anthropic, base, "sk-test", Some("m1")).unwrap();
            assert_eq!(req.method, Method::POST);
            assert_eq!(req.url, "https://api.example.com/v1/messages");
            assert_eq!(header(&req, "x-api-key"), Some("sk-test"));
            assert_eq!(header(&req, "anthropic-version"), Some("2023-06-01"));
            assert_eq!(header(&req, "authorization"), Some("Bearer sk-test"));
            assert_eq!(header(&req, "content-type"), Some("application/json"));
            assert_eq!(
                req.body,
                Some(json!({
                    "model": "m1",
                    "max_tokens": 1,
                    "messages": [{ "role": "user", "content": "ping" }],
                }))
            );
        }
        assert!(
            build_request(
                ApiFormat::Anthropic,
                "https://api.example.com",
                "sk-test",
                None
            )
            .is_none()
        );
    }

    #[test]
    fn strips_key_and_cuts_messages() {
        assert_eq!(sanitize("bad sk-secret here", "sk-secret"), "bad *** here");
        let result = super::truncate(&"x".repeat(500));
        assert_eq!(result.chars().count(), 300);
        let models = missing_models(
            &["m1".to_string(), "m2".to_string()],
            r#"{"data":[{"id":"m1"}]}"#,
        );
        assert_eq!(models, vec!["m2"]);
    }

    async fn spawn_server(expected_key: &'static str) -> (String, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 1024];
                    let header_end = loop {
                        let Ok(n) = sock.read(&mut tmp).await else {
                            return;
                        };
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            break pos + 4;
                        }
                    };
                    let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
                    let mut content_len = 0usize;
                    for line in head.lines() {
                        if let Some((k, v)) = line.split_once(':')
                            && k.eq_ignore_ascii_case("content-length")
                        {
                            content_len = v.trim().parse().unwrap_or(0);
                        }
                    }
                    while buf.len() < header_end + content_len {
                        let Ok(n) = sock.read(&mut tmp).await else {
                            break;
                        };
                        if n == 0 {
                            break;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                    }
                    let first = head.lines().next().unwrap_or("");
                    let path = first.split_whitespace().nth(1).unwrap_or("/");
                    let auth = head
                        .lines()
                        .find_map(|line| {
                            let (k, v) = line.split_once(':')?;
                            k.eq_ignore_ascii_case("authorization")
                                .then(|| v.trim().to_string())
                        })
                        .unwrap_or_default();
                    let (status, body) =
                        if path == "/models" && auth == format!("Bearer {expected_key}") {
                            ("200 OK", r#"{"data":[{"id":"m1"}]}"#.to_string())
                        } else {
                            (
                                "401 Unauthorized",
                                format!(r#"{{"error":{{"message":"invalid key: {auth}"}}}}"#),
                            )
                        };
                    let resp = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                    let _ = sock.shutdown().await;
                });
            }
        });
        (format!("http://{addr}"), handle)
    }

    fn test_key(base_url: &str, api_key: &str, api_format: &str, models: Vec<String>) -> KeyRow {
        KeyRow {
            id: 1,
            name: "test".to_string(),
            base_url: base_url.to_string(),
            api_format: api_format.to_string(),
            api_key: api_key.to_string(),
            models,
            max_concurrent: 1,
            price_input: 0.0,
            price_output: 0.0,
            model_prices: sqlx::types::Json(std::collections::HashMap::new()),
            context_limit: None,
            output_limit: None,
            enabled: true,
        }
    }

    #[tokio::test]
    async fn checks_openai_chat_against_local_server() {
        let good_key = "sk-good-secret-123";
        let (base, handle) = spawn_server(good_key).await;

        let good = test_key(
            &base,
            good_key,
            "openai-chat",
            vec!["m1".to_string(), "m2".to_string()],
        );
        let result = check_key(&good).await;
        assert!(result.ok);
        assert_eq!(result.status, 200);
        assert_eq!(result.message, "ключ работает");
        assert_eq!(result.models_missing, vec!["m2"]);
        assert!(!serde_json::to_string(&result).unwrap().contains(good_key));

        let bad_key = "sk-bad-secret-456";
        let bad = test_key(&base, bad_key, "openai-chat", vec!["m1".to_string()]);
        let result = check_key(&bad).await;
        assert!(!result.ok);
        assert_eq!(result.status, 401);
        assert!(result.message.contains("invalid key"));
        assert!(!result.message.contains(bad_key));
        assert!(!serde_json::to_string(&result).unwrap().contains(bad_key));

        handle.abort();
    }
}
