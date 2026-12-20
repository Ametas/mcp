# Задачи для агентов

Готовые постановки для `submit_task` (репозиторий `Ametas/mcp`, песочница `rust`).
Ставить **по одной**: обе задачи меняют одни и те же файлы воркера и протокола, а
доработка агента продолжает старую ветку без rebase на свежий `main`, так что вторая,
поставленная параллельно, после мержа первой получит конфликт.

Общая проверка для обеих:

```
cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test --workspace
```

---

## 1. Общий кэш зависимостей для агентов

**title:** Persistent dependency caches for agent containers

**spec:**

Every agent run gets a fresh HOME (`/workspace/.cluster/home`), so cargo, npm and pip
download all dependencies again on every task. Add per-worker persistent caches shared by
all runs on that worker.

- Worker config (`crates/worker/src/config.rs`, `[agent]` section): new optional table
  `caches`, mapping a cache name to the environment variable that points a tool at its
  cache directory. Default when absent:
  `{ cargo = "CARGO_HOME", npm = "npm_config_cache", pip = "PIP_CACHE_DIR" }`.
  An empty table disables caching.
- For each cache the worker creates `<workspace_dir>/.cache/<name>` on the host (owned by
  the worker user, created before the run).
- Docker isolation (`crates/worker/src/runner.rs`, `exec`): mount each cache dir at
  `/cache/<name>` and set its env var to that path, for both the agent run and the verify
  run. Do not mount anything under `/workspace`: `.cluster/` is deleted from the host after
  the agent run, and docker-created mount points there would be owned by root.
- `isolation = "none"`: set the env vars to the host cache dirs directly.
- Document the option in `deploy/worker/worker.toml` (commented example) and add a short
  note to the sandboxes section of `docs/INSTALL.md` (caches are per worker and shared by
  all tasks and repositories on it).

**acceptance:**

- With the default config, the docker command line of both the agent run and the verify run
  contains `-v <workspace_dir>/.cache/cargo:/cache/cargo` and `-e CARGO_HOME=/cache/cargo`
  (same for npm and pip).
- With `caches = {}` no cache mounts or variables are added.
- Unit test for building the cache arguments from the config (no Docker needed).
- No changes outside the worker crate, the worker example config and the docs.

**verify_cmd:** the common check above.

---

## 2. Защита от двух воркеров с одним именем

**title:** Detect two live workers using the same name

**spec:**

Two worker processes started with the same `name` currently look like one worker to the
master: their heartbeats overwrite each other and both claim tasks. Detect this and refuse
the second process, without flagging a normal restart.

- Worker (`crates/worker/src/main.rs`): generate a random `instance` id at startup
  (16 random bytes from `/dev/urandom`, hex). Send it in `Heartbeat`, `ClaimRequest` and
  `GitTokenRequest` (`crates/protocol/src/lib.rs`; `#[serde(default)]` so old workers
  still deserialize).
- Master (`crates/master/`): new migration adding to `workers`: `instance TEXT`,
  `previous_instance TEXT`, `rejected_instance TEXT`, `conflict_at TIMESTAMPTZ`.
  On a heartbeat from instance X for a name whose current instance is C:
  - X == C: normal heartbeat;
  - X == `rejected_instance`: refused (see below);
  - C is empty or was not seen for `worker_offline_sec` (a restart, or C is gone):
    X becomes current, C goes to `previous_instance`;
  - X == `previous_instance` while C is alive: two processes are running. X was there
    first, so it is restored as current, and C (the newcomer) becomes `rejected_instance`,
    `conflict_at = now()`;
  - otherwise (a new X while C is alive, e.g. a quick restart): X becomes current, C goes
    to `previous_instance`. If C shows up again, the previous rule catches it.
  A rejected instance gets HTTP 409 with a clear message on heartbeat, claim and git-token,
  and its heartbeat must not extend leases (its running tasks get re-queued by the reaper).
- Worker: on 409 log an error once per minute ("another worker named X is running; this one
  is refused, fix `name` in worker.toml") and stop claiming tasks; keep heartbeating so it
  recovers by itself once the other process is gone.
- Admin (`crates/master/static/index.html`, overview in `admin.rs`): a worker with a
  conflict in the last `worker_offline_sec` shows a red "конфликт имён" badge.
- `cluster_status` (MCP) shows the same.

**acceptance:**

- A restart (new instance after the old one stopped heartbeating) is never reported as a conflict.
- Two processes heartbeating alternately with the same name: the one started later is refused
  with 409 within two heartbeats, the first one keeps working and keeps its running tasks.
- Tests for the instance-selection logic as a pure function (no database needed).
- Old workers without `instance` in their requests keep working.

**verify_cmd:** the common check above.

---

## Потом

- Доработка поверх свежего `main`: перед новой итерацией агента воркер делает rebase (или
  merge) ветки задачи на базовую ветку, чтобы PR не устаревал.
