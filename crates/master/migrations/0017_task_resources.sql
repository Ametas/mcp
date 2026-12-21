-- Per-task resource overrides: NULL means use the sandbox's memory_mb / cpus.
ALTER TABLE tasks ADD COLUMN memory_request_mb BIGINT CHECK (memory_request_mb >= 256);
ALTER TABLE tasks ADD COLUMN cpus_request DOUBLE PRECISION CHECK (cpus_request > 0);
