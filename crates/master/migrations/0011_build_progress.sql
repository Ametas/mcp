-- Live build progress: while a sandbox image builds, the worker reports when it
-- started, the last line of output and, once done, how long it took.
ALTER TABLE sandbox_builds ADD COLUMN started_at_unix BIGINT;
ALTER TABLE sandbox_builds ADD COLUMN duration_sec BIGINT;
ALTER TABLE sandbox_builds ADD COLUMN last_line TEXT;
