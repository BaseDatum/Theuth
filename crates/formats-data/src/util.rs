//! Small shared helpers: error mapping, JSON argument access, number formatting.

use formats::FmtError;
use serde_json::Value;
use std::fmt::Display;

pub(crate) fn perr<E: Display>(e: E) -> FmtError {
    FmtError::Parse(e.to_string())
}

pub(crate) fn oerr<E: Display>(e: E) -> FmtError {
    FmtError::Other(e.to_string())
}

pub(crate) fn arg_str<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key).and_then(Value::as_str)
}

pub(crate) fn arg_usize(args: &Value, key: &str) -> Result<Option<usize>, FmtError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_u64()
            .map(|n| Some(n as usize))
            .ok_or_else(|| FmtError::Args(format!("`{key}` must be a non-negative integer"))),
    }
}

pub(crate) fn arg_bool(args: &Value, key: &str) -> bool {
    args.get(key).and_then(Value::as_bool).unwrap_or(false)
}

/// A string or a list of strings.
pub(crate) fn arg_strs(args: &Value, key: &str) -> Result<Option<Vec<String>>, FmtError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(vec![s.clone()])),
        Some(Value::Array(a)) => a
            .iter()
            .map(|v| {
                v.as_str()
                    .map(str::to_string)
                    .ok_or_else(|| FmtError::Args(format!("`{key}` must hold strings")))
            })
            .collect::<Result<Vec<_>, _>>()
            .map(Some),
        Some(_) => Err(FmtError::Args(format!(
            "`{key}` must be a string or a list of strings"
        ))),
    }
}

/// JSON number for an f64; NaN and infinities become strings so the summary stays valid JSON.
pub(crate) fn num(v: f64) -> Value {
    serde_json::Number::from_f64(v)
        .map(Value::Number)
        .unwrap_or_else(|| Value::String(v.to_string()))
}

/// Compact label for axis ticks and bin edges.
pub(crate) fn short_num(v: f64) -> String {
    if v == 0.0 || !v.is_finite() {
        return format!("{v}");
    }
    let a = v.abs();
    if !(1e-3..1e6).contains(&a) {
        format!("{v:.3e}")
    } else {
        let s = format!("{v:.4}");
        let s = s.trim_end_matches('0').trim_end_matches('.');
        s.to_string()
    }
}

/// Running numeric statistics (Welford).
#[derive(Clone, Debug, Default)]
pub(crate) struct Stats {
    pub count: u64,
    pub nulls: u64,
    pub nan: u64,
    pub min: f64,
    pub max: f64,
    mean: f64,
    m2: f64,
    pub sum: f64,
}

impl Stats {
    pub fn push(&mut self, v: Option<f64>) {
        match v {
            None => self.nulls += 1,
            Some(x) if x.is_nan() => self.nan += 1,
            Some(x) => {
                if self.count == 0 {
                    self.min = x;
                    self.max = x;
                } else {
                    self.min = self.min.min(x);
                    self.max = self.max.max(x);
                }
                self.count += 1;
                self.sum += x;
                let d = x - self.mean;
                self.mean += d / self.count as f64;
                self.m2 += d * (x - self.mean);
            }
        }
    }
    pub fn mean(&self) -> Option<f64> {
        (self.count > 0).then_some(self.mean)
    }
    pub fn std(&self) -> Option<f64> {
        (self.count > 1).then(|| (self.m2 / (self.count - 1) as f64).sqrt())
    }
    pub fn to_json(&self) -> Value {
        let mut m = serde_json::Map::new();
        m.insert("count".into(), self.count.into());
        m.insert("nulls".into(), self.nulls.into());
        if self.nan > 0 {
            m.insert("nan".into(), self.nan.into());
        }
        if self.count > 0 {
            m.insert("min".into(), num(self.min));
            m.insert("max".into(), num(self.max));
            m.insert("mean".into(), num(self.mean));
            m.insert("sum".into(), num(self.sum));
        }
        if let Some(s) = self.std() {
            m.insert("std".into(), num(s));
        }
        Value::Object(m)
    }
}

/// Deterministic xorshift for sampling (reproducible with `seed`).
pub(crate) struct Rng(u64);
impl Rng {
    pub fn new(seed: u64) -> Self {
        Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }
    pub fn below(&mut self, n: u64) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x % n.max(1)
    }
}

pub(crate) fn file_size(path: &std::path::Path) -> u64 {
    std::fs::metadata(path).map(|m| m.len()).unwrap_or(0)
}

pub(crate) fn ext_of(path: &std::path::Path) -> String {
    path.extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default()
}

pub(crate) fn stem_of(path: &std::path::Path) -> String {
    path.file_stem()
        .and_then(|e| e.to_str())
        .unwrap_or("data")
        .to_string()
}
