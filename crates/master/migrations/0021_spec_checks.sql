CREATE TABLE spec_checks (
    id BIGSERIAL PRIMARY KEY,
    created_at TIMESTAMPTZ DEFAULT now(),
    repo TEXT,
    title TEXT,
    verdict TEXT NOT NULL CHECK (verdict IN ('pass', 'fail', 'skipped')),
    problems JSONB NOT NULL DEFAULT '[]',
    reason TEXT,
    model TEXT,
    key_id INT REFERENCES provider_keys(id) ON DELETE SET NULL,
    input_tokens BIGINT,
    output_tokens BIGINT,
    cost DOUBLE PRECISION,
    task_id BIGINT REFERENCES tasks(id) ON DELETE SET NULL
);
