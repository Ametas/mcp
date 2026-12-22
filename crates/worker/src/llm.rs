use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{Context, anyhow};
use cluster_protocol::{ApiFormat, LlmEndpoint, StepUsage, Usage};
use reqwest::Response;
use reqwest::header::HeaderValue;
use serde_json::{Value, json};

const MAX_LINE_BYTES: usize = 4 * 1024 * 1024;
const MAX_TOTAL_BYTES: usize = 16 * 1024 * 1024;
const MAX_ERROR_CHARS: usize = 300;
const INVALID_SSE_JSON: &str = "invalid JSON in SSE data";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const IDLE_TIMEOUT: Duration = Duration::from_secs(180);
const RETRY_DELAYS: [Duration; 3] = [
    Duration::from_secs(3),
    Duration::from_secs(10),
    Duration::from_secs(30),
];

pub struct ToolDef {
    pub name: &'static str,
    pub description: &'static str,
    pub parameters: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    /// Raw JSON text, may be invalid.
    pub arguments: String,
}

#[derive(Debug, Clone)]
pub enum Message {
    User(String),
    /// Our own copy of a provider answer; `raw` is sent back unchanged.
    Assistant {
        raw: serde_json::Value,
    },
    ToolResults(Vec<ToolResult>),
}

#[derive(Debug, Clone)]
pub struct ToolResult {
    pub id: String,
    pub content: String,
    pub is_error: bool,
}

pub struct Turn {
    pub text: String,
    pub tool_calls: Vec<ToolCall>,
    pub raw: serde_json::Value,
    pub usage: cluster_protocol::StepUsage,
    /// The answer was cut by the output limit.
    pub truncated: bool,
}

pub enum ToolChoice {
    Auto,
    /// The model must call this tool.
    Force(&'static str),
}

pub struct Client {
    http: reqwest::Client,
    endpoint: LlmEndpoint,
    retry_delays: [Duration; 3],
    idle_timeout: Duration,
    next_step: AtomicU64,
}

impl Client {
    pub fn new(endpoint: cluster_protocol::LlmEndpoint) -> anyhow::Result<Self> {
        let http = reqwest::Client::builder()
            .user_agent(concat!("ai-cluster-worker/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(CONNECT_TIMEOUT)
            .build()
            .context("building LLM HTTP client")?;
        Ok(Self {
            http,
            endpoint,
            retry_delays: RETRY_DELAYS,
            idle_timeout: IDLE_TIMEOUT,
            next_step: AtomicU64::new(0),
        })
    }

    pub async fn turn(
        &self,
        system: &str,
        messages: &[Message],
        tools: &[ToolDef],
        choice: ToolChoice,
    ) -> anyhow::Result<Turn> {
        let step = self.next_step.fetch_add(1, Ordering::Relaxed) + 1;
        let attempts = self.retry_delays.len() + 1;
        for attempt in 0..attempts {
            match self.attempt(system, messages, tools, &choice, step).await {
                Ok(turn) => return Ok(turn),
                Err(err) => {
                    if !err.retryable || attempt + 1 == attempts {
                        return Err(anyhow!("{}", self.redact(&err.message)));
                    }
                    let delay = retry_wait(&err, self.retry_delays[attempt]);
                    tokio::time::sleep(delay).await;
                }
            }
        }
        unreachable!("at least one attempt")
    }

    /// Adds one step to the totals: tokens, `steps += 1`, cost from the endpoint's prices.
    pub fn add_usage(&self, total: &mut Usage, step: &StepUsage) {
        let input = step.input_tokens + step.cache_read_tokens + step.cache_write_tokens;
        let output = step.output_tokens + step.reasoning_tokens;
        total.cost_usd += (input as f64 * self.endpoint.price_input
            + output as f64 * self.endpoint.price_output)
            / 1_000_000.0;
        total.input_tokens += step.input_tokens;
        total.output_tokens += step.output_tokens;
        total.reasoning_tokens += step.reasoning_tokens;
        total.cache_read_tokens += step.cache_read_tokens;
        total.cache_write_tokens += step.cache_write_tokens;
        total.steps += 1;
    }

    async fn attempt(
        &self,
        system: &str,
        messages: &[Message],
        tools: &[ToolDef],
        choice: &ToolChoice,
        step: u64,
    ) -> std::result::Result<Turn, AttemptError> {
        let (url, body) = self.request(system, messages, tools, choice);
        let mut builder = self.http.post(&url).json(&body);
        builder = match self.endpoint.api_format {
            ApiFormat::OpenaiChat | ApiFormat::OpenaiResponses => {
                builder.bearer_auth(&self.endpoint.api_key)
            }
            ApiFormat::Anthropic => builder
                .header("x-api-key", &self.endpoint.api_key)
                .header("anthropic-version", "2023-06-01")
                .bearer_auth(&self.endpoint.api_key),
        };
        let resp = match tokio::time::timeout(self.idle_timeout, builder.send()).await {
            Err(_) => return Err(AttemptError::retryable("idle timeout")),
            Ok(Err(e)) => {
                return Err(AttemptError::retryable(format!(
                    "request error: {}",
                    sanitize_err(e, &self.endpoint.api_key)
                )));
            }
            Ok(Ok(resp)) => resp,
        };
        let status = resp.status();
        let status_code = status.as_u16();
        if !status.is_success() {
            let retry_after = parse_retry_after(resp.headers().get("retry-after"));
            let retryable = is_retryable_status(status);
            let body_text = match tokio::time::timeout(self.idle_timeout, resp.text()).await {
                Ok(Ok(text)) => text,
                Ok(Err(e)) => {
                    return Err(AttemptError {
                        message: format!(
                            "HTTP {}: reading error body: {}",
                            status_code,
                            sanitize_err(e, &self.endpoint.api_key)
                        ),
                        retryable,
                        retry_after,
                    });
                }
                Err(_) => {
                    return Err(AttemptError {
                        message: format!("HTTP {status_code}: idle timeout"),
                        retryable,
                        retry_after,
                    });
                }
            };
            let msg = provider_error_message(&body_text, &self.endpoint.api_key);
            let message = if msg.is_empty() {
                format!("HTTP {status_code}")
            } else {
                format!("HTTP {status_code}: {msg}")
            };
            return Err(AttemptError {
                message,
                retryable,
                retry_after,
            });
        }
        let parsed = match self.endpoint.api_format {
            ApiFormat::OpenaiChat => {
                parse_chat(resp, self.idle_timeout, &self.endpoint.api_key, step).await
            }
            ApiFormat::OpenaiResponses => {
                parse_responses(resp, self.idle_timeout, &self.endpoint.api_key, step).await
            }
            ApiFormat::Anthropic => {
                parse_anthropic(resp, self.idle_timeout, &self.endpoint.api_key, step).await
            }
        };
        parsed.map_err(|mut err| {
            if !err.message.starts_with("HTTP ") {
                err.message = format!("HTTP {status_code}: {}", err.message);
            }
            err
        })
    }

    fn request(
        &self,
        system: &str,
        messages: &[Message],
        tools: &[ToolDef],
        choice: &ToolChoice,
    ) -> (String, Value) {
        let base = self.endpoint.base_url.trim_end_matches('/');
        match self.endpoint.api_format {
            ApiFormat::OpenaiChat => (
                format!("{base}/chat/completions"),
                self.chat_body(system, messages, tools, choice),
            ),
            ApiFormat::OpenaiResponses => (
                format!("{base}/responses"),
                self.responses_body(system, messages, tools, choice),
            ),
            ApiFormat::Anthropic => (
                format!("{}/messages", anthropic_base(base)),
                self.anthropic_body(system, messages, tools, choice),
            ),
        }
    }

    fn effort(&self) -> Option<&str> {
        self.endpoint.effort.as_deref().filter(|e| !e.is_empty())
    }

    fn chat_body(
        &self,
        system: &str,
        messages: &[Message],
        tools: &[ToolDef],
        choice: &ToolChoice,
    ) -> Value {
        let mut msgs = Vec::new();
        msgs.push(json!({"role": "system", "content": system}));
        for message in messages {
            match message {
                Message::User(text) => msgs.push(json!({"role": "user", "content": text})),
                Message::Assistant { raw } => msgs.push(raw.clone()),
                Message::ToolResults(results) => {
                    for result in results {
                        msgs.push(json!({
                            "role": "tool",
                            "tool_call_id": result.id,
                            "content": result.content,
                        }));
                    }
                }
            }
        }
        let tools_json: Vec<Value> = tools
            .iter()
            .map(|t| {
                json!({
                    "type": "function",
                    "function": {
                        "name": t.name,
                        "description": t.description,
                        "parameters": t.parameters,
                    }
                })
            })
            .collect();
        let tool_choice = match choice {
            ToolChoice::Auto => json!("auto"),
            ToolChoice::Force(name) => {
                json!({"type": "function", "function": {"name": name}})
            }
        };
        let mut body = json!({
            "model": self.endpoint.model,
            "messages": msgs,
            "tools": tools_json,
            "tool_choice": tool_choice,
            "stream": true,
            "stream_options": {"include_usage": true},
        });
        if let Some(effort) = self.effort() {
            body["reasoning_effort"] = json!(effort);
        }
        if let Some(limit) = self.endpoint.output_limit {
            body["max_tokens"] = json!(limit);
        }
        body
    }

    fn responses_body(
        &self,
        system: &str,
        messages: &[Message],
        tools: &[ToolDef],
        choice: &ToolChoice,
    ) -> Value {
        let mut input = Vec::new();
        for message in messages {
            match message {
                Message::User(text) => input.push(json!({"role": "user", "content": text})),
                Message::Assistant { raw } => match raw {
                    Value::Array(items) => input.extend(items.iter().cloned()),
                    other => input.push(other.clone()),
                },
                Message::ToolResults(results) => {
                    for result in results {
                        input.push(json!({
                            "type": "function_call_output",
                            "call_id": result.id,
                            "output": result.content,
                        }));
                    }
                }
            }
        }
        let tools_json: Vec<Value> = tools
            .iter()
            .map(|t| {
                json!({
                    "type": "function",
                    "name": t.name,
                    "description": t.description,
                    "parameters": t.parameters,
                    "strict": false,
                })
            })
            .collect();
        let tool_choice = match choice {
            ToolChoice::Auto => json!("auto"),
            ToolChoice::Force(name) => json!({"type": "function", "name": name}),
        };
        let mut body = json!({
            "model": self.endpoint.model,
            "instructions": system,
            "input": input,
            "tools": tools_json,
            "tool_choice": tool_choice,
            "store": false,
            "include": ["reasoning.encrypted_content"],
            "stream": true,
        });
        if let Some(effort) = self.effort() {
            body["reasoning"] = json!({"effort": effort});
        }
        if let Some(limit) = self.endpoint.output_limit {
            body["max_output_tokens"] = json!(limit);
        }
        body
    }

    fn anthropic_body(
        &self,
        system: &str,
        messages: &[Message],
        tools: &[ToolDef],
        choice: &ToolChoice,
    ) -> Value {
        let mut msgs = Vec::new();
        let mut last_user: Option<usize> = None;
        for message in messages {
            match message {
                Message::User(text) => {
                    msgs.push(json!({
                        "role": "user",
                        "content": [{"type": "text", "text": text}],
                    }));
                    last_user = Some(msgs.len() - 1);
                }
                Message::Assistant { raw } => msgs.push(raw.clone()),
                Message::ToolResults(results) => {
                    if results.is_empty() {
                        continue;
                    }
                    let blocks: Vec<Value> = results
                        .iter()
                        .map(|r| {
                            json!({
                                "type": "tool_result",
                                "tool_use_id": r.id,
                                "content": r.content,
                                "is_error": r.is_error,
                            })
                        })
                        .collect();
                    msgs.push(json!({"role": "user", "content": blocks}));
                    last_user = Some(msgs.len() - 1);
                }
            }
        }
        if let Some(index) = last_user
            && let Some(content) = msgs[index].get_mut("content").and_then(Value::as_array_mut)
            && let Some(last) = content.last_mut().and_then(Value::as_object_mut)
        {
            last.insert("cache_control".into(), json!({"type": "ephemeral"}));
        }
        let tools_json: Vec<Value> = tools
            .iter()
            .map(|t| {
                json!({
                    "name": t.name,
                    "description": t.description,
                    "input_schema": t.parameters,
                })
            })
            .collect();
        let tool_choice = match choice {
            ToolChoice::Auto => json!({"type": "auto"}),
            ToolChoice::Force(name) => json!({"type": "tool", "name": name}),
        };
        json!({
            "model": self.endpoint.model,
            "max_tokens": self.endpoint.output_limit.unwrap_or(16000),
            "system": [{
                "type": "text",
                "text": system,
                "cache_control": {"type": "ephemeral"},
            }],
            "messages": msgs,
            "tools": tools_json,
            "tool_choice": tool_choice,
            "stream": true,
        })
    }

    fn redact(&self, text: &str) -> String {
        sanitize(text, &self.endpoint.api_key)
    }
}

fn anthropic_base(base_url: &str) -> String {
    let base = base_url.trim_end_matches('/');
    if base.ends_with("/v1") {
        base.to_string()
    } else {
        format!("{base}/v1")
    }
}

struct AttemptError {
    message: String,
    retryable: bool,
    retry_after: Option<Duration>,
}

impl AttemptError {
    fn retryable(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            retryable: true,
            retry_after: None,
        }
    }

    fn fatal(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            retryable: false,
            retry_after: None,
        }
    }
}

fn retry_wait(err: &AttemptError, default: Duration) -> Duration {
    err.retry_after.unwrap_or(default)
}

fn parse_retry_after(value: Option<&HeaderValue>) -> Option<Duration> {
    let secs: u64 = value?.to_str().ok()?.trim().parse().ok()?;
    Some(Duration::from_secs(secs.min(60)))
}

fn is_retryable_status(status: reqwest::StatusCode) -> bool {
    matches!(status.as_u16(), 408 | 409 | 429) || status.is_server_error()
}

fn sanitize(text: &str, api_key: &str) -> String {
    if api_key.is_empty() {
        text.to_string()
    } else {
        text.replace(api_key, "[redacted]")
    }
}

fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_string()
    } else {
        text.chars().take(max).collect()
    }
}

fn provider_snippet(text: &str, api_key: &str) -> String {
    truncate(&sanitize(text.trim(), api_key), MAX_ERROR_CHARS)
}

fn sanitize_err(err: reqwest::Error, api_key: &str) -> String {
    sanitize(&err.without_url().to_string(), api_key)
}

fn provider_error_message(body: &str, api_key: &str) -> String {
    let raw = if let Ok(value) = serde_json::from_str::<Value>(body) {
        let mut found = None;
        for pointer in ["/error/message", "/error", "/message", "/detail"] {
            if let Some(text) = value
                .pointer(pointer)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                found = Some(text.to_string());
                break;
            }
        }
        found.unwrap_or_else(|| body.trim().to_string())
    } else {
        body.trim().to_string()
    };
    provider_snippet(&raw, api_key)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Flow {
    Continue,
    Stop,
}

async fn read_sse<F>(
    mut resp: Response,
    idle: Duration,
    api_key: &str,
    mut handle: F,
) -> std::result::Result<(), AttemptError>
where
    F: FnMut(&str) -> std::result::Result<Flow, AttemptError>,
{
    let mut buf: Vec<u8> = Vec::new();
    let mut start = 0usize;
    let mut total = 0usize;
    let mut data = String::new();
    let mut has_data = false;
    loop {
        let next = match tokio::time::timeout(idle, resp.chunk()).await {
            Err(_) => return Err(AttemptError::retryable("idle timeout")),
            Ok(Err(e)) => {
                return Err(AttemptError::retryable(format!(
                    "read error: {}",
                    sanitize_err(e, api_key)
                )));
            }
            Ok(Ok(Some(bytes))) => Some(bytes),
            Ok(Ok(None)) => None,
        };
        let Some(bytes) = next else {
            if start < buf.len() {
                let mut end = buf.len();
                if end > start && buf[end - 1] == b'\r' {
                    end -= 1;
                }
                let line_bytes = &buf[start..end];
                if line_bytes.len() > MAX_LINE_BYTES {
                    return Err(AttemptError::fatal("SSE line exceeds 4 MiB"));
                }
                if let Ok(line) = std::str::from_utf8(line_bytes) {
                    match handle_line(line, &mut data, &mut has_data, &mut handle) {
                        Ok(Flow::Stop) => return Ok(()),
                        Ok(Flow::Continue) => {}
                        Err(err) if err.message == INVALID_SSE_JSON => {}
                        Err(err) => return Err(err),
                    }
                }
            }
            match handle_line("", &mut data, &mut has_data, &mut handle) {
                Ok(_) => {}
                Err(err) if err.message == INVALID_SSE_JSON => {}
                Err(err) => return Err(err),
            }
            break;
        };
        total += bytes.len();
        if total > MAX_TOTAL_BYTES {
            return Err(AttemptError::fatal("response exceeds 16 MiB"));
        }
        buf.extend_from_slice(&bytes);
        let mut stopped = false;
        while let Some(rel) = buf[start..].iter().position(|&b| b == b'\n') {
            let line_end = start + rel;
            let mut end = line_end;
            if end > start && buf[end - 1] == b'\r' {
                end -= 1;
            }
            let line_bytes = &buf[start..end];
            if line_bytes.len() > MAX_LINE_BYTES {
                return Err(AttemptError::fatal("SSE line exceeds 4 MiB"));
            }
            let line = std::str::from_utf8(line_bytes)
                .map_err(|_| AttemptError::fatal("invalid UTF-8 in stream"))?;
            start = line_end + 1;
            if handle_line(line, &mut data, &mut has_data, &mut handle)? == Flow::Stop {
                stopped = true;
                break;
            }
        }
        if stopped {
            break;
        }
        if start > 0 {
            buf.drain(..start);
            start = 0;
        }
        if buf.len() > MAX_LINE_BYTES {
            return Err(AttemptError::fatal("SSE line exceeds 4 MiB"));
        }
    }
    Ok(())
}

fn handle_line<F>(
    line: &str,
    data: &mut String,
    has_data: &mut bool,
    handle: &mut F,
) -> std::result::Result<Flow, AttemptError>
where
    F: FnMut(&str) -> std::result::Result<Flow, AttemptError>,
{
    if line.is_empty() {
        if *has_data {
            let payload = std::mem::take(data);
            *has_data = false;
            return handle(&payload);
        }
        return Ok(Flow::Continue);
    }
    if line.starts_with(':') {
        return Ok(Flow::Continue);
    }
    let (field, value) = match line.split_once(':') {
        Some((field, value)) => (field, value.strip_prefix(' ').unwrap_or(value)),
        None => (line, ""),
    };
    if field == "data" {
        if *has_data {
            data.push('\n');
        }
        data.push_str(value);
        *has_data = true;
    }
    Ok(Flow::Continue)
}

#[derive(Default)]
struct ChatState {
    text: String,
    reasoning: String,
    tools: BTreeMap<u64, ChatTool>,
    finish: Option<String>,
    usage: Option<StepUsage>,
}

#[derive(Default)]
struct ChatTool {
    id: Option<String>,
    name: String,
    arguments: String,
}

async fn parse_chat(
    resp: Response,
    idle: Duration,
    api_key: &str,
    step: u64,
) -> std::result::Result<Turn, AttemptError> {
    let mut state = ChatState::default();
    read_sse(resp, idle, api_key, |payload| {
        if payload.trim() == "[DONE]" {
            return Ok(Flow::Stop);
        }
        let value: Value =
            serde_json::from_str(payload).map_err(|_| AttemptError::fatal(INVALID_SSE_JSON))?;
        // Sent with HTTP 200 once the stream has started, mostly an overload.
        if let Some(error) = value.get("error").filter(|e| !e.is_null()) {
            let msg = error
                .get("message")
                .and_then(Value::as_str)
                .or_else(|| error.as_str())
                .unwrap_or("stream error");
            return Err(AttemptError::retryable(format!(
                "provider error: {}",
                provider_snippet(msg, api_key)
            )));
        }
        if let Some(usage) = value.get("usage").filter(|u| u.is_object()) {
            state.usage = Some(parse_chat_usage(usage));
        }
        if let Some(choice) = value
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|choices| choices.first())
        {
            if let Some(delta) = choice.get("delta") {
                if let Some(content) = delta.get("content").and_then(Value::as_str) {
                    state.text.push_str(content);
                }
                if let Some(reasoning) = delta.get("reasoning_content").and_then(Value::as_str) {
                    state.reasoning.push_str(reasoning);
                }
                if let Some(tool_calls) = delta.get("tool_calls").and_then(Value::as_array) {
                    for call in tool_calls {
                        let index = call.get("index").and_then(Value::as_u64).unwrap_or(0);
                        let entry = state.tools.entry(index).or_default();
                        if let Some(id) = call.get("id").and_then(Value::as_str)
                            && !id.is_empty()
                        {
                            entry.id = Some(id.to_string());
                        }
                        if let Some(function) = call.get("function") {
                            if let Some(name) = function.get("name").and_then(Value::as_str)
                                && !name.is_empty()
                            {
                                entry.name = name.to_string();
                            }
                            if let Some(args) = function.get("arguments").and_then(Value::as_str) {
                                entry.arguments.push_str(args);
                            }
                        }
                    }
                }
            }
            if let Some(reason) = choice.get("finish_reason").and_then(Value::as_str)
                && !reason.is_empty()
            {
                state.finish = Some(reason.to_string());
            }
        }
        Ok(Flow::Continue)
    })
    .await?;
    let Some(finish) = state.finish else {
        return Err(AttemptError::retryable("stream ended before finish"));
    };
    let mut tool_calls = Vec::new();
    let mut raw_tool_calls = Vec::new();
    for (index, tool) in state.tools {
        let id = tool
            .id
            .filter(|id| !id.is_empty())
            .unwrap_or_else(|| format!("call_{step}_{index}"));
        raw_tool_calls.push(json!({
            "id": id,
            "type": "function",
            "function": {"name": tool.name, "arguments": tool.arguments},
        }));
        tool_calls.push(ToolCall {
            id,
            name: tool.name,
            arguments: tool.arguments,
        });
    }
    let mut raw = serde_json::Map::new();
    raw.insert("role".into(), json!("assistant"));
    raw.insert(
        "content".into(),
        if state.text.is_empty() {
            Value::Null
        } else {
            Value::String(state.text.clone())
        },
    );
    if !raw_tool_calls.is_empty() {
        raw.insert("tool_calls".into(), Value::Array(raw_tool_calls));
    }
    if !state.reasoning.is_empty() {
        raw.insert("reasoning_content".into(), json!(state.reasoning));
    }
    Ok(Turn {
        text: state.text,
        tool_calls,
        raw: Value::Object(raw),
        usage: state.usage.unwrap_or_default(),
        truncated: finish == "length",
    })
}

fn parse_chat_usage(usage: &Value) -> StepUsage {
    let prompt = usage
        .get("prompt_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let completion = usage
        .get("completion_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cached = usage
        .pointer("/prompt_tokens_details/cached_tokens")
        .and_then(Value::as_u64)
        .or_else(|| usage.get("prompt_cache_hit_tokens").and_then(Value::as_u64))
        .unwrap_or(0);
    let reasoning = usage
        .pointer("/completion_tokens_details/reasoning_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    StepUsage {
        input_tokens: prompt.saturating_sub(cached),
        cache_read_tokens: cached,
        cache_write_tokens: 0,
        output_tokens: completion.saturating_sub(reasoning),
        reasoning_tokens: reasoning,
    }
}

#[derive(Default)]
struct ResponsesState {
    items: Vec<Value>,
    usage: Option<StepUsage>,
    done: bool,
    truncated: bool,
}

async fn parse_responses(
    resp: Response,
    idle: Duration,
    api_key: &str,
    step: u64,
) -> std::result::Result<Turn, AttemptError> {
    let mut state = ResponsesState::default();
    read_sse(resp, idle, api_key, |payload| {
        let value: Value =
            serde_json::from_str(payload).map_err(|_| AttemptError::fatal(INVALID_SSE_JSON))?;
        match value.get("type").and_then(Value::as_str).unwrap_or("") {
            "response.output_item.done" => {
                if let Some(item) = value.get("item")
                    && !item.is_null()
                {
                    state.items.push(item.clone());
                }
            }
            "response.completed" | "response.incomplete" => {
                let incomplete =
                    value.get("type").and_then(Value::as_str) == Some("response.incomplete");
                if let Some(usage) = value.pointer("/response/usage").filter(|u| u.is_object()) {
                    state.usage = Some(parse_responses_usage(usage));
                }
                state.done = true;
                state.truncated = incomplete;
                return Ok(Flow::Stop);
            }
            "response.failed" => {
                let msg = value
                    .pointer("/response/error/message")
                    .and_then(Value::as_str)
                    .or_else(|| value.pointer("/response/error").and_then(Value::as_str))
                    .or_else(|| value.get("message").and_then(Value::as_str))
                    .unwrap_or("response failed");
                return Err(AttemptError::retryable(format!(
                    "provider error: {}",
                    provider_snippet(msg, api_key)
                )));
            }
            "error" => {
                let msg = value
                    .get("message")
                    .and_then(Value::as_str)
                    .or_else(|| value.pointer("/error/message").and_then(Value::as_str))
                    .unwrap_or("stream error");
                return Err(AttemptError::retryable(format!(
                    "provider error: {}",
                    provider_snippet(msg, api_key)
                )));
            }
            _ => {}
        }
        Ok(Flow::Continue)
    })
    .await?;
    if !state.done {
        return Err(AttemptError::retryable("stream ended before finish"));
    }
    let mut text = String::new();
    let mut tool_calls = Vec::new();
    for item in &state.items {
        match item.get("type").and_then(Value::as_str).unwrap_or("") {
            "message" => {
                if let Some(content) = item.get("content").and_then(Value::as_array) {
                    for part in content {
                        if part.get("type").and_then(Value::as_str) == Some("output_text")
                            && let Some(part_text) = part.get("text").and_then(Value::as_str)
                        {
                            text.push_str(part_text);
                        }
                    }
                }
            }
            "function_call" => {
                let raw_id = item.get("call_id").and_then(Value::as_str).unwrap_or("");
                let id = if raw_id.is_empty() {
                    format!("call_{step}_{}", tool_calls.len())
                } else {
                    raw_id.to_string()
                };
                let name = item
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let arguments = item
                    .get("arguments")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                tool_calls.push(ToolCall {
                    id,
                    name,
                    arguments,
                });
            }
            _ => {}
        }
    }
    Ok(Turn {
        text,
        tool_calls,
        raw: Value::Array(state.items),
        usage: state.usage.unwrap_or_default(),
        truncated: state.truncated,
    })
}

fn parse_responses_usage(usage: &Value) -> StepUsage {
    let input = usage
        .get("input_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let output = usage
        .get("output_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cached = usage
        .pointer("/input_tokens_details/cached_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let reasoning = usage
        .pointer("/output_tokens_details/reasoning_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    StepUsage {
        input_tokens: input.saturating_sub(cached),
        cache_read_tokens: cached,
        cache_write_tokens: 0,
        output_tokens: output.saturating_sub(reasoning),
        reasoning_tokens: reasoning,
    }
}

#[derive(Default)]
struct AnthropicState {
    blocks: BTreeMap<u64, AnthropicBlock>,
    usage: StepUsage,
    done: bool,
    truncated: bool,
}

enum AnthropicBlock {
    Text {
        text: String,
    },
    ToolUse {
        id: String,
        name: String,
        partial: String,
    },
    Thinking {
        thinking: String,
        signature: String,
    },
    Other(Value),
}

async fn parse_anthropic(
    resp: Response,
    idle: Duration,
    api_key: &str,
    step: u64,
) -> std::result::Result<Turn, AttemptError> {
    let mut state = AnthropicState::default();
    read_sse(resp, idle, api_key, |payload| {
        let value: Value =
            serde_json::from_str(payload).map_err(|_| AttemptError::fatal(INVALID_SSE_JSON))?;
        match value.get("type").and_then(Value::as_str).unwrap_or("") {
            "message_start" => {
                if let Some(usage) = value.pointer("/message/usage") {
                    state.usage.input_tokens = usage
                        .get("input_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    state.usage.cache_read_tokens = usage
                        .get("cache_read_input_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    state.usage.cache_write_tokens = usage
                        .get("cache_creation_input_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                }
            }
            "content_block_start" => {
                let index = value.get("index").and_then(Value::as_u64).unwrap_or(0);
                let block = value.get("content_block").cloned().unwrap_or(Value::Null);
                let block = match block.get("type").and_then(Value::as_str).unwrap_or("") {
                    "text" => AnthropicBlock::Text {
                        text: block
                            .get("text")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                    },
                    "tool_use" => AnthropicBlock::ToolUse {
                        id: block
                            .get("id")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                        name: block
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                        partial: String::new(),
                    },
                    "thinking" => AnthropicBlock::Thinking {
                        thinking: block
                            .get("thinking")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                        signature: block
                            .get("signature")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                    },
                    _ => AnthropicBlock::Other(block),
                };
                state.blocks.insert(index, block);
            }
            "content_block_delta" => {
                let index = value.get("index").and_then(Value::as_u64).unwrap_or(0);
                if let (Some(block), Some(delta)) =
                    (state.blocks.get_mut(&index), value.get("delta"))
                {
                    match delta.get("type").and_then(Value::as_str).unwrap_or("") {
                        "text_delta" => {
                            if let AnthropicBlock::Text { text } = block
                                && let Some(piece) = delta.get("text").and_then(Value::as_str)
                            {
                                text.push_str(piece);
                            }
                        }
                        "input_json_delta" => {
                            if let AnthropicBlock::ToolUse { partial, .. } = block
                                && let Some(piece) =
                                    delta.get("partial_json").and_then(Value::as_str)
                            {
                                partial.push_str(piece);
                            }
                        }
                        "thinking_delta" => {
                            if let AnthropicBlock::Thinking { thinking, .. } = block
                                && let Some(piece) = delta.get("thinking").and_then(Value::as_str)
                            {
                                thinking.push_str(piece);
                            }
                        }
                        "signature_delta" => {
                            if let AnthropicBlock::Thinking { signature, .. } = block
                                && let Some(piece) = delta.get("signature").and_then(Value::as_str)
                            {
                                signature.push_str(piece);
                            }
                        }
                        _ => {}
                    }
                }
            }
            "message_delta" => {
                if value.pointer("/delta/stop_reason").and_then(Value::as_str) == Some("max_tokens")
                {
                    state.truncated = true;
                }
                if let Some(output) = value
                    .pointer("/usage/output_tokens")
                    .and_then(Value::as_u64)
                {
                    state.usage.output_tokens = output;
                }
            }
            "message_stop" => {
                state.done = true;
                return Ok(Flow::Stop);
            }
            "error" => {
                let msg = value
                    .pointer("/error/message")
                    .and_then(Value::as_str)
                    .or_else(|| value.get("message").and_then(Value::as_str))
                    .unwrap_or("stream error");
                return Err(AttemptError::retryable(format!(
                    "provider error: {}",
                    provider_snippet(msg, api_key)
                )));
            }
            _ => {}
        }
        Ok(Flow::Continue)
    })
    .await?;
    if !state.done {
        return Err(AttemptError::retryable("stream ended before finish"));
    }
    let mut text = String::new();
    let mut blocks = Vec::new();
    let mut tool_calls = Vec::new();
    for (index, block) in state.blocks {
        match block {
            AnthropicBlock::Text { text: block_text } => {
                if !block_text.is_empty() {
                    text.push_str(&block_text);
                    blocks.push(json!({"type": "text", "text": block_text}));
                }
            }
            AnthropicBlock::ToolUse { id, name, partial } => {
                let input = if partial.trim().is_empty() {
                    json!({})
                } else {
                    serde_json::from_str::<Value>(&partial).unwrap_or_else(|_| json!({}))
                };
                let call_id = if id.is_empty() {
                    format!("call_{step}_{index}")
                } else {
                    id
                };
                blocks.push(json!({
                    "type": "tool_use",
                    "id": call_id,
                    "name": name,
                    "input": input,
                }));
                tool_calls.push(ToolCall {
                    id: call_id,
                    name,
                    arguments: partial,
                });
            }
            AnthropicBlock::Thinking {
                thinking,
                signature,
            } => {
                blocks.push(json!({
                    "type": "thinking",
                    "thinking": thinking,
                    "signature": signature,
                }));
            }
            AnthropicBlock::Other(block) => blocks.push(block),
        }
    }
    Ok(Turn {
        text,
        tool_calls,
        raw: json!({"role": "assistant", "content": blocks}),
        usage: state.usage,
        truncated: state.truncated,
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::{HashMap, VecDeque};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use cluster_protocol::{ApiFormat, LlmEndpoint, StepUsage, Usage};
    use serde_json::{Value, json};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::{
        Client, Message, ToolChoice, ToolDef, ToolResult, Turn, parse_retry_after, retry_wait,
    };

    const KEY: &str = "sk-secret-key-123";

    #[derive(Clone)]
    pub(crate) struct RecordedRequest {
        pub(crate) method: String,
        pub(crate) path: String,
        pub(crate) headers: HashMap<String, String>,
        pub(crate) body: Value,
    }

    pub(crate) struct Reply {
        status: u16,
        headers: Vec<(&'static str, String)>,
        chunks: Vec<Vec<u8>>,
        delay_before: Duration,
        delay_between: Duration,
    }

    impl Reply {
        pub(crate) fn sse(body: impl Into<String>) -> Self {
            Self {
                status: 200,
                headers: vec![("Content-Type", "text/event-stream".into())],
                chunks: vec![body.into().into_bytes()],
                delay_before: Duration::ZERO,
                delay_between: Duration::ZERO,
            }
        }

        pub(crate) fn sse_chunks(chunks: Vec<Vec<u8>>) -> Self {
            Self {
                status: 200,
                headers: vec![("Content-Type", "text/event-stream".into())],
                chunks,
                delay_before: Duration::ZERO,
                delay_between: Duration::from_millis(1),
            }
        }

        pub(crate) fn status(status: u16, body: impl Into<String>) -> Self {
            Self {
                status,
                headers: vec![("Content-Type", "application/json".into())],
                chunks: vec![body.into().into_bytes()],
                delay_before: Duration::ZERO,
                delay_between: Duration::ZERO,
            }
        }

        pub(crate) fn header(mut self, name: &'static str, value: impl Into<String>) -> Self {
            self.headers.push((name, value.into()));
            self
        }

        pub(crate) fn delay_between(mut self, delay: Duration) -> Self {
            self.delay_between = delay;
            self
        }
    }

    pub(crate) async fn spawn_server(
        replies: Vec<Reply>,
    ) -> (
        String,
        Arc<Mutex<Vec<RecordedRequest>>>,
        tokio::task::JoinHandle<()>,
    ) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let replies = Arc::new(Mutex::new(VecDeque::from(replies)));
        let recorded = Arc::new(Mutex::new(Vec::new()));
        let rec = recorded.clone();
        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let Some(reply) = replies.lock().unwrap().pop_front() else {
                    continue;
                };
                let rec = rec.clone();
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 4096];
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
                    let body_end = buf.len().min(header_end + content_len);
                    let body =
                        serde_json::from_slice(&buf[header_end..body_end]).unwrap_or(Value::Null);
                    let first = head.lines().next().unwrap_or("");
                    let mut parts = first.split_whitespace();
                    let method = parts.next().unwrap_or("").to_string();
                    let path = parts.next().unwrap_or("/").to_string();
                    let mut headers = HashMap::new();
                    for line in head.lines().skip(1) {
                        if let Some((k, v)) = line.split_once(':') {
                            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
                        }
                    }
                    rec.lock().unwrap().push(RecordedRequest {
                        method,
                        path,
                        headers,
                        body,
                    });
                    if !reply.delay_before.is_zero() {
                        tokio::time::sleep(reply.delay_before).await;
                    }
                    let reason = match reply.status {
                        200 => "OK",
                        401 => "Unauthorized",
                        429 => "Too Many Requests",
                        500 => "Internal Server Error",
                        _ => "Status",
                    };
                    let mut resp = format!("HTTP/1.1 {} {}\r\n", reply.status, reason);
                    for (name, value) in &reply.headers {
                        resp.push_str(&format!("{name}: {value}\r\n"));
                    }
                    if !reply
                        .headers
                        .iter()
                        .any(|(k, _)| k.eq_ignore_ascii_case("connection"))
                    {
                        resp.push_str("Connection: close\r\n");
                    }
                    resp.push_str("\r\n");
                    if sock.write_all(resp.as_bytes()).await.is_err() {
                        return;
                    }
                    for (index, chunk) in reply.chunks.iter().enumerate() {
                        if index > 0 && !reply.delay_between.is_zero() {
                            tokio::time::sleep(reply.delay_between).await;
                        }
                        if sock.write_all(chunk).await.is_err() {
                            return;
                        }
                        let _ = sock.flush().await;
                    }
                    let _ = sock.shutdown().await;
                });
            }
        });
        (format!("http://{addr}"), recorded, handle)
    }

    pub(crate) fn test_endpoint(api_format: ApiFormat, base: String) -> LlmEndpoint {
        LlmEndpoint {
            key_name: "test".into(),
            api_format,
            base_url: base,
            api_key: KEY.into(),
            model: "m1".into(),
            context_limit: None,
            output_limit: None,
            effort: None,
            price_input: 2.0,
            price_output: 8.0,
        }
    }

    pub(crate) fn fast_client(endpoint: LlmEndpoint) -> Client {
        let mut client = Client::new(endpoint).unwrap();
        client.retry_delays = [Duration::from_millis(5); 3];
        client.idle_timeout = Duration::from_secs(2);
        client
    }

    fn tool_params() -> Value {
        json!({
            "type": "object",
            "properties": {"path": {"type": "string"}},
            "required": ["path"],
        })
    }

    fn test_tools() -> Vec<ToolDef> {
        vec![ToolDef {
            name: "read",
            description: "Read a file",
            parameters: tool_params(),
        }]
    }

    pub(crate) fn sse(events: &[Value]) -> String {
        let mut out = String::new();
        for event in events {
            out.push_str("data: ");
            out.push_str(&event.to_string());
            out.push_str("\n\n");
        }
        out
    }

    fn chat_minimal_sse() -> String {
        let mut body = sse(&[json!({
            "choices": [{"delta": {"content": "ok"}, "finish_reason": "stop"}]
        })]);
        body.push_str("data: [DONE]\n\n");
        body
    }

    fn responses_minimal_sse() -> String {
        sse(&[
            json!({
                "type": "response.output_item.done",
                "item": {
                    "type": "message",
                    "content": [{"type": "output_text", "text": "ok"}]
                }
            }),
            json!({
                "type": "response.completed",
                "response": {"usage": {"input_tokens": 1, "output_tokens": 1}}
            }),
        ])
    }

    fn anthropic_minimal_sse() -> String {
        sse(&[
            json!({
                "type": "message_start",
                "message": {"usage": {"input_tokens": 1}}
            }),
            json!({
                "type": "content_block_start",
                "index": 0,
                "content_block": {"type": "text", "text": ""}
            }),
            json!({
                "type": "content_block_delta",
                "index": 0,
                "delta": {"type": "text_delta", "text": "ok"}
            }),
            json!({"type": "content_block_stop", "index": 0}),
            json!({
                "type": "message_delta",
                "delta": {"stop_reason": "end_turn"},
                "usage": {"output_tokens": 1}
            }),
            json!({"type": "message_stop"}),
        ])
    }

    fn find_byte(haystack: &[u8], needle: &str) -> usize {
        haystack
            .windows(needle.len())
            .position(|w| w == needle.as_bytes())
            .unwrap_or_else(|| panic!("{needle:?} not found"))
    }

    fn split_chunks(body: String, cuts: &[usize]) -> Vec<Vec<u8>> {
        let bytes = body.into_bytes();
        let mut cuts: Vec<usize> = cuts.to_vec();
        cuts.push(0);
        cuts.push(bytes.len());
        cuts.sort_unstable();
        cuts.dedup();
        cuts.windows(2)
            .filter(|w| w[0] < w[1])
            .map(|w| bytes[w[0]..w[1]].to_vec())
            .collect()
    }

    fn rich_chat_sse() -> String {
        let events = [
            json!({"choices": [{"delta": {"content": "При"}}]}),
            json!({"choices": [{"delta": {"content": "вет", "reasoning_content": "ду"}}]}),
            json!({"choices": [{"delta": {"reasoning_content": "маю"}}]}),
            json!({"choices": [{"delta": {"tool_calls": [{
                "index": 0,
                "id": "call_a",
                "function": {"name": "read", "arguments": "{\"path\":"}
            }]}}]}),
            json!({"choices": [{"delta": {"tool_calls": [{
                "index": 0,
                "function": {"arguments": "\"a.txt\"}"}
            }]}}]}),
            json!({"choices": [{"delta": {"tool_calls": [{
                "index": 1,
                "id": "call_b",
                "function": {"name": "list", "arguments": "{\"dir\":"}
            }]}}]}),
            json!({"choices": [{"delta": {"tool_calls": [{
                "index": 1,
                "function": {"arguments": "\"б\"}"}
            }]}}]}),
            json!({"choices": [{"delta": {}, "finish_reason": "tool_calls"}]}),
            json!({
                "choices": [],
                "usage": {
                    "prompt_tokens": 100,
                    "completion_tokens": 30,
                    "prompt_tokens_details": {"cached_tokens": 40},
                    "completion_tokens_details": {"reasoning_tokens": 10}
                }
            }),
        ];
        let mut body = sse(&events);
        body.push_str("data: [DONE]\n\n");
        body
    }

    fn rich_responses_sse() -> String {
        sse(&[
            json!({
                "type": "response.output_item.done",
                "item": {
                    "type": "reasoning",
                    "id": "rs_1",
                    "summary": [],
                    "encrypted_content": "enc"
                }
            }),
            json!({
                "type": "response.output_item.done",
                "item": {
                    "type": "message",
                    "role": "assistant",
                    "content": [{"type": "output_text", "text": "Привет"}]
                }
            }),
            json!({
                "type": "response.output_item.done",
                "item": {
                    "type": "function_call",
                    "id": "fc_a",
                    "call_id": "call_a",
                    "name": "read",
                    "arguments": "{\"path\":\"a.txt\"}"
                }
            }),
            json!({
                "type": "response.output_item.done",
                "item": {
                    "type": "function_call",
                    "id": "fc_b",
                    "call_id": "call_b",
                    "name": "list",
                    "arguments": "{\"dir\":\"б\"}"
                }
            }),
            json!({
                "type": "response.completed",
                "response": {
                    "output": [],
                    "usage": {
                        "input_tokens": 100,
                        "output_tokens": 30,
                        "input_tokens_details": {"cached_tokens": 40},
                        "output_tokens_details": {"reasoning_tokens": 10}
                    }
                }
            }),
        ])
    }

    fn rich_anthropic_sse() -> String {
        sse(&[
            json!({
                "type": "message_start",
                "message": {
                    "usage": {
                        "input_tokens": 60,
                        "cache_read_input_tokens": 40,
                        "cache_creation_input_tokens": 5
                    }
                }
            }),
            json!({"type": "ping"}),
            json!({
                "type": "content_block_start",
                "index": 0,
                "content_block": {"type": "thinking", "thinking": ""}
            }),
            json!({
                "type": "content_block_delta",
                "index": 0,
                "delta": {"type": "thinking_delta", "thinking": "ду"}
            }),
            json!({
                "type": "content_block_delta",
                "index": 0,
                "delta": {"type": "thinking_delta", "thinking": "маю"}
            }),
            json!({
                "type": "content_block_delta",
                "index": 0,
                "delta": {"type": "signature_delta", "signature": "sig"}
            }),
            json!({"type": "content_block_stop", "index": 0}),
            json!({
                "type": "content_block_start",
                "index": 1,
                "content_block": {"type": "text", "text": ""}
            }),
            json!({"type": "content_block_stop", "index": 1}),
            json!({
                "type": "content_block_start",
                "index": 2,
                "content_block": {"type": "text", "text": ""}
            }),
            json!({
                "type": "content_block_delta",
                "index": 2,
                "delta": {"type": "text_delta", "text": "Привет"}
            }),
            json!({"type": "content_block_stop", "index": 2}),
            json!({
                "type": "content_block_start",
                "index": 3,
                "content_block": {"type": "tool_use", "id": "toolu_a", "name": "read", "input": {}}
            }),
            json!({
                "type": "content_block_delta",
                "index": 3,
                "delta": {"type": "input_json_delta", "partial_json": "{\"path\":"}
            }),
            json!({
                "type": "content_block_delta",
                "index": 3,
                "delta": {"type": "input_json_delta", "partial_json": "\"a.txt\"}"}
            }),
            json!({"type": "content_block_stop", "index": 3}),
            json!({
                "type": "content_block_start",
                "index": 4,
                "content_block": {"type": "tool_use", "id": "toolu_b", "name": "list", "input": {}}
            }),
            json!({
                "type": "content_block_delta",
                "index": 4,
                "delta": {"type": "input_json_delta", "partial_json": "{\"dir\":\"б\"}"}
            }),
            json!({"type": "content_block_stop", "index": 4}),
            json!({
                "type": "message_delta",
                "delta": {"stop_reason": "tool_use"},
                "usage": {"output_tokens": 30}
            }),
            json!({"type": "message_stop"}),
        ])
    }

    #[tokio::test]
    async fn openai_chat_request_and_stream() {
        let body = rich_chat_sse();
        let bytes = body.as_bytes();
        let cyr = find_byte(bytes, "При") + 1;
        let line = find_byte(bytes, "arguments") + 4;
        let chunks = split_chunks(body, &[cyr, line]);
        let (base, recorded, _server) = spawn_server(vec![
            Reply::sse_chunks(chunks),
            Reply::sse(chat_minimal_sse()),
        ])
        .await;
        let mut endpoint = test_endpoint(ApiFormat::OpenaiChat, base);
        endpoint.effort = Some("high".into());
        endpoint.output_limit = Some(4096);
        let client = fast_client(endpoint);
        let assistant_raw = json!({
            "role": "assistant",
            "content": "prev",
            "tool_calls": [{
                "id": "call_1",
                "type": "function",
                "function": {"name": "read", "arguments": "{\"path\":\"a\"}"}
            }],
            "reasoning_content": "old thoughts"
        });
        let messages = vec![
            Message::User("hello".into()),
            Message::Assistant {
                raw: assistant_raw.clone(),
            },
            Message::ToolResults(vec![
                ToolResult {
                    id: "call_1".into(),
                    content: "ok".into(),
                    is_error: false,
                },
                ToolResult {
                    id: "call_2".into(),
                    content: "bad".into(),
                    is_error: true,
                },
            ]),
        ];
        let turn = client
            .turn("sys", &messages, &test_tools(), ToolChoice::Auto)
            .await
            .unwrap();
        assert_eq!(turn.text, "Привет");
        assert_eq!(
            turn.tool_calls,
            vec![
                super::ToolCall {
                    id: "call_a".into(),
                    name: "read".into(),
                    arguments: "{\"path\":\"a.txt\"}".into(),
                },
                super::ToolCall {
                    id: "call_b".into(),
                    name: "list".into(),
                    arguments: "{\"dir\":\"б\"}".into(),
                },
            ]
        );
        assert_eq!(
            turn.usage,
            StepUsage {
                input_tokens: 60,
                cache_read_tokens: 40,
                cache_write_tokens: 0,
                output_tokens: 20,
                reasoning_tokens: 10,
            }
        );
        assert!(!turn.truncated);
        assert_eq!(
            turn.raw,
            json!({
                "role": "assistant",
                "content": "Привет",
                "tool_calls": [
                    {
                        "id": "call_a",
                        "type": "function",
                        "function": {"name": "read", "arguments": "{\"path\":\"a.txt\"}"}
                    },
                    {
                        "id": "call_b",
                        "type": "function",
                        "function": {"name": "list", "arguments": "{\"dir\":\"б\"}"}
                    }
                ],
                "reasoning_content": "думаю"
            })
        );
        {
            let reqs = recorded.lock().unwrap();
            assert_eq!(reqs.len(), 1);
            assert_eq!(reqs[0].method, "POST");
            assert_eq!(reqs[0].path, "/chat/completions");
            assert_eq!(
                reqs[0].headers.get("authorization").map(String::as_str),
                Some("Bearer sk-secret-key-123")
            );
            assert_eq!(
                reqs[0].body,
                json!({
                    "model": "m1",
                    "messages": [
                        {"role": "system", "content": "sys"},
                        {"role": "user", "content": "hello"},
                        assistant_raw,
                        {"role": "tool", "tool_call_id": "call_1", "content": "ok"},
                        {"role": "tool", "tool_call_id": "call_2", "content": "bad"}
                    ],
                    "tools": [{
                        "type": "function",
                        "function": {
                            "name": "read",
                            "description": "Read a file",
                            "parameters": tool_params()
                        }
                    }],
                    "tool_choice": "auto",
                    "stream": true,
                    "stream_options": {"include_usage": true},
                    "reasoning_effort": "high",
                    "max_tokens": 4096
                })
            );
        }
        let roundtrip = vec![Message::Assistant {
            raw: turn.raw.clone(),
        }];
        client
            .turn("sys", &roundtrip, &test_tools(), ToolChoice::Auto)
            .await
            .unwrap();
        let reqs = recorded.lock().unwrap();
        assert_eq!(reqs.len(), 2);
        assert_eq!(reqs[1].body["messages"][1], turn.raw);
        assert_eq!(reqs[1].body["messages"][1]["reasoning_content"], "думаю");
    }

    #[tokio::test]
    async fn openai_responses_request_and_stream() {
        let body = rich_responses_sse();
        let bytes = body.as_bytes();
        let cyr = find_byte(bytes, "При") + 1;
        let line = find_byte(bytes, "arguments") + 4;
        let chunks = split_chunks(body, &[cyr, line]);
        let (base, recorded, _server) = spawn_server(vec![
            Reply::sse_chunks(chunks),
            Reply::sse(responses_minimal_sse()),
        ])
        .await;
        let mut endpoint = test_endpoint(ApiFormat::OpenaiResponses, base);
        endpoint.effort = Some("high".into());
        endpoint.output_limit = Some(4096);
        let client = fast_client(endpoint);
        let assistant_raw = json!([
            {
                "type": "reasoning",
                "id": "rs_old",
                "summary": [],
                "encrypted_content": "enc_old"
            },
            {
                "type": "message",
                "role": "assistant",
                "content": [{"type": "output_text", "text": "prev"}]
            }
        ]);
        let messages = vec![
            Message::User("hello".into()),
            Message::Assistant {
                raw: assistant_raw.clone(),
            },
            Message::ToolResults(vec![
                ToolResult {
                    id: "call_1".into(),
                    content: "ok".into(),
                    is_error: false,
                },
                ToolResult {
                    id: "call_2".into(),
                    content: "bad".into(),
                    is_error: true,
                },
            ]),
        ];
        let turn = client
            .turn("sys", &messages, &test_tools(), ToolChoice::Auto)
            .await
            .unwrap();
        assert_eq!(turn.text, "Привет");
        assert_eq!(
            turn.tool_calls,
            vec![
                super::ToolCall {
                    id: "call_a".into(),
                    name: "read".into(),
                    arguments: "{\"path\":\"a.txt\"}".into(),
                },
                super::ToolCall {
                    id: "call_b".into(),
                    name: "list".into(),
                    arguments: "{\"dir\":\"б\"}".into(),
                },
            ]
        );
        assert_eq!(
            turn.usage,
            StepUsage {
                input_tokens: 60,
                cache_read_tokens: 40,
                cache_write_tokens: 0,
                output_tokens: 20,
                reasoning_tokens: 10,
            }
        );
        assert!(!turn.truncated);
        assert_eq!(
            turn.raw,
            json!([
                {
                    "type": "reasoning",
                    "id": "rs_1",
                    "summary": [],
                    "encrypted_content": "enc"
                },
                {
                    "type": "message",
                    "role": "assistant",
                    "content": [{"type": "output_text", "text": "Привет"}]
                },
                {
                    "type": "function_call",
                    "id": "fc_a",
                    "call_id": "call_a",
                    "name": "read",
                    "arguments": "{\"path\":\"a.txt\"}"
                },
                {
                    "type": "function_call",
                    "id": "fc_b",
                    "call_id": "call_b",
                    "name": "list",
                    "arguments": "{\"dir\":\"б\"}"
                }
            ])
        );
        {
            let reqs = recorded.lock().unwrap();
            assert_eq!(reqs.len(), 1);
            assert_eq!(reqs[0].path, "/responses");
            assert_eq!(
                reqs[0].headers.get("authorization").map(String::as_str),
                Some("Bearer sk-secret-key-123")
            );
            let mut expected_input = vec![json!({"role": "user", "content": "hello"})];
            expected_input.extend(assistant_raw.as_array().unwrap().iter().cloned());
            expected_input.push(json!({
                "type": "function_call_output",
                "call_id": "call_1",
                "output": "ok"
            }));
            expected_input.push(json!({
                "type": "function_call_output",
                "call_id": "call_2",
                "output": "bad"
            }));
            assert_eq!(
                reqs[0].body,
                json!({
                    "model": "m1",
                    "instructions": "sys",
                    "input": expected_input,
                    "tools": [{
                        "type": "function",
                        "name": "read",
                        "description": "Read a file",
                        "parameters": tool_params(),
                        "strict": false
                    }],
                    "tool_choice": "auto",
                    "store": false,
                    "include": ["reasoning.encrypted_content"],
                    "stream": true,
                    "reasoning": {"effort": "high"},
                    "max_output_tokens": 4096
                })
            );
        }
        let roundtrip = vec![Message::Assistant {
            raw: turn.raw.clone(),
        }];
        client
            .turn("sys", &roundtrip, &test_tools(), ToolChoice::Auto)
            .await
            .unwrap();
        let reqs = recorded.lock().unwrap();
        assert_eq!(reqs.len(), 2);
        assert_eq!(reqs[1].body["input"], turn.raw);
        assert_eq!(reqs[1].body["input"][0]["type"], "reasoning");
    }

    #[tokio::test]
    async fn anthropic_request_and_stream() {
        let body = rich_anthropic_sse();
        let bytes = body.as_bytes();
        let cyr = find_byte(bytes, "При") + 1;
        let line = find_byte(bytes, "partial_json") + 5;
        let chunks = split_chunks(body, &[cyr, line]);
        let (base, recorded, _server) = spawn_server(vec![
            Reply::sse_chunks(chunks),
            Reply::sse(anthropic_minimal_sse()),
        ])
        .await;
        let mut endpoint = test_endpoint(ApiFormat::Anthropic, base);
        endpoint.effort = Some("high".into());
        endpoint.output_limit = Some(4096);
        let client = fast_client(endpoint);
        let assistant_raw = json!({
            "role": "assistant",
            "content": [
                {"type": "thinking", "thinking": "old", "signature": "sig_old"},
                {"type": "text", "text": "prev"},
                {"type": "tool_use", "id": "call_1", "name": "read", "input": {"path": "a"}}
            ]
        });
        let messages = vec![
            Message::User("hello".into()),
            Message::Assistant {
                raw: assistant_raw.clone(),
            },
            Message::ToolResults(vec![
                ToolResult {
                    id: "call_1".into(),
                    content: "ok".into(),
                    is_error: false,
                },
                ToolResult {
                    id: "call_2".into(),
                    content: "bad".into(),
                    is_error: true,
                },
            ]),
        ];
        let turn = client
            .turn("sys", &messages, &test_tools(), ToolChoice::Auto)
            .await
            .unwrap();
        assert_eq!(turn.text, "Привет");
        assert_eq!(
            turn.tool_calls,
            vec![
                super::ToolCall {
                    id: "toolu_a".into(),
                    name: "read".into(),
                    arguments: "{\"path\":\"a.txt\"}".into(),
                },
                super::ToolCall {
                    id: "toolu_b".into(),
                    name: "list".into(),
                    arguments: "{\"dir\":\"б\"}".into(),
                },
            ]
        );
        assert_eq!(
            turn.usage,
            StepUsage {
                input_tokens: 60,
                cache_read_tokens: 40,
                cache_write_tokens: 5,
                output_tokens: 30,
                reasoning_tokens: 0,
            }
        );
        assert!(!turn.truncated);
        assert_eq!(
            turn.raw,
            json!({
                "role": "assistant",
                "content": [
                    {"type": "thinking", "thinking": "думаю", "signature": "sig"},
                    {"type": "text", "text": "Привет"},
                    {"type": "tool_use", "id": "toolu_a", "name": "read", "input": {"path": "a.txt"}},
                    {"type": "tool_use", "id": "toolu_b", "name": "list", "input": {"dir": "б"}}
                ]
            })
        );
        {
            let reqs = recorded.lock().unwrap();
            assert_eq!(reqs.len(), 1);
            assert_eq!(reqs[0].path, "/v1/messages");
            assert_eq!(
                reqs[0].headers.get("x-api-key").map(String::as_str),
                Some(KEY)
            );
            assert_eq!(
                reqs[0].headers.get("authorization").map(String::as_str),
                Some("Bearer sk-secret-key-123")
            );
            assert_eq!(
                reqs[0].headers.get("anthropic-version").map(String::as_str),
                Some("2023-06-01")
            );
            assert_eq!(
                reqs[0].body,
                json!({
                    "model": "m1",
                    "max_tokens": 4096,
                    "system": [{
                        "type": "text",
                        "text": "sys",
                        "cache_control": {"type": "ephemeral"}
                    }],
                    "messages": [
                        {
                            "role": "user",
                            "content": [{"type": "text", "text": "hello"}]
                        },
                        assistant_raw,
                        {
                            "role": "user",
                            "content": [
                                {
                                    "type": "tool_result",
                                    "tool_use_id": "call_1",
                                    "content": "ok",
                                    "is_error": false
                                },
                                {
                                    "type": "tool_result",
                                    "tool_use_id": "call_2",
                                    "content": "bad",
                                    "is_error": true,
                                    "cache_control": {"type": "ephemeral"}
                                }
                            ]
                        }
                    ],
                    "tools": [{
                        "name": "read",
                        "description": "Read a file",
                        "input_schema": tool_params()
                    }],
                    "tool_choice": {"type": "auto"},
                    "stream": true
                })
            );
        }
        let roundtrip = vec![Message::Assistant {
            raw: turn.raw.clone(),
        }];
        client
            .turn("sys", &roundtrip, &test_tools(), ToolChoice::Auto)
            .await
            .unwrap();
        let reqs = recorded.lock().unwrap();
        assert_eq!(reqs.len(), 2);
        assert_eq!(reqs[1].body["messages"][0], turn.raw);
    }

    #[tokio::test]
    async fn force_tool_choice_all_formats() {
        for (format, sse_body) in [
            (ApiFormat::OpenaiChat, chat_minimal_sse()),
            (ApiFormat::OpenaiResponses, responses_minimal_sse()),
            (ApiFormat::Anthropic, anthropic_minimal_sse()),
        ] {
            let (base, recorded, _server) = spawn_server(vec![Reply::sse(sse_body)]).await;
            let base = if format == ApiFormat::Anthropic {
                format!("{base}/v1")
            } else {
                base
            };
            let client = fast_client(test_endpoint(format, base));
            client
                .turn(
                    "sys",
                    &[Message::User("hi".into())],
                    &test_tools(),
                    ToolChoice::Force("read"),
                )
                .await
                .unwrap();
            let reqs = recorded.lock().unwrap();
            let body = &reqs[0].body;
            match format {
                ApiFormat::OpenaiChat => {
                    assert_eq!(
                        body["tool_choice"],
                        json!({"type": "function", "function": {"name": "read"}})
                    );
                    assert!(body.get("reasoning_effort").is_none());
                    assert!(body.get("max_tokens").is_none());
                }
                ApiFormat::OpenaiResponses => {
                    assert_eq!(
                        body["tool_choice"],
                        json!({"type": "function", "name": "read"})
                    );
                    assert!(body.get("reasoning").is_none());
                    assert!(body.get("max_output_tokens").is_none());
                }
                ApiFormat::Anthropic => {
                    assert_eq!(reqs[0].path, "/v1/messages");
                    assert_eq!(body["tool_choice"], json!({"type": "tool", "name": "read"}));
                    assert_eq!(body["max_tokens"], 16000);
                    assert!(body.get("effort").is_none());
                    assert_eq!(
                        body["messages"][0]["content"][0]["cache_control"],
                        json!({"type": "ephemeral"})
                    );
                }
            }
        }
    }

    #[tokio::test]
    async fn chat_usage_accepts_prompt_cache_hit_tokens() {
        let mut body = sse(&[
            json!({"choices": [{"delta": {"content": "x"}, "finish_reason": "stop"}]}),
            json!({
                "choices": [],
                "usage": {
                    "prompt_tokens": 100,
                    "completion_tokens": 30,
                    "prompt_cache_hit_tokens": 40,
                    "completion_tokens_details": {"reasoning_tokens": 10}
                }
            }),
        ]);
        body.push_str("data: [DONE]\n\n");
        let (base, _recorded, _server) = spawn_server(vec![Reply::sse(body)]).await;
        let client = fast_client(test_endpoint(ApiFormat::OpenaiChat, base));
        let turn = client
            .turn("sys", &[Message::User("hi".into())], &[], ToolChoice::Auto)
            .await
            .unwrap();
        assert_eq!(
            turn.usage,
            StepUsage {
                input_tokens: 60,
                cache_read_tokens: 40,
                cache_write_tokens: 0,
                output_tokens: 20,
                reasoning_tokens: 10,
            }
        );
    }

    #[test]
    fn add_usage_accumulates_tokens_cost_and_steps() {
        let client = Client::new(test_endpoint(ApiFormat::OpenaiChat, "http://x".into())).unwrap();
        let mut total = Usage::default();
        let first = StepUsage {
            input_tokens: 60,
            cache_read_tokens: 40,
            cache_write_tokens: 5,
            output_tokens: 20,
            reasoning_tokens: 10,
        };
        client.add_usage(&mut total, &first);
        assert_eq!(total.steps, 1);
        assert_eq!(total.input_tokens, 60);
        assert_eq!(total.cache_read_tokens, 40);
        assert_eq!(total.cache_write_tokens, 5);
        assert_eq!(total.output_tokens, 20);
        assert_eq!(total.reasoning_tokens, 10);
        assert!((total.cost_usd - 0.00045).abs() < 1e-12);
        let second = StepUsage {
            input_tokens: 10,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            output_tokens: 5,
            reasoning_tokens: 0,
        };
        client.add_usage(&mut total, &second);
        assert_eq!(total.steps, 2);
        assert_eq!(total.input_tokens, 70);
        assert_eq!(total.output_tokens, 25);
        assert!((total.cost_usd - 0.00051).abs() < 1e-12);
    }

    #[test]
    fn retry_after_parsing_and_wait() {
        let header = reqwest::header::HeaderValue::from_static("120");
        assert_eq!(
            parse_retry_after(Some(&header)),
            Some(Duration::from_secs(60))
        );
        let zero = reqwest::header::HeaderValue::from_static("0");
        assert_eq!(parse_retry_after(Some(&zero)), Some(Duration::from_secs(0)));
        let bad = reqwest::header::HeaderValue::from_static("soon");
        assert_eq!(parse_retry_after(Some(&bad)), None);
        let err = super::AttemptError {
            message: String::new(),
            retryable: true,
            retry_after: Some(Duration::from_secs(0)),
        };
        assert_eq!(
            retry_wait(&err, Duration::from_secs(5)),
            Duration::from_secs(0)
        );
    }

    #[tokio::test]
    async fn retries_429_then_succeeds() {
        let (base, recorded, _server) = spawn_server(vec![
            Reply::status(429, r#"{"error":{"message":"slow down"}}"#).header("Retry-After", "0"),
            Reply::sse(chat_minimal_sse()),
        ])
        .await;
        let client = fast_client(test_endpoint(ApiFormat::OpenaiChat, base));
        let turn = client
            .turn(
                "sys",
                &[Message::User("hi".into())],
                &test_tools(),
                ToolChoice::Auto,
            )
            .await
            .unwrap();
        assert_eq!(turn.text, "ok");
        assert_eq!(recorded.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn error_inside_the_stream_is_retried() {
        for (format, error, ok) in [
            (
                ApiFormat::OpenaiChat,
                r#"{"error":{"message":"overloaded"}}"#,
                chat_minimal_sse(),
            ),
            (
                ApiFormat::OpenaiResponses,
                r#"{"type":"response.failed","response":{"error":{"message":"overloaded"}}}"#,
                responses_minimal_sse(),
            ),
            (
                ApiFormat::Anthropic,
                r#"{"type":"error","error":{"type":"overloaded_error","message":"overloaded"}}"#,
                anthropic_minimal_sse(),
            ),
        ] {
            let (base, recorded, _server) = spawn_server(vec![
                Reply::sse(format!("data: {error}\n\n")),
                Reply::sse(ok),
            ])
            .await;
            let client = fast_client(test_endpoint(format, base));
            let turn = client
                .turn(
                    "sys",
                    &[Message::User("hi".into())],
                    &test_tools(),
                    ToolChoice::Auto,
                )
                .await
                .unwrap();
            assert_eq!(turn.text, "ok");
            assert_eq!(recorded.lock().unwrap().len(), 2);
        }
    }

    #[tokio::test]
    async fn unauthorized_fails_at_once_without_key() {
        let (base, recorded, _server) = spawn_server(vec![Reply::status(
            401,
            format!(r#"{{"error":{{"message":"invalid key {KEY}"}}}}"#),
        )])
        .await;
        let client = fast_client(test_endpoint(ApiFormat::OpenaiChat, base.clone()));
        let err = client
            .turn(
                "sys",
                &[Message::User("hi".into())],
                &test_tools(),
                ToolChoice::Auto,
            )
            .await
            .err()
            .unwrap()
            .to_string();
        assert!(err.contains("401"), "{err}");
        assert!(err.contains("invalid key"), "{err}");
        assert!(err.contains("[redacted]"), "{err}");
        assert!(!err.contains(KEY), "{err}");
        assert!(!err.contains(&base), "{err}");
        assert_eq!(recorded.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn cut_stream_is_retried() {
        let cut = "data: {\"choices\":[{\"delta\":{\"content\":\"a\"".to_string();
        let (base, recorded, _server) =
            spawn_server(vec![Reply::sse(cut), Reply::sse(chat_minimal_sse())]).await;
        let client = fast_client(test_endpoint(ApiFormat::OpenaiChat, base));
        let turn = client
            .turn(
                "sys",
                &[Message::User("hi".into())],
                &test_tools(),
                ToolChoice::Auto,
            )
            .await
            .unwrap();
        assert_eq!(turn.text, "ok");
        assert_eq!(recorded.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn idle_timeout_is_retried() {
        let full = chat_minimal_sse();
        let cut = full.find("\n\n").unwrap() + 2;
        let chunks = vec![
            full.as_bytes()[..cut].to_vec(),
            full.as_bytes()[cut..].to_vec(),
        ];
        let (base, recorded, _server) = spawn_server(vec![
            Reply::sse_chunks(chunks).delay_between(Duration::from_millis(300)),
            Reply::sse(chat_minimal_sse()),
        ])
        .await;
        let mut client = fast_client(test_endpoint(ApiFormat::OpenaiChat, base));
        client.idle_timeout = Duration::from_millis(50);
        let turn = client
            .turn(
                "sys",
                &[Message::User("hi".into())],
                &test_tools(),
                ToolChoice::Auto,
            )
            .await
            .unwrap();
        assert_eq!(turn.text, "ok");
        assert_eq!(recorded.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn truncated_each_format() {
        let mut chat = sse(&[json!({
            "choices": [{"delta": {"content": "cut"}, "finish_reason": "length"}]
        })]);
        chat.push_str("data: [DONE]\n\n");
        let responses = sse(&[
            json!({
                "type": "response.output_item.done",
                "item": {
                    "type": "message",
                    "content": [{"type": "output_text", "text": "cut"}]
                }
            }),
            json!({
                "type": "response.incomplete",
                "response": {"usage": {"input_tokens": 1, "output_tokens": 1}}
            }),
        ]);
        let anthropic = sse(&[
            json!({
                "type": "message_start",
                "message": {"usage": {"input_tokens": 1}}
            }),
            json!({
                "type": "content_block_start",
                "index": 0,
                "content_block": {"type": "text", "text": ""}
            }),
            json!({
                "type": "content_block_delta",
                "index": 0,
                "delta": {"type": "text_delta", "text": "cut"}
            }),
            json!({"type": "content_block_stop", "index": 0}),
            json!({
                "type": "message_delta",
                "delta": {"stop_reason": "max_tokens"},
                "usage": {"output_tokens": 1}
            }),
            json!({"type": "message_stop"}),
        ]);
        for (format, body) in [
            (ApiFormat::OpenaiChat, chat),
            (ApiFormat::OpenaiResponses, responses),
            (ApiFormat::Anthropic, anthropic),
        ] {
            let (base, _recorded, _server) = spawn_server(vec![Reply::sse(body)]).await;
            let client = fast_client(test_endpoint(format, base));
            let turn = client
                .turn("sys", &[Message::User("hi".into())], &[], ToolChoice::Auto)
                .await
                .unwrap();
            assert!(turn.truncated, "{format:?}");
            assert_eq!(turn.text, "cut");
        }
    }

    #[tokio::test]
    async fn missing_tool_call_ids_are_generated_and_unique() {
        let missing = |text: &str| {
            let mut body = sse(&[
                json!({"choices": [{"delta": {"content": text}}]}),
                json!({"choices": [{"delta": {"tool_calls": [{
                    "index": 0,
                    "function": {"name": "read", "arguments": "{}"}
                }]}}]}),
                json!({"choices": [{"delta": {"tool_calls": [{
                    "index": 1,
                    "function": {"name": "list", "arguments": "{}"}
                }]}}]}),
                json!({"choices": [{"delta": {}, "finish_reason": "tool_calls"}]}),
            ]);
            body.push_str("data: [DONE]\n\n");
            body
        };
        let (base, _recorded, _server) =
            spawn_server(vec![Reply::sse(missing("a")), Reply::sse(missing("b"))]).await;
        let client = fast_client(test_endpoint(ApiFormat::OpenaiChat, base));
        let mut ids = Vec::new();
        for _ in 0..2 {
            let turn: Turn = client
                .turn(
                    "sys",
                    &[Message::User("hi".into())],
                    &test_tools(),
                    ToolChoice::Auto,
                )
                .await
                .unwrap();
            for call in turn.tool_calls {
                assert!(call.id.starts_with("call_"), "{}", call.id);
                ids.push(call.id);
            }
        }
        assert_eq!(ids.len(), 4);
        let unique: std::collections::HashSet<_> = ids.iter().collect();
        assert_eq!(unique.len(), 4);
    }
}
