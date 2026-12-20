//! Parsing the agent's stdout.
//!
//! With `opencode run --format json` every line is one event:
//! `{"type": "...", "timestamp": ..., "sessionID": "...", ...}`. We sum the
//! cost and tokens of `step_finish` events and turn the rest into a short,
//! readable log (the raw stream is mostly noise for a reviewer).

use cluster_protocol::Usage;
use serde_json::Value;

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
