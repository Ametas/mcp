CREATE TABLE tg_sent_notices (
    chat_id BIGINT NOT NULL,
    message_id BIGINT NOT NULL,
    task_id BIGINT NOT NULL,
    sent_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (chat_id, message_id)
);
CREATE INDEX tg_sent_notices_task_idx ON tg_sent_notices (chat_id, task_id);
