-- 241 review fix 4: unix ms when this device first completed a `theuth-link-2` pairing
-- or session; once set, an ML-KEM-capable responder refuses link-1 IK downgrade attempts.
-- Nullable so `devices` remains compatible with `replica::attach`.
ALTER TABLE devices ADD COLUMN v2_confirmed_ms INTEGER;
