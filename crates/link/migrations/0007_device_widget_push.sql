-- T-822: per-device WidgetKit APNs push registration (replicated with the device row).
ALTER TABLE devices ADD COLUMN widget_push_token TEXT;      -- lowercase hex APNs widget push token (2..=512 hex chars / 1..=256 raw bytes)
ALTER TABLE devices ADD COLUMN widget_push_app   TEXT;      -- base iOS bundle id (e.g. io.theuth.ios); relay sends topic <app>.push-type.widgets
ALTER TABLE devices ADD COLUMN widget_push_flags INTEGER;   -- bit 0: APNs sandbox (follows build: debug=1, release=0)
ALTER TABLE devices ADD COLUMN widget_push_via   TEXT;      -- relay registration id (engine id or mesh id)
ALTER TABLE devices ADD COLUMN widget_push_at_ms INTEGER;   -- Unix ms of last widget push registration write
