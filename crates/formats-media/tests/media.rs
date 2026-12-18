//! Fixture tests: every container in tests/fixtures (generated with ffmpeg from synthetic sine/test-pattern
//! sources, see SOURCES.md), MIDI written with midly, subtitles written here.

use std::path::{Path, PathBuf};
use std::time::Duration;

use formats::{Ctx, Format, Registry};
use serde_json::{Value, json};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn registry() -> Registry {
    let mut r = Registry::new();
    formats_media::register(&mut r);
    r
}

fn ctx(dir: &tempfile::TempDir) -> Ctx {
    Ctx::new(dir.path().join("out"), Duration::from_secs(60)).unwrap()
}

fn inspect(name: &str) -> Value {
    let dir = tempfile::tempdir().unwrap();
    let path = fixture(name);
    let reg = registry();
    let f = reg.detect(&path).unwrap();
    assert_eq!(f.info().id, "media", "{name} detected as {}", f.info().id);
    f.inspect(&ctx(&dir), &path, &json!({})).unwrap().summary
}

fn tracks(v: &Value, kind: &str) -> Vec<Value> {
    v["tracks"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|t| t["kind"] == kind)
        .cloned()
        .collect()
}

fn near(v: &Value, want: f64, tol: f64) -> bool {
    v.as_f64().is_some_and(|x| (x - want).abs() <= tol)
}

#[test]
fn aiff_pcm() {
    let v = inspect("tone.aiff");
    assert_eq!(v["container"], "AIFF");
    let a = &tracks(&v, "audio")[0];
    assert_eq!(a["sample_rate"], 8000);
    assert_eq!(a["channels"], 1);
    assert_eq!(a["bits_per_sample"], 16);
    assert!(near(&v["duration_s"], 1.0, 0.01), "{v}");
    assert_eq!(v["inline_playback"], true);
    assert_eq!(v["tags"]["track_title"], "Sine AIFF", "{v}");
}

#[test]
fn aifc_float() {
    let v = inspect("tone.aifc");
    assert_eq!(v["container"], "AIFF-C");
    let a = &tracks(&v, "audio")[0];
    assert_eq!(a["codec"], "PCM float 32-bit");
    assert!(near(&v["duration_s"], 1.0, 0.01), "{v}");
}

#[test]
fn caf_pcm() {
    let v = inspect("tone.caf");
    assert_eq!(v["container"], "Core Audio Format (CAF)");
    let a = &tracks(&v, "audio")[0];
    assert_eq!(a["sample_rate"], 8000);
    assert!(near(&v["duration_s"], 1.0, 0.01), "{v}");
    assert_eq!(v["inline_playback"], true);
}

#[test]
fn opus_and_vorbis() {
    let v = inspect("tone.opus");
    assert_eq!(v["container"], "Ogg");
    assert_eq!(tracks(&v, "audio")[0]["codec"], "Opus");
    assert!(near(&v["duration_s"], 1.0, 0.05), "{v}");
    assert_eq!(v["tags"]["track_title"], "Sine Opus", "{v}");
    assert_eq!(v["inline_playback"], false);
    let v = inspect("tone.oga");
    assert_eq!(tracks(&v, "audio")[0]["codec"], "Vorbis");
    assert_eq!(tracks(&v, "audio")[0]["channels"], 2);
}

#[test]
fn m4b_chapters() {
    let v = inspect("book.m4b");
    assert_eq!(v["container"], "ISO base media (MP4/M4A/M4B/MOV)");
    assert_eq!(tracks(&v, "audio")[0]["codec"], "AAC");
    let ch = v["chapters"].as_array().unwrap();
    assert_eq!(ch.len(), 2, "{v}");
    assert_eq!(ch[0]["title"], "Part One");
    assert!(near(&ch[1]["start_s"], 0.5, 0.01));
    assert_eq!(
        v["tags"]["album_artist"]
            .as_str()
            .or(v["tags"]["track_artist"].as_str()),
        Some("theuth"),
        "{v}"
    );
}

#[test]
fn mkv_tracks_chapters_subtitles() {
    let v = inspect("clip.mkv");
    assert_eq!(v["container"], "Matroska");
    let vid = &tracks(&v, "video")[0];
    assert_eq!(vid["codec"], "V_MJPEG");
    assert_eq!(vid["width"], 64);
    assert_eq!(vid["height"], 48);
    assert_eq!(tracks(&v, "audio")[0]["sample_rate"], 8000);
    assert_eq!(v["chapters"].as_array().unwrap().len(), 2, "{v}");
    assert_eq!(v["tags"]["title"], "Test MKV");
    assert!(near(&v["duration_s"], 1.0, 0.05), "{v}");
    assert_eq!(v["inline_playback"], false);
    let v = inspect("clip_subs.mkv");
    let s = &tracks(&v, "subtitle")[0];
    assert_eq!(s["codec"], "S_TEXT/UTF8");
    assert_eq!(s["language"], "eng");
}

#[test]
fn media_text_subtitle_tracks() {
    let dir = tempfile::tempdir().unwrap();
    let reg = registry();
    let path = fixture("clip_subs.mkv");
    let f = reg.detect(&path).unwrap();
    assert!(f.has_text());
    let u = f.text(&ctx(&dir), &path).unwrap();
    assert_eq!(u[0], formats::TextUnit::at("track 3 00:00:00.000", "Hello"));
    // No subtitle tracks (or no container that can carry them): nothing to search, not an error.
    for name in ["clip.mkv", "tone.aiff", "book.m4b"] {
        assert!(
            f.text(&ctx(&dir), &fixture(name)).unwrap().is_empty(),
            "{name}"
        );
    }
}

#[test]
fn avi_header() {
    let v = inspect("clip.avi");
    assert_eq!(v["container"], "AVI (RIFF)");
    let vid = &tracks(&v, "video")[0];
    assert_eq!(vid["codec"], "MJPG");
    assert_eq!(vid["codec_name"], "Motion JPEG");
    assert_eq!(vid["width"], 64);
    assert!(near(&vid["fps"], 10.0, 0.01));
    let a = &tracks(&v, "audio")[0];
    assert_eq!(a["codec_name"], "PCM");
    assert_eq!(a["sample_rate"], 8000);
    assert!(near(&v["duration_s"], 1.0, 0.05), "{v}");
    assert_eq!(v["tags"]["title"], "Test AVI");
}

#[test]
fn asf_wmv_wma() {
    let v = inspect("clip.wmv");
    assert_eq!(v["container"], "ASF (Windows Media)");
    let vid = &tracks(&v, "video")[0];
    assert_eq!(vid["codec"], "WMV2");
    assert_eq!(vid["width"], 64);
    assert_eq!(vid["height"], 48);
    assert_eq!(
        tracks(&v, "audio")[0]["codec_name"]
            .as_str()
            .map(|s| s.starts_with("Windows Media Audio")),
        Some(true),
        "{v}"
    );
    assert_eq!(v["tags"]["title"], "Test WMV");
    assert_eq!(v["tags"]["author"], "theuth");
    assert!(near(&v["duration_s"], 1.0, 0.2), "{v}");
    let v = inspect("tone.wma");
    assert!(tracks(&v, "video").is_empty());
    assert_eq!(tracks(&v, "audio")[0]["sample_rate"], 8000);
    assert_eq!(v["inline_playback"], false);
}

#[test]
fn heif_brand_is_not_media() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("x.mp4");
    let mut b = vec![0, 0, 0, 24];
    b.extend_from_slice(b"ftypheic\0\0\0\0mif1heic");
    std::fs::write(&p, b).unwrap();
    assert_eq!(
        formats_media::media::Media.sniff(&p, &std::fs::read(&p).unwrap()),
        0
    );
}

#[test]
fn waveform_render_and_json_convert() {
    let dir = tempfile::tempdir().unwrap();
    let c = ctx(&dir);
    let f = formats_media::media::Media;
    let r = f
        .render(&c, &fixture("tone.aiff"), &json!({"width": 400}))
        .unwrap();
    assert!(
        near(&r.summary["decoded_seconds"], 1.0, 0.01),
        "{}",
        r.summary
    );
    let png = std::fs::read(&r.outputs[0].path).unwrap();
    assert!(png.starts_with(b"\x89PNG"));
    let r = f
        .convert(&c, &fixture("clip.avi"), "json", &json!({}))
        .unwrap();
    let v: Value = serde_json::from_slice(&std::fs::read(&r.outputs[0].path).unwrap()).unwrap();
    assert_eq!(v["track_count"], 2);
    // AVI carries no cover art and no decoder makes a poster frame: say so.
    let e = f
        .convert(&c, &fixture("clip.avi"), "png", &json!({}))
        .unwrap_err()
        .to_string();
    assert!(e.contains("no embedded picture"), "{e}");
    assert!(f.render(&c, &fixture("clip.mkv"), &json!({})).is_err());
}

#[test]
fn cover_art_from_mp4_and_mkv_attachment() {
    let dir = tempfile::tempdir().unwrap();
    let c = ctx(&dir);
    let f = formats_media::media::Media;
    for name in ["cover.m4a", "cover.mkv"] {
        let v = f.inspect(&c, &fixture(name), &json!({})).unwrap().summary;
        let pics = v["pictures"].as_array().unwrap();
        assert_eq!(pics.len(), 1, "{name}: {v}");
        let r = f.convert(&c, &fixture(name), "png", &json!({})).unwrap();
        let img = std::fs::read(&r.outputs[0].path).unwrap();
        assert!(img.starts_with(b"\x89PNG"), "{name}");
    }
}

fn write_midi(path: &Path) {
    use midly::num::{u4, u7, u15, u24, u28};
    use midly::{
        Format as MFormat, Header, MetaMessage, MidiMessage, Smf, Timing, TrackEvent,
        TrackEventKind,
    };
    let ev = |delta: u32, kind| TrackEvent {
        delta: u28::new(delta),
        kind,
    };
    let note = |on: bool, key: u8| TrackEventKind::Midi {
        channel: u4::new(0),
        message: if on {
            MidiMessage::NoteOn {
                key: u7::new(key),
                vel: u7::new(100),
            }
        } else {
            MidiMessage::NoteOff {
                key: u7::new(key),
                vel: u7::new(0),
            }
        },
    };
    let conductor = vec![
        ev(
            0,
            TrackEventKind::Meta(MetaMessage::Tempo(u24::new(500_000))),
        ),
        ev(
            0,
            TrackEventKind::Meta(MetaMessage::TimeSignature(4, 2, 24, 8)),
        ),
        ev(0, TrackEventKind::Meta(MetaMessage::KeySignature(1, false))),
        // 120 bpm for 4 beats (2 s), then 60 bpm.
        ev(
            1920,
            TrackEventKind::Meta(MetaMessage::Tempo(u24::new(1_000_000))),
        ),
        ev(0, TrackEventKind::Meta(MetaMessage::EndOfTrack)),
    ];
    let mut piano = vec![
        ev(0, TrackEventKind::Meta(MetaMessage::TrackName(b"Piano"))),
        ev(
            0,
            TrackEventKind::Midi {
                channel: u4::new(0),
                message: MidiMessage::ProgramChange {
                    program: u7::new(0),
                },
            },
        ),
    ];
    // C major scale, one quarter note each (480 ticks): 4 notes at 120 bpm, 4 at 60 bpm.
    for (i, key) in [60u8, 62, 64, 65, 67, 69, 71, 72].into_iter().enumerate() {
        piano.push(ev(0, note(true, key)));
        piano.push(ev(480, note(false, key)));
        let _ = i;
    }
    piano.push(ev(0, TrackEventKind::Meta(MetaMessage::EndOfTrack)));
    let drums = vec![
        ev(
            0,
            TrackEventKind::Midi {
                channel: u4::new(9),
                message: MidiMessage::NoteOn {
                    key: u7::new(36),
                    vel: u7::new(90),
                },
            },
        ),
        ev(
            240,
            TrackEventKind::Midi {
                channel: u4::new(9),
                message: MidiMessage::NoteOn {
                    key: u7::new(36),
                    vel: u7::new(0),
                },
            },
        ),
        ev(0, TrackEventKind::Meta(MetaMessage::EndOfTrack)),
    ];
    let mut smf = Smf::new(Header::new(
        MFormat::Parallel,
        Timing::Metrical(u15::new(480)),
    ));
    smf.tracks = vec![conductor, piano, drums];
    smf.save(path).unwrap();
}

#[test]
fn midi_inspect_query_render_convert() {
    let dir = tempfile::tempdir().unwrap();
    let c = ctx(&dir);
    let path = dir.path().join("scale.mid");
    write_midi(&path);
    let reg = registry();
    let f = reg.detect(&path).unwrap();
    assert_eq!(f.info().id, "midi");
    let v = f.inspect(&c, &path, &json!({})).unwrap().summary;
    assert_eq!(v["track_count"], 3);
    assert_eq!(v["note_count"], 9);
    assert_eq!(v["uses_drums"], true);
    assert_eq!(v["initial_bpm"], 120.0);
    // 4 beats at 120 bpm + 4 beats at 60 bpm.
    assert!(near(&v["duration_s"], 6.0, 0.001), "{v}");
    assert_eq!(v["tracks"][1]["name"], "Piano");
    assert_eq!(
        v["tracks"][1]["programs"][0]["instrument"],
        "Acoustic Grand Piano"
    );
    assert_eq!(v["tracks"][1]["range"], json!(["C4", "C5"]));
    assert_eq!(v["meta"]["key_signature"][0]["value"], "G major");
    assert_eq!(v["meta"]["time_signature"][0]["value"], "4/4");

    let q = f
        .query(&c, &path, &json!({"track": 1, "from_s": 2.0}))
        .unwrap()
        .summary;
    let rows = q["rows"].as_array().unwrap();
    // The note ending exactly at 2.0 s plus the four slow ones.
    assert_eq!(q["total"], 5, "{q}");
    assert_eq!(rows[1]["note"], "G4");
    assert!(near(&rows[1]["dur_s"], 1.0, 0.001));

    let r = f.render(&c, &path, &json!({})).unwrap();
    assert_eq!(r.summary["notes"], 9);
    assert!(
        std::fs::read(&r.outputs[0].path)
            .unwrap()
            .starts_with(b"\x89PNG")
    );
    let r = f
        .convert(&c, &path, "csv", &json!({"channel": 10}))
        .unwrap();
    let csv = std::fs::read_to_string(&r.outputs[0].path).unwrap();
    assert_eq!(csv.lines().count(), 2, "{csv}");
    assert!(
        csv.lines()
            .nth(1)
            .unwrap()
            .starts_with("2,10,36,C2,90,0.0000,0.2500"),
        "{csv}"
    );
}

const SRT: &str = "1\r\n00:00:01,000 --> 00:00:02,500\r\n<i>Hello</i> there\r\n\r\n2\r\n00:00:02,000 --> 00:00:04,000\r\nOverlapping line\r\n\r\n3\r\n00:00:05,000 --> 00:00:05,100\r\nFar too many characters for a tenth of a second\r\n";

#[test]
fn subtitles_inspect_query_convert() {
    let dir = tempfile::tempdir().unwrap();
    let c = ctx(&dir);
    let path = dir.path().join("talk.en.srt");
    std::fs::write(&path, SRT).unwrap();
    let reg = registry();
    let f = reg.detect(&path).unwrap();
    assert_eq!(f.info().id, "subtitle");
    let v = f.inspect(&c, &path, &json!({})).unwrap().summary;
    assert_eq!(v["cue_count"], 3);
    assert_eq!(v["language"], "en");
    assert_eq!(v["overlapping_cues"], 1);
    assert_eq!(v["fast_cues_over_20_cps"], 1);
    assert_eq!(v["has_markup"], true);
    assert!(near(&v["last_cue_end_s"], 5.1, 0.001));

    let q = f
        .query(&c, &path, &json!({"contains": "overlap"}))
        .unwrap()
        .summary;
    assert_eq!(q["total"], 1);
    assert_eq!(q["rows"][0]["index"], 2);

    let r = f
        .convert(&c, &path, "vtt", &json!({"shift_s": -0.5}))
        .unwrap();
    let vtt = std::fs::read_to_string(&r.outputs[0].path).unwrap();
    assert!(
        vtt.starts_with("WEBVTT\n\n00:00:00.500 --> 00:00:02.000\n<i>Hello</i> there\n"),
        "{vtt}"
    );
    // The VTT is itself detected and converts back to the same cues.
    let f2 = reg.detect(&r.outputs[0].path).unwrap();
    assert_eq!(f2.info().id, "subtitle");
    let back = f2
        .convert(&c, &r.outputs[0].path, "srt", &json!({"shift_s": 0.5}))
        .unwrap();
    let srt = std::fs::read_to_string(&back.outputs[0].path).unwrap();
    assert_eq!(srt, SRT.replace("\r\n", "\n") + "\n");
}

#[test]
fn every_fixture_is_detected_and_inspected() {
    let reg = registry();
    let dir = tempfile::tempdir().unwrap();
    let c = ctx(&dir);
    for e in std::fs::read_dir(fixture("")).unwrap() {
        let p = e.unwrap().path();
        if p.extension().is_some_and(|x| x == "md") {
            continue;
        }
        let f = reg
            .detect(&p)
            .unwrap_or_else(|e| panic!("{}: {e}", p.display()));
        f.inspect(&c, &p, &json!({}))
            .unwrap_or_else(|e| panic!("{}: {e}", p.display()));
    }
}
