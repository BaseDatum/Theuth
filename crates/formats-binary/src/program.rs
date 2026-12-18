//! One loaded image (an ELF/PE/Mach-O/COFF file, one slice of a fat Mach-O, or a raw DOS image) reduced to what
//! disassembly needs: architecture, sections with their bytes, symbols, entry point and relocation names.

use crate::container::Container;
use crate::{demangle, hex};
use formats::FmtError;
use object::{
    Object, ObjectKind, ObjectSection, ObjectSymbol, RelocationTarget, SectionKind, SymbolKind,
};
use std::collections::{BTreeMap, HashMap};

/// An instruction set the disassembler handles (or not).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Arch {
    X86_16,
    X86_32,
    X86_64,
    A64,
    /// 32-bit ARM; functions may be Thumb.
    Arm,
    /// Anything else (name for messages).
    Other(String),
}

impl Arch {
    pub(crate) fn name(&self) -> String {
        match self {
            Arch::X86_16 => "x86-16".into(),
            Arch::X86_32 => "x86".into(),
            Arch::X86_64 => "x86-64".into(),
            Arch::A64 => "aarch64".into(),
            Arch::Arm => "arm".into(),
            Arch::Other(s) => s.clone(),
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Section {
    pub index: usize,
    pub name: String,
    pub addr: u64,
    pub size: u64,
    /// File offset and size of the bytes backing it (within the slice), if any.
    pub file: Option<(u64, u64)>,
    pub exec: bool,
    pub kind: &'static str,
}

#[derive(Clone, Debug)]
pub(crate) struct Symbol {
    pub name: String,
    pub demangled: String,
    pub addr: u64,
    /// 0 when unknown; `functions()` fills sizes from the next symbol.
    pub size: u64,
    pub section: Option<usize>,
    pub kind: &'static str,
    /// ARM: the symbol is Thumb code.
    pub thumb: bool,
}

pub(crate) struct Program<'d> {
    /// The image bytes (a fat slice is just that slice).
    pub data: &'d [u8],
    /// Offset of `data` within the file.
    pub base_off: u64,
    pub arch: Arch,
    pub bits: u8,
    pub little_endian: bool,
    pub relocatable: bool,
    pub entry: Option<u64>,
    pub sections: Vec<Section>,
    /// Defined symbols, sorted by address.
    pub symbols: Vec<Symbol>,
    /// Extra address names: PE import address table slots ("KERNEL32.dll!ExitProcess").
    pub addr_names: BTreeMap<u64, String>,
    /// Relocatable objects: (section index, offset in section) → relocation target name.
    pub relocs: HashMap<(usize, u64), String>,
    /// ARM mapping symbols: address → 't' (Thumb), 'a' (ARM), 'd' (data).
    pub arm_map: BTreeMap<u64, char>,
    /// Fat Mach-O: the slice name.
    pub slice: Option<String>,
}

fn section_kind(k: SectionKind) -> &'static str {
    match k {
        SectionKind::Text => "code",
        SectionKind::Data | SectionKind::Tls => "data",
        SectionKind::ReadOnlyData
        | SectionKind::ReadOnlyString
        | SectionKind::ReadOnlyDataWithRel => "rodata",
        SectionKind::UninitializedData | SectionKind::UninitializedTls => "bss",
        SectionKind::Debug | SectionKind::DebugString => "debug",
        SectionKind::Linker | SectionKind::Metadata | SectionKind::Note => "metadata",
        _ => "other",
    }
}

/// Whether a thin Mach-O image (`data` starts at its header) has an `LC_MAIN` load command.
fn macho_has_lc_main(data: &[u8]) -> bool {
    const LC_MAIN: u32 = 0x8000_0028;
    let Some(magic) = data
        .get(..4)
        .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    else {
        return false;
    };
    let (le, header) = match magic {
        0xfeed_face => (true, 28),
        0xfeed_facf => (true, 32),
        0xcefa_edfe => (false, 28),
        0xcffa_edfe => (false, 32),
        _ => return false,
    };
    let u32_at = |o: usize| {
        data.get(o..o + 4).map(|b| {
            let b = [b[0], b[1], b[2], b[3]];
            if le {
                u32::from_le_bytes(b)
            } else {
                u32::from_be_bytes(b)
            }
        })
    };
    let Some(ncmds) = u32_at(16) else {
        return false;
    };
    let mut at = header;
    for _ in 0..ncmds.min(4096) {
        let (Some(cmd), Some(size)) = (u32_at(at), u32_at(at + 4)) else {
            return false;
        };
        if cmd == LC_MAIN {
            return true;
        }
        if size < 8 {
            return false;
        }
        at += size as usize;
    }
    false
}

/// Fat Mach-O slices: (arch name, offset, size).
pub(crate) fn fat_slices(data: &[u8]) -> Result<Vec<(String, u64, u64)>, FmtError> {
    let multi = goblin::mach::MultiArch::new(data)
        .map_err(|e| FmtError::Parse(format!("fat Mach-O: {e}")))?;
    let arches = multi
        .arches()
        .map_err(|e| FmtError::Parse(format!("fat Mach-O: {e}")))?;
    Ok(arches
        .iter()
        .map(|a| {
            let name =
                goblin::mach::constants::cputype::get_arch_name_from_types(a.cputype, a.cpusubtype)
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("cpu{:#x}", a.cputype));
            (name, u64::from(a.offset), u64::from(a.size))
        })
        .collect())
}

/// Pick a fat slice by name (`arm64`, `x86_64`, ...; default the first).
pub(crate) fn pick_slice<'d>(
    data: &'d [u8],
    want: Option<&str>,
) -> Result<(&'d [u8], u64, String), FmtError> {
    let slices = fat_slices(data)?;
    let names: Vec<&str> = slices.iter().map(|s| s.0.as_str()).collect();
    let pick = match want {
        Some(w) => slices
            .iter()
            .find(|s| s.0.eq_ignore_ascii_case(w) || (w == "aarch64" && s.0.starts_with("arm64")))
            .ok_or_else(|| {
                FmtError::Args(format!("no `{w}` slice; slices: {}", names.join(", ")))
            })?,
        None => slices
            .first()
            .ok_or_else(|| FmtError::Parse("fat Mach-O with no slices".into()))?,
    };
    let (off, size) = (pick.1 as usize, pick.2 as usize);
    let bytes = data
        .get(off..off.saturating_add(size))
        .ok_or_else(|| FmtError::Parse(format!("slice {} lies outside the file", pick.0)))?;
    Ok((bytes, pick.1, pick.0.clone()))
}

impl<'d> Program<'d> {
    /// Load `data` (a whole file) as `container`; `slice` picks a fat Mach-O architecture.
    pub(crate) fn load(
        data: &'d [u8],
        container: Container,
        slice: Option<&str>,
    ) -> Result<Program<'d>, FmtError> {
        match container {
            Container::Com => Ok(Self::raw16(data, container, 0x100, 0, data.len() as u64, Some(0x100))),
            Container::Mz => Self::mz(data),
            Container::Fat => {
                let (bytes, off, name) = pick_slice(data, slice)?;
                let mut p = Self::object(bytes, Container::MachO)?;
                p.base_off = off;
                p.slice = Some(name);
                Ok(p)
            }
            Container::Wasm => Err(FmtError::Unsupported(
                "WebAssembly has no machine code to disassemble here; use query kind `disasm` with `function`".into(),
            )),
            c => Self::object(data, c),
        }
    }

    fn raw16(
        data: &'d [u8],
        container: Container,
        addr: u64,
        off: u64,
        len: u64,
        entry: Option<u64>,
    ) -> Self {
        Program {
            data,
            base_off: 0,
            arch: Arch::X86_16,
            bits: 16,
            little_endian: true,
            relocatable: false,
            entry,
            sections: vec![Section {
                index: 0,
                name: if container == Container::Com {
                    ".com".into()
                } else {
                    ".load".into()
                },
                addr,
                size: len,
                file: Some((off, len)),
                exec: true,
                kind: "code",
            }],
            symbols: Vec::new(),
            addr_names: BTreeMap::new(),
            relocs: HashMap::new(),
            arm_map: BTreeMap::new(),
            slice: None,
        }
    }

    /// DOS MZ without PE: the load module starts after the header; addresses are offsets into it.
    fn mz(data: &'d [u8]) -> Result<Program<'d>, FmtError> {
        let w = |at: usize| {
            data.get(at..at + 2)
                .map(|b| u16::from_le_bytes([b[0], b[1]]) as u64)
                .unwrap_or(0)
        };
        let hdr = w(8) * 16;
        let (cblp, cp) = (w(2), w(4));
        let image_end = if cp == 0 {
            data.len() as u64
        } else {
            (cp * 512 - if cblp == 0 { 0 } else { 512 - cblp }).min(data.len() as u64)
        };
        if hdr >= image_end {
            return Err(FmtError::Parse(
                "DOS MZ header larger than the image".into(),
            ));
        }
        let (ip, cs) = (w(0x14), w(0x16));
        let entry = ((cs << 4) + ip) & 0xF_FFFF;
        Ok(Self::raw16(
            data,
            Container::Mz,
            0,
            hdr,
            image_end - hdr,
            Some(entry),
        ))
    }

    fn object(data: &'d [u8], container: Container) -> Result<Program<'d>, FmtError> {
        let f = object::File::parse(data)
            .map_err(|e| FmtError::Parse(format!("{}: {e}", container.as_str())))?;
        let arch = match f.architecture() {
            object::Architecture::X86_64 => Arch::X86_64,
            object::Architecture::I386 => Arch::X86_32,
            object::Architecture::Aarch64 => Arch::A64,
            object::Architecture::Arm => Arch::Arm,
            a => Arch::Other(format!("{a:?}")),
        };
        let relocatable = f.kind() == ObjectKind::Relocatable;
        let mut sections = Vec::new();
        for s in f.sections() {
            let name = s.name().unwrap_or("?").to_string();
            let kind = section_kind(s.kind());
            sections.push(Section {
                index: s.index().0,
                name,
                addr: s.address(),
                size: s.size(),
                file: s.file_range().filter(|r| r.1 > 0),
                exec: s.kind() == SectionKind::Text,
                kind,
            });
        }
        let mut symbols = Vec::new();
        let mut arm_map = BTreeMap::new();
        let mut seen = std::collections::HashSet::new();
        for sym in f.symbols().chain(f.dynamic_symbols()) {
            if sym.is_undefined() || matches!(sym.kind(), SymbolKind::Section | SymbolKind::File) {
                continue;
            }
            let Ok(name) = sym.name() else { continue };
            if name.is_empty() {
                continue;
            }
            let mut addr = sym.address();
            if arch == Arch::Arm || arch == Arch::A64 {
                if let Some(m) = name.strip_prefix('$').and_then(|r| r.chars().next()) {
                    if matches!(m, 't' | 'a' | 'd' | 'x')
                        && (name.len() == 2 || name.as_bytes().get(2) == Some(&b'.'))
                    {
                        arm_map.insert(addr, if m == 'x' { 'a' } else { m });
                        continue;
                    }
                }
            }
            let kind = match sym.kind() {
                SymbolKind::Text => "function",
                SymbolKind::Data => "object",
                SymbolKind::Tls => "tls",
                _ => "label",
            };
            let mut thumb = false;
            if arch == Arch::Arm && kind == "function" && addr & 1 == 1 {
                thumb = true;
                addr &= !1;
            }
            let section = sym.section_index().map(|i| i.0);
            if !seen.insert((name.to_string(), addr, section)) {
                continue;
            }
            symbols.push(Symbol {
                demangled: demangle(name),
                name: name.to_string(),
                addr,
                size: sym.size(),
                section,
                kind,
                thumb,
            });
        }
        let mut addr_names = BTreeMap::new();
        if container == Container::Pe {
            if let Ok(pe) = goblin::pe::PE::parse(data) {
                for e in &pe.exports {
                    let Some(n) = e.name else { continue };
                    let addr = pe.image_base + e.rva as u64;
                    if e.reexport.is_none()
                        && !symbols
                            .iter()
                            .any(|s: &Symbol| s.addr == addr && s.name == n)
                    {
                        let section = sections
                            .iter()
                            .find(|s| s.addr <= addr && addr < s.addr + s.size.max(1))
                            .map(|s| s.index);
                        symbols.push(Symbol {
                            name: n.into(),
                            demangled: demangle(n),
                            addr,
                            size: 0,
                            section,
                            kind: "function",
                            thumb: false,
                        });
                    }
                }
                for i in &pe.imports {
                    addr_names.insert(
                        pe.image_base + i.rva as u64,
                        format!("{}!{}", i.dll, i.name),
                    );
                }
            }
        }
        // ELF PLT stubs: entry k (after the PLT header) jumps through the k-th JUMP_SLOT relocation.
        if container == Container::Elf {
            let (header, slot_type) = match arch {
                Arch::X86_64 => (16, 7),
                Arch::A64 => (32, 1026),
                _ => (0, 0),
            };
            if let (true, Some(plt)) = (header > 0, f.section_by_name(".plt")) {
                let mut k = 0u64;
                for (_, r) in f.dynamic_relocations().into_iter().flatten() {
                    let object::RelocationFlags::Elf { r_type } = r.flags() else {
                        continue;
                    };
                    if r_type != object::elf::RelocationType(slot_type) {
                        continue;
                    }
                    if let RelocationTarget::Symbol(si) = r.target() {
                        if let Some(n) = f
                            .dynamic_symbol_table()
                            .and_then(|t| object::ObjectSymbolTable::symbol_by_index(&t, si).ok())
                            .and_then(|s| s.name().ok())
                        {
                            addr_names.insert(
                                plt.address() + header + 16 * k,
                                format!("{}@plt", demangle(n)),
                            );
                        }
                    }
                    k += 1;
                }
            }
        }
        let mut relocs = HashMap::new();
        if relocatable {
            for s in f.sections().filter(|s| s.kind() == SectionKind::Text) {
                for (off, r) in s.relocations() {
                    let RelocationTarget::Symbol(si) = r.target() else {
                        continue;
                    };
                    let Ok(t) = f.symbol_by_index(si) else {
                        continue;
                    };
                    let n = match t.name() {
                        Ok(n) if !n.is_empty() => demangle(n),
                        _ => t
                            .section_index()
                            .and_then(|i| f.section_by_index(i).ok())
                            .and_then(|s| s.name().ok().map(str::to_string))
                            .unwrap_or_default(),
                    };
                    if !n.is_empty() {
                        let n = if r.addend() != 0 && !matches!(r.addend(), -4 | -8) {
                            format!("{n}{:+}", r.addend())
                        } else {
                            n
                        };
                        relocs.insert((s.index().0, off), n);
                    }
                }
            }
        }
        symbols.sort_by(|a, b| a.addr.cmp(&b.addr).then_with(|| a.name.cmp(&b.name)));
        let mut entry = if relocatable {
            None
        } else {
            Some(f.entry()).filter(|&e| e != 0)
        };
        // Mach-O LC_MAIN gives `entryoff`, a file offset (object returns it as is); LC_UNIXTHREAD gives the pc.
        // Map the offset to its VM address through the segment that holds it.
        if f.format() == object::BinaryFormat::MachO && macho_has_lc_main(data) {
            if let Some(off) = entry {
                use object::ObjectSegment as _;
                entry = f
                    .segments()
                    .find_map(|s| {
                        let (start, len) = s.file_range();
                        (off >= start && off < start + len).then(|| s.address() + (off - start))
                    })
                    .or(entry);
            }
        }
        let mut p = Program {
            data,
            base_off: 0,
            arch,
            bits: if f.is_64() { 64 } else { 32 },
            little_endian: f.is_little_endian(),
            relocatable,
            entry,
            sections,
            symbols,
            addr_names,
            relocs,
            arm_map,
            slice: None,
        };
        p.fill_sizes();
        Ok(p)
    }

    /// Give size-less functions the distance to the next symbol in the same section (or the section end).
    fn fill_sizes(&mut self) {
        let n = self.symbols.len();
        for i in 0..n {
            if self.symbols[i].size != 0 || self.symbols[i].kind != "function" {
                continue;
            }
            let (addr, sec) = (self.symbols[i].addr, self.symbols[i].section);
            let next = self.symbols[i + 1..]
                .iter()
                .filter(|s| {
                    s.section == sec && s.addr > addr && matches!(s.kind, "function" | "label")
                })
                .map(|s| s.addr)
                .next();
            let end = next.or_else(|| self.section_of(sec, addr).map(|s| s.addr + s.size));
            if let Some(e) = end {
                self.symbols[i].size = e.saturating_sub(addr);
            }
        }
    }

    /// The section with index `idx`, or else the first file-backed section containing `addr` (code first).
    pub(crate) fn section_of(&self, idx: Option<usize>, addr: u64) -> Option<&Section> {
        if let Some(i) = idx {
            if let Some(s) = self.sections.iter().find(|s| s.index == i) {
                return Some(s);
            }
        }
        let inside = |s: &&Section| s.file.is_some() && s.addr <= addr && addr < s.addr + s.size;
        self.sections
            .iter()
            .filter(inside)
            .find(|s| s.exec)
            .or_else(|| self.sections.iter().find(inside))
    }

    /// Bytes from `addr` to the end of section `sec` (empty for unbacked sections).
    pub(crate) fn bytes_from(&self, sec: &Section, addr: u64) -> &'d [u8] {
        let Some((off, len)) = sec.file else {
            return &[];
        };
        let rel = addr.saturating_sub(sec.addr);
        if rel >= len {
            return &[];
        }
        let start = (off + rel) as usize;
        let end = (off + len) as usize;
        self.data
            .get(start..end.min(self.data.len()))
            .unwrap_or(&[])
    }

    /// Map a file offset (within the whole file) to (section, address).
    pub(crate) fn addr_of_offset(&self, file_off: u64) -> Option<(&Section, u64)> {
        let off = file_off.checked_sub(self.base_off)?;
        self.sections
            .iter()
            .filter(|s| s.exec)
            .chain(self.sections.iter().filter(|s| !s.exec))
            .find_map(|s| {
                let (o, l) = s.file?;
                (o <= off && off < o + l).then(|| (s, s.addr + (off - o)))
            })
    }

    /// File offset (within the whole file) of an address in a section.
    pub(crate) fn offset_of(&self, sec: &Section, addr: u64) -> Option<u64> {
        let (o, l) = sec.file?;
        let rel = addr.checked_sub(sec.addr)?;
        (rel < l).then_some(self.base_off + o + rel)
    }

    /// A symbol by raw or demangled name: exact first, then a unique substring match of a function.
    pub(crate) fn find_symbol(&self, name: &str) -> Result<&Symbol, FmtError> {
        let exact: Vec<&Symbol> = self
            .symbols
            .iter()
            .filter(|s| {
                s.name == name || s.demangled == name || s.name.strip_prefix('_') == Some(name)
            })
            .collect();
        if let Some(s) = exact
            .iter()
            .find(|s| s.kind == "function")
            .or(exact.first())
        {
            return Ok(s);
        }
        let partial: Vec<&Symbol> = self
            .symbols
            .iter()
            .filter(|s| s.kind == "function" && s.demangled.contains(name))
            .collect();
        match partial.len() {
            1 => Ok(partial[0]),
            0 => Err(FmtError::Args(format!(
                "no symbol named {name:?}; list them with query kind `functions`"
            ))),
            n => Err(FmtError::Args(format!(
                "{n} functions match {name:?}: {}{}",
                partial
                    .iter()
                    .take(8)
                    .map(|s| s.demangled.as_str())
                    .collect::<Vec<_>>()
                    .join(", "),
                if n > 8 { ", ..." } else { "" }
            ))),
        }
    }

    /// The symbol covering `addr` (and the offset into it), preferring functions; in relocatable files only
    /// symbols of section `sec` count.
    pub(crate) fn symbol_at(&self, addr: u64, sec: Option<usize>) -> Option<(&Symbol, u64)> {
        let idx = self.symbols.partition_point(|s| s.addr <= addr);
        self.symbols[..idx]
            .iter()
            .rev()
            .filter(|s| !self.relocatable || sec.is_none() || s.section == sec)
            .filter(|s| matches!(s.kind, "function" | "object" | "label"))
            .take(64)
            .find(|s| addr < s.addr + s.size.max(1))
            .map(|s| (s, addr - s.addr))
    }

    /// `name`, `name+0x10` or an import name for `addr`.
    pub(crate) fn name_for(&self, addr: u64, sec: Option<usize>) -> Option<String> {
        if let Some(n) = self.addr_names.get(&addr) {
            return Some(n.clone());
        }
        self.symbol_at(addr, sec).map(|(s, off)| {
            if off == 0 {
                s.demangled.clone()
            } else {
                format!("{}+{}", s.demangled, hex(off))
            }
        })
    }

    /// Function-like symbols in address order.
    pub(crate) fn functions(&self) -> Vec<&Symbol> {
        self.symbols
            .iter()
            .filter(|s| s.kind == "function")
            .collect()
    }

    /// ARM: is code at `addr` Thumb? Symbol flag first, then mapping symbols, then the ELF entry bit.
    pub(crate) fn is_thumb(&self, addr: u64) -> bool {
        if let Some((s, _)) = self.symbol_at(addr, None) {
            if s.kind == "function" {
                return s.thumb;
            }
        }
        if let Some((_, m)) = self.arm_map.range(..=addr).next_back() {
            return *m == 't';
        }
        self.entry.is_some_and(|e| e & 1 == 1)
    }
}
