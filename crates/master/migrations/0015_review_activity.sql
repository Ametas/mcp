-- Live progress and peak memory of a running review, sent with the reviewer's
-- heartbeat and cleared when the review leaves running.
ALTER TABLE reviews ADD COLUMN activity JSONB;
ALTER TABLE reviews ADD COLUMN memory_peak_mb BIGINT;
