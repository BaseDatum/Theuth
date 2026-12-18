//! The `midi` format: Standard MIDI Files (and RIFF RMID wrappers) through `midly`'s streaming parser.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::path::Path;

use formats::{Ctx, FmtError, Format, FormatInfo, Op, OpResult, Output};
use midly::{MetaMessage, MidiMessage, Timing, TrackEventKind};
use serde_json::{Value, json};

use crate::media::fmt_time;
use crate::model::round3;

/// The `midi` format.
pub struct Midi;

static INFO: FormatInfo = FormatInfo {
    id: "midi",
    name: "Standard MIDI File (SMF 0/1/2, RMID)",
    family: "media",
    extensions: &["mid", "midi", "smf", "kar", "rmi"],
    used_for: "Tracks, instruments, tempo/time/key signatures, note statistics and duration of MIDI files; note \
               listing; piano-roll render; notes to CSV.",
    ops: &[Op::Inspect, Op::Query, Op::Render, Op::Convert],
    convert_to: &["csv", "json"],
};

/// Largest MIDI file read (a 16 MiB SMF is already millions of events).
const MAX_BYTES: u64 = 16 * 1024 * 1024;
/// Notes kept for query/render/convert.
const MAX_NOTES: usize = 500_000;

const GM: [&str; 128] = [
    "Acoustic Grand Piano",
    "Bright Acoustic Piano",
    "Electric Grand Piano",
    "Honky-tonk Piano",
    "Electric Piano 1",
    "Electric Piano 2",
    "Harpsichord",
    "Clavinet",
    "Celesta",
    "Glockenspiel",
    "Music Box",
    "Vibraphone",
    "Marimba",
    "Xylophone",
    "Tubular Bells",
    "Dulcimer",
    "Drawbar Organ",
    "Percussive Organ",
    "Rock Organ",
    "Church Organ",
    "Reed Organ",
    "Accordion",
    "Harmonica",
    "Tango Accordion",
    "Acoustic Guitar (nylon)",
    "Acoustic Guitar (steel)",
    "Electric Guitar (jazz)",
    "Electric Guitar (clean)",
    "Electric Guitar (muted)",
    "Overdriven Guitar",
    "Distortion Guitar",
    "Guitar Harmonics",
    "Acoustic Bass",
    "Electric Bass (finger)",
    "Electric Bass (pick)",
    "Fretless Bass",
    "Slap Bass 1",
    "Slap Bass 2",
    "Synth Bass 1",
    "Synth Bass 2",
    "Violin",
    "Viola",
    "Cello",
    "Contrabass",
    "Tremolo Strings",
    "Pizzicato Strings",
    "Orchestral Harp",
    "Timpani",
    "String Ensemble 1",
    "String Ensemble 2",
    "Synth Strings 1",
    "Synth Strings 2",
    "Choir Aahs",
    "Voice Oohs",
    "Synth Voice",
    "Orchestra Hit",
    "Trumpet",
    "Trombone",
    "Tuba",
    "Muted Trumpet",
    "French Horn",
    "Brass Section",
    "Synth Brass 1",
    "Synth Brass 2",
    "Soprano Sax",
    "Alto Sax",
    "Tenor Sax",
    "Baritone Sax",
    "Oboe",
    "English Horn",
    "Bassoon",
    "Clarinet",
    "Piccolo",
    "Flute",
    "Recorder",
    "Pan Flute",
    "Blown Bottle",
    "Shakuhachi",
    "Whistle",
    "Ocarina",
    "Lead 1 (square)",
    "Lead 2 (sawtooth)",
    "Lead 3 (calliope)",
    "Lead 4 (chiff)",
    "Lead 5 (charang)",
    "Lead 6 (voice)",
    "Lead 7 (fifths)",
    "Lead 8 (bass + lead)",
    "Pad 1 (new age)",
    "Pad 2 (warm)",
    "Pad 3 (polysynth)",
    "Pad 4 (choir)",
    "Pad 5 (bowed)",
    "Pad 6 (metallic)",
    "Pad 7 (halo)",
    "Pad 8 (sweep)",
    "FX 1 (rain)",
    "FX 2 (soundtrack)",
    "FX 3 (crystal)",
    "FX 4 (atmosphere)",
    "FX 5 (brightness)",
    "FX 6 (goblins)",
    "FX 7 (echoes)",
    "FX 8 (sci-fi)",
    "Sitar",
    "Banjo",
    "Shamisen",
    "Koto",
    "Kalimba",
    "Bagpipe",
    "Fiddle",
    "Shanai",
    "Tinkle Bell",
    "Agogo",
    "Steel Drums",
    "Woodblock",
    "Taiko Drum",
    "Melodic Tom",
    "Synth Drum",
    "Reverse Cymbal",
    "Guitar Fret Noise",
    "Breath Noise",
    "Seashore",
    "Bird Tweet",
    "Telephone Ring",
    "Helicopter",
    "Applause",
    "Gunshot",
];

/// `60` → `C4`.
pub(crate) fn note_name(key: u8) -> String {
    const N: [&str; 12] = [
        "C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B",
    ];
    format!("{}{}", N[usize::from(key % 12)], i32::from(key / 12) - 1)
}

fn key_sig(sharps: i8, minor: bool) -> String {
    const MAJ: [&str; 15] = [
        "Cb", "Gb", "Db", "Ab", "Eb", "Bb", "F", "C", "G", "D", "A", "E", "B", "F#", "C#",
    ];
    const MIN: [&str; 15] = [
        "Ab", "Eb", "Bb", "F", "C", "G", "D", "A", "E", "B", "F#", "C#", "G#", "D#", "A#",
    ];
    let i = (i32::from(sharps) + 7).clamp(0, 14) as usize;
    if minor {
        format!("{} minor", MIN[i])
    } else {
        format!("{} major", MAJ[i])
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Note {
    track: usize,
    channel: u8,
    key: u8,
    vel: u8,
    start: u64,
    end: u64,
}

#[derive(Default)]
struct TrackStat {
    name: Option<String>,
    instrument: Option<String>,
    events: u64,
    notes: u64,
    channels: BTreeSet<u8>,
    programs: BTreeSet<(u8, u8)>,
    key_min: u8,
    key_max: u8,
    end_tick: u64,
}

struct MetaEv {
    tick: u64,
    track: usize,
    kind: &'static str,
    value: Value,
}

pub(crate) struct Song {
    format: &'static str,
    timing: Timing,
    tracks: Vec<TrackStat>,
    notes: Vec<Note>,
    notes_dropped: u64,
    tempos: Vec<(u64, u32)>,
    /// `(tick, seconds at tick, µs per quarter from there)`, built from `tempos`.
    map: Vec<(u64, f64, u32)>,
    metas: Vec<MetaEv>,
    sysex: u64,
    end_tick: u64,
}

fn text(b: &[u8]) -> String {
    String::from_utf8(b.to_vec())
        .unwrap_or_else(|_| b.iter().map(|&c| c as char).collect())
        .trim()
        .to_string()
}

/// The SMF bytes inside a file (unwraps RIFF RMID).
fn smf_bytes(raw: &[u8]) -> Result<&[u8], FmtError> {
    if raw.starts_with(b"MThd") {
        return Ok(raw);
    }
    if raw.len() > 12 && &raw[0..4] == b"RIFF" && &raw[8..12] == b"RMID" {
        let mut pos = 12;
        while pos + 8 <= raw.len() {
            let size = u32::from_le_bytes([raw[pos + 4], raw[pos + 5], raw[pos + 6], raw[pos + 7]])
                as usize;
            let body = raw
                .get(pos + 8..(pos + 8).saturating_add(size).min(raw.len()))
                .unwrap_or(&[]);
            if &raw[pos..pos + 4] == b"data" {
                return Ok(body);
            }
            pos = pos.saturating_add(8 + size + (size & 1));
        }
    }
    Err(FmtError::Parse("not a Standard MIDI File (no MThd)".into()))
}

pub(crate) fn load(path: &Path, ctx: &Ctx) -> Result<Song, FmtError> {
    let len = std::fs::metadata(path)?.len();
    if len > MAX_BYTES {
        return Err(FmtError::TooLarge(format!(
            "{len} bytes; MIDI files over {MAX_BYTES} bytes are not read"
        )));
    }
    let raw = std::fs::read(path)?;
    let (header, iter) =
        midly::parse(smf_bytes(&raw)?).map_err(|e| FmtError::Parse(format!("midi: {e}")))?;
    let mut song = Song {
        format: match header.format {
            midly::Format::SingleTrack => "0 (single track)",
            midly::Format::Parallel => "1 (parallel tracks)",
            midly::Format::Sequential => "2 (sequential patterns)",
        },
        timing: header.timing,
        tracks: Vec::new(),
        notes: Vec::new(),
        notes_dropped: 0,
        tempos: Vec::new(),
        map: Vec::new(),
        metas: Vec::new(),
        sysex: 0,
        end_tick: 0,
    };
    for (ti, track) in iter.enumerate() {
        ctx.check_deadline()?;
        let track = track.map_err(|e| FmtError::Parse(format!("midi track {ti}: {e}")))?;
        let mut st = TrackStat {
            key_min: 127,
            ..TrackStat::default()
        };
        let mut tick = 0u64;
        let mut open: HashMap<(u8, u8), VecDeque<(u64, u8)>> = HashMap::new();
        for (n, ev) in track.enumerate() {
            if n % 65536 == 65535 {
                ctx.check_deadline()?;
            }
            let ev = ev.map_err(|e| FmtError::Parse(format!("midi track {ti} event {n}: {e}")))?;
            tick += u64::from(ev.delta.as_int());
            st.events += 1;
            match ev.kind {
                TrackEventKind::Midi { channel, message } => {
                    let ch = channel.as_int();
                    st.channels.insert(ch);
                    match message {
                        MidiMessage::NoteOn { key, vel } if vel.as_int() > 0 => {
                            open.entry((ch, key.as_int()))
                                .or_default()
                                .push_back((tick, vel.as_int()));
                        }
                        MidiMessage::NoteOn { key, .. } | MidiMessage::NoteOff { key, .. } => {
                            if let Some((start, vel)) = open
                                .get_mut(&(ch, key.as_int()))
                                .and_then(VecDeque::pop_front)
                            {
                                song.push_note(&mut st, ti, ch, key.as_int(), vel, start, tick);
                            }
                        }
                        MidiMessage::ProgramChange { program } => {
                            st.programs.insert((ch, program.as_int()));
                        }
                        _ => {}
                    }
                }
                TrackEventKind::Meta(m) => {
                    let mut meta = |kind: &'static str, value: Value| {
                        song.metas.push(MetaEv {
                            tick,
                            track: ti,
                            kind,
                            value,
                        })
                    };
                    match m {
                        MetaMessage::TrackName(b) if st.name.is_none() => st.name = Some(text(b)),
                        MetaMessage::InstrumentName(b) => st.instrument = Some(text(b)),
                        MetaMessage::Tempo(t) => {
                            song.tempos.push((tick, t.as_int()));
                        }
                        MetaMessage::TimeSignature(n, d, _, _) => meta(
                            "time_signature",
                            json!(format!("{n}/{}", 1u32 << d.min(31))),
                        ),
                        MetaMessage::KeySignature(s, minor) => {
                            meta("key_signature", json!(key_sig(s, minor)))
                        }
                        MetaMessage::Marker(b) => meta("marker", json!(text(b))),
                        MetaMessage::Lyric(b) => meta("lyric", json!(text(b))),
                        MetaMessage::Text(b) => meta("text", json!(text(b))),
                        MetaMessage::Copyright(b) => meta("copyright", json!(text(b))),
                        MetaMessage::CuePoint(b) => meta("cue_point", json!(text(b))),
                        _ => {}
                    }
                }
                TrackEventKind::SysEx(_) | TrackEventKind::Escape(_) => song.sysex += 1,
            }
        }
        // Notes never released end at the track's last tick.
        let mut hanging: Vec<((u8, u8), (u64, u8))> = open
            .into_iter()
            .flat_map(|(k, q)| q.into_iter().map(move |v| (k, v)))
            .collect();
        hanging.sort_by_key(|(_, (s, _))| *s);
        for ((ch, key), (start, vel)) in hanging {
            song.push_note(&mut st, ti, ch, key, vel, start, tick);
        }
        st.end_tick = tick;
        song.end_tick = song.end_tick.max(tick);
        if st.key_min > st.key_max {
            st.key_min = 0;
        }
        song.tracks.push(st);
    }
    song.tempos.sort_by_key(|t| t.0);
    if let Timing::Metrical(ppq) = song.timing {
        let ppq = f64::from(ppq.as_int().max(1));
        let (mut secs, mut last, mut us) = (0.0, 0u64, 500_000u32);
        song.map.push((0, 0.0, us));
        for &(t, tempo) in &song.tempos {
            secs += (t - last) as f64 * f64::from(us) / 1e6 / ppq;
            last = t;
            us = tempo;
            song.map.push((t, secs, us));
        }
    }
    song.notes.sort_by_key(|n| (n.start, n.track, n.key));
    song.metas.sort_by_key(|m| m.tick);
    Ok(song)
}

impl Song {
    #[allow(clippy::too_many_arguments)]
    fn push_note(
        &mut self,
        st: &mut TrackStat,
        track: usize,
        channel: u8,
        key: u8,
        vel: u8,
        start: u64,
        end: u64,
    ) {
        st.notes += 1;
        st.key_min = st.key_min.min(key);
        st.key_max = st.key_max.max(key);
        if self.notes.len() < MAX_NOTES {
            self.notes.push(Note {
                track,
                channel,
                key,
                vel,
                start,
                end,
            });
        } else {
            self.notes_dropped += 1;
        }
    }

    /// Seconds at `tick` through the tempo map (or SMPTE timing).
    pub(crate) fn secs(&self, tick: u64) -> f64 {
        match self.timing {
            Timing::Timecode(fps, sub) => {
                tick as f64 / (f64::from(fps.as_f32()) * f64::from(sub.max(1)))
            }
            Timing::Metrical(ppq) => {
                let ppq = f64::from(ppq.as_int().max(1));
                let i = self.map.partition_point(|m| m.0 <= tick);
                let (t, secs, us) = self
                    .map
                    .get(i.saturating_sub(1))
                    .copied()
                    .unwrap_or((0, 0.0, 500_000));
                secs + (tick - t) as f64 * f64::from(us) / 1e6 / ppq
            }
        }
    }

    fn duration(&self) -> f64 {
        self.secs(self.end_tick)
    }

    fn summary(&self, max_rows: usize) -> (Value, bool) {
        let mut cut = false;
        let tracks: Vec<Value> = self
            .tracks
            .iter()
            .enumerate()
            .take(max_rows)
            .map(|(i, t)| {
                let programs: Vec<Value> = t
                    .programs
                    .iter()
                    .map(|&(ch, p)| {
                        json!({"channel": ch + 1, "program": p, "instrument": if ch == 9 { "GM drum kit" } else { GM[usize::from(p & 127)] }})
                    })
                    .collect();
                json!({
                    "index": i, "name": t.name, "instrument_name": t.instrument, "events": t.events, "notes": t.notes,
                    "channels": t.channels.iter().map(|c| c + 1).collect::<Vec<_>>(),
                    "programs": programs,
                    "range": if t.notes > 0 { json!([note_name(t.key_min), note_name(t.key_max)]) } else { Value::Null },
                    "duration_s": round3(self.secs(t.end_tick)),
                })
            })
            .collect();
        cut |= self.tracks.len() > max_rows;
        let tempos: Vec<Value> = self
            .tempos
            .iter()
            .take(max_rows)
            .map(|&(t, us)| json!({"at_s": round3(self.secs(t)), "bpm": round3(60e6 / f64::from(us.max(1)))}))
            .collect();
        cut |= self.tempos.len() > max_rows;
        let mut by_kind: BTreeMap<&str, Vec<Value>> = BTreeMap::new();
        let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
        for m in &self.metas {
            *counts.entry(m.kind).or_default() += 1;
            let v = by_kind.entry(m.kind).or_default();
            if v.len() < 50.min(max_rows) {
                v.push(
                    json!({"at_s": round3(self.secs(m.tick)), "track": m.track, "value": m.value}),
                );
            } else {
                cut = true;
            }
        }
        let total_notes: u64 = self.tracks.iter().map(|t| t.notes).sum();
        let channels: BTreeSet<u8> = self
            .tracks
            .iter()
            .flat_map(|t| t.channels.iter().copied())
            .collect();
        let timing = match self.timing {
            Timing::Metrical(ppq) => json!({"ticks_per_quarter": ppq.as_int()}),
            Timing::Timecode(fps, sub) => {
                json!({"smpte_fps": fps.as_f32(), "ticks_per_frame": sub})
            }
        };
        let initial_bpm = self
            .tempos
            .first()
            .filter(|t| t.0 == 0)
            .map(|t| t.1)
            .unwrap_or(500_000);
        let mut s = json!({
            "format": self.format,
            "timing": timing,
            "duration_s": round3(self.duration()),
            "duration": fmt_time(self.duration()),
            "initial_bpm": round3(60e6 / f64::from(initial_bpm.max(1))),
            "track_count": self.tracks.len(),
            "note_count": total_notes,
            "channels_used": channels.iter().map(|c| c + 1).collect::<Vec<_>>(),
            "uses_drums": channels.contains(&9),
            "sysex_events": self.sysex,
            "tracks": tracks,
            "tempo_changes": tempos,
            "meta_counts": counts,
            "meta": by_kind,
        });
        if self.notes_dropped > 0 {
            s["notes_not_kept"] = json!(self.notes_dropped);
        }
        (s, cut)
    }

    fn note_json(&self, n: &Note) -> Value {
        let (s, e) = (self.secs(n.start), self.secs(n.end));
        json!({"track": n.track, "channel": n.channel + 1, "key": n.key, "note": note_name(n.key), "velocity": n.vel,
               "start_s": round3(s), "end_s": round3(e), "dur_s": round3(e - s), "start_tick": n.start})
    }
}

struct NoteFilter {
    track: Option<usize>,
    channel: Option<u8>,
    from: f64,
    to: f64,
    key_min: u8,
    key_max: u8,
}

impl NoteFilter {
    fn from_args(a: &Value) -> Self {
        let num = |k: &str| a.get(k).and_then(Value::as_f64);
        Self {
            track: a.get("track").and_then(Value::as_u64).map(|t| t as usize),
            channel: a
                .get("channel")
                .and_then(Value::as_u64)
                .map(|c| c.clamp(1, 16) as u8 - 1),
            from: num("from_s").unwrap_or(0.0),
            to: num("to_s").unwrap_or(f64::INFINITY),
            key_min: num("key_min").unwrap_or(0.0).clamp(0.0, 127.0) as u8,
            key_max: num("key_max").unwrap_or(127.0).clamp(0.0, 127.0) as u8,
        }
    }

    fn keep(&self, song: &Song, n: &Note) -> bool {
        self.track.is_none_or(|t| t == n.track)
            && self.channel.is_none_or(|c| c == n.channel)
            && (self.key_min..=self.key_max).contains(&n.key)
            && song.secs(n.end) >= self.from
            && song.secs(n.start) <= self.to
    }
}

fn filter_schema() -> Value {
    json!({
        "track": {"type": "integer", "description": "Track index (from inspect)."},
        "channel": {"type": "integer", "minimum": 1, "maximum": 16, "description": "MIDI channel 1-16 (10 = GM drums)."},
        "from_s": {"type": "number"}, "to_s": {"type": "number"},
        "key_min": {"type": "integer", "minimum": 0, "maximum": 127}, "key_max": {"type": "integer", "minimum": 0, "maximum": 127}
    })
}

impl Format for Midi {
    fn info(&self) -> &'static FormatInfo {
        &INFO
    }

    fn sniff(&self, _path: &Path, head: &[u8]) -> u8 {
        if head.starts_with(b"MThd") && head.get(4..8) == Some(&[0, 0, 0, 6]) {
            100
        } else if head.len() > 12 && &head[0..4] == b"RIFF" && &head[8..12] == b"RMID" {
            95
        } else {
            0
        }
    }

    fn args_schema(&self, op: Op) -> Value {
        match op {
            Op::Query => {
                let mut p = filter_schema();
                p["mode"] = json!({"type": "string", "enum": ["notes", "events"], "default": "notes",
                                   "description": "notes: one row per note. events: tempo, time/key signature, marker, lyric, text events."});
                json!({"type": "object", "properties": p})
            }
            Op::Render => {
                let mut p = filter_schema();
                p["width"] = json!({"type": "integer", "default": 1600});
                p["color_by"] =
                    json!({"type": "string", "enum": ["channel", "track"], "default": "channel"});
                json!({"type": "object", "properties": p, "description": "Piano roll PNG: time across, pitch up, velocity as opacity."})
            }
            Op::Convert => {
                json!({"type": "object", "properties": filter_schema(), "description": "csv: one row per note; json: inspect summary plus notes."})
            }
            _ => json!({"type": "object"}),
        }
    }

    fn inspect(&self, ctx: &Ctx, path: &Path, _args: &Value) -> Result<OpResult, FmtError> {
        let song = load(path, ctx)?;
        let (summary, truncated) = song.summary(ctx.max_rows);
        Ok(OpResult {
            summary,
            outputs: vec![],
            truncated,
        })
    }

    fn query(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let song = load(path, ctx)?;
        let f = NoteFilter::from_args(args);
        let mode = args.get("mode").and_then(Value::as_str).unwrap_or("notes");
        let (rows, total): (Vec<Value>, usize) = match mode {
            "notes" => {
                let all: Vec<&Note> = song.notes.iter().filter(|n| f.keep(&song, n)).collect();
                (
                    all.iter()
                        .take(ctx.max_rows)
                        .map(|n| song.note_json(n))
                        .collect(),
                    all.len(),
                )
            }
            "events" => {
                let mut ev: Vec<(u64, Value)> = song
                    .tempos
                    .iter()
                    .map(|&(t, us)| {
                        (
                            t,
                            json!({"kind": "tempo", "bpm": round3(60e6 / f64::from(us.max(1)))}),
                        )
                    })
                    .collect();
                ev.extend(
                    song.metas
                        .iter()
                        .filter(|m| f.track.is_none_or(|t| t == m.track))
                        .map(|m| {
                            (
                                m.tick,
                                json!({"kind": m.kind, "track": m.track, "value": m.value}),
                            )
                        }),
                );
                ev.sort_by_key(|e| e.0);
                let all: Vec<Value> = ev
                    .into_iter()
                    .filter(|(t, _)| (f.from..=f.to).contains(&song.secs(*t)))
                    .map(|(t, mut v)| {
                        v["at_s"] = json!(round3(song.secs(t)));
                        v
                    })
                    .collect();
                let n = all.len();
                (all.into_iter().take(ctx.max_rows).collect(), n)
            }
            other => {
                return Err(FmtError::Args(format!(
                    "unknown mode {other:?}; use notes or events"
                )));
            }
        };
        let truncated = total > rows.len();
        Ok(OpResult {
            summary: json!({"mode": mode, "total": total, "rows": rows}),
            outputs: vec![],
            truncated,
        })
    }

    fn render(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let song = load(path, ctx)?;
        let f = NoteFilter::from_args(args);
        let width = args
            .get("width")
            .and_then(Value::as_u64)
            .unwrap_or(1600)
            .clamp(300, 6000) as u32;
        let by_track = args.get("color_by").and_then(Value::as_str) == Some("track");
        let notes: Vec<&Note> = song.notes.iter().filter(|n| f.keep(&song, n)).collect();
        if notes.is_empty() {
            return Err(FmtError::Args(
                "no notes match (or the file has none)".into(),
            ));
        }
        const MAX_DRAWN: usize = 60_000;
        let drawn = notes.len().min(MAX_DRAWN);
        let t0 = if f.from > 0.0 { f.from } else { 0.0 };
        let t1 = if f.to.is_finite() {
            f.to
        } else {
            notes.iter().map(|n| song.secs(n.end)).fold(0.0, f64::max)
        };
        let span = (t1 - t0).max(0.001);
        let kmin = notes
            .iter()
            .map(|n| n.key)
            .min()
            .unwrap_or(60)
            .saturating_sub(1);
        let kmax = notes
            .iter()
            .map(|n| n.key)
            .max()
            .unwrap_or(72)
            .saturating_add(1)
            .min(127);
        let keys = u32::from(kmax - kmin) + 1;
        let row = (900.0 / f64::from(keys)).clamp(3.0, 14.0);
        let left = 44.0;
        let top = 24.0;
        let plot_w = f64::from(width) - left - 8.0;
        let h = (top + row * f64::from(keys) + 22.0).ceil() as u32;
        let y_of = |k: u8| top + f64::from(kmax - k) * row;
        let x_of = |s: f64| left + (s - t0) / span * plot_w;
        const PAL: [&str; 16] = [
            "#1f77b4", "#ff7f0e", "#2ca02c", "#d62728", "#9467bd", "#8c564b", "#e377c2", "#7f7f7f",
            "#bcbd22", "#444444", "#17becf", "#aec7e8", "#ffbb78", "#98df8a", "#ff9896", "#c5b0d5",
        ];
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("midi");
        let mut s = format!(
            "<svg xmlns='http://www.w3.org/2000/svg' width='{width}' height='{h}' viewBox='0 0 {width} {h}'>\
             <rect width='100%' height='100%' fill='#fff'/>\
             <text x='8' y='16' font-family='sans-serif' font-size='13' fill='#333'>{} · {} notes · {}</text>",
            name.replace('&', "&amp;").replace('<', "&lt;"),
            notes.len(),
            fmt_time(span)
        );
        for k in kmin..=kmax {
            let y = y_of(k);
            if matches!(k % 12, 1 | 3 | 6 | 8 | 10) {
                s.push_str(&format!("<rect x='{left}' y='{y:.1}' width='{plot_w:.1}' height='{row:.1}' fill='#f2f2f2'/>"));
            }
            if k % 12 == 0 {
                s.push_str(&format!(
                    "<line x1='{left}' y1='{:.1}' x2='{:.1}' y2='{:.1}' stroke='#bbb' stroke-width='0.6'/>\
                     <text x='4' y='{:.1}' font-family='sans-serif' font-size='10' fill='#555'>{}</text>",
                    y + row,
                    left + plot_w,
                    y + row,
                    y + row - 1.0,
                    note_name(k)
                ));
            }
        }
        for n in notes.iter().take(drawn) {
            let x0 = x_of(song.secs(n.start)).max(left);
            let x1 = x_of(song.secs(n.end)).min(left + plot_w);
            let c = PAL[if by_track {
                n.track % 16
            } else {
                usize::from(n.channel)
            }];
            let op = 0.35 + 0.65 * f64::from(n.vel) / 127.0;
            s.push_str(&format!(
                "<rect x='{x0:.1}' y='{:.1}' width='{:.1}' height='{:.1}' fill='{c}' fill-opacity='{op:.2}'/>",
                y_of(n.key) + 0.5,
                (x1 - x0).max(1.0),
                (row - 1.0).max(1.0)
            ));
        }
        for i in 0..=8 {
            let t = t0 + span * f64::from(i) / 8.0;
            s.push_str(&format!(
                "<text x='{:.1}' y='{}' font-family='sans-serif' font-size='10' fill='#666'>{}</text>",
                x_of(t).min(f64::from(width) - 34.0),
                h - 6,
                fmt_time(t)
            ));
        }
        s.push_str("</svg>");
        let out = ctx.out_path(
            &format!(
                "{}-pianoroll",
                path.file_stem().and_then(|s| s.to_str()).unwrap_or("midi")
            ),
            "png",
        );
        formats::render::svg_to_png(&s, &out, width)?;
        Ok(OpResult {
            summary: json!({"notes": notes.len(), "drawn": drawn, "from_s": round3(t0), "to_s": round3(t1),
                            "keys": [note_name(kmin), note_name(kmax)]}),
            outputs: vec![Output::file(out).with_role("piano-roll")],
            truncated: drawn < notes.len(),
        })
    }

    fn convert(
        &self,
        ctx: &Ctx,
        path: &Path,
        to: &str,
        args: &Value,
    ) -> Result<OpResult, FmtError> {
        let song = load(path, ctx)?;
        let f = NoteFilter::from_args(args);
        let notes: Vec<&Note> = song.notes.iter().filter(|n| f.keep(&song, n)).collect();
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("midi")
            .to_string();
        let out = match to {
            "csv" => {
                let out = ctx.out_path(&stem, "csv");
                let mut w = String::from(
                    "track,channel,key,note,velocity,start_s,end_s,dur_s,start_tick\n",
                );
                for n in &notes {
                    let (a, b) = (song.secs(n.start), song.secs(n.end));
                    w.push_str(&format!(
                        "{},{},{},{},{},{:.4},{:.4},{:.4},{}\n",
                        n.track,
                        n.channel + 1,
                        n.key,
                        note_name(n.key),
                        n.vel,
                        a,
                        b,
                        b - a,
                        n.start
                    ));
                }
                std::fs::write(&out, w)?;
                out
            }
            "json" => {
                let out = ctx.out_path(&stem, "json");
                let (mut v, _) = song.summary(usize::MAX);
                v["notes"] = Value::Array(notes.iter().map(|n| song.note_json(n)).collect());
                std::fs::write(&out, serde_json::to_vec(&v).unwrap_or_default())?;
                out
            }
            other => {
                return Err(FmtError::Unsupported(format!(
                    "convert to {other:?}; supported: csv, json"
                )));
            }
        };
        Ok(OpResult {
            summary: json!({"notes": notes.len(), "written": out}),
            outputs: vec![Output::file(out)],
            truncated: false,
        })
    }
}
