//! Pure two-point distance measurement state and formatting.
//!
//! Direct port of `crates/desktop/ui/src/components/model3d/measure.ts`.

#[derive(Clone, Debug, Default, PartialEq)]
pub struct MeasureState {
    pub active: bool,
    pub points: Vec<[f32; 3]>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Measurement {
    pub a: [f32; 3],
    pub b: [f32; 3],
    pub distance: f32,
    pub midpoint: [f32; 3],
    pub delta: [f32; 3],
}

/// Push a picked 3D surface point into the measurement state.
/// A third pick restarts a fresh measurement from that point, matching `measure.ts`.
pub fn push_measure_point(state: &mut MeasureState, point: [f32; 3]) {
    if state.points.len() >= 2 {
        state.points.clear();
        state.points.push(point);
    } else {
        state.points.push(point);
    }
}

pub fn clear_measure_points(state: &mut MeasureState) {
    state.points.clear();
}

pub fn compute_measurement(points: &[[f32; 3]]) -> Option<Measurement> {
    if points.len() < 2 {
        return None;
    }
    let a = points[0];
    let b = points[1];
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let dz = b[2] - a[2];
    let distance = (dx * dx + dy * dy + dz * dz).sqrt();
    Some(Measurement {
        a,
        b,
        distance,
        midpoint: [
            0.5 * (a[0] + b[0]),
            0.5 * (a[1] + b[1]),
            0.5 * (a[2] + b[2]),
        ],
        delta: [dx, dy, dz],
    })
}

/// Format a measurement distance with adaptive precision matching `formatDistance` in `measure.ts`.
pub fn format_distance(d: f32, unit: Option<&str>) -> String {
    let num = if !d.is_finite() {
        "0".to_owned()
    } else if d == 0.0 {
        "0".to_owned()
    } else if d.abs() < 0.01 {
        format!("{d:.4}")
    } else if d.abs() < 1.0 {
        format!("{d:.3}")
    } else if d.abs() < 100.0 {
        format!("{d:.2}")
    } else {
        format!("{d:.1}")
    };
    match unit {
        Some(u) if !u.is_empty() => format!("{num} {u}"),
        _ => num,
    }
}
