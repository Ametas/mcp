mod agent_output;
mod config;
mod images;
mod llm;
mod memory;
mod repo_tools;
mod runner;
mod slots;

use std::collections::HashMap;
use std::io::Read;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use cluster_protocol::{
    Assignment, ClaimRequest, Heartbeat, HeartbeatResponse, ReviewAssignment, RunningTask,
    WorkerRole,
};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;
use tracing_subscriber::EnvFilter;

use crate::agent_output::ActivityTracker;
use crate::config::{Config, Secrets};
use crate::memory::MemoryTracker;
use crate::runner::Runner;
use crate::slots::SlotPool;

type Running = (
    i32,
    CancellationToken,
    Arc<Mutex<ActivityTracker>>,
    Option<Arc<MemoryTracker>>,
);

enum Work {
    Code(Assignment),
    Review(ReviewAssignment),
}

struct Worker {
    cfg: Config,
    secrets: Secrets,
    http: reqwest::Client,
    /// task id → (attempt, cancel token, live activity)
    running: Mutex<HashMap<i64, Running>>,
    shutdown: CancellationToken,
    images: Arc<images::Images>,
    /// Random id of this process: two processes with one name are told apart by it.
    instance: String,
    refusal: RefusalTracker,
    /// Set once the master accepted this process's first heartbeat; until then
    /// it must neither remove leftover containers nor claim tasks.
    accepted: tokio::sync::Notify,
    accepted_flag: AtomicBool,
    /// Slot indices for coder runs' persistent build directories.
    slot_pool: SlotPool,
}

/// Remembers that the master refused this process because another live worker
/// uses the same name.
#[derive(Default)]
pub(crate) struct RefusalTracker {
    refused: AtomicBool,
    last_log: Mutex<Option<Instant>>,
}

impl RefusalTracker {
    pub(crate) fn refused(&self) -> bool {
        self.refused.load(Ordering::Relaxed)
    }

    /// Marks this process refused, logging the reason at most once a minute.
    pub(crate) fn note(&self, worker: &str) {
        self.refused.store(true, Ordering::Relaxed);
        let mut last = self.last_log.lock().unwrap();
        let now = Instant::now();
        if last.is_none_or(|t| now.duration_since(t) >= Duration::from_secs(60)) {
            tracing::error!(
                "another worker named {} is running; this one is refused, fix `name` in worker.toml",
                worker
            );
            *last = Some(now);
        }
    }

    pub(crate) fn clear(&self) {
        self.refused.store(false, Ordering::Relaxed);
    }
}

/// 16 random bytes from `/dev/urandom`, hex-encoded.
fn new_instance() -> Result<String> {
    let mut buf = [0u8; 16];
    std::fs::File::open("/dev/urandom")
        .context("opening /dev/urandom")?
        .read_exact(&mut buf)
        .context("reading /dev/urandom")?;
    Ok(hex::encode(buf))
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .init();
    let path = std::env::args()
        .nth(1)
        .or_else(|| std::env::var("CLUSTER_CONFIG").ok())
        .unwrap_or_else(|| "/etc/ai-cluster/worker.toml".into());
    let cfg = Config::load(&PathBuf::from(&path))?;
    if cfg.role == WorkerRole::Reviewer && cfg.agent.isolation != config::Isolation::Docker {
        bail!("reviewer workers require Docker isolation");
    }
    let secrets = Secrets::from_env()?;
    let instance = new_instance()?;
    std::fs::create_dir_all(&cfg.workspace_dir)
        .with_context(|| format!("creating {}", cfg.workspace_dir.display()))?;

    let slot_pool = SlotPool::new(cfg.slots);
    let w = Arc::new(Worker {
        http: reqwest::Client::builder()
            .user_agent(concat!("ai-cluster-worker/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(Duration::from_secs(10))
            .build()?,
        images: Arc::new(images::Images::new(
            &cfg.agent.docker,
            Duration::from_secs(cfg.agent.build_timeout_min * 60),
            &cfg.workspace_dir,
        )),
        cfg,
        secrets,
        running: Mutex::new(HashMap::new()),
        shutdown: CancellationToken::new(),
        instance,
        refusal: RefusalTracker::default(),
        accepted: tokio::sync::Notify::new(),
        accepted_flag: AtomicBool::new(false),
        slot_pool,
    });
    tracing::info!(name = %w.cfg.name, instance = %w.instance, master = %w.cfg.master_url, slots = w.cfg.slots, "cluster-worker started");

    tokio::spawn(heartbeat_loop(w.clone()));
    tokio::spawn(memory_loop(w.clone()));
    let claims = tokio::spawn(claim_loop(w.clone()));

    tokio::signal::ctrl_c().await?;
    tracing::info!("shutting down: stopping agents, the master will re-queue their tasks");
    w.shutdown.cancel();
    claims.abort();
    // Give runs a moment to kill their containers.
    for _ in 0..30 {
        if w.running.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    Ok(())
}

impl Worker {
    fn url(&self, path: &str) -> String {
        format!(
            "{}/api/worker/{path}",
            self.cfg.master_url.trim_end_matches('/')
        )
    }

    fn post(&self, path: &str) -> reqwest::RequestBuilder {
        self.http
            .post(self.url(path))
            .bearer_auth(&self.secrets.worker_token)
    }

    async fn heartbeat(&self) -> Result<()> {
        // Only read the samples the background memory loop recorded: the
        // heartbeat must never wait on Docker.
        let tracked: Vec<(i64, i32, Option<Arc<MemoryTracker>>)> = self
            .running
            .lock()
            .unwrap()
            .iter()
            .map(|(id, (attempt, _, _, memory))| (*id, *attempt, memory.clone()))
            .collect();
        let mut running: Vec<RunningTask> = Vec::with_capacity(tracked.len());
        for (id, attempt, memory) in tracked {
            let sample = memory.as_ref().map(|m| m.sample()).unwrap_or_default();
            let mut activity = {
                let running = self.running.lock().unwrap();
                running
                    .get(&id)
                    .map(|(_, _, a, _)| a.lock().unwrap().snapshot())
                    .unwrap_or_default()
            };
            activity.memory_used_mb = sample.current_mb;
            activity.memory_peak_mb = sample.peak_mb;
            running.push(RunningTask {
                task_id: id,
                attempt,
                // Reviews report progress too; the master shows it on the pre-review.
                activity: Some(activity),
            });
        }
        let hb = Heartbeat {
            worker: self.cfg.name.clone(),
            role: self.cfg.role,
            instance: self.instance.clone(),
            version: env!("CARGO_PKG_VERSION").into(),
            slots_total: self.cfg.slots,
            running,
            builds: self.images.statuses(),
            memory_capacity_mb: memory_total_mb().map(|t| t.saturating_sub(self.cfg.reserve_mb)),
            default_memory_mb: Some(self.cfg.agent.memory_mb),
        };
        let resp = self
            .post("heartbeat")
            .timeout(Duration::from_secs(10))
            .json(&hb)
            .send()
            .await?;
        if resp.status() == reqwest::StatusCode::CONFLICT {
            self.refusal.note(&self.cfg.name);
            return Ok(());
        }
        if !resp.status().is_success() {
            bail!("heartbeat: HTTP {}", resp.status());
        }
        self.refusal.clear();
        self.accepted_flag.store(true, Ordering::Release);
        self.accepted.notify_waiters();
        let r: HeartbeatResponse = resp.json().await?;
        {
            let running = self.running.lock().unwrap();
            for id in &r.cancel {
                if let Some((attempt, token, _, _)) = running.get(id)
                    && hb
                        .running
                        .iter()
                        .any(|run| run.task_id == *id && run.attempt == *attempt)
                {
                    tracing::warn!(task = id, "master says stop");
                    token.cancel();
                }
            }
        }
        if self.cfg.agent.prebuild && self.cfg.agent.isolation == config::Isolation::Docker {
            self.images.prebuild(r.sandboxes);
        }
        Ok(())
    }

    /// Long-poll for work. `Ok(None)`: nothing to do right now.
    async fn claim(&self) -> Result<Option<Work>> {
        let resp = self
            .post("claim")
            .timeout(Duration::from_secs(60))
            .json(&ClaimRequest {
                worker: self.cfg.name.clone(),
                role: self.cfg.role,
                instance: self.instance.clone(),
                answers: true,
                builtin: false,
            })
            .send()
            .await?;
        match resp.status() {
            reqwest::StatusCode::NO_CONTENT => Ok(None),
            reqwest::StatusCode::CONFLICT => {
                self.refusal.note(&self.cfg.name);
                Ok(None)
            }
            s if s.is_success() => Ok(Some(match self.cfg.role {
                WorkerRole::Coder => Work::Code(resp.json().await?),
                WorkerRole::Reviewer => Work::Review(resp.json().await?),
            })),
            s => bail!("claim: HTTP {s}: {}", resp.text().await.unwrap_or_default()),
        }
    }

    /// Reports are the result of minutes of agent work: retry for a while.
    async fn send_report(&self, route: &str, id: i64, report: &(impl serde::Serialize + Sync)) {
        let mut delay = Duration::from_secs(2);
        for attempt in 1..=12 {
            let res = self
                .post(route)
                .timeout(Duration::from_secs(60))
                .json(report)
                .send()
                .await;
            match res {
                Ok(r) if r.status().is_success() => return,
                Ok(r) => tracing::warn!(job = id, "report attempt {attempt}: HTTP {}", r.status()),
                Err(e) => tracing::warn!(job = id, "report attempt {attempt}: {e}"),
            }
            tokio::time::sleep(delay).await;
            delay = (delay * 2).min(Duration::from_secs(60));
        }
        tracing::error!(
            job = id,
            "giving up on report; the master will re-queue the task"
        );
    }
}

/// The server's RAM in MiB, from /proc/meminfo.
fn memory_total_mb() -> Option<u64> {
    let info = std::fs::read_to_string("/proc/meminfo").ok()?;
    parse_mem_total(&info)
}

fn parse_mem_total(info: &str) -> Option<u64> {
    let line = info.lines().find(|l| l.starts_with("MemTotal:"))?;
    let kb: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kb / 1024)
}

async fn heartbeat_loop(w: Arc<Worker>) {
    let mut tick = tokio::time::interval(Duration::from_secs(w.cfg.heartbeat_sec));
    loop {
        tokio::select! {
            _ = w.shutdown.cancelled() => return,
            _ = tick.tick() => {}
        }
        if let Err(e) = w.heartbeat().await {
            tracing::warn!("heartbeat failed: {e:#}");
        }
    }
}

/// Samples the memory of all running agent containers in the background, in
/// one `docker stats` call per round, so the heartbeat never blocks on Docker.
async fn memory_loop(w: Arc<Worker>) {
    if w.cfg.agent.isolation != config::Isolation::Docker {
        return;
    }
    let mut tick = tokio::time::interval(Duration::from_secs(10));
    loop {
        tokio::select! {
            _ = w.shutdown.cancelled() => return,
            _ = tick.tick() => {}
        }
        let trackers: Vec<Arc<MemoryTracker>> = w
            .running
            .lock()
            .unwrap()
            .values()
            .filter_map(|(_, _, _, m)| m.clone())
            .collect();
        let _ = memory::sample_once(&w.cfg.agent.docker, &trackers, Duration::from_secs(8)).await;
    }
}

/// Removes containers left over by a previous process with this worker name
/// (crash, `kill -9`, OOM, reboot): every container gets the label
/// `ai-cluster-worker=<name>`. The master refuses two live processes with one
/// name, so none of these can be another running worker's.
pub(crate) async fn cleanup_containers(cfg: &Config) {
    if cfg.agent.isolation != config::Isolation::Docker {
        return;
    }
    let docker = &cfg.agent.docker;
    let filter = format!("label=ai-cluster-worker={}", cfg.name);
    let out = match tokio::time::timeout(
        Duration::from_secs(15),
        tokio::process::Command::new(docker)
            .args(["ps", "-a", "-q", "--filter", &filter])
            .output(),
    )
    .await
    {
        Ok(Ok(o)) if o.status.success() => o,
        _ => return,
    };
    let ids: Vec<String> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(String::from)
        .collect();
    if ids.is_empty() {
        return;
    }
    let mut cmd = tokio::process::Command::new(docker);
    cmd.args(["rm", "-f"])
        .args(&ids)
        .stdin(std::process::Stdio::null());
    let _ = tokio::time::timeout(Duration::from_secs(60), cmd.output()).await;
    tracing::info!(count = ids.len(), worker = %cfg.name, "removed leftover containers");
}

async fn claim_loop(w: Arc<Worker>) {
    // Wait until the master accepted a heartbeat from this process before
    // touching Docker: a second process with the same name would otherwise
    // `docker rm -f` the live worker's containers before being refused (409).
    // While refused, `accepted` is never set, so it neither cleans up nor claims.
    while !w.accepted_flag.load(Ordering::Acquire) {
        let notified = w.accepted.notified();
        if w.accepted_flag.load(Ordering::Acquire) {
            break;
        }
        tokio::select! {
            _ = w.shutdown.cancelled() => return,
            _ = notified => {}
        }
    }
    cleanup_containers(&w.cfg).await;
    let slots = Arc::new(Semaphore::new(w.cfg.slots as usize));
    let mut backoff = Duration::from_secs(1);
    loop {
        // Refused: another live process owns this name. Keep heartbeating and
        // wait until a heartbeat is accepted again.
        if w.refusal.refused() {
            tokio::select! {
                _ = w.shutdown.cancelled() => return,
                _ = tokio::time::sleep(Duration::from_secs(1)) => {}
            }
            continue;
        }
        let permit = slots
            .clone()
            .acquire_owned()
            .await
            .expect("semaphore closed");
        match w.claim().await {
            Ok(Some(a)) => {
                backoff = Duration::from_secs(1);
                let w = w.clone();
                tokio::spawn(async move {
                    execute(&w, a).await;
                    drop(permit);
                });
            }
            Ok(None) => drop(permit),
            Err(e) => {
                drop(permit);
                tracing::warn!("claim failed: {e:#}; retrying in {backoff:?}");
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(Duration::from_secs(30));
            }
        }
    }
}

async fn execute(w: &Worker, work: Work) {
    let (id, a) = match &work {
        Work::Code(a) => (a.task_id, a),
        Work::Review(r) => (r.review_id, &r.run),
    };
    let cancel = CancellationToken::new();
    let activity = Arc::new(Mutex::new(ActivityTracker::new()));
    let memory = (w.cfg.agent.isolation == config::Isolation::Docker)
        .then(|| Arc::new(MemoryTracker::new()));
    w.running.lock().unwrap().insert(
        id,
        (a.attempt, cancel.clone(), activity.clone(), memory.clone()),
    );
    tracing::info!(task = a.task_id, attempt = a.attempt, iteration = a.iteration, title = %a.title, "task claimed");
    // Held for the whole coder run; Drop returns the slot on error, cancel or panic.
    let slot = match &work {
        Work::Code(_) if w.cfg.role == WorkerRole::Coder => Some(w.slot_pool.acquire()),
        _ => None,
    };
    let slot_index = slot.as_ref().map(|s| s.index());
    let runner = Runner {
        cfg: &w.cfg,
        secrets: &w.secrets,
        http: &w.http,
        instance: &w.instance,
        refusal: &w.refusal,
        a,
        cancel,
        shutdown: w.shutdown.clone(),
        usage: Default::default(),
        activity,
        token_stats: Default::default(),
        memory,
        images: &w.images,
        slot: slot_index,
    };
    match &work {
        Work::Code(_) => {
            if let Some(report) = runner.run().await {
                tracing::info!(task = a.task_id, outcome = ?report.outcome, secs = report.duration_sec, "task done");
                w.send_report("report", id, &report).await;
            }
        }
        Work::Review(r) => {
            if let Some(report) = runner.run_review(r).await {
                w.send_report("review-report", id, &report).await;
            }
        }
    }
    let mut running = w.running.lock().unwrap();
    // A different slot may already have claimed a retry of this review.
    if running.get(&id).is_some_and(|r| r.0 == a.attempt) {
        running.remove(&id);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn mem_total() {
        let info = "MemTotal:        8131468 kB\nMemFree:          123 kB\n";
        assert_eq!(super::parse_mem_total(info), Some(7940));
        assert_eq!(super::parse_mem_total("nothing"), None);
    }
}
