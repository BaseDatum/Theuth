//! Windows shell links (`.lnk`, [MS-SHLLINK]): target path, arguments, working directory, icon, timestamps, volume,
//! network share, tracker machine id and extra data blocks. Nothing is resolved or launched.

use crate::util;
use serde_json::{Value, json};

pub const MAGIC: [u8; 20] = [
    0x4c, 0, 0, 0, 0x01, 0x14, 0x02, 0, 0, 0, 0, 0, 0xc0, 0, 0, 0, 0, 0, 0, 0x46,
];

struct R<'a> {
    b: &'a [u8],
    pos: usize,
}

impl<'a> R<'a> {
    fn u16(&mut self) -> Option<u16> {
        let s = self.b.get(self.pos..self.pos + 2)?;
        self.pos += 2;
        Some(u16::from_le_bytes([s[0], s[1]]))
    }
    fn u32(&mut self) -> Option<u32> {
        let s = self.b.get(self.pos..self.pos + 4)?;
        self.pos += 4;
        Some(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
    }
    fn u64(&mut self) -> Option<u64> {
        let lo = u64::from(self.u32()?);
        let hi = u64::from(self.u32()?);
        Some(hi << 32 | lo)
    }
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    let s = b.get(at..at + 4)?;
    Some(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

fn filetime(ft: u64) -> Value {
    if ft == 0 {
        return Value::Null;
    }
    util::rfc3339((ft / 10_000_000) as i64 - 11_644_473_600).into()
}

/// NUL-terminated ANSI (code page unknown: Latin-1 as the lossless fallback) at `at`.
fn cstr(b: &[u8], at: usize) -> Option<String> {
    let s = b.get(at..)?;
    let end = s.iter().position(|c| *c == 0).unwrap_or(s.len());
    Some(s[..end].iter().map(|&c| c as char).collect())
}

fn wstr(b: &[u8], at: usize) -> Option<String> {
    let s = b.get(at..)?;
    let units: Vec<u16> = s
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .take_while(|u| *u != 0)
        .collect();
    Some(String::from_utf16_lossy(&units))
}

const FLAGS: &[(u32, &str)] = &[
    (0x1, "HasLinkTargetIDList"),
    (0x2, "HasLinkInfo"),
    (0x4, "HasName"),
    (0x8, "HasRelativePath"),
    (0x10, "HasWorkingDir"),
    (0x20, "HasArguments"),
    (0x40, "HasIconLocation"),
    (0x80, "IsUnicode"),
    (0x100, "ForceNoLinkInfo"),
    (0x200, "HasExpString"),
    (0x400, "RunInSeparateProcess"),
    (0x2000, "RunAsUser"),
    (0x4000, "HasExpIcon"),
    (0x8000, "NoPidlAlias"),
];

fn drive_type(t: u32) -> &'static str {
    match t {
        1 => "no root dir",
        2 => "removable",
        3 => "fixed",
        4 => "network",
        5 => "cd-rom",
        6 => "ram disk",
        _ => "unknown",
    }
}

fn link_info(b: &[u8]) -> Value {
    let mut v = json!({});
    let (Some(hsize), Some(flags)) = (u32_at(b, 4), u32_at(b, 8)) else {
        return json!({"error": "truncated LinkInfo"});
    };
    let off = |i: usize| u32_at(b, i).map(|x| x as usize).unwrap_or(0);
    let unicode = hsize >= 0x24;
    if flags & 1 != 0 {
        let vol = off(12);
        if let Some(vb) = b.get(vol..) {
            let dt = u32_at(vb, 4).unwrap_or(0);
            let serial = u32_at(vb, 8).unwrap_or(0);
            let lo = u32_at(vb, 12).unwrap_or(0) as usize;
            let label = if lo == 0x14 {
                u32_at(vb, 16).and_then(|w| wstr(vb, w as usize))
            } else {
                cstr(vb, lo)
            };
            v["volume"] = json!({"drive_type": drive_type(dt), "serial": format!("{:04X}-{:04X}", serial >> 16, serial & 0xffff), "label": label});
        }
        let mut base = if unicode && off(0x1c) != 0 {
            wstr(b, off(0x1c))
        } else {
            cstr(b, off(16))
        };
        let suffix = if unicode && off(0x20) != 0 {
            wstr(b, off(0x20))
        } else {
            cstr(b, off(24))
        };
        if let (Some(bp), Some(sf)) = (&mut base, &suffix) {
            bp.push_str(sf);
        }
        v["local_base_path"] = base.into();
    }
    if flags & 2 != 0 {
        let nl = off(20);
        if let Some(nb) = b.get(nl..) {
            let name_off = u32_at(nb, 8).unwrap_or(0) as usize;
            let dev_off = u32_at(nb, 12).unwrap_or(0) as usize;
            let mut share = json!({"share": cstr(nb, name_off)});
            if dev_off != 0 {
                share["device"] = cstr(nb, dev_off).into();
            }
            v["network"] = share;
            if let Some(sf) = cstr(b, off(24)) {
                v["common_path_suffix"] = sf.into();
            }
        }
    }
    v
}

fn block_name(sig: u32) -> &'static str {
    match sig {
        0xA000_0001 => "EnvironmentVariableDataBlock",
        0xA000_0002 => "ConsoleDataBlock",
        0xA000_0003 => "TrackerDataBlock",
        0xA000_0004 => "ConsoleFEDataBlock",
        0xA000_0005 => "SpecialFolderDataBlock",
        0xA000_0006 => "DarwinDataBlock",
        0xA000_0007 => "IconEnvironmentDataBlock",
        0xA000_0008 => "ShimDataBlock",
        0xA000_0009 => "PropertyStoreDataBlock",
        0xA000_000B => "KnownFolderDataBlock",
        0xA000_000C => "VistaAndAboveIDListDataBlock",
        _ => "unknown",
    }
}

fn guid(b: &[u8]) -> String {
    if b.len() < 16 {
        return String::new();
    }
    format!(
        "{:08X}-{:04X}-{:04X}-{}-{}",
        u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
        u16::from_le_bytes([b[4], b[5]]),
        u16::from_le_bytes([b[6], b[7]]),
        hex::encode_upper(&b[8..10]),
        hex::encode_upper(&b[10..16])
    )
}

/// Describe a shell link.
pub fn describe(b: &[u8]) -> Result<Value, String> {
    if !b.starts_with(&MAGIC) || b.len() < 0x4c {
        return Err("not a shell link (bad header size or CLSID)".into());
    }
    let mut r = R { b, pos: 20 };
    let flags = r.u32().unwrap_or(0);
    let attrs = r.u32().unwrap_or(0);
    let (ct, at, wt) = (
        r.u64().unwrap_or(0),
        r.u64().unwrap_or(0),
        r.u64().unwrap_or(0),
    );
    let size = r.u32().unwrap_or(0);
    let icon_index = r.u32().unwrap_or(0) as i32;
    let show = r.u32().unwrap_or(0);
    let hotkey = r.u16().unwrap_or(0);
    let mut v = json!({
        "kind": "windows shortcut",
        "flags": FLAGS.iter().filter(|(f, _)| flags & f != 0).map(|(_, n)| *n).collect::<Vec<_>>(),
        "file_attributes": format!("0x{attrs:08X}"),
        "created": filetime(ct),
        "accessed": filetime(at),
        "modified": filetime(wt),
        "target_size": size,
        "icon_index": icon_index,
        "show_command": match show { 3 => "maximized", 7 => "minimized", _ => "normal" },
    });
    if hotkey != 0 {
        let key = (hotkey & 0xff) as u8;
        let mods = hotkey >> 8;
        let mut s = String::new();
        for (bit, n) in [(2, "Ctrl+"), (1, "Shift+"), (4, "Alt+")] {
            if mods & bit != 0 {
                s.push_str(n);
            }
        }
        s.push(if key.is_ascii_alphanumeric() {
            key as char
        } else {
            '?'
        });
        v["hotkey"] = s.into();
    }
    let mut pos = 0x4c;
    if flags & 0x1 != 0 {
        let n = b
            .get(pos..pos + 2)
            .map(|s| usize::from(u16::from_le_bytes([s[0], s[1]])))
            .ok_or("truncated IDList")?;
        let mut items = 0;
        let mut p = pos + 2;
        while p + 2 <= pos + 2 + n {
            let Some(s) = b.get(p..p + 2) else { break };
            let sz = usize::from(u16::from_le_bytes([s[0], s[1]]));
            if sz == 0 {
                break;
            }
            items += 1;
            p += sz;
        }
        v["id_list"] = json!({"bytes": n, "items": items});
        pos += 2 + n;
    }
    if flags & 0x2 != 0 && flags & 0x100 == 0 {
        let n = u32_at(b, pos).ok_or("truncated LinkInfo")? as usize;
        let li = b.get(pos..pos + n).ok_or("LinkInfo runs past the end")?;
        let info = link_info(li);
        if let Some(p) = info.get("local_base_path").and_then(Value::as_str) {
            v["target"] = p.into();
        } else if let Some(s) = info.pointer("/network/share").and_then(Value::as_str) {
            let suffix = info
                .get("common_path_suffix")
                .and_then(Value::as_str)
                .unwrap_or("");
            v["target"] = format!("{s}\\{suffix}").into();
        }
        v["link_info"] = info;
        pos += n;
    }
    let unicode = flags & 0x80 != 0;
    for (bit, key) in [
        (0x4, "name"),
        (0x8, "relative_path"),
        (0x10, "working_dir"),
        (0x20, "arguments"),
        (0x40, "icon_location"),
    ] {
        if flags & bit == 0 {
            continue;
        }
        let n = b
            .get(pos..pos + 2)
            .map(|s| usize::from(u16::from_le_bytes([s[0], s[1]])))
            .ok_or("truncated StringData")?;
        pos += 2;
        let bytes = if unicode { n * 2 } else { n };
        let s = b
            .get(pos..pos + bytes)
            .ok_or("StringData runs past the end")?;
        v[key] = if unicode {
            String::from_utf16_lossy(
                &s.as_chunks::<2>()
                    .0
                    .iter()
                    .map(|c| u16::from_le_bytes([c[0], c[1]]))
                    .collect::<Vec<_>>(),
            )
        } else {
            s.iter().map(|&c| c as char).collect()
        }
        .into();
        pos += bytes;
    }
    let mut blocks = Vec::new();
    while let Some(sz) = u32_at(b, pos) {
        let sz = sz as usize;
        if sz < 8 || blocks.len() >= 64 {
            break;
        }
        let Some(blk) = b.get(pos..pos + sz) else {
            break;
        };
        let sig = u32_at(blk, 4).unwrap_or(0);
        let mut e = json!({"block": block_name(sig), "bytes": sz});
        match sig {
            0xA000_0003 if sz >= 0x60 => {
                e["machine_id"] = cstr(&blk[16..32], 0).into();
                e["volume_droid"] = guid(&blk[32..48]).into();
                e["file_droid"] = guid(&blk[48..64]).into();
                v["machine_id"] = e["machine_id"].clone();
            }
            0xA000_0001 | 0xA000_0007 if sz >= 0x314 => {
                let w = wstr(&blk[268..788], 0).filter(|s| !s.is_empty());
                e["target"] = w.or_else(|| cstr(&blk[8..268], 0)).into();
                if sig == 0xA000_0001 {
                    v["environment_target"] = e["target"].clone();
                }
            }
            0xA000_000B if sz >= 0x1C => e["known_folder"] = guid(&blk[8..24]).into(),
            _ => {}
        }
        blocks.push(e);
        pos += sz;
    }
    v["extra_data"] = blocks.into();
    v["note"] = "Shortcut metadata only; the target is not resolved or opened.".into();
    Ok(v)
}
