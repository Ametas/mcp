-- Which API a key's endpoint speaks: OpenAI chat completions, OpenAI
-- Responses, or Anthropic Messages. The worker configures the agent for it.
ALTER TABLE provider_keys ADD COLUMN api_format TEXT NOT NULL DEFAULT 'openai-chat'
    CHECK (api_format IN ('openai-chat', 'openai-responses', 'anthropic'));
