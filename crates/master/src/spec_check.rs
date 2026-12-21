//! Cheap-model review of a task specification before the task is created.

use std::sync::OnceLock;

use cluster_protocol::ApiFormat;
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::types::Json;

use crate::catalog::{self, KeyRow};
use crate::db::Db;
use crate::key_check::{self, CheckRequest};

const TIMEOUT_SECS: u64 = 60;
// Reasoning models spend part of this on thinking before the JSON answer.
const MAX_TOKENS: u32 = 4000;
const MAX_PROBLEMS: usize = 6;

/// The system prompt for the spec checker. It is a const so tests can check
/// that every rule id reaches the provider request.
pub const SYSTEM_PROMPT: &str = r#"You review a task specification that an orchestrator wrote for a cheap coding agent. The agent sees only this text and the repository. Judge whether the specification is ready to hand to the agent.

Rules, each with an id:
- structure: the spec is split into sections (markdown headings or clearly labelled parts) covering goal, context/locations, what to do, constraints, tests; a single wall of text fails.
- scope: one focused change; several independent features or subsystems bundled together fail (say how to split).
- locations: names concrete files, modules, functions, tables or endpoints to change or reuse; "find where X happens" alone fails.
- acceptance: at least one acceptance criterion, each a checkable result rather than a prohibition. Checkable means by the verify command, by reading the diff, or by using the result; it does not have to be covered by verify_cmd.
- verify: verify_cmd is present and plausibly builds/lints/tests the touched part.
- self_contained: no references to things the agent cannot see ("as discussed", "like the previous task", undefined external API details). A path to a file or document in the repository, with the section to read, is visible to the agent and passes.

Verdict "fail" only for clear violations of structure, scope, locations, acceptance or verify; vague wording or small gaps are "pass" with problems as notes. Return at most 6 problems; each "fix" is one or two sentences.

Answer with the JSON object only:
{"verdict":"pass"|"fail","problems":[{"rule":"structure|scope|locations|acceptance|verify|self_contained","issue":"...","fix":"..."}]}"#;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct SpecCheckSettings {
    pub enabled: bool,
    #[serde(default)]
    pub model: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct SpecInput {
    pub title: String,
    pub spec: String,
    pub acceptance: Vec<String>,
    pub verify_cmd: Option<String>,
    pub repo: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Problem {
    pub rule: String,
    pub issue: String,
    pub fix: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckOutcome {
    Pass { notes: Vec<Problem> },
    Fail { problems: Vec<Problem> },
    Skipped { reason: String },
}

#[derive(Debug, Clone)]
pub struct RecordedCheck {
    pub outcome: CheckOutcome,
    pub check_id: Option<i64>,
}

pub async fn settings(db: &Db) -> sqlx::Result<SpecCheckSettings> {
    let value: Option<String> =
        sqlx::query_scalar("SELECT value FROM ui_settings WHERE key = 'spec_check'")
            .fetch_optional(db)
            .await?;
    Ok(value
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default())
}

pub async fn save_settings(db: &Db, cfg: &SpecCheckSettings) -> anyhow::Result<()> {
    if cfg.enabled {
        let model = cfg
            .model
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty());
        anyhow::ensure!(model.is_some(), "выберите модель включённого ключа");
        let valid: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM provider_keys WHERE enabled AND $1 = ANY(models))",
        )
        .bind(model)
        .fetch_one(db)
        .await?;
        anyhow::ensure!(valid, "выберите модель включённого ключа");
    }
    let value = serde_json::to_string(cfg)?;
    sqlx::query(
        "INSERT INTO ui_settings (key, value) VALUES ('spec_check', $1) \
         ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value",
    )
    .bind(value)
    .execute(db)
    .await?;
    Ok(())
}

fn http_client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| key_check::http_client_with_timeout(TIMEOUT_SECS))
}

fn user_prompt(input: &SpecInput) -> String {
    let mut text = format!("Title: {}\nRepository: {}\n", input.title, input.repo);
    text.push_str("Verify command: ");
    match input
        .verify_cmd
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        Some(v) => text.push_str(v),
        None => text.push_str("(none)"),
    }
    text.push_str("\n\nAcceptance criteria:\n");
    if input.acceptance.is_empty() {
        text.push_str("(none)\n");
    } else {
        for item in &input.acceptance {
            text.push_str(&format!("- {item}\n"));
        }
    }
    text.push_str("\nSpec:\n");
    text.push_str(&input.spec);
    text
}

pub(crate) fn build_spec_request(
    format: ApiFormat,
    base_url: &str,
    api_key: &str,
    model: &str,
    input: &SpecInput,
) -> CheckRequest {
    let base = base_url.trim_end_matches('/');
    let user = user_prompt(input);
    match format {
        ApiFormat::OpenaiChat => CheckRequest {
            method: Method::POST,
            url: format!("{base}/chat/completions"),
            headers: key_check::json_bearer_headers(api_key),
            body: Some(json!({
                "model": model,
                "messages": [
                    { "role": "system", "content": SYSTEM_PROMPT },
                    { "role": "user", "content": user },
                ],
                "max_tokens": MAX_TOKENS,
                "temperature": 0,
            })),
        },
        ApiFormat::OpenaiResponses => CheckRequest {
            method: Method::POST,
            url: format!("{base}/responses"),
            headers: key_check::json_bearer_headers(api_key),
            body: Some(json!({
                "model": model,
                "instructions": SYSTEM_PROMPT,
                "input": user,
                "max_output_tokens": MAX_TOKENS,
            })),
        },
        ApiFormat::Anthropic => CheckRequest {
            method: Method::POST,
            url: format!("{}/messages", key_check::anthropic_base(base)),
            headers: key_check::anthropic_headers(api_key),
            body: Some(json!({
                "model": model,
                "system": SYSTEM_PROMPT,
                "messages": [{ "role": "user", "content": user }],
                "max_tokens": MAX_TOKENS,
                "temperature": 0,
            })),
        },
    }
}

fn extract_text(format: ApiFormat, response: &Value) -> Option<String> {
    match format {
        ApiFormat::OpenaiChat => {
            let content = response.pointer("/choices/0/message/content")?;
            if let Some(text) = content.as_str() {
                Some(text.to_string())
            } else {
                let parts = content.as_array()?;
                Some(
                    parts
                        .iter()
                        .filter_map(|p| p.get("text").and_then(Value::as_str))
                        .collect::<Vec<_>>()
                        .join(""),
                )
            }
        }
        ApiFormat::OpenaiResponses => {
            let output = response.get("output")?.as_array()?;
            let mut text = String::new();
            for item in output {
                if let Some(parts) = item.get("content").and_then(Value::as_array) {
                    for part in parts {
                        if part.get("type").and_then(Value::as_str) == Some("output_text")
                            && let Some(piece) = part.get("text").and_then(Value::as_str)
                        {
                            text.push_str(piece);
                        }
                    }
                }
            }
            Some(text)
        }
        ApiFormat::Anthropic => {
            let parts = response.get("content")?.as_array()?;
            let mut text = String::new();
            for part in parts {
                if let Some(piece) = part.get("text").and_then(Value::as_str) {
                    text.push_str(piece);
                }
            }
            Some(text)
        }
    }
}

fn strip_fences(text: &str) -> &str {
    let mut s = text.trim();
    if let Some(rest) = s.strip_prefix("```") {
        let rest = match rest.find('\n') {
            Some(i) => &rest[i + 1..],
            None => rest,
        };
        s = rest.trim();
        if let Some(end) = s.rfind("```") {
            s = s[..end].trim();
        }
    }
    s
}

#[derive(Deserialize)]
struct RawAnswer {
    verdict: String,
    problems: Vec<Problem>,
}

pub(crate) fn outcome_from_text(text: &str) -> Option<CheckOutcome> {
    let stripped = strip_fences(text);
    let start = stripped.find('{')?;
    let end = stripped.rfind('}')?;
    if end < start {
        return None;
    }
    let raw: RawAnswer = serde_json::from_str(&stripped[start..=end]).ok()?;
    if raw
        .problems
        .iter()
        .any(|p| p.rule.trim().is_empty() || p.issue.trim().is_empty() || p.fix.trim().is_empty())
    {
        return None;
    }
    let problems: Vec<Problem> = raw.problems.into_iter().take(MAX_PROBLEMS).collect();
    match raw.verdict.trim().to_ascii_lowercase().as_str() {
        "pass" => Some(CheckOutcome::Pass { notes: problems }),
        "fail" if !problems.is_empty() => Some(CheckOutcome::Fail { problems }),
        _ => None,
    }
}

pub(crate) fn parse_provider_answer(format: ApiFormat, response: &Value) -> Option<CheckOutcome> {
    let text = extract_text(format, response)?;
    outcome_from_text(&text)
}

pub(crate) fn extract_usage(format: ApiFormat, response: &Value) -> (i64, i64) {
    let Some(usage) = response.get("usage") else {
        return (0, 0);
    };
    let field = |name: &str| usage.get(name).and_then(Value::as_i64).unwrap_or(0);
    match format {
        ApiFormat::OpenaiChat => (field("prompt_tokens"), field("completion_tokens")),
        ApiFormat::OpenaiResponses | ApiFormat::Anthropic => {
            (field("input_tokens"), field("output_tokens"))
        }
    }
}

pub(crate) fn compute_cost(
    key: &KeyRow,
    model: &str,
    input_tokens: i64,
    output_tokens: i64,
) -> f64 {
    let (input_price, output_price) = catalog::price_for(key, model);
    (input_tokens as f64 * input_price + output_tokens as f64 * output_price) / 1_000_000.0
}

pub fn problem_lines(problems: &[Problem]) -> String {
    problems
        .iter()
        .map(|p| format!("- [{}] {} → {}", p.rule, p.issue, p.fix))
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn failure_message(model: &str, problems: &[Problem]) -> String {
    format!(
        "Постановка не прошла проверку (модель {model}):\n{}\nПерепиши spec по разделам (см. описание поля spec или guide) и отправь снова.",
        problem_lines(problems)
    )
}

fn redact_outcome(outcome: CheckOutcome, api_key: &str) -> CheckOutcome {
    let redact = |mut p: Problem| {
        p.rule = key_check::sanitize(&p.rule, api_key);
        p.issue = key_check::sanitize(&p.issue, api_key);
        p.fix = key_check::sanitize(&p.fix, api_key);
        p
    };
    match outcome {
        CheckOutcome::Pass { notes } => CheckOutcome::Pass {
            notes: notes.into_iter().map(redact).collect(),
        },
        CheckOutcome::Fail { problems } => CheckOutcome::Fail {
            problems: problems.into_iter().map(redact).collect(),
        },
        CheckOutcome::Skipped { reason } => CheckOutcome::Skipped {
            reason: key_check::sanitize(&reason, api_key),
        },
    }
}

fn request_reason(error: &str) -> String {
    let lower = error.to_ascii_lowercase();
    if lower.contains("timed out") || lower.contains("timeout") {
        "timeout".to_string()
    } else {
        format!("request error: {error}")
    }
}

struct Eval {
    outcome: CheckOutcome,
    key_id: Option<i32>,
    model: Option<String>,
    input_tokens: Option<i64>,
    output_tokens: Option<i64>,
    cost: Option<f64>,
}

fn skipped(reason: impl Into<String>, model: Option<String>, key_id: Option<i32>) -> Eval {
    Eval {
        outcome: CheckOutcome::Skipped {
            reason: reason.into(),
        },
        key_id,
        model,
        input_tokens: None,
        output_tokens: None,
        cost: None,
    }
}

async fn evaluate(db: &Db, settings: &SpecCheckSettings, input: &SpecInput) -> Eval {
    let model = settings
        .model
        .clone()
        .map(|m| m.trim().to_string())
        .filter(|m| !m.is_empty());
    if !settings.enabled {
        return skipped("disabled", model, None);
    }
    let Some(model) = model else {
        return skipped("no key for model", None, None);
    };
    let keys = match catalog::keys(db).await {
        Ok(keys) => keys,
        Err(e) => return skipped(format!("keys error: {e}"), Some(model), None),
    };
    let Some(key) = keys
        .into_iter()
        .find(|k| k.enabled && k.models.iter().any(|m| m == &model))
    else {
        return skipped("no key for model", Some(model), None);
    };
    let format = ApiFormat::parse(&key.api_format).unwrap_or_default();
    let req = build_spec_request(format, &key.base_url, &key.api_key, &model, input);
    let answer = match key_check::send(http_client(), &req, &key.api_key).await {
        Ok(answer) => answer,
        Err(e) => return skipped(request_reason(&e), Some(model), Some(key.id)),
    };
    if !answer.status.is_success() {
        let reason = format!(
            "HTTP {}: {}",
            answer.status.as_u16(),
            key_check::provider_error(&answer, &key.api_key)
        );
        return skipped(reason, Some(model), Some(key.id));
    }
    let Ok(body) = serde_json::from_str::<Value>(&answer.body) else {
        return skipped("unparseable answer", Some(model), Some(key.id));
    };
    let (input_tokens, output_tokens) = extract_usage(format, &body);
    let cost = compute_cost(&key, &model, input_tokens, output_tokens);
    match parse_provider_answer(format, &body) {
        Some(outcome) => Eval {
            outcome: redact_outcome(outcome, &key.api_key),
            key_id: Some(key.id),
            model: Some(model),
            input_tokens: Some(input_tokens),
            output_tokens: Some(output_tokens),
            cost: Some(cost),
        },
        None => Eval {
            outcome: CheckOutcome::Skipped {
                reason: "unparseable answer".to_string(),
            },
            key_id: Some(key.id),
            model: Some(model),
            input_tokens: Some(input_tokens),
            output_tokens: Some(output_tokens),
            cost: Some(cost),
        },
    }
}

async fn record(db: &Db, input: &SpecInput, outcome: &CheckOutcome, eval: &Eval) -> Option<i64> {
    let (verdict, problems, reason) = match outcome {
        CheckOutcome::Pass { notes } => ("pass", notes.clone(), None),
        CheckOutcome::Fail { problems } => ("fail", problems.clone(), None),
        CheckOutcome::Skipped { reason } => ("skipped", Vec::new(), Some(reason.as_str())),
    };
    let result = sqlx::query_scalar::<_, i64>(
        "INSERT INTO spec_checks \
         (repo, title, verdict, problems, reason, model, key_id, input_tokens, output_tokens, cost) \
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10) RETURNING id",
    )
    .bind(&input.repo)
    .bind(&input.title)
    .bind(verdict)
    .bind(Json(&problems))
    .bind(reason)
    .bind(eval.model.as_deref())
    .bind(eval.key_id)
    .bind(eval.input_tokens)
    .bind(eval.output_tokens)
    .bind(eval.cost)
    .fetch_one(db)
    .await;
    match result {
        Ok(id) => Some(id),
        Err(e) => {
            tracing::warn!("spec_check: failed to record check: {e}");
            None
        }
    }
}

pub async fn run_check(db: &Db, settings: &SpecCheckSettings, input: &SpecInput) -> RecordedCheck {
    let eval = evaluate(db, settings, input).await;
    let check_id = record(db, input, &eval.outcome, &eval).await;
    RecordedCheck {
        outcome: eval.outcome,
        check_id,
    }
}

#[allow(dead_code)]
pub async fn check(db: &Db, settings: &SpecCheckSettings, input: &SpecInput) -> CheckOutcome {
    run_check(db, settings, input).await.outcome
}

pub async fn record_skip(
    db: &Db,
    input: &SpecInput,
    reason: &str,
    model: Option<&str>,
) -> Option<i64> {
    let outcome = CheckOutcome::Skipped {
        reason: reason.to_string(),
    };
    let eval = Eval {
        outcome: outcome.clone(),
        key_id: None,
        model: model.map(str::to_string),
        input_tokens: None,
        output_tokens: None,
        cost: None,
    };
    record(db, input, &outcome, &eval).await
}

pub async fn set_task_id(db: &Db, check_id: i64, task_id: i64) -> sqlx::Result<()> {
    sqlx::query("UPDATE spec_checks SET task_id = $1 WHERE id = $2")
        .bind(task_id)
        .bind(check_id)
        .execute(db)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use cluster_protocol::ApiFormat;
    use reqwest::Method;
    use serde_json::{Value, json};
    use sqlx::types::Json;

    use super::{
        CheckOutcome, Problem, SYSTEM_PROMPT, SpecCheckSettings, SpecInput, build_spec_request,
        compute_cost, extract_usage, failure_message, outcome_from_text, parse_provider_answer,
    };
    use crate::catalog::KeyRow;

    fn input() -> SpecInput {
        SpecInput {
            title: "Add endpoint".into(),
            spec: "## Goal\nAdd it.\n## Context\ncrates/x.rs".into(),
            acceptance: vec!["GET /x returns 200".into()],
            verify_cmd: Some("cargo test -p x".into()),
            repo: "owner/repo".into(),
        }
    }

    fn header<'a>(req: &'a super::CheckRequest, name: &str) -> Option<&'a str> {
        req.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    #[test]
    fn builds_requests_for_every_format() {
        let inp = input();
        let user_has_all = |body: &Value, user: &str| {
            user.contains("Add endpoint")
                && user.contains("owner/repo")
                && user.contains("GET /x returns 200")
                && user.contains("cargo test -p x")
                && user.contains("crates/x.rs")
                && !body.to_string().contains("sk-secret")
        };

        let chat = build_spec_request(
            ApiFormat::OpenaiChat,
            "https://api.example.com/",
            "sk-secret",
            "cheap",
            &inp,
        );
        assert_eq!(chat.method, Method::POST);
        assert_eq!(chat.url, "https://api.example.com/chat/completions");
        assert_eq!(header(&chat, "authorization"), Some("Bearer sk-secret"));
        assert_eq!(header(&chat, "content-type"), Some("application/json"));
        let chat_body = chat.body.as_ref().unwrap();
        let chat_user = chat_body["messages"][1]["content"].as_str().unwrap();
        assert!(user_has_all(chat_body, chat_user));
        assert_eq!(chat_body["model"], "cheap");
        assert_eq!(chat_body["max_tokens"], super::MAX_TOKENS);
        assert_eq!(chat_body["temperature"], 0);
        assert_eq!(chat_body["messages"][0]["role"], "system");
        assert_eq!(chat_body["messages"][0]["content"], SYSTEM_PROMPT);
        assert_eq!(chat_body["messages"][1]["role"], "user");
        assert!(chat_body.get("response_format").is_none());

        let responses = build_spec_request(
            ApiFormat::OpenaiResponses,
            "https://api.example.com",
            "sk-secret",
            "cheap",
            &inp,
        );
        assert_eq!(responses.method, Method::POST);
        assert_eq!(responses.url, "https://api.example.com/responses");
        assert_eq!(
            header(&responses, "authorization"),
            Some("Bearer sk-secret")
        );
        let responses_body = responses.body.as_ref().unwrap();
        let responses_user = responses_body["input"].as_str().unwrap();
        assert!(user_has_all(responses_body, responses_user));
        assert_eq!(responses_body["instructions"], SYSTEM_PROMPT);
        assert_eq!(responses_body["max_output_tokens"], super::MAX_TOKENS);
        assert!(responses_body.get("temperature").is_none());
        assert!(responses_body.get("response_format").is_none());

        let anthropic = build_spec_request(
            ApiFormat::Anthropic,
            "https://api.example.com/",
            "sk-secret",
            "cheap",
            &inp,
        );
        assert_eq!(anthropic.method, Method::POST);
        assert_eq!(anthropic.url, "https://api.example.com/v1/messages");
        assert_eq!(header(&anthropic, "x-api-key"), Some("sk-secret"));
        assert_eq!(header(&anthropic, "anthropic-version"), Some("2023-06-01"));
        assert_eq!(
            header(&anthropic, "authorization"),
            Some("Bearer sk-secret")
        );
        let anthropic_body = anthropic.body.as_ref().unwrap();
        let anthropic_user = anthropic_body["messages"][0]["content"].as_str().unwrap();
        assert!(user_has_all(anthropic_body, anthropic_user));
        assert_eq!(anthropic_body["system"], SYSTEM_PROMPT);
        assert_eq!(anthropic_body["max_tokens"], super::MAX_TOKENS);
        assert_eq!(anthropic_body["temperature"], 0);
        assert!(anthropic_body.get("response_format").is_none());
    }

    #[test]
    fn parses_answers_for_every_format_with_fences_and_text() {
        let answer = "Here you go:\n```json\n{\"verdict\":\"pass\",\"problems\":[{\"rule\":\"structure\",\"issue\":\"minor\",\"fix\":\"clarify\"}]}\n```\nThanks.";
        let chat = json!({
            "choices": [{ "message": { "content": answer } }],
            "usage": { "prompt_tokens": 10, "completion_tokens": 20 }
        });
        let responses = json!({
            "output": [{ "content": [{ "type": "output_text", "text": answer }] }],
            "usage": { "input_tokens": 11, "output_tokens": 21 }
        });
        let anthropic = json!({
            "content": [{ "type": "text", "text": answer }],
            "usage": { "input_tokens": 12, "output_tokens": 22 }
        });
        for (format, body) in [
            (ApiFormat::OpenaiChat, &chat),
            (ApiFormat::OpenaiResponses, &responses),
            (ApiFormat::Anthropic, &anthropic),
        ] {
            let outcome = parse_provider_answer(format, body).unwrap();
            match outcome {
                CheckOutcome::Pass { notes } => {
                    assert_eq!(notes.len(), 1);
                    assert_eq!(notes[0].rule, "structure");
                }
                other => panic!("unexpected outcome: {other:?}"),
            }
        }
        assert_eq!(extract_usage(ApiFormat::OpenaiChat, &chat), (10, 20));
        assert_eq!(
            extract_usage(ApiFormat::OpenaiResponses, &responses),
            (11, 21)
        );
        assert_eq!(extract_usage(ApiFormat::Anthropic, &anthropic), (12, 22));
    }

    #[test]
    fn outcome_mapping_and_invalid_answers() {
        let fail = outcome_from_text(
            r#"{"verdict":"fail","problems":[{"rule":"scope","issue":"two tasks","fix":"split"}]}"#,
        )
        .unwrap();
        match fail {
            CheckOutcome::Fail { problems } => {
                assert_eq!(problems.len(), 1);
                assert_eq!(problems[0].rule, "scope");
            }
            other => panic!("unexpected outcome: {other:?}"),
        }
        let pass = outcome_from_text(r#"{"verdict":"pass","problems":[]}"#).unwrap();
        assert_eq!(pass, CheckOutcome::Pass { notes: Vec::new() });
        assert!(outcome_from_text("not json").is_none());
        assert!(outcome_from_text(r#"{"verdict":"maybe"}"#).is_none());
        assert!(outcome_from_text(r#"{"verdict":"pass"}"#).is_none());
        assert!(outcome_from_text(r#"{"verdict":"fail"}"#).is_none());
        assert!(outcome_from_text(r#"{"verdict":"fail","problems":[]}"#).is_none());
        assert!(outcome_from_text(r#"{"verdict":"fail","problems":[{}]}"#).is_none());
        assert!(
            outcome_from_text(
                r#"{"verdict":"fail","problems":[{"rule":"scope","issue":"","fix":"split"}]}"#
            )
            .is_none()
        );
        let invalid = json!({ "choices": [{ "message": { "content": "oops" } }] });
        assert!(parse_provider_answer(ApiFormat::OpenaiChat, &invalid).is_none());
    }

    #[test]
    fn redacts_provider_key_from_problems() {
        let outcome = CheckOutcome::Fail {
            problems: vec![Problem {
                rule: "scope".into(),
                issue: "bad sk-secret here".into(),
                fix: "remove sk-secret".into(),
            }],
        };
        let redacted = super::redact_outcome(outcome, "sk-secret");
        match redacted {
            CheckOutcome::Fail { problems } => {
                assert_eq!(problems[0].issue, "bad *** here");
                assert_eq!(problems[0].fix, "remove ***");
            }
            other => panic!("unexpected outcome: {other:?}"),
        }
    }

    #[test]
    fn computes_cost_from_key_prices() {
        let mut model_prices = HashMap::new();
        model_prices.insert(
            "cheap".to_string(),
            crate::catalog::ModelPrice {
                input: 2.0,
                output: 4.0,
            },
        );
        let key = KeyRow {
            id: 1,
            name: "k".into(),
            base_url: "https://api.example.com".into(),
            api_format: "openai-chat".into(),
            api_key: "sk-secret".into(),
            models: vec!["cheap".into()],
            max_concurrent: 1,
            price_input: 1.0,
            price_output: 3.0,
            model_prices: Json(model_prices),
            context_limit: None,
            output_limit: None,
            enabled: true,
        };
        let cost = compute_cost(&key, "cheap", 500_000, 250_000);
        assert!((cost - 2.0).abs() < 1e-9);
        let fallback = compute_cost(&key, "other", 1_000_000, 1_000_000);
        assert!((fallback - 4.0).abs() < 1e-9);
    }

    #[test]
    fn failure_message_lists_problems_in_russian() {
        let problems = vec![
            Problem {
                rule: "structure".into(),
                issue: "один абзац".into(),
                fix: "разбей на разделы".into(),
            },
            Problem {
                rule: "verify".into(),
                issue: "нет команды".into(),
                fix: "добавь cargo test".into(),
            },
        ];
        let text = failure_message("cheap", &problems);
        assert!(text.starts_with("Постановка не прошла проверку (модель cheap):\n"));
        assert!(text.contains("- [structure] один абзац → разбей на разделы\n"));
        assert!(text.contains("- [verify] нет команды → добавь cargo test\n"));
        assert!(text.ends_with(
            "Перепиши spec по разделам (см. описание поля spec или guide) и отправь снова."
        ));
    }

    #[test]
    fn default_settings_are_disabled() {
        let cfg = SpecCheckSettings::default();
        assert!(!cfg.enabled);
        assert_eq!(cfg.model, None);
    }

    #[sqlx::test]
    #[ignore = "requires a PostgreSQL test server"]
    async fn settings_and_checks_roundtrip(db: crate::db::Db) -> sqlx::Result<()> {
        let defaults = super::settings(&db).await?;
        assert!(!defaults.enabled);
        assert_eq!(defaults.model, None);

        let off = SpecCheckSettings {
            enabled: false,
            model: None,
        };
        super::save_settings(&db, &off).await.unwrap();
        assert_eq!(super::settings(&db).await?, off);

        sqlx::query(
            "INSERT INTO provider_keys (name,base_url,api_format,api_key,models,max_concurrent,price_input,price_output) \
             VALUES ('k','https://api.example.com','openai-chat','secret',ARRAY['m1'],1,1,2)",
        )
        .execute(&db)
        .await?;
        let on = SpecCheckSettings {
            enabled: true,
            model: Some("m1".into()),
        };
        super::save_settings(&db, &on).await.unwrap();
        assert_eq!(super::settings(&db).await?, on);

        let input = SpecInput {
            title: "t".into(),
            spec: "s".into(),
            acceptance: vec![],
            verify_cmd: None,
            repo: "o/r".into(),
        };
        let id = super::record_skip(&db, &input, "orchestrator", Some("m1"))
            .await
            .unwrap();
        let (verdict, reason, model): (String, Option<String>, Option<String>) =
            sqlx::query_as("SELECT verdict, reason, model FROM spec_checks WHERE id = $1")
                .bind(id)
                .fetch_one(&db)
                .await?;
        assert_eq!(verdict, "skipped");
        assert_eq!(reason.as_deref(), Some("orchestrator"));
        assert_eq!(model.as_deref(), Some("m1"));
        Ok(())
    }
}
