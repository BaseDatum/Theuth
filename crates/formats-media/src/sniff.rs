//! Container detection by content: magic bytes first, the extension only breaks ties the registry scores.

/// A media container this crate reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Container {
    Aiff,
    Aifc,
    Caf,
    /// ISO base media (MP4, M4A, M4B, MOV, 3GP).
    Mp4,
    Ogg,
    Matroska,
    WebM,
    Avi,
    Wav,
    /// ASF (WMA, WMV).
    Asf,
    Flac,
    Mp3,
}

impl Container {
    /// Display name.
    pub fn name(self) -> &'static str {
        match self {
            Container::Aiff => "AIFF",
            Container::Aifc => "AIFF-C",
            Container::Caf => "Core Audio Format (CAF)",
            Container::Mp4 => "ISO base media (MP4/M4A/M4B/MOV)",
            Container::Ogg => "Ogg",
            Container::Matroska => "Matroska",
            Container::WebM => "WebM",
            Container::Avi => "AVI (RIFF)",
            Container::Wav => "WAV (RIFF)",
            Container::Asf => "ASF (Windows Media)",
            Container::Flac => "FLAC",
            Container::Mp3 => "MPEG audio (MP3)",
        }
    }
}

/// ASF Header Object GUID (75B22630-668E-11CF-A6D9-00AA0062CE6C) as stored on disk.
pub const ASF_HEADER: [u8; 16] = [
    0x30, 0x26, 0xB2, 0x75, 0x8E, 0x66, 0xCF, 0x11, 0xA6, 0xD9, 0x00, 0xAA, 0x00, 0x62, 0xCE, 0x6C,
];

/// ISO-BMFF brands that are audio/video (not HEIF/AVIF/JPEG 2000/CR3 stills, which share the `ftyp` box).
const AV_BRANDS: &[&[u8; 4]] = &[
    b"M4A ", b"M4B ", b"M4P ", b"M4V ", b"M4VH", b"M4VP", b"mp41", b"mp42", b"mp71", b"isom",
    b"iso2", b"iso3", b"iso4", b"iso5", b"iso6", b"avc1", b"qt  ", b"3gp4", b"3gp5", b"3gp6",
    b"3g2a", b"dash", b"f4v ", b"f4a ", b"f4b ", b"MSNV", b"NDAS", b"mmp4",
];
const STILL_BRANDS: &[&[u8; 4]] = &[
    b"heic", b"heix", b"hevc", b"heim", b"heis", b"mif1", b"msf1", b"avif", b"avis", b"jp2 ",
    b"jpx ", b"crx ",
];

/// The container of `head` (the first bytes of a file), if it is one this crate reads.
pub fn container(head: &[u8]) -> Option<Container> {
    let h = |a: usize, b: usize| head.get(a..b);
    if h(0, 4) == Some(b"FORM") {
        return match h(8, 12) {
            Some(b"AIFF") => Some(Container::Aiff),
            Some(b"AIFC") => Some(Container::Aifc),
            _ => None,
        };
    }
    if h(0, 4) == Some(b"caff") {
        return Some(Container::Caf);
    }
    if h(0, 4) == Some(b"RIFF") {
        return match h(8, 12) {
            Some(b"AVI ") | Some(b"AVIX") => Some(Container::Avi),
            Some(b"WAVE") => Some(Container::Wav),
            _ => None,
        };
    }
    if h(0, 16) == Some(&ASF_HEADER[..]) {
        return Some(Container::Asf);
    }
    if h(0, 4) == Some(b"OggS") {
        return Some(Container::Ogg);
    }
    if h(0, 4) == Some(b"fLaC") {
        return Some(Container::Flac);
    }
    if h(0, 4) == Some(&[0x1A, 0x45, 0xDF, 0xA3]) {
        let n = head.len().min(64);
        let webm = head[..n].windows(4).any(|w| w == b"webm");
        return Some(if webm {
            Container::WebM
        } else {
            Container::Matroska
        });
    }
    if h(4, 8) == Some(b"ftyp") {
        let size = head
            .get(0..4)
            .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize)
            .unwrap_or(0);
        let end = size.clamp(16, 256).min(head.len());
        let brands: Vec<&[u8]> = head
            .get(8..end)
            .map(|b| b.as_chunks::<4>().0.iter().map(|c| &c[..]).collect())
            .unwrap_or_default();
        if brands
            .first()
            .is_some_and(|m| STILL_BRANDS.iter().any(|s| &s[..] == *m))
        {
            return None;
        }
        if brands
            .iter()
            .any(|b| AV_BRANDS.iter().any(|a| &a[..] == *b))
        {
            return Some(Container::Mp4);
        }
        return None;
    }
    if h(4, 8) == Some(b"moov") || h(4, 8) == Some(b"mdat") || h(4, 8) == Some(b"wide") {
        return Some(Container::Mp4);
    }
    if h(0, 3) == Some(b"ID3") {
        return Some(Container::Mp3);
    }
    None
}

/// An MPEG audio frame sync at the start (used only together with an `.mp3` extension: the sync is too weak alone).
pub fn mpeg_sync(head: &[u8]) -> bool {
    head.len() >= 2 && head[0] == 0xFF && head[1] & 0xE0 == 0xE0 && head[1] & 0x06 != 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heif_is_not_media() {
        let mut h = vec![0, 0, 0, 24];
        h.extend_from_slice(b"ftypheic\0\0\0\0mif1heic");
        assert_eq!(container(&h), None);
        let mut m = vec![0, 0, 0, 24];
        m.extend_from_slice(b"ftypM4B \0\0\0\0M4B isom");
        assert_eq!(container(&m), Some(Container::Mp4));
    }

    #[test]
    fn riff_kinds() {
        assert_eq!(container(b"RIFF\0\0\0\0AVI LIST"), Some(Container::Avi));
        assert_eq!(container(b"RIFF\0\0\0\0WAVEfmt "), Some(Container::Wav));
        assert_eq!(container(b"RIFF\0\0\0\0RMIDdata"), None);
    }
}
