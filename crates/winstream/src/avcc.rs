//! Pure-Rust Annex-B → 4-byte length-prefixed AVCC/HVCC access-unit converter
//! and ISO/IEC 14496-15 `avcC` / `hvcC` extradata box builder (design 240 §2.1, §3.6).
//!
//! Shared by Windows Media Foundation, Linux GStreamer raw/Annex-B paths, and
//! `openh264` on both Linux and Windows so the §3.4 wire stream and WebCodecs
//! `VideoDecoder` stay identical across all platforms.

use crate::frame::{CodecKind, VideoConfigPayload};

/// H.264 NAL unit type: Coded slice of a non-IDR picture.
pub const NAL_H264_SLICE: u8 = 1;
/// H.264 NAL unit type: Coded slice of an IDR picture (keyframe).
pub const NAL_H264_IDR: u8 = 5;
/// H.264 NAL unit type: Supplemental enhancement information (SEI).
pub const NAL_H264_SEI: u8 = 6;
/// H.264 NAL unit type: Sequence parameter set (SPS).
pub const NAL_H264_SPS: u8 = 7;
/// H.264 NAL unit type: Picture parameter set (PPS).
pub const NAL_H264_PPS: u8 = 8;
/// H.264 NAL unit type: Access unit delimiter (AUD).
pub const NAL_H264_AUD: u8 = 9;

/// HEVC NAL unit type: IDR with RADL (`IDR_W_RADL`).
pub const NAL_HEVC_IDR_W_RADL: u8 = 19;
/// HEVC NAL unit type: IDR without leading pictures (`IDR_N_LP`).
pub const NAL_HEVC_IDR_N_LP: u8 = 20;
/// HEVC NAL unit type: Clean random access (`CRA_NUT`).
pub const NAL_HEVC_CRA: u8 = 21;
/// HEVC NAL unit type: Video parameter set (VPS).
pub const NAL_HEVC_VPS: u8 = 32;
/// HEVC NAL unit type: Sequence parameter set (SPS).
pub const NAL_HEVC_SPS: u8 = 33;
/// HEVC NAL unit type: Picture parameter set (PPS).
pub const NAL_HEVC_PPS: u8 = 34;
/// HEVC NAL unit type: Access unit delimiter (AUD).
pub const NAL_HEVC_AUD: u8 = 35;

/// Errors returned while converting Annex-B bitstreams or synthesizing `avcC`/`hvcC` boxes.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum AvccError {
    /// Missing required SPS NAL unit.
    #[error("missing SPS NAL unit")]
    MissingSps,
    /// Missing required PPS NAL unit.
    #[error("missing PPS NAL unit")]
    MissingPps,
    /// Missing required VPS NAL unit for HEVC.
    #[error("missing VPS NAL unit")]
    MissingVps,
    /// Parameter set NAL is truncated or malformed.
    #[error("malformed parameter set: {0}")]
    MalformedParameterSet(&'static str),
    /// Too many parameter sets for the ISO 14496-15 count field.
    #[error("parameter set count overflow: {0}")]
    TooManyParameterSets(&'static str),
    /// A single parameter set exceeds `u16::MAX` bytes.
    #[error("parameter set NAL length {0} exceeds 65535 bytes")]
    ParameterSetTooLarge(usize),
    /// Unsupported codec passed to [`AnnexBFramer`].
    #[error("Annex-B framing only applies to avc1 and hvc1, got jpeg")]
    UnsupportedCodec,
}

/// Output of framing one Annex-B access unit into 4-byte length-prefixed AVCC or HVCC bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FramedAccessUnit {
    /// 4-byte big-endian length-prefixed NAL units ready for WebCodecs `EncodedVideoChunk`.
    pub data: Vec<u8>,
    /// True when the access unit contains an H.264 IDR or HEVC IRAP/IDR slice.
    pub is_keyframe: bool,
    /// Present when parameter sets became available or changed, yielding a fresh `VideoConfig`.
    pub config: Option<VideoConfigPayload>,
}

/// Split an Annex-B byte stream into individual NAL units (without start codes).
///
/// Recognizes both 4-byte (`00 00 00 01`) and 3-byte (`00 00 01`) start codes,
/// preferring the 4-byte match when `00 00 00 01` appears so trailing zero bytes
/// are not misattributed to the preceding NAL.
#[must_use]
pub fn split_annex_b(data: &[u8]) -> Vec<&[u8]> {
    let mut nals = Vec::new();
    let len = data.len();

    // Locate first start code.
    let Some((_, mut nal_start)) = find_start_code(data, 0) else {
        return nals;
    };
    let mut i = nal_start;

    while let Some((sc_pos, after)) = find_start_code(data, i) {
        if sc_pos > nal_start {
            nals.push(&data[nal_start..sc_pos]);
        }
        nal_start = after;
        i = after;
    }

    if nal_start < len {
        nals.push(&data[nal_start..len]);
    }
    nals
}

/// Find the next Annex-B start code at or after `from`.
/// Returns `(start_code_begin, first_nal_byte_index)`.
///
/// Consumes any run of `>= 2` consecutive `0x00` bytes immediately preceding `0x01`
/// as a single start code (covering 3-byte `00 00 01`, 4-byte `00 00 00 01`, and
/// Annex-B `zero_byte`-padded prefixes like `00 00 00 00 01`).
fn find_start_code(data: &[u8], from: usize) -> Option<(usize, usize)> {
    let len = data.len();
    if len < 3 || from >= len {
        return None;
    }
    let mut i = from;
    while i + 2 < len {
        if data[i] == 0 {
            let run_start = i;
            let mut j = i;
            while j < len && data[j] == 0 {
                j += 1;
            }
            if j - run_start >= 2 && j < len && data[j] == 1 {
                return Some((run_start, j + 1));
            }
            i = j + 1;
        } else {
            i += 1;
        }
    }
    None
}

/// Pack NAL units into 4-byte big-endian length-prefixed AVCC/HVCC format.
#[must_use]
pub fn nals_to_length_prefixed(nals: &[&[u8]]) -> Vec<u8> {
    let total: usize = nals.iter().map(|n| 4 + n.len()).sum();
    let mut out = Vec::with_capacity(total);
    for nal in nals {
        out.extend_from_slice(&(nal.len() as u32).to_be_bytes());
        out.extend_from_slice(nal);
    }
    out
}

/// Extract the H.264 NAL unit type (`nal[0] & 0x1F`).
#[must_use]
pub fn h264_nal_type(nal: &[u8]) -> Option<u8> {
    nal.first().map(|&b| b & 0x1F)
}

/// Extract the HEVC NAL unit type (`(nal[0] >> 1) & 0x3F`).
#[must_use]
pub fn hevc_nal_type(nal: &[u8]) -> Option<u8> {
    if nal.len() < 2 {
        return None;
    }
    Some((nal[0] >> 1) & 0x3F)
}

/// Build an RFC 6381 `avc1.PPCCLL` codec string from a raw H.264 SPS NAL unit.
pub fn avc1_codec_string(sps: &[u8]) -> Result<String, AvccError> {
    if sps.len() < 4 {
        return Err(AvccError::MalformedParameterSet(
            "H.264 SPS shorter than 4 bytes",
        ));
    }
    Ok(format!("avc1.{:02X}{:02X}{:02X}", sps[1], sps[2], sps[3]))
}

/// Best-effort extraction of `(chroma_format_idc, bit_depth_luma_minus8, bit_depth_chroma_minus8)`
/// from a High-profile H.264 SPS NAL unit (`profile_idc` in `{100, 110, 122, 144}`), falling back
/// to 4:2:0 8-bit `(1, 0, 0)` when trailing fields are absent in minimal/synthetic SPS inputs.
fn parse_h264_high_profile_ext(sps: &[u8]) -> (u8, u8, u8) {
    let defaults = (1u8, 0u8, 0u8);
    if sps.len() <= 4 {
        return defaults;
    }
    let rbsp = ebsp_to_rbsp(&sps[4..]);
    let mut br = BitReader::new(&rbsp);
    let parsed = (|| -> Option<(u8, u8, u8)> {
        let _sps_id = br.read_ue()?;
        let chroma = br.read_ue()?;
        if chroma > 3 {
            return None;
        }
        if chroma == 3 {
            br.skip_bits(1)?; // separate_colour_plane_flag
        }
        let luma_m8 = br.read_ue()?;
        let chroma_m8 = br.read_ue()?;
        if luma_m8 > 7 || chroma_m8 > 7 {
            return None;
        }
        Some((chroma as u8, luma_m8 as u8, chroma_m8 as u8))
    })();
    parsed.unwrap_or(defaults)
}

/// Synthesize an ISO/IEC 14496-15 `AVCDecoderConfigurationRecord` (`avcC`) box
/// from raw H.264 SPS and PPS NAL units (without start codes).
pub fn build_avcc_box(sps_list: &[&[u8]], pps_list: &[&[u8]]) -> Result<Vec<u8>, AvccError> {
    let first_sps = sps_list.first().ok_or(AvccError::MissingSps)?;
    if first_sps.len() < 4 {
        return Err(AvccError::MalformedParameterSet(
            "H.264 SPS shorter than 4 bytes",
        ));
    }
    if pps_list.is_empty() {
        return Err(AvccError::MissingPps);
    }
    if sps_list.len() > 31 {
        return Err(AvccError::TooManyParameterSets("more than 31 H.264 SPS NALs"));
    }
    if pps_list.len() > 255 {
        return Err(AvccError::TooManyParameterSets(
            "more than 255 H.264 PPS NALs",
        ));
    }

    let profile_idc = first_sps[1];
    let has_high_ext = matches!(profile_idc, 100 | 110 | 122 | 144);
    let mut out = Vec::with_capacity(
        7 + usize::from(has_high_ext) * 4
            + sps_list.iter().map(|s| 2 + s.len()).sum::<usize>()
            + pps_list.iter().map(|p| 2 + p.len()).sum::<usize>(),
    );
    out.push(1); // configurationVersion
    out.push(profile_idc); // AVCProfileIndication
    out.push(first_sps[2]); // profile_compatibility
    out.push(first_sps[3]); // AVCLevelIndication
    out.push(0xFF); // reserved(6)=111111 | lengthSizeMinusOne(2)=3 (4-byte lengths)
    out.push(0xE0 | (sps_list.len() as u8 & 0x1F)); // reserved(3)=111 | numOfSequenceParameterSets
    for sps in sps_list {
        if sps.is_empty() {
            return Err(AvccError::MalformedParameterSet("empty H.264 SPS"));
        }
        let len = u16::try_from(sps.len()).map_err(|_| AvccError::ParameterSetTooLarge(sps.len()))?;
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(sps);
    }
    out.push(pps_list.len() as u8);
    for pps in pps_list {
        if pps.is_empty() {
            return Err(AvccError::MalformedParameterSet("empty H.264 PPS"));
        }
        let len = u16::try_from(pps.len()).map_err(|_| AvccError::ParameterSetTooLarge(pps.len()))?;
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(pps);
    }
    // ISO/IEC 14496-15 §5.3.3.1.2 High-profile chroma/bit-depth extension.
    if has_high_ext {
        let (chroma_format, bit_depth_luma_minus8, bit_depth_chroma_minus8) =
            parse_h264_high_profile_ext(first_sps);
        out.push(0xFC | (chroma_format & 0x03));
        out.push(0xF8 | (bit_depth_luma_minus8 & 0x07));
        out.push(0xF8 | (bit_depth_chroma_minus8 & 0x07));
        out.push(0x00); // numOfSequenceParameterSetExt
    }
    Ok(out)
}

/// Parsed fields from an HEVC SPS needed for `hvcC` and RFC 6381 `hvc1.*` strings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct HevcSpsInfo {
    general_profile_space: u8,
    general_tier_flag: u8,
    general_profile_idc: u8,
    general_profile_compatibility_flags: u32,
    general_constraint_indicator_flags: [u8; 6],
    general_level_idc: u8,
    chroma_format_idc: u8,
    bit_depth_luma_minus8: u8,
    bit_depth_chroma_minus8: u8,
    num_temporal_layers: u8,
    temporal_id_nested: u8,
}

/// Remove Annex-B emulation prevention bytes (`00 00 03` -> `00 00`) from a NAL payload.
fn ebsp_to_rbsp(ebsp: &[u8]) -> Vec<u8> {
    let mut rbsp = Vec::with_capacity(ebsp.len());
    let mut zeros = 0usize;
    for &b in ebsp {
        if zeros >= 2 && b == 0x03 {
            zeros = 0;
            continue;
        }
        rbsp.push(b);
        if b == 0 {
            zeros += 1;
        } else {
            zeros = 0;
        }
    }
    rbsp
}

struct BitReader<'a> {
    data: &'a [u8],
    bit_pos: usize,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, bit_pos: 0 }
    }

    fn read_bits(&mut self, count: usize) -> Option<u32> {
        if count == 0 {
            return Some(0);
        }
        if count > 32 || self.bit_pos + count > self.data.len() * 8 {
            return None;
        }
        let mut val = 0u32;
        for _ in 0..count {
            let byte = self.data[self.bit_pos / 8];
            let shift = 7 - (self.bit_pos % 8);
            val = (val << 1) | u32::from((byte >> shift) & 1);
            self.bit_pos += 1;
        }
        Some(val)
    }

    fn skip_bits(&mut self, count: usize) -> Option<()> {
        if self.bit_pos + count > self.data.len() * 8 {
            return None;
        }
        self.bit_pos += count;
        Some(())
    }

    fn read_ue(&mut self) -> Option<u32> {
        let mut leading_zeros = 0usize;
        while self.read_bits(1)? == 0 {
            leading_zeros += 1;
            if leading_zeros > 31 {
                return None;
            }
        }
        if leading_zeros == 0 {
            return Some(0);
        }
        let rest = self.read_bits(leading_zeros)?;
        Some((1u32 << leading_zeros) - 1 + rest)
    }
}

fn parse_hevc_sps(sps: &[u8]) -> Result<HevcSpsInfo, AvccError> {
    if sps.len() < 15 {
        return Err(AvccError::MalformedParameterSet(
            "HEVC SPS shorter than minimum header + profile_tier_level",
        ));
    }
    let rbsp = ebsp_to_rbsp(&sps[2..]);
    let mut br = BitReader::new(&rbsp);
    let _vps_id = br
        .read_bits(4)
        .ok_or(AvccError::MalformedParameterSet("HEVC SPS truncated at vps_id"))?;
    let max_sub_layers_minus1 = br
        .read_bits(3)
        .ok_or(AvccError::MalformedParameterSet("HEVC SPS truncated at max_sub_layers"))?
        as u8;
    let temporal_id_nested = br
        .read_bits(1)
        .ok_or(AvccError::MalformedParameterSet("HEVC SPS truncated at temporal_id_nesting"))?
        as u8;

    // profile_tier_level(1, max_sub_layers_minus1)
    let general_profile_space = br
        .read_bits(2)
        .ok_or(AvccError::MalformedParameterSet("HEVC SPS truncated at profile_space"))?
        as u8;
    let general_tier_flag = br
        .read_bits(1)
        .ok_or(AvccError::MalformedParameterSet("HEVC SPS truncated at tier_flag"))?
        as u8;
    let general_profile_idc = br
        .read_bits(5)
        .ok_or(AvccError::MalformedParameterSet("HEVC SPS truncated at profile_idc"))?
        as u8;
    let general_profile_compatibility_flags = br
        .read_bits(32)
        .ok_or(AvccError::MalformedParameterSet("HEVC SPS truncated at compat_flags"))?;
    let mut general_constraint_indicator_flags = [0u8; 6];
    for slot in &mut general_constraint_indicator_flags {
        *slot = br
            .read_bits(8)
            .ok_or(AvccError::MalformedParameterSet("HEVC SPS truncated at constraint_flags"))?
            as u8;
    }
    let general_level_idc = br
        .read_bits(8)
        .ok_or(AvccError::MalformedParameterSet("HEVC SPS truncated at level_idc"))?
        as u8;

    // Default 4:2:0 8-bit values if optional tail fields are omitted in synthetic SPS test data.
    let mut chroma_format_idc = 1u8;
    let mut bit_depth_luma_minus8 = 0u8;
    let mut bit_depth_chroma_minus8 = 0u8;

    // Best-effort parse past sub-layer flags to read chroma_format_idc and bit depths.
    let tail_ok = (|| -> Option<()> {
        let mut sub_profile_present = [false; 8];
        let mut sub_level_present = [false; 8];
        let sub_layers = usize::from(max_sub_layers_minus1).min(7);
        for i in 0..sub_layers {
            sub_profile_present[i] = br.read_bits(1)? != 0;
            sub_level_present[i] = br.read_bits(1)? != 0;
        }
        if max_sub_layers_minus1 > 0 {
            for _ in sub_layers..8 {
                br.skip_bits(2)?;
            }
        }
        for i in 0..sub_layers {
            if sub_profile_present[i] {
                br.skip_bits(88)?;
            }
            if sub_level_present[i] {
                br.skip_bits(8)?;
            }
        }
        let _sps_id = br.read_ue()?;
        let chroma = br.read_ue()?;
        chroma_format_idc = (chroma as u8) & 0x03;
        if chroma == 3 {
            br.skip_bits(1)?;
        }
        let _width = br.read_ue()?;
        let _height = br.read_ue()?;
        if br.read_bits(1)? != 0 {
            let _ = (br.read_ue()?, br.read_ue()?, br.read_ue()?, br.read_ue()?);
        }
        bit_depth_luma_minus8 = (br.read_ue()? as u8) & 0x07;
        bit_depth_chroma_minus8 = (br.read_ue()? as u8) & 0x07;
        Some(())
    })();
    let _ = tail_ok;

    Ok(HevcSpsInfo {
        general_profile_space,
        general_tier_flag,
        general_profile_idc,
        general_profile_compatibility_flags,
        general_constraint_indicator_flags,
        general_level_idc,
        chroma_format_idc,
        bit_depth_luma_minus8,
        bit_depth_chroma_minus8,
        num_temporal_layers: max_sub_layers_minus1.saturating_add(1).min(7),
        temporal_id_nested,
    })
}

/// Build an RFC 6381 `hvc1.*` codec string from a raw HEVC SPS NAL unit
/// (ISO/IEC 14496-15 Annex E.3, e.g. `"hvc1.1.6.L123.B0"`).
pub fn hvc1_codec_string(sps: &[u8]) -> Result<String, AvccError> {
    let info = parse_hevc_sps(sps)?;
    let space = match info.general_profile_space {
        1 => "A",
        2 => "B",
        3 => "C",
        _ => "",
    };
    let compat_rev = info.general_profile_compatibility_flags.reverse_bits();
    let tier = if info.general_tier_flag != 0 { 'H' } else { 'L' };
    let mut s = format!(
        "hvc1.{space}{}.{compat_rev:X}.{tier}{}",
        info.general_profile_idc, info.general_level_idc
    );
    // Append constraint indicator bytes up to the last non-zero byte.
    let last_nonzero = info
        .general_constraint_indicator_flags
        .iter()
        .rposition(|&b| b != 0);
    if let Some(last) = last_nonzero {
        for &b in &info.general_constraint_indicator_flags[..=last] {
            use std::fmt::Write as _;
            let _ = write!(s, ".{b:02X}");
        }
    }
    Ok(s)
}

/// Synthesize an ISO/IEC 14496-15 `HEVCDecoderConfigurationRecord` (`hvcC`) box
/// from raw HEVC VPS, SPS, and PPS NAL units (without start codes).
pub fn build_hvcc_box(
    vps_list: &[&[u8]],
    sps_list: &[&[u8]],
    pps_list: &[&[u8]],
) -> Result<Vec<u8>, AvccError> {
    if vps_list.is_empty() {
        return Err(AvccError::MissingVps);
    }
    let first_sps = sps_list.first().ok_or(AvccError::MissingSps)?;
    if pps_list.is_empty() {
        return Err(AvccError::MissingPps);
    }
    let info = parse_hevc_sps(first_sps)?;

    let arrays: [(u8, &[&[u8]]); 3] = [
        (NAL_HEVC_VPS, vps_list),
        (NAL_HEVC_SPS, sps_list),
        (NAL_HEVC_PPS, pps_list),
    ];

    let mut out = Vec::with_capacity(64);
    out.push(1); // configurationVersion
    out.push(
        ((info.general_profile_space & 0x03) << 6)
            | ((info.general_tier_flag & 0x01) << 5)
            | (info.general_profile_idc & 0x1F),
    );
    out.extend_from_slice(&info.general_profile_compatibility_flags.to_be_bytes());
    out.extend_from_slice(&info.general_constraint_indicator_flags);
    out.push(info.general_level_idc);
    out.extend_from_slice(&0xF000u16.to_be_bytes()); // reserved(4)=1111 | min_spatial_segmentation_idc(12)=0
    out.push(0xFC); // reserved(6)=111111 | parallelismType(2)=0
    out.push(0xFC | (info.chroma_format_idc & 0x03));
    out.push(0xF8 | (info.bit_depth_luma_minus8 & 0x07));
    out.push(0xF8 | (info.bit_depth_chroma_minus8 & 0x07));
    out.extend_from_slice(&0u16.to_be_bytes()); // avgFrameRate = 0
    out.push(
        ((info.num_temporal_layers & 0x07) << 3)
            | ((info.temporal_id_nested & 0x01) << 2)
            | 0x03, // lengthSizeMinusOne = 3 (4-byte lengths)
    );
    out.push(arrays.len() as u8);

    for (nal_type, nals) in arrays {
        let count = u16::try_from(nals.len())
            .map_err(|_| AvccError::TooManyParameterSets("HEVC NAL array count > 65535"))?;
        out.push(0x80 | (nal_type & 0x3F)); // array_completeness=1 | reserved=0 | NAL_unit_type
        out.extend_from_slice(&count.to_be_bytes());
        for nal in nals {
            if nal.is_empty() {
                return Err(AvccError::MalformedParameterSet("empty HEVC parameter set"));
            }
            let len =
                u16::try_from(nal.len()).map_err(|_| AvccError::ParameterSetTooLarge(nal.len()))?;
            out.extend_from_slice(&len.to_be_bytes());
            out.extend_from_slice(nal);
        }
    }

    Ok(out)
}

/// Stateless conversion of a single H.264 Annex-B access unit into AVCC framing.
///
/// Extracts SPS/PPS into `config` (when both are present in this access unit),
/// strips AUD/SPS/PPS from the length-prefixed sample payload, and detects IDR slices.
pub fn annex_b_to_avcc(annex_b: &[u8]) -> Result<FramedAccessUnit, AvccError> {
    let mut framer = AnnexBFramer::new(CodecKind::Avc1)?;
    framer.push_annex_b(annex_b)
}

/// Stateless conversion of a single HEVC Annex-B access unit into HVCC framing.
///
/// Extracts VPS/SPS/PPS into `config` (when all three are present in this access unit),
/// strips AUD/VPS/SPS/PPS from the length-prefixed sample payload, and detects IRAP/IDR slices.
pub fn annex_b_to_hvcc(annex_b: &[u8]) -> Result<FramedAccessUnit, AvccError> {
    let mut framer = AnnexBFramer::new(CodecKind::Hvc1)?;
    framer.push_annex_b(annex_b)
}

/// Stateful Annex-B → AVCC/HVCC framer that remembers parameter sets across frames
/// and emits a [`VideoConfigPayload`] whenever parameter sets first become complete
/// or change (e.g. on resolution/profile changes).
#[derive(Clone, Debug)]
pub struct AnnexBFramer {
    codec: CodecKind,
    vps: Vec<Vec<u8>>,
    sps: Vec<Vec<u8>>,
    pps: Vec<Vec<u8>>,
    last_emitted_config: Option<VideoConfigPayload>,
}

impl AnnexBFramer {
    /// Create a new framer for `CodecKind::Avc1` or `CodecKind::Hvc1`.
    pub fn new(codec: CodecKind) -> Result<Self, AvccError> {
        if codec == CodecKind::Jpeg {
            return Err(AvccError::UnsupportedCodec);
        }
        Ok(Self {
            codec,
            vps: Vec::new(),
            sps: Vec::new(),
            pps: Vec::new(),
            last_emitted_config: None,
        })
    }

    /// Return the latest synthesized [`VideoConfigPayload`], if parameter sets are complete.
    #[must_use]
    pub fn current_config(&self) -> Option<&VideoConfigPayload> {
        self.last_emitted_config.as_ref()
    }

    /// Ingest out-of-band Annex-B parameter sets (e.g. Media Foundation `MF_MT_MPEG_SEQUENCE_HEADER`).
    /// Returns `Some(VideoConfigPayload)` if parameter sets are complete and new/changed.
    pub fn push_parameter_sets(
        &mut self,
        annex_b: &[u8],
    ) -> Result<Option<VideoConfigPayload>, AvccError> {
        let framed = self.push_annex_b(annex_b)?;
        Ok(framed.config)
    }

    /// Convert one Annex-B access unit into 4-byte BE length-prefixed AVCC/HVCC bytes.
    pub fn push_annex_b(&mut self, annex_b: &[u8]) -> Result<FramedAccessUnit, AvccError> {
        let nals = split_annex_b(annex_b);
        match self.codec {
            CodecKind::Avc1 => self.frame_avc(&nals),
            CodecKind::Hvc1 => self.frame_hevc(&nals),
            CodecKind::Jpeg => Err(AvccError::UnsupportedCodec),
        }
    }

    fn frame_avc(&mut self, nals: &[&[u8]]) -> Result<FramedAccessUnit, AvccError> {
        let mut new_sps: Vec<Vec<u8>> = Vec::new();
        let mut new_pps: Vec<Vec<u8>> = Vec::new();
        let mut sample_nals: Vec<&[u8]> = Vec::with_capacity(nals.len());
        let mut is_keyframe = false;

        for &nal in nals {
            match h264_nal_type(nal) {
                Some(NAL_H264_SPS) => new_sps.push(nal.to_vec()),
                Some(NAL_H264_PPS) => new_pps.push(nal.to_vec()),
                Some(NAL_H264_AUD) => {}
                Some(NAL_H264_IDR) => {
                    is_keyframe = true;
                    sample_nals.push(nal);
                }
                Some(_) => sample_nals.push(nal),
                None => {}
            }
        }

        if !new_sps.is_empty() {
            self.sps = new_sps;
        }
        if !new_pps.is_empty() {
            self.pps = new_pps;
        }

        let config = if !self.sps.is_empty() && !self.pps.is_empty() {
            let sps_refs: Vec<&[u8]> = self.sps.iter().map(Vec::as_slice).collect();
            let pps_refs: Vec<&[u8]> = self.pps.iter().map(Vec::as_slice).collect();
            let candidate = VideoConfigPayload {
                codec: avc1_codec_string(sps_refs[0])?,
                extradata: build_avcc_box(&sps_refs, &pps_refs)?,
            };
            if self.last_emitted_config.as_ref() != Some(&candidate) {
                self.last_emitted_config = Some(candidate.clone());
                Some(candidate)
            } else {
                None
            }
        } else {
            None
        };

        Ok(FramedAccessUnit {
            data: nals_to_length_prefixed(&sample_nals),
            is_keyframe,
            config,
        })
    }

    fn frame_hevc(&mut self, nals: &[&[u8]]) -> Result<FramedAccessUnit, AvccError> {
        let mut new_vps: Vec<Vec<u8>> = Vec::new();
        let mut new_sps: Vec<Vec<u8>> = Vec::new();
        let mut new_pps: Vec<Vec<u8>> = Vec::new();
        let mut sample_nals: Vec<&[u8]> = Vec::with_capacity(nals.len());
        let mut is_keyframe = false;

        for &nal in nals {
            match hevc_nal_type(nal) {
                Some(NAL_HEVC_VPS) => new_vps.push(nal.to_vec()),
                Some(NAL_HEVC_SPS) => new_sps.push(nal.to_vec()),
                Some(NAL_HEVC_PPS) => new_pps.push(nal.to_vec()),
                Some(NAL_HEVC_AUD) => {}
                Some(t) if (16..=21).contains(&t) => {
                    is_keyframe = true;
                    sample_nals.push(nal);
                }
                Some(_) => sample_nals.push(nal),
                None => {}
            }
        }

        if !new_vps.is_empty() {
            self.vps = new_vps;
        }
        if !new_sps.is_empty() {
            self.sps = new_sps;
        }
        if !new_pps.is_empty() {
            self.pps = new_pps;
        }

        let config = if !self.vps.is_empty() && !self.sps.is_empty() && !self.pps.is_empty() {
            let vps_refs: Vec<&[u8]> = self.vps.iter().map(Vec::as_slice).collect();
            let sps_refs: Vec<&[u8]> = self.sps.iter().map(Vec::as_slice).collect();
            let pps_refs: Vec<&[u8]> = self.pps.iter().map(Vec::as_slice).collect();
            let candidate = VideoConfigPayload {
                codec: hvc1_codec_string(sps_refs[0])?,
                extradata: build_hvcc_box(&vps_refs, &sps_refs, &pps_refs)?,
            };
            if self.last_emitted_config.as_ref() != Some(&candidate) {
                self.last_emitted_config = Some(candidate.clone());
                Some(candidate)
            } else {
                None
            }
        } else {
            None
        };

        Ok(FramedAccessUnit {
            data: nals_to_length_prefixed(&sample_nals),
            is_keyframe,
            config,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_annex_b_handles_3_and_4_byte_start_codes() {
        let mut stream = Vec::new();
        stream.extend_from_slice(&[0, 0, 0, 1, 0x67, 0x64, 0x00, 0x28]); // 4-byte SPS
        stream.extend_from_slice(&[0, 0, 1, 0x68, 0xEE, 0x3C, 0x80]); // 3-byte PPS
        stream.extend_from_slice(&[0, 0, 0, 1, 0x65, 0x88, 0x84, 0x00]); // 4-byte IDR ending in 0x00

        let nals = split_annex_b(&stream);
        assert_eq!(nals.len(), 3);
        assert_eq!(nals[0], &[0x67, 0x64, 0x00, 0x28]);
        assert_eq!(nals[1], &[0x68, 0xEE, 0x3C, 0x80]);
        assert_eq!(nals[2], &[0x65, 0x88, 0x84, 0x00]);
    }

    #[test]
    fn split_annex_b_handles_zero_run_padded_start_codes() {
        let mut stream = Vec::new();
        stream.extend_from_slice(&[0, 0, 0, 0, 0, 1, 0x67, 0x64, 0x00, 0x28]); // 6-byte zero-padded SPS
        stream.extend_from_slice(&[0, 0, 0, 0, 1, 0x68, 0xEE, 0x3C, 0x80]); // 5-byte zero-padded PPS
        stream.extend_from_slice(&[0, 0, 1, 0x65, 0x00, 0x00, 0x03, 0x01]); // EPB inside IDR

        let nals = split_annex_b(&stream);
        assert_eq!(nals.len(), 3);
        assert_eq!(nals[0], &[0x67, 0x64, 0x00, 0x28]);
        assert_eq!(nals[1], &[0x68, 0xEE, 0x3C, 0x80]);
        assert_eq!(nals[2], &[0x65, 0x00, 0x00, 0x03, 0x01]);
    }

    #[test]
    fn build_avcc_box_and_avc1_codec_string() {
        // High profile (0x64 = 100): appends 4-byte ISO/IEC 14496-15 §5.3.3.1.2 extension.
        // RBSP bytes after [0x67, 0x64, 0x00, 0x28]: 0xAC = 1010_1100 ->
        // sps_id=0 (1), chroma=1 (010), luma_m8=0 (1), chroma_m8=0 (1) -> 4:2:0 8-bit.
        let sps: &[u8] = &[0x67, 0x64, 0x00, 0x28, 0xAC, 0xD9];
        let pps: &[u8] = &[0x68, 0xEE, 0x3C, 0x80];

        assert_eq!(avc1_codec_string(sps).unwrap(), "avc1.640028");
        let avcc = build_avcc_box(&[sps], &[pps]).unwrap();
        assert_eq!(avcc[0], 1); // configurationVersion
        assert_eq!(&avcc[1..4], &[0x64, 0x00, 0x28]);
        assert_eq!(avcc[4], 0xFF); // 4-byte length prefix
        assert_eq!(avcc[5], 0xE1); // 1 SPS
        assert_eq!(u16::from_be_bytes([avcc[6], avcc[7]]), sps.len() as u16);
        assert_eq!(&avcc[8..8 + sps.len()], sps);
        let pps_idx = 8 + sps.len();
        assert_eq!(avcc[pps_idx], 1); // 1 PPS
        assert_eq!(
            u16::from_be_bytes([avcc[pps_idx + 1], avcc[pps_idx + 2]]),
            pps.len() as u16
        );
        assert_eq!(&avcc[pps_idx + 3..pps_idx + 3 + pps.len()], pps);
        assert_eq!(
            &avcc[pps_idx + 3 + pps.len()..],
            &[0xFD, 0xF8, 0xF8, 0x00]
        );

        // Baseline profile (0x42 = 66): no High-profile extension bytes.
        let base_sps: &[u8] = &[0x67, 0x42, 0xE0, 0x28, 0xDA];
        let base_avcc = build_avcc_box(&[base_sps], &[pps]).unwrap();
        let base_pps_idx = 8 + base_sps.len();
        assert_eq!(&base_avcc[base_pps_idx + 3..], pps);

        // High 10 4:2:2 (profile_idc = 122): parses non-default chroma=2 and 10-bit (minus8=2).
        // Bits: sps_id=0 (1), chroma=2 (011), luma_m8=2 (011), chroma_m8=2 (011), pad 000000
        // = 1011_0110 1100_0000 = 0xB6, 0xC0.
        let high422_sps: &[u8] = &[0x67, 122, 0x00, 0x28, 0xB6, 0xC0];
        let high422_avcc = build_avcc_box(&[high422_sps], &[pps]).unwrap();
        let ext_start = 8 + high422_sps.len() + 3 + pps.len();
        assert_eq!(
            &high422_avcc[ext_start..],
            &[0xFC | 2, 0xF8 | 2, 0xF8 | 2, 0x00]
        );
    }

    #[test]
    fn annex_b_to_avcc_extracts_config_and_frames_idr_and_delta() {
        let sps: &[u8] = &[0x67, 0x42, 0xE0, 0x28, 0xDA];
        let pps: &[u8] = &[0x68, 0xCE, 0x3C, 0x80];
        let idr: &[u8] = &[0x65, 0x88, 0x84, 0x21, 0xA0];
        let p_slice: &[u8] = &[0x41, 0x9A, 0x22, 0x11];

        let mut idr_au = Vec::new();
        idr_au.extend_from_slice(&[0, 0, 0, 1]);
        idr_au.extend_from_slice(sps);
        idr_au.extend_from_slice(&[0, 0, 1]);
        idr_au.extend_from_slice(pps);
        idr_au.extend_from_slice(&[0, 0, 0, 1]);
        idr_au.extend_from_slice(idr);

        let mut framer = AnnexBFramer::new(CodecKind::Avc1).unwrap();
        let framed_idr = framer.push_annex_b(&idr_au).unwrap();
        assert!(framed_idr.is_keyframe);
        let cfg = framed_idr.config.expect("expected VideoConfig on first IDR");
        assert_eq!(cfg.codec, "avc1.42E028");
        assert_eq!(cfg.extradata, build_avcc_box(&[sps], &[pps]).unwrap());
        assert_eq!(
            framed_idr.data,
            [&(idr.len() as u32).to_be_bytes()[..], idr].concat()
        );

        // Subsequent P-frame has no new config and is not a keyframe.
        let mut p_au = vec![0, 0, 0, 1];
        p_au.extend_from_slice(p_slice);
        let framed_p = framer.push_annex_b(&p_au).unwrap();
        assert!(!framed_p.is_keyframe);
        assert!(framed_p.config.is_none());
        assert_eq!(
            framed_p.data,
            [&(p_slice.len() as u32).to_be_bytes()[..], p_slice].concat()
        );
    }

    #[test]
    fn build_hvcc_box_and_hvc1_codec_string() {
        // Synthetic HEVC VPS, SPS (Main profile 1, compat 0x6000_0000, Main tier L, level 123,
        // constraint 0xB0 00 00 00 00 00), and PPS.
        let vps: &[u8] = &[0x40, 0x01, 0x0C, 0x01, 0xFF, 0xFF];
        let sps: &[u8] = &[
            0x42, 0x01, // HEVC NAL header: type = 33 (SPS)
            0x01, // vps_id=0 (4b), max_sub_layers_minus1=0 (3b), temporal_id_nesting=1 (1b)
            0x01, // general_profile_space=0 (2b), tier=0 (1b), profile_idc=1 (5b)
            0x60, 0x00, 0x00, 0x00, // general_profile_compatibility_flags = 0x60000000
            0xB0, 0x00, 0x00, 0x00, 0x00, 0x00, // general_constraint_indicator_flags
            123,  // general_level_idc = 123 (4.1)
        ];
        let pps: &[u8] = &[0x44, 0x01, 0xC1, 0x73, 0xD1, 0x89];

        assert_eq!(hvc1_codec_string(sps).unwrap(), "hvc1.1.6.L123.B0");

        let hvcc = build_hvcc_box(&[vps], &[sps], &[pps]).unwrap();
        assert_eq!(hvcc[0], 1); // configurationVersion
        assert_eq!(hvcc[1], 1); // space=0, tier=0, profile_idc=1
        assert_eq!(&hvcc[2..6], &[0x60, 0x00, 0x00, 0x00]);
        assert_eq!(&hvcc[6..12], &[0xB0, 0x00, 0x00, 0x00, 0x00, 0x00]);
        assert_eq!(hvcc[12], 123);
        assert_eq!(hvcc[21] & 0x03, 3); // 4-byte length prefix
        assert_eq!(hvcc[22], 3); // 3 arrays: VPS, SPS, PPS
        assert_eq!(hvcc[23], 0x80 | NAL_HEVC_VPS);

        // Full Annex-B -> HVCC conversion with IDR_W_RADL slice.
        let idr: &[u8] = &[NAL_HEVC_IDR_W_RADL << 1, 0x01, 0xAA, 0xBB];
        let mut au = Vec::new();
        for nal in [vps, sps, pps, idr] {
            au.extend_from_slice(&[0, 0, 0, 1]);
            au.extend_from_slice(nal);
        }
        let framed = annex_b_to_hvcc(&au).unwrap();
        assert!(framed.is_keyframe);
        let cfg = framed.config.expect("expected hvcC VideoConfig");
        assert_eq!(cfg.codec, "hvc1.1.6.L123.B0");
        assert_eq!(cfg.extradata, hvcc);
        assert_eq!(
            framed.data,
            [&(idr.len() as u32).to_be_bytes()[..], idr].concat()
        );
    }
}
