-- Optional wake payload text (e.g. team-health anomaly details: rule, value, threshold, agent, sessions).
-- Replicated with the row; a peer without the column skips it.
ALTER TABLE wakes ADD COLUMN body TEXT;
