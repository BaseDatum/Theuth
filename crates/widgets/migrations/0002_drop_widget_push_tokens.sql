-- WidgetKit APNs push tokens are now stored on the paired device row in `link.sqlite`
-- via `link::SetWidgetPush` (T-822). Drop the superseded `widget_push_tokens` table
-- on upgraded installations (SQLite automatically drops any attached replica triggers).
DROP TABLE IF EXISTS widget_push_tokens;
