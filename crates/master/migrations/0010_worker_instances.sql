-- Two live worker processes started with the same name used to look like one
-- worker: their heartbeats overwrote each other and both claimed tasks. Track
-- which process instance is current and which one was refused.
ALTER TABLE workers ADD COLUMN instance TEXT;
ALTER TABLE workers ADD COLUMN previous_instance TEXT;
ALTER TABLE workers ADD COLUMN rejected_instance TEXT;
ALTER TABLE workers ADD COLUMN conflict_at TIMESTAMPTZ;
