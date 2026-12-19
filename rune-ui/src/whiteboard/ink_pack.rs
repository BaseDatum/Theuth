//! Delta-quantized binary/base64 ink stroke packer matching React Yjs ink format.
//!
//! Owned by lane `whiteboard-ink-send`.

#![allow(dead_code, unused_imports, unused_variables)]

pub fn pack_points(_pts: &[[f64; 3]]) -> String {
    todo!("lane whiteboard-ink-send: ink_pack::pack_points")
}

pub fn unpack_points(_encoded: &str) -> Vec<[f64; 3]> {
    todo!("lane whiteboard-ink-send: ink_pack::unpack_points")
}
