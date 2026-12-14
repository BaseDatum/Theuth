-- Pinned desk-ledger entries: the snapshot lists them first and never evicts
-- them under its byte budget. Additive; rows written before read as unpinned.
ALTER TABLE desk_ledger_items ADD COLUMN pinned INTEGER NOT NULL DEFAULT 0;
