-- Per-model prices for a key: {"model": {"input": f64, "output": f64}}.
-- Models without an entry use the key's price_input / price_output.
ALTER TABLE provider_keys ADD COLUMN model_prices JSONB NOT NULL DEFAULT '{}';
