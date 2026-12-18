//! Packet filters: a boolean expression over predicates, built from a BPF-like text filter or from structured JSON
//! fields. Both forms compile to the same [`Expr`].

use crate::decode::{Decoded, FLAG_NAMES};
use formats::FmtError;
use serde_json::Value;
use std::net::IpAddr;
use std::time::Duration;

/// Text grammar, shown to agents in args_schema.
pub const GRAMMAR: &str = "BPF-like text filter. expr := term (('and'|'&&'|'or'|'||') term)*; term := ('not'|'!') term | '(' expr ')' | primitive. \
'and' binds tighter than 'or'. Primitives: a protocol name (eth, vlan, arp, ip/ipv4, ip6/ipv6, tcp, udp, icmp, icmpv6, igmp, dns, mdns, http, tls, dhcp, modbus); \
[src|dst] host ADDR; [src|dst] net CIDR (e.g. 10.0.0.0/8, fe80::/10); a bare ADDR or CIDR (= host/net); [src|dst] port N or N-M; [src|dst] ether host MAC; \
len OP N (OP one of > >= < <= = !=) or greater N / less N (frame length on the wire); flags F[,F...] (TCP flags all set; prefix ! for must be clear, e.g. flags syn,!ack); \
contains \"ascii\" or contains 0xHEX (payload bytes); after T / before T (T = seconds since the first packet, or an RFC 3339 timestamp); vlan N; iface N (pcapng interface id). \
Example: \"tcp and port 443 and host 10.0.0.5\", \"udp and (port 53 or port 5353) and not src net 192.168.0.0/16\".";

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Dir {
    Any,
    Src,
    Dst,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Cmp {
    Gt,
    Ge,
    Lt,
    Le,
    Eq,
    Ne,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TimeSpec {
    /// Seconds since the first packet.
    Rel(f64),
    /// Seconds since the Unix epoch.
    Abs(f64),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Cidr {
    pub addr: IpAddr,
    pub prefix: u8,
}

impl Cidr {
    pub fn parse(s: &str) -> Option<Cidr> {
        let (a, p) = match s.split_once('/') {
            Some((a, p)) => (a, Some(p.parse::<u8>().ok()?)),
            None => (s, None),
        };
        let addr: IpAddr = a.trim().parse().ok()?;
        let max = if addr.is_ipv4() { 32 } else { 128 };
        let prefix = p.unwrap_or(max);
        (prefix <= max).then_some(Cidr { addr, prefix })
    }
    pub fn contains(&self, ip: &IpAddr) -> bool {
        match (self.addr, ip) {
            (IpAddr::V4(n), IpAddr::V4(a)) => {
                let m = if self.prefix == 0 {
                    0
                } else {
                    u32::MAX << (32 - u32::from(self.prefix))
                };
                (u32::from(n) & m) == (u32::from(*a) & m)
            }
            (IpAddr::V6(n), IpAddr::V6(a)) => {
                let m = if self.prefix == 0 {
                    0
                } else {
                    u128::MAX << (128 - u32::from(self.prefix))
                };
                (u128::from(n) & m) == (u128::from(*a) & m)
            }
            _ => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Pred {
    Proto(String),
    Host(Dir, Cidr),
    Port(Dir, u16, u16),
    Mac(Dir, [u8; 6]),
    Len(Cmp, u32),
    Flags { set: u8, clear: u8 },
    Contains(Vec<u8>),
    After(TimeSpec),
    Before(TimeSpec),
    Vlan(u16),
    Iface(u32),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
    And(Vec<Expr>),
    Or(Vec<Expr>),
    Not(Box<Expr>),
    P(Pred),
}

/// What a predicate is evaluated against.
pub struct PktView<'a> {
    pub ts: Duration,
    pub first_ts: Duration,
    pub orig_len: u32,
    pub iface: u32,
    pub data: &'a [u8],
    pub d: &'a Decoded,
}

impl Expr {
    pub fn always() -> Expr {
        Expr::And(vec![])
    }
    pub fn is_always(&self) -> bool {
        matches!(self, Expr::And(v) if v.is_empty())
    }
    pub fn eval(&self, p: &PktView) -> bool {
        match self {
            Expr::And(v) => v.iter().all(|e| e.eval(p)),
            Expr::Or(v) => v.iter().any(|e| e.eval(p)),
            Expr::Not(e) => !e.eval(p),
            Expr::P(pr) => pr.eval(p),
        }
    }
    /// Whether the expression needs payload bytes beyond headers (decides nothing today; kept cheap).
    pub fn and(self, other: Expr) -> Expr {
        match (self, other) {
            (a, b) if b.is_always() => a,
            (a, b) if a.is_always() => b,
            (Expr::And(mut a), Expr::And(b)) => {
                a.extend(b);
                Expr::And(a)
            }
            (Expr::And(mut a), b) => {
                a.push(b);
                Expr::And(a)
            }
            (a, b) => Expr::And(vec![a, b]),
        }
    }
    /// Text form, BPF-like, for summaries.
    pub fn describe(&self) -> String {
        match self {
            Expr::And(v) if v.is_empty() => "all packets".into(),
            Expr::And(v) => v
                .iter()
                .map(|e| e.paren())
                .collect::<Vec<_>>()
                .join(" and "),
            Expr::Or(v) => v.iter().map(|e| e.paren()).collect::<Vec<_>>().join(" or "),
            Expr::Not(e) => format!("not {}", e.paren()),
            Expr::P(p) => p.describe(),
        }
    }
    fn paren(&self) -> String {
        match self {
            Expr::And(v) | Expr::Or(v) if v.len() > 1 => format!("({})", self.describe()),
            _ => self.describe(),
        }
    }
}

fn dir_word(d: Dir) -> &'static str {
    match d {
        Dir::Any => "",
        Dir::Src => "src ",
        Dir::Dst => "dst ",
    }
}

fn ts_secs(t: TimeSpec) -> String {
    match t {
        TimeSpec::Rel(s) => format!("{s}"),
        TimeSpec::Abs(s) => crate::util::iso_time(Duration::from_secs_f64(s.max(0.0))),
    }
}

impl Pred {
    fn describe(&self) -> String {
        match self {
            Pred::Proto(p) => p.clone(),
            Pred::Host(d, c) => {
                let max = if c.addr.is_ipv4() { 32 } else { 128 };
                if c.prefix == max {
                    format!("{}host {}", dir_word(*d), c.addr)
                } else {
                    format!("{}net {}/{}", dir_word(*d), c.addr, c.prefix)
                }
            }
            Pred::Port(d, a, b) => {
                if a == b {
                    format!("{}port {a}", dir_word(*d))
                } else {
                    format!("{}port {a}-{b}", dir_word(*d))
                }
            }
            Pred::Mac(d, m) => format!("{}ether host {}", dir_word(*d), crate::decode::mac_str(m)),
            Pred::Len(c, n) => {
                let op = match c {
                    Cmp::Gt => ">",
                    Cmp::Ge => ">=",
                    Cmp::Lt => "<",
                    Cmp::Le => "<=",
                    Cmp::Eq => "=",
                    Cmp::Ne => "!=",
                };
                format!("len {op} {n}")
            }
            Pred::Flags { set, clear } => {
                let mut v: Vec<String> = FLAG_NAMES
                    .iter()
                    .filter(|(b, _)| set & b != 0)
                    .map(|(_, n)| n.to_string())
                    .collect();
                v.extend(
                    FLAG_NAMES
                        .iter()
                        .filter(|(b, _)| clear & b != 0)
                        .map(|(_, n)| format!("!{n}")),
                );
                format!("flags {}", v.join(","))
            }
            Pred::Contains(b) => {
                if b.iter().all(|c| c.is_ascii_graphic() || *c == b' ') {
                    format!("contains \"{}\"", String::from_utf8_lossy(b))
                } else {
                    format!(
                        "contains 0x{}",
                        b.iter().map(|x| format!("{x:02x}")).collect::<String>()
                    )
                }
            }
            Pred::After(t) => format!("after {}", ts_secs(*t)),
            Pred::Before(t) => format!("before {}", ts_secs(*t)),
            Pred::Vlan(v) => format!("vlan {v}"),
            Pred::Iface(i) => format!("iface {i}"),
        }
    }

    fn eval(&self, p: &PktView) -> bool {
        let d = p.d;
        match self {
            Pred::Proto(name) => match name.as_str() {
                "ip" => d.has("ipv4"),
                "ip6" => d.has("ipv6"),
                "dns" => d.has("dns") || d.has("mdns"),
                n => d.has(n),
            },
            Pred::Host(dir, c) => {
                let s = d.src.as_ref().is_some_and(|a| c.contains(a))
                    || d.arp
                        .as_ref()
                        .is_some_and(|a| c.contains(&IpAddr::V4(a.sender_ip)));
                let t = d.dst.as_ref().is_some_and(|a| c.contains(a))
                    || d.arp
                        .as_ref()
                        .is_some_and(|a| c.contains(&IpAddr::V4(a.target_ip)));
                match dir {
                    Dir::Any => s || t,
                    Dir::Src => s,
                    Dir::Dst => t,
                }
            }
            Pred::Port(dir, lo, hi) => {
                let inr = |x: Option<u16>| x.is_some_and(|x| x >= *lo && x <= *hi);
                match dir {
                    Dir::Any => inr(d.sport()) || inr(d.dport()),
                    Dir::Src => inr(d.sport()),
                    Dir::Dst => inr(d.dport()),
                }
            }
            Pred::Mac(dir, m) => match dir {
                Dir::Any => d.src_mac == Some(*m) || d.dst_mac == Some(*m),
                Dir::Src => d.src_mac == Some(*m),
                Dir::Dst => d.dst_mac == Some(*m),
            },
            Pred::Len(c, n) => {
                let l = p.orig_len;
                match c {
                    Cmp::Gt => l > *n,
                    Cmp::Ge => l >= *n,
                    Cmp::Lt => l < *n,
                    Cmp::Le => l <= *n,
                    Cmp::Eq => l == *n,
                    Cmp::Ne => l != *n,
                }
            }
            Pred::Flags { set, clear } => d
                .tcp_flags()
                .is_some_and(|f| f & set == *set && f & clear == 0),
            Pred::Contains(needle) => {
                let hay = d.payload(p.data);
                !needle.is_empty() && hay.windows(needle.len()).any(|w| w == needle.as_slice())
            }
            Pred::After(t) => secs_of(p, *t).is_some_and(|(pkt, lim)| pkt >= lim),
            Pred::Before(t) => secs_of(p, *t).is_some_and(|(pkt, lim)| pkt <= lim),
            Pred::Vlan(v) => d.vlan == Some(*v),
            Pred::Iface(i) => p.iface == *i,
        }
    }
}

fn secs_of(p: &PktView, t: TimeSpec) -> Option<(f64, f64)> {
    Some(match t {
        TimeSpec::Rel(s) => (p.ts.as_secs_f64() - p.first_ts.as_secs_f64(), s),
        TimeSpec::Abs(s) => (p.ts.as_secs_f64(), s),
    })
}

// ---------------------------------------------------------------- text parsing

fn tokenize(s: &str) -> Result<Vec<String>, FmtError> {
    let mut out = Vec::new();
    let cs: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < cs.len() {
        let c = cs[i];
        if c.is_whitespace() {
            i += 1;
        } else if c == '(' || c == ')' {
            out.push(c.to_string());
            i += 1;
        } else if c == '"' || c == '\'' {
            let mut j = i + 1;
            let mut t = String::from("\"");
            while j < cs.len() && cs[j] != c {
                if cs[j] == '\\' && j + 1 < cs.len() {
                    j += 1;
                }
                t.push(cs[j]);
                j += 1;
            }
            if j >= cs.len() {
                return Err(FmtError::Args("unterminated quote in filter".into()));
            }
            out.push(t);
            i = j + 1;
        } else if c == '&' && cs.get(i + 1) == Some(&'&') {
            out.push("and".into());
            i += 2;
        } else if c == '|' && cs.get(i + 1) == Some(&'|') {
            out.push("or".into());
            i += 2;
        } else if matches!(c, '<' | '>' | '=') || (c == '!' && cs.get(i + 1) == Some(&'=')) {
            let mut t = c.to_string();
            if cs.get(i + 1) == Some(&'=') {
                t.push('=');
                i += 1;
            }
            out.push(t);
            i += 1;
        } else if c == '!' && out.last().is_none_or(|t| t != "flags" && t != "tcp-flags") {
            out.push("not".into());
            i += 1;
        } else {
            // a word runs to whitespace, a paren or a comparison operator; `flags syn,!ack` keeps its '!'
            let mut j = i;
            while j < cs.len()
                && !cs[j].is_whitespace()
                && !matches!(cs[j], '(' | ')' | '<' | '>' | '=')
            {
                j += 1;
            }
            out.push(cs[i..j].iter().collect());
            i = j;
        }
    }
    Ok(out)
}

struct P {
    t: Vec<String>,
    i: usize,
}

const PROTOS: [&str; 19] = [
    "eth", "vlan", "arp", "ip", "ipv4", "ip6", "ipv6", "tcp", "udp", "icmp", "icmpv6", "igmp",
    "dns", "mdns", "http", "tls", "dhcp", "modbus", "sctp",
];

impl P {
    fn peek(&self) -> Option<&str> {
        self.t.get(self.i).map(|s| s.as_str())
    }
    fn next(&mut self) -> Result<String, FmtError> {
        let t = self
            .t
            .get(self.i)
            .cloned()
            .ok_or_else(|| FmtError::Args("filter ends early".into()))?;
        self.i += 1;
        Ok(t)
    }
    fn or(&mut self) -> Result<Expr, FmtError> {
        let mut v = vec![self.and()?];
        while self.peek().is_some_and(|t| t.eq_ignore_ascii_case("or")) {
            self.i += 1;
            v.push(self.and()?);
        }
        Ok(if v.len() == 1 {
            v.pop().expect("one")
        } else {
            Expr::Or(v)
        })
    }
    fn and(&mut self) -> Result<Expr, FmtError> {
        let mut v = vec![self.unary()?];
        loop {
            match self.peek() {
                Some(t) if t.eq_ignore_ascii_case("and") => {
                    self.i += 1;
                    v.push(self.unary()?);
                }
                // juxtaposition = and (e.g. "tcp port 80")
                Some(t) if t != ")" && !t.eq_ignore_ascii_case("or") => v.push(self.unary()?),
                _ => break,
            }
        }
        Ok(if v.len() == 1 {
            v.pop().expect("one")
        } else {
            Expr::And(v)
        })
    }
    fn unary(&mut self) -> Result<Expr, FmtError> {
        match self.peek() {
            Some(t) if t.eq_ignore_ascii_case("not") => {
                self.i += 1;
                Ok(Expr::Not(Box::new(self.unary()?)))
            }
            Some("(") => {
                self.i += 1;
                let e = self.or()?;
                if self.next()? != ")" {
                    return Err(FmtError::Args("missing ')' in filter".into()));
                }
                Ok(e)
            }
            Some(_) => self.prim(),
            None => Err(FmtError::Args("filter ends early".into())),
        }
    }
    fn prim(&mut self) -> Result<Expr, FmtError> {
        let w = self.next()?.to_ascii_lowercase();
        let mut dir = Dir::Any;
        let mut w = w;
        if w == "src" || w == "dst" {
            dir = if w == "src" { Dir::Src } else { Dir::Dst };
            w = self.next()?.to_ascii_lowercase();
            // "src 10.0.0.1" = "src host 10.0.0.1"
            if Cidr::parse(&w).is_some() {
                return Ok(Expr::P(Pred::Host(dir, Cidr::parse(&w).expect("checked"))));
            }
        }
        let p = match w.as_str() {
            "host" | "net" => {
                let a = self.next()?;
                let c = Cidr::parse(&a)
                    .ok_or_else(|| FmtError::Args(format!("bad address or CIDR `{a}`")))?;
                Pred::Host(dir, c)
            }
            "port" | "portrange" => {
                let a = self.next()?;
                let (lo, hi) = parse_port_range(&a)?;
                Pred::Port(dir, lo, hi)
            }
            "ether" => {
                let h = self.next()?;
                let m = if h.eq_ignore_ascii_case("host") {
                    self.next()?
                } else {
                    h
                };
                Pred::Mac(dir, parse_mac(&m)?)
            }
            "len" | "length" => {
                let op = self.next()?;
                let c = match op.as_str() {
                    ">" => Cmp::Gt,
                    ">=" => Cmp::Ge,
                    "<" => Cmp::Lt,
                    "<=" => Cmp::Le,
                    "=" | "==" => Cmp::Eq,
                    "!=" => Cmp::Ne,
                    o => return Err(FmtError::Args(format!("bad length comparison `{o}`"))),
                };
                Pred::Len(c, parse_u32(&self.next()?)?)
            }
            "greater" => Pred::Len(Cmp::Ge, parse_u32(&self.next()?)?),
            "less" => Pred::Len(Cmp::Le, parse_u32(&self.next()?)?),
            "flags" | "tcp-flags" => parse_flags(&self.next()?)?,
            "contains" => Pred::Contains(parse_contains(&self.next()?)?),
            "after" => Pred::After(parse_time_str(&self.next()?)?),
            "before" => Pred::Before(parse_time_str(&self.next()?)?),
            "vlan" => Pred::Vlan(parse_u32(&self.next()?)? as u16),
            "iface" | "interface" => Pred::Iface(parse_u32(&self.next()?)?),
            p if dir == Dir::Any && PROTOS.contains(&p) => Pred::Proto(p.to_string()),
            a => {
                if let Some(c) = Cidr::parse(a) {
                    Pred::Host(dir, c)
                } else {
                    return Err(FmtError::Args(format!(
                        "unknown filter word `{a}`. {GRAMMAR}"
                    )));
                }
            }
        };
        Ok(Expr::P(p))
    }
}

pub fn parse_text(s: &str) -> Result<Expr, FmtError> {
    let t = tokenize(s)?;
    if t.is_empty() {
        return Ok(Expr::always());
    }
    let mut p = P { t, i: 0 };
    let e = p.or()?;
    if p.i != p.t.len() {
        return Err(FmtError::Args(format!(
            "unexpected `{}` in filter",
            p.t[p.i]
        )));
    }
    Ok(e)
}

fn parse_u32(s: &str) -> Result<u32, FmtError> {
    s.parse()
        .map_err(|_| FmtError::Args(format!("expected a number, got `{s}`")))
}

fn parse_port_range(s: &str) -> Result<(u16, u16), FmtError> {
    let bad = || FmtError::Args(format!("bad port `{s}`"));
    match s.split_once('-') {
        Some((a, b)) => Ok((
            a.trim().parse().map_err(|_| bad())?,
            b.trim().parse().map_err(|_| bad())?,
        )),
        None => {
            let p = s.trim().parse().map_err(|_| bad())?;
            Ok((p, p))
        }
    }
}

pub fn parse_mac(s: &str) -> Result<[u8; 6], FmtError> {
    let parts: Vec<&str> = s.split([':', '-']).collect();
    let bad = || FmtError::Args(format!("bad MAC address `{s}`"));
    if parts.len() != 6 {
        return Err(bad());
    }
    let mut m = [0u8; 6];
    for (i, p) in parts.iter().enumerate() {
        m[i] = u8::from_str_radix(p, 16).map_err(|_| bad())?;
    }
    Ok(m)
}

fn parse_flags(s: &str) -> Result<Pred, FmtError> {
    let (mut set, mut clear) = (0u8, 0u8);
    for f in s
        .split([',', '|', '+'])
        .map(str::trim)
        .filter(|f| !f.is_empty())
    {
        let (neg, name) = match f.strip_prefix('!') {
            Some(n) => (true, n),
            None => (false, f),
        };
        let bit = FLAG_NAMES
            .iter()
            .find(|(_, n)| n.eq_ignore_ascii_case(name))
            .map(|(b, _)| *b)
            .ok_or_else(|| {
                FmtError::Args(format!(
                    "unknown TCP flag `{name}` (use fin, syn, rst, psh, ack, urg, ece, cwr)"
                ))
            })?;
        if neg {
            clear |= bit;
        } else {
            set |= bit;
        }
    }
    Ok(Pred::Flags { set, clear })
}

fn parse_contains(s: &str) -> Result<Vec<u8>, FmtError> {
    if let Some(q) = s.strip_prefix('"') {
        return Ok(q.as_bytes().to_vec());
    }
    if let Some(h) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        return parse_hex(h);
    }
    Ok(s.as_bytes().to_vec())
}

pub fn parse_hex(h: &str) -> Result<Vec<u8>, FmtError> {
    let h: String = h
        .chars()
        .filter(|c| !c.is_whitespace() && *c != ':')
        .collect();
    if h.is_empty() || !h.len().is_multiple_of(2) {
        return Err(FmtError::Args(format!(
            "hex string `{h}` must have an even number of digits"
        )));
    }
    (0..h.len())
        .step_by(2)
        .map(|i| {
            u8::from_str_radix(&h[i..i + 2], 16)
                .map_err(|_| FmtError::Args(format!("bad hex `{h}`")))
        })
        .collect()
}

fn parse_time_str(s: &str) -> Result<TimeSpec, FmtError> {
    let s = s.trim_start_matches('"');
    if let Ok(v) = s.parse::<f64>() {
        return Ok(TimeSpec::Rel(v));
    }
    crate::util::parse_rfc3339(s)
        .map(TimeSpec::Abs)
        .ok_or_else(|| {
            FmtError::Args(format!(
                "bad time `{s}`: use seconds since the first packet or RFC 3339"
            ))
        })
}

fn parse_time_val(v: &Value) -> Result<TimeSpec, FmtError> {
    match v {
        Value::Number(n) => Ok(TimeSpec::Rel(n.as_f64().unwrap_or(0.0))),
        Value::String(s) => parse_time_str(s),
        _ => Err(FmtError::Args(
            "time must be seconds since the first packet or an RFC 3339 string".into(),
        )),
    }
}

fn list(v: &Value) -> Vec<Value> {
    match v {
        Value::Array(a) => a.clone(),
        Value::Null => vec![],
        x => vec![x.clone()],
    }
}

fn any_of(v: Vec<Expr>) -> Option<Expr> {
    match v.len() {
        0 => None,
        1 => v.into_iter().next(),
        _ => Some(Expr::Or(v)),
    }
}

/// Structured filter fields (each optional; lists mean "any of"); all given fields must match.
fn from_object(o: &serde_json::Map<String, Value>) -> Result<Expr, FmtError> {
    let mut all = Vec::new();
    for (key, dir) in [("host", Dir::Any), ("src", Dir::Src), ("dst", Dir::Dst)] {
        if let Some(v) = o.get(key) {
            let mut alts = Vec::new();
            for x in list(v) {
                let s = x.as_str().ok_or_else(|| {
                    FmtError::Args(format!("`{key}` must be an IP or CIDR string"))
                })?;
                let c = Cidr::parse(s).ok_or_else(|| {
                    FmtError::Args(format!("bad address or CIDR `{s}` in `{key}`"))
                })?;
                alts.push(Expr::P(Pred::Host(dir, c)));
            }
            all.extend(any_of(alts));
        }
    }
    for (key, dir) in [
        ("port", Dir::Any),
        ("src_port", Dir::Src),
        ("dst_port", Dir::Dst),
    ] {
        if let Some(v) = o.get(key) {
            let mut alts = Vec::new();
            for x in list(v) {
                let (lo, hi) = match &x {
                    Value::Number(n) => {
                        let p = n
                            .as_u64()
                            .filter(|p| *p <= 65535)
                            .ok_or_else(|| FmtError::Args(format!("bad port in `{key}`")))?
                            as u16;
                        (p, p)
                    }
                    Value::String(s) => parse_port_range(s)?,
                    _ => {
                        return Err(FmtError::Args(format!(
                            "`{key}` must be a port number or \"lo-hi\""
                        )))
                    }
                };
                alts.push(Expr::P(Pred::Port(dir, lo, hi)));
            }
            all.extend(any_of(alts));
        }
    }
    if let Some(v) = o.get("protocol").or_else(|| o.get("protocols")) {
        let mut alts = Vec::new();
        for x in list(v) {
            let s = x
                .as_str()
                .ok_or_else(|| FmtError::Args("`protocol` must be a string".into()))?
                .to_ascii_lowercase();
            if !PROTOS.contains(&s.as_str()) {
                return Err(FmtError::Args(format!(
                    "unknown protocol `{s}`; known: {}",
                    PROTOS.join(", ")
                )));
            }
            alts.push(Expr::P(Pred::Proto(s)));
        }
        all.extend(any_of(alts));
    }
    if let Some(v) = o.get("tcp_flags") {
        let s = match v {
            Value::Array(a) => a
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(","),
            Value::String(s) => s.clone(),
            _ => {
                return Err(FmtError::Args(
                    "`tcp_flags` must be a string like \"syn,!ack\" or a list".into(),
                ))
            }
        };
        all.push(Expr::P(parse_flags(&s)?));
    }
    if let Some(n) = o.get("min_len").and_then(Value::as_u64) {
        all.push(Expr::P(Pred::Len(Cmp::Ge, n as u32)));
    }
    if let Some(n) = o.get("max_len").and_then(Value::as_u64) {
        all.push(Expr::P(Pred::Len(Cmp::Le, n as u32)));
    }
    if let Some(s) = o.get("contains").and_then(Value::as_str) {
        all.push(Expr::P(Pred::Contains(s.as_bytes().to_vec())));
    }
    if let Some(s) = o.get("contains_hex").and_then(Value::as_str) {
        all.push(Expr::P(Pred::Contains(parse_hex(
            s.trim_start_matches("0x"),
        )?)));
    }
    if let Some(v) = o.get("time_from").filter(|v| !v.is_null()) {
        all.push(Expr::P(Pred::After(parse_time_val(v)?)));
    }
    if let Some(v) = o.get("time_to").filter(|v| !v.is_null()) {
        all.push(Expr::P(Pred::Before(parse_time_val(v)?)));
    }
    if let Some(n) = o.get("vlan").and_then(Value::as_u64) {
        all.push(Expr::P(Pred::Vlan(n as u16)));
    }
    if let Some(n) = o.get("iface").and_then(Value::as_u64) {
        all.push(Expr::P(Pred::Iface(n as u32)));
    }
    if let Some(m) = o.get("mac").and_then(Value::as_str) {
        all.push(Expr::P(Pred::Mac(Dir::Any, parse_mac(m)?)));
    }
    Ok(Expr::And(all))
}

/// The filter of an op's args: structured fields at the top level of `args` and/or `args.filter` (a text filter or
/// an object of the same structured fields), all ANDed.
pub fn from_args(args: &Value) -> Result<Expr, FmtError> {
    let mut e = Expr::always();
    if let Some(o) = args.as_object() {
        e = e.and(from_object(o)?);
    }
    match args.get("filter") {
        Some(Value::String(s)) => e = e.and(parse_text(s)?),
        Some(Value::Object(o)) => e = e.and(from_object(o)?),
        Some(Value::Null) | None => {}
        Some(_) => {
            return Err(FmtError::Args(
                "`filter` must be a text filter or an object".into(),
            ))
        }
    }
    Ok(e)
}

/// JSON Schema properties for the structured filter fields (shared by query/convert/render/edit).
pub fn schema_props() -> serde_json::Map<String, Value> {
    let addr = serde_json::json!({"oneOf": [{"type": "string"}, {"type": "array", "items": {"type": "string"}}]});
    let port = serde_json::json!({"oneOf": [{"type": "integer"}, {"type": "string"}, {"type": "array", "items": {"oneOf": [{"type": "integer"}, {"type": "string"}]}}]});
    let time = serde_json::json!({"oneOf": [{"type": "number"}, {"type": "string"}]});
    let mut m = serde_json::Map::new();
    let mut add = |k: &str, mut base: Value, desc: &str| {
        base["description"] = Value::String(desc.into());
        m.insert(k.into(), base);
    };
    add(
        "filter",
        serde_json::json!({"oneOf": [{"type": "string"}, {"type": "object"}]}),
        &format!("Text filter (or an object of the structured fields below). {GRAMMAR}"),
    );
    add(
        "host",
        addr.clone(),
        "IP or CIDR on either side (list = any of).",
    );
    add("src", addr.clone(), "Source IP or CIDR (list = any of).");
    add("dst", addr, "Destination IP or CIDR (list = any of).");
    add(
        "port",
        port.clone(),
        "Port on either side: number, \"lo-hi\", or a list.",
    );
    add("src_port", port.clone(), "Source port.");
    add("dst_port", port, "Destination port.");
    add(
        "protocol",
        serde_json::json!({"oneOf": [{"type": "string"}, {"type": "array", "items": {"type": "string"}}]}),
        &format!(
            "Protocol anywhere in the stack (list = any of): {}.",
            PROTOS.join(", ")
        ),
    );
    add(
        "tcp_flags",
        serde_json::json!({"oneOf": [{"type": "string"}, {"type": "array", "items": {"type": "string"}}]}),
        "TCP flags that must be set; prefix ! for must be clear: \"syn,!ack\".",
    );
    add(
        "min_len",
        serde_json::json!({"type": "integer"}),
        "Minimum frame length on the wire (bytes).",
    );
    add(
        "max_len",
        serde_json::json!({"type": "integer"}),
        "Maximum frame length on the wire (bytes).",
    );
    add(
        "contains",
        serde_json::json!({"type": "string"}),
        "Transport payload contains this ASCII text.",
    );
    add(
        "contains_hex",
        serde_json::json!({"type": "string"}),
        "Transport payload contains these bytes (hex, e.g. \"160301\").",
    );
    add(
        "time_from",
        time.clone(),
        "Start: seconds since the first packet, or an RFC 3339 timestamp.",
    );
    add(
        "time_to",
        time,
        "End: seconds since the first packet, or an RFC 3339 timestamp.",
    );
    add(
        "vlan",
        serde_json::json!({"type": "integer"}),
        "802.1Q VLAN id.",
    );
    add(
        "iface",
        serde_json::json!({"type": "integer"}),
        "Interface id (pcapng; sections are numbered consecutively).",
    );
    add(
        "mac",
        serde_json::json!({"type": "string"}),
        "MAC address on either side.",
    );
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_and_structured_agree() {
        let a = parse_text("tcp and port 443 and host 10.0.0.5").unwrap();
        let b = from_args(&serde_json::json!({"protocol": "tcp", "port": 443, "host": "10.0.0.5"}))
            .unwrap();
        let norm = |e: &Expr| {
            let Expr::And(v) = e else { panic!("and") };
            let mut d: Vec<String> = v.iter().map(Expr::describe).collect();
            d.sort();
            d
        };
        assert_eq!(norm(&a), norm(&b));
        let e = parse_text(
            "udp and (port 53 or port 5353) and not src net 192.168.0.0/16 && flags syn,!ack",
        )
        .unwrap();
        assert_eq!(
            e.describe(),
            "udp and (port 53 or port 5353) and not src net 192.168.0.0/16 and flags syn,!ack"
        );
        assert!(parse_text("tcp and bogus").is_err());
        assert!(parse_text("len >= 100 and contains \"GET /\" and contains 0x160301").is_ok());
        assert!(Cidr::parse("10.0.0.0/8")
            .unwrap()
            .contains(&"10.1.2.3".parse().unwrap()));
        assert!(!Cidr::parse("10.0.0.0/8")
            .unwrap()
            .contains(&"11.1.2.3".parse().unwrap()));
    }
}
