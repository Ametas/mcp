-- Resources are decided by the master: each sandbox says how much memory and
-- CPU its agent gets, and a worker only takes a task whose memory fits.
ALTER TABLE sandboxes ADD COLUMN memory_mb INT NOT NULL DEFAULT 2048 CHECK (memory_mb >= 256);
ALTER TABLE sandboxes ADD COLUMN cpus DOUBLE PRECISION NOT NULL DEFAULT 2 CHECK (cpus > 0);

-- What a worker can give to agents (RAM minus its reserve), and its own
-- per-agent default for tasks without a sandbox. NULL: an old worker, no
-- memory accounting.
ALTER TABLE workers ADD COLUMN memory_capacity_mb BIGINT;
ALTER TABLE workers ADD COLUMN default_memory_mb INT;

-- Memory reserved by a running task on its worker.
ALTER TABLE tasks ADD COLUMN memory_mb INT;
