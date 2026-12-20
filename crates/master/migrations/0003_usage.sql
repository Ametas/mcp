-- Cost and tokens of every agent run, including runs that were cancelled,
-- timed out or re-queued: the money is spent either way.
CREATE TABLE usage (
    id                 BIGSERIAL PRIMARY KEY,
    task_id            BIGINT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    attempt            INT  NOT NULL,
    iteration          INT  NOT NULL,
    worker             TEXT NOT NULL,
    model              TEXT,
    at                 TIMESTAMPTZ NOT NULL DEFAULT now(),
    cost_micro_usd     BIGINT NOT NULL,
    input_tokens       BIGINT NOT NULL,
    output_tokens      BIGINT NOT NULL,
    reasoning_tokens   BIGINT NOT NULL,
    cache_read_tokens  BIGINT NOT NULL,
    cache_write_tokens BIGINT NOT NULL,
    UNIQUE (task_id, attempt, iteration)
);
CREATE INDEX usage_at_idx ON usage (at);
