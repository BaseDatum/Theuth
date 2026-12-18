//! Pure-Rust Blosc (format v1/v2, as written by C-Blosc 1.x through numcodecs, zarr-python 2 and 3) decoder,
//! registered with zarrs as the `blosc` codec for Zarr v2 compressors and Zarr v3 codec chains. Decode only.
//!
//! Inner codecs: BloscLZ (own port), LZ4/LZ4HC (lz4_flex), Snappy (snap), Zlib (miniz_oxide), Zstd (ruzstd).
//! Filters: byte shuffle and bit shuffle. Blosc2 chunks (format version 3+) are rejected with a clear error.

use std::borrow::Cow;
use std::sync::{Arc, Once};
use zarrs::array::codec::api::{
    ArrayBytesRaw, BytesRepresentation, BytesToBytesCodecTraits, Codec, CodecError,
    CodecMetadataOptions, CodecOptions, CodecRuntimePluginV2, CodecRuntimePluginV3, CodecTraits,
    PartialDecoderCapability, PartialEncoderCapability, RecommendedConcurrency, register_codec_v2,
    register_codec_v3,
};
use zarrs::metadata::Configuration;
use zarrs::plugin::{ExtensionName, ZarrVersion};

const HEADER: usize = 16;
const FLAG_SHUFFLE: u8 = 0x01;
const FLAG_MEMCPYED: u8 = 0x02;
const FLAG_BITSHUFFLE: u8 = 0x04;
const FLAG_DONT_SPLIT: u8 = 0x10;

/// Register the codec with zarrs once per process (runtime plugins take precedence over compiled-in ones).
pub(crate) fn register() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        register_codec_v2(CodecRuntimePluginV2::new(
            |id| id == "blosc",
            |m| Ok(BloscDecoder::codec(m.configuration().clone())),
        ));
        register_codec_v3(CodecRuntimePluginV3::new(
            |name| name == "blosc" || name == "numcodecs.blosc",
            |m| {
                let conf = m
                    .to_typed_configuration::<Configuration>()
                    .unwrap_or_default();
                Ok(BloscDecoder::codec(conf))
            },
        ));
    });
}

/// Decode-only Blosc codec; keeps the stored configuration so metadata round-trips unchanged.
#[derive(Clone, Debug)]
struct BloscDecoder {
    configuration: Configuration,
}

impl BloscDecoder {
    fn codec(configuration: Configuration) -> Codec {
        Codec::BytesToBytes(Arc::new(BloscDecoder { configuration }))
    }
}

impl ExtensionName for BloscDecoder {
    fn name(&self, _version: ZarrVersion) -> Option<Cow<'static, str>> {
        Some(Cow::Borrowed("blosc"))
    }
}

impl CodecTraits for BloscDecoder {
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
    fn configuration(
        &self,
        _version: ZarrVersion,
        _options: &CodecMetadataOptions,
    ) -> Option<Configuration> {
        Some(self.configuration.clone())
    }
    fn partial_decoder_capability(&self) -> PartialDecoderCapability {
        PartialDecoderCapability {
            partial_read: false,
            partial_decode: false,
        }
    }
    fn partial_encoder_capability(&self) -> PartialEncoderCapability {
        PartialEncoderCapability {
            partial_encode: false,
        }
    }
}

impl BytesToBytesCodecTraits for BloscDecoder {
    fn into_dyn(self: Arc<Self>) -> Arc<dyn BytesToBytesCodecTraits> {
        self
    }
    fn recommended_concurrency(
        &self,
        _r: &BytesRepresentation,
    ) -> Result<RecommendedConcurrency, CodecError> {
        Ok(RecommendedConcurrency::new_maximum(1))
    }
    fn encoded_representation(&self, r: &BytesRepresentation) -> BytesRepresentation {
        r.size().map_or(BytesRepresentation::UnboundedSize, |s| {
            BytesRepresentation::BoundedSize(s + HEADER as u64)
        })
    }
    fn encode<'a>(
        &self,
        _v: ArrayBytesRaw<'a>,
        _o: &CodecOptions,
    ) -> Result<ArrayBytesRaw<'a>, CodecError> {
        Err(CodecError::Other(
            "blosc: this build decodes Blosc but does not write it".into(),
        ))
    }
    fn decode<'a>(
        &self,
        encoded: ArrayBytesRaw<'a>,
        _r: &BytesRepresentation,
        _o: &CodecOptions,
    ) -> Result<ArrayBytesRaw<'a>, CodecError> {
        decompress(&encoded)
            .map(Cow::Owned)
            .map_err(|e| CodecError::Other(format!("blosc: {e}")))
    }
}

#[derive(Debug)]
pub(crate) struct Header {
    pub version: u8,
    pub flags: u8,
    pub typesize: usize,
    pub nbytes: usize,
    pub blocksize: usize,
    pub cbytes: usize,
}

fn le32(b: &[u8], at: usize) -> Result<u32, String> {
    b.get(at..at + 4)
        .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
        .ok_or_else(|| "truncated buffer".to_string())
}

pub(crate) fn header(src: &[u8]) -> Result<Header, String> {
    if src.len() < HEADER {
        return Err(format!(
            "buffer of {} bytes is shorter than the 16-byte header",
            src.len()
        ));
    }
    let h = Header {
        version: src[0],
        flags: src[2],
        typesize: src[3] as usize,
        nbytes: le32(src, 4)? as usize,
        blocksize: le32(src, 8)? as usize,
        cbytes: le32(src, 12)? as usize,
    };
    if h.version == 0 || h.version > 2 {
        return Err(format!(
            "Blosc format version {} (Blosc2 chunks) is not supported; only Blosc 1.x frames",
            h.version
        ));
    }
    if h.cbytes > src.len() {
        return Err(format!(
            "header says {} compressed bytes, buffer has {}",
            h.cbytes,
            src.len()
        ));
    }
    if h.typesize == 0 {
        return Err("typesize 0".into());
    }
    Ok(h)
}

/// Decompress one Blosc 1.x frame.
pub(crate) fn decompress(src: &[u8]) -> Result<Vec<u8>, String> {
    let h = header(src)?;
    if h.flags & FLAG_MEMCPYED != 0 {
        return src
            .get(HEADER..HEADER + h.nbytes)
            .map(<[u8]>::to_vec)
            .ok_or_else(|| "truncated memcpy'd frame".to_string());
    }
    if h.nbytes == 0 {
        return Ok(Vec::new());
    }
    if h.blocksize == 0 {
        return Err("blocksize 0".into());
    }
    let compcode = h.flags >> 5;
    let nblocks = h.nbytes.div_ceil(h.blocksize);
    let leftover = h.nbytes % h.blocksize;
    let mut out = vec![0u8; h.nbytes];
    let mut tmp = vec![0u8; h.blocksize];
    for j in 0..nblocks {
        let start = le32(src, HEADER + 4 * j)? as usize;
        let last = j == nblocks - 1 && leftover > 0;
        let bsize = if last { leftover } else { h.blocksize };
        let dest = &mut out[j * h.blocksize..j * h.blocksize + bsize];
        let doshuffle = h.flags & FLAG_SHUFFLE != 0 && h.typesize > 1;
        let dobitshuffle = h.flags & FLAG_BITSHUFFLE != 0 && bsize >= h.typesize;
        let stage: &mut [u8] = if doshuffle || dobitshuffle {
            &mut tmp[..bsize]
        } else {
            &mut *dest
        };
        let nsplits = if h.flags & FLAG_DONT_SPLIT == 0 && !last {
            h.typesize
        } else {
            1
        };
        if bsize % nsplits != 0 {
            return Err(format!(
                "block {j}: {bsize} bytes do not split into {nsplits} streams"
            ));
        }
        let neblock = bsize / nsplits;
        let mut ip = start;
        for s in 0..nsplits {
            let cbytes = le32(src, ip)? as i32;
            ip += 4;
            let part = &mut stage[s * neblock..(s + 1) * neblock];
            if cbytes < 0 {
                return Err(format!(
                    "block {j}: negative stream size (Blosc2 run-length stream)"
                ));
            }
            let cbytes = cbytes as usize;
            let input = src
                .get(ip..ip + cbytes)
                .ok_or_else(|| format!("block {j}: stream runs past the buffer"))?;
            ip += cbytes;
            if cbytes == neblock {
                part.copy_from_slice(input);
                continue;
            }
            let n =
                inner_decompress(compcode, input, part).map_err(|e| format!("block {j}: {e}"))?;
            if n != neblock {
                return Err(format!(
                    "block {j}: stream decoded to {n} bytes, expected {neblock}"
                ));
            }
        }
        if doshuffle {
            unshuffle(h.typesize, &tmp[..bsize], dest);
        } else if dobitshuffle {
            bitunshuffle(h.typesize, &tmp[..bsize], dest);
        }
    }
    Ok(out)
}

fn inner_decompress(compcode: u8, input: &[u8], out: &mut [u8]) -> Result<usize, String> {
    match compcode {
        0 => blosclz_decompress(input, out),
        1 => lz4_flex::block::decompress_into(input, out).map_err(|e| format!("lz4: {e}")),
        2 => {
            let n = snap::raw::decompress_len(input).map_err(|e| format!("snappy: {e}"))?;
            if n > out.len() {
                return Err(format!("snappy: {n} bytes do not fit {}", out.len()));
            }
            snap::raw::Decoder::new()
                .decompress(input, out)
                .map_err(|e| format!("snappy: {e}"))
        }
        3 => {
            let v = miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(input, out.len())
                .map_err(|e| format!("zlib: {:?}", e.status))?;
            out[..v.len()].copy_from_slice(&v);
            Ok(v.len())
        }
        4 => {
            use std::io::Read;
            let mut d =
                ruzstd::decoding::StreamingDecoder::new(input).map_err(|e| format!("zstd: {e}"))?;
            let mut n = 0;
            while n < out.len() {
                match d.read(&mut out[n..]).map_err(|e| format!("zstd: {e}"))? {
                    0 => break,
                    k => n += k,
                }
            }
            Ok(n)
        }
        c => Err(format!("unknown Blosc compressor code {c}")),
    }
}

/// BloscLZ (FastLZ derivative) decoder, following c-blosc 1.21 `blosclz_decompress`.
fn blosclz_decompress(input: &[u8], out: &mut [u8]) -> Result<usize, String> {
    const MAX_DISTANCE: usize = 8191;
    let err = |m: &str| Err(format!("blosclz: {m}"));
    if input.is_empty() {
        return err("empty stream");
    }
    let mut ip = 0usize;
    let mut op = 0usize;
    let mut ctrl = (input[ip] & 31) as usize;
    ip += 1;
    loop {
        if ctrl >= 32 {
            let mut len = (ctrl >> 5) - 1;
            let mut ofs = (ctrl & 31) << 8;
            if len == 6 {
                loop {
                    let Some(&code) = input.get(ip) else {
                        return err("truncated match length");
                    };
                    ip += 1;
                    len += code as usize;
                    if code != 255 {
                        break;
                    }
                }
            }
            let Some(&code) = input.get(ip) else {
                return err("truncated match offset");
            };
            ip += 1;
            len += 3;
            // Distance back from `op` to the first byte to copy.
            let mut dist = ofs + code as usize + 1;
            if code == 255 && ofs == 31 << 8 {
                let (Some(&hi), Some(&lo)) = (input.get(ip), input.get(ip + 1)) else {
                    return err("truncated far offset");
                };
                ip += 2;
                ofs = ((hi as usize) << 8) + lo as usize;
                dist = ofs + MAX_DISTANCE + 1;
            }
            if op + len > out.len() {
                return err("match runs past the output");
            }
            if dist > op {
                return err("match reaches before the output start");
            }
            let from = op - dist;
            if dist >= len {
                out.copy_within(from..from + len, op);
            } else {
                for k in 0..len {
                    out[op + k] = out[from + k];
                }
            }
            op += len;
        } else {
            let n = ctrl + 1;
            if op + n > out.len() || ip + n > input.len() {
                return err("literal run past the buffer");
            }
            out[op..op + n].copy_from_slice(&input[ip..ip + n]);
            op += n;
            ip += n;
        }
        match input.get(ip) {
            Some(&c) => {
                ctrl = c as usize;
                ip += 1;
            }
            None => break,
        }
    }
    Ok(op)
}

/// Inverse of Blosc's byte shuffle: `src` holds byte 0 of every element, then byte 1, ...; trailing bytes as is.
fn unshuffle(typesize: usize, src: &[u8], dest: &mut [u8]) {
    let n = src.len() / typesize;
    for (b, plane) in src[..n * typesize].chunks_exact(n.max(1)).enumerate() {
        for (i, &v) in plane.iter().enumerate() {
            dest[i * typesize + b] = v;
        }
    }
    let tail = n * typesize;
    dest[tail..].copy_from_slice(&src[tail..]);
}

/// Inverse of bitshuffle (`bshuf_trans_bit_elem`): `src` is `typesize * 8` bit planes of `n` bits each (LSB first),
/// plane `b * 8 + k` holding bit `k` of byte `b` of every element. Blosc format v1/v2 bit-shuffles a block only when
/// its element count is a multiple of 8; other blocks are stored as is (trailing bytes past whole elements too).
fn bitunshuffle(typesize: usize, src: &[u8], dest: &mut [u8]) {
    let n = src.len() / typesize;
    if !n.is_multiple_of(8) {
        dest.copy_from_slice(src);
        return;
    }
    let row = n / 8;
    dest[..n * typesize].fill(0);
    for b in 0..typesize {
        for k in 0..8 {
            let plane = &src[(b * 8 + k) * row..(b * 8 + k + 1) * row];
            for (ib, &byte) in plane.iter().enumerate() {
                if byte == 0 {
                    continue;
                }
                for bit in 0..8 {
                    if byte >> bit & 1 != 0 {
                        dest[(ib * 8 + bit) * typesize + b] |= 1 << k;
                    }
                }
            }
        }
    }
    let tail = n * typesize;
    dest[tail..].copy_from_slice(&src[tail..]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shuffle_inverts() {
        // 3 elements of 4 bytes + 2 trailing bytes.
        let elems: Vec<u8> = (0u8..14).collect();
        let mut shuffled = vec![0u8; 14];
        for i in 0..3 {
            for b in 0..4 {
                shuffled[b * 3 + i] = elems[i * 4 + b];
            }
        }
        shuffled[12..].copy_from_slice(&elems[12..]);
        let mut back = vec![0u8; 14];
        unshuffle(4, &shuffled, &mut back);
        assert_eq!(back, elems);
    }

    #[test]
    fn bitshuffle_inverts() {
        // 8 u16 elements: element i has only bit (i % 16) set across its two bytes.
        let elems: Vec<u16> = (0..8).map(|i| 1u16 << (i * 2)).collect();
        let raw: Vec<u8> = elems.iter().flat_map(|v| v.to_le_bytes()).collect();
        let mut planes = vec![0u8; 16];
        for (i, &v) in elems.iter().enumerate() {
            for (bitpos, plane) in planes.iter_mut().enumerate() {
                if v >> bitpos & 1 != 0 {
                    *plane |= 1 << i; // plane b*8+k == bitpos for little-endian bytes
                }
            }
        }
        let mut back = vec![0u8; 16];
        bitunshuffle(2, &planes, &mut back);
        assert_eq!(back, raw);
    }

    #[test]
    fn rejects_blosc2_and_garbage() {
        assert!(
            decompress(&[4, 1, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 16, 0, 0, 0])
                .unwrap_err()
                .contains("Blosc2")
        );
        assert!(decompress(&[2, 1, 0]).is_err());
    }
}
