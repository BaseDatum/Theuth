//! Instruction decoding: iced-x86 for x86 (16/32/64-bit), yaxpeax-arm for AArch64 and ARMv7/Thumb.
//!
//! Decoding is a bounded linear sweep from a start address; callers pick bounds (a symbol's extent, or a count) so
//! data in code sections is mislabelled only when nothing better is known, and say so.

use crate::hex;
use crate::program::{Arch, Program, Section};
use formats::{Ctx, FmtError};
use iced_x86::{Decoder, DecoderOptions, FlowControl, Formatter, SymbolResolver, SymbolResult};
use std::collections::BTreeMap;
use std::sync::Arc;
use yaxpeax_arch::{Decoder as _, LengthedInstruction, U8Reader};

/// How control leaves an instruction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Flow {
    Next,
    Jump,
    CondJump,
    IndirectJump,
    Call,
    IndirectCall,
    Return,
    /// `int`, `svc`, `syscall`: control normally comes back.
    Interrupt,
    /// `ud2`, `brk`, `udf`, undecodable bytes: control does not continue.
    Stop,
}

impl Flow {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Flow::Next => "next",
            Flow::Jump => "jump",
            Flow::CondJump => "cond_jump",
            Flow::IndirectJump => "indirect_jump",
            Flow::Call => "call",
            Flow::IndirectCall => "indirect_call",
            Flow::Return => "return",
            Flow::Interrupt => "interrupt",
            Flow::Stop => "stop",
        }
    }
    /// Ends a basic block.
    pub(crate) fn ends_block(self) -> bool {
        matches!(
            self,
            Flow::Jump | Flow::CondJump | Flow::IndirectJump | Flow::Return | Flow::Stop
        )
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Insn {
    pub addr: u64,
    pub bytes: Vec<u8>,
    pub text: String,
    pub flow: Flow,
    /// Direct branch/call target or PC-relative address.
    pub target: Option<u64>,
    /// Symbol for `target`, or the relocation applied to this instruction in an object file.
    pub note: Option<String>,
    pub invalid: bool,
}

/// x86 assembler syntax.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Syntax {
    Intel,
    Att,
    Masm,
    Nasm,
}

impl Syntax {
    pub(crate) fn parse(s: Option<&str>) -> Result<Self, FmtError> {
        Ok(match s.unwrap_or("intel").to_ascii_lowercase().as_str() {
            "intel" => Syntax::Intel,
            "att" | "at&t" | "gas" => Syntax::Att,
            "masm" => Syntax::Masm,
            "nasm" => Syntax::Nasm,
            o => {
                return Err(FmtError::Args(format!(
                    "unknown syntax {o:?}; use intel, att, masm or nasm"
                )))
            }
        })
    }
}

/// Code mode for one decode run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    X86(u32),
    A64,
    Arm,
    Thumb,
}

impl Mode {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Mode::X86(16) => "x86-16",
            Mode::X86(32) => "x86",
            Mode::X86(_) => "x86-64",
            Mode::A64 => "aarch64",
            Mode::Arm => "arm",
            Mode::Thumb => "thumb",
        }
    }
}

/// The decode mode for `addr` in `p`, honouring an explicit `mode` argument.
pub(crate) fn mode_for(
    p: &Program<'_>,
    addr: u64,
    explicit: Option<&str>,
) -> Result<Mode, FmtError> {
    if let Some(m) = explicit {
        return Ok(match m.to_ascii_lowercase().as_str() {
            "x86-16" | "x86_16" | "16" | "real" => Mode::X86(16),
            "x86" | "x86-32" | "i386" | "32" => Mode::X86(32),
            "x86-64" | "x86_64" | "x64" | "amd64" | "64" => Mode::X86(64),
            "aarch64" | "arm64" | "a64" => Mode::A64,
            "arm" | "a32" => Mode::Arm,
            "thumb" | "t32" => Mode::Thumb,
            o => {
                return Err(FmtError::Args(format!(
                    "unknown mode {o:?}; use x86-16, x86, x86-64, aarch64, arm or thumb"
                )))
            }
        });
    }
    Ok(match &p.arch {
        Arch::X86_16 => Mode::X86(16),
        Arch::X86_32 => Mode::X86(32),
        Arch::X86_64 => Mode::X86(64),
        Arch::A64 => Mode::A64,
        Arch::Arm => {
            if p.is_thumb(addr) {
                Mode::Thumb
            } else {
                Mode::Arm
            }
        }
        Arch::Other(a) => {
            let why = if a.contains("Cuda") || a.contains("cuda") {
                " (CUDA SASS needs NVIDIA's proprietary nvdisasm; list sections and symbols instead)"
            } else {
                ""
            };
            return Err(FmtError::Unsupported(format!(
                "no disassembler for {a}{why}; supported: x86, x86-64, x86-16, AArch64, ARM/Thumb"
            )));
        }
    })
}

/// Address → (size, name) table the x86 formatter uses to print `call classify` instead of `call 0x1130`.
struct Names {
    table: BTreeMap<u64, (u64, String)>,
    /// Relocatable object: memory displacements are unrelocated, so only branch targets get names.
    relocatable: bool,
}

impl Names {
    fn build(p: &Program<'_>, sec: &Section) -> Self {
        let mut table = BTreeMap::new();
        for s in &p.symbols {
            if p.relocatable && s.section != Some(sec.index) {
                continue;
            }
            if matches!(s.kind, "function" | "object" | "label") {
                table.entry(s.addr).or_insert((s.size, s.demangled.clone()));
            }
        }
        for (a, n) in &p.addr_names {
            table.insert(*a, (0, n.clone()));
        }
        Names {
            table,
            relocatable: p.relocatable,
        }
    }
    fn lookup(&self, addr: u64) -> Option<(u64, &str)> {
        let (a, (size, name)) = self.table.range(..=addr).next_back()?;
        (addr == *a || addr < a + size).then_some((*a, name.as_str()))
    }
}

struct Resolver(Arc<Names>);

impl SymbolResolver for Resolver {
    fn symbol(
        &mut self,
        i: &iced_x86::Instruction,
        _o: u32,
        io: Option<u32>,
        address: u64,
        _s: u32,
    ) -> Option<SymbolResult<'_>> {
        use iced_x86::{OpKind, Register};
        // Name branch targets and absolute or RIP-relative memory operands; never immediates or base+disp offsets.
        match io.map(|k| i.op_kind(k))? {
            OpKind::NearBranch16 | OpKind::NearBranch32 | OpKind::NearBranch64 => {}
            OpKind::Memory if !self.0.relocatable => {
                let rip = i.is_ip_rel_memory_operand();
                let absolute =
                    i.memory_base() == Register::None && i.memory_index() == Register::None;
                if !(rip || absolute) {
                    return None;
                }
            }
            _ => return None,
        }
        self.0
            .lookup(address)
            .map(|(a, n)| SymbolResult::with_string(a, n.to_string()))
    }
}

fn formatter(syntax: Syntax, names: Arc<Names>) -> Box<dyn Formatter> {
    let r: Option<Box<dyn SymbolResolver>> = Some(Box::new(Resolver(names)));
    let mut f: Box<dyn Formatter> = match syntax {
        Syntax::Intel => Box::new(iced_x86::IntelFormatter::with_options(r, None)),
        Syntax::Att => Box::new(iced_x86::GasFormatter::with_options(r, None)),
        Syntax::Masm => Box::new(iced_x86::MasmFormatter::with_options(r, None)),
        Syntax::Nasm => Box::new(iced_x86::NasmFormatter::with_options(r, None)),
    };
    f.options_mut().set_first_operand_char_index(8);
    f.options_mut().set_space_after_operand_separator(true);
    f
}

/// Decode from `start` in `sec` until `end` (exclusive) or `max` instructions.
#[allow(clippy::too_many_arguments)]
pub(crate) fn decode(
    ctx: &Ctx,
    p: &Program<'_>,
    sec: &Section,
    start: u64,
    end: u64,
    max: usize,
    mode: Mode,
    syntax: Syntax,
) -> Result<Vec<Insn>, FmtError> {
    let bytes = p.bytes_from(sec, start);
    let limit = end.saturating_sub(start).min(bytes.len() as u64) as usize;
    let bytes = &bytes[..limit];
    let names = Arc::new(Names::build(p, sec));
    let mut out = match mode {
        Mode::X86(bits) => decode_x86(ctx, bytes, start, max, bits, syntax, names.clone())?,
        Mode::A64 => decode_a64(ctx, bytes, start, max)?,
        Mode::Arm | Mode::Thumb => decode_arm(ctx, bytes, start, max, mode == Mode::Thumb)?,
    };
    for i in &mut out {
        if i.note.is_none() {
            if let Some(t) = i.target {
                i.note = names.lookup(t).map(|(a, n)| {
                    if a == t {
                        n.to_string()
                    } else {
                        format!("{n}+{}", hex(t - a))
                    }
                });
            }
        }
        if p.relocatable {
            let off = i.addr - sec.addr;
            if let Some(r) =
                (0..i.bytes.len() as u64).find_map(|k| p.relocs.get(&(sec.index, off + k)))
            {
                i.note = Some(format!("reloc {r}"));
            }
        }
    }
    Ok(out)
}

fn decode_x86(
    ctx: &Ctx,
    bytes: &[u8],
    start: u64,
    max: usize,
    bits: u32,
    syntax: Syntax,
    names: Arc<Names>,
) -> Result<Vec<Insn>, FmtError> {
    let mut dec = Decoder::with_ip(bits, bytes, start, DecoderOptions::NONE);
    let mut fmt = formatter(syntax, names);
    let mut out = Vec::new();
    let mut ins = iced_x86::Instruction::default();
    while dec.can_decode() && out.len() < max {
        if out.len() % 4096 == 0 {
            ctx.check_deadline()?;
        }
        let pos = dec.position();
        dec.decode_out(&mut ins);
        let len = ins.len().max(1);
        let raw = bytes[pos..(pos + len).min(bytes.len())].to_vec();
        if ins.is_invalid() {
            out.push(Insn {
                addr: ins.ip(),
                bytes: raw,
                text: "(bad)".into(),
                flow: Flow::Stop,
                target: None,
                note: None,
                invalid: true,
            });
            continue;
        }
        let mut text = String::new();
        fmt.format(&ins, &mut text);
        let near = matches!(
            ins.op0_kind(),
            iced_x86::OpKind::NearBranch16
                | iced_x86::OpKind::NearBranch32
                | iced_x86::OpKind::NearBranch64
        );
        let (flow, target) = match ins.flow_control() {
            FlowControl::Next | FlowControl::XbeginXabortXend => (Flow::Next, None),
            FlowControl::UnconditionalBranch => (
                if near { Flow::Jump } else { Flow::IndirectJump },
                near.then(|| ins.near_branch_target()),
            ),
            FlowControl::ConditionalBranch => (Flow::CondJump, Some(ins.near_branch_target())),
            FlowControl::IndirectBranch => (Flow::IndirectJump, None),
            FlowControl::Call => (
                if near { Flow::Call } else { Flow::IndirectCall },
                near.then(|| ins.near_branch_target()),
            ),
            FlowControl::IndirectCall => (Flow::IndirectCall, None),
            FlowControl::Return => (Flow::Return, None),
            FlowControl::Interrupt => (Flow::Interrupt, None),
            FlowControl::Exception => (Flow::Stop, None),
        };
        let target = target.or_else(|| {
            ins.is_ip_rel_memory_operand()
                .then(|| ins.ip_rel_memory_address())
        });
        out.push(Insn {
            addr: ins.ip(),
            bytes: raw,
            text,
            flow,
            target,
            note: None,
            invalid: false,
        });
    }
    Ok(out)
}

/// Replace yaxpeax's `$+0x10` / `$-0x8` relative operand with the absolute target.
fn absolute(text: &str, target: u64) -> String {
    match text.find("$+").or_else(|| text.find("$-")) {
        Some(i) => {
            let rest = &text[i + 2..];
            let n = rest
                .find(|c: char| !(c.is_ascii_hexdigit() || c == 'x'))
                .unwrap_or(rest.len());
            format!("{}{}{}", &text[..i], hex(target), &rest[n..])
        }
        None => text.to_string(),
    }
}

fn decode_a64(ctx: &Ctx, bytes: &[u8], start: u64, max: usize) -> Result<Vec<Insn>, FmtError> {
    use yaxpeax_arm::armv8::a64::{InstDecoder, Opcode, Operand};
    let dec = InstDecoder::default();
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos + 4 <= bytes.len() && out.len() < max {
        if out.len() % 4096 == 0 {
            ctx.check_deadline()?;
        }
        let addr = start + pos as u64;
        let raw = bytes[pos..pos + 4].to_vec();
        let mut r = U8Reader::new(&bytes[pos..pos + 4]);
        match dec.decode(&mut r) {
            Ok(i) => {
                let pc = i.operands.iter().find_map(|o| {
                    if let Operand::PCOffset(off) = o {
                        Some(*off)
                    } else {
                        None
                    }
                });
                let target = pc.map(|off| {
                    let base = if i.opcode == Opcode::ADRP {
                        addr & !0xfff
                    } else {
                        addr
                    };
                    base.wrapping_add(off as u64)
                });
                let flow = match i.opcode {
                    Opcode::B => Flow::Jump,
                    Opcode::Bcc(_) | Opcode::CBZ | Opcode::CBNZ | Opcode::TBZ | Opcode::TBNZ => {
                        Flow::CondJump
                    }
                    Opcode::BL => Flow::Call,
                    Opcode::BLR | Opcode::BLRAA | Opcode::BLRAAZ => Flow::IndirectCall,
                    Opcode::BR | Opcode::BRAA | Opcode::BRAAZ => Flow::IndirectJump,
                    Opcode::RET | Opcode::RETAA | Opcode::RETAB | Opcode::ERET => Flow::Return,
                    Opcode::BRK | Opcode::HLT | Opcode::UDF => Flow::Stop,
                    Opcode::SVC | Opcode::HVC | Opcode::SMC => Flow::Interrupt,
                    _ => Flow::Next,
                };
                let text = i.to_string();
                let text = match target {
                    Some(t) => absolute(&text, t),
                    None => text,
                };
                out.push(Insn {
                    addr,
                    bytes: raw,
                    text,
                    flow,
                    target,
                    note: None,
                    invalid: false,
                });
            }
            Err(_) => out.push(Insn {
                addr,
                bytes: raw,
                text: "(bad)".into(),
                flow: Flow::Stop,
                target: None,
                note: None,
                invalid: true,
            }),
        }
        pos += 4;
    }
    Ok(out)
}

fn decode_arm(
    ctx: &Ctx,
    bytes: &[u8],
    start: u64,
    max: usize,
    thumb: bool,
) -> Result<Vec<Insn>, FmtError> {
    use yaxpeax_arm::armv7::{ConditionCode, InstDecoder, Opcode, Operand};
    let dec = if thumb {
        InstDecoder::default_thumb()
    } else {
        InstDecoder::default()
    };
    let step = if thumb { 2 } else { 4 };
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos + step <= bytes.len() && out.len() < max {
        if out.len() % 4096 == 0 {
            ctx.check_deadline()?;
        }
        let addr = start + pos as u64;
        let mut r = U8Reader::new(&bytes[pos..]);
        match dec.decode(&mut r) {
            Ok(i) => {
                let len = (i.len().to_const() as usize).max(step);
                let raw = bytes[pos..(pos + len).min(bytes.len())].to_vec();
                let pc = addr + if thumb { 4 } else { 8 };
                let target = i.operands.iter().find_map(|o| match o {
                    Operand::BranchOffset(off) => {
                        Some(pc.wrapping_add(((*off as i64) << 2) as u64))
                    }
                    Operand::BranchThumbOffset(off) => {
                        Some(pc.wrapping_add(((*off as i64) << 1) as u64) & !1)
                    }
                    _ => None,
                });
                let writes_pc = i.operands.iter().any(|o| match o {
                    Operand::RegList(l) => l & 0x8000 != 0,
                    _ => false,
                });
                let first_reg = i.operands.iter().find_map(|o| {
                    if let Operand::Reg(r) = o {
                        Some(r.number())
                    } else {
                        None
                    }
                });
                let cond = i.condition != ConditionCode::AL;
                let flow = match i.opcode {
                    Opcode::B if target.is_some() => {
                        if cond {
                            Flow::CondJump
                        } else {
                            Flow::Jump
                        }
                    }
                    Opcode::CBZ | Opcode::CBNZ => Flow::CondJump,
                    Opcode::BL | Opcode::BLX if target.is_some() => Flow::Call,
                    Opcode::BLX => Flow::IndirectCall,
                    Opcode::BX if first_reg == Some(14) => Flow::Return,
                    Opcode::BX => Flow::IndirectJump,
                    Opcode::POP | Opcode::LDM(..) if writes_pc => Flow::Return,
                    Opcode::UDF => Flow::Stop,
                    _ => Flow::Next,
                };
                let flow = if cond && matches!(flow, Flow::Return | Flow::IndirectJump) {
                    Flow::CondJump
                } else {
                    flow
                };
                let text = i.to_string();
                let text = match target {
                    Some(t) => absolute(&text, t),
                    None => text,
                };
                out.push(Insn {
                    addr,
                    bytes: raw,
                    text,
                    flow,
                    target,
                    note: None,
                    invalid: false,
                });
                pos += len;
            }
            Err(_) => {
                let raw = bytes[pos..pos + step].to_vec();
                out.push(Insn {
                    addr,
                    bytes: raw,
                    text: "(bad)".into(),
                    flow: Flow::Stop,
                    target: None,
                    note: None,
                    invalid: true,
                });
                pos += step;
            }
        }
    }
    Ok(out)
}

/// `0x1000:  55                    push rbp    ; classify` listing lines.
pub(crate) fn listing(insns: &[Insn], show_bytes: bool) -> String {
    let mut s = String::new();
    let width = insns
        .iter()
        .map(|i| i.bytes.len())
        .max()
        .unwrap_or(0)
        .min(10)
        * 3;
    for i in insns {
        s.push_str(&format!("{:#010x}:  ", i.addr));
        if show_bytes {
            let b: String = i
                .bytes
                .iter()
                .take(10)
                .map(|b| format!("{b:02x} "))
                .collect();
            s.push_str(&format!("{b:width$} "));
        }
        s.push_str(&i.text);
        if let Some(n) = &i.note {
            s.push_str("    ; ");
            s.push_str(n);
        }
        s.push('\n');
    }
    s
}
