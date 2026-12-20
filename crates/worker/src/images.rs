//! Sandbox images: built automatically and cached, like cloud environments.
//!
//! The base agent image (OpenCode + common tools) is compiled into this binary
//! (`docker/agent`). A sandbox without a ready-made image becomes
//! `FROM <base>` + its setup script. Tags carry a hash of what they were built
//! from, so a changed script (or a new base) means a new image, and an
//! unchanged one is reused. After a build the image is probed for installed
//! tools; that list goes into the agent's prompt.

use std::collections::HashMap;
use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use cluster_protocol::{BuildState, BuildStatus, SandboxSpec};
use sha2::{Digest, Sha256};
use tokio::process::Command;

const BASE_DOCKERFILE: &str = include_str!("../../../docker/agent/Dockerfile");
const BASE_OPENCODE_JSON: &str = include_str!("../../../docker/agent/opencode.json");

/// Prints `name: version` for common tools present in the image.
const PROBE: &str = r#"for t in git node npm pnpm yarn bun python3 pip3 uv go rustc cargo java mvn gradle dotnet php composer ruby gcc g++ make cmake psql sqlite3 docker; do
  command -v "$t" >/dev/null 2>&1 || continue
  case "$t" in
    go) v=$(go version 2>&1) ;;
    *) v=$("$t" --version 2>&1 | head -n 1) ;;
  esac
  echo "$t: $v"
done"#;

#[derive(Clone)]
struct Entry {
    hash: String,
    tag: String,
    state: BuildState,
    error: Option<String>,
    tools: Option<String>,
}

pub struct Images {
    docker: String,
    timeout: Duration,
    workdir: std::path::PathBuf,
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

fn tail(s: &str, lines: usize) -> String {
    let v: Vec<&str> = s.lines().collect();
    v[v.len().saturating_sub(lines)..].join("\n")
}

impl Images {
    pub fn new(docker: &str, timeout: Duration, workdir: &Path) -> Self {
        Self {
            docker: docker.to_string(),
            timeout,
            workdir: workdir.join(".images"),
            base_hash: sha(&[BASE_DOCKERFILE, BASE_OPENCODE_JSON]),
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
        match &spec.image {
            Some(image) => (image.clone(), sha(&["image", image])),
            None if spec.setup_script.trim().is_empty() => {
                (self.base_tag(), self.base_hash.clone())
            }
            None => {
                let hash = sha(&[&self.base_hash, &spec.setup_script]);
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

    fn set(
        &self,
        name: &str,
        hash: &str,
        tag: &str,
        state: BuildState,
        error: Option<String>,
        tools: Option<String>,
    ) {
        self.entries.lock().unwrap().insert(
            name.to_string(),
            Entry {
                hash: hash.into(),
                tag: tag.into(),
                state,
                error,
                tools,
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
                self.set(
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
                self.set(
                    &spec.name,
                    &hash,
                    &tag,
                    BuildState::Failed,
                    Some(tail(&msg, 30)),
                    None,
                );
                Err(e)
            }
        }
    }

    async fn obtain(&self, spec: &SandboxSpec, tag: &str, hash: &str) -> Result<()> {
        if self.exists(tag).await {
            return Ok(());
        }
        self.set(&spec.name, hash, tag, BuildState::Building, None, None);
        let _permit = self.builds.acquire().await?;
        if let Some(image) = &spec.image {
            tracing::info!(sandbox = %spec.name, %image, "pulling image");
            return self
                .docker(&["pull", image], self.timeout)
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
                ],
            )?;
            self.build(&base, &dir, true)
                .await
                .context("сборка базового образа агента")?;
        }
        if tag == base {
            return Ok(());
        }
        tracing::info!(sandbox = %spec.name, image = %tag, "building sandbox image");
        let dockerfile = format!(
            "FROM {base}\nUSER root\nCOPY setup.sh /tmp/ai-cluster-setup.sh\n\
             RUN bash -euo pipefail /tmp/ai-cluster-setup.sh && rm -f /tmp/ai-cluster-setup.sh\n\
             WORKDIR /workspace\n"
        );
        let dir = self.context(
            hash,
            &[
                ("Dockerfile", &dockerfile),
                ("setup.sh", &spec.setup_script),
            ],
        )?;
        // No --pull here: the base image exists only locally.
        self.build(tag, &dir, false)
            .await
            .context("скрипт установки")
    }

    fn context(&self, name: &str, files: &[(&str, &str)]) -> Result<std::path::PathBuf> {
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

    async fn build(&self, tag: &str, dir: &Path, pull: bool) -> Result<()> {
        let dir = dir.to_string_lossy().to_string();
        let mut args = vec!["build"];
        if pull {
            args.push("--pull");
        }
        args.extend(["-t", tag, "--label", "ai-cluster=1", &dir]);
        self.docker(&args, self.timeout).await
    }

    async fn docker(&self, args: &[&str], timeout: Duration) -> Result<()> {
        let child = Command::new(&self.docker)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .output();
        let out = match tokio::time::timeout(timeout, child).await {
            Ok(r) => r.with_context(|| format!("запуск {}", self.docker))?,
            Err(_) => bail!(
                "docker {} не уложился в {} мин",
                args[0],
                timeout.as_secs() / 60
            ),
        };
        if !out.status.success() {
            let mut log = String::from_utf8_lossy(&out.stdout).to_string();
            log.push_str(&String::from_utf8_lossy(&out.stderr));
            bail!(
                "docker {} завершился с ошибкой:\n{}",
                args[0],
                tail(&log, 40)
            );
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
        }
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
}
