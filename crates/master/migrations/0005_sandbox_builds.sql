-- Sandboxes can be built automatically: an empty `image` means "base agent
-- image + setup_script", built and cached by each worker.
ALTER TABLE sandboxes ADD COLUMN setup_script TEXT NOT NULL DEFAULT '';
-- Shown to the agent in its prompt: how to build and test, constraints.
ALTER TABLE sandboxes ADD COLUMN instructions TEXT NOT NULL DEFAULT '';

-- What each worker reports about its sandbox images.
CREATE TABLE sandbox_builds (
    worker     TEXT NOT NULL,
    sandbox    TEXT NOT NULL,
    hash       TEXT NOT NULL,
    state      TEXT NOT NULL,
    error      TEXT,
    tools      TEXT,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (worker, sandbox)
);
