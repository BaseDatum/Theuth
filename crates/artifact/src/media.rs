//! Media probing, waveform peak generation, and sibling caption/poster discovery
//! for video, audio, and image artifacts (media-kit contract §1).
//!
//! Pure Rust, single-binary: uses `symphonia` (workspace dependency) for audio
//! probing/decoding and minimal container header parsers for MP4/MOV/M4V, WebM,
//! FLAC, and raster image dimensions. No FFmpeg/ffprobe at runtime.

use std::io::{Cursor, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use symphonia::core::codecs::audio::{AudioDecoderOptions, CODEC_ID_NULL_AUDIO};
use symphonia::core::formats::FormatOptions;
use symphonia::core::formats::probe::Hint;
use symphonia::core::io::{MediaSource, MediaSourceStream};
use symphonia::core::meta::MetadataOptions;

/// Default target waveform peak buckets per second.
pub const DEFAULT_PEAKS_PER_SECOND: u32 = 50;
/// Maximum number of waveform peak buckets kept in a `.peaks.json` sidecar.
const MAX_PEAK_BUCKETS: usize = 4_000;
/// Maximum caption file size copied into the artifact store (4 MiB).
pub const MAX_CAPTION_BYTES: u64 = 4 * 1024 * 1024;
/// Maximum poster image size copied into the artifact store (8 MiB).
pub const MAX_POSTER_BYTES: u64 = 8 * 1024 * 1024;
/// Maximum MP4 `moov` atom size read into memory while seeking past `mdat` (32 MiB).
const MAX_MOOV_BYTES: u64 = 32 * 1024 * 1024;
/// Maximum WebM `Info` / `Tracks` header element size read into memory (8 MiB).
const MAX_EBML_HEADER_ELEM_BYTES: u64 = 8 * 1024 * 1024;

/// A sibling `.vtt` / `.srt` caption track discovered alongside a video or audio file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct MediaCaption {
    /// BCP-47 language code (e.g. `"en"`, `"es"`, or `"und"` when unspecified).
    pub lang: String,
    /// Human-readable label for the caption track selector.
    pub label: String,
    /// Stored artifact-sidecar path to the caption file.
    pub path: PathBuf,
}

/// One image item inside a multi-image gallery card (`show{paths: [...]}`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct MediaGalleryItem {
    /// Stored blob path inside the artifact store.
    pub path: PathBuf,
    /// Display filename.
    pub name: String,
    /// MIME type.
    pub mime: String,
    /// File size in bytes.
    pub bytes: u64,
    /// Image width in pixels, when probed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    /// Image height in pixels, when probed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
}

/// Card metadata for `video`, `audio`, and `image` artifacts (media-kit contract §1).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct MediaMeta {
    /// `"video"`, `"audio"`, or `"image"`.
    pub kind: String,
    /// Stored artifact blob path (mirrors `Artifact::path`).
    pub path: PathBuf,
    /// MIME type (e.g. `"video/mp4"`, `"audio/wav"`, `"image/png"`).
    pub mime: String,
    /// Blob size in bytes.
    pub bytes: u64,
    /// Duration in milliseconds (audio/video).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    /// Visual width in pixels (video/image).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    /// Visual height in pixels (video/image).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    /// Frame rate in frames per second (video).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fps: Option<f64>,
    /// Audio sample rate in Hz (audio/video).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample_rate: Option<u32>,
    /// Audio channel count (audio/video).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channels: Option<u16>,
    /// Path to pre-computed waveform peaks JSON sidecar (`{"peaks":[[min,max],...],"per_second":N}`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peaks_url: Option<String>,
    /// Sibling `.vtt`/`.srt` caption files with the same stem.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub captions: Option<Vec<MediaCaption>>,
    /// Sibling poster image path (for video).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub poster: Option<PathBuf>,
    /// Gallery group id: images sharing a group render as one gallery card.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// Companion image path for before/after compare slider (`show{path, compare_to}`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compare_to: Option<PathBuf>,
    /// Gallery items when `show{paths: [...]}` creates a single multi-image gallery card.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub items: Option<Vec<MediaGalleryItem>>,
    /// `false` when the web view cannot play this container (MKV, AVI, ASF/WMV/WMA, Ogg/Opus): the card shows the probed
    /// metadata instead of a player. Absent means playable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inline_playback: Option<bool>,
    /// Why there is no inline playback (shown on the card).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub playback_note: Option<String>,
}

/// Why the card cannot play a file with lowercase extension `ext` inline, or `None` when it can.
pub fn no_inline_playback(ext: &str) -> Option<&'static str> {
    match ext {
        "mkv" => Some("Matroska is not played inline by the app's web view; metadata only."),
        "avi" => {
            Some("AVI is not played inline by the app's web view; metadata only, no poster frame.")
        }
        "wmv" | "asf" | "wma" => {
            Some("Windows Media (ASF) is not played inline by the app's web view; metadata only.")
        }
        // Same verdict as file_inspect's `inline_playback` for the Ogg container (formats-media).
        "ogg" | "oga" | "opus" => Some(
            "Ogg (Opus/Vorbis) is not reliably played inline by the app's web view; metadata only.",
        ),
        _ => None,
    }
}

/// Pre-computed waveform peaks sidecar JSON format (media-kit contract §1).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct WaveformPeaks {
    /// `[min, max]` sample amplitude pairs in `-1.0..=1.0`, one entry per bucket.
    pub peaks: Vec<[f32; 2]>,
    /// Number of buckets per second of audio.
    pub per_second: u32,
}

/// Raw probe output before sidecars are written to the artifact store.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProbeResult {
    /// Duration in milliseconds.
    pub duration_ms: Option<u64>,
    /// Width in pixels.
    pub width: Option<u32>,
    /// Height in pixels.
    pub height: Option<u32>,
    /// Frame rate in frames per second.
    pub fps: Option<f64>,
    /// Audio sample rate in Hz.
    pub sample_rate: Option<u32>,
    /// Audio channel count.
    pub channels: Option<u16>,
    /// Computed waveform peaks, when audio was decoded.
    pub peaks: Option<WaveformPeaks>,
}

/// Discovered sibling caption file on disk before copying into the artifact store.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiscoveredCaption {
    /// BCP-47 language code (or `"und"`).
    pub lang: String,
    /// Human-readable label.
    pub label: String,
    /// Source path on disk.
    pub source_path: PathBuf,
    /// Lowercase extension (`"vtt"` or `"srt"`).
    pub ext: String,
}

/// Probe a media file in memory according to its kind and lowercase file extension.
pub fn probe_media(kind: crate::Kind, bytes: &[u8], ext: &str) -> ProbeResult {
    match kind {
        crate::Kind::Image => {
            let mut out = ProbeResult::default();
            if let Some((w, h)) = probe_image_dims(bytes) {
                out.width = Some(w);
                out.height = Some(h);
            }
            out
        }
        crate::Kind::Audio | crate::Kind::Video if matches!(ext, "avi" | "wmv" | "asf" | "wma") => {
            probe_avi_asf(bytes)
        }
        crate::Kind::Audio => probe_audio(bytes, ext, true),
        crate::Kind::Video => probe_video(bytes, ext),
        _ => ProbeResult::default(),
    }
}

/// Probe a media file directly from disk without reading the whole file into memory.
///
/// Streams audio through `symphonia` over `std::fs::File`, seeks past MP4 `mdat` boxes
/// to read only `moov`, stops WebM/EBML scanning at the first `Cluster`, and reads only
/// image header bytes.
pub fn probe_media_file(kind: crate::Kind, path: &Path, ext: &str) -> ProbeResult {
    match kind {
        crate::Kind::Image => {
            let mut out = ProbeResult::default();
            if let Some((w, h)) = probe_image_dims_file(path) {
                out.width = Some(w);
                out.height = Some(h);
            }
            out
        }
        crate::Kind::Audio | crate::Kind::Video if matches!(ext, "avi" | "wmv" | "asf" | "wma") => {
            probe_avi_asf_file(path)
        }
        crate::Kind::Audio => probe_audio_file(path, ext, true),
        crate::Kind::Video => probe_video_file(path, ext),
        _ => ProbeResult::default(),
    }
}

/// AVI (`avih` + first audio `strf`) and ASF (File/Stream Properties) header probe from the first 256 KiB:
/// duration, frame size, fps, sample rate and channels without a demuxer.
pub fn probe_avi_asf_file(path: &Path) -> ProbeResult {
    let Ok(file) = std::fs::File::open(path) else {
        return ProbeResult::default();
    };
    let mut head = Vec::with_capacity(256 * 1024);
    if file.take(256 * 1024).read_to_end(&mut head).is_err() {
        return ProbeResult::default();
    }
    probe_avi_asf(&head)
}

/// [`probe_avi_asf_file`] over bytes already read.
pub fn probe_avi_asf(head: &[u8]) -> ProbeResult {
    let u16le = |o: usize| head.get(o..o + 2).map(|b| u16::from_le_bytes([b[0], b[1]]));
    let u32le = |o: usize| {
        head.get(o..o + 4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    };
    let u64le = |o: usize| {
        head.get(o..o + 8)
            .map(|b| u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]))
    };
    let find = |pat: &[u8], from: usize| {
        head.get(from..)
            .and_then(|h| h.windows(pat.len()).position(|w| w == pat))
            .map(|p| p + from)
    };
    let mut out = ProbeResult::default();
    if head.len() >= 12 && &head[0..4] == b"RIFF" && &head[8..12] == b"AVI " {
        if let Some(p) = find(b"avih", 12) {
            let o = p + 8;
            let usec = u32le(o).unwrap_or(0);
            let frames = u32le(o + 16).unwrap_or(0);
            if usec > 0 {
                out.fps = Some(round_fps(1e6 / f64::from(usec)));
                out.duration_ms = Some(u64::from(frames) * u64::from(usec) / 1_000);
            }
            out.width = u32le(o + 32).filter(|&w| w > 0);
            out.height = u32le(o + 36).filter(|&h| h > 0);
        }
        if let Some(p) = find(b"auds", 12)
            && let Some(f) = find(b"strf", p)
        {
            out.channels = u16le(f + 10).filter(|&c| c > 0);
            out.sample_rate = u32le(f + 12).filter(|&r| r > 0);
        }
        return out;
    }
    const ASF_HEADER: [u8; 16] = [
        0x30, 0x26, 0xB2, 0x75, 0x8E, 0x66, 0xCF, 0x11, 0xA6, 0xD9, 0x00, 0xAA, 0x00, 0x62, 0xCE,
        0x6C,
    ];
    const FILE_PROPS: [u8; 16] = [
        0xA1, 0xDC, 0xAB, 0x8C, 0x47, 0xA9, 0xCF, 0x11, 0x8E, 0xE4, 0x00, 0xC0, 0x0C, 0x20, 0x53,
        0x65,
    ];
    const STREAM_PROPS: [u8; 16] = [
        0x91, 0x07, 0xDC, 0xB7, 0xB7, 0xA9, 0xCF, 0x11, 0x8E, 0xE6, 0x00, 0xC0, 0x0C, 0x20, 0x53,
        0x65,
    ];
    const AUDIO: [u8; 16] = [
        0x40, 0x9E, 0x69, 0xF8, 0x4D, 0x5B, 0xCF, 0x11, 0xA8, 0xFD, 0x00, 0x80, 0x5F, 0x5C, 0x44,
        0x2B,
    ];
    const VIDEO: [u8; 16] = [
        0xC0, 0xEF, 0x19, 0xBC, 0x4D, 0x5B, 0xCF, 0x11, 0xA8, 0xFD, 0x00, 0x80, 0x5F, 0x5C, 0x44,
        0x2B,
    ];
    if head.len() < 30 || head[0..16] != ASF_HEADER {
        return out;
    }
    if let Some(p) = find(&FILE_PROPS, 30) {
        let d = p + 24;
        let play = u64le(d + 40).unwrap_or(0);
        let preroll = u64le(d + 56).unwrap_or(0);
        if play > 0 {
            out.duration_ms = Some((play / 10_000).saturating_sub(preroll));
        }
    }
    let mut from = 30;
    while let Some(p) = find(&STREAM_PROPS, from) {
        from = p + 16;
        let d = p + 24;
        let ts = d + 54;
        match head.get(d..d + 16) {
            Some(t) if t == AUDIO && out.sample_rate.is_none() => {
                out.channels = u16le(ts + 2).filter(|&c| c > 0);
                out.sample_rate = u32le(ts + 4).filter(|&r| r > 0);
            }
            Some(t) if t == VIDEO && out.width.is_none() => {
                out.width = u32le(ts).filter(|&w| w > 0);
                out.height = u32le(ts + 4).filter(|&h| h > 0);
            }
            _ => {}
        }
    }
    out
}

/// Probe raster image pixel dimensions from disk by reading only header bytes (and seeking
/// past oversized JPEG APP/EXIF segments when needed).
pub fn probe_image_dims_file(path: &Path) -> Option<(u32, u32)> {
    let mut file = std::fs::File::open(path).ok()?;
    let mut head = vec![0u8; 65_536];
    let n = file.read(&mut head).ok()?;
    head.truncate(n);
    if let Some(dims) = probe_image_dims(&head) {
        return Some(dims);
    }
    // Large JPEG with > 64 KiB EXIF/ICC profile before SOF: seek segment-by-segment.
    if head.len() >= 2 && head[0] == 0xFF && head[1] == 0xD8 {
        return probe_jpeg_dims_reader(&mut file);
    }
    None
}

fn probe_jpeg_dims_reader<R: Read + Seek>(r: &mut R) -> Option<(u32, u32)> {
    r.seek(SeekFrom::Start(2)).ok()?;
    let mut byte = [0u8; 1];
    loop {
        if r.read_exact(&mut byte).is_err() {
            return None;
        }
        if byte[0] != 0xFF {
            continue;
        }
        let mut marker = 0xFFu8;
        while marker == 0xFF {
            if r.read_exact(&mut byte).is_err() {
                return None;
            }
            marker = byte[0];
        }
        if marker == 0x00 || marker == 0x01 || (0xD0..=0xD9).contains(&marker) {
            if marker == 0xD9 {
                return None;
            }
            continue;
        }
        let mut len_buf = [0u8; 2];
        r.read_exact(&mut len_buf).ok()?;
        let seg_len = u16::from_be_bytes(len_buf) as usize;
        if seg_len < 2 {
            return None;
        }
        let is_sof = matches!(
            marker,
            0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF
        );
        if is_sof && seg_len >= 7 {
            let mut sof = [0u8; 5];
            r.read_exact(&mut sof).ok()?;
            let h = u16::from_be_bytes([sof[1], sof[2]]) as u32;
            let w = u16::from_be_bytes([sof[3], sof[4]]) as u32;
            return (w > 0 && h > 0).then_some((w, h));
        }
        let skip = i64::try_from(seg_len - 2).ok()?;
        r.seek(SeekFrom::Current(skip)).ok()?;
    }
}

/// Probe raster image pixel dimensions from PNG, JPEG, GIF, or WebP headers.
pub fn probe_image_dims(bytes: &[u8]) -> Option<(u32, u32)> {
    // PNG: 8-byte signature + 4-byte length + "IHDR" + u32 width + u32 height.
    if bytes.len() >= 24 && bytes.starts_with(b"\x89PNG\r\n\x1a\n") && &bytes[12..16] == b"IHDR" {
        let w = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
        let h = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
        return (w > 0 && h > 0).then_some((w, h));
    }
    // GIF: "GIF87a" or "GIF89a" + u16 LE width + u16 LE height.
    if bytes.len() >= 10 && (bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a")) {
        let w = u16::from_le_bytes([bytes[6], bytes[7]]) as u32;
        let h = u16::from_le_bytes([bytes[8], bytes[9]]) as u32;
        return (w > 0 && h > 0).then_some((w, h));
    }
    // WebP: RIFF <size> WEBP + VP8 / VP8L / VP8X chunk.
    if bytes.len() >= 30 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return probe_webp_dims(bytes);
    }
    // JPEG: SOI (FF D8) followed by marker segments until SOF0..SOF15 (excluding DHT/JPG/DAC).
    if bytes.len() >= 4 && bytes[0] == 0xFF && bytes[1] == 0xD8 {
        return probe_jpeg_dims(bytes);
    }
    None
}

fn probe_webp_dims(bytes: &[u8]) -> Option<(u32, u32)> {
    let chunk = &bytes[12..16];
    if chunk == b"VP8X" && bytes.len() >= 30 {
        let w =
            1 + (u32::from(bytes[24]) | (u32::from(bytes[25]) << 8) | (u32::from(bytes[26]) << 16));
        let h =
            1 + (u32::from(bytes[27]) | (u32::from(bytes[28]) << 8) | (u32::from(bytes[29]) << 16));
        return Some((w, h));
    }
    if chunk == b"VP8L" && bytes.len() >= 25 && bytes[20] == 0x2F {
        let bits = u32::from_le_bytes([bytes[21], bytes[22], bytes[23], bytes[24]]);
        let w = (bits & 0x3FFF) + 1;
        let h = ((bits >> 14) & 0x3FFF) + 1;
        return Some((w, h));
    }
    if chunk == b"VP8 " && bytes.len() >= 30 && bytes[23..26] == [0x9D, 0x01, 0x2A] {
        let w = u32::from(u16::from_le_bytes([bytes[26], bytes[27]]) & 0x3FFF);
        let h = u32::from(u16::from_le_bytes([bytes[28], bytes[29]]) & 0x3FFF);
        return (w > 0 && h > 0).then_some((w, h));
    }
    None
}

fn probe_jpeg_dims(bytes: &[u8]) -> Option<(u32, u32)> {
    let mut i = 2usize;
    while i + 1 < bytes.len() {
        if bytes[i] != 0xFF {
            i += 1;
            continue;
        }
        while i < bytes.len() && bytes[i] == 0xFF {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let marker = bytes[i];
        i += 1;
        // Standalone markers with no length field.
        if marker == 0x00 || marker == 0x01 || (0xD0..=0xD9).contains(&marker) {
            if marker == 0xD9 {
                break;
            }
            continue;
        }
        if i + 2 > bytes.len() {
            break;
        }
        let seg_len = u16::from_be_bytes([bytes[i], bytes[i + 1]]) as usize;
        if seg_len < 2 || i + seg_len > bytes.len() {
            break;
        }
        let is_sof = matches!(
            marker,
            0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF
        );
        if is_sof && seg_len >= 7 {
            let h = u16::from_be_bytes([bytes[i + 3], bytes[i + 4]]) as u32;
            let w = u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]) as u32;
            return (w > 0 && h > 0).then_some((w, h));
        }
        i += seg_len;
    }
    None
}

/// Probe audio metadata (`duration_ms`, `sample_rate`, `channels`) and optionally decode
/// waveform peaks via `symphonia` from an in-memory buffer.
pub fn probe_audio(bytes: &[u8], ext: &str, compute_peaks: bool) -> ProbeResult {
    // Handle FLAC STREAMINFO header directly (workspace symphonia omits the flac feature).
    if ext.eq_ignore_ascii_case("flac")
        && let Some((sr, ch, dur)) = probe_flac_header(bytes)
    {
        return ProbeResult {
            sample_rate: Some(sr),
            channels: Some(ch),
            duration_ms: dur,
            ..ProbeResult::default()
        };
    }
    probe_audio_source(Box::new(Cursor::new(bytes.to_vec())), ext, compute_peaks)
}

/// Probe audio metadata and optionally decode waveform peaks directly from a file on disk
/// without loading the file into a `Vec<u8>`.
pub fn probe_audio_file(path: &Path, ext: &str, compute_peaks: bool) -> ProbeResult {
    let Ok(mut file) = std::fs::File::open(path) else {
        return ProbeResult::default();
    };
    if ext.eq_ignore_ascii_case("flac") {
        let mut hdr = [0u8; 42];
        if file.read_exact(&mut hdr).is_ok()
            && let Some((sr, ch, dur)) = probe_flac_header(&hdr)
        {
            return ProbeResult {
                sample_rate: Some(sr),
                channels: Some(ch),
                duration_ms: dur,
                ..ProbeResult::default()
            };
        }
        let _ = file.seek(SeekFrom::Start(0));
    }
    probe_audio_source(Box::new(file), ext, compute_peaks)
}

fn probe_audio_source(source: Box<dyn MediaSource>, ext: &str, compute_peaks: bool) -> ProbeResult {
    let mut out = ProbeResult::default();
    let mss = MediaSourceStream::new(source, Default::default());
    let mut hint = Hint::new();
    if !ext.is_empty() {
        hint.with_extension(ext);
    }
    let Ok(mut format) = symphonia::default::get_probe().probe(
        &hint,
        mss,
        FormatOptions::default(),
        MetadataOptions::default(),
    ) else {
        return out;
    };

    let Some((track_id, params, time_base, n_frames)) = format.tracks().iter().find_map(|t| {
        let p = t.codec_params.as_ref()?.audio()?;
        if p.codec == CODEC_ID_NULL_AUDIO {
            return None;
        }
        Some((t.id, p.clone(), t.time_base, t.num_frames))
    }) else {
        return out;
    };

    out.sample_rate = params.sample_rate;
    out.channels = params
        .channels
        .as_ref()
        .map(|c| c.count() as u16)
        .filter(|&c| c > 0);

    if let (Some(n), Some(sr)) = (n_frames, params.sample_rate.filter(|&r| r > 0)) {
        out.duration_ms = Some((n.saturating_mul(1_000)) / u64::from(sr));
    } else if let (Some(n), Some(tb)) = (n_frames, time_base) {
        let ms = (u128::from(n) * u128::from(tb.numer.get()) * 1_000) / u128::from(tb.denom.get());
        out.duration_ms = u64::try_from(ms).ok();
    }

    if !compute_peaks {
        return out;
    }

    let Ok(mut dec) = symphonia::default::get_codecs()
        .make_audio_decoder(&params, &AudioDecoderOptions::default())
    else {
        return out;
    };

    // Pick an initial per_second that keeps peak count bounded when duration is known.
    let mut per_second = DEFAULT_PEAKS_PER_SECOND;
    if let Some(dur_ms) = out.duration_ms
        && dur_ms > 0
    {
        let est = (dur_ms as f64 / 1_000.0) * f64::from(per_second);
        if est > MAX_PEAK_BUCKETS as f64 {
            let scaled = ((MAX_PEAK_BUCKETS as f64) / (dur_ms as f64 / 1_000.0)).floor() as u32;
            per_second = scaled.max(1);
        }
    }

    let mut sample_rate = out.sample_rate.unwrap_or(0);
    let mut channels = out.channels.unwrap_or(0);
    let mut total_frames: u64 = 0;
    let mut samples_per_bucket: usize = 0;
    let mut bucket_count: usize = 0;
    let mut bucket_min: f32 = 0.0;
    let mut bucket_max: f32 = 0.0;
    let mut peaks: Vec<[f32; 2]> = Vec::new();
    let mut interleaved: Vec<f32> = Vec::new();

    while let Ok(Some(packet)) = format.next_packet() {
        if packet.track_id != track_id {
            continue;
        }
        let decoded = match dec.decode(&packet) {
            Ok(a) => a,
            Err(symphonia::core::errors::Error::DecodeError(_)) => continue,
            Err(_) => break,
        };
        let sr = decoded.spec().rate();
        let ch = decoded.spec().channels().count();
        if sr == 0 || ch == 0 {
            continue;
        }
        if sample_rate == 0 {
            sample_rate = sr;
        }
        if channels == 0 {
            channels = ch as u16;
        }
        if samples_per_bucket == 0 {
            samples_per_bucket = ((sample_rate as usize) / (per_second as usize)).max(1);
        }

        decoded.copy_to_vec_interleaved(&mut interleaved);
        for frame in interleaved.chunks(ch) {
            let mono = frame.iter().copied().sum::<f32>() / (ch as f32);
            let s = mono.clamp(-1.0, 1.0);
            if bucket_count == 0 {
                bucket_min = s;
                bucket_max = s;
            } else {
                if s < bucket_min {
                    bucket_min = s;
                }
                if s > bucket_max {
                    bucket_max = s;
                }
            }
            bucket_count += 1;
            total_frames += 1;

            if bucket_count >= samples_per_bucket {
                peaks.push([round4(bucket_min), round4(bucket_max)]);
                bucket_count = 0;
                // Downsample 2x if duration wasn't known up front and file is very long.
                if peaks.len() >= MAX_PEAK_BUCKETS && per_second > 1 {
                    peaks = downsample_peaks(&peaks);
                    per_second = (per_second / 2).max(1);
                    samples_per_bucket = samples_per_bucket.saturating_mul(2);
                }
            }
        }
    }

    if bucket_count > 0 {
        peaks.push([round4(bucket_min), round4(bucket_max)]);
    }

    if sample_rate > 0 {
        out.sample_rate = Some(sample_rate);
    }
    if channels > 0 {
        out.channels = Some(channels);
    }
    if total_frames > 0 && sample_rate > 0 && out.duration_ms.is_none() {
        out.duration_ms = Some((total_frames.saturating_mul(1_000)) / u64::from(sample_rate));
    }
    if !peaks.is_empty() {
        out.peaks = Some(WaveformPeaks { peaks, per_second });
    }
    out
}

fn round4(v: f32) -> f32 {
    (v * 10_000.0).round() / 10_000.0
}

fn downsample_peaks(peaks: &[[f32; 2]]) -> Vec<[f32; 2]> {
    peaks
        .chunks(2)
        .map(|pair| {
            if pair.len() == 2 {
                [pair[0][0].min(pair[1][0]), pair[0][1].max(pair[1][1])]
            } else {
                pair[0]
            }
        })
        .collect()
}

/// Minimal FLAC `STREAMINFO` header parser (`fLaC` magic + 34-byte metadata block 0).
fn probe_flac_header(bytes: &[u8]) -> Option<(u32, u16, Option<u64>)> {
    if bytes.len() < 42 || &bytes[..4] != b"fLaC" {
        return None;
    }
    let block_type = bytes[4] & 0x7F;
    let block_len =
        ((u32::from(bytes[5]) << 16) | (u32::from(bytes[6]) << 8) | u32::from(bytes[7])) as usize;
    if block_type != 0 || block_len < 34 || bytes.len() < 8 + 34 {
        return None;
    }
    let info = &bytes[8..42];
    // Bytes 10..18 of STREAMINFO pack: 20-bit sample_rate | 3-bit (ch-1) | 5-bit (bps-1) | 36-bit total_samples.
    let v = u64::from_be_bytes([
        info[10], info[11], info[12], info[13], info[14], info[15], info[16], info[17],
    ]);
    let sample_rate = ((v >> 44) & 0xF_FFFF) as u32;
    let channels = (((v >> 41) & 0x7) as u16) + 1;
    let total_samples = v & 0xF_FFFF_FFFF;
    if sample_rate == 0 {
        return None;
    }
    let duration_ms =
        (total_samples > 0).then(|| (total_samples.saturating_mul(1_000)) / u64::from(sample_rate));
    Some((sample_rate, channels, duration_ms))
}

/// Probe video container headers from a file on disk without reading `mdat`/media clusters
/// into memory.
pub fn probe_video_file(path: &Path, ext: &str) -> ProbeResult {
    let Ok(mut file) = std::fs::File::open(path) else {
        return ProbeResult::default();
    };
    let mut magic = [0u8; 4];
    let has_ebml_magic = file.read_exact(&mut magic).is_ok() && magic == [0x1A, 0x45, 0xDF, 0xA3];
    let _ = file.seek(SeekFrom::Start(0));

    let mut out = if ext.eq_ignore_ascii_case("webm") || has_ebml_magic {
        probe_webm_reader(&mut file)
    } else {
        probe_isobmff_reader(&mut file)
    };

    if out.sample_rate.is_none() || out.channels.is_none() || out.duration_ms.is_none() {
        let audio = probe_audio_file(path, ext, false);
        if out.sample_rate.is_none() {
            out.sample_rate = audio.sample_rate;
        }
        if out.channels.is_none() {
            out.channels = audio.channels;
        }
        if out.duration_ms.is_none() {
            out.duration_ms = audio.duration_ms;
        }
    }
    out
}

/// Seek through top-level MP4/MOV/M4V boxes on disk, skipping `mdat`, and parse only `moov`.
fn probe_isobmff_reader<R: Read + Seek>(r: &mut R) -> ProbeResult {
    let mut out = ProbeResult::default();
    let Ok(file_len) = r.seek(SeekFrom::End(0)) else {
        return out;
    };
    if r.seek(SeekFrom::Start(0)).is_err() {
        return out;
    }
    let mut pos = 0u64;
    while pos + 8 <= file_len {
        let mut hdr = [0u8; 8];
        if r.read_exact(&mut hdr).is_err() {
            break;
        }
        let size32 = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]) as u64;
        let fourcc = [hdr[4], hdr[5], hdr[6], hdr[7]];
        let (hdr_len, total_len) = if size32 == 1 {
            if pos + 16 > file_len {
                break;
            }
            let mut ext = [0u8; 8];
            if r.read_exact(&mut ext).is_err() {
                break;
            }
            (16u64, u64::from_be_bytes(ext))
        } else if size32 == 0 {
            (8u64, file_len - pos)
        } else {
            (8u64, size32)
        };
        if total_len < hdr_len || pos + total_len > file_len {
            break;
        }
        let payload_len = total_len - hdr_len;
        if &fourcc == b"moov" {
            if payload_len <= MAX_MOOV_BYTES {
                let mut buf = vec![0u8; payload_len as usize];
                if r.read_exact(&mut buf).is_ok() {
                    parse_moov(&buf, &mut out);
                }
            }
            break;
        }
        pos += total_len;
        if r.seek(SeekFrom::Start(pos)).is_err() {
            break;
        }
    }
    out
}

/// Read only `Info` and `Tracks` elements from a WebM/Matroska file on disk, stopping
/// before media `Cluster` elements.
fn probe_webm_reader<R: Read + Seek>(r: &mut R) -> ProbeResult {
    let mut out = ProbeResult::default();
    let Ok(file_len) = r.seek(SeekFrom::End(0)) else {
        return out;
    };
    if r.seek(SeekFrom::Start(0)).is_err() {
        return out;
    }
    let mut pos = 0u64;
    while pos < file_len {
        let Some((id, size, hdr_len)) = read_ebml_header_stream(r, pos, file_len) else {
            break;
        };
        let data_start = pos + hdr_len;
        let data_end = match size {
            Some(n) => data_start.saturating_add(n).min(file_len),
            None => file_len,
        };
        if id == 0x1853_8067 {
            // Segment: walk top-level children seeking past anything except Info & Tracks.
            let mut cpos = data_start;
            let mut found_info = false;
            let mut found_tracks = false;
            while cpos < data_end && !(found_info && found_tracks) {
                let Some((cid, csize, chdr)) = read_ebml_header_stream(r, cpos, data_end) else {
                    break;
                };
                let cstart = cpos + chdr;
                let cend = match csize {
                    Some(n) => cstart.saturating_add(n).min(data_end),
                    None => data_end,
                };
                let clen = cend.saturating_sub(cstart);
                match cid {
                    0x1549_A966 if clen <= MAX_EBML_HEADER_ELEM_BYTES => {
                        let mut buf = vec![0u8; clen as usize];
                        if r.read_exact(&mut buf).is_ok() {
                            parse_webm_info(&buf, &mut out);
                        }
                        found_info = true;
                    }
                    0x1654_AE6B if clen <= MAX_EBML_HEADER_ELEM_BYTES => {
                        let mut buf = vec![0u8; clen as usize];
                        if r.read_exact(&mut buf).is_ok() {
                            parse_webm_tracks(&buf, &mut out);
                        }
                        found_tracks = true;
                    }
                    // Cluster: stop scanning once media clusters start.
                    0x1F43_B675 if found_info || found_tracks => {
                        break;
                    }
                    _ => {}
                }
                if cend <= cpos {
                    break;
                }
                cpos = cend;
            }
            break;
        }
        if data_end <= pos {
            break;
        }
        pos = data_end;
    }
    out
}

fn read_ebml_header_stream<R: Read + Seek>(
    r: &mut R,
    pos: u64,
    limit: u64,
) -> Option<(u32, Option<u64>, u64)> {
    r.seek(SeekFrom::Start(pos)).ok()?;
    let avail = (limit.saturating_sub(pos)).min(12) as usize;
    if avail < 2 {
        return None;
    }
    let mut buf = [0u8; 12];
    r.read_exact(&mut buf[..avail]).ok()?;
    let (id, id_len) = read_ebml_id(&buf[..avail], 0)?;
    let (size, size_len) = read_ebml_size(&buf[..avail], id_len)?;
    let hdr_len = (id_len + size_len) as u64;
    r.seek(SeekFrom::Start(pos + hdr_len)).ok()?;
    Some((id, size, hdr_len))
}

/// Probe video container headers (MP4/MOV/M4V or WebM) for width, height, duration, fps,
/// and audio track metadata.
pub fn probe_video(bytes: &[u8], ext: &str) -> ProbeResult {
    let mut out =
        if ext.eq_ignore_ascii_case("webm") || bytes.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
            probe_webm(bytes)
        } else {
            probe_isobmff(bytes)
        };

    // Fill missing audio sample_rate/channels (and optional peaks for small clips) via symphonia.
    if out.sample_rate.is_none() || out.channels.is_none() {
        let audio = probe_audio(bytes, ext, false);
        if out.sample_rate.is_none() {
            out.sample_rate = audio.sample_rate;
        }
        if out.channels.is_none() {
            out.channels = audio.channels;
        }
        if out.duration_ms.is_none() {
            out.duration_ms = audio.duration_ms;
        }
    }
    out
}

/// Minimal ISO Base Media File Format (MP4 / MOV / M4V) header probe.
pub fn probe_isobmff(bytes: &[u8]) -> ProbeResult {
    let mut out = ProbeResult::default();
    let mut pos = 0usize;
    while let Some((box_type, payload, next)) = read_mp4_box(bytes, pos) {
        if &box_type == b"moov" {
            parse_moov(payload, &mut out);
            break;
        }
        if next <= pos {
            break;
        }
        pos = next;
    }
    out
}

fn read_mp4_box(buf: &[u8], pos: usize) -> Option<([u8; 4], &[u8], usize)> {
    if pos + 8 > buf.len() {
        return None;
    }
    let size32 = u32::from_be_bytes([buf[pos], buf[pos + 1], buf[pos + 2], buf[pos + 3]]) as u64;
    let fourcc = [buf[pos + 4], buf[pos + 5], buf[pos + 6], buf[pos + 7]];
    let (header_len, total_len) = if size32 == 1 {
        if pos + 16 > buf.len() {
            return None;
        }
        let size64 = u64::from_be_bytes([
            buf[pos + 8],
            buf[pos + 9],
            buf[pos + 10],
            buf[pos + 11],
            buf[pos + 12],
            buf[pos + 13],
            buf[pos + 14],
            buf[pos + 15],
        ]);
        (16usize, usize::try_from(size64).ok()?)
    } else if size32 == 0 {
        (8usize, buf.len() - pos)
    } else {
        (8usize, size32 as usize)
    };
    if total_len < header_len || pos + total_len > buf.len() {
        return None;
    }
    Some((
        fourcc,
        &buf[pos + header_len..pos + total_len],
        pos + total_len,
    ))
}

fn parse_moov(moov: &[u8], out: &mut ProbeResult) {
    let mut pos = 0usize;
    while let Some((box_type, payload, next)) = read_mp4_box(moov, pos) {
        match &box_type {
            b"mvhd" => {
                if let Some(ms) = parse_mvhd(payload) {
                    out.duration_ms = Some(ms);
                }
            }
            b"trak" => parse_trak(payload, out),
            _ => {}
        }
        if next <= pos {
            break;
        }
        pos = next;
    }
}

fn parse_mvhd(buf: &[u8]) -> Option<u64> {
    if buf.len() < 20 {
        return None;
    }
    let version = buf[0];
    let (timescale, duration) = if version == 1 {
        if buf.len() < 32 {
            return None;
        }
        let ts = u32::from_be_bytes([buf[20], buf[21], buf[22], buf[23]]) as u64;
        let dur = u64::from_be_bytes([
            buf[24], buf[25], buf[26], buf[27], buf[28], buf[29], buf[30], buf[31],
        ]);
        (ts, dur)
    } else {
        let ts = u32::from_be_bytes([buf[12], buf[13], buf[14], buf[15]]) as u64;
        let dur = u32::from_be_bytes([buf[16], buf[17], buf[18], buf[19]]) as u64;
        (ts, dur)
    };
    if timescale == 0 || duration == 0 {
        return None;
    }
    Some(duration.saturating_mul(1_000) / timescale)
}

fn parse_trak(trak: &[u8], out: &mut ProbeResult) {
    let mut tkhd_dims: Option<(u32, u32)> = None;
    let mut mdia_slice: Option<&[u8]> = None;

    let mut pos = 0usize;
    while let Some((box_type, payload, next)) = read_mp4_box(trak, pos) {
        match &box_type {
            b"tkhd" => tkhd_dims = parse_tkhd_dims(payload),
            b"mdia" => mdia_slice = Some(payload),
            _ => {}
        }
        if next <= pos {
            break;
        }
        pos = next;
    }

    let Some(mdia) = mdia_slice else {
        return;
    };
    let mut handler: Option<[u8; 4]> = None;
    let mut mdhd_timescale: Option<u32> = None;
    let mut mdhd_duration_ms: Option<u64> = None;
    let mut minf_slice: Option<&[u8]> = None;

    let mut mpos = 0usize;
    while let Some((box_type, payload, next)) = read_mp4_box(mdia, mpos) {
        match &box_type {
            b"hdlr" if payload.len() >= 12 => {
                handler = Some([payload[8], payload[9], payload[10], payload[11]]);
            }
            b"mdhd" => {
                if let Some((ts, dur_ms)) = parse_mdhd(payload) {
                    mdhd_timescale = Some(ts);
                    mdhd_duration_ms = dur_ms;
                }
            }
            b"minf" => minf_slice = Some(payload),
            _ => {}
        }
        if next <= mpos {
            break;
        }
        mpos = next;
    }

    let Some(handler) = handler else {
        return;
    };

    if &handler == b"vide" {
        if out.width.is_none()
            && let Some((w, h)) = tkhd_dims
        {
            out.width = Some(w);
            out.height = Some(h);
        }
        if out.duration_ms.is_none() {
            out.duration_ms = mdhd_duration_ms;
        }
        if let Some(stbl) = minf_slice.and_then(|m| find_mp4_child(m, b"stbl")) {
            if out.width.is_none()
                && let Some(stsd) = find_mp4_child(stbl, b"stsd")
                && let Some((w, h)) = parse_stsd_video_dims(stsd)
            {
                out.width = Some(w);
                out.height = Some(h);
            }
            if out.fps.is_none()
                && let (Some(ts), Some(stts)) = (mdhd_timescale, find_mp4_child(stbl, b"stts"))
                && let Some(fps) = parse_stts_fps(stts, ts)
            {
                out.fps = Some(round_fps(fps));
            }
        }
    } else if &handler == b"soun"
        && let Some(stbl) = minf_slice.and_then(|m| find_mp4_child(m, b"stbl"))
        && let Some(stsd) = find_mp4_child(stbl, b"stsd")
        && let Some((sr, ch)) = parse_stsd_audio(stsd)
    {
        if out.sample_rate.is_none() {
            out.sample_rate = Some(sr);
        }
        if out.channels.is_none() {
            out.channels = Some(ch);
        }
    }
}

fn find_mp4_child<'a>(container: &'a [u8], wanted: &[u8; 4]) -> Option<&'a [u8]> {
    let mut pos = 0usize;
    while let Some((box_type, payload, next)) = read_mp4_box(container, pos) {
        if &box_type == wanted {
            return Some(payload);
        }
        if next <= pos {
            break;
        }
        pos = next;
    }
    None
}

fn parse_tkhd_dims(buf: &[u8]) -> Option<(u32, u32)> {
    if buf.is_empty() {
        return None;
    }
    let offset = if buf[0] == 1 { 88 } else { 76 };
    if buf.len() < offset + 8 {
        return None;
    }
    let w_fixed = u32::from_be_bytes([
        buf[offset],
        buf[offset + 1],
        buf[offset + 2],
        buf[offset + 3],
    ]);
    let h_fixed = u32::from_be_bytes([
        buf[offset + 4],
        buf[offset + 5],
        buf[offset + 6],
        buf[offset + 7],
    ]);
    let w = w_fixed >> 16;
    let h = h_fixed >> 16;
    (w > 0 && h > 0).then_some((w, h))
}

fn parse_mdhd(buf: &[u8]) -> Option<(u32, Option<u64>)> {
    if buf.len() < 20 {
        return None;
    }
    let (ts, dur) = if buf[0] == 1 {
        if buf.len() < 32 {
            return None;
        }
        let ts = u32::from_be_bytes([buf[20], buf[21], buf[22], buf[23]]);
        let dur = u64::from_be_bytes([
            buf[24], buf[25], buf[26], buf[27], buf[28], buf[29], buf[30], buf[31],
        ]);
        (ts, dur)
    } else {
        let ts = u32::from_be_bytes([buf[12], buf[13], buf[14], buf[15]]);
        let dur = u32::from_be_bytes([buf[16], buf[17], buf[18], buf[19]]) as u64;
        (ts, dur)
    };
    if ts == 0 {
        return None;
    }
    let dur_ms = (dur > 0).then(|| dur.saturating_mul(1_000) / u64::from(ts));
    Some((ts, dur_ms))
}

fn parse_stsd_video_dims(stsd: &[u8]) -> Option<(u32, u32)> {
    // FullBox header (4) + entry_count (4) + VisualSampleEntry box header (8) + 24 bytes → width/height u16.
    if stsd.len() < 8 {
        return None;
    }
    let (_, entry, _) = read_mp4_box(stsd, 8)?;
    if entry.len() < 28 {
        return None;
    }
    let w = u16::from_be_bytes([entry[24], entry[25]]) as u32;
    let h = u16::from_be_bytes([entry[26], entry[27]]) as u32;
    (w > 0 && h > 0).then_some((w, h))
}

fn parse_stsd_audio(stsd: &[u8]) -> Option<(u32, u16)> {
    if stsd.len() < 8 {
        return None;
    }
    let (_, entry, _) = read_mp4_box(stsd, 8)?;
    if entry.len() < 28 {
        return None;
    }
    let ch = u16::from_be_bytes([entry[16], entry[17]]);
    let sr = u32::from_be_bytes([entry[24], entry[25], entry[26], entry[27]]) >> 16;
    (sr > 0 && ch > 0).then_some((sr, ch))
}

fn parse_stts_fps(stts: &[u8], timescale: u32) -> Option<f64> {
    if stts.len() < 8 || timescale == 0 {
        return None;
    }
    let entry_count = u32::from_be_bytes([stts[4], stts[5], stts[6], stts[7]]) as usize;
    let mut total_samples: u64 = 0;
    let mut total_delta: u64 = 0;
    let mut pos = 8usize;
    for _ in 0..entry_count.min((stts.len().saturating_sub(8)) / 8) {
        let count =
            u32::from_be_bytes([stts[pos], stts[pos + 1], stts[pos + 2], stts[pos + 3]]) as u64;
        let delta =
            u32::from_be_bytes([stts[pos + 4], stts[pos + 5], stts[pos + 6], stts[pos + 7]]) as u64;
        total_samples = total_samples.saturating_add(count);
        total_delta = total_delta.saturating_add(count.saturating_mul(delta));
        pos += 8;
    }
    if total_samples == 0 || total_delta == 0 {
        return None;
    }
    Some((total_samples as f64) * f64::from(timescale) / (total_delta as f64))
}

fn round_fps(fps: f64) -> f64 {
    (fps * 1_000.0).round() / 1_000.0
}

/// Minimal EBML / Matroska / WebM header probe (`Segment` → `Info` + `Tracks`).
pub fn probe_webm(bytes: &[u8]) -> ProbeResult {
    let mut out = ProbeResult::default();
    let mut pos = 0usize;
    while pos < bytes.len() {
        let Some((id, payload, next)) = read_ebml_elem(bytes, pos) else {
            break;
        };
        if id == 0x1853_8067 {
            // Segment
            parse_webm_segment(payload, &mut out);
            break;
        }
        if next <= pos {
            break;
        }
        pos = next;
    }
    out
}

fn parse_webm_segment(seg: &[u8], out: &mut ProbeResult) {
    let mut pos = 0usize;
    let mut found_info = false;
    let mut found_tracks = false;
    while pos < seg.len() && !(found_info && found_tracks) {
        let Some((id, payload, next)) = read_ebml_elem(seg, pos) else {
            break;
        };
        match id {
            0x1549_A966 => {
                // Info
                parse_webm_info(payload, out);
                found_info = true;
            }
            0x1654_AE6B => {
                // Tracks
                parse_webm_tracks(payload, out);
                found_tracks = true;
            }
            // Cluster: stop scanning once media clusters begin if we already got headers.
            0x1F43_B675 if found_info || found_tracks => {
                break;
            }
            _ => {}
        }
        if next <= pos {
            break;
        }
        pos = next;
    }
}

fn parse_webm_info(info: &[u8], out: &mut ProbeResult) {
    let mut timecode_scale: u64 = 1_000_000;
    let mut duration: Option<f64> = None;
    let mut pos = 0usize;
    while pos < info.len() {
        let Some((id, payload, next)) = read_ebml_elem(info, pos) else {
            break;
        };
        match id {
            0x002A_D7B1 => {
                if let Some(v) = ebml_uint(payload)
                    && v > 0
                {
                    timecode_scale = v;
                }
            }
            0x4489 => {
                duration = ebml_float(payload);
            }
            _ => {}
        }
        if next <= pos {
            break;
        }
        pos = next;
    }
    if let Some(dur) = duration
        && dur > 0.0
    {
        let ms = (dur * (timecode_scale as f64) / 1_000_000.0).round();
        if ms.is_finite() && ms >= 0.0 {
            out.duration_ms = Some(ms as u64);
        }
    }
}

fn parse_webm_tracks(tracks: &[u8], out: &mut ProbeResult) {
    let mut pos = 0usize;
    while pos < tracks.len() {
        let Some((id, payload, next)) = read_ebml_elem(tracks, pos) else {
            break;
        };
        if id == 0xAE {
            // TrackEntry
            parse_webm_track_entry(payload, out);
        }
        if next <= pos {
            break;
        }
        pos = next;
    }
}

fn parse_webm_track_entry(entry: &[u8], out: &mut ProbeResult) {
    let mut track_type: Option<u64> = None;
    let mut default_duration_ns: Option<u64> = None;
    let mut video_slice: Option<&[u8]> = None;
    let mut audio_slice: Option<&[u8]> = None;

    let mut pos = 0usize;
    while pos < entry.len() {
        let Some((id, payload, next)) = read_ebml_elem(entry, pos) else {
            break;
        };
        match id {
            0x83 => track_type = ebml_uint(payload),
            0x0023_E383 => default_duration_ns = ebml_uint(payload),
            0xE0 => video_slice = Some(payload),
            0xE1 => audio_slice = Some(payload),
            _ => {}
        }
        if next <= pos {
            break;
        }
        pos = next;
    }

    if track_type == Some(1) {
        if out.fps.is_none()
            && let Some(ns) = default_duration_ns
            && ns > 0
        {
            out.fps = Some(round_fps(1_000_000_000.0 / (ns as f64)));
        }
        if let Some(v) = video_slice {
            let mut pw = None;
            let mut ph = None;
            let mut dw = None;
            let mut dh = None;
            let mut vpos = 0usize;
            while vpos < v.len() {
                let Some((id, payload, next)) = read_ebml_elem(v, vpos) else {
                    break;
                };
                match id {
                    0xB0 => pw = ebml_uint(payload).and_then(|x| u32::try_from(x).ok()),
                    0xBA => ph = ebml_uint(payload).and_then(|x| u32::try_from(x).ok()),
                    0x54B0 => dw = ebml_uint(payload).and_then(|x| u32::try_from(x).ok()),
                    0x54BA => dh = ebml_uint(payload).and_then(|x| u32::try_from(x).ok()),
                    _ => {}
                }
                if next <= vpos {
                    break;
                }
                vpos = next;
            }
            if out.width.is_none() {
                out.width = pw.or(dw);
            }
            if out.height.is_none() {
                out.height = ph.or(dh);
            }
        }
    } else if track_type == Some(2)
        && let Some(a) = audio_slice
    {
        let mut apos = 0usize;
        while apos < a.len() {
            let Some((id, payload, next)) = read_ebml_elem(a, apos) else {
                break;
            };
            match id {
                0xB5 => {
                    if out.sample_rate.is_none()
                        && let Some(sr) = ebml_float(payload)
                        && sr > 0.0
                    {
                        out.sample_rate = Some(sr.round() as u32);
                    }
                }
                0x9F => {
                    if out.channels.is_none()
                        && let Some(ch) = ebml_uint(payload).and_then(|x| u16::try_from(x).ok())
                        && ch > 0
                    {
                        out.channels = Some(ch);
                    }
                }
                _ => {}
            }
            if next <= apos {
                break;
            }
            apos = next;
        }
    }
}

fn read_ebml_elem(buf: &[u8], pos: usize) -> Option<(u32, &[u8], usize)> {
    let (id, id_len) = read_ebml_id(buf, pos)?;
    let (size, size_len) = read_ebml_size(buf, pos + id_len)?;
    let data_start = pos + id_len + size_len;
    if data_start > buf.len() {
        return None;
    }
    let data_end = match size {
        Some(n) => {
            let n = usize::try_from(n).ok()?;
            data_start.checked_add(n)?.min(buf.len())
        }
        // Unknown-size (all 1-bits, common on streaming Segment): extends to end of buffer.
        None => buf.len(),
    };
    Some((id, &buf[data_start..data_end], data_end))
}

fn read_ebml_id(buf: &[u8], pos: usize) -> Option<(u32, usize)> {
    let first = *buf.get(pos)?;
    if first == 0 {
        return None;
    }
    let len = (first.leading_zeros() as usize) + 1;
    if len > 4 || pos + len > buf.len() {
        return None;
    }
    let mut val = 0u32;
    for b in &buf[pos..pos + len] {
        val = (val << 8) | u32::from(*b);
    }
    Some((val, len))
}

fn read_ebml_size(buf: &[u8], pos: usize) -> Option<(Option<u64>, usize)> {
    let first = *buf.get(pos)?;
    if first == 0 {
        return None;
    }
    let len = (first.leading_zeros() as usize) + 1;
    if len > 8 || pos + len > buf.len() {
        return None;
    }
    let mask = if len == 8 { 0 } else { (1u8 << (8 - len)) - 1 };
    let mut val = u64::from(first & mask);
    let mut all_ones = (first & mask) == mask;
    for &b in &buf[pos + 1..pos + len] {
        if b != 0xFF {
            all_ones = false;
        }
        val = (val << 8) | u64::from(b);
    }
    Some((if all_ones { None } else { Some(val) }, len))
}

fn ebml_uint(buf: &[u8]) -> Option<u64> {
    if buf.is_empty() || buf.len() > 8 {
        return None;
    }
    let mut val = 0u64;
    for &b in buf {
        val = (val << 8) | u64::from(b);
    }
    Some(val)
}

fn ebml_float(buf: &[u8]) -> Option<f64> {
    match buf.len() {
        4 => Some(f64::from(f32::from_be_bytes([
            buf[0], buf[1], buf[2], buf[3],
        ]))),
        8 => Some(f64::from_be_bytes([
            buf[0], buf[1], buf[2], buf[3], buf[4], buf[5], buf[6], buf[7],
        ])),
        _ => None,
    }
}

/// Discover sibling `.vtt` / `.srt` caption files with the same file stem as `origin`.
///
/// Matches `<stem>.vtt`, `<stem>.srt`, `<stem>.<lang>.vtt`, and `<stem>.<lang>.srt`.
pub fn discover_captions(origin: &Path) -> Vec<DiscoveredCaption> {
    let Some(parent) = origin.parent() else {
        return Vec::new();
    };
    let Some(stem) = origin.file_stem().and_then(|s| s.to_str()) else {
        return Vec::new();
    };
    let Ok(rd) = std::fs::read_dir(parent) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let stem_dot = format!("{stem}.");
    for entry in rd.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(fname) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        let Some(ext) = path
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
            .filter(|e| e == "vtt" || e == "srt")
        else {
            continue;
        };
        let Some(without_ext) = fname.get(..fname.len().saturating_sub(ext.len() + 1)) else {
            continue;
        };
        let lang = if without_ext == stem {
            "und".to_owned()
        } else if let Some(rest) = without_ext.strip_prefix(&stem_dot) {
            if rest.is_empty() || rest.contains(['/', '\\', '.', ' ']) || rest.len() > 24 {
                continue;
            }
            rest.to_owned()
        } else {
            continue;
        };
        let label = language_label(&lang);
        out.push(DiscoveredCaption {
            lang,
            label,
            source_path: path,
            ext,
        });
    }
    out.sort_by(|a, b| {
        a.lang
            .cmp(&b.lang)
            .then_with(|| a.source_path.cmp(&b.source_path))
    });
    out
}

/// Discover a sibling poster image for a video at `origin`.
///
/// Checks `<stem>.poster.{jpg,jpeg,png,webp}`, `<stem>-poster.{jpg,jpeg,png,webp}`,
/// and `<stem>.{jpg,jpeg,png,webp}`.
pub fn discover_poster(origin: &Path) -> Option<PathBuf> {
    let parent = origin.parent()?;
    let stem = origin.file_stem()?.to_str()?;
    let suffixes = [
        ".poster.jpg",
        ".poster.jpeg",
        ".poster.png",
        ".poster.webp",
        "-poster.jpg",
        "-poster.jpeg",
        "-poster.png",
        "-poster.webp",
        ".jpg",
        ".jpeg",
        ".png",
        ".webp",
    ];
    for suffix in suffixes {
        let candidate = parent.join(format!("{stem}{suffix}"));
        if candidate.is_file() && candidate != origin {
            return Some(candidate);
        }
    }
    None
}

fn language_label(lang: &str) -> String {
    let primary = lang
        .split(['-', '_'])
        .next()
        .unwrap_or(lang)
        .to_ascii_lowercase();
    match primary.as_str() {
        "und" => "Captions".to_owned(),
        "en" => "English".to_owned(),
        "es" => "Spanish".to_owned(),
        "fr" => "French".to_owned(),
        "de" => "German".to_owned(),
        "it" => "Italian".to_owned(),
        "pt" => "Portuguese".to_owned(),
        "ja" => "Japanese".to_owned(),
        "ko" => "Korean".to_owned(),
        "zh" => "Chinese".to_owned(),
        _ => lang.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a minimal valid 16-bit PCM WAV buffer with a 440 Hz sine wave.
    fn make_wav(sample_rate: u32, channels: u16, duration_ms: u32) -> Vec<u8> {
        let num_frames = ((u64::from(sample_rate) * u64::from(duration_ms)) / 1_000) as usize;
        let data_bytes = (num_frames * usize::from(channels) * 2) as u32;
        let byte_rate = sample_rate * u32::from(channels) * 2;
        let block_align = channels * 2;

        let mut buf = Vec::with_capacity(44 + data_bytes as usize);
        buf.extend_from_slice(b"RIFF");
        buf.extend_from_slice(&(36 + data_bytes).to_le_bytes());
        buf.extend_from_slice(b"WAVE");
        buf.extend_from_slice(b"fmt ");
        buf.extend_from_slice(&16u32.to_le_bytes());
        buf.extend_from_slice(&1u16.to_le_bytes()); // PCM
        buf.extend_from_slice(&channels.to_le_bytes());
        buf.extend_from_slice(&sample_rate.to_le_bytes());
        buf.extend_from_slice(&byte_rate.to_le_bytes());
        buf.extend_from_slice(&block_align.to_le_bytes());
        buf.extend_from_slice(&16u16.to_le_bytes());
        buf.extend_from_slice(b"data");
        buf.extend_from_slice(&data_bytes.to_le_bytes());

        for i in 0..num_frames {
            let t = (i as f32) / (sample_rate as f32);
            let sample = ((t * 440.0 * std::f32::consts::TAU).sin() * 0.75 * 32767.0) as i16;
            for _ in 0..channels {
                buf.extend_from_slice(&sample.to_le_bytes());
            }
        }
        buf
    }

    fn mp4_box(fourcc: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(8 + payload.len());
        out.extend_from_slice(&((8 + payload.len()) as u32).to_be_bytes());
        out.extend_from_slice(fourcc);
        out.extend_from_slice(payload);
        out
    }

    /// Build a minimal valid MP4 container with `mvhd`, video `trak` (tkhd + mdhd + hdlr + stts).
    fn make_mp4(width: u32, height: u32, duration_secs: u32, fps: u32) -> Vec<u8> {
        let timescale = 1_000u32;
        let duration = duration_secs * timescale;

        // mvhd v0
        let mut mvhd = vec![0u8; 20];
        mvhd[12..16].copy_from_slice(&timescale.to_be_bytes());
        mvhd[16..20].copy_from_slice(&duration.to_be_bytes());

        // tkhd v0 (84 bytes)
        let mut tkhd = vec![0u8; 84];
        tkhd[76..80].copy_from_slice(&(width << 16).to_be_bytes());
        tkhd[80..84].copy_from_slice(&(height << 16).to_be_bytes());

        // mdhd v0
        let v_ts = fps * 1000;
        let v_dur = duration_secs * v_ts;
        let mut mdhd = vec![0u8; 20];
        mdhd[12..16].copy_from_slice(&v_ts.to_be_bytes());
        mdhd[16..20].copy_from_slice(&v_dur.to_be_bytes());

        // hdlr ("vide")
        let mut hdlr = vec![0u8; 16];
        hdlr[8..12].copy_from_slice(b"vide");

        // stts: sample_count = duration_secs * fps, sample_delta = 1000
        let mut stts = vec![0u8; 16];
        stts[4..8].copy_from_slice(&1u32.to_be_bytes());
        stts[8..12].copy_from_slice(&(duration_secs * fps).to_be_bytes());
        stts[12..16].copy_from_slice(&1000u32.to_be_bytes());

        let stbl = mp4_box(b"stbl", &mp4_box(b"stts", &stts));
        let minf = mp4_box(b"minf", &stbl);
        let mut mdia_inner = Vec::new();
        mdia_inner.extend(mp4_box(b"mdhd", &mdhd));
        mdia_inner.extend(mp4_box(b"hdlr", &hdlr));
        mdia_inner.extend(minf);
        let mdia = mp4_box(b"mdia", &mdia_inner);

        let mut trak_inner = Vec::new();
        trak_inner.extend(mp4_box(b"tkhd", &tkhd));
        trak_inner.extend(mdia);
        let trak = mp4_box(b"trak", &trak_inner);

        let mut moov_inner = Vec::new();
        moov_inner.extend(mp4_box(b"mvhd", &mvhd));
        moov_inner.extend(trak);

        let mut file = mp4_box(b"ftyp", b"isom\0\0\0\0isom");
        file.extend(mp4_box(b"moov", &moov_inner));
        file
    }

    fn ebml_elem(id: &[u8], payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(id);
        let len = payload.len() as u64;
        if len < 0x7F {
            out.push((0x80 | len) as u8);
        } else {
            out.push(0x40 | ((len >> 8) as u8));
            out.push((len & 0xFF) as u8);
        }
        out.extend_from_slice(payload);
        out
    }

    #[test]
    fn probes_generated_wav_metadata_and_waveform_peaks() {
        let wav = make_wav(16_000, 1, 1_000);
        let res = probe_media(crate::Kind::Audio, &wav, "wav");
        assert_eq!(res.sample_rate, Some(16_000));
        assert_eq!(res.channels, Some(1));
        assert_eq!(res.duration_ms, Some(1_000));
        let peaks = res.peaks.expect("waveform peaks computed");
        assert_eq!(peaks.per_second, DEFAULT_PEAKS_PER_SECOND);
        assert_eq!(peaks.peaks.len(), DEFAULT_PEAKS_PER_SECOND as usize);
        assert!(peaks.peaks.iter().any(|p| p[0] < -0.5 && p[1] > 0.5));

        let stereo = make_wav(44_100, 2, 500);
        let sres = probe_media(crate::Kind::Audio, &stereo, "wav");
        assert_eq!(sres.sample_rate, Some(44_100));
        assert_eq!(sres.channels, Some(2));
        assert_eq!(sres.duration_ms, Some(500));
        assert!(sres.peaks.is_some());
    }

    #[test]
    fn probes_mp4_header_dimensions_duration_and_fps() {
        let mp4 = make_mp4(1920, 1080, 5, 30);
        let res = probe_media(crate::Kind::Video, &mp4, "mp4");
        assert_eq!(res.width, Some(1920));
        assert_eq!(res.height, Some(1080));
        assert_eq!(res.duration_ms, Some(5_000));
        assert_eq!(res.fps, Some(30.0));
    }

    #[test]
    fn probes_webm_ebml_header() {
        let ebml_hdr = ebml_elem(&[0x1A, 0x45, 0xDF, 0xA3], &[]);

        let mut info_inner = Vec::new();
        info_inner.extend(ebml_elem(&[0x2A, 0xD7, 0xB1], &1_000_000u32.to_be_bytes()));
        info_inner.extend(ebml_elem(&[0x44, 0x89], &2500.0f64.to_be_bytes()));
        let info = ebml_elem(&[0x15, 0x49, 0xA9, 0x66], &info_inner);

        let mut video_inner = Vec::new();
        video_inner.extend(ebml_elem(&[0xB0], &1280u16.to_be_bytes()));
        video_inner.extend(ebml_elem(&[0xBA], &720u16.to_be_bytes()));
        let video = ebml_elem(&[0xE0], &video_inner);

        let mut track_inner = Vec::new();
        track_inner.extend(ebml_elem(&[0x83], &[1])); // video
        track_inner.extend(ebml_elem(
            &[0x23, 0xE3, 0x83],
            &40_000_000u32.to_be_bytes(), // 25 fps
        ));
        track_inner.extend(video);
        let track_v = ebml_elem(&[0xAE], &track_inner);

        let mut audio_inner = Vec::new();
        audio_inner.extend(ebml_elem(&[0xB5], &48000.0f32.to_be_bytes()));
        audio_inner.extend(ebml_elem(&[0x9F], &[2]));
        let mut atrack_inner = Vec::new();
        atrack_inner.extend(ebml_elem(&[0x83], &[2])); // audio
        atrack_inner.extend(ebml_elem(&[0xE1], &audio_inner));
        let track_a = ebml_elem(&[0xAE], &atrack_inner);

        let mut tracks_inner = Vec::new();
        tracks_inner.extend(track_v);
        tracks_inner.extend(track_a);
        let tracks = ebml_elem(&[0x16, 0x54, 0xAE, 0x6B], &tracks_inner);

        let mut seg_inner = Vec::new();
        seg_inner.extend(info);
        seg_inner.extend(tracks);
        let mut webm = ebml_hdr;
        webm.extend(ebml_elem(&[0x18, 0x53, 0x80, 0x67], &seg_inner));

        let res = probe_media(crate::Kind::Video, &webm, "webm");
        assert_eq!(res.width, Some(1280));
        assert_eq!(res.height, Some(720));
        assert_eq!(res.duration_ms, Some(2_500));
        assert_eq!(res.fps, Some(25.0));
        assert_eq!(res.sample_rate, Some(48_000));
        assert_eq!(res.channels, Some(2));
    }

    #[test]
    fn probes_image_dimensions_for_png_gif_and_jpeg() {
        // Minimal PNG header with IHDR 640x480.
        let mut png = Vec::new();
        png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        png.extend_from_slice(&13u32.to_be_bytes());
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&640u32.to_be_bytes());
        png.extend_from_slice(&480u32.to_be_bytes());
        assert_eq!(probe_image_dims(&png), Some((640, 480)));

        // Minimal GIF89a 320x240.
        let mut gif = b"GIF89a".to_vec();
        gif.extend_from_slice(&320u16.to_le_bytes());
        gif.extend_from_slice(&240u16.to_le_bytes());
        assert_eq!(probe_image_dims(&gif), Some((320, 240)));

        // Minimal JPEG SOI + SOF0 (800x600).
        let jpeg = [
            0xFF, 0xD8, // SOI
            0xFF, 0xC0, // SOF0
            0x00, 0x0B, // length 11
            0x08, // 8-bit precision
            0x02, 0x58, // height 600
            0x03, 0x20, // width 800
            0x03, 0x01, 0x11, 0x00,
        ];
        assert_eq!(probe_image_dims(&jpeg), Some((800, 600)));
    }

    #[test]
    fn discovers_sibling_captions_and_poster() {
        let dir = tempfile::tempdir().unwrap();
        let video = dir.path().join("demo.mp4");
        std::fs::write(&video, b"fake").unwrap();
        std::fs::write(dir.path().join("demo.vtt"), b"WEBVTT\n").unwrap();
        std::fs::write(dir.path().join("demo.en.vtt"), b"WEBVTT\n").unwrap();
        std::fs::write(dir.path().join("demo.es.srt"), b"1\n").unwrap();
        std::fs::write(dir.path().join("other.en.vtt"), b"WEBVTT\n").unwrap();
        let poster = dir.path().join("demo.poster.png");
        std::fs::write(&poster, b"\x89PNG\r\n\x1a\n").unwrap();

        let caps = discover_captions(&video);
        assert_eq!(caps.len(), 3);
        assert_eq!(caps[0].lang, "en");
        assert_eq!(caps[0].label, "English");
        assert_eq!(caps[1].lang, "es");
        assert_eq!(caps[1].label, "Spanish");
        assert_eq!(caps[2].lang, "und");
        assert_eq!(caps[2].label, "Captions");

        assert_eq!(discover_poster(&video), Some(poster));
    }

    #[test]
    fn probes_media_files_from_disk_without_loading_mdat() {
        let dir = tempfile::tempdir().unwrap();

        // Streaming WAV probe from disk.
        let wav_path = dir.path().join("tone.wav");
        std::fs::write(&wav_path, make_wav(16_000, 1, 500)).unwrap();
        let ares = probe_media_file(crate::Kind::Audio, &wav_path, "wav");
        assert_eq!(ares.sample_rate, Some(16_000));
        assert_eq!(ares.channels, Some(1));
        assert_eq!(ares.duration_ms, Some(500));
        assert!(ares.peaks.is_some());

        // Streaming MP4 probe where a large mdat precedes moov (typical camera recording).
        let mp4 = make_mp4(1920, 1080, 4, 24);
        // Splice a 256 KiB mdat between ftyp and moov.
        let (_, _, ftyp_end) = read_mp4_box(&mp4, 0).unwrap();
        let mut with_mdat = mp4[..ftyp_end].to_vec();
        let mdat_payload = vec![0xAAu8; 256 * 1024];
        with_mdat.extend(mp4_box(b"mdat", &mdat_payload));
        with_mdat.extend_from_slice(&mp4[ftyp_end..]);
        let mp4_path = dir.path().join("clip.mp4");
        std::fs::write(&mp4_path, &with_mdat).unwrap();

        let vres = probe_media_file(crate::Kind::Video, &mp4_path, "mp4");
        assert_eq!(vres.width, Some(1920));
        assert_eq!(vres.height, Some(1080));
        assert_eq!(vres.duration_ms, Some(4_000));
        assert_eq!(vres.fps, Some(24.0));
    }

    /// ffmpeg-written AVI/WMV/WMA shared with `formats-media`'s fixtures (generated from synthetic sources).
    fn media_fixture(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../formats-media/tests/fixtures")
            .join(name)
    }

    #[test]
    fn avi_and_asf_headers_give_card_metadata() {
        let avi = probe_media_file(crate::Kind::Video, &media_fixture("clip.avi"), "avi");
        assert_eq!(
            (avi.width, avi.height, avi.fps),
            (Some(64), Some(48), Some(10.0))
        );
        assert_eq!(avi.duration_ms, Some(1_000));
        assert_eq!((avi.sample_rate, avi.channels), (Some(8_000), Some(1)));
        let wmv = probe_media_file(crate::Kind::Video, &media_fixture("clip.wmv"), "wmv");
        assert_eq!((wmv.width, wmv.height), (Some(64), Some(48)));
        assert!(
            wmv.duration_ms.is_some_and(|d| (900..=1_200).contains(&d)),
            "{wmv:?}"
        );
        let wma = probe_media_file(crate::Kind::Audio, &media_fixture("tone.wma"), "wma");
        assert_eq!(wma.sample_rate, Some(8_000));
        assert!(wma.width.is_none());
        assert!(no_inline_playback("wma").is_some() && no_inline_playback("m4b").is_none());
    }

    #[test]
    fn aiff_and_caf_probe_with_peaks() {
        for name in ["tone.aiff", "tone.caf"] {
            let ext = name.rsplit('.').next().unwrap();
            let r = probe_media_file(crate::Kind::Audio, &media_fixture(name), ext);
            assert_eq!(r.sample_rate, Some(8_000), "{name}");
            assert_eq!(r.duration_ms, Some(1_000), "{name}");
            assert!(r.peaks.is_some(), "{name}");
        }
    }
}
