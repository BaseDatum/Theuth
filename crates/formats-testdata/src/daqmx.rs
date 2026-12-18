//! NI DAQmx raw-data scaling for TDMS: the `NI_Scale[n]_*` property chain that turns raw scaler values (or a
//! channel's stored values) into engineering units. Scale types and their equations follow NI's TDMS scaling
//! information (as also implemented by npTDMS): linear, polynomial, reciprocal, table, RTD (Callendar-Van Dusen),
//! thermistor (Steinhart-Hart), thermocouple (NIST ITS-90 reference functions), strain-gauge bridges, add and
//! subtract. A scale with no `Scale_Type` reads a DAQmx raw scaler of the same id.

use std::collections::HashMap;

use serde_json::{json, Value};

mod tc;

/// Input source meaning "the channel's raw data".
const RAW: u32 = 0xFFFF_FFFF;
const VOLTAGE_EXCITATION: i64 = 10322;
const CURRENT_EXCITATION: i64 = 10134;

/// One polynomial piece valid on `[lo, hi)`.
pub(crate) struct Piece {
    lo: f64,
    hi: f64,
    c: &'static [f64],
}

pub(crate) struct Thermocouple {
    code: i64,
    name: &'static str,
    forward: &'static [Piece],
    inverse: &'static [Piece],
    exponential: Option<[f64; 3]>,
}

const THERMOCOUPLES: [&Thermocouple; 8] = [
    &tc::TYPE_B,
    &tc::TYPE_E,
    &tc::TYPE_J,
    &tc::TYPE_K,
    &tc::TYPE_N,
    &tc::TYPE_R,
    &tc::TYPE_S,
    &tc::TYPE_T,
];

fn polyval(c: &[f64], x: f64) -> f64 {
    c.iter().rev().fold(0.0, |acc, k| acc * x + k)
}

fn piecewise(ps: &[Piece], x: f64) -> f64 {
    ps.iter()
        .find(|p| x >= p.lo && x < p.hi)
        .map_or(f64::NAN, |p| polyval(p.c, x))
}

impl Thermocouple {
    /// Temperature (degC) from thermoelectric voltage (mV).
    fn mv_to_celsius(&self, mv: f64) -> f64 {
        piecewise(self.inverse, mv)
    }
    /// Thermoelectric voltage (mV) at a temperature (degC).
    fn celsius_to_mv(&self, t: f64) -> f64 {
        let v = piecewise(self.forward, t);
        match self.exponential {
            Some([a0, a1, a2]) if t >= 0.0 => v + a0 * (a1 * (t - a2).powi(2)).exp(),
            _ => v,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StrainCfg {
    FullBridge1,
    FullBridge2,
    FullBridge3,
    HalfBridge1,
    HalfBridge2,
    QuarterBridge,
}

enum Scale {
    /// Values of the DAQmx raw scaler with this scale id.
    Scaler(u32),
    NoOp {
        input: u32,
    },
    Linear {
        slope: f64,
        intercept: f64,
        input: u32,
    },
    Polynomial {
        coeffs: Vec<f64>,
        input: u32,
    },
    Reciprocal {
        input: u32,
    },
    Table {
        x: Vec<f64>,
        y: Vec<f64>,
        input: u32,
    },
    Rtd {
        excitation: f64,
        r0: f64,
        a: f64,
        b: f64,
        c: f64,
        lead: f64,
        config: i64,
        input: u32,
    },
    Thermistor {
        exc_type: i64,
        exc: f64,
        config: i64,
        r1: f64,
        lead: f64,
        a: f64,
        b: f64,
        c: f64,
        offset: f64,
        input: u32,
    },
    Thermocouple {
        tc: &'static Thermocouple,
        to_voltage: bool,
        input: u32,
    },
    Strain {
        cfg: StrainCfg,
        poisson: f64,
        gage_r: f64,
        lead: f64,
        v0: f64,
        gf: f64,
        gain: f64,
        vex: f64,
        input: u32,
    },
    Add {
        left: u32,
        right: u32,
    },
    Subtract {
        left: u32,
        right: u32,
    },
}

/// A channel's scaling chain; the last scale gives the channel's values.
pub(crate) struct Scaling {
    scales: Vec<Option<Scale>>,
}

impl std::fmt::Debug for Scaling {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Scaling({})", self.describe())
    }
}

struct Props<'a>(&'a [(String, Value)]);

impl Props<'_> {
    fn get(&self, k: &str) -> Option<&Value> {
        self.0.iter().find(|(n, _)| n == k).map(|(_, v)| v)
    }
    fn f(&self, k: &str) -> Result<f64, String> {
        self.get(k)
            .and_then(num)
            .ok_or_else(|| format!("missing scaling property {k}"))
    }
    fn i(&self, k: &str) -> Result<i64, String> {
        self.f(k).map(|v| v as i64)
    }
    fn input(&self, k: &str) -> u32 {
        self.get(k).and_then(num).map_or(RAW, |v| v as u32)
    }
}

fn num(v: &Value) -> Option<f64> {
    match v {
        Value::Bool(b) => Some(f64::from(u8::from(*b))),
        Value::String(s) => s.trim().parse().ok(),
        _ => v.as_f64(),
    }
}

fn scale_count(p: &Props) -> Option<usize> {
    if let Some(n) = p.get("NI_Number_Of_Scales").and_then(num) {
        return Some(n as usize);
    }
    p.0.iter()
        .filter_map(|(k, _)| {
            k.strip_prefix("NI_Scale[")?
                .strip_suffix("]_Scale_Type")?
                .parse::<usize>()
                .ok()
        })
        .max()
        .map(|m| m + 1)
}

impl Scaling {
    /// The chain from channel properties, else the group's, else the file's. `Ok(None)` when no scaling applies
    /// (none defined, or `NI_Scaling_Status` = "scaled"); `Err` names a scale type that cannot be applied.
    pub(crate) fn find(
        chan: &[(String, Value)],
        group: &[(String, Value)],
        file: &[(String, Value)],
    ) -> Result<Option<Scaling>, String> {
        for props in [chan, group, file] {
            if let Some(s) = Self::from_props(&Props(props))? {
                return Ok(Some(s));
            }
        }
        Ok(None)
    }

    fn from_props(p: &Props) -> Result<Option<Scaling>, String> {
        let Some(n) = scale_count(p).filter(|n| *n > 0) else {
            return Ok(None);
        };
        if n > 1024 {
            return Err(format!("{n} scales"));
        }
        if p.get("NI_Scaling_Status").and_then(Value::as_str) == Some("scaled") {
            return Ok(None);
        }
        let mut scales = Vec::with_capacity(n);
        for i in 0..n {
            let k = |s: &str| format!("NI_Scale[{i}]_{s}");
            let Some(ty) = p.get(&k("Scale_Type")).and_then(Value::as_str) else {
                scales.push(Some(Scale::Scaler(i as u32)));
                continue;
            };
            let s = match ty {
                "Linear" => Scale::Linear {
                    slope: p.f(&k("Linear_Slope"))?,
                    intercept: p.f(&k("Linear_Y_Intercept"))?,
                    input: p.input(&k("Linear_Input_Source")),
                },
                "Polynomial" => {
                    let count = p
                        .get(&k("Polynomial_Coefficients_Size"))
                        .and_then(num)
                        .map_or(4, |v| v as usize);
                    let coeffs = (0..count.min(64))
                        .map(|j| p.f(&k(&format!("Polynomial_Coefficients[{j}]"))))
                        .collect::<Result<_, _>>()?;
                    Scale::Polynomial {
                        coeffs,
                        input: p.input(&k("Polynomial_Input_Source")),
                    }
                }
                "Reciprocal" => Scale::Reciprocal {
                    input: p.input(&k("Reciprocal_Input_Source")),
                },
                "Table" => {
                    let nx = p.i(&k("Table_Pre_Scaled_Values_Size"))? as usize;
                    let ny = p.i(&k("Table_Scaled_Values_Size"))? as usize;
                    if nx != ny || nx > 65536 {
                        return Err(format!("table scale {i}: {nx} inputs vs {ny} outputs"));
                    }
                    let mut x: Vec<f64> = (0..nx)
                        .map(|j| p.f(&k(&format!("Table_Pre_Scaled_Values[{j}]"))))
                        .collect::<Result<_, _>>()?;
                    let mut y: Vec<f64> = (0..ny)
                        .map(|j| p.f(&k(&format!("Table_Scaled_Values[{j}]"))))
                        .collect::<Result<_, _>>()?;
                    if !x.windows(2).all(|w| w[1] > w[0]) {
                        x.reverse();
                        y.reverse();
                    }
                    if !x.windows(2).all(|w| w[1] > w[0]) {
                        return Err(format!("table scale {i}: inputs not monotonic"));
                    }
                    Scale::Table {
                        x,
                        y,
                        input: p.input(&k("Table_Input_Source")),
                    }
                }
                "RTD" => Scale::Rtd {
                    excitation: p.f(&k("RTD_Current_Excitation"))?,
                    r0: p.f(&k("RTD_R0_Nominal_Resistance"))?,
                    a: p.f(&k("RTD_A"))?,
                    b: p.f(&k("RTD_B"))?,
                    c: p.f(&k("RTD_C"))?,
                    lead: p.f(&k("RTD_Lead_Wire_Resistance"))?,
                    config: p.i(&k("RTD_Resistance_Configuration"))?,
                    input: p.input(&k("RTD_Input_Source")),
                },
                "Thermistor" => Scale::Thermistor {
                    exc_type: p.i(&k("Thermistor_Excitation_Type"))?,
                    exc: p.f(&k("Thermistor_Excitation_Value"))?,
                    config: p.i(&k("Thermistor_Resistance_Configuration"))?,
                    r1: p.f(&k("Thermistor_R1_Reference_Resistance"))?,
                    lead: p.f(&k("Thermistor_Lead_Wire_Resistance"))?,
                    a: p.f(&k("Thermistor_A"))?,
                    b: p.f(&k("Thermistor_B"))?,
                    c: p.f(&k("Thermistor_C"))?,
                    offset: p.f(&k("Thermistor_Temperature_Offset"))?,
                    input: p.input(&k("Thermistor_Input_Source")),
                },
                "Thermocouple" => {
                    let code = p
                        .get(&k("Thermocouple_Thermocouple_Type"))
                        .and_then(num)
                        .map_or(10072, |v| v as i64);
                    let tc = THERMOCOUPLES
                        .iter()
                        .find(|t| t.code == code)
                        .ok_or_else(|| format!("thermocouple type code {code}"))?;
                    let dir = p
                        .get(&k("Thermocouple_Scaling_Direction"))
                        .and_then(num)
                        .unwrap_or(0.0);
                    Scale::Thermocouple {
                        tc,
                        to_voltage: dir == 1.0,
                        input: p.input(&k("Thermocouple_Input_Source")),
                    }
                }
                "Strain" => {
                    let cfg = match p.i(&k("Strain_Configuration"))? {
                        10183 => StrainCfg::FullBridge1,
                        10184 => StrainCfg::FullBridge2,
                        10185 => StrainCfg::FullBridge3,
                        10188 => StrainCfg::HalfBridge1,
                        10189 => StrainCfg::HalfBridge2,
                        10271 | 10272 => StrainCfg::QuarterBridge,
                        o => return Err(format!("strain configuration {o}")),
                    };
                    Scale::Strain {
                        cfg,
                        poisson: p.f(&k("Strain_Poisson_Ratio"))?,
                        gage_r: p.f(&k("Strain_Gage_Resistance"))?,
                        lead: p.f(&k("Strain_Lead_Wire_Resistance"))?,
                        v0: p.f(&k("Strain_Initial_Bridge_Voltage"))?,
                        gf: p.f(&k("Strain_Gage_Factor"))?,
                        gain: p.f(&k("Strain_Bridge_Shunt_Calibration_Gain_Adjustment"))?,
                        vex: p.f(&k("Strain_Voltage_Excitation"))?,
                        input: p.input(&k("Strain_Input_Source")),
                    }
                }
                "Add" => Scale::Add {
                    left: p.input(&k("Add_Left_Operand_Input_Source")),
                    right: p.input(&k("Add_Right_Operand_Input_Source")),
                },
                "Subtract" => Scale::Subtract {
                    left: p.input(&k("Subtract_Left_Operand_Input_Source")),
                    right: p.input(&k("Subtract_Right_Operand_Input_Source")),
                },
                "AdvancedAPI" => Scale::NoOp {
                    input: p.input(&k("AdvancedAPI_Input_Source")),
                },
                o => return Err(format!("scale type {o:?}")),
            };
            scales.push(Some(s));
        }
        Ok(Some(Scaling { scales }))
    }

    /// DAQmx scaler ids the chain reads, and whether it reads the channel's raw data.
    pub(crate) fn inputs(&self) -> (Vec<u32>, bool) {
        let mut ids = Vec::new();
        let mut raw = false;
        let mut stack = vec![(self.scales.len() - 1) as u32];
        let mut seen = 0;
        while let Some(i) = stack.pop() {
            seen += 1;
            if seen > 4096 {
                break;
            }
            if i == RAW {
                raw = true;
                continue;
            }
            match self.scales.get(i as usize).and_then(Option::as_ref) {
                Some(Scale::Scaler(id)) => {
                    if !ids.contains(id) {
                        ids.push(*id);
                    }
                }
                Some(Scale::Add { left, right } | Scale::Subtract { left, right }) => {
                    stack.extend([*left, *right])
                }
                Some(s) => stack.push(s.input()),
                None => {}
            }
        }
        (ids, raw)
    }

    /// Apply the chain. `raw` is the channel's stored values (None for DAQmx raw channels), `scalers` the raw
    /// scaler values by scale id; every input has the same length.
    pub(crate) fn apply(
        &self,
        raw: Option<&[f64]>,
        scalers: &HashMap<u32, Vec<f64>>,
    ) -> Result<Vec<f64>, String> {
        self.eval((self.scales.len() - 1) as u32, raw, scalers, 0)
    }

    fn eval(
        &self,
        i: u32,
        raw: Option<&[f64]>,
        sc: &HashMap<u32, Vec<f64>>,
        depth: usize,
    ) -> Result<Vec<f64>, String> {
        if depth > 64 {
            return Err("scaling chain loops".into());
        }
        if i == RAW {
            return raw
                .map(<[f64]>::to_vec)
                .ok_or_else(|| "scale reads raw data but the channel is DAQmx raw data".into());
        }
        let s = self
            .scales
            .get(i as usize)
            .and_then(Option::as_ref)
            .ok_or_else(|| format!("scale {i} is not defined"))?;
        let input = |src: u32| self.eval(src, raw, sc, depth + 1);
        Ok(match s {
            Scale::Scaler(id) => sc
                .get(id)
                .cloned()
                .ok_or_else(|| format!("no DAQmx scaler with scale id {id}"))?,
            Scale::NoOp { input: src } => input(*src)?,
            Scale::Linear {
                slope,
                intercept,
                input: src,
            } => input(*src)?
                .into_iter()
                .map(|x| x * slope + intercept)
                .collect(),
            Scale::Polynomial { coeffs, input: src } => input(*src)?
                .into_iter()
                .map(|x| polyval(coeffs, x))
                .collect(),
            Scale::Reciprocal { input: src } => input(*src)?
                .into_iter()
                .map(|x| if x == 0.0 { 0.0 } else { 1.0 / x })
                .collect(),
            Scale::Table { x, y, input: src } => {
                input(*src)?.into_iter().map(|v| interp(x, y, v)).collect()
            }
            Scale::Rtd {
                excitation,
                r0,
                a,
                b,
                c,
                lead,
                config,
                input: src,
            } => input(*src)?
                .into_iter()
                .map(|v| {
                    let r = adjust_lead(v / excitation, CURRENT_EXCITATION, *config, *lead);
                    rtd_temperature(r, *r0, *a, *b, *c)
                })
                .collect(),
            Scale::Thermistor {
                exc_type,
                exc,
                config,
                r1,
                lead,
                a,
                b,
                c,
                offset,
                input: src,
            } => {
                let v = input(*src)?;
                let mut out = Vec::with_capacity(v.len());
                for x in v {
                    let rt = match *exc_type {
                        CURRENT_EXCITATION => x / exc,
                        VOLTAGE_EXCITATION => r1 / (exc / x - 1.0),
                        o => return Err(format!("thermistor excitation type {o}")),
                    };
                    let rt = adjust_lead(rt, *exc_type, *config, *lead);
                    let l = rt.ln();
                    out.push(1.0 / (a + b * l + c * l * l * l) - offset);
                }
                out
            }
            Scale::Thermocouple {
                tc,
                to_voltage,
                input: src,
            } => input(*src)?
                .into_iter()
                .map(|x| {
                    if *to_voltage {
                        1000.0 * tc.celsius_to_mv(x)
                    } else {
                        tc.mv_to_celsius(x / 1000.0)
                    }
                })
                .collect(),
            Scale::Strain {
                cfg,
                poisson,
                gage_r,
                lead,
                v0,
                gf,
                gain,
                vex,
                input: src,
            } => input(*src)?
                .into_iter()
                .map(|x| strain(*cfg, x - v0, *poisson, *gage_r, *lead, *gf, *gain, *vex))
                .collect(),
            Scale::Add { left, right } => {
                let (l, r) = (input(*left)?, input(*right)?);
                l.iter().zip(&r).map(|(a, b)| a + b).collect()
            }
            // Right minus left, as NI's Excel importer (and npTDMS) compute it.
            Scale::Subtract { left, right } => {
                let (l, r) = (input(*left)?, input(*right)?);
                l.iter().zip(&r).map(|(a, b)| b - a).collect()
            }
        })
    }

    /// The chain as JSON for inspect.
    pub(crate) fn describe(&self) -> Value {
        let src = |s: u32| if s == RAW { json!("raw") } else { json!(s) };
        Value::Array(
            self.scales
                .iter()
                .enumerate()
                .map(|(i, s)| match s {
                    None => json!({"index": i, "type": "undefined"}),
                    Some(Scale::Scaler(id)) => json!({"index": i, "type": "daqmx_scaler", "scale_id": id}),
                    Some(Scale::NoOp { input }) => json!({"index": i, "type": "none", "input": src(*input)}),
                    Some(Scale::Linear { slope, intercept, input }) => {
                        json!({"index": i, "type": "linear", "slope": slope, "intercept": intercept, "input": src(*input)})
                    }
                    Some(Scale::Polynomial { coeffs, input }) => json!({"index": i, "type": "polynomial", "coefficients": coeffs, "input": src(*input)}),
                    Some(Scale::Reciprocal { input }) => json!({"index": i, "type": "reciprocal", "input": src(*input)}),
                    Some(Scale::Table { x, input, .. }) => json!({"index": i, "type": "table", "points": x.len(), "input": src(*input)}),
                    Some(Scale::Rtd { r0, a, b, c, input, .. }) => json!({"index": i, "type": "rtd", "r0": r0, "a": a, "b": b, "c": c, "input": src(*input)}),
                    Some(Scale::Thermistor { a, b, c, input, .. }) => json!({"index": i, "type": "thermistor", "a": a, "b": b, "c": c, "input": src(*input)}),
                    Some(Scale::Thermocouple { tc, to_voltage, input }) => json!({"index": i, "type": "thermocouple", "thermocouple": tc.name,
                        "direction": if *to_voltage { "degC_to_uV" } else { "uV_to_degC" }, "input": src(*input)}),
                    Some(Scale::Strain { cfg, gf, vex, input, .. }) => {
                        json!({"index": i, "type": "strain", "configuration": format!("{cfg:?}"), "gage_factor": gf, "excitation_v": vex, "input": src(*input)})
                    }
                    Some(Scale::Add { left, right }) => json!({"index": i, "type": "add", "left": src(*left), "right": src(*right)}),
                    Some(Scale::Subtract { left, right }) => json!({"index": i, "type": "subtract", "left": src(*left), "right": src(*right)}),
                })
                .collect(),
        )
    }
}

impl Scale {
    fn input(&self) -> u32 {
        match self {
            Scale::NoOp { input }
            | Scale::Linear { input, .. }
            | Scale::Polynomial { input, .. }
            | Scale::Reciprocal { input }
            | Scale::Table { input, .. }
            | Scale::Rtd { input, .. }
            | Scale::Thermistor { input, .. }
            | Scale::Thermocouple { input, .. }
            | Scale::Strain { input, .. } => *input,
            Scale::Scaler(_) | Scale::Add { .. } | Scale::Subtract { .. } => RAW,
        }
    }
}

fn interp(x: &[f64], y: &[f64], v: f64) -> f64 {
    if x.is_empty() {
        return f64::NAN;
    }
    if v <= x[0] {
        return y[0];
    }
    if v >= x[x.len() - 1] {
        return y[y.len() - 1];
    }
    let j = x.partition_point(|k| *k <= v);
    let (x0, x1, y0, y1) = (x[j - 1], x[j], y[j - 1], y[j]);
    y0 + (y1 - y0) * (v - x0) / (x1 - x0)
}

fn adjust_lead(r: f64, exc_type: i64, config: i64, lead: f64) -> f64 {
    if config == 3 {
        r - lead
    } else if exc_type == CURRENT_EXCITATION && config == 2 {
        r - 2.0 * lead
    } else {
        r
    }
}

/// Callendar-Van Dusen: R(T) = R0 [1 + A T + B T^2 + C (T - 100) T^3] (C only below 0 degC).
fn rtd_temperature(r: f64, r0: f64, a: f64, b: f64, c: f64) -> f64 {
    if r >= r0 {
        return (-a + (a * a - 4.0 * b * (1.0 - r / r0)).sqrt()) / (2.0 * b);
    }
    // Below 0 degC: Newton on the quartic, from the quadratic solution.
    let f = |t: f64| r0 * (1.0 + a * t + b * t * t + c * (t - 100.0) * t * t * t) - r;
    let df = |t: f64| r0 * (a + 2.0 * b * t + c * (4.0 * t * t * t - 300.0 * t * t));
    let mut t = (-a + (a * a - 4.0 * b * (1.0 - r / r0)).sqrt()) / (2.0 * b);
    if !t.is_finite() {
        t = (r / r0 - 1.0) / a;
    }
    for _ in 0..50 {
        let d = df(t);
        if d == 0.0 {
            break;
        }
        let step = f(t) / d;
        t -= step;
        if step.abs() < 1e-12 {
            break;
        }
    }
    t
}

#[allow(clippy::too_many_arguments)]
fn strain(
    cfg: StrainCfg,
    vo: f64,
    nu: f64,
    gage_r: f64,
    lead: f64,
    gf: f64,
    gain: f64,
    vex: f64,
) -> f64 {
    let lead_adj = 1.0 / (1.0 + lead / gage_r);
    match cfg {
        StrainCfg::FullBridge1 => vo * (-gain / (vex * gf)),
        StrainCfg::FullBridge2 => vo * (-gain * 2.0 / (vex * gf * (1.0 + nu))),
        StrainCfg::FullBridge3 => {
            let k = -0.5 / gain;
            vo / (vo * k * (1.0 - nu) * gf + k * vex * gf * (1.0 + nu))
        }
        StrainCfg::HalfBridge1 => {
            let k = -gf * vex * lead_adj / (4.0 * gain);
            vo / (vo * k * 2.0 * (1.0 - nu) / vex + k * (1.0 + nu))
        }
        StrainCfg::HalfBridge2 => vo * (-2.0 * gain / (gf * vex * lead_adj)),
        StrainCfg::QuarterBridge => {
            (1.0 / (vo * 2.0 / vex + 1.0) - 1.0) * 2.0 * gain / (gf * lead_adj)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn props(v: Value) -> Vec<(String, Value)> {
        v.as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    }

    fn scale(p: Value, data: &[f64]) -> Vec<f64> {
        let s = Scaling::find(&props(p), &[], &[]).unwrap().unwrap();
        s.apply(Some(data), &HashMap::new()).unwrap()
    }

    fn close(a: &[f64], b: &[f64], tol: f64) {
        assert_eq!(a.len(), b.len());
        for (x, y) in a.iter().zip(b) {
            assert!((x - y).abs() < tol, "{a:?} vs {b:?}");
        }
    }

    // Expected values below are the npTDMS test-suite values for the same properties (nptdms/test/test_scaling.py).
    #[test]
    fn polynomial_and_linear() {
        let p = json!({"NI_Number_Of_Scales": 1, "NI_Scale[0]_Scale_Type": "Polynomial",
            "NI_Scale[0]_Polynomial_Coefficients[0]": 10.0, "NI_Scale[0]_Polynomial_Coefficients[1]": 1.0,
            "NI_Scale[0]_Polynomial_Coefficients[2]": 2.0, "NI_Scale[0]_Polynomial_Coefficients[3]": 3.0});
        close(&scale(p, &[1.0, 2.0, 3.0]), &[16.0, 44.0, 112.0], 1e-9);
        let p = json!({"NI_Number_Of_Scales": 2, "NI_Scale[0]_Scale_Type": "Linear", "NI_Scale[0]_Linear_Slope": 2.0,
            "NI_Scale[0]_Linear_Y_Intercept": 1.0, "NI_Scale[0]_Linear_Input_Source": RAW,
            "NI_Scale[1]_Scale_Type": "Linear", "NI_Scale[1]_Linear_Slope": 3.0,
            "NI_Scale[1]_Linear_Y_Intercept": 0.0, "NI_Scale[1]_Linear_Input_Source": 0});
        close(&scale(p, &[1.0, 2.0]), &[9.0, 15.0], 1e-9);
    }

    #[test]
    fn rtd_positive_and_negative() {
        let p = |config: i64, lead: f64| {
            json!({"NI_Number_Of_Scales": 1, "NI_Scale[0]_Scale_Type": "RTD", "NI_Scale[0]_RTD_Current_Excitation": 0.001,
                "NI_Scale[0]_RTD_R0_Nominal_Resistance": 100.0, "NI_Scale[0]_RTD_A": 0.0039083, "NI_Scale[0]_RTD_B": -5.775e-07,
                "NI_Scale[0]_RTD_C": -4.183e-12, "NI_Scale[0]_RTD_Lead_Wire_Resistance": lead,
                "NI_Scale[0]_RTD_Resistance_Configuration": config, "NI_Scale[0]_RTD_Input_Source": RAW})
        };
        close(
            &scale(p(2, 100.0), &[0.5, 0.6]),
            &[557.6879004146, 882.7374139697],
            1e-3,
        );
        close(
            &scale(p(3, 100.0), &[0.5, 0.6]),
            &[882.7374139697, 1256.896275222],
            1e-3,
        );
        close(
            &scale(p(2, 0.0), &[0.08, 0.09, 0.095, 0.1, 0.12, 0.24]),
            &[-50.77114, -25.48835, -12.76894, 0.0, 51.56605, 379.49189],
            1e-4,
        );
    }

    #[test]
    fn thermocouple_both_directions() {
        let p = |dir: i64| {
            json!({"NI_Number_Of_Scales": 1, "NI_Scale[0]_Scale_Type": "Thermocouple",
                "NI_Scale[0]_Thermocouple_Thermocouple_Type": 10073, "NI_Scale[0]_Thermocouple_Scaling_Direction": dir,
                "NI_Scale[0]_Thermocouple_Input_Source": RAW})
        };
        close(
            &scale(p(0), &[0.0, 10.0, 100.0, 1000.0]),
            &[0.0, 0.250843, 2.508899, 24.983648],
            1e-3,
        );
        close(
            &scale(p(1), &[0.0, 10.0, 50.0, 100.0]),
            &[0.0, 396.8619078, 2023.0778862, 4096.2302187],
            1e-3,
        );
    }

    #[test]
    fn table_add_subtract_and_scalers() {
        let p = json!({"NI_Number_Of_Scales": 4, "NI_Scale[1]_Scale_Type": "Table",
            "NI_Scale[1]_Table_Pre_Scaled_Values_Size": 3, "NI_Scale[1]_Table_Scaled_Values_Size": 3,
            "NI_Scale[1]_Table_Pre_Scaled_Values[0]": 4.0, "NI_Scale[1]_Table_Pre_Scaled_Values[1]": 2.0,
            "NI_Scale[1]_Table_Pre_Scaled_Values[2]": 0.0, "NI_Scale[1]_Table_Scaled_Values[0]": 40.0,
            "NI_Scale[1]_Table_Scaled_Values[1]": 20.0, "NI_Scale[1]_Table_Scaled_Values[2]": 0.0,
            "NI_Scale[1]_Table_Input_Source": 0, "NI_Scale[2]_Scale_Type": "Add",
            "NI_Scale[2]_Add_Left_Operand_Input_Source": 0, "NI_Scale[2]_Add_Right_Operand_Input_Source": 1,
            "NI_Scale[3]_Scale_Type": "Subtract", "NI_Scale[3]_Subtract_Left_Operand_Input_Source": 0,
            "NI_Scale[3]_Subtract_Right_Operand_Input_Source": 2});
        let s = Scaling::find(&props(p), &[], &[]).unwrap().unwrap();
        assert_eq!(s.inputs(), (vec![0], false));
        let sc = HashMap::from([(0u32, vec![1.0, 3.0, 5.0])]);
        // scale1 = table(x) = 10x clamped at 40; add = x + 10x; subtract = add - x = table.
        close(&s.apply(None, &sc).unwrap(), &[10.0, 30.0, 40.0], 1e-9);
    }
}
