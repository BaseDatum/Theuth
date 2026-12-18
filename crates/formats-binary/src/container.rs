//! Which container a byte string is, by magic (the extension only matters for headerless DOS `.COM`).

/// A recognised container.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Container {
    Elf,
    /// PE/COFF image (MZ stub + `PE\0\0`).
    Pe,
    /// DOS MZ executable without a PE header.
    Mz,
    MachO,
    /// Universal (fat) Mach-O.
    Fat,
    Wasm,
    /// Headerless 16-bit DOS program loaded at 0x100.
    Com,
    /// COFF relocatable object (MSVC `.obj`).
    Coff,
}

impl Container {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Container::Elf => "elf",
            Container::Pe => "pe",
            Container::Mz => "dos-mz",
            Container::MachO => "macho",
            Container::Fat => "macho-fat",
            Container::Wasm => "wasm",
            Container::Com => "dos-com",
            Container::Coff => "coff",
        }
    }
}

fn u32_le(b: &[u8], at: usize) -> Option<u32> {
    b.get(at..at + 4)
        .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

fn u32_be(b: &[u8], at: usize) -> Option<u32> {
    b.get(at..at + 4)
        .map(|s| u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
}

/// The largest DOS `.COM` image (64 KiB segment minus the PSP).
pub(crate) const MAX_COM: usize = 0xFF00;

/// Detect the container from the file head; `ext` is the lowercase extension (only `.com` uses it).
pub(crate) fn detect(head: &[u8], ext: &str, file_len: u64) -> Option<Container> {
    if head.starts_with(b"\x7fELF") {
        return Some(Container::Elf);
    }
    if head.starts_with(b"\0asm") && head.len() >= 8 {
        return Some(Container::Wasm);
    }
    if let Some(m) = u32_le(head, 0) {
        if matches!(m, 0xfeed_face | 0xfeed_facf | 0xcefa_edfe | 0xcffa_edfe) {
            return Some(Container::MachO);
        }
    }
    // 0xcafebabe is shared with Java class files: a fat header has a small arch count, a class file has its
    // minor/major version (major >= 45) in the same word.
    if matches!(u32_be(head, 0), Some(0xcafe_babe) | Some(0xcafe_babf))
        && u32_be(head, 4).is_some_and(|n| (1..=30).contains(&n))
    {
        return Some(Container::Fat);
    }
    if head.starts_with(b"MZ") && head.len() >= 0x40 {
        let pe = u32_le(head, 0x3c).unwrap_or(0) as usize;
        if pe >= 0x40 && head.get(pe..pe + 4) == Some(b"PE\0\0") {
            return Some(Container::Pe);
        }
        if pe >= 0x40 && pe as u64 + 4 <= file_len && pe + 4 > head.len() {
            // PE header beyond the sniffed head: let the parser decide.
            return Some(Container::Pe);
        }
        return Some(Container::Mz);
    }
    if is_coff_object(head) {
        return Some(Container::Coff);
    }
    if ext == "com" && file_len > 0 && file_len <= MAX_COM as u64 && !looks_like_text(head) {
        return Some(Container::Com);
    }
    None
}

/// An MSVC COFF object: a known machine, a plausible section count and no optional header.
fn is_coff_object(head: &[u8]) -> bool {
    let Some(b) = head.get(..20) else {
        return false;
    };
    let machine = u16::from_le_bytes([b[0], b[1]]);
    let nsec = u16::from_le_bytes([b[2], b[3]]);
    let opt = u16::from_le_bytes([b[16], b[17]]);
    matches!(machine, 0x14c | 0x8664 | 0xaa64 | 0x1c0 | 0x1c4)
        && (1..=4096).contains(&nsec)
        && opt == 0
}

/// Text heuristic for `.com` files that are really web pages or notes: valid UTF-8 with no control bytes besides
/// whitespace.
pub(crate) fn looks_like_text(head: &[u8]) -> bool {
    let s = match std::str::from_utf8(head) {
        Ok(s) => s,
        Err(e) if e.valid_up_to() + 4 > head.len() => {
            std::str::from_utf8(&head[..e.valid_up_to()]).unwrap_or("")
        }
        Err(_) => return false,
    };
    !s.is_empty()
        && s.chars()
            .all(|c| !c.is_control() || matches!(c, '\n' | '\r' | '\t' | '\x0c'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn java_class_is_not_fat_macho() {
        let class = [0xca, 0xfe, 0xba, 0xbe, 0, 0, 0, 52];
        assert_eq!(detect(&class, "class", 8), None);
        let fat = [0xca, 0xfe, 0xba, 0xbe, 0, 0, 0, 2];
        assert_eq!(detect(&fat, "", 8), Some(Container::Fat));
    }

    #[test]
    fn com_needs_extension_and_binary_content() {
        assert_eq!(
            detect(b"\xb4\x09\xba\x0d\x01\xcd\x21", "com", 7),
            Some(Container::Com)
        );
        assert_eq!(detect(b"<html>hello</html>\n", "com", 19), None);
        assert_eq!(detect(b"\xb4\x09\xba\x0d\x01\xcd\x21", "bin", 7), None);
    }
}
