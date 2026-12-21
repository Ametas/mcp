-- Reasoning effort of the agent's model for this task, chosen by the
-- orchestrator (low, medium, high, xhigh). NULL: the provider's default.
-- Kept across `request_changes` iterations.
ALTER TABLE tasks ADD COLUMN effort TEXT;
