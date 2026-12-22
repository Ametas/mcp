//! Sandbox images: built automatically and cached, like cloud environments.
//!
//! The base agent image (OpenCode + common tools) is compiled into this binary
//! (`docker/agent`). A sandbox without a ready-made image becomes
//! `FROM <base>` + its setup script. Tags carry a hash of what they were built
//! from, so a changed script (or a new base) means a new image, and an
//! unchanged one is reused. After a build the image is probed for installed
//! tools; that list goes into the agent's prompt.
//!
//! Every build streams its output line by line into
//! `<workdir>/logs/<hash>.log` (the base image:
//! `<workdir>/logs/base-<base hash>.log`), outside the docker build context,
//! so the build can be followed with `tail -f`; the last line and the last
//! lines of output stay in memory for the status.

use std::collections::{HashMap, VecDeque};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use cluster_protocol::{BuildState, BuildStatus, SandboxSpec};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
use tokio::process::Command;
use tokio::sync::mpsc;

const BASE_DOCKERFILE: &str = include_str!("../../../docker/agent/Dockerfile");
const BASE_OPENCODE_JSON: &str = include_str!("../../../docker/agent/opencode.json");
const BASE_UI_CHECK: &str = include_str!("../../../docker/agent/ui-check");

/// Prints `name: version` for common tools present in the image.
const PROBE: &str = r#"for t in git node npm pnpm yarn bun python3 pip3 uv go rustc cargo java mvn gradle dotnet php composer ruby gcc g++ make cmake psql sqlite3 docker; do
  command -v "$t" >/dev/null 2>&1 || continue
  case "$t" in
    go) v=$(go version 2>&1) ;;
    *) v=$("$t" --version 2>&1 | head -n 1) ;;
  esac
  echo "$t: $v"
done"#;

/// Lines kept in memory for the error message when a build fails.
const KEEP_LINES: usize = 40;

#[derive(Clone)]
struct Entry {
    hash: String,
    tag: String,
    state: BuildState,
    error: Option<String>,
    tools: Option<String>,
    /// Set while building: the admin shows the elapsed time from it.
    started_at_unix: Option<u64>,
    /// Set once ready or failed.
    duration_sec: Option<u64>,
    /// Last line of output while building.
    last_line: Option<String>,
}

pub struct Images {
    docker: String,
    timeout: Duration,
    workdir: PathBuf,
    base_hash: String,
    entries: Mutex<HashMap<String, Entry>>,
    /// One lock per tag: a task and a prebuild never build the same image twice.
    locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// Builds are heavy: at most one at a time per worker.
    builds: tokio::sync::Semaphore,
}

/// A ready sandbox image.
pub struct Ready {
    pub tag: String,
    pub tools: Option<String>,
}

fn sha(parts: &[&str]) -> String {
    let mut h = Sha256::new();
    for p in parts {
        h.update(p.as_bytes());
        h.update([0u8]);
    }
    hex::encode(h.finalize())[..12].to_string()
}

/// The sandbox Dockerfile. A non-zero rebuild is part of the setup RUN
/// instruction, not only of the tag, so Docker does not reuse the cached
/// setup layer of an earlier build.
fn setup_dockerfile(base: &str, rebuild: u32) -> String {
    let rerun = if rebuild > 0 {
        format!("echo \"rebuild {rebuild}\" && ")
    } else {
        String::new()
    };
    format!(
        "FROM {base}\nUSER root\nCOPY setup.sh /tmp/ai-cluster-setup.sh\n\
         RUN {rerun}bash -euo pipefail /tmp/ai-cluster-setup.sh && rm -f /tmp/ai-cluster-setup.sh\n\
         WORKDIR /workspace\n"
    )
}

fn tail(s: &str, lines: usize) -> String {
    let v: Vec<&str> = s.lines().collect();
    v[v.len().saturating_sub(lines)..].join("\n")
}

/// Seconds since the Unix epoch.
fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Every line a build prints goes to its log file, flushed right away (so
/// `tail -f` shows the build as it goes); the last lines stay in memory for
/// the status and for the error message on failure.
struct LineLog {
    file: std::fs::File,
    tail: VecDeque<String>,
}

impl LineLog {
    /// Creates `path`, truncating what an earlier build left there.
    fn new(path: &Path) -> Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).with_context(|| format!("создание {}", dir.display()))?;
        }
        let file =
            std::fs::File::create(path).with_context(|| format!("создание {}", path.display()))?;
        Ok(Self {
            file,
            tail: VecDeque::with_capacity(KEEP_LINES),
        })
    }

    fn push(&mut self, line: &str) {
        let _ = writeln!(self.file, "{line}");
        let _ = self.file.flush();
        if self.tail.len() == KEEP_LINES {
            self.tail.pop_front();
        }
        self.tail.push_back(line.to_string());
    }

    fn tail(&self) -> String {
        self.tail.iter().cloned().collect::<Vec<_>>().join("\n")
    }
}

/// What a streamed command left behind: its exit status and the last lines of
/// its combined output.
struct Streamed {
    status: ExitStatus,
    tail: String,
}

/// Reads `reader` line by line (invalid UTF-8 replaced) and sends every line
/// to `tx`.
async fn forward<R: AsyncRead + Unpin>(reader: R, tx: mpsc::Sender<String>) -> std::io::Result<()> {
    let mut reader = BufReader::new(reader);
    let mut buf = Vec::new();
    loop {
        buf.clear();
        if reader.read_until(b'\n', &mut buf).await? == 0 {
            return Ok(());
        }
        while buf.last().is_some_and(|b| *b == b'\n' || *b == b'\r') {
            buf.pop();
        }
        let line = String::from_utf8_lossy(&buf).into_owned();
        if tx.send(line).await.is_err() {
            return Ok(());
        }
    }
}

/// Runs `cmd`, sending every line of stdout and stderr to the log file
/// `log` and to `on_line` as the process prints it. The child is killed when
/// this future is dropped (a timeout, a cancelled task).
async fn run_streaming(
    mut cmd: Command,
    log: &Path,
    mut on_line: impl FnMut(&str),
) -> Result<Streamed> {
    let mut sink = LineLog::new(log)?;
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .context("запуск процесса")?;
    let stdout = child.stdout.take().context("вывод процесса")?;
    let stderr = child.stderr.take().context("вывод процесса")?;
    let (tx, mut rx) = mpsc::channel::<String>(64);
    let out = tokio::spawn(forward(stdout, tx.clone()));
    let err = tokio::spawn(forward(stderr, tx.clone()));
    drop(tx);
    while let Some(line) = rx.recv().await {
        sink.push(&line);
        on_line(&line);
    }
    out.await??;
    err.await??;
    let status = child.wait().await.context("ожидание процесса")?;
    Ok(Streamed {
        status,
        tail: sink.tail(),
    })
}

/// Runs one image build (or pull), logging to the journal when the image is
/// ready or the build failed, with the duration in seconds.
async fn attempt(
    sandbox: Option<&str>,
    image: &str,
    fut: impl std::future::Future<Output = Result<()>>,
) -> Result<()> {
    let started = Instant::now();
    let res = fut.await;
    let secs = started.elapsed().as_secs();
    match (&res, sandbox) {
        (Ok(()), Some(sb)) => tracing::info!(sandbox = %sb, image = %image, secs, "image ready"),
        (Ok(()), None) => tracing::info!(image = %image, secs, "image ready"),
        (Err(e), Some(sb)) => {
            tracing::warn!(sandbox = %sb, image = %image, secs, "image build failed: {e:#}")
        }
        (Err(e), None) => tracing::warn!(image = %image, secs, "image build failed: {e:#}"),
    }
    res
}

impl Images {
    pub fn new(docker: &str, timeout: Duration, workdir: &Path) -> Self {
        Self {
            docker: docker.to_string(),
            timeout,
            workdir: workdir.join(".images"),
            base_hash: sha(&[BASE_DOCKERFILE, BASE_OPENCODE_JSON, BASE_UI_CHECK]),
            entries: Mutex::new(HashMap::new()),
            locks: Mutex::new(HashMap::new()),
            builds: tokio::sync::Semaphore::new(1),
        }
    }

    fn base_tag(&self) -> String {
        format!("ai-cluster-agent:base-{}", self.base_hash)
    }

    /// The image tag a spec maps to, and the hash identifying the spec.
    pub fn target(&self, spec: &SandboxSpec) -> (String, String) {
        let rebuild = spec.rebuild.to_string();
        match &spec.image {
            // A rebuild of a ready-made image pulls it again (see `obtain`).
            Some(image) if spec.rebuild > 0 => (image.clone(), sha(&["image", image, &rebuild])),
            Some(image) => (image.clone(), sha(&["image", image])),
            None if spec.setup_script.trim().is_empty() => {
                (self.base_tag(), self.base_hash.clone())
            }
            None => {
                // Only a non-zero rebuild changes the tag: existing images stay
                // as they are on upgrade.
                let hash = if spec.rebuild > 0 {
                    sha(&[&self.base_hash, &spec.setup_script, &rebuild])
                } else {
                    sha(&[&self.base_hash, &spec.setup_script])
                };
                let name: String = spec
                    .name
                    .to_ascii_lowercase()
                    .chars()
                    .map(|c| {
                        if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                            c
                        } else {
                            '-'
                        }
                    })
                    .collect();
                (format!("ai-cluster-sandbox-{name}:{hash}"), hash)
            }
        }
    }

    /// What the master should know about this worker's sandbox images.
    pub fn statuses(&self) -> Vec<BuildStatus> {
        let entries = self.entries.lock().unwrap();
        let mut v: Vec<BuildStatus> = entries
            .iter()
            .map(|(name, e)| BuildStatus {
                sandbox: name.clone(),
                hash: e.hash.clone(),
                state: e.state,
                error: e.error.clone(),
                tools: e.tools.clone(),
                started_at_unix: e.started_at_unix,
                duration_sec: e.duration_sec,
                last_line: e.last_line.clone(),
            })
            .collect();
        v.sort_by(|a, b| a.sandbox.cmp(&b.sandbox));
        v
    }

    /// Starts background builds for announced sandboxes that are not ready yet.
    /// A build that failed for the same spec is not retried here (a task
    /// needing it will try again); a changed spec is.
    pub fn prebuild(self: &Arc<Self>, specs: Vec<SandboxSpec>) {
        let announced: Vec<String> = specs.iter().map(|s| s.name.clone()).collect();
        self.entries
            .lock()
            .unwrap()
            .retain(|name, _| announced.contains(name));
        for spec in specs {
            let (_, hash) = self.target(&spec);
            let skip = self
                .entries
                .lock()
                .unwrap()
                .get(&spec.name)
                .is_some_and(|e| e.hash == hash);
            if skip {
                continue;
            }
            let me = self.clone();
            tokio::spawn(async move {
                if let Err(e) = me.ensure(&spec).await {
                    tracing::warn!(sandbox = %spec.name, "prebuild failed: {e:#}");
                }
            });
        }
    }

    fn put(&self, name: &str, entry: Entry) {
        self.entries.lock().unwrap().insert(name.to_string(), entry);
    }

    /// Marks the build as running: from here on the status carries the start
    /// time and the last line of the output.
    fn start(&self, name: &str, hash: &str, tag: &str) {
        self.put(
            name,
            Entry {
                hash: hash.into(),
                tag: tag.into(),
                state: BuildState::Building,
                error: None,
                tools: None,
                started_at_unix: Some(unix_now()),
                duration_sec: None,
                last_line: None,
            },
        );
    }

    /// Remembers the last line the running build printed.
    fn note_line(&self, name: &str, hash: &str, line: &str) {
        let mut entries = self.entries.lock().unwrap();
        if let Some(e) = entries.get_mut(name)
            && e.hash == hash
        {
            e.last_line = Some(line.to_string());
        }
    }

    /// Marks the build as finished (ready or failed), with how long it took.
    fn finish(
        &self,
        name: &str,
        hash: &str,
        tag: &str,
        state: BuildState,
        error: Option<String>,
        tools: Option<String>,
    ) {
        let started = self
            .entries
            .lock()
            .unwrap()
            .get(name)
            .filter(|e| e.hash == hash)
            .and_then(|e| e.started_at_unix);
        self.put(
            name,
            Entry {
                hash: hash.into(),
                tag: tag.into(),
                state,
                error,
                tools,
                started_at_unix: None,
                duration_sec: started.map(|t| unix_now().saturating_sub(t)),
                last_line: None,
            },
        );
    }

    /// Makes sure the sandbox's image exists (building it if needed) and
    /// returns its tag and the tools found in it.
    pub async fn ensure(&self, spec: &SandboxSpec) -> Result<Ready> {
        let (tag, hash) = self.target(spec);
        if let Some(e) = self.entries.lock().unwrap().get(&spec.name)
            && e.hash == hash
            && e.state == BuildState::Ready
        {
            return Ok(Ready {
                tag: e.tag.clone(),
                tools: e.tools.clone(),
            });
        }
        let lock = self
            .locks
            .lock()
            .unwrap()
            .entry(tag.clone())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone();
        let _guard = lock.lock().await;

        // Someone else may have finished it while we waited.
        if let Some(e) = self.entries.lock().unwrap().get(&spec.name)
            && e.hash == hash
            && e.state == BuildState::Ready
        {
            return Ok(Ready {
                tag: e.tag.clone(),
                tools: e.tools.clone(),
            });
        }
        let result = self.obtain(spec, &tag, &hash).await;
        match result {
            Ok(()) => {
                let tools = self.probe(&tag).await;
                self.finish(
                    &spec.name,
                    &hash,
                    &tag,
                    BuildState::Ready,
                    None,
                    tools.clone(),
                );
                Ok(Ready { tag, tools })
            }
            Err(e) => {
                let msg = format!("{e:#}");
                self.finish(
                    &spec.name,
                    &hash,
                    &tag,
                    BuildState::Failed,
                    Some(tail(&msg, KEEP_LINES)),
                    None,
                );
                Err(e)
            }
        }
    }

    async fn obtain(&self, spec: &SandboxSpec, tag: &str, hash: &str) -> Result<()> {
        // A rebuild of a ready-made image pulls it again even when it is local.
        let force_pull = spec.image.is_some() && spec.rebuild > 0;
        if !force_pull && self.exists(tag).await {
            return Ok(());
        }
        self.start(&spec.name, hash, tag);
        let _permit = self.builds.acquire().await?;
        let log = self.log_path(hash);
        if let Some(image) = &spec.image {
            tracing::info!(sandbox = %spec.name, %image, "pulling image");
            return attempt(
                Some(&spec.name),
                image,
                self.docker(&["pull", image], &log, |line| {
                    self.note_line(&spec.name, hash, line)
                }),
            )
            .await
            .with_context(|| format!("образа {image} нет на воркере, и скачать его не вышло"));
        }
        let base = self.base_tag();
        if !self.exists(&base).await {
            tracing::info!(image = %base, "building base agent image");
            let dir = self.context(
                "base",
                &[
                    ("Dockerfile", BASE_DOCKERFILE),
                    ("opencode.json", BASE_OPENCODE_JSON),
                    ("ui-check", BASE_UI_CHECK),
                ],
            )?;
            let base_log = self.log_path(&format!("base-{}", self.base_hash));
            attempt(
                None,
                &base,
                self.build(&base, &dir, true, &base_log, |line| {
                    self.note_line(&spec.name, hash, line)
                }),
            )
            .await
            .context("сборка базового образа агента")?;
        }
        if tag == base {
            return Ok(());
        }
        tracing::info!(sandbox = %spec.name, image = %tag, "building sandbox image");
        let dockerfile = setup_dockerfile(&base, spec.rebuild);
        let dir = self.context(
            hash,
            &[
                ("Dockerfile", &dockerfile),
                ("setup.sh", &spec.setup_script),
            ],
        )?;
        // No --pull here: the base image exists only locally.
        attempt(
            Some(&spec.name),
            tag,
            self.build(tag, &dir, false, &log, |line| {
                self.note_line(&spec.name, hash, line)
            }),
        )
        .await
        .context("скрипт установки")
    }

    /// Where the output of the build identified by `name` is logged, outside
    /// the docker build context: `<workdir>/logs/<name>.log`.
    fn log_path(&self, name: &str) -> PathBuf {
        self.workdir.join("logs").join(format!("{name}.log"))
    }

    /// Recreates the build directory `name` from scratch with `files`.
    fn context(&self, name: &str, files: &[(&str, &str)]) -> Result<PathBuf> {
        let dir = self.workdir.join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir)?;
        for (f, content) in files {
            std::fs::write(dir.join(f), content)?;
        }
        Ok(dir)
    }

    async fn exists(&self, tag: &str) -> bool {
        Command::new(&self.docker)
            .args(["image", "inspect", "--format", "{{.Id}}", tag])
            .stdin(Stdio::null())
            .output()
            .await
            .is_ok_and(|o| o.status.success())
    }

    async fn build(
        &self,
        tag: &str,
        dir: &Path,
        pull: bool,
        log: &Path,
        on_line: impl FnMut(&str),
    ) -> Result<()> {
        let dir = dir.to_string_lossy().to_string();
        let mut args = vec!["build", "--progress=plain"];
        if pull {
            args.push("--pull");
        }
        args.extend(["-t", tag, "--label", "ai-cluster=1", &dir]);
        self.docker(&args, log, on_line).await
    }

    async fn docker(&self, args: &[&str], log: &Path, on_line: impl FnMut(&str)) -> Result<()> {
        let mut cmd = Command::new(&self.docker);
        cmd.args(args);
        let out = match tokio::time::timeout(self.timeout, run_streaming(cmd, log, on_line)).await {
            Ok(r) => r.with_context(|| format!("запуск {}", self.docker))?,
            Err(_) => bail!(
                "docker {} не уложился в {} мин",
                args[0],
                self.timeout.as_secs() / 60
            ),
        };
        if !out.status.success() {
            bail!("docker {} завершился с ошибкой:\n{}", args[0], out.tail);
        }
        Ok(())
    }

    /// Installed tools, for the agent's prompt. Best effort.
    async fn probe(&self, tag: &str) -> Option<String> {
        let run = Command::new(&self.docker)
            .args([
                "run",
                "--rm",
                "--network",
                "none",
                "--entrypoint",
                "sh",
                tag,
                "-c",
                PROBE,
            ])
            .stdin(Stdio::null())
            .output();
        let out = tokio::time::timeout(Duration::from_secs(90), run)
            .await
            .ok()?
            .ok()?;
        let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
        (!text.is_empty()).then_some(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(name: &str, image: Option<&str>, script: &str) -> SandboxSpec {
        SandboxSpec {
            name: name.into(),
            image: image.map(Into::into),
            setup_script: script.into(),
            rebuild: 0,
        }
    }

    /// A fresh log path for one test, in the temp directory.
    fn log_path(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("cluster-images-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir.join("build.log")
    }

    fn sh(script: &str) -> Command {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", script]);
        cmd
    }

    #[test]
    fn rebuild_changes_the_hash_only_when_positive() {
        let im = Images::new("docker", Duration::from_secs(60), Path::new("/tmp"));
        let script = "apt-get install -y cargo";
        let mut s = spec("rust", None, script);
        let (tag0, h0) = im.target(&s);
        let legacy_hash = sha(&[&im.base_hash, script]);
        assert_eq!(h0, legacy_hash);
        assert_eq!(tag0, format!("ai-cluster-sandbox-rust:{legacy_hash}"));
        assert_eq!(im.target(&s), (tag0.clone(), h0.clone()));
        s.rebuild = 1;
        let (tag1, h1) = im.target(&s);
        assert_ne!(h1, h0);
        assert_ne!(tag1, tag0);
        s.rebuild = 2;
        assert_ne!(im.target(&s).1, h1);
        let mut changed = spec("rust", None, "apt-get install -y cargo clippy");
        changed.rebuild = 2;
        assert_ne!(im.target(&changed).1, im.target(&s).1);
    }

    #[test]
    fn rebuild_changes_the_setup_run_instruction() {
        let legacy = setup_dockerfile("base:1", 0);
        assert!(legacy.contains("RUN bash -euo pipefail"));
        let one = setup_dockerfile("base:1", 1);
        let two = setup_dockerfile("base:1", 2);
        assert!(one.contains("rebuild 1"));
        assert_ne!(one, legacy);
        assert_ne!(one, two);
    }

    #[test]
    fn tags_follow_the_spec() {
        let im = Images::new("docker", Duration::from_secs(60), Path::new("/tmp"));
        let (base, _) = im.target(&spec("plain", None, ""));
        assert!(base.starts_with("ai-cluster-agent:base-"));
        let (a, ha) = im.target(&spec("Rust stack", None, "apt-get install -y cargo"));
        let (b, hb) = im.target(&spec("Rust stack", None, "apt-get install -y cargo clippy"));
        assert!(a.starts_with("ai-cluster-sandbox-rust-stack:"));
        assert_ne!(ha, hb);
        assert_ne!(a, b);
        assert_eq!(im.target(&spec("x", Some("my/img:1"), "")).0, "my/img:1");
    }

    #[tokio::test]
    async fn lines_go_to_the_log_and_the_last_ones_stay_in_memory() {
        let log = log_path("lines");
        let mut seen = Vec::new();
        let out = run_streaming(sh("echo a; echo b"), &log, |line| {
            seen.push(line.to_string())
        })
        .await
        .unwrap();
        assert!(out.status.success());
        assert_eq!(seen, ["a", "b"]);
        assert_eq!(out.tail, "a\nb");
        assert_eq!(std::fs::read_to_string(&log).unwrap(), "a\nb\n");
    }

    #[tokio::test]
    async fn a_failed_build_keeps_the_last_lines() {
        let log = log_path("failed");
        let script = format!(
            "i=0; while [ $i -lt {} ]; do i=$((i+1)); echo line-$i; done; echo oops; exit 7",
            KEEP_LINES + 5
        );
        let out = run_streaming(sh(&script), &log, |_| {}).await.unwrap();
        assert_eq!(out.status.code(), Some(7));
        let lines: Vec<&str> = out.tail.lines().collect();
        assert_eq!(lines.len(), KEEP_LINES);
        assert_eq!(lines[0], "line-7");
        assert_eq!(lines[KEEP_LINES - 1], "oops");
        assert_eq!(lines[KEEP_LINES - 2], format!("line-{}", KEEP_LINES + 5));
        let written = std::fs::read_to_string(&log).unwrap();
        assert_eq!(written.lines().count(), KEEP_LINES + 6);
    }

    #[tokio::test]
    async fn a_new_build_truncates_the_log() {
        let log = log_path("truncate");
        run_streaming(sh("echo old; echo older"), &log, |_| {})
            .await
            .unwrap();
        run_streaming(sh("echo new"), &log, |_| {}).await.unwrap();
        assert_eq!(std::fs::read_to_string(&log).unwrap(), "new\n");
    }

    #[tokio::test]
    async fn the_log_grows_while_the_build_runs() {
        let log = log_path("grow");
        let log_clone = log.clone();
        let run = tokio::spawn(async move {
            run_streaming(sh("echo first; sleep 3; echo second"), &log_clone, |_| {}).await
        });
        let mut early = String::new();
        for _ in 0..30 {
            tokio::time::sleep(Duration::from_millis(50)).await;
            if let Ok(text) = std::fs::read_to_string(&log)
                && text.contains("first")
            {
                early = text;
                break;
            }
        }
        assert_eq!(early, "first\n");
        let out = run.await.unwrap().unwrap();
        assert!(out.status.success());
        assert_eq!(out.tail, "first\nsecond");
        assert_eq!(std::fs::read_to_string(&log).unwrap(), "first\nsecond\n");
    }
}
