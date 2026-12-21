//! Real memory usage of the agent containers a worker runs.
//!
//! The master's reservation (`tasks.memory_mb`) is a hard limit, not usage.
//! A background loop samples the agent containers the worker started with
//! `docker stats` and records them in each task's tracker; the heartbeat only
//! reads the stored last/peak values and reports them, so a too small or
//! too large `memory_mb` is visible next to the reservation.
//! When a container exits non-zero, `docker inspect` tells whether the kernel
//! killed it for hitting the limit (`OOMKilled`), so the report can say so.

use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Live and peak memory of one container, in MB.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MemorySample {
    pub current_mb: Option<u64>,
    pub peak_mb: Option<u64>,
}

/// Tracks the memory of the agent container of one running task. A
/// background loop (`sample_loop`) records samples; the heartbeat only reads
/// [`MemoryTracker::sample`], which never awaits Docker. The runner sets the
/// container name while the agent run is in progress and clears it before
/// verify (so only the agent container is sampled, not verify).
#[derive(Debug, Default)]
pub struct MemoryTracker {
    container: Mutex<Option<String>>,
    last_mb: Mutex<Option<u64>>,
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
        *self.last_mb.lock().unwrap() = Some(mb);
        let mut peak = self.peak_mb.lock().unwrap();
        *peak = Some(peak.map_or(mb, |p| p.max(mb)));
    }

    /// Peak memory seen so far, in MB.
    pub fn peak_mb(&self) -> Option<u64> {
        *self.peak_mb.lock().unwrap()
    }

    /// The stored sample (last value and peak) without talking to Docker:
    /// this is what the heartbeat reads.
    pub fn sample(&self) -> MemorySample {
        MemorySample {
            current_mb: *self.last_mb.lock().unwrap(),
            peak_mb: self.peak_mb(),
        }
    }
}

/// Samples all tracked agent containers in one `docker stats --no-stream`
/// call, recording each result into its tracker. On timeout or error the
/// round is skipped. Returns the number of tracked containers that were found
/// in the output (for tests).
pub async fn sample_once(
    docker: &str,
    trackers: &[Arc<MemoryTracker>],
    timeout: Duration,
) -> Option<usize> {
    let pairs: Vec<(String, Arc<MemoryTracker>)> = trackers
        .iter()
        .filter_map(|t| Some((t.container()?, t.clone())))
        .collect();
    if pairs.is_empty() {
        return None;
    }
    let out = docker_stats(docker, timeout).await?;
    let samples = parse_stats(&out);
    let mut found = 0;
    for (name, tracker) in &pairs {
        if let Some(mb) = samples.get(name) {
            tracker.record(*mb);
            found += 1;
        }
    }
    Some(found)
}

/// Runs `docker stats --no-stream --no-trunc --format '{{.Name}} {{.MemUsage}}'`
/// without container names: naming containers makes the whole call fail
/// ("No such container") if any one of them has just exited, losing the round
/// for every task. The caller keeps only the names it tracks. Bounded by
/// `timeout`, and the child is killed if the timeout fires.
pub async fn docker_stats(docker: &str, timeout: Duration) -> Option<String> {
    let mut cmd = tokio::process::Command::new(docker);
    cmd.args([
        "stats",
        "--no-stream",
        "--no-trunc",
        "--format",
        "{{.Name}} {{.MemUsage}}",
    ])
    .stdin(std::process::Stdio::null())
    .kill_on_drop(true);
    let out = tokio::time::timeout(timeout, cmd.output())
        .await
        .ok()?
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Parses one line `<name> <used> / <limit>` (from `docker stats --format
/// '{{.Name}} {{.MemUsage}}'`). Returns the used memory in MB for `container`.
/// Handles `MiB`, `GiB`, `KiB`, `kB`, `MB`, `GB` (and IEC variants); Docker's
/// `--no-trunc` prints `123.4MiB / 3GiB` or `123.4MB / 3GB`.
#[cfg(test)]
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
        assert_eq!(
            t.sample(),
            MemorySample {
                current_mb: Some(200),
                peak_mb: Some(300)
            }
        );
    }

    #[test]
    fn empty_tracker_has_no_samples() {
        let t = MemoryTracker::new();
        assert_eq!(
            t.sample(),
            MemorySample {
                current_mb: None,
                peak_mb: None
            }
        );
    }

    #[tokio::test]
    async fn sample_once_records_all_trackers() {
        // A fake docker that prints two containers; sample_once must record
        // each into its own tracker and ignore the one it does not track (no
        // Docker in this test sandbox).
        let dir = std::env::temp_dir().join(format!("cluster-mem-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let fake = dir.join("fake-docker");
        std::fs::write(
            &fake,
            "#!/bin/sh\necho 'ai-cluster-w1-t1-a1-agent 123.4MiB / 3GiB'\necho 'ai-cluster-w1-t2-a1-agent 2.5GiB / 3GiB'\necho 'unrelated 99MiB / 1GiB'\n",
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        let t1 = Arc::new(MemoryTracker::new());
        t1.set_container(Some("ai-cluster-w1-t1-a1-agent".into()));
        let t2 = Arc::new(MemoryTracker::new());
        t2.set_container(Some("ai-cluster-w1-t2-a1-agent".into()));
        let idle = Arc::new(MemoryTracker::new());
        let n = sample_once(
            fake.to_str().unwrap(),
            &[t1.clone(), t2.clone(), idle.clone()],
            Duration::from_secs(5),
        )
        .await;
        assert_eq!(n, Some(2));
        assert_eq!(t1.sample().current_mb, Some(123));
        assert_eq!(t2.sample().current_mb, Some(2560));
        assert_eq!(t2.peak_mb(), Some(2560));
        assert_eq!(idle.sample().current_mb, None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn docker_stats_asks_for_all_containers() {
        // `docker stats` is called without container names, so one exited
        // container cannot fail the whole round. The fake records its args.
        let dir = std::env::temp_dir().join(format!("cluster-mem-args-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let fake = dir.join("fake-docker");
        let log = dir.join("args");
        std::fs::write(
            &fake,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\necho 'c1 1MiB / 2GiB'\n",
                log.display()
            ),
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        let t = Arc::new(MemoryTracker::new());
        t.set_container(Some("c1".into()));
        let mut n = None;
        for _ in 0..3 {
            n = sample_once(
                fake.to_str().unwrap(),
                std::slice::from_ref(&t),
                Duration::from_secs(15),
            )
            .await;
            if n.is_some() {
                break;
            }
        }
        assert_eq!(n, Some(1));
        assert_eq!(t.sample().current_mb, Some(1));
        let args = std::fs::read_to_string(&log).unwrap();
        assert!(args.contains("stats\n--no-stream\n--no-trunc\n"));
        assert!(!args.contains("c1"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
