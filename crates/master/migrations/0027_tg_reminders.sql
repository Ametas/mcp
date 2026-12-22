CREATE TABLE tg_reminders (
    chat_id BIGINT PRIMARY KEY,
    message_id BIGINT,
    -- The message before the last repeat, until Telegram has deleted it.
    stale_message_id BIGINT,
    render TEXT NOT NULL DEFAULT '',
    first_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    sent_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    repeats INT NOT NULL DEFAULT 0
);
