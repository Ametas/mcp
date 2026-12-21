-- A rebuild request: workers rebuild a script-built sandbox image even when
-- its setup script is unchanged. Existing images (rebuild_seq = 0) keep their tags.
ALTER TABLE sandboxes ADD COLUMN rebuild_seq INT NOT NULL DEFAULT 0;
