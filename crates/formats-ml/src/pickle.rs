//! Pickle opcode scanner. It walks protocol 0–5 opcodes and builds an inert symbolic tree: GLOBAL / STACK_GLOBAL
//! / INST become names, REDUCE / NEWOBJ / OBJ / BUILD become call records. Nothing is imported, called or
//! constructed, so scanning a hostile pickle is as safe as scanning any other bytes. Unknown opcodes, truncation and
//! memo misses stop the walk with an error (verdict `unparsed` unless something dangerous was already seen).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::File;
use std::io::{self, BufReader, Read};
use std::time::Instant;

use serde_json::{Map, Value, json};

/// Index of a node in [`Scan::nodes`]. Node 0 is the shared `Unknown` placeholder.
pub(crate) type Id = u32;

/// An inert value built from the opcode stream.
#[derive(Debug, Clone)]
pub(crate) enum Node {
    Unknown,
    None,
    Bool(bool),
    Int(i64),
    /// A LONG too wide for i64 (byte length).
    BigInt(u64),
    Float(f64),
    /// Text (kept up to `STR_KEEP` bytes).
    Str(String),
    /// Bytes / bytearray payload (length only; the payload is skipped).
    Bytes(u64),
    Tuple(Vec<Id>),
    List(Vec<Id>),
    Dict(Vec<(Id, Id)>),
    Set(Vec<Id>),
    /// A global reference (module, qualified name). Never imported.
    Global(String, String),
    /// A recorded call (REDUCE / NEWOBJ / OBJ / INST) and what later opcodes did to the result.
    Call {
        callee: Id,
        args: Id,
        items: Vec<(Id, Id)>,
        list: Vec<Id>,
        state: Option<Id>,
    },
    /// A persistent id (torch storages).
    PersId(Id),
    /// An extension-registry code (EXT1/2/4).
    Ext(u32),
    /// A protocol 5 out-of-band buffer.
    Buffer,
}

/// A byte source the scanner can skip forward in.
pub(crate) trait Src: Read {
    fn skip(&mut self, n: u64) -> io::Result<()>;
}

impl Src for BufReader<File> {
    fn skip(&mut self, n: u64) -> io::Result<()> {
        let n = i64::try_from(n)
            .map_err(|_| io::Error::new(io::ErrorKind::UnexpectedEof, "skip too large"))?;
        // Seeking past EOF succeeds silently; the next read reports the truncation.
        self.seek_relative(n)
    }
}

/// A stream without seeking (a zip member): skips by reading.
pub(crate) struct Streamed<R>(pub R);

impl<R: Read> Read for Streamed<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.read(buf)
    }
}

impl<R: Read> Src for Streamed<R> {
    fn skip(&mut self, n: u64) -> io::Result<()> {
        let got = io::copy(&mut (&mut self.0).take(n), &mut io::sink())?;
        if got < n {
            Err(io::ErrorKind::UnexpectedEof.into())
        } else {
            Ok(())
        }
    }
}

/// Scan limits.
#[derive(Clone)]
pub(crate) struct Limits {
    /// Nodes kept before the structure is cut (`Scan::truncated`); opcodes are still walked for imports.
    pub max_nodes: usize,
    /// Child references kept across all containers.
    pub max_edges: usize,
    /// Opcodes to record for disassembly: (first opcode index, count).
    pub disasm: Option<(u64, usize)>,
    pub deadline: Instant,
}

impl Limits {
    pub(crate) fn new(deadline: Instant) -> Self {
        Self {
            max_nodes: 2_000_000,
            max_edges: 8_000_000,
            disasm: None,
            deadline,
        }
    }
}

const STR_KEEP: usize = 1024;
const LINE_MAX: usize = 1 << 16;

/// One imported global.
#[derive(Debug, Clone)]
pub(crate) struct Import {
    pub module: String,
    pub name: String,
    /// Byte offset of the first reference.
    pub offset: u64,
    pub count: u64,
    /// The opcode that named it.
    pub via: &'static str,
}

/// One disassembled opcode.
#[derive(Debug, Clone, serde::Serialize)]
pub(crate) struct DisRow {
    pub index: u64,
    pub offset: u64,
    pub op: &'static str,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub arg: String,
}

/// The result of scanning one or more consecutive pickles.
pub(crate) struct Scan {
    pub nodes: Vec<Node>,
    /// The value each STOP returned, in stream order.
    pub roots: Vec<Id>,
    pub protocol: Option<u8>,
    pub ops: BTreeMap<&'static str, u64>,
    pub imports: Vec<Import>,
    pub persids: u64,
    pub calls: u64,
    /// The walk stopped early.
    pub error: Option<String>,
    /// The symbolic structure was capped (imports are still complete).
    pub truncated: bool,
    /// Bytes consumed.
    pub end: u64,
    pub opcount: u64,
    pub disasm: Vec<DisRow>,
    edges: usize,
    lim: Limits,
}

struct Rd<'a, R: Src> {
    r: &'a mut R,
    pos: u64,
}

impl<R: Src> Rd<'_, R> {
    fn u8(&mut self) -> io::Result<u8> {
        let mut b = [0u8; 1];
        self.r.read_exact(&mut b)?;
        self.pos += 1;
        Ok(b[0])
    }
    fn arr<const N: usize>(&mut self) -> io::Result<[u8; N]> {
        let mut b = [0u8; N];
        self.r.read_exact(&mut b)?;
        self.pos += N as u64;
        Ok(b)
    }
    /// Read `n` bytes, keeping at most `keep`; the rest is skipped.
    fn take(&mut self, n: u64, keep: usize) -> io::Result<Vec<u8>> {
        let k = n.min(keep as u64) as usize;
        let mut v = vec![0u8; k];
        self.r.read_exact(&mut v)?;
        self.pos += k as u64;
        self.skip(n - k as u64)?;
        Ok(v)
    }
    fn skip(&mut self, n: u64) -> io::Result<()> {
        if n == 0 {
            return Ok(());
        }
        self.r.skip(n)?;
        self.pos += n;
        Ok(())
    }
    /// A newline-terminated line (protocol 0 arguments), without the newline.
    fn line(&mut self) -> io::Result<Vec<u8>> {
        let mut v = Vec::new();
        loop {
            let b = self.u8()?;
            if b == b'\n' {
                return Ok(v);
            }
            if v.len() >= LINE_MAX {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "text argument longer than 64 KiB",
                ));
            }
            v.push(b);
        }
    }
}

fn opname(op: u8) -> Option<&'static str> {
    Some(match op {
        b'(' => "MARK",
        b'.' => "STOP",
        b'0' => "POP",
        b'1' => "POP_MARK",
        b'2' => "DUP",
        b'F' => "FLOAT",
        b'I' => "INT",
        b'J' => "BININT",
        b'K' => "BININT1",
        b'L' => "LONG",
        b'M' => "BININT2",
        b'N' => "NONE",
        b'P' => "PERSID",
        b'Q' => "BINPERSID",
        b'R' => "REDUCE",
        b'S' => "STRING",
        b'T' => "BINSTRING",
        b'U' => "SHORT_BINSTRING",
        b'V' => "UNICODE",
        b'X' => "BINUNICODE",
        b'a' => "APPEND",
        b'b' => "BUILD",
        b'c' => "GLOBAL",
        b'd' => "DICT",
        b'}' => "EMPTY_DICT",
        b'e' => "APPENDS",
        b'g' => "GET",
        b'h' => "BINGET",
        b'i' => "INST",
        b'j' => "LONG_BINGET",
        b'l' => "LIST",
        b']' => "EMPTY_LIST",
        b'o' => "OBJ",
        b'p' => "PUT",
        b'q' => "BINPUT",
        b'r' => "LONG_BINPUT",
        b's' => "SETITEM",
        b't' => "TUPLE",
        b')' => "EMPTY_TUPLE",
        b'u' => "SETITEMS",
        b'G' => "BINFLOAT",
        0x80 => "PROTO",
        0x81 => "NEWOBJ",
        0x82 => "EXT1",
        0x83 => "EXT2",
        0x84 => "EXT4",
        0x85 => "TUPLE1",
        0x86 => "TUPLE2",
        0x87 => "TUPLE3",
        0x88 => "NEWTRUE",
        0x89 => "NEWFALSE",
        0x8a => "LONG1",
        0x8b => "LONG4",
        b'B' => "BINBYTES",
        b'C' => "SHORT_BINBYTES",
        0x8c => "SHORT_BINUNICODE",
        0x8d => "BINUNICODE8",
        0x8e => "BINBYTES8",
        0x8f => "EMPTY_SET",
        0x90 => "ADDITEMS",
        0x91 => "FROZENSET",
        0x92 => "NEWOBJ_EX",
        0x93 => "STACK_GLOBAL",
        0x94 => "MEMOIZE",
        0x95 => "FRAME",
        0x96 => "BYTEARRAY8",
        0x97 => "NEXT_BUFFER",
        0x98 => "READONLY_BUFFER",
        _ => return None,
    })
}

/// True when `b` starts with a protocol 2+ pickle header.
pub(crate) fn has_proto_header(b: &[u8]) -> bool {
    b.len() >= 3 && b[0] == 0x80 && (2..=5).contains(&b[1]) && opname(b[2]).is_some()
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn latin1(b: &[u8]) -> String {
    b.iter().map(|&c| c as char).collect()
}

fn le_signed(b: &[u8]) -> i64 {
    if b.is_empty() {
        return 0;
    }
    let mut v: i64 = if b[b.len() - 1] & 0x80 != 0 { -1 } else { 0 };
    for &x in b.iter().rev() {
        v = (v << 8) | i64::from(x);
    }
    v
}

fn short(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        format!("{}…", s.chars().take(n).collect::<String>())
    }
}

/// Scan consecutive pickles from `r` (positioned at byte `base`) until a STOP is followed by something that is not
/// another pickle, EOF, an error, or `max_pickles`.
pub(crate) fn scan<R: Src>(r: &mut R, base: u64, max_pickles: usize, lim: Limits) -> Scan {
    let mut s = Scan {
        nodes: vec![Node::Unknown],
        roots: Vec::new(),
        protocol: None,
        ops: BTreeMap::new(),
        imports: Vec::new(),
        persids: 0,
        calls: 0,
        error: None,
        truncated: false,
        end: base,
        opcount: 0,
        disasm: Vec::new(),
        edges: 0,
        lim,
    };
    let mut rd = Rd { r, pos: base };
    let mut next: Option<u8> = None;
    for i in 0..max_pickles.max(1) {
        match s.one(&mut rd, next.take()) {
            Ok(()) => s.end = rd.pos,
            Err(e) => {
                s.error = Some(e);
                s.end = rd.pos;
                break;
            }
        }
        if i + 1 == max_pickles.max(1) {
            break;
        }
        // Another protocol 2+ pickle may follow (torch legacy checkpoints chain five); anything else is trailing
        // non-pickle data (torch legacy storages, joblib arrays) and ends the walk without an error.
        match rd.u8() {
            Ok(0x80) => next = Some(0x80),
            _ => break,
        }
    }
    s
}

impl Scan {
    fn new_node(&mut self, n: Node) -> Id {
        let small_str = matches!(&n, Node::Str(t) if t.len() <= 256);
        if self.nodes.len() >= self.lim.max_nodes
            && !(small_str && self.nodes.len() < self.lim.max_nodes * 2)
        {
            self.truncated = true;
            return 0;
        }
        self.nodes.push(n);
        (self.nodes.len() - 1) as Id
    }

    fn edge_ok(&mut self, n: usize) -> bool {
        if self.edges + n > self.lim.max_edges {
            self.truncated = true;
            return false;
        }
        self.edges += n;
        true
    }

    fn import(&mut self, module: &str, name: &str, offset: u64, via: &'static str) {
        if let Some(i) = self
            .imports
            .iter_mut()
            .find(|i| i.module == module && i.name == name)
        {
            i.count += 1;
            return;
        }
        self.imports.push(Import {
            module: module.into(),
            name: name.into(),
            offset,
            count: 1,
            via,
        });
    }

    fn str_of(&self, id: Id) -> Option<&str> {
        match self.nodes.get(id as usize) {
            Some(Node::Str(s)) => Some(s),
            _ => None,
        }
    }

    /// Walk one pickle up to and including its STOP. `op0` is an already-read first opcode.
    fn one<R: Src>(&mut self, rd: &mut Rd<'_, R>, mut op0: Option<u8>) -> Result<(), String> {
        let mut stack: Vec<Option<Id>> = Vec::new();
        let mut memo: HashMap<u64, Id> = HashMap::new();
        let io = |e: io::Error, at: u64| -> String {
            if e.kind() == io::ErrorKind::UnexpectedEof {
                format!("truncated at offset {at}")
            } else {
                format!("{e} at offset {at}")
            }
        };
        fn pop(stack: &mut Vec<Option<Id>>, at: u64) -> Result<Id, String> {
            match stack.pop() {
                Some(Some(id)) => Ok(id),
                Some(None) => Err(format!("unexpected MARK on the stack at offset {at}")),
                None => Err(format!("stack underflow at offset {at}")),
            }
        }
        fn pop_mark(stack: &mut Vec<Option<Id>>, at: u64) -> Result<Vec<Id>, String> {
            let Some(m) = stack.iter().rposition(Option::is_none) else {
                return Err(format!("no MARK on the stack at offset {at}"));
            };
            let items = stack.drain(m..).skip(1).map(|x| x.unwrap_or(0)).collect();
            Ok(items)
        }
        fn top(stack: &[Option<Id>], at: u64) -> Result<Id, String> {
            match stack.last() {
                Some(Some(id)) => Ok(*id),
                _ => Err(format!("empty stack at offset {at}")),
            }
        }
        loop {
            if self.opcount.is_multiple_of(4096) && Instant::now() >= self.lim.deadline {
                return Err("timed out".into());
            }
            let at = if op0.is_some() { rd.pos - 1 } else { rd.pos };
            let op = match op0.take() {
                Some(b) => b,
                None => rd
                    .u8()
                    .map_err(|_| format!("truncated at offset {at}: no STOP"))?,
            };
            let Some(name) = opname(op) else {
                return Err(format!("unknown opcode 0x{op:02x} at offset {at}"));
            };
            let index = self.opcount;
            self.opcount += 1;
            *self.ops.entry(name).or_default() += 1;
            let mut arg = String::new();
            let rec = self
                .lim
                .disasm
                .is_some_and(|(start, n)| index >= start && index < start + n as u64);
            macro_rules! rd {
                ($e:expr) => {
                    $e.map_err(|e| io(e, at))?
                };
            }
            match op {
                0x80 => {
                    let p = rd!(rd.u8());
                    self.protocol.get_or_insert(p);
                    arg = p.to_string();
                }
                0x95 => {
                    let n = u64::from_le_bytes(rd!(rd.arr::<8>()));
                    arg = n.to_string();
                }
                b'.' => {
                    let root = pop(&mut stack, at)?;
                    self.roots.push(root);
                    if rec {
                        self.disasm.push(DisRow {
                            index,
                            offset: at,
                            op: name,
                            arg,
                        });
                    }
                    return Ok(());
                }
                b'(' => stack.push(None),
                b'0' => {
                    stack
                        .pop()
                        .ok_or_else(|| format!("stack underflow at offset {at}"))?;
                }
                b'1' => {
                    pop_mark(&mut stack, at)?;
                }
                b'2' => {
                    let t = top(&stack, at)?;
                    stack.push(Some(t));
                }
                b'I' => {
                    let l = text(&rd!(rd.line()));
                    let id = match l.trim() {
                        "00" => self.new_node(Node::Bool(false)),
                        "01" => self.new_node(Node::Bool(true)),
                        t => match t.parse::<i64>() {
                            Ok(v) => self.new_node(Node::Int(v)),
                            Err(_) => self.new_node(Node::BigInt(t.len() as u64)),
                        },
                    };
                    arg = l;
                    stack.push(Some(id));
                }
                b'J' | b'K' | b'M' => {
                    let v = match op {
                        b'J' => i64::from(i32::from_le_bytes(rd!(rd.arr::<4>()))),
                        b'K' => i64::from(rd!(rd.u8())),
                        _ => i64::from(u16::from_le_bytes(rd!(rd.arr::<2>()))),
                    };
                    arg = v.to_string();
                    let id = self.new_node(Node::Int(v));
                    stack.push(Some(id));
                }
                b'L' => {
                    let l = text(&rd!(rd.line()));
                    let t = l.trim().trim_end_matches('L');
                    let id = match t.parse::<i64>() {
                        Ok(v) => self.new_node(Node::Int(v)),
                        Err(_) => self.new_node(Node::BigInt(t.len() as u64)),
                    };
                    arg = l;
                    stack.push(Some(id));
                }
                0x8a | 0x8b => {
                    let n = if op == 0x8a {
                        u64::from(rd!(rd.u8()))
                    } else {
                        let n = i32::from_le_bytes(rd!(rd.arr::<4>()));
                        u64::try_from(n)
                            .map_err(|_| format!("negative LONG4 length at offset {at}"))?
                    };
                    let id = if n <= 8 {
                        let b = rd!(rd.take(n, 8));
                        let v = le_signed(&b);
                        arg = v.to_string();
                        self.new_node(Node::Int(v))
                    } else {
                        rd!(rd.skip(n));
                        arg = format!("<{n} bytes>");
                        self.new_node(Node::BigInt(n))
                    };
                    stack.push(Some(id));
                }
                b'F' => {
                    let l = text(&rd!(rd.line()));
                    let id = self.new_node(Node::Float(l.trim().parse().unwrap_or(f64::NAN)));
                    arg = l;
                    stack.push(Some(id));
                }
                b'G' => {
                    let v = f64::from_be_bytes(rd!(rd.arr::<8>()));
                    arg = v.to_string();
                    let id = self.new_node(Node::Float(v));
                    stack.push(Some(id));
                }
                b'N' => {
                    let id = self.new_node(Node::None);
                    stack.push(Some(id));
                }
                0x88 | 0x89 => {
                    let id = self.new_node(Node::Bool(op == 0x88));
                    stack.push(Some(id));
                }
                b'S' => {
                    let l = rd!(rd.line());
                    let l = text(&l);
                    let t = l.trim();
                    let inner = if t.len() >= 2 && (t.starts_with('\'') || t.starts_with('"')) {
                        &t[1..t.len() - 1]
                    } else {
                        t
                    };
                    let s: String = inner.chars().take(STR_KEEP).collect();
                    arg = format!("{:?}", short(&s, 80));
                    let id = self.new_node(Node::Str(s));
                    stack.push(Some(id));
                }
                b'V' => {
                    let l = rd!(rd.line());
                    let s: String = text(&l).chars().take(STR_KEEP).collect();
                    arg = format!("{:?}", short(&s, 80));
                    let id = self.new_node(Node::Str(s));
                    stack.push(Some(id));
                }
                b'T' | b'U' | b'X' | 0x8c | 0x8d => {
                    let n = match op {
                        b'T' => {
                            let n = i32::from_le_bytes(rd!(rd.arr::<4>()));
                            u64::try_from(n)
                                .map_err(|_| format!("negative BINSTRING length at offset {at}"))?
                        }
                        b'U' | 0x8c => u64::from(rd!(rd.u8())),
                        b'X' => u64::from(u32::from_le_bytes(rd!(rd.arr::<4>()))),
                        _ => u64::from_le_bytes(rd!(rd.arr::<8>())),
                    };
                    let b = rd!(rd.take(n, STR_KEEP));
                    let s = if matches!(op, b'T' | b'U') {
                        latin1(&b)
                    } else {
                        text(&b)
                    };
                    arg = format!("{:?}", short(&s, 80));
                    let id = self.new_node(Node::Str(s));
                    stack.push(Some(id));
                }
                b'B' | b'C' | 0x8e | 0x96 => {
                    let n = match op {
                        b'B' => u64::from(u32::from_le_bytes(rd!(rd.arr::<4>()))),
                        b'C' => u64::from(rd!(rd.u8())),
                        _ => u64::from_le_bytes(rd!(rd.arr::<8>())),
                    };
                    rd!(rd.skip(n));
                    arg = format!("<{n} bytes>");
                    let id = self.new_node(Node::Bytes(n));
                    stack.push(Some(id));
                }
                0x97 => {
                    let id = self.new_node(Node::Buffer);
                    stack.push(Some(id));
                }
                0x98 => {
                    top(&stack, at)?;
                }
                b')' => {
                    let id = self.new_node(Node::Tuple(Vec::new()));
                    stack.push(Some(id));
                }
                0x85..=0x87 => {
                    let n = usize::from(op - 0x84);
                    let mut v = Vec::with_capacity(n);
                    for _ in 0..n {
                        v.push(pop(&mut stack, at)?);
                    }
                    v.reverse();
                    let v = if self.edge_ok(v.len()) { v } else { Vec::new() };
                    let id = self.new_node(Node::Tuple(v));
                    stack.push(Some(id));
                }
                b't' | b'l' | 0x91 => {
                    let v = pop_mark(&mut stack, at)?;
                    let v = if self.edge_ok(v.len()) { v } else { Vec::new() };
                    let id = self.new_node(match op {
                        b't' => Node::Tuple(v),
                        b'l' => Node::List(v),
                        _ => Node::Set(v),
                    });
                    stack.push(Some(id));
                }
                b']' => {
                    let id = self.new_node(Node::List(Vec::new()));
                    stack.push(Some(id));
                }
                b'}' => {
                    let id = self.new_node(Node::Dict(Vec::new()));
                    stack.push(Some(id));
                }
                0x8f => {
                    let id = self.new_node(Node::Set(Vec::new()));
                    stack.push(Some(id));
                }
                b'd' => {
                    let v = pop_mark(&mut stack, at)?;
                    let pairs: Vec<(Id, Id)> =
                        v.as_chunks::<2>().0.iter().map(|&[k, x]| (k, x)).collect();
                    let pairs = if self.edge_ok(pairs.len() * 2) {
                        pairs
                    } else {
                        Vec::new()
                    };
                    let id = self.new_node(Node::Dict(pairs));
                    stack.push(Some(id));
                }
                b'a' | b'e' => {
                    let items = if op == b'a' {
                        vec![pop(&mut stack, at)?]
                    } else {
                        pop_mark(&mut stack, at)?
                    };
                    let t = top(&stack, at)?;
                    if self.edge_ok(items.len()) {
                        match &mut self.nodes[t as usize] {
                            Node::List(v) | Node::Call { list: v, .. } => v.extend(items),
                            _ => {}
                        }
                    }
                }
                b's' | b'u' => {
                    let pairs: Vec<(Id, Id)> = if op == b's' {
                        let v = pop(&mut stack, at)?;
                        let k = pop(&mut stack, at)?;
                        vec![(k, v)]
                    } else {
                        pop_mark(&mut stack, at)?
                            .as_chunks::<2>()
                            .0
                            .iter()
                            .map(|&[k, x]| (k, x))
                            .collect()
                    };
                    let t = top(&stack, at)?;
                    if self.edge_ok(pairs.len() * 2) {
                        match &mut self.nodes[t as usize] {
                            Node::Dict(v) | Node::Call { items: v, .. } => v.extend(pairs),
                            _ => {}
                        }
                    }
                }
                0x90 => {
                    let items = pop_mark(&mut stack, at)?;
                    let t = top(&stack, at)?;
                    if self.edge_ok(items.len())
                        && let Node::Set(v) = &mut self.nodes[t as usize]
                    {
                        v.extend(items);
                    }
                }
                b'c' | b'i' => {
                    let module = text(&rd!(rd.line()));
                    let gname = text(&rd!(rd.line()));
                    self.import(&module, &gname, at, name);
                    arg = format!("{module} {gname}");
                    let g = self.new_node(Node::Global(module, gname));
                    if op == b'c' {
                        stack.push(Some(g));
                    } else {
                        let args = pop_mark(&mut stack, at)?;
                        let args = if self.edge_ok(args.len()) {
                            args
                        } else {
                            Vec::new()
                        };
                        let a = self.new_node(Node::Tuple(args));
                        self.calls += 1;
                        let id = self.new_node(Node::Call {
                            callee: g,
                            args: a,
                            items: vec![],
                            list: vec![],
                            state: None,
                        });
                        stack.push(Some(id));
                    }
                }
                0x93 => {
                    let n = pop(&mut stack, at)?;
                    let m = pop(&mut stack, at)?;
                    let (module, gname) = match (self.str_of(m), self.str_of(n)) {
                        (Some(m), Some(n)) => (m.to_string(), n.to_string()),
                        _ => ("?".to_string(), "?".to_string()),
                    };
                    self.import(&module, &gname, at, name);
                    arg = format!("{module} {gname}");
                    let g = self.new_node(Node::Global(module, gname));
                    stack.push(Some(g));
                }
                0x82..=0x84 => {
                    let code = match op {
                        0x82 => u32::from(rd!(rd.u8())),
                        0x83 => u32::from(u16::from_le_bytes(rd!(rd.arr::<2>()))),
                        _ => u32::from_le_bytes(rd!(rd.arr::<4>())),
                    };
                    self.import("<extension registry>", &code.to_string(), at, name);
                    arg = code.to_string();
                    let id = self.new_node(Node::Ext(code));
                    stack.push(Some(id));
                }
                b'R' | 0x81 | 0x92 | b'o' => {
                    let (callee, args) = match op {
                        b'R' | 0x81 => {
                            let a = pop(&mut stack, at)?;
                            (pop(&mut stack, at)?, a)
                        }
                        0x92 => {
                            let _kwargs = pop(&mut stack, at)?;
                            let a = pop(&mut stack, at)?;
                            (pop(&mut stack, at)?, a)
                        }
                        _ => {
                            let mut v = pop_mark(&mut stack, at)?;
                            if v.is_empty() {
                                return Err(format!("OBJ without a class at offset {at}"));
                            }
                            let cls = v.remove(0);
                            let v = if self.edge_ok(v.len()) { v } else { Vec::new() };
                            (cls, self.new_node(Node::Tuple(v)))
                        }
                    };
                    self.calls += 1;
                    let id = self.new_node(Node::Call {
                        callee,
                        args,
                        items: vec![],
                        list: vec![],
                        state: None,
                    });
                    stack.push(Some(id));
                }
                b'b' => {
                    let st = pop(&mut stack, at)?;
                    let t = top(&stack, at)?;
                    if let Node::Call { state, .. } = &mut self.nodes[t as usize] {
                        *state = Some(st);
                    }
                }
                b'P' => {
                    let l = text(&rd!(rd.line()));
                    arg = format!("{:?}", short(&l, 80));
                    let s = self.new_node(Node::Str(l));
                    self.persids += 1;
                    let id = self.new_node(Node::PersId(s));
                    stack.push(Some(id));
                }
                b'Q' => {
                    let pid = pop(&mut stack, at)?;
                    self.persids += 1;
                    let id = self.new_node(Node::PersId(pid));
                    stack.push(Some(id));
                }
                b'g' | b'h' | b'j' => {
                    let k = match op {
                        b'g' => text(&rd!(rd.line()))
                            .trim()
                            .parse::<u64>()
                            .map_err(|_| format!("bad GET key at offset {at}"))?,
                        b'h' => u64::from(rd!(rd.u8())),
                        _ => u64::from(u32::from_le_bytes(rd!(rd.arr::<4>()))),
                    };
                    arg = k.to_string();
                    let id = *memo
                        .get(&k)
                        .ok_or_else(|| format!("memo key {k} missing at offset {at}"))?;
                    stack.push(Some(id));
                }
                b'p' | b'q' | b'r' | 0x94 => {
                    let k = match op {
                        b'p' => text(&rd!(rd.line()))
                            .trim()
                            .parse::<u64>()
                            .map_err(|_| format!("bad PUT key at offset {at}"))?,
                        b'q' => u64::from(rd!(rd.u8())),
                        b'r' => u64::from(u32::from_le_bytes(rd!(rd.arr::<4>()))),
                        _ => memo.len() as u64,
                    };
                    arg = k.to_string();
                    let t = top(&stack, at)?;
                    memo.insert(k, t);
                }
                _ => return Err(format!("unhandled opcode {name} at offset {at}")),
            }
            if rec {
                self.disasm.push(DisRow {
                    index,
                    offset: at,
                    op: name,
                    arg,
                });
            }
        }
    }

    /// `module.name` of a Global node.
    pub(crate) fn global_name(&self, id: Id) -> Option<String> {
        match self.nodes.get(id as usize)? {
            Node::Global(m, n) => Some(format!("{m}.{n}")),
            _ => None,
        }
    }

    /// The node behind `id`.
    pub(crate) fn node(&self, id: Id) -> &Node {
        self.nodes.get(id as usize).unwrap_or(&Node::Unknown)
    }

    /// A bounded JSON preview of the value at `id`.
    pub(crate) fn preview(&self, id: Id, depth: usize, budget: &mut usize) -> Value {
        if *budget == 0 {
            return json!("…");
        }
        *budget -= 1;
        let list = |s: &Self, v: &[Id], budget: &mut usize| -> Value {
            if depth == 0 {
                return json!(format!("<{} items>", v.len()));
            }
            let mut out: Vec<Value> = v
                .iter()
                .take(20)
                .map(|&x| s.preview(x, depth - 1, budget))
                .collect();
            if v.len() > 20 {
                out.push(json!(format!("… {} more", v.len() - 20)));
            }
            Value::Array(out)
        };
        let pairs = |s: &Self, v: &[(Id, Id)], budget: &mut usize| -> Value {
            if depth == 0 {
                return json!(format!("<{} entries>", v.len()));
            }
            let mut m = Map::new();
            for &(k, val) in v.iter().take(30) {
                let key = match s.node(k) {
                    Node::Str(t) => t.clone(),
                    Node::Int(i) => i.to_string(),
                    _ => format!("{}", s.preview(k, 0, &mut 1)),
                };
                m.insert(key, s.preview(val, depth - 1, budget));
            }
            if v.len() > 30 {
                m.insert("…".into(), json!(format!("{} more", v.len() - 30)));
            }
            Value::Object(m)
        };
        match self.node(id) {
            Node::Unknown => json!("<unknown>"),
            Node::None => Value::Null,
            Node::Bool(b) => json!(b),
            Node::Int(i) => json!(i),
            Node::BigInt(n) => json!(format!("<int, {n} bytes>")),
            Node::Float(f) => {
                serde_json::Number::from_f64(*f).map_or_else(|| json!(f.to_string()), Value::Number)
            }
            Node::Str(s) => json!(short(s, 200)),
            Node::Bytes(n) => json!(format!("<bytes, {n}>")),
            Node::Tuple(v) | Node::List(v) => list(self, v, budget),
            Node::Set(v) => json!({"$set": list(self, v, budget)}),
            Node::Dict(v) => pairs(self, v, budget),
            Node::Global(m, n) => json!({"$global": format!("{m}.{n}")}),
            Node::Call {
                callee,
                args,
                items,
                list: l,
                state,
            } => {
                let mut m = Map::new();
                let callee_name = self.global_name(*callee).unwrap_or_else(|| "<expr>".into());
                m.insert("$call".into(), json!(callee_name));
                if depth > 0 {
                    let a = self.preview(*args, depth - 1, budget);
                    if a != json!([]) {
                        m.insert("args".into(), a);
                    }
                    if !items.is_empty() {
                        m.insert("items".into(), pairs(self, items, budget));
                    }
                    if !l.is_empty() {
                        m.insert("list".into(), list(self, l, budget));
                    }
                    if let Some(st) = state {
                        m.insert("state".into(), self.preview(*st, depth - 1, budget));
                    }
                }
                Value::Object(m)
            }
            Node::PersId(p) => {
                json!({"$persid": self.preview(*p, depth.saturating_sub(1), budget)})
            }
            Node::Ext(c) => json!({"$ext": c}),
            Node::Buffer => json!("<out-of-band buffer>"),
        }
    }
}

/// How a global is judged.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Class {
    Safe,
    Suspicious,
    Dangerous,
}

impl Class {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Class::Safe => "safe",
            Class::Suspicious => "suspicious",
            Class::Dangerous => "dangerous",
        }
    }
}

/// Modules whose every global can run code, touch the OS or load more code.
const DANGEROUS_MODULES: &[&str] = &[
    "os",
    "posix",
    "nt",
    "posixpath",
    "ntpath",
    "subprocess",
    "_posixsubprocess",
    "sys",
    "socket",
    "shutil",
    "runpy",
    "pty",
    "pdb",
    "bdb",
    "commands",
    "webbrowser",
    "ctypes",
    "importlib",
    "imp",
    "code",
    "codeop",
    "multiprocessing",
    "asyncio",
    "pip",
    "setuptools",
    "distutils",
    "http",
    "httplib",
    "urllib",
    "urllib2",
    "requests",
    "aiohttp",
    "ssl",
    "telnetlib",
    "ftplib",
    "smtplib",
    "signal",
    "tempfile",
    "io",
    "_io",
    "pathlib",
    "types",
    "marshal",
    "pickle",
    "_pickle",
    "cPickle",
    "dill",
    "cloudpickle",
    "joblib",
    "timeit",
    "trace",
    "profile",
    "cProfile",
    "platform",
    "glob",
    "zipimport",
    "pydoc",
    "venv",
    "ensurepip",
    "threading",
    "_thread",
    "gc",
    "numpy.testing",
    "numpy.f2py",
    "torch.hub",
    "torch.jit",
    "torch.package",
    "torch.serialization",
    "torch.utils.cpp_extension",
];

/// `builtins` / `__builtin__` names that execute, import or reach arbitrary attributes.
const DANGEROUS_BUILTINS: &[&str] = &[
    "eval",
    "exec",
    "execfile",
    "compile",
    "open",
    "__import__",
    "getattr",
    "setattr",
    "delattr",
    "globals",
    "locals",
    "vars",
    "input",
    "breakpoint",
    "apply",
    "file",
    "reload",
    "memoryview",
    "help",
    "exit",
    "quit",
];

/// Specific globals that are dangerous outside the module list.
const DANGEROUS_GLOBALS: &[&str] = &[
    "operator.attrgetter",
    "operator.methodcaller",
    "_operator.attrgetter",
    "_operator.methodcaller",
    "functools.reduce",
    "numpy.load",
    "numpy.fromfile",
    "numpy.lib.npyio.load",
    "torch.load",
    "torch.storage._load_from_bytes",
    "torch._C._jit_set_profiling_executor",
];

/// Globals ordinary data, numpy and PyTorch checkpoints need.
const SAFE_GLOBALS: &[&str] = &[
    "collections.OrderedDict",
    "collections.defaultdict",
    "collections.deque",
    "collections.Counter",
    "copyreg._reconstructor",
    "copy_reg._reconstructor",
    "_codecs.encode",
    "datetime.datetime",
    "datetime.date",
    "datetime.time",
    "datetime.timedelta",
    "datetime.timezone",
    "decimal.Decimal",
    "fractions.Fraction",
    "uuid.UUID",
    "argparse.Namespace",
    "pathlib.PosixPath",
    "pathlib.WindowsPath",
    "pathlib.PurePosixPath",
    "pathlib.PureWindowsPath",
    "numpy.ndarray",
    "numpy.dtype",
    "numpy.core.multiarray._reconstruct",
    "numpy._core.multiarray._reconstruct",
    "numpy.core.multiarray.scalar",
    "numpy._core.multiarray.scalar",
    "numpy.ma.core._mareconstruct",
    "torch._utils._rebuild_tensor",
    "torch._utils._rebuild_tensor_v2",
    "torch._utils._rebuild_tensor_v3",
    "torch._utils._rebuild_parameter",
    "torch._utils._rebuild_parameter_with_state",
    "torch._utils._rebuild_qtensor",
    "torch._utils._rebuild_sparse_tensor",
    "torch._utils._rebuild_nested_tensor",
    "torch._utils._rebuild_device_tensor_from_numpy",
    "torch._utils._rebuild_meta_tensor_no_storage",
    "torch._utils._rebuild_wrapper_subclass",
    "torch._tensor._rebuild_from_type_v2",
    "torch._tensor._rebuild_from_type",
    "torch.Size",
    "torch.device",
    "torch.Tensor",
    "torch.nn.parameter.Parameter",
    "torch.storage.UntypedStorage",
    "torch.storage.TypedStorage",
    "torch.serialization._get_layout",
    "torch.per_tensor_affine",
    "torch.per_channel_affine",
    "torch.strided",
    "torch.sparse_coo",
    "torch.contiguous_format",
    "torch.channels_last",
    "torch.preserve_format",
];

/// Safe builtins (constructors of plain data).
const SAFE_BUILTINS: &[&str] = &[
    "set",
    "frozenset",
    "list",
    "dict",
    "tuple",
    "bytearray",
    "bytes",
    "slice",
    "complex",
    "int",
    "float",
    "str",
    "bool",
    "range",
    "object",
    "NoneType",
    "Ellipsis",
    "NotImplemented",
];

/// Module prefixes whose classes only hold data (module classes are rebuilt with `__setstate__`, no code runs).
const SAFE_PREFIXES: &[&str] = &["torch.nn.modules.", "numpy.dtypes."];

fn in_module(module: &str, m: &str) -> bool {
    module == m || module.strip_prefix(m).is_some_and(|r| r.starts_with('.'))
}

/// Judge one global and say why.
pub(crate) fn classify(module: &str, name: &str) -> (Class, String) {
    let full = format!("{module}.{name}");
    if module == "?" {
        return (
            Class::Suspicious,
            "STACK_GLOBAL with operands the scanner could not resolve to strings".into(),
        );
    }
    if module == "<extension registry>" {
        return (
            Class::Suspicious,
            "copyreg extension code: the target depends on the loading process".into(),
        );
    }
    if matches!(module, "builtins" | "__builtin__" | "__builtins__") {
        let base = name.split('.').next().unwrap_or(name);
        if DANGEROUS_BUILTINS.contains(&base) {
            return (
                Class::Dangerous,
                format!("builtin `{name}` can execute code or reach arbitrary attributes"),
            );
        }
        if SAFE_BUILTINS.contains(&name) {
            return (Class::Safe, "plain data constructor".into());
        }
        return (
            Class::Suspicious,
            format!("builtin `{name}` is not on the data allowlist"),
        );
    }
    if DANGEROUS_GLOBALS.contains(&full.as_str()) {
        return (
            Class::Dangerous,
            format!("`{full}` can call arbitrary code or load further pickles"),
        );
    }
    // Exact allowlisted names win over their module's blanket rule (`pathlib.PosixPath`, `torch.serialization._get_layout`).
    if SAFE_GLOBALS.contains(&full.as_str()) {
        return (
            Class::Safe,
            "known data / checkpoint rebuild function".into(),
        );
    }
    if let Some(m) = DANGEROUS_MODULES.iter().find(|m| in_module(module, m)) {
        return (
            Class::Dangerous,
            format!("module `{m}` can run commands, touch files or load code"),
        );
    }
    if module == "torch" && (name.ends_with("Storage") || is_torch_dtype(name)) {
        return (Class::Safe, "torch storage type or dtype".into());
    }
    if SAFE_PREFIXES.iter().any(|p| full.starts_with(p)) {
        return (
            Class::Safe,
            "data-only class (rebuilt via __setstate__)".into(),
        );
    }
    if module == "__main__" {
        return (
            Class::Suspicious,
            "class from the saving script: loading imports user code".into(),
        );
    }
    (
        Class::Suspicious,
        "not on the allowlist: loading imports this module (review it)".into(),
    )
}

fn is_torch_dtype(name: &str) -> bool {
    matches!(
        name,
        "float32"
            | "float"
            | "float64"
            | "double"
            | "float16"
            | "half"
            | "bfloat16"
            | "int8"
            | "uint8"
            | "int16"
            | "short"
            | "int32"
            | "int"
            | "int64"
            | "long"
            | "bool"
            | "complex64"
            | "complex128"
            | "cfloat"
            | "cdouble"
            | "uint16"
            | "uint32"
            | "uint64"
            | "qint8"
            | "quint8"
            | "qint32"
            | "quint4x2"
            | "float8_e4m3fn"
            | "float8_e5m2"
            | "float8_e4m3fnuz"
            | "float8_e5m2fnuz"
            | "float8_e8m0fnu"
            | "float4_e2m1fn_x2"
    )
}

/// The security report of one or more scans: verdict, reasons, imports.
pub(crate) fn verdict(scans: &[(&str, &Scan)]) -> Value {
    let mut worst = Class::Safe;
    let mut reasons: Vec<String> = Vec::new();
    let mut imports = Vec::new();
    let mut errors = Vec::new();
    let mut seen = HashSet::new();
    for (label, s) in scans {
        for i in &s.imports {
            let (c, why) = classify(&i.module, &i.name);
            worst = worst.max(c);
            let full = format!("{}.{}", i.module, i.name);
            if c != Class::Safe && seen.insert(full.clone()) {
                reasons.push(format!("{}: {full} ({why})", c.as_str()));
            }
            let mut row = json!({"global": full, "class": c.as_str(), "via": i.via, "count": i.count, "offset": i.offset});
            if !label.is_empty() {
                row["member"] = json!(label);
            }
            imports.push(row);
        }
        if let Some(e) = &s.error {
            errors.push(if label.is_empty() {
                e.clone()
            } else {
                format!("{label}: {e}")
            });
        }
    }
    let v = match worst {
        Class::Dangerous => "dangerous",
        _ if !errors.is_empty() => "unparsed",
        Class::Suspicious => "suspicious",
        Class::Safe => "safe",
    };
    if v == "unparsed" {
        reasons
            .push("the opcode walk stopped early; globals after that point were not seen".into());
    }
    let mut out = json!({
        "verdict": v,
        "loaded": false,
        "note": "scanned opcode by opcode; nothing was unpickled, imported or called",
        "reasons": reasons,
        "imports": imports,
    });
    if !errors.is_empty() {
        out["errors"] = json!(errors);
    }
    out
}

/// Per-scan facts: protocol, opcode histogram, counts.
pub(crate) fn facts(s: &Scan) -> Value {
    json!({
        "protocol": s.protocol.unwrap_or(0),
        "pickles": s.roots.len(),
        "opcodes": s.opcount,
        "opcode_histogram": s.ops,
        "calls": s.calls,
        "persistent_ids": s.persids,
        "bytes_scanned": s.end,
        "structure_truncated": s.truncated,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn run(b: &[u8]) -> Scan {
        let lim = Limits::new(Instant::now() + Duration::from_secs(10));
        scan(&mut Streamed(io::Cursor::new(b.to_vec())), 0, 8, lim)
    }

    #[test]
    fn protocol0_global_reduce_is_dangerous() {
        let s = run(b"cos\nsystem\n(S'echo pwned'\ntR.");
        assert!(s.error.is_none(), "{:?}", s.error);
        let v = verdict(&[("", &s)]);
        assert_eq!(v["verdict"], "dangerous");
        assert_eq!(v["imports"][0]["global"], "os.system");
        assert_eq!(s.calls, 1);
    }

    #[test]
    fn stack_global_resolves_through_memo() {
        // PROTO 4, "builtins" MEMOIZE, "eval" MEMOIZE, BINGET 0, BINGET 1, STACK_GLOBAL, "1+1" TUPLE1 REDUCE STOP
        let mut b = vec![0x80, 4, 0x8c, 8];
        b.extend_from_slice(b"builtins");
        b.extend_from_slice(&[0x94, 0x8c, 4]);
        b.extend_from_slice(b"eval");
        b.extend_from_slice(&[0x94, 0x30, 0x30, b'h', 0, b'h', 1, 0x93, 0x8c, 3]);
        b.extend_from_slice(b"1+1");
        b.extend_from_slice(&[0x85, b'R', b'.']);
        let s = run(&b);
        assert!(s.error.is_none(), "{:?}", s.error);
        assert_eq!(verdict(&[("", &s)])["verdict"], "dangerous");
        assert_eq!(s.imports[0].name, "eval");
    }

    #[test]
    fn unknown_opcode_is_unparsed_not_guessed() {
        let s = run(&[0x80, 2, 0xff, b'.']);
        assert!(s.error.as_deref().unwrap().contains("unknown opcode 0xff"));
        assert_eq!(verdict(&[("", &s)])["verdict"], "unparsed");
        let t = run(&[0x80, 2, b']', 0x71]);
        assert_eq!(verdict(&[("", &t)])["verdict"], "unparsed");
    }

    #[test]
    fn dangerous_before_a_parse_error_stays_dangerous() {
        let s = run(b"csubprocess\nPopen\n\xff");
        assert_eq!(verdict(&[("", &s)])["verdict"], "dangerous");
    }

    #[test]
    fn unresolved_stack_global_is_suspicious() {
        let s = run(&[0x80, 4, b'K', 1, b'K', 2, 0x93, 0x30, b'N', b'.']);
        assert!(s.error.is_none(), "{:?}", s.error);
        assert_eq!(verdict(&[("", &s)])["verdict"], "suspicious");
    }

    #[test]
    fn plain_data_is_safe_and_previewed() {
        // {'a': [1, 'x']} protocol 2
        let b = [
            0x80, 2, b'}', b'q', 0, b'U', 1, b'a', b']', b'q', 1, b'(', b'K', 1, b'U', 1, b'x',
            b'e', b's', b'.',
        ];
        let s = run(&b);
        assert!(s.error.is_none(), "{:?}", s.error);
        assert_eq!(verdict(&[("", &s)])["verdict"], "safe");
        let p = s.preview(s.roots[0], 4, &mut 100);
        assert_eq!(p, json!({"a": [1, "x"]}));
    }

    #[test]
    fn self_referencing_list_terminates() {
        // l = []; l.append(l)
        let b = [0x80, 2, b']', b'q', 0, b'h', 0, b'a', b'.'];
        let s = run(&b);
        assert!(s.error.is_none());
        let p = s.preview(s.roots[0], 6, &mut 50);
        assert!(p.is_array());
    }

    #[test]
    fn classify_examples() {
        assert_eq!(
            classify("torch._utils", "_rebuild_tensor_v2").0,
            Class::Safe
        );
        assert_eq!(classify("torch", "FloatStorage").0, Class::Safe);
        assert_eq!(classify("builtins", "getattr").0, Class::Dangerous);
        assert_eq!(classify("os.path", "join").0, Class::Dangerous);
        assert_eq!(classify("posix", "system").0, Class::Dangerous);
        assert_eq!(classify("osmosis", "x").0, Class::Suspicious);
        assert_eq!(classify("__main__", "Net").0, Class::Suspicious);
        assert_eq!(classify("torch.nn.modules.linear", "Linear").0, Class::Safe);
    }
}
