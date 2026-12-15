-- Human-readable task ids (01a25b20-f612): short key per project (`[A-Z][A-Z0-9]{0,5}`).
-- Nullable so `projects` remains compatible with `replica::attach` per-column LWW.
ALTER TABLE projects ADD COLUMN key TEXT NULL;
