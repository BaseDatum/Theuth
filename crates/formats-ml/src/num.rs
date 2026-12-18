//! Bounded numeric statistics over raw little/big-endian element bytes (safetensors, npy).

use std::io::Read;

use serde_json::{Value, json};

/// A scalar element type the stats reader can decode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Num {
    Bool,
    U8,
    I8,
    U16,
    I16,
    U32,
    I32,
    U64,
    I64,
    F16,
    BF16,
    F32,
    F64,
}

impl Num {
    pub(crate) fn size(self) -> usize {
        match self {
            Num::Bool | Num::U8 | Num::I8 => 1,
            Num::U16 | Num::I16 | Num::F16 | Num::BF16 => 2,
            Num::U32 | Num::I32 | Num::F32 => 4,
            Num::U64 | Num::I64 | Num::F64 => 8,
        }
    }

    fn decode(self, b: &[u8], le: bool) -> f64 {
        macro_rules! get {
            ($t:ty) => {{
                let a = b.try_into().unwrap_or_default();
                if le {
                    <$t>::from_le_bytes(a)
                } else {
                    <$t>::from_be_bytes(a)
                }
            }};
        }
        match self {
            Num::Bool => f64::from(u8::from(b[0] != 0)),
            Num::U8 => f64::from(b[0]),
            Num::I8 => f64::from(b[0] as i8),
            Num::U16 => f64::from(get!(u16)),
            Num::I16 => f64::from(get!(i16)),
            Num::U32 => f64::from(get!(u32)),
            Num::I32 => f64::from(get!(i32)),
            Num::U64 => get!(u64) as f64,
            Num::I64 => get!(i64) as f64,
            Num::F16 => f64::from(half::f16::from_bits(get!(u16)).to_f32()),
            Num::BF16 => f64::from(half::bf16::from_bits(get!(u16)).to_f32()),
            Num::F32 => f64::from(get!(f32)),
            Num::F64 => get!(f64),
        }
    }
}

/// Stats over the first `count` elements of `r`.
pub(crate) fn stats(
    r: &mut impl Read,
    num: Num,
    le: bool,
    count: u64,
    total: u128,
) -> std::io::Result<Value> {
    let size = num.size();
    let mut buf = vec![0u8; size * 8192];
    let mut left = count;
    let (mut n, mut nan, mut inf, mut zeros) = (0u64, 0u64, 0u64, 0u64);
    let (mut min, mut max, mut mean, mut m2) = (f64::INFINITY, f64::NEG_INFINITY, 0.0f64, 0.0f64);
    while left > 0 {
        let want = (left.min(8192) as usize) * size;
        r.read_exact(&mut buf[..want])?;
        for c in buf[..want].chunks_exact(size) {
            let x = num.decode(c, le);
            if x.is_nan() {
                nan += 1;
                continue;
            }
            if x.is_infinite() {
                inf += 1;
                continue;
            }
            if x == 0.0 {
                zeros += 1;
            }
            n += 1;
            min = min.min(x);
            max = max.max(x);
            let d = x - mean;
            mean += d / n as f64;
            m2 += d * (x - mean);
        }
        left -= (want / size) as u64;
    }
    let f = |x: f64| serde_json::Number::from_f64(x).map_or(Value::Null, Value::Number);
    let mut v = json!({
        "sampled": count,
        "of": u64::try_from(total).unwrap_or(u64::MAX),
        "nan": nan,
        "inf": inf,
        "zeros": zeros,
    });
    if n > 0 {
        v["min"] = f(min);
        v["max"] = f(max);
        v["mean"] = f(mean);
        v["std"] = f((m2 / n as f64).sqrt());
    }
    if u128::from(count) < total {
        v["note"] = json!("statistics of the leading elements only (raise `sample` to read more)");
    }
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn f16_and_be_i16() {
        let mut b = Vec::new();
        for x in [1.0f32, -2.0, 3.0] {
            b.extend_from_slice(&half::f16::from_f32(x).to_bits().to_le_bytes());
        }
        let v = stats(&mut &b[..], Num::F16, true, 3, 3).unwrap();
        assert_eq!(v["min"], -2.0);
        assert_eq!(v["max"], 3.0);
        let be: Vec<u8> = [-5i16, 7].iter().flat_map(|x| x.to_be_bytes()).collect();
        let v = stats(&mut &be[..], Num::I16, false, 2, 10).unwrap();
        assert_eq!(v["min"], -5.0);
        assert!(v["note"].is_string());
    }
}
