CREATE TABLE tg_chats (
    chat_id BIGINT PRIMARY KEY,
    anchor_message_id BIGINT,
    last_render TEXT,
    updated_at TIMESTAMPTZ
);

CREATE TABLE tg_task_status (
    task_id BIGINT PRIMARY KEY,
    status TEXT NOT NULL
);
