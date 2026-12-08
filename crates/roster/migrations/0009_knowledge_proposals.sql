-- Pending shared knowledge (procedure/warning) approval reviews: maps concept id
-- to the review task filed for the author's manager (or owner), so repeated edits
-- before approval deduplicate and approval closes the review task / Attention item.
CREATE TABLE knowledge_proposals (
    concept_id  TEXT PRIMARY KEY,
    owner       TEXT    NOT NULL,           -- agent:<name> | user
    reviewer    TEXT    NOT NULL,           -- agent:<manager> | user
    task_id     TEXT    NOT NULL,           -- review task id (or bare uuid if tasks actor down)
    title       TEXT    NOT NULL DEFAULT '',
    type_       TEXT    NOT NULL DEFAULT 'procedure',
    visibility  TEXT    NOT NULL DEFAULT 'shared',
    created_ms  INTEGER NOT NULL
);
