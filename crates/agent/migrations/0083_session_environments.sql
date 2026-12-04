-- 232: active environment names on a session (JSON array of strings; NULL when bare).
ALTER TABLE sessions ADD COLUMN environments TEXT NULL;
