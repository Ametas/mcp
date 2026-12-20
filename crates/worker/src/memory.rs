//! Real memory usage of the agent containers a worker runs.
//!
//! The master's reservation (`tasks.memory_mb`) is a hard limit, not usage.
//! The worker samples the agent container it started with `docker stats`
//! (at most once per heartbeat) and reports the current and peak values, so a
//! too small or too large `memory_mb` is visible next to the reservation.
//! When a container exits non-zero, `docker inspect` tells whether the kernel
//! killed it for hitting the limit (`OOMKilled`), so the report can say so.

use std::sync::Mutex;

/// Live and peak memory of one container, in MB.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MemorySample {
    pub current_mb: Option<u64>,
    pub peak_mb: Option<u64>,
}

/// Tracks the memory of the agent container of one running task. The heartbeat
/// calls [`MemoryTracker::sample`] before building its request; the runner sets
/// the container name while the agent run is in progress and clears it before
/// verify (so only the agent container is sampled, not verify).
#[derive(Debug, Default)]
pub struct MemoryTracker {
    container: Mutex<Option<String>>,
    peak_mb: Mutex<Option<u64>>,
}

impl MemoryTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// The container to sample: set while the agent container is running.
    pub fn set_container(&self, name: Option<String>) {
        *self.container.lock().unwrap() = name;
    }

    pub fn container(&self) -> Option<String> {
        self.container.lock().unwrap().clone()
    }

    /// Records one sample (MB) and keeps the peak.
    pub fn record(&self, mb: u64) {
        let mut peak = self.peak_mb.lock().unwrap();
        *peak = Some(peak.map_or(mb, |p| p.max(mb)));
    }

    /// Peak memory seen so far, in MB.
    pub fn peak_mb(&self) -> Option<u64> {
        *self.peak_mb.lock().unwrap()
    }

    /// Samples the container (if any) with `docker stats --no-stream` and
    /// returns its memory. `None` when no container is running or Docker
    /// failed. Updates the peak.
    pub async fn sample(&self, docker: &str) -> MemorySample {
        let Some(container) = self.container() else {
            return MemorySample {
                current_mb: None,
                peak_mb: self.peak_mb(),
            };
        };
        let current_mb = docker_stats(&container, docker).await;
        if let Some(mb) = current_mb {
            self.record(mb);
        }
        MemorySample {
            current_mb,
            peak_mb: self.peak_mb(),
        }
    }
}

/// Runs `docker stats --no-stream --format '{{.Name}} {{.MemUsage}}'` for one
/// container and returns its used memory in MB.
async fn docker_stats(container: &str, docker: &str) -> Option<u64> {
    let out = tokio::process::Command::new(docker)
        .args([
            "stats",
            "--no-stream",
            "--no-trunc",
            "--format",
            "{{.Name}} {{.MemUsage}}",
            container,
        ])
        .output()
        .await
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    parse_stats_out(&text, container)
}

/// Parses one line `<name> <used> / <limit>` (from `docker stats --format
/// '{{.Name}} {{.MemUsage}}'`). Returns the used memory in MB for `container`.
/// Handles `MiB`, `GiB`, `KiB`, `kB`, `MB`, `GB` (and IEC variants); Docker's
/// `--no-trunc` prints `123.4MiB / 3GiB` or `123.4MB / 3GB`.
pub fn parse_stats_out(text: &str, container: &str) -> Option<u64> {
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let (name, rest) = line.split_once(char::is_whitespace)?;
        if name.trim_start_matches('/') != container {
            continue;
        }
        let used = rest.split('/').next()?.trim();
        return parse_size(used);
    }
    None
}

/// Parses the whole output of `docker stats --format '{{.Name}} {{.MemUsage}}'`
/// (one line per container) into `name → used MB`.
#[cfg(test)]
pub fn parse_stats(text: &str) -> std::collections::HashMap<String, u64> {
    let mut out = std::collections::HashMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Some((name, rest)) = line.split_once(char::is_whitespace) else {
            continue;
        };
        let name = name.trim_start_matches('/');
        if let Some(used) = rest.split('/').next().and_then(parse_size) {
            out.insert(name.to_string(), used);
        }
    }
    out
}

/// Parses a Docker memory size like `512MiB`, `1.5GiB`, `120kB` or `2048KiB`
/// into MB (binary MB: 1 MiB = 1,048,576 bytes, rounded to nearest; for `kB`/`MB`
/// Docker uses decimal units: 1 kB = 1000 bytes).
pub fn parse_size(s: &str) -> Option<u64> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    let split = s
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(s.len());
    let (num, unit) = s.split_at(split);
    let value: f64 = num.parse().ok()?;
    let unit = unit.trim();
    let bytes_per_unit = match unit {
        "B" | "" => 1.0,
        "kB" | "KB" => 1e3,
        "MB" => 1e6,
        "GB" => 1e9,
        "KiB" | "KIB" | "kiB" => 1024.0,
        "MiB" | "MIB" | "miB" => 1024.0 * 1024.0,
        "GiB" | "GIB" | "giB" => 1024.0 * 1024.0 * 1024.0,
        "TiB" | "TIB" | "tiB" => 1024.0 * 1024.0 * 1024.0 * 1024.0,
        "TB" => 1e12,
        _ => return None,
    };
    let bytes = value * bytes_per_unit;
    if !bytes.is_finite() || bytes < 0.0 {
        return None;
    }
    // Round to nearest MB; at least 1 MB for any non-zero size.
    let mb = (bytes / (1024.0 * 1024.0)).round() as u64;
    Some(if bytes > 0.0 && mb == 0 { 1 } else { mb })
}

/// Asks `docker inspect` whether `container` was killed for exceeding its
/// memory limit (`OOMKilled`). `None` when Docker cannot tell (older Docker,
/// container already removed).
pub async fn container_oom_killed(docker: &str, container: &str) -> Option<bool> {
    let out = tokio::process::Command::new(docker)
        .args(["inspect", "--format", "{{.State.OOMKilled}}", container])
        .output()
        .await
        .ok()?;
    if !out.status.success() {
        return None;
    }
    parse_oom_killed(&String::from_utf8_lossy(&out.stdout))
}

/// Parses `docker inspect --format '{{.State.OOMKilled}}'` output.
pub fn parse_oom_killed(out: &str) -> Option<bool> {
    match out.trim() {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

/// The message for a run whose agent container was killed for hitting its
/// memory limit, instead of a bare exit code.
pub fn oom_message(memory_mb: u64) -> String {
    format!("агент упёрся в лимит памяти {memory_mb} МБ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_mib() {
        assert_eq!(parse_size("512MiB"), Some(512));
        assert_eq!(parse_size("1.5GiB"), Some(1536));
        assert_eq!(parse_size("2048MiB"), Some(2048));
        assert_eq!(parse_size("3GiB"), Some(3072));
        assert_eq!(parse_size("256KiB"), Some(1));
        assert_eq!(parse_size("64KiB"), Some(1));
        assert_eq!(parse_size("0B"), Some(0));
    }

    #[test]
    fn parses_gib_and_kb() {
        assert_eq!(parse_size("2GiB"), Some(2048));
        assert_eq!(parse_size("0.5GiB"), Some(512));
        assert_eq!(parse_size("120kB"), Some(1));
        assert_eq!(parse_size("1048576kB"), Some(1000));
        assert_eq!(parse_size("100MB"), Some(95));
        assert_eq!(parse_size("1GB"), Some(954));
    }

    #[test]
    fn parses_stats_output() {
        let out = "ai-cluster-w1-t7-a1-agent 123.4MiB / 3GiB\na-cluster-other 5MiB / 1GiB\n";
        assert_eq!(parse_stats_out(out, "ai-cluster-w1-t7-a1-agent"), Some(123));
        assert_eq!(parse_stats_out(out, "missing"), None);
        let all = parse_stats(out);
        assert_eq!(all.get("ai-cluster-w1-t7-a1-agent"), Some(&123));
        assert_eq!(all.get("a-cluster-other"), Some(&5));
    }

    #[test]
    fn parses_heap_pages_output() {
        // Without --no-trunc older Docker prints e.g. `1.5GiB / 3GiB`.
        let out = "/ai-cluster-w1-t7-a1-agent 900KiB / 2GiB\n";
        assert_eq!(parse_stats_out(out, "ai-cluster-w1-t7-a1-agent"), Some(1));
    }

    #[test]
    fn parses_oom_killed() {
        assert_eq!(parse_oom_killed("true\n"), Some(true));
        assert_eq!(parse_oom_killed("false\n"), Some(false));
        assert_eq!(parse_oom_killed(""), None);
        assert_eq!(parse_oom_killed("error"), None);
    }

    #[test]
    fn oom_message_format() {
        assert_eq!(oom_message(3072), "агент упёрся в лимит памяти 3072 МБ");
    }

    #[test]
    fn tracker_keeps_peak() {
        let t = MemoryTracker::new();
        t.record(100);
        t.record(300);
        t.record(200);
        assert_eq!(t.peak_mb(), Some(300));
    }
}
