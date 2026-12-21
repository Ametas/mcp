//! Parsing the agent's stdout.
//!
//! With `opencode run --format json` every line is one event:
//! `{"type": "...", "timestamp": ..., "sessionID": "...", ...}`. We sum the
//! cost and tokens of `step_finish` events and turn the rest into a short,
//! readable log (the raw stream is mostly noise for a reviewer).

use cluster_protocol::{
    Activity, ApiFormat, LlmEndpoint, RereadFile, StepUsage, TokenStats, ToolCallStat, ToolTotal,
    Usage,
};
use serde_json::{Value, json};

/// Provider id the generated config registers; the model is `cluster/<model>`.
pub const PROVIDER: &str = "cluster";
/// Environment variable the key is passed in (never written to a file).
pub const KEY_ENV: &str = "CLUSTER_LLM_API_KEY";

/// OpenCode config for one run against the endpoint the master assigned.
/// The key itself is referenced as `{env:CLUSTER_LLM_API_KEY}`.
pub fn opencode_config(llm: &LlmEndpoint, web: bool) -> Value {
    let mut model = json!({
        "name": llm.model,
        // Resellers bill cached prompt tokens like any other input.
        "cost": {
            "input": llm.price_input,
            "output": llm.price_output,
            "cache_read": llm.price_input,
            "cache_write": llm.price_input
        }
    });
    if let (Some(c), Some(o)) = (llm.context_limit, llm.output_limit) {
        model["limit"] = json!({ "context": c, "output": o });
    }
    // The AI SDK providers take the effort as a model option: OpenCode forwards
    // it as `reasoning_effort` (openai-compatible) or `reasoning.effort`
    // (@ai-sdk/openai). The Anthropic provider has no such option, so nothing
    // is sent for it.
    if let Some(effort) = llm.effort.as_deref().filter(|e| !e.is_empty())
        && !matches!(llm.api_format, ApiFormat::Anthropic)
    {
        model["options"] = json!({ "reasoningEffort": effort });
    }
    let key = format!("{{env:{KEY_ENV}}}");
    let base = llm.base_url.trim_end_matches('/');
    let (npm, options) = match llm.api_format {
        ApiFormat::OpenaiChat => (
            "@ai-sdk/openai-compatible",
            json!({ "baseURL": base, "apiKey": key }),
        ),
        ApiFormat::OpenaiResponses => ("@ai-sdk/openai", json!({ "baseURL": base, "apiKey": key })),
        // Providers document the Anthropic base like Claude Code's
        // ANTHROPIC_BASE_URL (without /v1); the SDK posts to `<baseURL>/messages`.
        // The key goes in both headers resellers use for this format.
        ApiFormat::Anthropic => (
            "@ai-sdk/anthropic",
            json!({
                "baseURL": if base.ends_with("/v1") { base.to_string() } else { format!("{base}/v1") },
                "apiKey": key,
                "headers": { "Authorization": format!("Bearer {key}") }
            }),
        ),
    };
    json!({
        "$schema": "https://opencode.ai/config.json",
        "autoupdate": false,
        "share": "disabled",
        "permission": {
            "edit": "allow",
            "bash": "allow",
            "webfetch": if web { "allow" } else { "deny" },
            "websearch": if web { "allow" } else { "deny" }
        },
        "provider": {
            PROVIDER: {
                "npm": npm,
                "name": llm.key_name,
                "options": options,
                "models": { llm.model.clone(): model }
            }
        }
    })
}

/// Rendered lines kept in the live activity tail.
pub const TAIL_LINES: usize = 30;
/// Max characters of one rendered tail line.
pub const TAIL_LINE_CHARS: usize = 300;
/// Max characters of a reasoning/text block in a rendered line.
pub const BLOCK_CHARS: usize = 200;

/// Cuts `s` to at most `max` characters (not bytes).
pub fn cut_chars(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((i, _)) => s[..i].to_string(),
        None => s.to_string(),
    }
}

/// Live progress of one running task, updated from the agent's event stream.
#[derive(Debug, Clone, Default)]
pub struct ActivityTracker {
    activity: Activity,
}

impl ActivityTracker {
    /// Starts at `building image`.
    pub fn new() -> Self {
        Self {
            activity: Activity {
                phase: "building image".into(),
                ..Default::default()
            },
        }
    }

    pub fn set_phase(&mut self, phase: &str) {
        self.activity.phase = phase.to_string();
    }

    /// Updates the running sum after every event and captures each `step_finish`.
    pub fn record_event(&mut self, raw_line: &str, usage: &Usage) {
        self.set_usage(usage);
        let Ok(ev) = serde_json::from_str::<Value>(raw_line) else {
            return;
        };
        if ev.get("type").and_then(Value::as_str) != Some("step_finish") {
            return;
        }
        let Some(part) = ev.get("part") else {
            return;
        };
        let n = |path: &str| part.pointer(path).and_then(Value::as_u64).unwrap_or(0);
        self.activity.last_step = Some(StepUsage {
            input_tokens: n("/tokens/input"),
            cache_read_tokens: n("/tokens/cache/read"),
            cache_write_tokens: n("/tokens/cache/write"),
            output_tokens: n("/tokens/output"),
            reasoning_tokens: n("/tokens/reasoning"),
        });
    }

    fn set_usage(&mut self, usage: &Usage) {
        self.activity.usage = Some(usage.clone());
        self.activity.steps = usage.steps;
        self.activity.tokens = usage.input_tokens
            + usage.output_tokens
            + usage.reasoning_tokens
            + usage.cache_read_tokens
            + usage.cache_write_tokens;
    }

    /// Records one rendered agent line at `now` (unix seconds).
    pub fn record(&mut self, line: &str, usage: &Usage, now: i64) {
        self.set_usage(usage);
        let line = cut_chars(line, TAIL_LINE_CHARS);
        self.activity.last_line = Some(line.clone());
        self.activity.last_event_unix = Some(now);
        if self.activity.tail.len() >= TAIL_LINES {
            self.activity.tail.remove(0);
        }
        self.activity.tail.push(line);
    }

    pub fn snapshot(&self) -> Activity {
        self.activity.clone()
    }
}

/// Max length of a tool call label in [`TokenStats`].
pub const LABEL_CHARS: usize = 120;
/// Number of calls kept in `TokenStats::top_calls`.
pub const TOP_CALLS: usize = 10;

#[derive(Debug, Clone)]
struct RawCall {
    tool: String,
    label: String,
    chars: u64,
    est_tokens: u64,
    step: u32,
    /// File path for read calls (used for re-read detection).
    read_path: Option<String>,
    /// The read had an explicit `limit`.
    read_limited: bool,
}

/// Accumulates the per-step context size and per-tool-call output cost of a run
/// from the same OpenCode events as [`opencode_line`].
#[derive(Debug, Clone, Default)]
pub struct TokenStatsAccumulator {
    steps: u32,
    base_context: u64,
    max_context: u64,
    context_sum: u64,
    calls: Vec<RawCall>,
}

impl TokenStatsAccumulator {
    /// Feeds one raw stdout line of the agent. Returns `true` if the line was
    /// a recognised event (even if it carried nothing useful).
    pub fn feed(&mut self, line: &str) -> bool {
        let Ok(ev) = serde_json::from_str::<Value>(line) else {
            return false;
        };
        let part = ev.get("part");
        match ev.get("type").and_then(Value::as_str) {
            Some("step_finish") => {
                let Some(p) = part else { return false };
                let n = |path: &str| p.pointer(path).and_then(Value::as_u64).unwrap_or(0);
                let ctx = n("/tokens/input") + n("/tokens/cache/read") + n("/tokens/cache/write");
                if self.steps == 0 {
                    self.base_context = ctx;
                }
                self.max_context = self.max_context.max(ctx);
                self.context_sum += ctx;
                self.steps += 1;
                true
            }
            Some("tool_use") => {
                let Some(p) = part else { return false };
                let status = p.pointer("/state/status").and_then(Value::as_str);
                if !matches!(status, Some("completed" | "error")) {
                    return false;
                }
                let tool = p
                    .pointer("/tool")
                    .and_then(Value::as_str)
                    .unwrap_or("tool")
                    .to_string();
                let input = p.pointer("/state/input");
                let str_in = |key: &str| {
                    input
                        .and_then(|i| i.get(key))
                        .and_then(Value::as_str)
                        .map(str::to_string)
                };
                let state_title = p
                    .pointer("/state/title")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let label = match tool.as_str() {
                    "bash" => str_in("command").or(state_title).unwrap_or_default(),
                    "read" | "edit" | "write" => {
                        let mut l = str_in("filePath").unwrap_or_default();
                        for key in ["offset", "limit"] {
                            if let Some(v) = input.and_then(|i| i.get(key)).and_then(Value::as_u64)
                            {
                                if !l.is_empty() {
                                    l.push(' ');
                                }
                                l.push_str(&format!("{key}={v}"));
                            }
                        }
                        if l.is_empty() {
                            state_title.unwrap_or_default()
                        } else {
                            l
                        }
                    }
                    "grep" | "glob" => str_in("pattern").or(state_title).unwrap_or_default(),
                    _ => state_title.unwrap_or_default(),
                };
                let label = cut_chars(label.trim(), LABEL_CHARS);
                let output_str = p
                    .pointer("/state/output")
                    .and_then(Value::as_str)
                    .or_else(|| {
                        (status == Some("error"))
                            .then(|| p.pointer("/state/error").and_then(Value::as_str))
                            .flatten()
                    });
                let chars = output_str.map_or(0, |s| s.chars().count() as u64);
                let read_path = (tool == "read")
                    .then(|| str_in("filePath"))
                    .flatten()
                    .filter(|p| !p.is_empty());
                let read_limited = input
                    .and_then(|i| i.get("limit"))
                    .and_then(Value::as_u64)
                    .is_some();
                self.calls.push(RawCall {
                    tool,
                    label,
                    chars,
                    est_tokens: chars / 4,
                    step: self.steps,
                    read_path,
                    read_limited,
                });
                true
            }
            _ => false,
        }
    }

    /// The newest finished tool call as `(tool, raw input JSON)`; `None` if the
    /// line is not a finished `tool_use` event.
    pub fn parse_tool_call(ev: &Value) -> Option<(String, String)> {
        if ev.get("type").and_then(Value::as_str) != Some("tool_use") {
            return None;
        }
        let p = ev.get("part")?;
        let status = p.pointer("/state/status").and_then(Value::as_str);
        if !matches!(status, Some("completed" | "error")) {
            return None;
        }
        let tool = p
            .pointer("/tool")
            .and_then(Value::as_str)
            .unwrap_or("tool")
            .to_string();
        let input = p
            .pointer("/state/input")
            .map(Value::to_string)
            .unwrap_or_else(|| "null".into());
        Some((tool, input))
    }

    /// Final stats, or `None` if no `step_finish` and no tool calls were seen.
    pub fn finish(self) -> Option<TokenStats> {
        if self.steps == 0 && self.calls.is_empty() {
            return None;
        }
        let mut calls: Vec<ToolCallStat> = self
            .calls
            .iter()
            .map(|c| {
                let carried = self.steps.saturating_sub(c.step + 1);
                ToolCallStat {
                    tool: c.tool.clone(),
                    label: c.label.clone(),
                    chars: c.chars,
                    est_tokens: c.est_tokens,
                    step: c.step,
                    carried_steps: carried,
                    est_paid_tokens: c.est_tokens * u64::from(carried.max(1)),
                }
            })
            .collect();
        calls.sort_by(|a, b| {
            b.est_paid_tokens
                .cmp(&a.est_paid_tokens)
                .then(a.step.cmp(&b.step))
        });
        let top_calls = calls.iter().take(TOP_CALLS).cloned().collect();
        let mut by_tool: Vec<ToolTotal> = Vec::new();
        for c in &self.calls {
            let paid = c.est_tokens * u64::from(self.steps.saturating_sub(c.step + 1).max(1));
            if let Some(t) = by_tool.iter_mut().find(|t| t.tool == c.tool) {
                t.calls += 1;
                t.chars += c.chars;
                t.est_paid_tokens += paid;
            } else {
                by_tool.push(ToolTotal {
                    tool: c.tool.clone(),
                    calls: 1,
                    chars: c.chars,
                    est_paid_tokens: paid,
                });
            }
        }
        by_tool.sort_by(|a, b| {
            b.est_paid_tokens
                .cmp(&a.est_paid_tokens)
                .then_with(|| a.tool.cmp(&b.tool))
        });
        let mut reads: Vec<(String, u32, bool)> = Vec::new();
        for c in &self.calls {
            let Some(path) = &c.read_path else { continue };
            if let Some(r) = reads.iter_mut().find(|r| &r.0 == path) {
                r.1 += 1;
                r.2 = r.2 && c.read_limited;
            } else {
                reads.push((path.clone(), 1, c.read_limited));
            }
        }
        let mut rereads: Vec<RereadFile> = reads
            .into_iter()
            .filter(|r| r.1 > 1)
            .map(|(path, count, partial)| RereadFile {
                path,
                count,
                partial,
            })
            .collect();
        rereads.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.path.cmp(&b.path)));
        Some(TokenStats {
            steps: self.steps,
            base_context: self.base_context,
            max_context: self.max_context,
            avg_context: if self.steps > 0 {
                self.context_sum / u64::from(self.steps)
            } else {
                0
            },
            top_calls,
            by_tool,
            rereads,
        })
    }
}

/// Handles one line of agent output. Updates `usage` and returns the text to
/// keep in the log, if any.
pub fn opencode_line(line: &str, usage: &mut Usage) -> Option<String> {
    let Ok(ev) = serde_json::from_str::<Value>(line) else {
        // Not an event (e.g. a warning printed by a wrapper): keep it as is.
        return (!line.trim().is_empty()).then(|| line.to_string());
    };
    let part = ev.get("part");
    let str_at = |v: Option<&Value>, path: &str| {
        v.and_then(|v| v.pointer(path))
            .and_then(Value::as_str)
            .map(str::to_string)
    };
    match ev.get("type").and_then(Value::as_str)? {
        "step_finish" => {
            let p = part?;
            let n = |path: &str| p.pointer(path).and_then(Value::as_u64).unwrap_or(0);
            usage.steps += 1;
            usage.cost_usd += p.get("cost").and_then(Value::as_f64).unwrap_or(0.0);
            usage.input_tokens += n("/tokens/input");
            usage.output_tokens += n("/tokens/output");
            usage.reasoning_tokens += n("/tokens/reasoning");
            usage.cache_read_tokens += n("/tokens/cache/read");
            usage.cache_write_tokens += n("/tokens/cache/write");
            None
        }
        "text" => str_at(part, "/text")
            .filter(|t| !t.trim().is_empty())
            .map(|t| format!("💬 {}", cut_chars(t.trim(), BLOCK_CHARS))),
        "reasoning" => str_at(part, "/text")
            .filter(|t| !t.trim().is_empty())
            .map(|t| format!("💭 {}", cut_chars(t.trim(), BLOCK_CHARS))),
        "tool_use" => {
            let tool = str_at(part, "/tool").unwrap_or_else(|| "tool".into());
            let title = str_at(part, "/state/title")
                .or_else(|| str_at(part, "/state/input/command"))
                .or_else(|| str_at(part, "/state/input/filePath"))
                .unwrap_or_default();
            let title = cut_chars(&title, BLOCK_CHARS);
            let mut s = format!("▸ {tool} {title}").trim_end().to_string();
            if str_at(part, "/state/status").as_deref() == Some("error") {
                let e = str_at(part, "/state/error").unwrap_or_default();
                s.push_str(&format!("  ✗ {e}"));
            }
            Some(s)
        }
        "error" => {
            let e = ev.get("error");
            let msg = str_at(e, "/data/message")
                .or_else(|| str_at(e, "/name"))
                .unwrap_or_else(|| "unknown error".into());
            Some(format!("ERROR: {msg}"))
        }
        // step_start and anything new: not useful in the log.
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_per_api_format() {
        let mut llm = LlmEndpoint {
            key_name: "crassus".into(),
            api_format: ApiFormat::Anthropic,
            base_url: "https://crassusmarket.xyz/".into(),
            api_key: "secret".into(),
            model: "deepseek-v4.1-flash-1214".into(),
            context_limit: None,
            output_limit: None,
            effort: None,
            price_input: 0.0,
            price_output: 0.0,
        };
        let p = opencode_config(&llm, false)["provider"]["cluster"].clone();
        assert_eq!(p["npm"], "@ai-sdk/anthropic");
        assert_eq!(p["options"]["baseURL"], "https://crassusmarket.xyz/v1");
        assert_eq!(
            p["options"]["headers"]["Authorization"],
            "Bearer {env:CLUSTER_LLM_API_KEY}"
        );
        llm.base_url = "https://x.example/v1".into();
        assert_eq!(
            opencode_config(&llm, false)["provider"]["cluster"]["options"]["baseURL"],
            "https://x.example/v1"
        );
        llm.api_format = ApiFormat::OpenaiResponses;
        let p = opencode_config(&llm, false)["provider"]["cluster"].clone();
        assert_eq!(p["npm"], "@ai-sdk/openai");
        assert_eq!(p["options"]["baseURL"], "https://x.example/v1");
        assert!(!opencode_config(&llm, false).to_string().contains("secret"));
    }

    #[test]
    fn config_keeps_key_out() {
        let llm = LlmEndpoint {
            key_name: "ahub-1".into(),
            api_format: ApiFormat::OpenaiChat,
            base_url: "https://aethel-store.com/v1".into(),
            api_key: "sk-ahub-secret".into(),
            model: "deepseek-v4.1-flash-1214-uncensored".into(),
            context_limit: Some(128000),
            output_limit: Some(65536),
            effort: None,
            price_input: 3.03,
            price_output: 3.03,
        };
        let c = opencode_config(&llm, false);
        let text = c.to_string();
        assert!(!text.contains("sk-ahub-secret"));
        let p = &c["provider"]["cluster"];
        assert_eq!(p["options"]["apiKey"], "{env:CLUSTER_LLM_API_KEY}");
        assert_eq!(p["options"]["baseURL"], "https://aethel-store.com/v1");
        let m = &p["models"]["deepseek-v4.1-flash-1214-uncensored"];
        assert_eq!(m["limit"]["context"], 128000);
        assert_eq!(m["cost"]["cache_read"], 3.03);
    }

    #[test]
    fn config_effort_per_api_format() {
        let llm = |api_format, effort: Option<&str>| LlmEndpoint {
            key_name: "k".into(),
            api_format,
            base_url: "https://x.example/v1".into(),
            api_key: "secret".into(),
            model: "m".into(),
            context_limit: None,
            output_limit: None,
            effort: effort.map(str::to_string),
            price_input: 0.0,
            price_output: 0.0,
        };
        let opts = |f, e| {
            opencode_config(&llm(f, e), false)["provider"]["cluster"]["models"]["m"]["options"]
                .clone()
        };
        // Without an effort nothing is sent to the provider.
        for f in [
            ApiFormat::OpenaiChat,
            ApiFormat::OpenaiResponses,
            ApiFormat::Anthropic,
        ] {
            assert_eq!(opts(f, None), serde_json::Value::Null, "{f:?}");
        }
        // openai-chat -> `reasoning_effort`, openai-responses -> `reasoning.effort`
        // (both come from the model's `reasoningEffort` option).
        assert_eq!(
            opts(ApiFormat::OpenaiChat, Some("high")),
            json!({ "reasoningEffort": "high" })
        );
        assert_eq!(
            opts(ApiFormat::OpenaiResponses, Some("xhigh")),
            json!({ "reasoningEffort": "xhigh" })
        );
        // Not supported for anthropic keys: nothing is sent.
        assert_eq!(
            opts(ApiFormat::Anthropic, Some("low")),
            serde_json::Value::Null
        );
        // An empty effort counts as none.
        assert_eq!(
            opts(ApiFormat::OpenaiChat, Some("")),
            serde_json::Value::Null
        );
    }

    #[test]
    fn sums_steps_and_renders_log() {
        let mut u = Usage::default();
        let lines = [
            r#"{"type":"step_start","sessionID":"s","part":{"type":"step-start"}}"#,
            r#"{"type":"tool_use","part":{"tool":"bash","state":{"status":"completed","title":"cargo test","input":{"command":"cargo test"}}}}"#,
            r#"{"type":"tool_use","part":{"tool":"edit","state":{"status":"error","input":{"filePath":"src/a.rs"},"error":"no match"}}}"#,
            r#"{"type":"step_finish","part":{"cost":0.0012,"tokens":{"input":1000,"output":200,"reasoning":50,"cache":{"read":800,"write":0}}}}"#,
            r#"{"type":"text","part":{"text":"Done."}}"#,
            r#"{"type":"step_finish","part":{"cost":0.0008,"tokens":{"input":500,"output":100,"reasoning":0,"cache":{"read":400,"write":10}}}}"#,
            r#"{"type":"error","error":{"name":"APIError","data":{"message":"rate limited"}}}"#,
            "plain line",
        ];
        let log: Vec<String> = lines
            .iter()
            .filter_map(|l| opencode_line(l, &mut u))
            .collect();
        assert_eq!(
            log,
            vec![
                "▸ bash cargo test",
                "▸ edit src/a.rs  ✗ no match",
                "💬 Done.",
                "ERROR: rate limited",
                "plain line"
            ]
        );
        assert_eq!(u.steps, 2);
        assert!((u.cost_usd - 0.002).abs() < 1e-12);
        assert_eq!(
            (u.input_tokens, u.output_tokens, u.reasoning_tokens),
            (1500, 300, 50)
        );
        assert_eq!((u.cache_read_tokens, u.cache_write_tokens), (1200, 10));
    }

    #[test]
    fn renders_reasoning_and_cuts_blocks() {
        let mut u = Usage::default();
        let long = "x".repeat(500);
        let line = format!(r#"{{"type":"reasoning","part":{{"text":"{long}"}}}}"#);
        let r = opencode_line(&line, &mut u).unwrap();
        assert!(r.starts_with("💭 "));
        assert_eq!(r.chars().count(), 2 + BLOCK_CHARS);
        let text = format!(r#"{{"type":"text","part":{{"text":"{long}"}}}}"#);
        let r = opencode_line(&text, &mut u).unwrap();
        assert!(r.starts_with("💬 "));
        assert_eq!(r.chars().count(), 2 + BLOCK_CHARS);
    }

    #[test]
    fn activity_tracks_events_tail_and_cuts() {
        let mut t = ActivityTracker::new();
        assert_eq!(t.snapshot().phase, "building image");
        t.set_phase("agent");
        let mut u = Usage::default();
        for i in 0..40 {
            let ev = format!(
                r#"{{"type":"tool_use","part":{{"tool":"bash","state":{{"status":"completed","title":"cmd {i}"}}}}}}"#
            );
            let line = opencode_line(&ev, &mut u).unwrap();
            t.record(&line, &u, 1000 + i);
        }
        let fin = r#"{"type":"step_finish","part":{"cost":0.01,"tokens":{"input":100,"output":20,"reasoning":5,"cache":{"read":10,"write":2}}}}"#;
        assert!(opencode_line(fin, &mut u).is_none());
        t.record_event(fin, &u);
        t.record(&"y".repeat(400), &u, 2000);
        let a = t.snapshot();
        assert_eq!(a.phase, "agent");
        assert_eq!(a.steps, 1);
        assert_eq!(a.tokens, 137);
        assert_eq!(a.usage.as_ref(), Some(&u));
        assert_eq!(
            a.last_step,
            Some(StepUsage {
                input_tokens: 100,
                cache_read_tokens: 10,
                cache_write_tokens: 2,
                output_tokens: 20,
                reasoning_tokens: 5,
            })
        );
        assert_eq!(a.last_step.unwrap().context_tokens(), 112);
        assert_eq!(a.last_event_unix, Some(2000));
        assert_eq!(a.tail.len(), TAIL_LINES);
        assert_eq!(a.tail.last().unwrap().chars().count(), TAIL_LINE_CHARS);
        assert_eq!(
            a.last_line.as_ref().unwrap().chars().count(),
            TAIL_LINE_CHARS
        );
        assert_eq!(a.tail[0], "▸ bash cmd 11");
        assert_eq!(a.tail[TAIL_LINES - 2], "▸ bash cmd 39");
    }

    fn feed_lines(acc: &mut TokenStatsAccumulator, lines: &[&str]) {
        for l in lines {
            acc.feed(l);
        }
    }

    #[test]
    fn token_stats_context_and_ranking() {
        let mut acc = TokenStatsAccumulator::default();
        feed_lines(
            &mut acc,
            &[
                r#"{"type":"step_start","part":{"type":"step-start"}}"#,
                // step 0: a huge early read (40000 chars => 10000 tok, carried 3 steps)
                r#"{"type":"tool_use","part":{"tool":"read","state":{"status":"completed","input":{"filePath":"big.rs","offset":10},"output":"0123456789012345678901234567890123456789"}}}"#,
                r#"{"type":"step_finish","part":{"tokens":{"input":1000,"output":10,"cache":{"read":500,"write":100}}}}"#,
                // step 1: a larger later output (80000 chars => 20000 tok, carried 2)
                &format!(
                    r#"{{"type":"tool_use","part":{{"tool":"bash","state":{{"status":"completed","input":{{"command":"{}"}},"output":"{}"}}}}}}"#,
                    "c".repeat(130),
                    "x".repeat(80000)
                ),
                r#"{"type":"step_finish","part":{"tokens":{"input":2000,"cache":{"read":1000,"write":0}}}}"#,
                // step 2: grep with error, no output but error text
                r#"{"type":"tool_use","part":{"tool":"grep","state":{"status":"error","input":{"pattern":"fn foo"},"error":"boom!"}}}"#,
                r#"{"type":"step_finish","part":{"tokens":{"input":3000,"cache":{"read":2000,"write":0}}}}"#,
                // step 3: re-read of big.rs (limited) + write
                r#"{"type":"tool_use","part":{"tool":"read","state":{"status":"completed","input":{"filePath":"big.rs","limit":5},"output":"abc"}}}"#,
                r#"{"type":"tool_use","part":{"tool":"write","state":{"status":"completed","input":{"filePath":"out.txt"},"output":"ok"}}}"#,
                r#"{"type":"step_finish","part":{"tokens":{"input":100,"cache":{"read":3900,"write":0}}}}"#,
            ],
        );
        let st = acc.finish().unwrap();
        assert_eq!(st.steps, 4);
        assert_eq!(st.base_context, 1600);
        assert_eq!(st.max_context, 5000);
        assert_eq!(st.avg_context, (1600 + 3000 + 5000 + 4000) / 4);
        // big read: 40 chars => 10 tok * 3 carried = 30
        // bash: 80000 chars => 20000 tok * 2 = 40000 (larger later output ranks first)
        assert_eq!(st.top_calls[0].tool, "bash");
        assert_eq!(st.top_calls[0].label.chars().count(), 120);
        assert_eq!(st.top_calls[0].carried_steps, 2);
        assert_eq!(st.top_calls[0].est_paid_tokens, 40000);
        let read = st.top_calls.iter().find(|c| c.tool == "read").unwrap();
        assert_eq!(read.label, "big.rs offset=10");
        assert_eq!(read.est_tokens, 10);
        assert_eq!(read.carried_steps, 3);
        assert_eq!(read.est_paid_tokens, 30);
        let grep = st.top_calls.iter().find(|c| c.tool == "grep").unwrap();
        assert_eq!(grep.label, "fn foo");
        assert_eq!(grep.chars, 5);
        let write = st.top_calls.iter().find(|c| c.tool == "write").unwrap();
        assert_eq!(write.label, "out.txt");
        assert_eq!(write.carried_steps, 0);
        assert_eq!(write.est_paid_tokens, 0); // 2 chars / 4 = 0
        let bt = |name: &str| st.by_tool.iter().find(|t| t.tool == name).unwrap();
        assert_eq!(bt("read").calls, 2);
        assert_eq!(bt("read").chars, 43);
        assert_eq!(bt("read").est_paid_tokens, 30);
        assert_eq!(bt("bash").calls, 1);
        assert_eq!(bt("bash").est_paid_tokens, 40000);
        // rereads: big.rs read twice, only one had a limit => not partial
        assert_eq!(st.rereads.len(), 1);
        assert_eq!(st.rereads[0].path, "big.rs");
        assert_eq!(st.rereads[0].count, 2);
        assert!(!st.rereads[0].partial);
    }

    #[test]
    fn token_stats_early_read_outranks_later_bigger_output() {
        let mut acc = TokenStatsAccumulator::default();
        let early = "e".repeat(40000);
        let later = "l".repeat(30000);
        feed_lines(
            &mut acc,
            &[
                &format!(
                    r#"{{"type":"tool_use","part":{{"tool":"read","state":{{"status":"completed","input":{{"filePath":"a.rs"}},"output":"{early}"}}}}}}"#
                ),
                r#"{"type":"step_finish","part":{"tokens":{"input":1}}}"#,
                &format!(
                    r#"{{"type":"tool_use","part":{{"tool":"bash","state":{{"status":"completed","input":{{"command":"cat"}},"output":"{later}"}}}}}}"#
                ),
                r#"{"type":"step_finish","part":{"tokens":{"input":1}}}"#,
                r#"{"type":"step_finish","part":{"tokens":{"input":1}}}"#,
            ],
        );
        let st = acc.finish().unwrap();
        // early: 10000 tok * 2 steps = 20000; later: 7500 tok * 1 = 7500
        assert_eq!(st.top_calls[0].tool, "read");
        assert_eq!(st.top_calls[0].est_paid_tokens, 20000);
        assert_eq!(st.top_calls[1].tool, "bash");
        assert_eq!(st.top_calls[1].est_paid_tokens, 7500);
        assert_eq!(st.top_calls[1].carried_steps, 1);
    }

    #[test]
    fn token_stats_rereads_partial_and_missing_fields() {
        let mut acc = TokenStatsAccumulator::default();
        feed_lines(
            &mut acc,
            &[
                // missing everything in state; partial status ignored
                r#"{"type":"tool_use","part":{"tool":"read","state":{"status":"completed","input":{"filePath":"p.rs","limit":100},"output":"a"}}}"#,
                r#"{"type":"tool_use","part":{"tool":"read","state":{"status":"completed","input":{"filePath":"p.rs","limit":100}}}}"#,
                r#"{"type":"tool_use","part":{"tool":"read","state":{"status":"pending","input":{"filePath":"p.rs"},"output":"x"}}}"#,
                r#"{"type":"tool_use","part":{"tool":"bash","state":{"status":"completed"}}}"#,
                r#"{"type":"tool_use"}"#,
                r#"not json"#,
                r#"{"type":"step_finish","part":{"tokens":{"input":10,"cache":{"read":5,"write":5}}}}"#,
            ],
        );
        let st = acc.finish().unwrap();
        assert_eq!(st.steps, 1);
        assert_eq!(st.base_context, 20);
        assert_eq!(st.max_context, 20);
        assert_eq!(st.avg_context, 20);
        assert_eq!(st.rereads.len(), 1);
        assert!(st.rereads[0].partial);
        assert_eq!(st.rereads[0].count, 2);
        let bash = st.top_calls.iter().find(|c| c.tool == "bash").unwrap();
        assert_eq!(bash.chars, 0);
        assert_eq!(bash.label, "");
        assert!(TokenStatsAccumulator::default().finish().is_none());
    }
}

#[cfg(test)]
mod web_tests {
    use super::*;

    #[test]
    fn web_tools_follow_the_switch() {
        let llm = LlmEndpoint {
            key_name: "k".into(),
            api_format: ApiFormat::OpenaiChat,
            base_url: "http://x".into(),
            api_key: "secret".into(),
            model: "m".into(),
            effort: None,
            context_limit: None,
            output_limit: None,
            price_input: 0.0,
            price_output: 0.0,
        };
        let on = opencode_config(&llm, true);
        assert_eq!(on["permission"]["websearch"], "allow");
        assert_eq!(on["permission"]["webfetch"], "allow");
        let off = opencode_config(&llm, false);
        assert_eq!(off["permission"]["websearch"], "deny");
        assert_eq!(off["permission"]["webfetch"], "deny");
    }
}
