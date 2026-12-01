-- 42 §6.1: per-device push notification registration (replicated with the device row).
ALTER TABLE devices ADD COLUMN push_family INTEGER;   -- 1 APNs, 2 FCM (3 UnifiedPush reserved)
ALTER TABLE devices ADD COLUMN push_token  TEXT;      -- 1: 64 lowercase hex; 2: FCM FID
ALTER TABLE devices ADD COLUMN push_app    TEXT;      -- bundle id / Android package
ALTER TABLE devices ADD COLUMN push_flags  INTEGER;   -- bit 0: APNs sandbox
ALTER TABLE devices ADD COLUMN push_keys   TEXT;      -- reserved for family 3 JSON {p256dh, auth}
ALTER TABLE devices ADD COLUMN push_via    TEXT;      -- relay registration id (engine id or mesh id)
ALTER TABLE devices ADD COLUMN push_at_ms  INTEGER;   -- Unix ms of last registration write
