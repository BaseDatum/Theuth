//! Status dot tone/pulse logic, `live_state` (5 s grace), `KIND_TAG`, and Plucked-Cord cubic-Bezier sparkline math.
//! Lane: `status-bar`. React source: `crates/desktop/ui/src/components/status/model.ts`.

#![allow(dead_code, unused_variables)]

use crate::rpc::ConnState;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Ok,
    Attn,
    Idle,
    Down,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Dot {
    pub tone: Tone,
    pub pulse: bool,
}

pub const LIVE_MS: u64 = 5_000;
pub const SPARK_FULL_W: f32 = 184.0;
pub const SPARK_COMPACT_W: f32 = 46.0;
pub const SPARK_H: f32 = 14.0;

pub fn dot_of(state: ConnState, needs_you: usize, rate: f32) -> Dot {
    todo!("status-bar: compute Dot tone & pulse")
}

pub fn live_state(state: ConnState, last_rx_ms: u64, now_ms: u64) -> ConnState {
    todo!("status-bar: return ConnState::Open when last_rx within LIVE_MS")
}

pub fn spark_points(buckets: &[u32], w: f32, h: f32, snap_dir: i8, snap_age_s: f32) -> Vec<(f32, f32)> {
    todo!("status-bar: 1-2-1 smoothed Plucked-Cord points")
}
