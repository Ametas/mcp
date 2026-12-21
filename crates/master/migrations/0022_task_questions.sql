CREATE TABLE task_questions (
    id          BIGSERIAL PRIMARY KEY,
    task_id     BIGINT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    iteration   INT NOT NULL,
    question    TEXT NOT NULL,
    answer      TEXT,
    answered_by TEXT,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    answered_at TIMESTAMPTZ
);
CREATE INDEX task_questions_task_idx ON task_questions (task_id);
