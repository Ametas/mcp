-- Peak memory the task's agent container used during a run, in MB, sampled
-- by the worker and reported with its heartbeat/report. NULL: not measured
-- (isolation "none" or an old worker). The latest value while running lives
-- in `activity` (memory_used_mb / memory_peak_mb).
ALTER TABLE tasks ADD COLUMN memory_peak_mb BIGINT;
