-- Live progress of a running task (phase, last line, steps, tokens, tail),
-- sent with the worker's heartbeat and cleared when the task leaves running.
ALTER TABLE tasks ADD COLUMN activity JSONB;
