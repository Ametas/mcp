CREATE TABLE tg_chats (
    chat_id BIGINT PRIMARY KEY,
    anchor_message_id BIGINT,
    last_render TEXT,
    updated_at TIMESTAMPTZ
);

CREATE TABLE tg_task_status (
    task_id BIGINT PRIMARY KEY,
    status TEXT NOT NULL,
    iteration INT NOT NULL DEFAULT 1
);

CREATE TABLE tg_pending_notices (
    id BIGSERIAL PRIMARY KEY,
    task_id BIGINT NOT NULL,
    iteration INT NOT NULL,
    status TEXT NOT NULL,
    chat_id BIGINT NOT NULL,
    html TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
