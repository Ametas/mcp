ALTER TABLE workers ADD COLUMN role TEXT NOT NULL DEFAULT 'coder';
ALTER TABLE tasks ADD COLUMN review_enabled BOOLEAN NOT NULL DEFAULT true;
ALTER TABLE tasks ADD COLUMN verify_retry BOOLEAN NOT NULL DEFAULT false;
ALTER TABLE tasks ADD COLUMN review_note TEXT;

CREATE TABLE reviews (
    id BIGSERIAL PRIMARY KEY,
    task_id BIGINT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    iteration INT NOT NULL,
    head_sha TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'queued',
    worker TEXT,
    lease_until TIMESTAMPTZ,
    attempt INT NOT NULL DEFAULT 0,
    verdict TEXT,
    changes_requested BOOLEAN NOT NULL DEFAULT false,
    summary TEXT,
    findings JSONB NOT NULL DEFAULT '[]',
    model TEXT,
    key_id INT REFERENCES provider_keys(id) ON DELETE SET NULL,
    instance TEXT,
    timeout_sec INT NOT NULL,
    queue_deadline TIMESTAMPTZ NOT NULL,
    deadline TIMESTAMPTZ,
    memory_mb BIGINT NOT NULL,
    cpus DOUBLE PRECISION NOT NULL,
    usage JSONB,
    token_stats JSONB,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    started_at TIMESTAMPTZ,
    finished_at TIMESTAMPTZ,
    UNIQUE (task_id, iteration, head_sha)
);
CREATE INDEX reviews_queue_idx ON reviews (status, created_at);

ALTER TABLE sandboxes ADD COLUMN review_checklist TEXT NOT NULL DEFAULT '';
CREATE TABLE review_settings (singleton BOOLEAN PRIMARY KEY CHECK (singleton), value JSONB NOT NULL);

ALTER TABLE usage ADD COLUMN role TEXT NOT NULL DEFAULT 'coder';
ALTER TABLE usage DROP CONSTRAINT usage_task_id_attempt_iteration_key;
ALTER TABLE usage ADD UNIQUE (task_id, attempt, iteration, role);

CREATE VIEW active_key_runs AS
    SELECT key_id FROM tasks WHERE status = 'running' AND key_id IS NOT NULL
    UNION ALL
    SELECT key_id FROM reviews WHERE status = 'running' AND key_id IS NOT NULL;
