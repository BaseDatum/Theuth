-- 241 §3.5: device's optional ML-KEM-768 encapsulation key (base64url, 1579 chars),
-- nullable so `devices` remains compatible with `replica::attach`.
ALTER TABLE devices ADD COLUMN mlkem_pub TEXT;
