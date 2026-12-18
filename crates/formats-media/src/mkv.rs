//! Matroska / WebM: tracks, chapters and tags through `matroska-demuxer`; attachments (cover art, fonts) by a small
//! streaming EBML walk that records offsets and never loads attachment data it is not asked for. Text subtitle
//! blocks are read by the same kind of walk, which skips audio/video block bodies without reading them.

use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;

use formats::{Ctx, FmtError, TextUnit};
use matroska_demuxer::{
    ContentCompAlgo, ContentEncAlgo, ContentEncodingValue, MatroskaFile, TrackType,
};

use crate::model::{Chapter, MediaInfo, Picture, Track};
use crate::sniff::Container;
use crate::subtitle::{fmt_ts, plain};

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
    let mkv = MatroskaFile::open(std::io::BufReader::new(file))
        .map_err(|e| FmtError::Parse(format!("matroska: {e}")))?;
    let seg = mkv.info();
    let scale_ns = seg.timestamp_scale().get() as f64;
    info.duration_s = seg.duration().map(|d| d * scale_ns / 1e9);
    if let Some(t) = seg.title() {
        info.tag("title", t);
    }
    info.extra
        .insert("doc_type".into(), mkv.ebml_header().doc_type().into());
    info.extra
        .insert("muxing_app".into(), seg.muxing_app().into());
    info.extra
        .insert("writing_app".into(), seg.writing_app().into());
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
            codec_name: t
                .codec_name()
                .map(str::to_string)
                .or_else(|| codec_name(t.codec_id()).map(str::to_string)),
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
                    title: a
                        .displays()
                        .first()
                        .map(|d| d.string().to_string())
                        .unwrap_or_default(),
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
    let mut v = if keep_marker {
        u64::from(first)
    } else {
        u64::from(first) & ((1u64 << (8 - len)) - 1)
    };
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
    let Some((id, _)) = read_vint(r, true)? else {
        return Ok(None);
    };
    let Some((size, _)) = read_vint(r, false)? else {
        return Ok(None);
    };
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
    let seg_end = if ssize == u64::MAX {
        len
    } else {
        (f.stream_position()? + ssize).min(len)
    };
    let mut out = Vec::new();
    let mut steps = 0u32;
    while f.stream_position()? < seg_end {
        steps += 1;
        if steps > 100_000 {
            break;
        }
        let Some((id, size)) = read_elem(&mut f)? else {
            break;
        };
        if size == u64::MAX {
            // Unknown-size element (live stream cluster): nothing after it can be found without a full scan.
            break;
        }
        let start = f.stream_position()?;
        if id == ID_ATTACHMENTS {
            let end = start + size;
            while f.stream_position()? < end && out.len() < MAX_ATTACHMENTS {
                ctx.check_deadline()?;
                let Some((cid, csize)) = read_elem(&mut f)? else {
                    break;
                };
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
    let mut p = Picture {
        role: "attachment".into(),
        ..Picture::default()
    };
    let mut data_at: Option<(u64, u64)> = None;
    while f.stream_position()? < end {
        let Some((id, size)) = read_elem(f)? else {
            break;
        };
        let at = f.stream_position()?;
        let small = |f: &mut R| -> std::io::Result<String> {
            let mut b = vec![0u8; size.min(4096) as usize];
            f.read_exact(&mut b)?;
            Ok(String::from_utf8_lossy(&b)
                .trim_end_matches('\0')
                .to_string())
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

const ID_TIMESTAMP: u64 = 0xE7;
const ID_SIMPLE_BLOCK: u64 = 0xA3;
const ID_BLOCK_GROUP: u64 = 0xA0;
const ID_BLOCK: u64 = 0xA1;
/// Largest subtitle block read; bigger ones are skipped.
const MAX_CUE_BYTES: u64 = 1 << 20;

/// A text subtitle track being collected.
struct TextTrack {
    number: u64,
    /// ASS/SSA blocks carry `ReadOrder,Layer,Style,Name,MarginL,MarginR,MarginV,Effect,Text`.
    ass: bool,
    /// Header-stripping compression: bytes removed from the front of every block.
    prefix: Vec<u8>,
    cues: Vec<TextUnit>,
}

/// Byte-counting reader, so the block walk skips forward inside its buffer and never asks the OS for its position.
struct Walk {
    f: BufReader<File>,
    pos: u64,
}

impl Read for Walk {
    fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
        let n = self.f.read(b)?;
        self.pos += n as u64;
        Ok(n)
    }
}

impl Walk {
    fn skip(&mut self, n: u64) -> std::io::Result<()> {
        self.f
            .seek_relative(i64::try_from(n).map_err(std::io::Error::other)?)?;
        self.pos += n;
        Ok(())
    }
}

/// Visible text of one subtitle block.
fn cue_text(data: &[u8], ass: bool) -> String {
    let s = String::from_utf8_lossy(data).replace("\r\n", "\n");
    let s = if ass {
        s.splitn(9, ',')
            .nth(8)
            .unwrap_or(&s)
            .replace("\\N", "\n")
            .replace("\\n", "\n")
            .replace("\\h", " ")
    } else {
        s
    };
    plain(&s).trim().to_string()
}

/// Text subtitle cues (`S_TEXT/UTF8`, `S_TEXT/ASS`/`SSA`, `S_TEXT/WEBVTT`) as `track N HH:MM:SS.mmm` units, grouped by
/// track in track order. No text tracks: empty.
pub fn text(path: &Path, ctx: &Ctx) -> Result<Vec<TextUnit>, FmtError> {
    let mkv = MatroskaFile::open(BufReader::new(File::open(path)?))
        .map_err(|e| FmtError::Parse(format!("matroska: {e}")))?;
    let scale_ns = mkv.info().timestamp_scale().get() as f64;
    let mut tracks = Vec::new();
    let mut encrypted = None;
    let mut unsupported = None;
    for t in mkv.tracks() {
        let ass = match t.codec_id() {
            "S_TEXT/UTF8" | "S_TEXT/ASCII" | "S_TEXT/WEBVTT" => false,
            "S_TEXT/ASS" | "S_TEXT/SSA" | "S_ASS" | "S_SSA" => true,
            _ => continue,
        };
        let number = t.track_number().get();
        let mut prefix = Vec::new();
        let mut readable = true;
        // Scope bit 1: the encoding applies to block contents.
        for e in t
            .content_encodings()
            .unwrap_or_default()
            .iter()
            .filter(|e| e.scope() & 1 != 0)
        {
            match e.encoding() {
                ContentEncodingValue::Encryption(c) if c.algo() == ContentEncAlgo::NotEncrypted => {
                }
                ContentEncodingValue::Encryption(_) => {
                    readable = false;
                    encrypted.get_or_insert(number);
                }
                ContentEncodingValue::Compression(c) if c.algo() == ContentCompAlgo::Stripping => {
                    prefix.extend_from_slice(c.settings().unwrap_or_default());
                }
                ContentEncodingValue::Compression(c) => {
                    readable = false;
                    unsupported.get_or_insert(format!(
                        "subtitle track {number} is {:?}-compressed",
                        c.algo()
                    ));
                }
                ContentEncodingValue::Unknown => {
                    readable = false;
                    unsupported.get_or_insert(format!(
                        "subtitle track {number} has an unknown content encoding"
                    ));
                }
            }
        }
        if readable {
            tracks.push(TextTrack {
                number,
                ass,
                prefix,
                cues: Vec::new(),
            });
        }
    }
    drop(mkv);
    if tracks.is_empty() {
        return match (encrypted, unsupported) {
            (Some(n), _) => Err(FmtError::Encrypted(format!(
                "Matroska subtitle track {n} is encrypted"
            ))),
            (None, Some(msg)) => Err(FmtError::Unsupported(msg)),
            (None, None) => Ok(Vec::new()),
        };
    }

    let file = File::open(path)?;
    let len = file.metadata()?.len();
    let mut w = Walk {
        f: BufReader::with_capacity(16 * 1024, file),
        pos: 0,
    };
    let (_, hsize) = read_elem(&mut w)?.ok_or_else(|| FmtError::Parse("empty".into()))?;
    w.skip(hsize)?;
    let (id, ssize) = read_elem(&mut w)?.ok_or_else(|| FmtError::Parse("no segment".into()))?;
    if id != ID_SEGMENT {
        return Err(FmtError::Parse("no segment".into()));
    }
    let seg_end = if ssize == u64::MAX {
        len
    } else {
        w.pos.saturating_add(ssize).min(len)
    };
    let mut cluster_ts = 0u64;
    let mut total = 0usize;
    // A flat walk: clusters and block groups are entered (their children follow), every other element is skipped by
    // size, so unknown-size (live) clusters need no bookkeeping. A damaged tail ends the walk with what was read.
    while w.pos < seg_end && total < ctx.max_text {
        ctx.check_deadline()?;
        let Ok(Some((id, size))) = read_elem(&mut w) else {
            break;
        };
        match id {
            ID_CLUSTER | ID_BLOCK_GROUP => {}
            _ if size == u64::MAX => break,
            ID_TIMESTAMP if size <= 8 => {
                let mut b = [0u8; 8];
                if w.read_exact(&mut b[8 - size as usize..]).is_err() {
                    break;
                }
                cluster_ts = u64::from_be_bytes(b);
            }
            ID_SIMPLE_BLOCK | ID_BLOCK => {
                let Ok(Some((number, n))) = read_vint(&mut w, false) else {
                    break;
                };
                let rest = size.saturating_sub(n as u64);
                let Some(t) = tracks
                    .iter_mut()
                    .find(|t| t.number == number)
                    .filter(|_| (3..=MAX_CUE_BYTES).contains(&rest))
                else {
                    if w.skip(rest).is_err() {
                        break;
                    }
                    continue;
                };
                let mut b = vec![0u8; rest as usize];
                if w.read_exact(&mut b).is_err() {
                    break;
                }
                // Lacing (flag bits 1-2) is never used for subtitle blocks; skip any laced one.
                if b[2] & 0x06 != 0 {
                    continue;
                }
                let at = (cluster_ts as i64 + i64::from(i16::from_be_bytes([b[0], b[1]]))).max(0);
                let text = if t.prefix.is_empty() {
                    cue_text(&b[3..], t.ass)
                } else {
                    cue_text(&[t.prefix.as_slice(), &b[3..]].concat(), t.ass)
                };
                if !text.is_empty() {
                    total += text.len();
                    let loc = format!(
                        "track {} {}",
                        t.number,
                        fmt_ts(at as f64 * scale_ns / 1e9, true)
                    );
                    t.cues.push(TextUnit::at(loc, text));
                }
            }
            _ => {
                if w.skip(size).is_err() {
                    break;
                }
            }
        }
    }
    Ok(tracks.into_iter().flat_map(|t| t.cues).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An EBML element with an 8-byte size.
    fn el(id: u32, body: &[u8]) -> Vec<u8> {
        let idb = id.to_be_bytes();
        let mut v = idb[idb.iter().position(|&b| b != 0).unwrap_or(3)..].to_vec();
        v.push(0x01);
        v.extend_from_slice(&(body.len() as u64).to_be_bytes()[1..]);
        v.extend_from_slice(body);
        v
    }

    fn uint(id: u32, n: u64) -> Vec<u8> {
        el(id, &n.to_be_bytes())
    }

    fn track(n: u64, kind: u64, codec: &str, extra: &[Vec<u8>]) -> Vec<u8> {
        el(
            0xAE,
            &[
                uint(0xD7, n),
                uint(0x73C5, n),
                uint(0x83, kind),
                el(0x86, codec.as_bytes()),
                extra.concat(),
            ]
            .concat(),
        )
    }

    fn block(id: u32, track: u8, rel: i16, data: &[u8]) -> Vec<u8> {
        el(
            id,
            &[&[0x80 | track][..], &rel.to_be_bytes(), &[0x80], data].concat(),
        )
    }

    /// EBML header + segment (Info at 1 ms ticks, `tracks`) + `clusters`; the last cluster has an unknown size.
    fn mkv(tracks: &[Vec<u8>], clusters: &[Vec<u8>]) -> tempfile::NamedTempFile {
        let header = el(
            0x1A45_DFA3,
            &[el(0x4282, b"matroska"), uint(0x4287, 4), uint(0x4285, 2)].concat(),
        );
        let info = el(
            0x1549_A966,
            &[
                uint(0x2A_D7B1, 1_000_000),
                el(0x4D80, b"t"),
                el(0x5741, b"t"),
            ]
            .concat(),
        );
        let mut body = [info, el(0x1654_AE6B, &tracks.concat())].concat();
        for (i, c) in clusters.iter().enumerate() {
            if i + 1 == clusters.len() {
                body.extend_from_slice(&[0x1F, 0x43, 0xB6, 0x75, 0xFF]);
                body.extend_from_slice(c);
            } else {
                body.extend(el(0x1F43_B675, c));
            }
        }
        let f = tempfile::Builder::new().suffix(".mkv").tempfile().unwrap();
        std::fs::write(f.path(), [header, el(0x1853_8067, &body)].concat()).unwrap();
        f
    }

    fn ctx() -> (tempfile::TempDir, Ctx) {
        let dir = tempfile::tempdir().unwrap();
        let ctx = Ctx::new(dir.path().join("out"), std::time::Duration::from_secs(60)).unwrap();
        (dir, ctx)
    }

    #[test]
    fn text_tracks_srt_ass_and_stripped_webvtt() {
        // Track 4 uses header stripping: "Ze" is removed from every block.
        let strip = el(
            0x6D80,
            &el(
                0x6240,
                &[
                    uint(0x5032, 1),
                    uint(0x5033, 0),
                    el(0x5034, &[uint(0x4254, 3), el(0x4255, b"Ze")].concat()),
                ]
                .concat(),
            ),
        );
        let f = mkv(
            &[
                track(1, 1, "V_MJPEG", &[]),
                track(2, 0x11, "S_TEXT/UTF8", &[]),
                track(3, 0x11, "S_TEXT/ASS", &[]),
                track(4, 0x11, "S_TEXT/WEBVTT", &[strip]),
            ],
            &[
                [
                    uint(0xE7, 1000),
                    block(0xA3, 1, 0, &[0xFF; 300]),
                    block(0xA3, 2, 500, b"<i>Hello</i> world"),
                    el(
                        0xA0,
                        &[
                            block(
                                0xA1,
                                3,
                                0,
                                b"0,0,Default,,0,0,0,,{\\i1}Second\\Nline, with comma",
                            ),
                            uint(0x9B, 900),
                        ]
                        .concat(),
                    ),
                ]
                .concat(),
                [
                    uint(0xE7, 62_000),
                    block(0xA3, 1, 0, &[0u8; 64]),
                    block(0xA3, 4, 500, b"bra crossing"),
                ]
                .concat(),
            ],
        );
        let (_d, ctx) = ctx();
        assert_eq!(
            text(f.path(), &ctx).unwrap(),
            vec![
                TextUnit::at("track 2 00:00:01.500", "Hello world"),
                TextUnit::at("track 3 00:00:01.000", "Second\nline, with comma"),
                TextUnit::at("track 4 00:01:02.500", "Zebra crossing"),
            ]
        );
    }

    #[test]
    fn no_text_tracks_is_empty() {
        let f = mkv(
            &[track(1, 1, "V_MJPEG", &[])],
            &[[uint(0xE7, 0), block(0xA3, 1, 0, b"x")].concat()],
        );
        let (_d, ctx) = ctx();
        assert!(text(f.path(), &ctx).unwrap().is_empty());
    }

    #[test]
    fn encrypted_text_track() {
        let enc = el(
            0x6D80,
            &el(
                0x6240,
                &[
                    uint(0x5032, 1),
                    uint(0x5033, 1),
                    el(0x5035, &uint(0x47E1, 5)),
                ]
                .concat(),
            ),
        );
        let f = mkv(
            &[track(1, 0x11, "S_TEXT/UTF8", &[enc])],
            &[[uint(0xE7, 0), block(0xA3, 1, 0, b"secret")].concat()],
        );
        let (_d, ctx) = ctx();
        assert!(matches!(text(f.path(), &ctx), Err(FmtError::Encrypted(_))));
    }

    #[test]
    fn ffmpeg_fixture_srt_track() {
        let (_d, ctx) = ctx();
        let path = Path::new(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/clip_subs.mkv"
        ));
        let u = text(path, &ctx).unwrap();
        assert_eq!(
            u.iter()
                .map(|u| u.loc.as_deref().unwrap_or(""))
                .collect::<Vec<_>>(),
            ["track 3 00:00:00.000", "track 3 00:00:00.500"]
        );
        assert_eq!(u[0].text, "Hello");
    }
}
