ALTER TABLE tasks ADD COLUMN batch_id TEXT;
CREATE INDEX tasks_repo_batch ON tasks (repo, batch_id) WHERE batch_id IS NOT NULL;
