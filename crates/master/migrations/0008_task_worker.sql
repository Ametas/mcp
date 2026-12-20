-- A task may be pinned to one worker: only that worker claims it.
ALTER TABLE tasks ADD COLUMN pinned_worker TEXT;
