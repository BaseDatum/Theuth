//! Backend-neutral outbound media routing and conversion for WhatsApp.
//!
//! Sits ahead of [`crate::transport::WhatsAppTransport`] so both
//! `whatsapp-rust` and a future `whatsmeow` backend upload the exact same
//! WhatsApp-native bytes and metadata:
//!
//! - **Voice replies & voice notes (`OutboundIntent::VoiceNote`):** RFC 7845
//!   Ogg/Opus (`audio/ogg; codecs=opus`, 48 kHz mono, 20 ms frames, exact
//!   granule & pre-skip), `voice_note = true`, `duration_secs`, and a 64-byte
//!   amplitude waveform (`0..=100`).
//! - **Other audio files (`OutboundIntent::File`):** sent as `Document` with
//!   original filename and MIME.
//! - **Images:** `image/jpeg` and `image/png` pass through as `Image`;
//!   `image/webp` and `image/gif` decode via the workspace `image` crate and
//!   re-encode to PNG as `Image`; unsupported raster/vector formats (HEIC,
//!   SVG, TIFF, BMP, etc.) go as `Document` with original filename and MIME.
//! - **Video:** `video/mp4` goes as `Video`; all other video formats go as
//!   `Document`.
//! - **Other files:** `Document` with original filename and MIME.

use std::io::Cursor;

use image::ImageFormat;

use crate::transport::{MediaAttachment, MediaKind};

/// Canonical WhatsApp PTT voice-note MIME type.
pub const OGG_OPUS_MIME: &str = "audio/ogg; codecs=opus";

/// How an outbound media payload should be treated by WhatsApp routing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum OutboundIntent {
    /// Regular attachment (`message_user` file, artifact, rendered picture):
    /// audio files go as `Document` with original filename and MIME.
    #[default]
    File,
    /// Push-to-talk voice note: audio is decoded (via `symphonia`/`opus`),
    /// resampled to 48 kHz, and encoded to RFC 7845 Ogg/Opus with duration and
    /// 64-byte waveform.
    VoiceNote,
}

/// Converts a synthesized [`voice::Clip`] (expected to be
/// [`voice::ClipFormat::OggOpus`]) into a PTT voice-note [`MediaAttachment`].
///
/// If a caller somehow hands in a non-Opus clip (e.g. MP3), it falls back to
/// [`prepare_outbound`] with [`OutboundIntent::VoiceNote`] so WhatsApp still
/// receives valid Ogg/Opus.
#[must_use]
pub fn from_voice_clip(clip: voice::Clip) -> MediaAttachment {
    if clip.mime == OGG_OPUS_MIME {
        let duration_secs =
            u32::try_from(clip.duration_ms.div_ceil(1000).max(1)).unwrap_or(u32::MAX);
        return MediaAttachment {
            kind: MediaKind::Audio,
            mime: OGG_OPUS_MIME.to_owned(),
            bytes: clip.bytes,
            file_name: None,
            caption: None,
            voice_note: true,
            duration_secs: Some(duration_secs),
            waveform: clip.waveform,
            reply_to: None,
        };
    }
    prepare_outbound(
        &clip.bytes,
        clip.mime,
        None,
        None,
        OutboundIntent::VoiceNote,
    )
}

/// Converts and routes an arbitrary outbound payload to a WhatsApp-native
/// [`MediaAttachment`]. Never relies on the receiving phone to cope with
/// non-native formats.
#[must_use]
pub fn prepare_outbound(
    bytes: &[u8],
    declared_mime: &str,
    file_name: Option<&str>,
    caption: Option<&str>,
    intent: OutboundIntent,
) -> MediaAttachment {
    let base = normalize_mime(declared_mime, bytes);
    let doc_mime = if declared_mime.trim().is_empty() {
        base.clone()
    } else {
        declared_mime.trim().to_owned()
    };

    if base.starts_with("audio/") {
        if intent == OutboundIntent::VoiceNote {
            let ext = audio_extension(&base, file_name);
            match transcode_voice_note(bytes, ext) {
                Ok(att) => return att,
                Err(e) => {
                    tracing::warn!(
                        mime = %declared_mime,
                        ext,
                        error = %e,
                        "whatsapp: voice-note transcode failed; falling back to document"
                    );
                }
            }
        }
        return document_attachment(bytes, doc_mime, file_name, caption);
    }

    if base.starts_with("image/") {
        return match base.as_str() {
            "image/jpeg" | "image/jpg" => MediaAttachment {
                kind: MediaKind::Image,
                mime: "image/jpeg".to_owned(),
                bytes: bytes.to_vec(),
                file_name: None,
                caption: caption.map(str::to_owned),
                voice_note: false,
                duration_secs: None,
                waveform: None,
                reply_to: None,
            },
            "image/png" => MediaAttachment {
                kind: MediaKind::Image,
                mime: "image/png".to_owned(),
                bytes: bytes.to_vec(),
                file_name: None,
                caption: caption.map(str::to_owned),
                voice_note: false,
                duration_secs: None,
                waveform: None,
                reply_to: None,
            },
            "image/webp" => match transcode_image_to_png(bytes, ImageFormat::WebP) {
                Ok(png) => image_png_attachment(png, caption),
                Err(e) => {
                    tracing::warn!(error = %e, "whatsapp: webp decode failed; falling back to document");
                    document_attachment(bytes, doc_mime, file_name, caption)
                }
            },
            "image/gif" => match transcode_image_to_png(bytes, ImageFormat::Gif) {
                Ok(png) => image_png_attachment(png, caption),
                Err(e) => {
                    tracing::warn!(error = %e, "whatsapp: gif decode failed; falling back to document");
                    document_attachment(bytes, doc_mime, file_name, caption)
                }
            },
            _ => document_attachment(bytes, doc_mime, file_name, caption),
        };
    }

    if base.starts_with("video/") {
        if base == "video/mp4" {
            return MediaAttachment {
                kind: MediaKind::Video,
                mime: "video/mp4".to_owned(),
                bytes: bytes.to_vec(),
                file_name: None,
                caption: caption.map(str::to_owned),
                voice_note: false,
                duration_secs: None,
                waveform: None,
                reply_to: None,
            };
        }
        return document_attachment(bytes, doc_mime, file_name, caption);
    }

    document_attachment(bytes, doc_mime, file_name, caption)
}

fn image_png_attachment(png: Vec<u8>, caption: Option<&str>) -> MediaAttachment {
    MediaAttachment {
        kind: MediaKind::Image,
        mime: "image/png".to_owned(),
        bytes: png,
        file_name: None,
        caption: caption.map(str::to_owned),
        voice_note: false,
        duration_secs: None,
        waveform: None,
        reply_to: None,
    }
}

fn document_attachment(
    bytes: &[u8],
    mime: String,
    file_name: Option<&str>,
    caption: Option<&str>,
) -> MediaAttachment {
    MediaAttachment {
        kind: MediaKind::Document,
        mime,
        bytes: bytes.to_vec(),
        file_name: file_name.map(str::to_owned),
        caption: caption.map(str::to_owned),
        voice_note: false,
        duration_secs: None,
        waveform: None,
        reply_to: None,
    }
}

fn transcode_image_to_png(bytes: &[u8], format: ImageFormat) -> anyhow::Result<Vec<u8>> {
    let img = image::load_from_memory_with_format(bytes, format)?;
    let mut out = Vec::new();
    img.write_to(&mut Cursor::new(&mut out), ImageFormat::Png)?;
    Ok(out)
}

fn transcode_voice_note(bytes: &[u8], ext: &str) -> anyhow::Result<MediaAttachment> {
    let (pcm, rate) = voice::decode(bytes.to_vec(), ext)?;
    let duration_ms = pcm.len() as u64 * 1000 / u64::from(rate);
    let duration_secs = u32::try_from(duration_ms.div_ceil(1000).max(1)).unwrap_or(u32::MAX);
    let wf = voice::waveform(&pcm);
    let ogg = voice::ogg_opus(&pcm, rate)?;
    Ok(MediaAttachment {
        kind: MediaKind::Audio,
        mime: OGG_OPUS_MIME.to_owned(),
        bytes: ogg,
        file_name: None,
        caption: None,
        voice_note: true,
        duration_secs: Some(duration_secs),
        waveform: Some(wf),
        reply_to: None,
    })
}

fn normalize_mime(declared: &str, bytes: &[u8]) -> String {
    let base = declared
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let generic = matches!(
        base.as_str(),
        "" | "application/octet-stream" | "binary/octet-stream" | "application/binary"
    );
    if !generic {
        return base;
    }
    chat_common::sniff(bytes)
        .unwrap_or(if base.is_empty() {
            "application/octet-stream"
        } else {
            base.as_str()
        })
        .to_owned()
}

fn audio_extension<'a>(base_mime: &str, file_name: Option<&'a str>) -> &'a str {
    if let Some(ext) = file_name
        .and_then(|n| n.rsplit_once('.'))
        .map(|(_, e)| e)
        .filter(|e| !e.is_empty() && e.len() <= 8)
    {
        return ext;
    }
    match base_mime {
        "audio/mpeg" | "audio/mp3" => "mp3",
        "audio/wav" | "audio/x-wav" | "audio/wave" => "wav",
        "audio/ogg" | "audio/opus" => "ogg",
        "audio/mp4" | "audio/m4a" | "audio/x-m4a" => "m4a",
        "audio/aac" => "aac",
        "audio/webm" => "webm",
        _ => "ogg",
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use image::{ImageFormat, Rgba, RgbaImage};
    use ogg::PacketReader;

    use super::*;

    fn tiny_rgba() -> RgbaImage {
        let mut img = RgbaImage::new(4, 4);
        for (x, y, px) in img.enumerate_pixels_mut() {
            *px = Rgba([(x * 60) as u8, (y * 60) as u8, 200, 255]);
        }
        img
    }

    fn encode_image(format: ImageFormat) -> Vec<u8> {
        let mut buf = Vec::new();
        if format == ImageFormat::Jpeg {
            image::DynamicImage::ImageRgba8(tiny_rgba())
                .into_rgb8()
                .write_to(&mut Cursor::new(&mut buf), format)
                .unwrap();
        } else {
            tiny_rgba()
                .write_to(&mut Cursor::new(&mut buf), format)
                .unwrap();
        }
        buf
    }

    fn wav_tone(rate: u32, samples: usize) -> Vec<u8> {
        let data = (samples * 2) as u32;
        let mut w = Vec::with_capacity(44 + data as usize);
        w.extend_from_slice(b"RIFF");
        w.extend_from_slice(&(36 + data).to_le_bytes());
        w.extend_from_slice(b"WAVEfmt ");
        w.extend_from_slice(&16u32.to_le_bytes());
        w.extend_from_slice(&1u16.to_le_bytes()); // PCM
        w.extend_from_slice(&1u16.to_le_bytes()); // mono
        w.extend_from_slice(&rate.to_le_bytes());
        w.extend_from_slice(&(rate * 2).to_le_bytes());
        w.extend_from_slice(&2u16.to_le_bytes());
        w.extend_from_slice(&16u16.to_le_bytes());
        w.extend_from_slice(b"data");
        w.extend_from_slice(&data.to_le_bytes());
        for i in 0..samples {
            let s = (i as f32 * 440.0 * std::f32::consts::TAU / rate as f32).sin();
            w.extend_from_slice(&((s * 20_000.0) as i16).to_le_bytes());
        }
        w
    }

    #[test]
    fn jpeg_and_png_pass_through_as_image() {
        let png = encode_image(ImageFormat::Png);
        let out = prepare_outbound(
            &png,
            "image/png",
            Some("shot.png"),
            Some("hi"),
            OutboundIntent::File,
        );
        assert_eq!(out.kind, MediaKind::Image);
        assert_eq!(out.mime, "image/png");
        assert_eq!(out.bytes, png);
        assert_eq!(out.caption.as_deref(), Some("hi"));

        let jpg = encode_image(ImageFormat::Jpeg);
        let out = prepare_outbound(
            &jpg,
            "image/jpeg",
            Some("photo.jpg"),
            None,
            OutboundIntent::File,
        );
        assert_eq!(out.kind, MediaKind::Image);
        assert_eq!(out.mime, "image/jpeg");
        assert_eq!(out.bytes, jpg);
    }

    #[test]
    fn webp_and_gif_transcode_to_png_image() {
        for (fmt, mime, name) in [
            (ImageFormat::WebP, "image/webp", "sticker.webp"),
            (ImageFormat::Gif, "image/gif", "anim.gif"),
        ] {
            let raw = encode_image(fmt);
            let out = prepare_outbound(&raw, mime, Some(name), Some("cap"), OutboundIntent::File);
            assert_eq!(out.kind, MediaKind::Image, "{mime}");
            assert_eq!(out.mime, "image/png", "{mime}");
            assert_eq!(
                &out.bytes[..8],
                b"\x89PNG\r\n\x1a\n",
                "{mime} must produce PNG"
            );
            assert_eq!(out.caption.as_deref(), Some("cap"));
            // Decodes back as valid PNG of the original 4×4 dimensions.
            let decoded =
                image::load_from_memory_with_format(&out.bytes, ImageFormat::Png).unwrap();
            assert_eq!((decoded.width(), decoded.height()), (4, 4));
        }
    }

    #[test]
    fn unsupported_images_and_corrupt_webp_fall_back_to_document() {
        let heic = prepare_outbound(
            b"ftypheic...",
            "image/heic",
            Some("IMG_1.heic"),
            None,
            OutboundIntent::File,
        );
        assert_eq!(heic.kind, MediaKind::Document);
        assert_eq!(heic.mime, "image/heic");
        assert_eq!(heic.file_name.as_deref(), Some("IMG_1.heic"));

        let svg = prepare_outbound(
            b"<svg/>",
            "image/svg+xml",
            Some("logo.svg"),
            None,
            OutboundIntent::File,
        );
        assert_eq!(svg.kind, MediaKind::Document);
        assert_eq!(svg.mime, "image/svg+xml");
        assert_eq!(svg.file_name.as_deref(), Some("logo.svg"));

        let bad_webp = prepare_outbound(
            b"not-a-webp",
            "image/webp",
            Some("broken.webp"),
            None,
            OutboundIntent::File,
        );
        assert_eq!(bad_webp.kind, MediaKind::Document);
        assert_eq!(bad_webp.mime, "image/webp");
        assert_eq!(bad_webp.file_name.as_deref(), Some("broken.webp"));
    }

    #[test]
    fn video_mp4_is_video_and_other_videos_are_documents() {
        let mp4 = prepare_outbound(
            b"mp4-bytes",
            "video/mp4",
            Some("clip.mp4"),
            Some("demo"),
            OutboundIntent::File,
        );
        assert_eq!(mp4.kind, MediaKind::Video);
        assert_eq!(mp4.mime, "video/mp4");
        assert_eq!(mp4.caption.as_deref(), Some("demo"));

        let mov = prepare_outbound(
            b"mov-bytes",
            "video/quicktime",
            Some("clip.mov"),
            None,
            OutboundIntent::File,
        );
        assert_eq!(mov.kind, MediaKind::Document);
        assert_eq!(mov.mime, "video/quicktime");
        assert_eq!(mov.file_name.as_deref(), Some("clip.mov"));

        let webm = prepare_outbound(
            b"webm-bytes",
            "video/webm",
            Some("clip.webm"),
            None,
            OutboundIntent::File,
        );
        assert_eq!(webm.kind, MediaKind::Document);
        assert_eq!(webm.mime, "video/webm");
    }

    #[test]
    fn audio_file_goes_as_document_while_voice_note_transcodes_to_ogg_opus() {
        let wav = wav_tone(24_000, 24_000);

        // Regular audio file -> Document with original filename & MIME.
        let as_file = prepare_outbound(
            &wav,
            "audio/wav",
            Some("recording.wav"),
            None,
            OutboundIntent::File,
        );
        assert_eq!(as_file.kind, MediaKind::Document);
        assert_eq!(as_file.mime, "audio/wav");
        assert_eq!(as_file.file_name.as_deref(), Some("recording.wav"));
        assert!(!as_file.voice_note);
        assert!(as_file.waveform.is_none());

        // Voice note -> decoded with symphonia, resampled to 48 kHz, encoded to RFC 7845 Ogg/Opus.
        let as_ptt = prepare_outbound(
            &wav,
            "audio/wav",
            Some("note.wav"),
            None,
            OutboundIntent::VoiceNote,
        );
        assert_eq!(as_ptt.kind, MediaKind::Audio);
        assert_eq!(as_ptt.mime, OGG_OPUS_MIME);
        assert!(as_ptt.voice_note);
        assert_eq!(as_ptt.duration_secs, Some(1));
        let wf = as_ptt.waveform.as_ref().expect("64-byte waveform");
        assert_eq!(wf.len(), 64);
        assert!(wf.iter().all(|&b| b <= 100));
        assert!(wf.iter().any(|&b| b > 0));

        // Verify valid RFC 7845 Ogg/Opus container with OpusHead + OpusTags + sane granule.
        let mut reader = PacketReader::new(Cursor::new(as_ptt.bytes));
        let head = reader.read_packet_expected().unwrap();
        assert_eq!(&head.data[..8], b"OpusHead");
        let pre_skip = u16::from_le_bytes([head.data[10], head.data[11]]);
        let tags = reader.read_packet_expected().unwrap();
        assert_eq!(&tags.data[..8], b"OpusTags");
        let mut last = None;
        while let Some(p) = reader.read_packet().unwrap() {
            last = Some(p);
        }
        let eos = last.expect("opus packets");
        assert!(eos.last_in_stream());
        let played = eos.absgp_page().saturating_sub(u64::from(pre_skip));
        assert!((46_000..=50_000).contains(&played), "played={played}");
    }

    #[test]
    fn from_voice_clip_preserves_ogg_opus_ptt_metadata() {
        let pcm: Vec<f32> = (0..24_000)
            .map(|i| (i as f32 * 440.0 * std::f32::consts::TAU / 24_000.0).sin() * 0.5)
            .collect();
        let ogg = voice::ogg_opus(&pcm, 24_000).unwrap();
        let wf = voice::waveform(&pcm);
        let clip = voice::Clip {
            bytes: ogg.clone(),
            mime: OGG_OPUS_MIME,
            duration_ms: 2_300,
            waveform: Some(wf.clone()),
        };
        let att = from_voice_clip(clip);
        assert_eq!(att.kind, MediaKind::Audio);
        assert_eq!(att.mime, OGG_OPUS_MIME);
        assert_eq!(att.bytes, ogg);
        assert!(att.voice_note);
        assert_eq!(att.duration_secs, Some(3));
        assert_eq!(att.waveform, Some(wf));
    }

    #[test]
    fn generic_files_go_as_documents_with_filename_and_mime() {
        let pdf = prepare_outbound(
            b"%PDF-1.7",
            "application/pdf",
            Some("report.pdf"),
            Some("Q4"),
            OutboundIntent::File,
        );
        assert_eq!(pdf.kind, MediaKind::Document);
        assert_eq!(pdf.mime, "application/pdf");
        assert_eq!(pdf.file_name.as_deref(), Some("report.pdf"));
        assert_eq!(pdf.caption.as_deref(), Some("Q4"));
    }
}
