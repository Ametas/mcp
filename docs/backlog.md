# Задачи для агентов

Готовые постановки для `submit_task` (репозиторий `Ametas/mcp`, песочница `rust`).
Ставить **по одной**: задачи меняют одни и те же файлы воркера и протокола, а
доработка агента продолжает старую ветку без rebase на свежий `main`, так что вторая,
поставленная параллельно, после мержа первой получит конфликт.

Общая проверка для всех:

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
- Master (`crates/master/`): new migration `crates/master/migrations/0010_worker_instances.sql` adding to `workers`: `instance TEXT`,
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

## 3. Живой лог сборки песочниц

**title:** Live build logs and progress for sandbox images

**spec:**

While a sandbox image builds, nothing shows what is going on: the worker collects the whole
`docker build` output and keeps only its tail, and only when the build fails. Successful
builds are not logged at all. Make builds observable on the worker and in the admin.

- Worker (`crates/worker/src/images.rs`, `Images::docker` and its callers):
  - stream stdout and stderr of `docker build` / `docker pull` line by line into
    `<workspace_dir>/.images/<hash>/build.log` (base image: `.images/base/build.log`),
    truncating the file when a new build of that hash starts, so `tail -f` works during the build;
  - keep the last line of output in memory for the status (below), and the last 40 lines
    for the error on failure (as now);
  - log to the journal when a build starts (already), finishes (`image ready`, with duration
    in seconds) and fails (with duration), for both the base image and sandbox images;
  - keep the timeout and kill-on-timeout behaviour.
- Protocol (`crates/protocol/src/lib.rs`, `BuildStatus`): add `#[serde(default)]`
  `started_at_unix: Option<u64>` (set while building), `duration_sec: Option<u64>` (set when
  ready or failed) and `last_line: Option<String>` (while building). Old masters/workers must
  still deserialize.
- Master: store the new fields in `sandbox_builds` (new migration
  `crates/master/migrations/0011_build_progress.sql`), include them in
  `/api/overview` builds.
- Admin (`crates/master/static/index.html`, `buildCell`): while building, show elapsed time
  (e.g. `⏳ worker-01 · 3 мин`) and the last line as the tooltip; when ready or failed, show the
  build duration in the tooltip next to the tools or the error.
- Document in `docs/INSTALL.md` (sandboxes section, and the troubleshooting table) where the
  log is: `tail -f <workspace_dir>/.images/<hash>/build.log`; the hash is the part after `:` in
  the image tag, also visible in `journalctl -u cluster-worker`.

**acceptance:**

- During a build, `build.log` grows line by line (not only at the end).
- The journal has a start line and a finish line with duration for every build, successful or not.
- The admin shows elapsed time for a running build and duration after it finishes.
- Unit test for the line handling (writing to the log file and keeping the last line /
  last N lines) without Docker, e.g. by streaming from a fake process such as `sh -c 'echo a; echo b'`.

**verify_cmd:** the common check above.

---

## 4. Живой прогресс агента

**title:** Live progress of running agents in get_task, cluster_status and the admin

**spec:**

While an agent runs, the cluster knows nothing about it until the final report: to see
whether it works or hangs one has to log into the worker and read `docker logs`. Send a
short live view of each run to the master.

- Worker (`crates/worker/src/runner.rs`, `pump_events`, and `crates/worker/src/main.rs`):
  per running task keep a small activity record, updated from the agent's event stream:
  the last rendered log line (tool call or text), the time of the last event, the number of
  `step_finish` events so far and the tokens so far (sum, as in `Usage`), plus the last ~30
  rendered lines. Rendered lines are what a person watching the agent wants to see:
  `▸ <tool> <title or command or file>` for tool calls (with `✗ <error>` when a tool fails),
  `💬 <text>` for the model's messages, and `💭 <reasoning>` for its reasoning — OpenCode emits
  `{"type":"reasoning","part":{"text":...}}` events, which `agent_output::opencode_line` currently
  drops; render them, cut to the first ~200 characters of each block. The same rendering is
  used for the final `agent_log_tail`. Also record the phase: `building image`, `cloning`, `agent`, `verify`,
  `pushing`.
- Protocol (`crates/protocol/src/lib.rs`): `RunningTask` gets
  `#[serde(default)] activity: Option<Activity>` with `phase`, `last_line`,
  `last_event_unix`, `steps`, `tokens`, `tail: Vec<String>` (at most 30 lines, each cut to
  300 chars). Sent with every heartbeat.
- Master: store it per task (new migration `crates/master/migrations/0009_task_activity.sql`:
  an `activity` JSONB column on `tasks`, cleared
  when the task leaves `running`). The heartbeat already knows which tasks the worker runs.
- `get_task` (MCP) for a running task: a "Сейчас" block — phase, last line, steps, tokens,
  and how long ago the last event was; with `include_log: true` also the tail.
  `cluster_status` and `list_tasks`: for running tasks append `· <phase> · шаг N · <seconds> с назад`.
- Stall warning: if a running task had no agent event for more than `stall_warn_min`
  (master config, default 10), `get_task`, `cluster_status` and the admin say
  "нет активности N мин" so the orchestrator can cancel it.
- Admin (`crates/master/static/index.html`): for running tasks show phase and last line under
  the title; the full tail in a tooltip.

**acceptance:**

- During a run, `get_task` shows the agent's latest action and step count, updated within one
  heartbeat interval.
- A run whose agent has been silent longer than `stall_warn_min` is marked as stalled in
  `get_task`, `cluster_status` and the admin.
- When the task finishes, the activity is cleared and the normal report is shown.
- Old workers without `activity` keep working (no live view for them).
- Unit tests for the activity record (updating from events, tail length and line cuts).

**verify_cmd:** the common check above.

---

## 5. Не ставить плагин OpenCode на каждом запуске

**title:** Pre-install OpenCode's config-dir dependencies in the base agent image

**spec:**

The worker gives every agent run a fresh HOME (`/workspace/.cluster/home`). On start in a
fresh HOME, OpenCode 1.19.6 runs an npm install of `@opencode-ai/plugin` (about 64 MB with
dependencies) into `~/.config/opencode`, on every run: slower starts, npm traffic, and a
dependency on the npm registry being reachable. Make agent runs start without it.

- Find out (inside the sandbox, `opencode` is installed) what triggers the install and what
  avoids it: candidates are the `OPENCODE_CONFIG_DIR` environment variable pointing at a
  directory prepared in the image, `OPENCODE_DISABLE_DEFAULT_PLUGINS`, or pre-populating
  `~/.config/opencode` from the image. Test with `HOME=$(mktemp -d)` and watch whether
  `~/.config/opencode/node_modules` appears and how long the start takes
  (`opencode run --print-logs ...` with a model that cannot be reached is enough to see the
  start-up; no real model is needed).
- Apply the working approach: `docker/agent/Dockerfile` prepares what is needed at image build
  time (readable by any uid: the agent runs as the worker's uid), and the worker
  (`crates/worker/src/runner.rs`, the agent run only) sets the environment it needs.
- Keep the security properties: the agent must not be able to change anything that the next
  run on the worker would load (a directory shared between runs must be read-only to the agent).
- Document the finding in a short comment in the Dockerfile.

**acceptance:**

- In a fresh HOME the agent starts without an npm install (no `node_modules` created under the
  run's HOME), shown by the commands you ran, quoted in your report.
- Nothing the agent can write survives into the next run.

**verify_cmd:** the common check above.

---

## 6. Подтягивать свежий main перед доработкой

**title:** Bring the task branch up to date with its base branch before each revision

**spec:**

A revision (iteration 2+, `Assignment.branch_exists == true`) continues the task branch from
where it was. If the base branch moved meanwhile (other tasks merged), the PR ends up with
merge conflicts and `merge_task` fails; today the orchestrator has to ask the agent by hand to
merge the base. Do it automatically.

- Worker (`crates/worker/src/runner.rs`, `run_inner`, after checking out an existing task
  branch, before the agent starts): run host git (the existing `Git` helper, hooks disabled)
  `merge --no-edit origin/<base_branch>` with the configured author.
  - Clean merge (or already up to date): the merge commit stays on the branch; continue.
  - Conflicts: `merge --abort`, collect the conflicting paths (from `git status --porcelain`
    during the merge, or `git diff --name-only --diff-filter=U`), and append a section to the
    prompt the agent receives (like the "Installed in this sandbox" section):
    "## The base branch moved" — the base branch `<base>` has new commits that conflict with
    this branch in: `<files>`; start by running `git merge origin/<base>`, resolve the
    conflicts keeping the intent of both sides, commit the merge, then continue with the task.
- Report (`crates/protocol/src/lib.rs`, `Report`): `#[serde(default)] base_sync: Option<String>`
  — `"up to date"`, `"merged"` or `"conflicts: a.rs, b.rs"`. The master shows it in `get_task`
  (`crates/master/src/service.rs::report_markdown`, one line) — no migration needed, the report
  is stored as JSON.
- First iterations (new branch from `origin/<base>`) are unchanged.
- The diff in the report is computed against the merge base with `origin/<base>` as now, so
  after a sync it shows only the task's own changes.

**acceptance:**

- Integration tests with real git in a temporary directory (git is available in the sandbox):
  a bare "remote", a base branch and a task branch; (1) base moved without conflicts → the
  sync produces a merge commit and reports `merged`; (2) conflicting change → the sync aborts,
  the working tree is clean and the conflicting file is reported; (3) nothing new → `up to date`.
- The prompt section is added only in the conflict case (unit test for building it).
- `get_task` shows the sync result for revisions.

**verify_cmd:** the common check above.

---

## 7. Память агентов: реальное потребление и откуда берётся лимит

Замечено: в админке «память агентов» на воркере никогда не больше 2 ГБ на задачу, хотя
память подняли до 3 ГБ. Что уже видно: блок показывает **резерв** (сумму `tasks.memory_mb`
запущенных задач), а не реальное потребление. Резерв берётся из `memory_mb` песочницы
(`sandboxes.memory_mb`), а `agent.memory_mb` из `worker.toml` действует только на задачи без
песочницы. На проде у песочницы `rust` в базе 2048 МБ (`list_sandboxes`: «ресурсы агента:
2048 МБ, 3 CPU»), отсюда 2 ГБ. Сначала проверить, где ставили 3 ГБ; если в форме песочницы,
то значение не сохранилось, и это отдельный баг формы.

Вторая путаница: на карточке воркера «память агентов 0 ГБ из 5.7 ГБ» читается как «~3 ГБ на
каждый из 2 слотов», а в песочнице написано 2 ГБ. На самом деле 5.7 ГБ — общий бюджет воркера
на всех агентов (RAM минус запас), а 2 ГБ — жёсткий лимит одного агента этой песочницы.
Карточка должна это говорить прямо: например «резерв 2 / 5.7 ГБ · rust: 2 ГБ на задачу,
влезает 2».

**title:** Agent memory: report real usage next to the reservation, and make the limit's source visible

**spec:**

The admin's "память агентов" bar and `cluster_status` show the memory *reserved* by running
tasks (`SUM(tasks.memory_mb)`), which users read as usage. The limit comes from the task's
sandbox (`sandboxes.memory_mb`) and only falls back to the worker's `agent.memory_mb` for
tasks without a sandbox; nothing in the UI says so.

- Investigate first, and put the findings in the report: with the admin form, change a
  sandbox's memory (e.g. 2048 → 3072) and save; check that `sandboxes.memory_mb` changes, that
  `list_sandboxes` shows it, and that the next claimed task gets `tasks.memory_mb = 3072` and its
  container `--memory 3072m` (worker `runner.rs`, `resources` from the assignment). Fix whatever
  is broken on that path, with a test.
- Real usage: the worker samples its running agent containers (`docker stats --no-stream
  --format '{{.Name}} {{.MemUsage}}'` for the containers it started, at most every heartbeat)
  and reports per task the current and peak memory in MB in the heartbeat (`#[serde(default)]`
  fields, `None` with isolation "none"). The master keeps the peak in `tasks` (migration) and
  the latest value in memory or the activity JSON.
- The worker card shows the total agent budget (`memory_capacity_mb`) as a budget, not as
  per-slot memory: "резерв Y / C ГБ", and for each enabled sandbox how much one task takes and
  how many such tasks fit (`floor(C / memory_mb)`, capped by the worker's slots).
- Admin and `cluster_status`/`get_task`: show "используется X / зарезервировано Y" per worker
  and per running task, and the peak in the task's report, so a too small or too large
  `memory_mb` is visible. Say in the sandbox form that the memory value is the hard container
  limit for that sandbox's tasks and overrides the worker's `agent.memory_mb`.
- Also show it when a container was killed for memory (`docker inspect` `OOMKilled` after the
  run): the report says "агент упёрся в лимит памяти N МБ" instead of a bare exit code.

**acceptance:**

- The report lists what was checked on the save → claim → `--memory` path and what was fixed.
- Unit tests for parsing `docker stats` output (`MiB`, `GiB`, `kB` units) and the OOM message.
- The admin shows used vs reserved memory for workers and running tasks.

**verify_cmd:** the common check above, plus `node --check crates/master/static/app.js`.

---

## Потом

- (перенесено в задачу 6)
