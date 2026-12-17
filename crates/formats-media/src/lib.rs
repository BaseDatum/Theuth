//! Media formats for the `formats` registry: audio/video containers (`media`: AIFF, CAF, M4B/MP4, Ogg/Opus,
//! Matroska/WebM, AVI, ASF/WMA/WMV, WAV, FLAC, MP3), Standard MIDI Files (`midi`) and SRT/WebVTT subtitles
//! (`subtitle`). Read-only and metadata-first: no video decode; audio is decoded only for the waveform render.

mod asf;
mod audio;
mod avi;
pub mod media;
pub mod midi;
mod mkv;
mod model;
mod mp4;
mod sniff;
pub mod subtitle;

/// Register `media`, `midi` and `subtitle`.
pub fn register(reg: &mut formats::Registry) {
    reg.add(Box::new(media::Media));
    reg.add(Box::new(midi::Midi));
    reg.add(Box::new(subtitle::Subtitle));
}
