//! The PLC program model shared by PLCopen XML and Structured Text: POUs, variables, data types, configurations,
//! tasks, plus the cross-reference and call analysis both formats feed.

use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Default, Serialize)]
pub struct Project {
    pub name: String,
    pub format: &'static str,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub header: BTreeMap<String, String>,
    pub data_types: Vec<DataType>,
    pub pous: Vec<Pou>,
    /// Top-level `VAR_GLOBAL` blocks (ST files).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub globals: Vec<Var>,
    pub configurations: Vec<Configuration>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct DataType {
    pub name: String,
    /// struct | enum | array | alias | subrange | pointer | string
    pub kind: String,
    /// Type text (alias target, array spec, …).
    pub base: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub members: Vec<Var>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub values: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub init: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Pou {
    pub name: String,
    /// program | function_block | function | method | action | class | interface
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub return_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extends: Option<String>,
    /// Owning POU for methods and actions.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    pub vars: Vec<Var>,
    /// ST | IL | FBD | LD | SFC | none
    pub lang: String,
    /// Body text for ST / IL bodies.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<Body>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub transitions: Vec<Body>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
    #[serde(skip)]
    pub span: Option<(usize, usize)>,
    #[serde(skip)]
    pub network: Option<crate::net::Network>,
    #[serde(skip)]
    pub refs: Vec<Xref>,
    #[serde(skip)]
    pub calls: Vec<Call>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Body {
    pub name: String,
    pub lang: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(skip)]
    pub network: Option<crate::net::Network>,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct Var {
    pub name: String,
    /// input | output | in_out | local | temp | external | global | stat | inst | config | access | member
    pub section: String,
    #[serde(rename = "type")]
    pub type_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub init: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub constant: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub retain: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub doc: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
    /// ST: byte span of the init expression, or the insertion point (start == end) before the `;`.
    #[serde(skip)]
    pub init_span: Option<(usize, usize)>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Configuration {
    pub name: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub globals: Vec<Var>,
    pub resources: Vec<Resource>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Resource {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub on: Option<String>,
    pub tasks: Vec<Task>,
    pub instances: Vec<Instance>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub globals: Vec<Var>,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct Task {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub interval: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub interval_ms: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub priority: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub single: Option<String>,
    /// ST: span of the INTERVAL value, or the insertion point before `)`.
    #[serde(skip)]
    pub interval_span: Option<(usize, usize)>,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct Instance {
    pub name: String,
    #[serde(rename = "type")]
    pub type_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum Access {
    Read,
    Write,
    Call,
}

impl Access {
    pub fn as_str(self) -> &'static str {
        match self {
            Access::Read => "read",
            Access::Write => "write",
            Access::Call => "call",
        }
    }
}

/// One variable access inside a POU body.
#[derive(Debug, Clone, Serialize)]
pub struct Xref {
    /// Root identifier (`motor` for `motor.speed[2]`).
    pub var: String,
    /// Full access path text.
    pub path: String,
    pub access: Access,
    /// Body the access is in: "body", an action, transition or SFC step name.
    pub context: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
}

/// One call site inside a POU body.
#[derive(Debug, Clone, Serialize)]
pub struct Call {
    /// Called POU / function name (instance calls resolved to the FB type).
    pub callee: String,
    /// The FB instance used, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instance: Option<String>,
    pub context: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
}

/// IEC 61131-3 standard functions and function blocks (used to tag call-graph nodes as library calls).
pub const STD_LIB: &[&str] = &[
    "ADD", "SUB", "MUL", "DIV", "MOD", "EXPT", "MOVE", "ABS", "SQRT", "LN", "LOG", "EXP", "SIN",
    "COS", "TAN", "ASIN", "ACOS", "ATAN", "ATAN2", "SEL", "MAX", "MIN", "LIMIT", "MUX", "GT", "GE",
    "EQ", "LE", "LT", "NE", "AND", "OR", "XOR", "NOT", "SHL", "SHR", "ROL", "ROR", "LEN", "LEFT",
    "RIGHT", "MID", "CONCAT", "INSERT", "DELETE", "REPLACE", "FIND", "TON", "TOF", "TP", "CTU",
    "CTD", "CTUD", "R_TRIG", "F_TRIG", "SR", "RS", "TRUNC", "ROUND", "SIZEOF", "ADR", "REF",
    "printf",
];

pub fn is_std(name: &str) -> bool {
    let up = name.to_ascii_uppercase();
    STD_LIB.iter().any(|s| s.eq_ignore_ascii_case(&up))
        || up.contains("_TO_")
        || up.starts_with("TO_")
        || up.starts_with("CTU_")
        || up.starts_with("CTD_")
        || up.starts_with("TON_")
        || up.starts_with("TOF_")
        || up.starts_with("TP_")
}

impl Project {
    pub fn pou(&self, name: &str) -> Option<&Pou> {
        self.pous.iter().find(|p| p.name.eq_ignore_ascii_case(name))
    }

    /// Every task with its configuration and resource names.
    pub fn tasks(&self) -> Vec<(&str, &str, &Task)> {
        let mut v = Vec::new();
        for c in &self.configurations {
            for r in &c.resources {
                for t in &r.tasks {
                    v.push((c.name.as_str(), r.name.as_str(), t));
                }
            }
        }
        v
    }

    /// All variables as (scope, var): POU vars, project globals, configuration and resource globals, type members.
    pub fn all_vars(&self) -> Vec<(String, &Var)> {
        let mut v = Vec::new();
        for g in &self.globals {
            v.push(("GLOBAL".to_string(), g));
        }
        for c in &self.configurations {
            for g in &c.globals {
                v.push((c.name.clone(), g));
            }
            for r in &c.resources {
                for g in &r.globals {
                    v.push((format!("{}.{}", c.name, r.name), g));
                }
            }
        }
        for p in &self.pous {
            for x in &p.vars {
                v.push((p.name.clone(), x));
            }
        }
        for t in &self.data_types {
            for m in &t.members {
                v.push((format!("TYPE {}", t.name), m));
            }
        }
        v
    }

    /// Call-graph edges (caller, callee, count) with callees resolved; plus the set of library callees.
    pub fn call_edges(&self) -> (Vec<(String, String, usize)>, BTreeSet<String>) {
        let mut edges: BTreeMap<(String, String), usize> = BTreeMap::new();
        let mut lib = BTreeSet::new();
        for p in &self.pous {
            for c in &p.calls {
                let callee = self
                    .pou(&c.callee)
                    .map(|q| q.name.clone())
                    .unwrap_or_else(|| c.callee.clone());
                if self.pou(&callee).is_none() {
                    lib.insert(callee.clone());
                }
                *edges.entry((p.name.clone(), callee)).or_default() += 1;
            }
        }
        (
            edges.into_iter().map(|((a, b), n)| (a, b, n)).collect(),
            lib,
        )
    }
}

/// Parse an IEC duration literal (`T#1h2m3s4ms`, `TIME#100ms`, `t#1.5s`) to milliseconds.
pub fn duration_ms(lit: &str) -> Option<f64> {
    let s = lit.trim();
    let (_, body) = s.split_once('#')?;
    let body = body.replace('_', "").to_ascii_lowercase();
    let (neg, body) = match body.strip_prefix('-') {
        Some(r) => (true, r.to_string()),
        None => (false, body),
    };
    let mut total = 0.0;
    let mut num = String::new();
    let mut chars = body.chars().peekable();
    let mut any = false;
    while let Some(c) = chars.next() {
        if c.is_ascii_digit() || c == '.' {
            num.push(c);
            continue;
        }
        let mut unit = c.to_string();
        while let Some(&d) = chars.peek() {
            if d.is_ascii_alphabetic() {
                unit.push(d);
                chars.next();
            } else {
                break;
            }
        }
        let v: f64 = num.parse().ok()?;
        num.clear();
        let mul = match unit.as_str() {
            "d" => 86_400_000.0,
            "h" => 3_600_000.0,
            "m" => 60_000.0,
            "s" => 1000.0,
            "ms" => 1.0,
            "us" => 0.001,
            "ns" => 0.000_001,
            _ => return None,
        };
        total += v * mul;
        any = true;
    }
    if !num.is_empty() || !any {
        return None;
    }
    Some(if neg { -total } else { total })
}

#[cfg(test)]
mod tests {
    #[test]
    fn durations() {
        assert_eq!(super::duration_ms("T#100ms"), Some(100.0));
        assert_eq!(super::duration_ms("TIME#1h2m3s"), Some(3_723_000.0));
        assert_eq!(super::duration_ms("t#1.5s"), Some(1500.0));
        assert_eq!(super::duration_ms("T#20"), None);
    }
}
