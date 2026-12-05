-- 241 §3.2: pin the mesh's ML-DSA-65 verifying key (1,952 raw bytes) on first v2 hybrid delegation or rekey.
-- NULL while a mesh has only ever presented classical v1 Ed25519 delegations.
ALTER TABLE meshes ADD COLUMN mesh_pq BLOB;
