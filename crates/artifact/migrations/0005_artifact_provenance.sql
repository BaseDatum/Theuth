-- Design 233 §10: provenance columns for artifact project resolution.
-- Resolution order: live root session.project -> source_doc.project -> notebook.project -> project_snapshot -> None.
ALTER TABLE artifacts ADD COLUMN source_doc TEXT;
ALTER TABLE artifacts ADD COLUMN notebook TEXT;
ALTER TABLE artifacts ADD COLUMN project_snapshot TEXT;
