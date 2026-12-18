//! Outbound clip containers (45 §0.4):
//! - [`ClipFormat::Mp3`]: MP3, mono, 48 kbit/s via LAME — the default used by
//!   Signal, Slack, Telegram, and notebook audio overviews.
//! - [`ClipFormat::OggOpus`]: RFC 7845 Ogg Opus, 48 kHz mono, 20 ms frames,
//!   `OpusHead` + `OpusTags` pages, exact granule position and pre-skip, plus a
//!   64-byte amplitude waveform — native WhatsApp PTT voice notes.
//!
//! 144 §10: a clip may be a dialogue — one synthesis per speaker turn, each in
//! its own voice, the PCM joined with [`GAP_MS`] of silence, encoded once.

use std::io::Write as _;

use mp3lame_encoder::{Bitrate, Builder, FlushNoGap, MonoPcm, Quality, max_required_buffer_size};
use ogg::{PacketWriteEndInfo, PacketWriter};

use crate::Clip;
use crate::speak::{SAMPLE_RATE, Synthesizer};

/// Silence between two speaker turns of a dialogue.
pub const GAP_MS: u32 = 350;

/// Target sample rate for RFC 7845 Ogg Opus encoding (always 48 kHz).
pub const OPUS_SAMPLE_RATE: u32 = 48_000;
/// 20 ms frame at [`OPUS_SAMPLE_RATE`].
const OPUS_FRAME_SAMPLES: usize = 960;
/// Bitrate for Ogg Opus voice notes (32 kbit/s mono speech).
const OPUS_BITRATE: i32 = 32_000;
/// Upper bound on a single 20 ms mono Opus packet.
const OPUS_MAX_PACKET: usize = 1500;
/// Forced page boundary cadence: 50 × 20 ms = 1 s per Ogg page.
const OPUS_FRAMES_PER_PAGE: u32 = 50;
/// Number of amplitude buckets in a WhatsApp voice-note waveform.
pub const WAVEFORM_BUCKETS: usize = 64;

/// Output container format for synthesized voice clips.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ClipFormat {
    /// MP3, mono, 48 kbit/s (`audio/mpeg`). Default for Signal, Slack, Telegram.
    #[default]
    Mp3,
    /// RFC 7845 Ogg Opus, 48 kHz mono (`audio/ogg; codecs=opus`), with 64-byte waveform.
    OggOpus,
}

/// Synthesize `turns` (`(voice, spoken)`, already sentences) to one [`Clip`]:
/// every turn in its voice, [`GAP_MS`] of silence between turns, encoded once
/// in `format`. Blocking; no cancellation — a block is short and nobody is
/// listening yet.
pub(crate) fn render(
    synth: &dyn Synthesizer,
    turns: &[(String, String)],
    format: ClipFormat,
) -> anyhow::Result<Clip> {
    let pcm = dialogue(synth, turns)?;
    let duration_ms = pcm.len() as u64 * 1000 / u64::from(SAMPLE_RATE);
    match format {
        ClipFormat::Mp3 => Ok(Clip {
            bytes: mp3(&pcm, SAMPLE_RATE)?,
            mime: "audio/mpeg",
            duration_ms,
            waveform: None,
        }),
        ClipFormat::OggOpus => Ok(Clip {
            bytes: ogg_opus(&pcm, SAMPLE_RATE)?,
            mime: "audio/ogg; codecs=opus",
            duration_ms,
            waveform: Some(waveform(&pcm)),
        }),
    }
}

/// The joined PCM of `turns`: each turn's samples in order, [`GAP_MS`] of
/// zeros between consecutive turns (none before the first or after the last).
pub(crate) fn dialogue(
    synth: &dyn Synthesizer,
    turns: &[(String, String)],
) -> anyhow::Result<Vec<f32>> {
    let gap = (SAMPLE_RATE * GAP_MS / 1000) as usize;
    let mut pcm: Vec<f32> = Vec::new();
    for (i, (voice, spoken)) in turns.iter().enumerate() {
        if i > 0 {
            pcm.resize(pcm.len() + gap, 0.0);
        }
        for chunk in synth.stream(spoken, voice)? {
            pcm.extend_from_slice(&chunk?);
        }
    }
    Ok(pcm)
}

/// Encode mono f32 PCM at `rate` Hz as MP3 (48 kbit/s).
pub(crate) fn mp3(pcm: &[f32], rate: u32) -> anyhow::Result<Vec<u8>> {
    let mut b = Builder::new().ok_or_else(|| anyhow::anyhow!("lame init"))?;
    b.set_num_channels(1)
        .map_err(|e| anyhow::anyhow!("lame: {e:?}"))?;
    b.set_sample_rate(rate)
        .map_err(|e| anyhow::anyhow!("lame: {e:?}"))?;
    b.set_brate(Bitrate::Kbps48)
        .map_err(|e| anyhow::anyhow!("lame: {e:?}"))?;
    b.set_quality(Quality::Good)
        .map_err(|e| anyhow::anyhow!("lame: {e:?}"))?;
    let mut enc = b.build().map_err(|e| anyhow::anyhow!("lame: {e:?}"))?;
    let mut out = Vec::with_capacity(max_required_buffer_size(pcm.len()));
    let n = enc
        .encode(MonoPcm(pcm), out.spare_capacity_mut())
        .map_err(|e| anyhow::anyhow!("lame: {e:?}"))?;
    // SAFETY: `encode` initialised the first `n` bytes of the spare capacity.
    unsafe { out.set_len(n) };
    let n2 = enc
        .flush::<FlushNoGap>(out.spare_capacity_mut())
        .map_err(|e| anyhow::anyhow!("lame: {e:?}"))?;
    // SAFETY: `flush` initialised the next `n2` bytes.
    unsafe { out.set_len(n + n2) };
    Ok(out)
}

/// Encode mono f32 PCM at `rate` Hz as RFC 7845 Ogg Opus (48 kHz mono, 20 ms
/// frames, `OpusHead` + `OpusTags` pages, exact granule position and pre-skip).
///
/// Resamples to 48 kHz via `rubato` when `rate != 48_000`.
pub fn ogg_opus(pcm: &[f32], rate: u32) -> anyhow::Result<Vec<u8>> {
    if rate == 0 {
        anyhow::bail!("invalid sample rate 0");
    }
    let mut pcm48 = if pcm.is_empty() {
        Vec::new()
    } else if rate == OPUS_SAMPLE_RATE {
        pcm.to_vec()
    } else {
        crate::stt::resample(pcm.to_vec(), rate, OPUS_SAMPLE_RATE)?
    };
    let original_samples = pcm48.len() as u64;

    let mut enc = opus::Encoder::new(
        OPUS_SAMPLE_RATE,
        opus::Channels::Mono,
        opus::Application::Voip,
    )?;
    enc.set_bitrate(opus::Bitrate::Bits(OPUS_BITRATE))?;
    // Encoder runs at 48 kHz, so `get_lookahead()` is already in 48 kHz samples.
    let pre_skip = u16::try_from(enc.get_lookahead().unwrap_or(312).max(0)).unwrap_or(312);

    let serial = u32::from_le_bytes(*b"thwa");
    let mut pw = PacketWriter::new(Vec::new());
    pw.write_packet(
        opus_head(pre_skip, OPUS_SAMPLE_RATE),
        serial,
        PacketWriteEndInfo::EndPage,
        0,
    )?;
    pw.write_packet(opus_tags("theuth"), serial, PacketWriteEndInfo::EndPage, 0)?;

    // RFC 7845 §4.4: total decoded samples including pre-skip determines the
    // EOS granule so players trim the final zero-padded tail cleanly and
    // compute exact duration `(eos_granule - pre_skip) / 48_000`.
    let total_samples = (u64::from(pre_skip) + original_samples).max(1);
    let num_frames = usize::try_from(total_samples.div_ceil(OPUS_FRAME_SAMPLES as u64))
        .unwrap_or(1)
        .max(1);
    pcm48.resize(num_frames * OPUS_FRAME_SAMPLES, 0.0);

    let mut packet_buf = vec![0u8; OPUS_MAX_PACKET];
    let mut in_page = 0u32;
    for (idx, frame) in pcm48.as_chunks::<OPUS_FRAME_SAMPLES>().0.iter().enumerate() {
        let is_last = idx + 1 == num_frames;
        let n = enc.encode_float(frame, &mut packet_buf)?;
        let granule = if is_last {
            total_samples
        } else {
            (idx as u64 + 1) * OPUS_FRAME_SAMPLES as u64
        };
        in_page += 1;
        let end = if is_last {
            PacketWriteEndInfo::EndStream
        } else if in_page == OPUS_FRAMES_PER_PAGE {
            in_page = 0;
            PacketWriteEndInfo::EndPage
        } else {
            PacketWriteEndInfo::NormalPacket
        };
        pw.write_packet(packet_buf[..n].to_vec(), serial, end, granule)?;
    }
    pw.inner_mut().flush()?;
    Ok(pw.into_inner())
}

/// Computes a 64-byte amplitude waveform (`0..=100` per bucket) from mono PCM,
/// normalized to the clip's peak RMS bucket (all zeros for silence/empty input).
#[must_use]
pub fn waveform(pcm: &[f32]) -> Vec<u8> {
    if pcm.is_empty() {
        return vec![0u8; WAVEFORM_BUCKETS];
    }
    let len = pcm.len();
    let mut rms = [0.0_f64; WAVEFORM_BUCKETS];
    let mut peak = 0.0_f64;
    for (i, slot) in rms.iter_mut().enumerate() {
        let start = i * len / WAVEFORM_BUCKETS;
        let end = (((i + 1) * len) / WAVEFORM_BUCKETS).max(start + 1).min(len);
        let slice = &pcm[start..end];
        let mean_sq = slice
            .iter()
            .map(|&s| {
                let v = f64::from(s);
                v * v
            })
            .sum::<f64>()
            / slice.len() as f64;
        let val = mean_sq.sqrt();
        *slot = val;
        if val > peak {
            peak = val;
        }
    }
    if peak <= 1e-6 {
        return vec![0u8; WAVEFORM_BUCKETS];
    }
    rms.iter()
        .map(|&v| ((v / peak) * 100.0).round().clamp(0.0, 100.0) as u8)
        .collect()
}

/// `OpusHead` packet (RFC 7845 §5.1): version 1, mono, `pre_skip` at 48 kHz,
/// `input_rate`, 0 dB gain, channel mapping family 0.
fn opus_head(pre_skip: u16, input_rate: u32) -> Vec<u8> {
    let mut v = Vec::with_capacity(19);
    v.extend_from_slice(b"OpusHead");
    v.push(1); // version
    v.push(1); // mono
    v.extend_from_slice(&pre_skip.to_le_bytes());
    v.extend_from_slice(&input_rate.to_le_bytes());
    v.extend_from_slice(&0i16.to_le_bytes()); // output gain
    v.push(0); // channel mapping family
    v
}

/// `OpusTags` packet (RFC 7845 §5.2): vendor string, empty comment list.
fn opus_tags(vendor: &str) -> Vec<u8> {
    let mut v = Vec::with_capacity(16 + vendor.len());
    v.extend_from_slice(b"OpusTags");
    v.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
    v.extend_from_slice(vendor.as_bytes());
    v.extend_from_slice(&0u32.to_le_bytes());
    v
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use ogg::PacketReader;
    use parking_lot::Mutex;

    use super::*;
    use crate::speak::Pcm;

    #[test]
    fn encodes_a_second_of_tone() {
        let pcm: Vec<f32> = (0..24_000)
            .map(|i| (i as f32 * 440.0 * std::f32::consts::TAU / 24_000.0).sin() * 0.5)
            .collect();
        let bytes = super::mp3(&pcm, 24_000).unwrap();
        // 48 kbit/s ≈ 6 KB/s; allow for headers and the encoder's discretion.
        assert!((4_000..9_000).contains(&bytes.len()), "{}", bytes.len());
        assert_eq!(bytes[0], 0xFF, "no MP3 sync word");
    }

    #[test]
    fn ogg_opus_encodes_with_opus_head_tags_sane_granule_and_decodes_back() {
        let pcm: Vec<f32> = (0..24_000)
            .map(|i| (i as f32 * 440.0 * std::f32::consts::TAU / 24_000.0).sin() * 0.5)
            .collect();
        let bytes = ogg_opus(&pcm, 24_000).unwrap();
        assert_eq!(&bytes[..4], b"OggS");

        let mut reader = PacketReader::new(Cursor::new(bytes.clone()));
        let head = reader.read_packet_expected().unwrap();
        assert_eq!(head.data.len(), 19);
        assert_eq!(&head.data[..8], b"OpusHead");
        assert_eq!(head.data[8], 1, "version");
        assert_eq!(head.data[9], 1, "mono");
        let pre_skip = u16::from_le_bytes([head.data[10], head.data[11]]);
        assert!(pre_skip > 0, "pre_skip must reflect encoder lookahead");
        let input_rate =
            u32::from_le_bytes([head.data[12], head.data[13], head.data[14], head.data[15]]);
        assert_eq!(input_rate, 48_000);
        assert_eq!(head.absgp_page(), 0);
        assert!(head.last_in_page());

        let tags = reader.read_packet_expected().unwrap();
        assert_eq!(&tags.data[..8], b"OpusTags");
        assert!(tags.last_in_page());

        let mut packets = 0usize;
        let mut last = None;
        while let Some(p) = reader.read_packet().unwrap() {
            packets += 1;
            last = Some(p);
        }
        assert!(
            packets >= 50,
            "expected >= 50 20ms packets for 1s, got {packets}"
        );
        let last = last.expect("at least one audio packet");
        assert!(last.last_in_stream(), "final packet must carry EOS");
        // Duration from granule: `(eos_granule - pre_skip) / 48_000` ≈ 1.0 s.
        let played_samples = last.absgp_page().saturating_sub(u64::from(pre_skip));
        assert!(
            (46_000..=50_000).contains(&played_samples),
            "expected ~48000 samples after pre-skip, got {played_samples}"
        );

        // Round-trip decode through symphonia + libopus (`voice::decode`).
        let (decoded, decoded_rate) = crate::stt::decode(bytes, "ogg").unwrap();
        assert_eq!(decoded_rate, 48_000);
        assert!(decoded.len() >= 45_000, "decoded len {}", decoded.len());
        assert!(
            decoded.iter().any(|s| s.abs() > 0.1),
            "decoded audio is silent"
        );
    }

    #[test]
    fn ogg_opus_accepts_48khz_and_44100hz_inputs() {
        for (rate, samples) in [(48_000u32, 24_000usize), (44_100, 22_050), (16_000, 8_000)] {
            let pcm: Vec<f32> = (0..samples)
                .map(|i| (i as f32 * 330.0 * std::f32::consts::TAU / rate as f32).sin() * 0.4)
                .collect();
            let bytes = ogg_opus(&pcm, rate).unwrap();
            let mut reader = PacketReader::new(Cursor::new(bytes));
            let head = reader.read_packet_expected().unwrap();
            assert_eq!(&head.data[..8], b"OpusHead");
            let pre_skip = u16::from_le_bytes([head.data[10], head.data[11]]);
            let _tags = reader.read_packet_expected().unwrap();
            let mut last = None;
            while let Some(p) = reader.read_packet().unwrap() {
                last = Some(p);
            }
            let eos = last.unwrap();
            assert!(eos.last_in_stream());
            let played = eos.absgp_page().saturating_sub(u64::from(pre_skip));
            // 0.5 s ≈ 24_000 samples at 48 kHz.
            assert!(
                (22_000..=26_000).contains(&played),
                "rate={rate}: played={played}"
            );
        }
    }

    #[test]
    fn waveform_produces_64_bytes_within_0_to_100() {
        assert_eq!(waveform(&[]), vec![0u8; 64]);
        assert_eq!(waveform(&vec![0.0; 1024]), vec![0u8; 64]);

        // Linear amplitude ramp from 0.0 to 0.8: quiet at start, 100 at peak end.
        let ramp: Vec<f32> = (0..6_400).map(|i| (i as f32 / 6_400.0) * 0.8).collect();
        let wf = waveform(&ramp);
        assert_eq!(wf.len(), 64);
        assert!(wf.iter().all(|&b| b <= 100));
        assert!(wf[0] < wf[32] && wf[32] < wf[63], "expected ramp: {wf:?}");
        assert_eq!(wf[63], 100);
    }

    /// One frame of `1.0` per call; records the voice of every call.
    struct Stub(Mutex<Vec<String>>);

    impl Synthesizer for Stub {
        fn stream(&self, _spoken: &str, voice: &str) -> anyhow::Result<Pcm> {
            self.0.lock().push(voice.to_owned());
            Ok(Box::new(std::iter::once(Ok(vec![1.0; 1920]))))
        }
    }

    #[test]
    fn dialogue_switches_voice_per_turn_and_joins_with_350_ms_silences() {
        let stub = Stub(Mutex::new(Vec::new()));
        let turns = [
            ("alba".to_owned(), "Hello.".to_owned()),
            ("peter_yearsley".to_owned(), "Hi.".to_owned()),
            ("alba".to_owned(), "Bye.".to_owned()),
        ];
        let pcm = dialogue(&stub, &turns).unwrap();
        let gap = 24_000 * 350 / 1000;
        assert_eq!(pcm.len(), 3 * 1920 + 2 * gap);
        // Speech, silence, speech, silence, speech — in that order.
        assert!(pcm[..1920].iter().all(|s| *s == 1.0));
        assert!(pcm[1920..1920 + gap].iter().all(|s| *s == 0.0));
        assert!(pcm[1920 + gap..2 * 1920 + gap].iter().all(|s| *s == 1.0));
        assert!(pcm[pcm.len() - 1920..].iter().all(|s| *s == 1.0));
        assert_eq!(
            *stub.0.lock(),
            ["alba", "peter_yearsley", "alba"],
            "one synthesis per turn, in the turn's voice"
        );
        // One turn: no silence at all.
        assert_eq!(dialogue(&stub, &turns[..1]).unwrap().len(), 1920);
    }
}
