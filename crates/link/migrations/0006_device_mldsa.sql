-- 241 link-3 §3: device's optional ML-DSA-65 verifying key (base64url, 2603 chars) and
-- unix ms when this device first completed a `theuth-link-3` pairing or session.
-- Nullable so `devices` remains compatible with `replica::attach`.
ALTER TABLE devices ADD COLUMN mldsa_pub TEXT;
ALTER TABLE devices ADD COLUMN v3_confirmed_ms INTEGER;
