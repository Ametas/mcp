CREATE TABLE workers (
    name         TEXT PRIMARY KEY,
    version      TEXT NOT NULL,
    slots_total  INT  NOT NULL,
    slots_busy   INT  NOT NULL,
    first_seen   TIMESTAMPTZ NOT NULL DEFAULT now(),
    last_seen    TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE tasks (
    id              BIGSERIAL PRIMARY KEY,
    title           TEXT NOT NULL,
    repo            TEXT NOT NULL,
    base_branch     TEXT NOT NULL,
    branch          TEXT NOT NULL,
    spec            TEXT NOT NULL,
    acceptance      JSONB NOT NULL DEFAULT '[]',
    verify_cmd      TEXT,
    model           TEXT,
    timeout_sec     INT  NOT NULL,
    priority        INT  NOT NULL DEFAULT 0,

    status          TEXT NOT NULL DEFAULT 'queued',
    failure_reason  TEXT,
    worker          TEXT,
    attempt         INT  NOT NULL DEFAULT 0,
    iteration       INT  NOT NULL DEFAULT 1,
    lease_until     TIMESTAMPTZ,

    head_sha        TEXT,
    pr_number       INT,
    pr_url          TEXT,
    merge_sha       TEXT,

    report          JSONB,
    diff            TEXT,

    idempotency_key TEXT UNIQUE,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    started_at      TIMESTAMPTZ,
    finished_at     TIMESTAMPTZ
);

CREATE INDEX tasks_queue_idx  ON tasks (priority DESC, id) WHERE status = 'queued';
CREATE INDEX tasks_status_idx ON tasks (status);

-- Review feedback from the orchestrator; fed back into the next iteration's prompt.
CREATE TABLE task_feedback (
    id         BIGSERIAL PRIMARY KEY,
    task_id    BIGINT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    iteration  INT  NOT NULL,
    feedback   TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- Human-readable timeline, shown in the admin and in get_task.
CREATE TABLE task_events (
    id      BIGSERIAL PRIMARY KEY,
    task_id BIGINT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    kind    TEXT NOT NULL,
    message TEXT NOT NULL
);
CREATE INDEX task_events_task_idx ON task_events (task_id, id);
