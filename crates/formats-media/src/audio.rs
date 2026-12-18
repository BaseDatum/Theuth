//! AIFF, CAF, MP4/M4B, Ogg, WAV, FLAC and MP3 through `symphonia` (tracks, chapters, tags, pictures, waveform) with
//! `lofty` filling in bitrates, durations and tags symphonia does not surface.

use std::path::Path;

use formats::{Ctx, FmtError};
use lofty::file::{AudioFile, TaggedFileExt};
use lofty::tag::ItemValue;
use symphonia::core::codecs::CodecParameters;
use symphonia::core::codecs::audio::well_known::*;
use symphonia::core::codecs::audio::{AudioCodecId, AudioDecoderOptions};
use symphonia::core::common::Limit;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, FormatReader};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::{ChapterGroup, ChapterGroupItem, MetadataOptions, RawValue, Visual};

use crate::model::{Chapter, MediaInfo, Picture, Track};
use crate::sniff::Container;

/// Largest picture kept in memory for `convert` (bigger ones are listed, not loaded).
pub const MAX_PICTURE_BYTES: usize = 16 * 1024 * 1024;

fn open_reader(path: &Path) -> Result<Box<dyn FormatReader>, FmtError> {
    let file = std::fs::File::open(path)?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    let ext = formats::ext_of(path);
    if !ext.is_empty() {
        hint.with_extension(&ext);
    }
    let meta = MetadataOptions::default()
        .limit_visual_bytes(Limit::Maximum(MAX_PICTURE_BYTES))
        .limit_tag_bytes(Limit::Maximum(1024 * 1024));
    symphonia::default::get_probe()
        .probe(&hint, mss, FormatOptions::default(), meta)
        .map_err(|e| FmtError::Parse(format!("media probe: {e}")))
}

/// Readable name of a symphonia audio codec id.
pub fn codec_name(id: AudioCodecId) -> String {
    let s = match id {
        CODEC_ID_AAC => "AAC",
        CODEC_ID_MP3 => "MPEG-1/2 Layer III (MP3)",
        CODEC_ID_MP2 => "MPEG Layer II",
        CODEC_ID_MP1 => "MPEG Layer I",
        CODEC_ID_VORBIS => "Vorbis",
        CODEC_ID_OPUS => "Opus",
        CODEC_ID_SPEEX => "Speex",
        CODEC_ID_FLAC => "FLAC",
        CODEC_ID_ALAC => "Apple Lossless (ALAC)",
        CODEC_ID_AC3 => "AC-3",
        CODEC_ID_EAC3 => "E-AC-3",
        CODEC_ID_WMA => "Windows Media Audio",
        CODEC_ID_PCM_ALAW => "PCM A-law",
        CODEC_ID_PCM_MULAW => "PCM µ-law",
        CODEC_ID_ADPCM_IMA_QT => "IMA ADPCM (QuickTime)",
        CODEC_ID_ADPCM_IMA_WAV => "IMA ADPCM",
        CODEC_ID_ADPCM_MS => "Microsoft ADPCM",
        CODEC_ID_PCM_F32BE | CODEC_ID_PCM_F32LE => "PCM float 32-bit",
        CODEC_ID_PCM_F64BE | CODEC_ID_PCM_F64LE => "PCM float 64-bit",
        CODEC_ID_PCM_S16BE | CODEC_ID_PCM_S16LE => "PCM signed 16-bit",
        CODEC_ID_PCM_S24BE | CODEC_ID_PCM_S24LE => "PCM signed 24-bit",
        CODEC_ID_PCM_S32BE | CODEC_ID_PCM_S32LE => "PCM signed 32-bit",
        CODEC_ID_PCM_S8 => "PCM signed 8-bit",
        CODEC_ID_PCM_U8 => "PCM unsigned 8-bit",
        _ => return format!("codec {id}"),
    };
    s.to_string()
}

fn raw_to_string(v: &RawValue) -> Option<String> {
    Some(match v {
        RawValue::Binary(b) => format!("<{} bytes binary>", b.len()),
        RawValue::Boolean(b) => b.to_string(),
        RawValue::Flag => "true".into(),
        RawValue::Float(f) => f.to_string(),
        RawValue::SignedInt(i) => i.to_string(),
        RawValue::UnsignedInt(i) => i.to_string(),
        RawValue::String(s) => s.to_string(),
        RawValue::StringList(l) => l.join("; "),
        _ => return None,
    })
}

fn visual_picture(v: &Visual) -> Picture {
    let role = v
        .usage
        .map(|u| snake(&format!("{u:?}")))
        .unwrap_or_else(|| "picture".into());
    Picture {
        role,
        mime: v
            .media_type
            .clone()
            .unwrap_or_else(|| sniff_image_mime(&v.data).into()),
        description: None,
        name: None,
        bytes: v.data.len() as u64,
        data: Some(v.data.to_vec()),
        at: None,
    }
}

/// `FrontCover` → `front_cover`.
pub fn snake(s: &str) -> String {
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if c.is_ascii_uppercase() && i > 0 {
            out.push('_');
        }
        out.push(c.to_ascii_lowercase());
    }
    out
}

/// MIME type of an image from its magic bytes.
pub fn sniff_image_mime(d: &[u8]) -> &'static str {
    if d.starts_with(&[0xFF, 0xD8, 0xFF]) {
        "image/jpeg"
    } else if d.starts_with(b"\x89PNG") {
        "image/png"
    } else if d.starts_with(b"GIF8") {
        "image/gif"
    } else if d.len() > 12 && &d[0..4] == b"RIFF" && &d[8..12] == b"WEBP" {
        "image/webp"
    } else if d.starts_with(b"BM") {
        "image/bmp"
    } else {
        "application/octet-stream"
    }
}

fn flatten_chapters(g: &ChapterGroup, out: &mut Vec<Chapter>, depth: usize) {
    if depth > 8 {
        return;
    }
    for item in &g.items {
        match item {
            ChapterGroupItem::Group(sub) => flatten_chapters(sub, out, depth + 1),
            ChapterGroupItem::Chapter(c) => {
                let title = c
                    .tags
                    .iter()
                    .find_map(|t| {
                        raw_to_string(&t.raw.value).filter(|_| {
                            t.raw.key.to_ascii_lowercase().contains("title")
                                || t.raw.key.to_ascii_lowercase().contains("name")
                        })
                    })
                    .or_else(|| c.tags.first().and_then(|t| raw_to_string(&t.raw.value)))
                    .unwrap_or_default();
                out.push(Chapter {
                    start_s: c.start_time.as_nanos() as f64 / 1e9,
                    end_s: c.end_time.map(|t| t.as_nanos() as f64 / 1e9),
                    title,
                });
            }
        }
    }
}

/// Probe an audio-first container.
pub fn probe(path: &Path, container: Container, ctx: &Ctx) -> Result<MediaInfo, FmtError> {
    let mut info = MediaInfo::new(container);
    match open_reader(path) {
        Ok(mut reader) => {
            for t in reader.tracks() {
                let mut tr = Track {
                    id: Some(u64::from(t.id)),
                    language: t.language.clone(),
                    ..Track::default()
                };
                let secs = |n: u64| {
                    t.time_base
                        .and_then(|tb| {
                            tb.calc_time(symphonia::core::units::Timestamp::new(n as i64))
                        })
                        .map(|x| x.as_nanos() as f64 / 1e9)
                };
                match &t.codec_params {
                    Some(CodecParameters::Audio(p)) => {
                        tr.kind = "audio".into();
                        tr.codec = codec_name(p.codec);
                        tr.sample_rate = p.sample_rate;
                        tr.channels = p
                            .channels
                            .as_ref()
                            .map(|c| c.count() as u32)
                            .filter(|&c| c > 0);
                        tr.bits_per_sample = p.bits_per_sample;
                        tr.frames = t.num_frames;
                        tr.duration_s = match (t.num_frames, p.sample_rate) {
                            (Some(n), Some(sr)) if sr > 0 => Some(n as f64 / f64::from(sr)),
                            (Some(n), _) => secs(n),
                            _ => None,
                        };
                    }
                    Some(CodecParameters::Video(p)) => {
                        tr.kind = "video".into();
                        tr.codec = format!("{}", p.codec);
                        tr.width = p.width.map(u32::from);
                        tr.height = p.height.map(u32::from);
                    }
                    Some(CodecParameters::Subtitle(p)) => {
                        tr.kind = "subtitle".into();
                        tr.codec = format!("{}", p.codec);
                    }
                    _ => {
                        tr.kind = "data".into();
                        tr.codec = "unknown".into();
                    }
                }
                if tr.duration_s.is_none() {
                    tr.duration_s = t.duration.and_then(|d| secs(d.get()));
                }
                info.tracks.push(tr);
            }
            if let Some(ch) = reader.chapters() {
                flatten_chapters(ch, &mut info.chapters, 0);
            }
            let mut meta = reader.metadata();
            let rev = meta.skip_to_latest().cloned();
            if let Some(rev) = rev {
                for t in &rev.media.tags {
                    if let Some(v) = raw_to_string(&t.raw.value) {
                        let key = t
                            .std
                            .as_ref()
                            .map(|s| std_key(&format!("{s:?}")))
                            .unwrap_or_else(|| t.raw.key.clone());
                        info.tag(key, v);
                    }
                }
                for v in &rev.media.visuals {
                    info.pictures.push(visual_picture(v));
                }
            }
            info.extra
                .insert("demuxer".into(), reader.format_info().long_name.into());
        }
        Err(e) => info.notes.push(format!("symphonia: {e}")),
    }
    ctx.check_deadline()?;
    if container == Container::Mp4 && info.chapters.is_empty() {
        info.chapters = crate::mp4::chapters(path);
    }
    lofty_fill(path, &mut info);
    if info.duration_s.is_none() {
        info.duration_s = info
            .tracks
            .iter()
            .filter_map(|t| t.duration_s)
            .fold(None, |a: Option<f64>, d| Some(a.map_or(d, |a| a.max(d))));
    }
    if info.bitrate_kbps.is_none()
        && let (Some(d), Ok(m)) = (info.duration_s, std::fs::metadata(path))
        && d > 0.0
    {
        info.bitrate_kbps = Some(m.len() as f64 * 8.0 / d / 1000.0);
    }
    if info.tracks.is_empty() && info.tags.is_empty() {
        return Err(FmtError::Parse(format!(
            "no tracks found in this {} file",
            container.name()
        )));
    }
    Ok(info)
}

/// `Album(Arc("x"))` → `album`.
fn std_key(debug: &str) -> String {
    snake(debug.split('(').next().unwrap_or(debug))
}

/// Durations, bitrates, tags and pictures from lofty (AIFF, MP4, Ogg, WAV, FLAC, MP3; not CAF/ASF/MKV).
fn lofty_fill(path: &Path, info: &mut MediaInfo) {
    let Ok(probe) = lofty::probe::Probe::open(path).and_then(|p| Ok(p.guess_file_type()?)) else {
        return;
    };
    let Ok(tf) = probe.read() else { return };
    let props = tf.properties();
    let d = props.duration().as_secs_f64();
    if d > 0.0 {
        info.duration_s = Some(d);
    }
    if let Some(b) = props.overall_bitrate().filter(|&b| b > 0) {
        info.bitrate_kbps = Some(f64::from(b));
    }
    if let Some(t) = info.tracks.iter_mut().find(|t| t.kind == "audio") {
        if t.bitrate_kbps.is_none() {
            t.bitrate_kbps = props.audio_bitrate().filter(|&b| b > 0).map(f64::from);
        }
        if t.bits_per_sample.is_none() {
            t.bits_per_sample = props.bit_depth().map(u32::from);
        }
        if t.duration_s.is_none() && d > 0.0 {
            t.duration_s = Some(d);
        }
    }
    let had_pictures = !info.pictures.is_empty();
    for tag in tf.tags() {
        for item in tag.items() {
            let key = snake(&format!("{:?}", item.key()));
            let value = match item.value() {
                ItemValue::Text(s) | ItemValue::Locator(s) => s.clone(),
                ItemValue::Binary(b) => format!("<{} bytes binary>", b.len()),
            };
            info.tag(key, value);
        }
        if !had_pictures {
            for p in tag.pictures() {
                let data = p.data();
                info.pictures.push(Picture {
                    role: snake(&format!("{:?}", p.pic_type())),
                    mime: p
                        .mime_type()
                        .map(|m| m.as_str().to_string())
                        .unwrap_or_else(|| sniff_image_mime(data).into()),
                    description: p
                        .description()
                        .map(str::to_string)
                        .filter(|s| !s.is_empty()),
                    name: None,
                    bytes: data.len() as u64,
                    data: (data.len() <= MAX_PICTURE_BYTES).then(|| data.to_vec()),
                    at: None,
                });
            }
        }
    }
}

/// Peaks of the first decodable audio track: `buckets` `[min, max]` pairs over the decoded span, plus seconds
/// decoded. Stops at `max_seconds` or the deadline.
pub fn waveform(
    path: &Path,
    buckets: usize,
    max_seconds: f64,
    ctx: &Ctx,
) -> Result<(Vec<[f32; 2]>, f64, u32), FmtError> {
    let mut reader = open_reader(path)?;
    let (track_id, params) = reader
        .tracks()
        .iter()
        .find_map(|t| match &t.codec_params {
            Some(CodecParameters::Audio(p)) => Some((t.id, p.clone())),
            _ => None,
        })
        .ok_or_else(|| FmtError::Unsupported("no audio track".into()))?;
    let mut dec = symphonia::default::get_codecs()
        .make_audio_decoder(&params, &AudioDecoderOptions::default())
        .map_err(|e| {
            FmtError::Unsupported(format!("no decoder for {}: {e}", codec_name(params.codec)))
        })?;
    // Fine buckets at 200/s, folded to `buckets` at the end.
    const FINE_PER_S: f64 = 200.0;
    let mut fine: Vec<[f32; 2]> = Vec::new();
    let mut cur: Option<[f32; 2]> = None;
    let mut in_bucket = 0usize;
    let mut frames: u64 = 0;
    let mut rate = params.sample_rate.unwrap_or(0);
    let mut buf: Vec<f32> = Vec::new();
    let mut n_packets = 0u32;
    while let Ok(Some(packet)) = reader.next_packet() {
        n_packets += 1;
        if n_packets.is_multiple_of(64) {
            ctx.check_deadline()?;
        }
        if packet.track_id != track_id {
            continue;
        }
        let decoded = match dec.decode(&packet) {
            Ok(a) => a,
            Err(symphonia::core::errors::Error::DecodeError(_)) => continue,
            Err(_) => break,
        };
        let ch = decoded.spec().channels().count().max(1);
        if rate == 0 {
            rate = decoded.spec().rate();
        }
        let per_bucket = ((f64::from(rate.max(1)) / FINE_PER_S) as usize).max(1);
        decoded.copy_to_vec_interleaved(&mut buf);
        for frame in buf.chunks(ch) {
            let s = (frame.iter().sum::<f32>() / ch as f32).clamp(-1.0, 1.0);
            let c = cur.get_or_insert([s, s]);
            c[0] = c[0].min(s);
            c[1] = c[1].max(s);
            in_bucket += 1;
            frames += 1;
            if in_bucket >= per_bucket {
                fine.push(cur.take().unwrap_or([0.0, 0.0]));
                in_bucket = 0;
            }
        }
        if rate > 0 && frames as f64 / f64::from(rate) >= max_seconds {
            break;
        }
    }
    if let Some(c) = cur {
        fine.push(c);
    }
    if fine.is_empty() {
        return Err(FmtError::Parse("no audio decoded".into()));
    }
    let buckets = buckets.clamp(1, fine.len());
    let out = (0..buckets)
        .map(|i| {
            let a = i * fine.len() / buckets;
            let b = ((i + 1) * fine.len() / buckets).max(a + 1);
            fine[a..b].iter().fold([1.0f32, -1.0f32], |acc, p| {
                [acc[0].min(p[0]), acc[1].max(p[1])]
            })
        })
        .collect();
    let secs = if rate > 0 {
        frames as f64 / f64::from(rate)
    } else {
        0.0
    };
    Ok((out, secs, rate))
}
