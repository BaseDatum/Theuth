//! `inspect`: a common summary from [`Program`] plus container depth (ELF dynamic/hardening, PE imports/exports/
//! resources/version/signature, Mach-O load commands/dylibs/code signature, fat slices, DOS headers).

use crate::container::Container;
use crate::disasm::{self, Syntax};
use crate::program::{fat_slices, Program};
use crate::{hex, human};
use formats::{Ctx, FmtError};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;

/// Shannon entropy in bits per byte.
pub(crate) fn entropy(b: &[u8]) -> f64 {
    if b.is_empty() {
        return 0.0;
    }
    let mut c = [0u64; 256];
    for &x in b {
        c[x as usize] += 1;
    }
    let n = b.len() as f64;
    c.iter()
        .filter(|&&k| k > 0)
        .map(|&k| {
            let p = k as f64 / n;
            -p * p.log2()
        })
        .sum()
}

fn round2(x: f64) -> f64 {
    (x * 100.0).round() / 100.0
}

/// The shared part: architecture, kind, entry, sections, symbol counts.
fn common(ctx: &Ctx, p: &Program<'_>) -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("arch".into(), json!(p.arch.name()));
    m.insert("bits".into(), json!(p.bits));
    m.insert(
        "endian".into(),
        json!(if p.little_endian { "little" } else { "big" }),
    );
    if let Some(e) = p.entry {
        m.insert("entry".into(), json!(hex(e)));
        if let Some(n) = p.name_for(e, None) {
            m.insert("entry_symbol".into(), json!(n));
        }
    }
    let cap = ctx.max_rows.min(96);
    let secs: Vec<Value> = p
        .sections
        .iter()
        .take(cap)
        .map(|s| {
            let mut v =
                json!({"name": s.name, "addr": hex(s.addr), "size": s.size, "kind": s.kind});
            if let Some((o, l)) = s.file {
                v["offset"] = json!(hex(p.base_off + o));
                if s.exec || l <= 64 << 20 {
                    let b = p.data.get(o as usize..(o + l) as usize).unwrap_or(&[]);
                    v["entropy"] = json!(round2(entropy(b)));
                }
            }
            v
        })
        .collect();
    m.insert("sections_total".into(), json!(p.sections.len()));
    m.insert("sections".into(), Value::Array(secs));
    let funcs = p.functions().len();
    m.insert(
        "symbols".into(),
        json!({"defined": p.symbols.len(), "functions": funcs}),
    );
    let packed: Vec<&str> = p
        .sections
        .iter()
        .filter(|s| {
            s.name.starts_with("UPX")
                || s.name == ".aspack"
                || s.name == ".themida"
                || s.name == ".vmp0"
        })
        .map(|s| s.name.as_str())
        .collect();
    let hot = p.sections.iter().any(|s| {
        s.exec
            && s.file.is_some_and(|(o, l)| {
                l > 4096 && entropy(p.data.get(o as usize..(o + l) as usize).unwrap_or(&[])) > 7.2
            })
    });
    if !packed.is_empty() || hot {
        m.insert(
            "packing_hint".into(),
            json!(format!(
                "{}{}disassembly of packed code shows the unpacker stub, not the program",
                if packed.is_empty() {
                    String::new()
                } else {
                    format!("packer sections {}; ", packed.join(", "))
                },
                if hot {
                    "high-entropy code section (compressed or encrypted); "
                } else {
                    ""
                }
            )),
        );
    }
    m
}

pub(crate) fn inspect(
    ctx: &Ctx,
    data: &[u8],
    c: Container,
    slice: Option<&str>,
) -> Result<Value, FmtError> {
    if c == Container::Wasm {
        return crate::wasm::inspect(ctx, data);
    }
    let p = Program::load(data, c, slice)?;
    let mut m = Map::new();
    m.insert("container".into(), json!(c.as_str()));
    m.insert("file_size".into(), json!(data.len()));
    m.insert("file_size_human".into(), json!(human(data.len() as u64)));
    let depth = match c {
        Container::Elf => elf(data),
        Container::Pe => pe(data),
        Container::MachO => macho(data, 0),
        Container::Fat => {
            let slices = fat_slices(data)?;
            m.insert(
                "slices".into(),
                Value::Array(
                    slices
                        .iter()
                        .map(|(n, o, s)| json!({"arch": n, "offset": hex(*o), "size": s}))
                        .collect(),
                ),
            );
            m.insert("slice".into(), json!(p.slice));
            macho(p.data, p.base_off)
        }
        Container::Mz => mz(data),
        Container::Com => com(ctx, &p),
        Container::Coff => Ok(json!({"kind": "object (COFF)"})),
        Container::Wasm => unreachable!(),
    }?;
    if let Value::Object(d) = depth {
        m.extend(d);
    }
    m.extend(common(ctx, &p));
    m.insert(
        "next".into(),
        json!("file_query kinds: functions, disasm {symbol|address|offset}, cfg, imports, exports, symbols, sections, strings, hexdump, resolve; file_render: CFG of a function. Firmware views (memory map, size by compile unit, addr2line, HEX export) are format `elf`."),
    );
    Ok(Value::Object(m))
}

// ---------- ELF ----------

fn elf(data: &[u8]) -> Result<Value, FmtError> {
    use goblin::elf::{dynamic, header, program_header, Elf};
    let e = Elf::parse(data).map_err(|e| FmtError::Parse(format!("elf: {e}")))?;
    let et = e.header.e_type;
    let kind = match et {
        header::ET_REL => "object (relocatable)",
        header::ET_EXEC => "executable",
        header::ET_DYN if e.interpreter.is_some() => "executable (PIE)",
        header::ET_DYN => "shared library",
        header::ET_CORE => "core dump",
        _ => "other",
    };
    let names = |syms: &goblin::elf::Symtab<'_>,
                 strtab: &goblin::strtab::Strtab<'_>,
                 undefined: bool|
     -> Vec<String> {
        syms.iter()
            .filter(|s| {
                (s.st_shndx == 0) == undefined
                    && s.st_name != 0
                    && (undefined || s.st_bind() != goblin::elf::sym::STB_LOCAL)
            })
            .filter_map(|s| strtab.get_at(s.st_name).map(str::to_string))
            .filter(|n| !n.is_empty())
            .collect()
    };
    let imports = names(&e.dynsyms, &e.dynstrtab, true);
    let exports = names(&e.dynsyms, &e.dynstrtab, false);
    let all: Vec<String> = imports
        .iter()
        .cloned()
        .chain(names(&e.syms, &e.strtab, true))
        .collect();
    let gnu_stack = e
        .program_headers
        .iter()
        .find(|ph| ph.p_type == program_header::PT_GNU_STACK);
    let relro = e
        .program_headers
        .iter()
        .any(|ph| ph.p_type == program_header::PT_GNU_RELRO);
    let now = e.dynamic.as_ref().is_some_and(|d| {
        d.info.flags & dynamic::DF_BIND_NOW != 0 || d.info.flags_1 & dynamic::DF_1_NOW != 0
    });
    let mut v = json!({
        "kind": kind,
        "machine": header::machine_to_str(e.header.e_machine),
        "interpreter": e.interpreter,
        "soname": e.soname,
        "needed": e.libraries,
        "rpath": e.rpaths,
        "runpath": e.runpaths,
        "stripped": e.syms.is_empty(),
        "dynamic_imports": {"count": imports.len(), "first": imports.iter().take(40).collect::<Vec<_>>()},
        "dynamic_exports": {"count": exports.len(), "first": exports.iter().take(40).collect::<Vec<_>>()},
        "hardening": {
            "pie": et == header::ET_DYN && e.interpreter.is_some(),
            "nx": gnu_stack.map(|ph| ph.p_flags & program_header::PF_X == 0),
            "relro": if relro { if now { "full" } else { "partial" } } else { "none" },
            "stack_canary": all.iter().any(|n| n == "__stack_chk_fail" || n == "__stack_chk_guard"),
            "fortify": all.iter().any(|n| n.starts_with("__") && n.ends_with("_chk") && n != "__stack_chk_fail"),
        },
    });
    if let Ok(o) = object::File::parse(data) {
        use object::Object;
        if let Ok(Some(id)) = o.build_id() {
            v["build_id"] = json!(id.iter().map(|b| format!("{b:02x}")).collect::<String>());
        }
    }
    if e.header.e_machine == header::EM_CUDA {
        let nv: Vec<String> = e
            .section_headers
            .iter()
            .filter_map(|s| e.shdr_strtab.get_at(s.sh_name))
            .filter(|n| n.starts_with(".nv"))
            .map(str::to_string)
            .collect();
        let ptx = nv.iter().any(|n| n.contains("ptx"));
        v["cuda"] = json!({
            "sm_arch": format!("sm_{}", e.header.e_flags & 0xff),
            "e_flags": hex(u64::from(e.header.e_flags)),
            "nv_sections": nv,
            "ptx_embedded": ptx,
            "note": "CUDA SASS is not disassembled (only NVIDIA's proprietary nvdisasm decodes it); read embedded PTX with query kind `strings` or `hexdump` on its section",
        });
    }
    Ok(v)
}

// ---------- PE ----------

fn pe_machine(m: u16) -> &'static str {
    match m {
        0x14c => "i386",
        0x8664 => "x86-64",
        0xaa64 => "arm64",
        0x1c0 | 0x1c4 => "arm",
        0xa641 => "arm64ec",
        0x200 => "ia64",
        0x5064 => "riscv64",
        0xebc => "efi byte code",
        _ => "other",
    }
}

fn subsystem(s: u16) -> &'static str {
    match s {
        1 => "native (driver)",
        2 => "windows gui",
        3 => "windows console",
        5 => "os/2 console",
        7 => "posix console",
        9 => "windows ce gui",
        10 => "efi application",
        11 => "efi boot service driver",
        12 => "efi runtime driver",
        13 => "efi rom",
        14 => "xbox",
        16 => "windows boot application",
        _ => "unknown",
    }
}

fn resource_type(id: u32) -> String {
    match id {
        1 => "cursor".into(),
        2 => "bitmap".into(),
        3 => "icon".into(),
        4 => "menu".into(),
        5 => "dialog".into(),
        6 => "string_table".into(),
        7 => "font_dir".into(),
        8 => "font".into(),
        9 => "accelerator".into(),
        10 => "rcdata".into(),
        11 => "message_table".into(),
        12 => "group_cursor".into(),
        14 => "group_icon".into(),
        16 => "version".into(),
        17 => "dlginclude".into(),
        19 => "plugplay".into(),
        20 => "vxd".into(),
        21 => "ani_cursor".into(),
        22 => "ani_icon".into(),
        23 => "html".into(),
        24 => "manifest".into(),
        n if n & 0x8000_0000 != 0 => "named".into(),
        n => format!("type {n}"),
    }
}

fn pe(data: &[u8]) -> Result<Value, FmtError> {
    use goblin::pe::PE;
    let p = PE::parse(data).map_err(|e| FmtError::Parse(format!("pe: {e}")))?;
    let coff = &p.header.coff_header;
    let mut v = json!({
        "kind": if p.is_lib { "dll" } else if coff.characteristics & 0x0002 != 0 { "executable" } else { "object" },
        "machine": pe_machine(coff.machine),
        "pe32_plus": p.is_64,
        "timestamp": coff.time_date_stamp,
        "image_base": hex(p.image_base),
        "entry_rva": hex(u64::from(p.entry)),
        "name": p.name,
    });
    if let Some(oh) = &p.header.optional_header {
        let w = &oh.windows_fields;
        let dc = w.dll_characteristics;
        let flags: Vec<&str> = [
            (0x0020, "high_entropy_va"),
            (0x0040, "aslr"),
            (0x0080, "force_integrity"),
            (0x0100, "nx"),
            (0x0200, "no_isolation"),
            (0x0400, "no_seh"),
            (0x1000, "appcontainer"),
            (0x2000, "wdm_driver"),
            (0x4000, "control_flow_guard"),
            (0x8000, "terminal_server_aware"),
        ]
        .iter()
        .filter(|(b, _)| dc & b != 0)
        .map(|(_, n)| *n)
        .collect();
        v["subsystem"] = json!(subsystem(w.subsystem));
        v["dll_characteristics"] = json!(flags);
        v["linker_version"] = json!(format!(
            "{}.{}",
            oh.standard_fields.major_linker_version, oh.standard_fields.minor_linker_version
        ));
        v["os_version"] = json!(format!(
            "{}.{}",
            w.major_operating_system_version, w.minor_operating_system_version
        ));
        v["size_of_image"] = json!(w.size_of_image);
        let dd = &oh.data_directories;
        v["relocations"] = json!(dd.get_base_relocation_table().is_some_and(|d| d.size > 0));
        v["dotnet"] = json!(dd.get_clr_runtime_header().is_some_and(|d| d.size > 0));
        if v["dotnet"] == true {
            v["dotnet_note"] = json!("managed (.NET) assembly: methods are CIL, not machine code; only native stubs disassemble");
        }
    }
    let mut by_dll: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for i in &p.imports {
        let n = if i.name.is_empty() || i.name.starts_with("ORDINAL") {
            format!("#{}", i.ordinal)
        } else {
            i.name.to_string()
        };
        by_dll.entry(i.dll.to_string()).or_default().push(n);
    }
    v["imports"] = Value::Array(
        by_dll
            .iter()
            .map(|(d, ns)| json!({"dll": d, "count": ns.len(), "names": ns.iter().take(30).collect::<Vec<_>>()}))
            .collect(),
    );
    v["imports_total"] = json!(p.imports.len());
    v["exports"] = Value::Array(
        p.exports
            .iter()
            .take(60)
            .map(|e| {
                let mut x = json!({"name": e.name, "rva": hex(e.rva as u64)});
                if let Some(r) = &e.reexport {
                    x["forwarded"] = json!(format!("{r:?}"));
                }
                x
            })
            .collect(),
    );
    v["exports_total"] = json!(p.exports.len());
    if let Some(rd) = &p.resource_data {
        let types: Vec<String> = rd
            .entries()
            .flatten()
            .map(|e| resource_type(e.name_or_id))
            .collect();
        v["resources"] = json!(types);
        if let Some(vi) = &rd.version_info {
            let s = &vi.string_info;
            let mut info = json!({
                "company_name": s.company_name(),
                "file_description": s.file_description(),
                "file_version": s.file_version(),
                "product_name": s.product_name(),
                "product_version": s.product_version(),
                "original_filename": s.original_filename(),
                "internal_name": s.internal_name(),
                "legal_copyright": s.legal_copyright(),
            });
            if let Some(f) = &vi.fixed_info {
                info["fixed_file_version"] = json!(format!(
                    "{}.{}.{}.{}",
                    f.file_version_ms >> 16,
                    f.file_version_ms & 0xffff,
                    f.file_version_ls >> 16,
                    f.file_version_ls & 0xffff
                ));
            }
            v["version_info"] = info;
        }
        if let Some(man) = &rd.manifest_data {
            let text = String::from_utf8_lossy(man.data);
            let level = text
                .split("level=\"")
                .nth(1)
                .and_then(|r| r.split('"').next())
                .map(str::to_string);
            v["manifest"] = json!({"size": man.data.len(), "requested_execution_level": level});
        }
    }
    v["signature"] = json!({
        "present": !p.certificates.is_empty(),
        "certificates": p.certificates.iter().map(|c| json!({"type": format!("{:?}", c.certificate_type), "length": c.length})).collect::<Vec<_>>(),
        "note": "Authenticode presence only; the signature is not verified",
    });
    if let Some(dbg) = &p.debug_data {
        if let Some(cv) = &dbg.codeview_pdb70_debug_info {
            let g = cv.signature;
            let guid = format!(
                "{:08X}-{:04X}-{:04X}-{}",
                u32::from_le_bytes([g[0], g[1], g[2], g[3]]),
                u16::from_le_bytes([g[4], g[5]]),
                u16::from_le_bytes([g[6], g[7]]),
                g[8..]
                    .iter()
                    .map(|b| format!("{b:02X}"))
                    .collect::<String>()
            );
            let path = String::from_utf8_lossy(cv.filename)
                .trim_end_matches('\0')
                .to_string();
            v["pdb"] = json!({"path": path, "guid": guid, "age": cv.age});
        }
    }
    if let Some(tls) = &p.tls_data {
        v["tls_callbacks"] = json!(tls.callbacks.iter().map(|c| hex(*c)).collect::<Vec<_>>());
    }
    v["rich_header"] = json!(p.header.rich_header.is_some());
    Ok(v)
}

// ---------- Mach-O ----------

fn version(v: u32) -> String {
    format!("{}.{}.{}", v >> 16, (v >> 8) & 0xff, v & 0xff)
}

fn platform(p: u32) -> &'static str {
    match p {
        1 => "macos",
        2 => "ios",
        3 => "tvos",
        4 => "watchos",
        5 => "bridgeos",
        6 => "maccatalyst",
        7 => "ios-simulator",
        8 => "tvos-simulator",
        9 => "watchos-simulator",
        10 => "driverkit",
        11 => "visionos",
        12 => "visionos-simulator",
        _ => "unknown",
    }
}

fn macho(data: &[u8], base: u64) -> Result<Value, FmtError> {
    use goblin::mach::header::{filetype_to_str, MH_PIE};
    use goblin::mach::load_command::{cmd_to_str, CommandVariant as C};
    let m =
        goblin::mach::MachO::parse(data, 0).map_err(|e| FmtError::Parse(format!("mach-o: {e}")))?;
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    let mut dylibs = Vec::new();
    let mut v = json!({
        "kind": filetype_to_str(m.header.filetype),
        "flags": hex(u64::from(m.header.flags)),
        "pie": m.header.flags & MH_PIE != 0,
        "rpaths": m.rpaths,
        "install_name": m.name,
    });
    let mut lib_iter = m.libs.iter().filter(|l| **l != "self");
    for lc in &m.load_commands {
        *counts.entry(cmd_to_str(lc.command.cmd())).or_default() += 1;
        match &lc.command {
            C::LoadDylib(_)
            | C::LoadWeakDylib(_)
            | C::ReexportDylib(_)
            | C::LazyLoadDylib(_)
            | C::LoadUpwardDylib(_) => {
                let kind = match &lc.command {
                    C::LoadWeakDylib(_) => "weak",
                    C::ReexportDylib(_) => "reexport",
                    C::LazyLoadDylib(_) => "lazy",
                    C::LoadUpwardDylib(_) => "upward",
                    _ => "load",
                };
                if let Some(n) = lib_iter.next() {
                    dylibs.push(json!({"name": n, "kind": kind}));
                }
            }
            C::Uuid(u) => {
                let s: String = u.uuid.iter().map(|b| format!("{b:02X}")).collect();
                v["uuid"] = json!(format!(
                    "{}-{}-{}-{}-{}",
                    &s[0..8],
                    &s[8..12],
                    &s[12..16],
                    &s[16..20],
                    &s[20..]
                ));
            }
            C::BuildVersion(b) => {
                v["build_version"] = json!({"platform": platform(b.platform), "minos": version(b.minos), "sdk": version(b.sdk)});
            }
            C::VersionMinMacosx(b)
            | C::VersionMinIphoneos(b)
            | C::VersionMinTvos(b)
            | C::VersionMinWatchos(b) => {
                v["version_min"] = json!({"version": version(b.version), "sdk": version(b.sdk)});
            }
            C::Main(e) => v["entry_offset"] = json!(hex(e.entryoff)),
            C::EncryptionInfo32(e) => v["encrypted"] = json!(e.cryptid != 0),
            C::EncryptionInfo64(e) => v["encrypted"] = json!(e.cryptid != 0),
            C::CodeSignature(cs) => {
                let start = cs.dataoff as usize;
                let blob = data
                    .get(start..start.saturating_add(cs.datasize as usize))
                    .unwrap_or(&[]);
                v["code_signature"] = code_signature(blob, base + start as u64);
            }
            _ => {}
        }
    }
    v["dylibs"] = Value::Array(dylibs);
    v["load_commands"] = json!(counts);
    if v.get("code_signature").is_none() {
        v["code_signature"] = json!({"present": false});
    }
    Ok(v)
}

fn be32(b: &[u8], at: usize) -> Option<u32> {
    b.get(at..at + 4)
        .map(|s| u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
}

fn cstr(b: &[u8], at: usize) -> Option<String> {
    let rest = b.get(at..)?;
    let end = rest.iter().position(|&c| c == 0)?;
    Some(String::from_utf8_lossy(&rest[..end]).into_owned())
}

/// Parse an embedded-signature SuperBlob: CodeDirectory identity, flags, CMS presence, entitlements.
fn code_signature(blob: &[u8], file_off: u64) -> Value {
    let mut v = json!({"present": true, "offset": hex(file_off), "size": blob.len()});
    if be32(blob, 0) != Some(0xfade_0cc0) {
        v["note"] = json!("not an embedded-signature SuperBlob");
        return v;
    }
    let count = be32(blob, 8).unwrap_or(0).min(64) as usize;
    let mut cms = false;
    for k in 0..count {
        let (Some(ty), Some(off)) = (be32(blob, 12 + 8 * k), be32(blob, 16 + 8 * k)) else {
            break;
        };
        let off = off as usize;
        let (Some(magic), Some(len)) = (be32(blob, off), be32(blob, off + 4)) else {
            continue;
        };
        let sub = blob
            .get(off..off.saturating_add(len as usize))
            .unwrap_or(&[]);
        match magic {
            0xfade_0c02 => {
                let flags = be32(sub, 12).unwrap_or(0);
                let ver = be32(sub, 8).unwrap_or(0);
                if let Some(id) = be32(sub, 20).and_then(|o| cstr(sub, o as usize)) {
                    v["identifier"] = json!(id);
                }
                if ver >= 0x20200 {
                    if let Some(t) = be32(sub, 48)
                        .filter(|&o| o != 0)
                        .and_then(|o| cstr(sub, o as usize))
                    {
                        v["team_id"] = json!(t);
                    }
                }
                let names: Vec<&str> = [
                    (0x1, "host"),
                    (0x2, "adhoc"),
                    (0x100, "hard"),
                    (0x200, "kill"),
                    (0x800, "restrict"),
                    (0x1000, "enforcement"),
                    (0x2000, "library_validation"),
                    (0x10000, "runtime"),
                    (0x20000, "linker_signed"),
                ]
                .iter()
                .filter(|(b, _)| flags & b != 0)
                .map(|(_, n)| *n)
                .collect();
                if ty == 0 {
                    v["flags"] = json!(names);
                    v["hash"] = json!(match sub.get(37) {
                        Some(1) => "sha1",
                        Some(2) => "sha256",
                        Some(3) => "sha256-truncated",
                        Some(4) => "sha384",
                        _ => "other",
                    });
                    v["code_slots"] = json!(be32(sub, 28));
                }
            }
            0xfade_7171 => {
                let xml = sub.get(8..).unwrap_or(&[]);
                v["entitlements"] = match plist::Value::from_reader_xml(xml) {
                    Ok(plist::Value::Dictionary(d)) => {
                        let mut o = Map::new();
                        for (k, val) in d.iter().take(100) {
                            let jv = match val {
                                plist::Value::Boolean(b) => json!(b),
                                plist::Value::String(s) => json!(s),
                                plist::Value::Integer(i) => json!(i.as_signed()),
                                plist::Value::Array(a) => json!(a
                                    .iter()
                                    .filter_map(|x| x.as_string())
                                    .collect::<Vec<_>>()),
                                _ => json!("(complex)"),
                            };
                            o.insert(k.clone(), jv);
                        }
                        Value::Object(o)
                    }
                    _ => json!({"raw_size": xml.len()}),
                };
            }
            0xfade_0b01 => cms = sub.len() > 8,
            _ => {}
        }
    }
    v["cms_signature"] = json!(cms);
    v["note"] = json!(if cms {
        "signed with a certificate (CMS present); not verified"
    } else {
        "ad-hoc / linker signature (no certificate)"
    });
    v
}

// ---------- DOS ----------

fn mz(data: &[u8]) -> Result<Value, FmtError> {
    let w = |at: usize| {
        data.get(at..at + 2)
            .map(|b| u16::from_le_bytes([b[0], b[1]]))
            .unwrap_or(0)
    };
    let (cblp, cp) = (u64::from(w(2)), u64::from(w(4)));
    let image = if cp == 0 {
        0
    } else {
        cp * 512 - if cblp == 0 { 0 } else { 512 - cblp }
    };
    Ok(json!({
        "kind": "DOS MZ executable (16-bit real mode)",
        "pages": cp,
        "relocations": w(6),
        "header_paragraphs": w(8),
        "initial_cs_ip": format!("{:04x}:{:04x}", w(0x16), w(0x14)),
        "initial_ss_sp": format!("{:04x}:{:04x}", w(0x0e), w(0x10)),
        "overlay_bytes": (data.len() as u64).saturating_sub(image),
        "note": "addresses are offsets into the load module (after the header); segment fixups are not applied",
    }))
}

fn com(ctx: &Ctx, p: &Program<'_>) -> Result<Value, FmtError> {
    let sec = &p.sections[0];
    let insns = disasm::decode(
        ctx,
        p,
        sec,
        0x100,
        u64::MAX,
        16,
        disasm::Mode::X86(16),
        Syntax::Intel,
    )?;
    Ok(json!({
        "kind": "DOS .COM program (flat 16-bit real mode, no header)",
        "load_address": "0x100",
        "note": "no header: the content is a guess from the extension and non-text bytes; data after the code decodes as junk instructions",
        "first_instructions": disasm::listing(&insns, true),
    }))
}
