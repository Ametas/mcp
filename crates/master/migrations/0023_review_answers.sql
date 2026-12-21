ALTER TABLE reviews ADD COLUMN kind TEXT NOT NULL DEFAULT 'review';
ALTER TABLE reviews ADD COLUMN answer JSONB;
ALTER TABLE task_questions ADD COLUMN reviewer_note TEXT;
