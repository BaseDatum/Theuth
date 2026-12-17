//! A decoding-oriented model of a DBC database built from `can_dbc`, plus bit-level signal extraction.

use can_dbc::{
    AttributeDefinition, AttributeValue, AttributeValueType, ByteOrder, Comment, MessageId,
    MultiplexIndicator, NumericValue, SignalExtendedValueType, ValueDescription, ValueType,
};
use formats::FmtError;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::Path;

use crate::{id_hex, json_num};

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Mux {
    Plain,
    Multiplexor,
    Multiplexed(u64),
    Both(u64),
}

impl Mux {
    pub(crate) fn label(&self) -> String {
        match self {
            Mux::Plain => String::new(),
            Mux::Multiplexor => "M".into(),
            Mux::Multiplexed(v) => format!("m{v}"),
            Mux::Both(v) => format!("m{v}M"),
        }
    }
    pub(crate) fn mux_value(&self) -> Option<u64> {
        match self {
            Mux::Multiplexed(v) | Mux::Both(v) => Some(*v),
            _ => None,
        }
    }
    pub(crate) fn is_switch(&self) -> bool {
        matches!(self, Mux::Multiplexor | Mux::Both(_))
    }
}

/// Extended multiplexing (`SG_MUL_VAL_`): multiplexor name and accepted raw ranges.
pub(crate) type ExtMux = Vec<(String, Vec<(u64, u64)>)>;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Sig {
    pub name: String,
    pub start: u64,
    pub size: u64,
    pub little_endian: bool,
    pub signed: bool,
    /// 32 or 64 for IEEE floats (`SIG_VALTYPE_`).
    pub float_bits: Option<u8>,
    pub factor: f64,
    pub offset: f64,
    pub min: f64,
    pub max: f64,
    pub unit: String,
    pub receivers: Vec<String>,
    pub mux: Mux,
    pub comment: Option<String>,
    pub values: Vec<(i64, String)>,
    /// Extended multiplexing (`SG_MUL_VAL_`): multiplexor name and accepted raw ranges.
    pub ext_mux: ExtMux,
    pub attrs: Vec<(String, Value)>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Msg {
    pub id: u32,
    pub ext: bool,
    pub name: String,
    pub size: u64,
    pub sender: Option<String>,
    pub signals: Vec<Sig>,
    pub comment: Option<String>,
    pub attrs: Vec<(String, Value)>,
}

impl Msg {
    pub(crate) fn id_hex(&self) -> String {
        id_hex(self.id, self.ext)
    }
    /// The id as written in the DBC (bit 31 set for extended ids).
    pub(crate) fn raw_id(&self) -> u32 {
        if self.ext {
            self.id | 0x8000_0000
        } else {
            self.id
        }
    }
    pub(crate) fn is_multiplexed(&self) -> bool {
        self.signals.iter().any(|s| s.mux != Mux::Plain)
    }
    pub(crate) fn cycle_ms(&self) -> Option<f64> {
        self.attrs
            .iter()
            .find(|(k, _)| k == "GenMsgCycleTime")
            .and_then(|(_, v)| v.as_f64())
    }
    pub(crate) fn signal(&self, name: &str) -> Option<&Sig> {
        self.signals.iter().find(|s| s.name == name)
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Db {
    pub version: String,
    pub nodes: Vec<String>,
    pub node_comments: HashMap<String, String>,
    pub node_attrs: Vec<(String, String, Value)>,
    pub msgs: Vec<Msg>,
    pub value_tables: Vec<(String, Vec<(i64, String)>)>,
    pub attr_defs: Vec<Value>,
    pub db_attrs: Vec<(String, Value)>,
    pub db_comment: Option<String>,
    pub bit_timing: Option<Vec<u64>>,
    pub env_vars: Vec<String>,
    pub signal_groups: usize,
    by_id: HashMap<(u32, bool), usize>,
}

pub(crate) fn num(v: &NumericValue) -> f64 {
    match v {
        NumericValue::Uint(u) => *u as f64,
        NumericValue::Int(i) => *i as f64,
        NumericValue::Double(d) => *d,
    }
}

pub(crate) fn attr_json(v: &AttributeValue) -> Value {
    match v {
        AttributeValue::Uint(u) => json!(u),
        AttributeValue::Int(i) => json!(i),
        AttributeValue::Double(d) => json_num(*d),
        AttributeValue::String(s) => json!(s),
    }
}

fn split_id(id: MessageId) -> (u32, bool) {
    match id {
        MessageId::Standard(v) => (u32::from(v), false),
        MessageId::Extended(v) => (v, true),
    }
}

fn attr_type_json(t: &AttributeValueType) -> Value {
    match t {
        AttributeValueType::Int(a, b) => {
            json!({"type": "int", "min": json_num(num(a)), "max": json_num(num(b))})
        }
        AttributeValueType::Hex(a, b) => {
            json!({"type": "hex", "min": json_num(num(a)), "max": json_num(num(b))})
        }
        AttributeValueType::Float(a, b) => {
            json!({"type": "float", "min": json_num(num(a)), "max": json_num(num(b))})
        }
        AttributeValueType::String => json!({"type": "string"}),
        AttributeValueType::Enum(v) => json!({"type": "enum", "values": v}),
    }
}

impl Db {
    pub(crate) fn parse_text(text: &str) -> Result<Self, FmtError> {
        let dbc = can_dbc::Dbc::try_from(text).map_err(|e| FmtError::Parse(format!("dbc: {e}")))?;
        Ok(Self::from_dbc(&dbc))
    }

    pub(crate) fn load(path: &Path) -> Result<Self, FmtError> {
        let (text, _) = crate::read_text(path)?;
        Self::parse_text(&text)
    }

    fn from_dbc(d: &can_dbc::Dbc) -> Self {
        let mut msg_comments: HashMap<(u32, bool), String> = HashMap::new();
        let mut sig_comments: HashMap<(u32, bool, String), String> = HashMap::new();
        let mut node_comments = HashMap::new();
        let mut db_comment = None;
        for c in &d.comments {
            match c {
                Comment::Message { id, comment } => {
                    msg_comments.insert(split_id(*id), comment.clone());
                }
                Comment::Signal {
                    message_id,
                    name,
                    comment,
                } => {
                    let (i, e) = split_id(*message_id);
                    sig_comments.insert((i, e, name.clone()), comment.clone());
                }
                Comment::Node { name, comment } => {
                    node_comments.insert(name.clone(), comment.clone());
                }
                Comment::Plain { comment } => db_comment = Some(comment.clone()),
                Comment::EnvVar { .. } => {}
            }
        }
        let mut sig_values: HashMap<(u32, bool, String), Vec<(i64, String)>> = HashMap::new();
        for v in &d.value_descriptions {
            if let ValueDescription::Signal {
                message_id,
                name,
                value_descriptions,
            } = v
            {
                let (i, e) = split_id(*message_id);
                sig_values.insert(
                    (i, e, name.clone()),
                    value_descriptions
                        .iter()
                        .map(|x| (x.id, x.description.clone()))
                        .collect(),
                );
            }
        }
        let mut float_bits: HashMap<(u32, bool, String), u8> = HashMap::new();
        for v in &d.signal_extended_value_type_list {
            let (i, e) = split_id(v.message_id);
            let b = match v.signal_extended_value_type {
                SignalExtendedValueType::IEEEfloat32Bit => 32,
                SignalExtendedValueType::IEEEdouble64bit => 64,
                SignalExtendedValueType::SignedOrUnsignedInteger => continue,
            };
            float_bits.insert((i, e, v.signal_name.clone()), b);
        }
        let mut ext_mux: HashMap<(u32, bool, String), ExtMux> = HashMap::new();
        for x in &d.extended_multiplex {
            let (i, e) = split_id(x.message_id);
            ext_mux
                .entry((i, e, x.signal_name.clone()))
                .or_default()
                .push((
                    x.multiplexor_signal_name.clone(),
                    x.mappings
                        .iter()
                        .map(|m| (m.min_value, m.max_value))
                        .collect(),
                ));
        }
        let mut msg_attrs: HashMap<(u32, bool), Vec<(String, Value)>> = HashMap::new();
        for a in &d.attribute_values_message {
            msg_attrs
                .entry(split_id(a.message_id))
                .or_default()
                .push((a.name.clone(), attr_json(&a.value)));
        }
        let mut sig_attrs: HashMap<(u32, bool, String), Vec<(String, Value)>> = HashMap::new();
        for a in &d.attribute_values_signal {
            let (i, e) = split_id(a.message_id);
            sig_attrs
                .entry((i, e, a.signal_name.clone()))
                .or_default()
                .push((a.name.clone(), attr_json(&a.value)));
        }
        // Defaults for message/signal attributes so `cycle_ms` works when only BA_DEF_DEF_ is set.
        let defaults: HashMap<&str, Value> = d
            .attribute_defaults
            .iter()
            .map(|a| (a.name.as_str(), attr_json(&a.value)))
            .collect();
        let msg_attr_names: Vec<&str> = d
            .attribute_definitions
            .iter()
            .filter_map(|a| {
                if let AttributeDefinition::Message(n, _) = a {
                    Some(n.as_str())
                } else {
                    None
                }
            })
            .collect();

        let msgs: Vec<Msg> = d
            .messages
            .iter()
            .map(|m| {
                let (id, ext) = split_id(m.id);
                let mut attrs = msg_attrs.remove(&(id, ext)).unwrap_or_default();
                for n in &msg_attr_names {
                    if !attrs.iter().any(|(k, _)| k == n) {
                        if let Some(v) = defaults.get(n) {
                            if *n == "GenMsgCycleTime" {
                                attrs.push(((*n).to_string(), v.clone()));
                            }
                        }
                    }
                }
                let signals = m
                    .signals
                    .iter()
                    .map(|s| {
                        let key = (id, ext, s.name.clone());
                        Sig {
                            name: s.name.clone(),
                            start: s.start_bit,
                            size: s.size,
                            little_endian: s.byte_order == ByteOrder::LittleEndian,
                            signed: s.value_type == ValueType::Signed,
                            float_bits: float_bits.get(&key).copied(),
                            factor: s.factor,
                            offset: s.offset,
                            min: num(&s.min),
                            max: num(&s.max),
                            unit: s.unit.clone(),
                            receivers: s
                                .receivers
                                .iter()
                                .filter(|r| r.as_str() != "Vector__XXX")
                                .cloned()
                                .collect(),
                            mux: match s.multiplexer_indicator {
                                MultiplexIndicator::Plain => Mux::Plain,
                                MultiplexIndicator::Multiplexor => Mux::Multiplexor,
                                MultiplexIndicator::MultiplexedSignal(v) => Mux::Multiplexed(v),
                                MultiplexIndicator::MultiplexorAndMultiplexedSignal(v) => {
                                    Mux::Both(v)
                                }
                            },
                            comment: sig_comments.get(&key).cloned(),
                            values: sig_values.get(&key).cloned().unwrap_or_default(),
                            ext_mux: ext_mux.get(&key).cloned().unwrap_or_default(),
                            attrs: sig_attrs.get(&key).cloned().unwrap_or_default(),
                        }
                    })
                    .collect();
                Msg {
                    id,
                    ext,
                    name: m.name.clone(),
                    size: m.size,
                    sender: m.transmitter.clone().filter(|t| t != "Vector__XXX"),
                    signals,
                    comment: msg_comments.get(&(id, ext)).cloned(),
                    attrs,
                }
            })
            .collect();
        let by_id = msgs
            .iter()
            .enumerate()
            .map(|(i, m)| ((m.id, m.ext), i))
            .collect();
        let attr_defs = d
            .attribute_definitions
            .iter()
            .map(|a| {
                let (obj, name, t) = match a {
                    AttributeDefinition::Message(n, t) => ("message", n, t),
                    AttributeDefinition::Node(n, t) => ("node", n, t),
                    AttributeDefinition::Signal(n, t) => ("signal", n, t),
                    AttributeDefinition::EnvironmentVariable(n, t) => ("env_var", n, t),
                    AttributeDefinition::Plain(n, t) => ("database", n, t),
                };
                let mut v = json!({"name": name, "object": obj, "value_type": attr_type_json(t)});
                if let Some(dflt) = defaults.get(name.as_str()) {
                    v["default"] = dflt.clone();
                }
                v
            })
            .collect();
        Db {
            version: d.version.0.clone(),
            nodes: d.nodes.iter().map(|n| n.0.clone()).collect(),
            node_comments,
            node_attrs: d
                .attribute_values_node
                .iter()
                .map(|a| (a.node_name.clone(), a.name.clone(), attr_json(&a.value)))
                .collect(),
            msgs,
            value_tables: d
                .value_tables
                .iter()
                .map(|t| {
                    (
                        t.name.clone(),
                        t.descriptions
                            .iter()
                            .map(|x| (x.id, x.description.clone()))
                            .collect(),
                    )
                })
                .collect(),
            attr_defs,
            db_attrs: d
                .attribute_values_database
                .iter()
                .map(|a| (a.name.clone(), attr_json(&a.value)))
                .collect(),
            db_comment,
            bit_timing: d
                .bit_timing
                .as_ref()
                .map(|b| b.iter().map(|x| x.0).collect()),
            env_vars: d
                .environment_variables
                .iter()
                .map(|e| e.name.clone())
                .collect(),
            signal_groups: d.signal_groups.len(),
            by_id,
        }
    }

    pub(crate) fn message(&self, id: u32, ext: bool) -> Option<&Msg> {
        self.by_id.get(&(id, ext)).map(|&i| &self.msgs[i])
    }

    /// Index into `msgs` of the message with this id.
    pub(crate) fn message_index(&self, id: u32, ext: bool) -> Option<usize> {
        self.by_id.get(&(id, ext)).copied()
    }

    /// Find a message by name (case-insensitive) or id (`0x1F0`, `496`; DBC raw ids with bit 31 also accepted).
    pub(crate) fn find_message(&self, key: &str) -> Option<&Msg> {
        let k = key.trim();
        if let Some(m) = self
            .msgs
            .iter()
            .find(|m| m.name == k)
            .or_else(|| self.msgs.iter().find(|m| m.name.eq_ignore_ascii_case(k)))
        {
            return Some(m);
        }
        let n = crate::parse_num_str(k.trim_end_matches(['x', 'X']))?;
        let n = u32::try_from(n).ok()?;
        if n & 0x8000_0000 != 0 {
            return self.message(n & 0x1FFF_FFFF, true);
        }
        self.message(n, false).or_else(|| self.message(n, true))
    }

    /// Find a signal by `Message.Signal` or bare signal name (first match).
    pub(crate) fn find_signal(&self, key: &str) -> Option<(&Msg, &Sig)> {
        if let Some((m, s)) = key.split_once('.') {
            if let Some(msg) = self.find_message(m) {
                if let Some(sig) = msg.signal(s) {
                    return Some((msg, sig));
                }
            }
        }
        self.msgs.iter().find_map(|m| m.signal(key).map(|s| (m, s)))
    }

    pub(crate) fn signal_count(&self) -> usize {
        self.msgs.iter().map(|m| m.signals.len()).sum()
    }
}

/// Absolute bit positions (`byte * 8 + bit`) a signal occupies, in raw-value order from MSB to LSB for big-endian
/// and from LSB to MSB for little-endian. `None` when the layout leaves the payload of `len` bytes.
pub(crate) fn bit_positions(s: &Sig, len: usize) -> Option<Vec<u64>> {
    let mut out = Vec::with_capacity(s.size as usize);
    if s.little_endian {
        for i in 0..s.size {
            let p = s.start + i;
            if (p / 8) as usize >= len {
                return None;
            }
            out.push(p);
        }
    } else {
        let mut p = s.start as i64;
        for _ in 0..s.size {
            if p < 0 || (p / 8) as usize >= len {
                return None;
            }
            out.push(p as u64);
            if p % 8 == 0 {
                p += 15;
            } else {
                p -= 1;
            }
        }
    }
    Some(out)
}

/// MSB and LSB bit positions of a signal (for the layout view).
pub(crate) fn msb_lsb(s: &Sig, len: usize) -> Option<(u64, u64)> {
    let p = bit_positions(s, len)?;
    let (a, b) = (*p.first()?, *p.last()?);
    Some(if s.little_endian { (b, a) } else { (a, b) })
}

/// The raw unsigned value of a signal in `data`, or `None` if the payload is too short.
pub(crate) fn raw_value(s: &Sig, data: &[u8]) -> Option<u64> {
    if s.size == 0 || s.size > 64 {
        return None;
    }
    let bit = |p: u64| (data[(p / 8) as usize] >> (p % 8)) & 1;
    let mut v: u64 = 0;
    if s.little_endian {
        if (s.start + s.size).div_ceil(8) as usize > data.len() {
            return None;
        }
        for i in 0..s.size {
            v |= u64::from(bit(s.start + i)) << i;
        }
    } else {
        let mut p = s.start as i64;
        for _ in 0..s.size {
            if p < 0 || (p / 8) as usize >= data.len() {
                return None;
            }
            v = (v << 1) | u64::from(bit(p as u64));
            if p % 8 == 0 {
                p += 15;
            } else {
                p -= 1;
            }
        }
    }
    Some(v)
}

/// Raw value as a number (sign-extended / IEEE float) before scaling.
pub(crate) fn raw_number(s: &Sig, raw: u64) -> f64 {
    match s.float_bits {
        Some(32) => f64::from(f32::from_bits(raw as u32)),
        Some(64) => f64::from_bits(raw),
        _ if s.signed && s.size < 64 && (raw >> (s.size - 1)) & 1 == 1 => {
            (raw as i64 - (1i64 << s.size)) as f64
        }
        _ if s.signed => raw as i64 as f64,
        _ => raw as f64,
    }
}

/// One decoded signal value.
pub(crate) struct Decoded<'a> {
    pub sig: &'a Sig,
    pub raw: f64,
    pub value: f64,
    pub label: Option<&'a str>,
}

/// Decode every active signal of `m` from `data`, honouring simple and extended multiplexing.
pub(crate) fn decode<'a>(m: &'a Msg, data: &[u8]) -> Vec<Decoded<'a>> {
    let muxed = m.is_multiplexed();
    let switches: HashMap<&str, u64> = if muxed {
        m.signals
            .iter()
            .filter(|s| s.mux.is_switch())
            .filter_map(|s| Some((s.name.as_str(), raw_value(s, data)?)))
            .collect()
    } else {
        HashMap::new()
    };
    let main_switch = m
        .signals
        .iter()
        .find(|s| s.mux == Mux::Multiplexor)
        .map(|s| s.name.as_str());
    let mut out = Vec::with_capacity(m.signals.len());
    for s in &m.signals {
        if let Some(want) = s.mux.mux_value() {
            let active = if !s.ext_mux.is_empty() {
                s.ext_mux.iter().all(|(sw, ranges)| {
                    switches
                        .get(sw.as_str())
                        .is_some_and(|v| ranges.iter().any(|(a, b)| v >= a && v <= b))
                })
            } else {
                main_switch
                    .and_then(|n| switches.get(n))
                    .is_some_and(|v| *v == want)
            };
            if !active {
                continue;
            }
        }
        let Some(raw) = raw_value(s, data) else {
            continue;
        };
        let r = raw_number(s, raw);
        let label = s
            .values
            .iter()
            .find(|(k, _)| *k as f64 == r)
            .map(|(_, l)| l.as_str());
        out.push(Decoded {
            sig: s,
            raw: r,
            value: r * s.factor + s.offset,
            label,
        });
    }
    out
}

pub(crate) fn sig_json(s: &Sig) -> Value {
    let mut v = json!({
        "name": s.name,
        "start_bit": s.start,
        "length": s.size,
        "byte_order": if s.little_endian { "little_endian" } else { "big_endian" },
        "signed": s.signed,
        "factor": json_num(s.factor),
        "offset": json_num(s.offset),
        "min": json_num(s.min),
        "max": json_num(s.max),
        "unit": s.unit,
        "receivers": s.receivers,
    });
    if let Some(b) = s.float_bits {
        v["float_bits"] = json!(b);
    }
    if s.mux != Mux::Plain {
        v["mux"] = json!(s.mux.label());
    }
    if !s.ext_mux.is_empty() {
        v["ext_mux"] = Value::Array(
            s.ext_mux
                .iter()
                .map(|(n, r)| json!({"switch": n, "ranges": r.iter().map(|(a, b)| json!([a, b])).collect::<Vec<_>>()}))
                .collect(),
        );
    }
    if let Some(c) = &s.comment {
        v["comment"] = json!(c);
    }
    if !s.values.is_empty() {
        v["values"] = values_json(&s.values);
    }
    if !s.attrs.is_empty() {
        v["attributes"] = attrs_json(&s.attrs);
    }
    v
}

pub(crate) fn values_json(vals: &[(i64, String)]) -> Value {
    Value::Object(
        vals.iter()
            .map(|(k, l)| (k.to_string(), json!(l)))
            .collect(),
    )
}

pub(crate) fn attrs_json(attrs: &[(String, Value)]) -> Value {
    Value::Object(attrs.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
}

pub(crate) fn msg_json(m: &Msg, with_signals: bool) -> Value {
    let mut v = json!({
        "id": m.id_hex(),
        "id_dec": m.id,
        "extended": m.ext,
        "name": m.name,
        "dlc": m.size,
        "sender": m.sender,
        "signal_count": m.signals.len(),
    });
    if m.size > 8 {
        v["can_fd"] = json!(true);
    }
    if let Some(c) = m.cycle_ms() {
        v["cycle_ms"] = json_num(c);
    }
    if m.is_multiplexed() {
        v["multiplexed"] = json!(true);
    }
    if let Some(c) = &m.comment {
        v["comment"] = json!(c);
    }
    if !m.attrs.is_empty() {
        v["attributes"] = attrs_json(&m.attrs);
    }
    if with_signals {
        v["signals"] = Value::Array(m.signals.iter().map(sig_json).collect());
    }
    v
}

/// `start|len@1+` DBC notation.
pub(crate) fn sig_notation(s: &Sig) -> String {
    format!(
        "{}|{}@{}{}",
        s.start,
        s.size,
        if s.little_endian { 1 } else { 0 },
        if s.signed { '-' } else { '+' }
    )
}

/// Parse a hex payload: "11 22 33", "112233", "11:22:33", "0x1122".
pub(crate) fn parse_hex_data(s: &str) -> Result<Vec<u8>, FmtError> {
    let clean: String = s
        .trim()
        .trim_start_matches("0x")
        .chars()
        .filter(|c| !matches!(c, ' ' | ':' | '-' | ',' | '.' | '_'))
        .collect();
    if !clean.len().is_multiple_of(2) || !clean.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(FmtError::Args(format!(
            "data {s:?} is not an even-length hex string"
        )));
    }
    Ok((0..clean.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&clean[i..i + 2], 16).unwrap_or(0))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sig(start: u64, size: u64, le: bool, signed: bool) -> Sig {
        Sig {
            name: "s".into(),
            start,
            size,
            little_endian: le,
            signed,
            float_bits: None,
            factor: 1.0,
            offset: 0.0,
            min: 0.0,
            max: 0.0,
            unit: String::new(),
            receivers: vec![],
            mux: Mux::Plain,
            comment: None,
            values: vec![],
            ext_mux: vec![],
            attrs: vec![],
        }
    }

    #[test]
    fn extracts_intel_and_motorola() {
        // Intel 12 bits from bit 4: data[0] high nibble = low nibble of value, data[1] = high 8 bits.
        let data = [0xA0, 0xBC, 0, 0, 0, 0, 0, 0];
        assert_eq!(raw_value(&sig(4, 12, true, false), &data), Some(0xBCA));
        // Motorola 16 bits, MSB at bit 7: bytes 0..2 big-endian.
        let data = [0x12, 0x34, 0, 0, 0, 0, 0, 0];
        assert_eq!(raw_value(&sig(7, 16, false, false), &data), Some(0x1234));
        // Motorola 12 bits with the MSB at bit 0 (cantools motohawk Temperature: 0|12@0-): bit 0, byte 1, then the top
        // three bits of byte 2.
        let data = [0x0B, 0xBC, 0xE0, 0, 0, 0, 0, 0];
        let s = sig(0, 12, false, true);
        assert_eq!(bit_positions(&s, 8).unwrap()[..3], [0, 15, 14]);
        assert_eq!(raw_value(&s, &data), Some(0xDE7));
        assert_eq!(raw_number(&s, 0xDE7), (0xDE7 - 0x1000) as f64);
        assert_eq!(raw_number(&sig(7, 8, false, true), 0xFF), -1.0);
        assert_eq!(raw_value(&sig(60, 8, true, false), &data), None);
    }
}
