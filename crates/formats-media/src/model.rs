//! What a probe finds in a media file, whichever parser found it.

use serde_json::{Map, Value, json};

use crate::sniff::Container;

/// One elementary stream.
#[derive(Clone, Debug, Default)]
pub struct Track {
    /// `audio` | `video` | `subtitle` | `data` | other.
    pub kind: String,
    /// Codec as the container names it (`A_OPUS`, `mp4a`, `WMA2`, FourCC, …).
    pub codec: String,
    /// Readable codec name when known.
    pub codec_name: Option<String>,
    pub id: Option<u64>,
    pub language: Option<String>,
    pub name: Option<String>,
    pub sample_rate: Option<u32>,
    pub channels: Option<u32>,
    pub bits_per_sample: Option<u32>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub fps: Option<f64>,
    pub duration_s: Option<f64>,
    pub frames: Option<u64>,
    pub bitrate_kbps: Option<f64>,
    pub default: Option<bool>,
    pub forced: Option<bool>,
}

/// A chapter mark.
#[derive(Clone, Debug)]
pub struct Chapter {
    pub start_s: f64,
    pub end_s: Option<f64>,
    pub title: String,
}

/// Embedded picture (cover art) or MKV attachment.
#[derive(Clone, Debug, Default)]
pub struct Picture {
    /// `front_cover`, `attachment`, …
    pub role: String,
    pub mime: String,
    pub description: Option<String>,
    pub name: Option<String>,
    pub bytes: u64,
    /// The picture's bytes when loaded (only image data under the cap).
    pub data: Option<Vec<u8>>,
    /// File offset of the bytes when they were not loaded (MKV attachments).
    pub at: Option<u64>,
}

/// Everything a probe found.
#[derive(Clone, Debug)]
pub struct MediaInfo {
    pub container: Container,
    pub duration_s: Option<f64>,
    pub bitrate_kbps: Option<f64>,
    pub tracks: Vec<Track>,
    pub tags: Vec<(String, String)>,
    pub chapters: Vec<Chapter>,
    pub pictures: Vec<Picture>,
    /// Parser notes (partial reads, unsupported pieces).
    pub notes: Vec<String>,
    /// Extra container fields (muxing app, ASF flags, AVI header).
    pub extra: Map<String, Value>,
}

impl MediaInfo {
    pub fn new(container: Container) -> Self {
        Self {
            container,
            duration_s: None,
            bitrate_kbps: None,
            tracks: Vec::new(),
            tags: Vec::new(),
            chapters: Vec::new(),
            pictures: Vec::new(),
            notes: Vec::new(),
            extra: Map::new(),
        }
    }

    /// Add a tag unless the same key (case-insensitive) is already present.
    pub fn tag(&mut self, key: impl Into<String>, value: impl Into<String>) {
        let (key, value) = (key.into(), value.into());
        let value = value.trim().to_string();
        if value.is_empty() || self.tags.iter().any(|(k, _)| k.eq_ignore_ascii_case(&key)) {
            return;
        }
        self.tags.push((key, value));
    }

    /// Whether WKWebView/Safari plays this inline, and why not when it does not.
    pub fn inline_playback(&self) -> (bool, &'static str) {
        let codecs: Vec<String> = self
            .tracks
            .iter()
            .map(|t| t.codec.to_ascii_lowercase())
            .collect();
        let has = |p: &str| codecs.iter().any(|c| c.contains(p));
        match self.container {
            Container::Aiff
            | Container::Aifc
            | Container::Wav
            | Container::Flac
            | Container::Mp3 => (true, "plays inline"),
            Container::Caf => (true, "plays inline (Core Audio)"),
            Container::Mp4 => {
                if has("opus") || has("ac-3") || has("ec-3") || has("ac3") {
                    (
                        false,
                        "MP4 with a codec WKWebView does not decode; metadata only",
                    )
                } else {
                    (true, "plays inline")
                }
            }
            Container::WebM => (
                true,
                "plays inline on recent macOS/iOS (VP8/VP9/AV1/Opus/Vorbis)",
            ),
            Container::Ogg => (
                false,
                "Ogg (Opus/Vorbis) is not reliably played by WKWebView; metadata only",
            ),
            Container::Matroska => (false, "Matroska is not played by WKWebView; metadata only"),
            Container::Avi => (
                false,
                "AVI is not played by WKWebView; metadata only (no decoder, no poster frame)",
            ),
            Container::Asf => (
                false,
                "Windows Media (ASF/WMA/WMV) is not played by WKWebView; metadata only",
            ),
        }
    }

    /// JSON summary capped at `max_rows` per list; returns whether anything was cut.
    pub fn to_json(&self, max_rows: usize, max_tag_chars: usize) -> (Value, bool) {
        let mut cut = false;
        let tracks: Vec<Value> = self.tracks.iter().take(max_rows).map(track_json).collect();
        cut |= self.tracks.len() > max_rows;
        let mut tags = Map::new();
        for (k, v) in self.tags.iter().take(max_rows) {
            let mut v = v.clone();
            if v.chars().count() > max_tag_chars {
                v = v.chars().take(max_tag_chars).collect::<String>() + "…";
                cut = true;
            }
            tags.insert(k.clone(), Value::String(v));
        }
        cut |= self.tags.len() > max_rows;
        let chapters: Vec<Value> = self
            .chapters
            .iter()
            .take(max_rows)
            .map(|c| json!({"start_s": round3(c.start_s), "end_s": c.end_s.map(round3), "title": c.title}))
            .collect();
        cut |= self.chapters.len() > max_rows;
        let pictures: Vec<Value> = self
            .pictures
            .iter()
            .take(max_rows)
            .enumerate()
            .map(|(i, p)| {
                let mut o = json!({"index": i, "role": p.role, "mime": p.mime, "bytes": p.bytes});
                if let Some(d) = &p.description {
                    o["description"] = json!(d);
                }
                if let Some(n) = &p.name {
                    o["name"] = json!(n);
                }
                o
            })
            .collect();
        cut |= self.pictures.len() > max_rows;
        let (inline, why) = self.inline_playback();
        let mut out = json!({
            "container": self.container.name(),
            "duration_s": self.duration_s.map(round3),
            "bitrate_kbps": self.bitrate_kbps.map(round1),
            "track_count": self.tracks.len(),
            "tracks": tracks,
            "tags": tags,
            "chapters": chapters,
            "pictures": pictures,
            "inline_playback": inline,
            "playback_note": why,
        });
        if !self.extra.is_empty() {
            out["container_fields"] = Value::Object(self.extra.clone());
        }
        if !self.notes.is_empty() {
            out["notes"] = json!(self.notes);
        }
        (out, cut)
    }
}

fn track_json(t: &Track) -> Value {
    let mut o = Map::new();
    o.insert("kind".into(), json!(t.kind));
    o.insert("codec".into(), json!(t.codec));
    let mut put = |k: &str, v: Option<Value>| {
        if let Some(v) = v {
            o.insert(k.into(), v);
        }
    };
    put("codec_name", t.codec_name.as_ref().map(|v| json!(v)));
    put("id", t.id.map(|v| json!(v)));
    put("language", t.language.as_ref().map(|v| json!(v)));
    put("name", t.name.as_ref().map(|v| json!(v)));
    put("sample_rate", t.sample_rate.map(|v| json!(v)));
    put("channels", t.channels.map(|v| json!(v)));
    put("bits_per_sample", t.bits_per_sample.map(|v| json!(v)));
    put("width", t.width.map(|v| json!(v)));
    put("height", t.height.map(|v| json!(v)));
    put("fps", t.fps.map(|v| json!(round3(v))));
    put("duration_s", t.duration_s.map(|v| json!(round3(v))));
    put("frames", t.frames.map(|v| json!(v)));
    put("bitrate_kbps", t.bitrate_kbps.map(|v| json!(round1(v))));
    put("default", t.default.map(|v| json!(v)));
    put("forced", t.forced.map(|v| json!(v)));
    Value::Object(o)
}

pub fn round3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

pub fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}
