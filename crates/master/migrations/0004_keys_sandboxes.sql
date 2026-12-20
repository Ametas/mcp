-- API keys for the agents' models, managed from the admin. The master hands a
-- key to a worker for the duration of one run.
CREATE TABLE provider_keys (
    id             SERIAL PRIMARY KEY,
    name           TEXT NOT NULL UNIQUE,
    base_url       TEXT NOT NULL,
    api_key        TEXT NOT NULL,
    models         TEXT[] NOT NULL,
    -- How many agents may use this key at once (provider's concurrency limit).
    max_concurrent INT  NOT NULL DEFAULT 1 CHECK (max_concurrent > 0),
    -- Price per 1M tokens in the cluster's currency (0 = unknown).
    price_input    DOUBLE PRECISION NOT NULL DEFAULT 0,
    price_output   DOUBLE PRECISION NOT NULL DEFAULT 0,
    context_limit  INT,
    output_limit   INT,
    enabled        BOOLEAN NOT NULL DEFAULT true,
    created_at     TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- An environment for a stack: the agent's Docker image and the models allowed in it.
CREATE TABLE sandboxes (
    name          TEXT PRIMARY KEY,
    image         TEXT NOT NULL,
    description   TEXT NOT NULL DEFAULT '',
    models        TEXT[] NOT NULL,
    default_model TEXT NOT NULL,
    enabled       BOOLEAN NOT NULL DEFAULT true,
    created_at    TIMESTAMPTZ NOT NULL DEFAULT now()
);

ALTER TABLE tasks ADD COLUMN sandbox TEXT;
-- The key a running task holds a slot of.
ALTER TABLE tasks ADD COLUMN key_id INT REFERENCES provider_keys(id) ON DELETE SET NULL;
CREATE INDEX tasks_running_key_idx ON tasks (key_id) WHERE status = 'running';

ALTER TABLE usage ADD COLUMN key_id INT REFERENCES provider_keys(id) ON DELETE SET NULL;
