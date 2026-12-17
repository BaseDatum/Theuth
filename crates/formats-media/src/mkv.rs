//! Matroska / WebM: tracks, chapters and tags through `matroska-demuxer`; attachments (cover art, fonts) by a small
//! streaming EBML walk that records offsets and never loads attachment data it is not asked for.

use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use formats::{Ctx, FmtError};
use matroska_demuxer::{MatroskaFile, TrackType};

use crate::model::{Chapter, MediaInfo, Picture, Track};
use crate::sniff::Container;

/// Attachments listed per file (an MKV may carry hundreds of fonts).
const MAX_ATTACHMENTS: usize = 1000;

fn codec_name(id: &str) -> Option<&'static str> {
    Some(match id {
        "V_MPEG4/ISO/AVC" => "H.264 / AVC",
        "V_MPEGH/ISO/HEVC" => "H.265 / HEVC",
        "V_VP8" => "VP8",
        "V_VP9" => "VP9",
        "V_AV1" => "AV1",
        "V_MJPEG" => "Motion JPEG",
        "V_MPEG4/ISO/ASP" | "V_MPEG4/ISO/SP" => "MPEG-4 Part 2",
        "V_MPEG2" => "MPEG-2 Video",
        "V_THEORA" => "Theora",
        "V_MS/VFW/FOURCC" => "VfW FourCC",
        "A_OPUS" => "Opus",
        "A_VORBIS" => "Vorbis",
        "A_AAC" | "A_AAC/MPEG4/LC" | "A_AAC/MPEG2/LC" => "AAC",
        "A_MPEG/L3" => "MP3",
        "A_FLAC" => "FLAC",
        "A_AC3" => "AC-3",
        "A_EAC3" => "E-AC-3",
        "A_DTS" => "DTS",
        "A_TRUEHD" => "Dolby TrueHD",
        "A_ALAC" => "Apple Lossless (ALAC)",
        "A_PCM/INT/LIT" => "PCM little-endian",
        "A_PCM/INT/BIG" => "PCM big-endian",
        "A_PCM/FLOAT/IEEE" => "PCM float",
        "S_TEXT/UTF8" => "SubRip (SRT)",
        "S_TEXT/ASS" | "S_ASS" => "Advanced SubStation Alpha",
        "S_TEXT/SSA" | "S_SSA" => "SubStation Alpha",
        "S_TEXT/WEBVTT" => "WebVTT",
        "S_HDMV/PGS" => "PGS (Blu-ray bitmap)",
        "S_VOBSUB" => "VobSub (DVD bitmap)",
        "S_DVBSUB" => "DVB subtitles",
        _ => return None,
    })
}

/// Probe a Matroska or WebM file.
pub fn probe(path: &Path, container: Container, ctx: &Ctx) -> Result<MediaInfo, FmtError> {
    let mut info = MediaInfo::new(container);
    let file = std::fs::File::open(path)?;
    let mkv = MatroskaFile::open(std::io::BufReader::new(file)).map_err(|e| FmtError::Parse(format!("matroska: {e}")))?;
    let seg = mkv.info();
    let scale_ns = seg.timestamp_scale().get() as f64;
    info.duration_s = seg.duration().map(|d| d * scale_ns / 1e9);
    if let Some(t) = seg.title() {
        info.tag("title", t);
    }
    info.extra.insert("doc_type".into(), mkv.ebml_header().doc_type().into());
    info.extra.insert("muxing_app".into(), seg.muxing_app().into());
    info.extra.insert("writing_app".into(), seg.writing_app().into());
    for t in mkv.tracks() {
        let mut tr = Track {
            kind: match t.track_type() {
                TrackType::Video => "video",
                TrackType::Audio => "audio",
                TrackType::Subtitle => "subtitle",
                TrackType::Buttons => "buttons",
                TrackType::Logo => "logo",
                TrackType::Complex => "complex",
                TrackType::Control => "control",
                TrackType::Metadata => "metadata",
                TrackType::Unknown => "unknown",
            }
            .into(),
            codec: t.codec_id().to_string(),
            codec_name: t.codec_name().map(str::to_string).or_else(|| codec_name(t.codec_id()).map(str::to_string)),
            id: Some(t.track_number().get()),
            language: t.language_bcp47().or(t.language()).map(str::to_string),
            name: t.name().map(str::to_string),
            default: Some(t.flag_default()),
            forced: Some(t.flag_forced()),
            ..Track::default()
        };
        if let Some(a) = t.audio() {
            tr.sample_rate = Some(a.sampling_frequency().round() as u32);
            tr.channels = Some(a.channels().get() as u32);
            tr.bits_per_sample = a.bit_depth().map(|b| b.get() as u32);
        }
        if let Some(v) = t.video() {
            tr.width = Some(v.pixel_width().get() as u32);
            tr.height = Some(v.pixel_height().get() as u32);
        }
        if let Some(d) = t.default_duration() {
            // Nanoseconds per frame.
            if t.video().is_some() {
                tr.fps = Some(1e9 / d.get() as f64);
            }
        }
        info.tracks.push(tr);
    }
    if let Some(eds) = mkv.chapters() {
        for ed in eds {
            for a in ed.chapter_atoms() {
                info.chapters.push(Chapter {
                    start_s: a.time_start() as f64 / 1e9,
                    end_s: a.time_end().map(|e| e as f64 / 1e9),
                    title: a.displays().first().map(|d| d.string().to_string()).unwrap_or_default(),
                });
            }
        }
    }
    if let Some(tags) = mkv.tags() {
        for tag in tags {
            // Segment-level tags only (no track/chapter target); per-track statistics tags stay out.
            if tag.targets().and_then(|t| t.tag_track_uid()).is_some() {
                continue;
            }
            for st in tag.simple_tags() {
                if let Some(s) = st.string() {
                    info.tag(st.name().to_ascii_lowercase(), s);
                }
            }
        }
    }
    ctx.check_deadline()?;
    match attachments(path, ctx) {
        Ok(a) => info.pictures = a,
        Err(e) => info.notes.push(format!("attachments not read: {e}")),
    }
    Ok(info)
}

fn read_vint<R: Read>(r: &mut R, keep_marker: bool) -> std::io::Result<Option<(u64, usize)>> {
    let mut b = [0u8; 1];
    if r.read(&mut b)? == 0 {
        return Ok(None);
    }
    let first = b[0];
    let len = first.leading_zeros() as usize + 1;
    if len > 8 {
        return Err(std::io::Error::other("bad EBML vint"));
    }
    let mut v = if keep_marker { u64::from(first) } else { u64::from(first) & ((1u64 << (8 - len)) - 1) };
    let mut all_ones = v == (1u64 << (8 - len)) - 1;
    for _ in 1..len {
        r.read_exact(&mut b)?;
        v = (v << 8) | u64::from(b[0]);
        all_ones &= b[0] == 0xFF;
    }
    if !keep_marker && all_ones {
        return Ok(Some((u64::MAX, len)));
    }
    Ok(Some((v, len)))
}

fn read_elem<R: Read>(r: &mut R) -> std::io::Result<Option<(u64, u64)>> {
    let Some((id, _)) = read_vint(r, true)? else { return Ok(None) };
    let Some((size, _)) = read_vint(r, false)? else { return Ok(None) };
    Ok(Some((id, size)))
}

const ID_SEGMENT: u64 = 0x1853_8067;
const ID_ATTACHMENTS: u64 = 0x1941_A469;
const ID_ATTACHED_FILE: u64 = 0x61A7;
const ID_FILE_NAME: u64 = 0x466E;
const ID_FILE_MIME: u64 = 0x4660;
const ID_FILE_DATA: u64 = 0x465C;
const ID_FILE_DESC: u64 = 0x467E;
const ID_CLUSTER: u64 = 0x1F43_B675;

/// Attachments (name, mime, size); image attachments under the cap carry their bytes for `convert`.
pub fn attachments(path: &Path, ctx: &Ctx) -> Result<Vec<Picture>, FmtError> {
    let mut f = std::io::BufReader::new(std::fs::File::open(path)?);
    let len = f.get_ref().metadata()?.len();
    // EBML header.
    let (_, hsize) = read_elem(&mut f)?.ok_or_else(|| FmtError::Parse("empty".into()))?;
    f.seek(SeekFrom::Current(hsize as i64))?;
    let (id, ssize) = read_elem(&mut f)?.ok_or_else(|| FmtError::Parse("no segment".into()))?;
    if id != ID_SEGMENT {
        return Err(FmtError::Parse("no segment".into()));
    }
    let seg_end = if ssize == u64::MAX { len } else { (f.stream_position()? + ssize).min(len) };
    let mut out = Vec::new();
    let mut steps = 0u32;
    while f.stream_position()? < seg_end {
        steps += 1;
        if steps > 100_000 {
            break;
        }
        let Some((id, size)) = read_elem(&mut f)? else { break };
        if size == u64::MAX {
            // Unknown-size element (live stream cluster): nothing after it can be found without a full scan.
            break;
        }
        let start = f.stream_position()?;
        if id == ID_ATTACHMENTS {
            let end = start + size;
            while f.stream_position()? < end && out.len() < MAX_ATTACHMENTS {
                ctx.check_deadline()?;
                let Some((cid, csize)) = read_elem(&mut f)? else { break };
                let cstart = f.stream_position()?;
                if cid == ID_ATTACHED_FILE {
                    out.push(attached_file(&mut f, cstart + csize)?);
                }
                f.seek(SeekFrom::Start(cstart + csize))?;
            }
        } else if id == ID_CLUSTER && !out.is_empty() {
            // Attachments come before clusters in practice; one found already means we are done.
            break;
        }
        f.seek(SeekFrom::Start(start + size))?;
    }
    Ok(out)
}

fn attached_file<R: Read + Seek>(f: &mut R, end: u64) -> Result<Picture, FmtError> {
    let mut p = Picture { role: "attachment".into(), ..Picture::default() };
    let mut data_at: Option<(u64, u64)> = None;
    while f.stream_position()? < end {
        let Some((id, size)) = read_elem(f)? else { break };
        let at = f.stream_position()?;
        let small = |f: &mut R| -> std::io::Result<String> {
            let mut b = vec![0u8; size.min(4096) as usize];
            f.read_exact(&mut b)?;
            Ok(String::from_utf8_lossy(&b).trim_end_matches('\0').to_string())
        };
        match id {
            ID_FILE_NAME => p.name = Some(small(f)?),
            ID_FILE_MIME => p.mime = small(f)?,
            ID_FILE_DESC => p.description = Some(small(f)?),
            ID_FILE_DATA => data_at = Some((at, size)),
            _ => {}
        }
        f.seek(SeekFrom::Start(at + size))?;
    }
    if let Some((at, size)) = data_at {
        p.bytes = size;
        let name = p.name.clone().unwrap_or_default().to_ascii_lowercase();
        if p.mime.starts_with("image/") && name.starts_with("cover") {
            p.role = "front_cover".into();
        }
        p.at = Some(at);
    }
    Ok(p)
}
