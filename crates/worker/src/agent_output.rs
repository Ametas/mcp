//! Parsing the agent's stdout.
//!
//! With `opencode run --format json` every line is one event:
//! `{"type": "...", "timestamp": ..., "sessionID": "...", ...}`. We sum the
//! cost and tokens of `step_finish` events and turn the rest into a short,
//! readable log (the raw stream is mostly noise for a reviewer).

use cluster_protocol::{ApiFormat, LlmEndpoint, Usage};
use serde_json::{Value, json};

/// Provider id the generated config registers; the model is `cluster/<model>`.
pub const PROVIDER: &str = "cluster";
/// Environment variable the key is passed in (never written to a file).
pub const KEY_ENV: &str = "CLUSTER_LLM_API_KEY";

/// OpenCode config for one run against the endpoint the master assigned.
/// The key itself is referenced as `{env:CLUSTER_LLM_API_KEY}`.
pub fn opencode_config(llm: &LlmEndpoint) -> Value {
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
        "permission": { "edit": "allow", "bash": "allow", "webfetch": "deny" },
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
        "text" => str_at(part, "/text").filter(|t| !t.trim().is_empty()),
        "tool_use" => {
            let tool = str_at(part, "/tool").unwrap_or_else(|| "tool".into());
            let title = str_at(part, "/state/title")
                .or_else(|| str_at(part, "/state/input/command"))
                .or_else(|| str_at(part, "/state/input/filePath"))
                .unwrap_or_default();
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
        // step_start, reasoning and anything new: not useful in the log.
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
            price_input: 0.0,
            price_output: 0.0,
        };
        let p = opencode_config(&llm)["provider"]["cluster"].clone();
        assert_eq!(p["npm"], "@ai-sdk/anthropic");
        assert_eq!(p["options"]["baseURL"], "https://crassusmarket.xyz/v1");
        assert_eq!(
            p["options"]["headers"]["Authorization"],
            "Bearer {env:CLUSTER_LLM_API_KEY}"
        );
        llm.base_url = "https://x.example/v1".into();
        assert_eq!(
            opencode_config(&llm)["provider"]["cluster"]["options"]["baseURL"],
            "https://x.example/v1"
        );
        llm.api_format = ApiFormat::OpenaiResponses;
        let p = opencode_config(&llm)["provider"]["cluster"].clone();
        assert_eq!(p["npm"], "@ai-sdk/openai");
        assert_eq!(p["options"]["baseURL"], "https://x.example/v1");
        assert!(!opencode_config(&llm).to_string().contains("secret"));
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
            price_input: 3.03,
            price_output: 3.03,
        };
        let c = opencode_config(&llm);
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
                "Done.",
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
}
