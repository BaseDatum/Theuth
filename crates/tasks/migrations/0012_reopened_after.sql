-- Causal marker for explicit user reopens out of terminal states (`done`,
-- `cancelled`). Records the row HLC observed before the reopen write so the
-- `tasks.state` merge policy can distinguish a causal reopen from a concurrent
-- non-terminal write carrying a newer HLC.
ALTER TABLE tasks ADD COLUMN reopened_after TEXT;
