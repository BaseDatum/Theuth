//! Single-stream codecs: a decoder per [`Codec`], a [`Guard`] that bounds what any decoder may produce
//! (deadline, absolute cap, ratio cap) and [`decompress`] for callers that want the bytes.

use std::io::{self, Read};

use serde::Serialize;

use crate::{CappedBuf, Codec, Limits, is_cap_reached};

/// Most bytes a Unix `.Z` stream is decoded to (its decoder is whole-buffer, not streaming).
const COMPRESS_MAX: u64 = 256 << 20;

/// A streaming decoder for `codec` over `r`.
pub fn decoder<'a>(codec: Codec, r: Box<dyn Read + 'a>) -> io::Result<Box<dyn Read + 'a>> {
    Ok(match codec {
        Codec::Gzip => Box::new(flate2::read::MultiGzDecoder::new(r)),
        Codec::Bzip2 => Box::new(bzip2::read::MultiBzDecoder::new(r)),
        Codec::Xz => Box::new(lzma_rust2::XzReader::new(r, true)),
        // 1 GiB dictionary ceiling: a forged header cannot make the decoder allocate more.
        Codec::Lzma => Box::new(
            lzma_rust2::LzmaReader::new_mem_limit(r, 1 << 20, None).map_err(io::Error::other)?,
        ),
        Codec::Zstd => {
            Box::new(ruzstd::decoding::StreamingDecoder::new(r).map_err(io::Error::other)?)
        }
        Codec::Compress => {
            let mut input = Vec::new();
            r.take(COMPRESS_MAX).read_to_end(&mut input)?;
            let mut arc =
                unarc_rs::z::ZArchive::new(io::Cursor::new(input)).map_err(io::Error::other)?;
            Box::new(io::Cursor::new(
                arc.read_with_limit(Some(COMPRESS_MAX))
                    .map_err(io::Error::other)?,
            ))
        }
    })
}

/// A reader bounding what its inner decoder produces: [`Limits::deadline`], [`Limits::max_unpacked`] and,
/// past 1 MiB of output, [`Limits::max_ratio`] against `input_len`.
pub struct Guard<'a> {
    inner: Box<dyn Read + 'a>,
    limits: Limits,
    input_len: u64,
    out: u64,
}

impl<'a> Guard<'a> {
    /// Guard `inner`, whose compressed input is `input_len` bytes.
    pub fn new(inner: Box<dyn Read + 'a>, limits: Limits, input_len: u64) -> Self {
        Guard {
            inner,
            limits,
            input_len,
            out: 0,
        }
    }
}

impl Read for Guard<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.limits.check()?;
        let n = self.inner.read(buf)?;
        self.out += n as u64;
        if self.out > self.limits.max_unpacked {
            return Err(io::Error::other(format!(
                "decompression bomb guard: more than {} bytes unpacked",
                self.limits.max_unpacked
            )));
        }
        if self.out > 1 << 20 && self.out / self.input_len.max(1) > self.limits.max_ratio {
            return Err(io::Error::other(format!(
                "decompression bomb guard: ratio over {}:1 ({} bytes from {})",
                self.limits.max_ratio, self.out, self.input_len
            )));
        }
        Ok(n)
    }
}

/// A decompressed stream.
#[derive(Clone, Debug, Serialize)]
pub struct Decoded {
    /// The first `cap` bytes.
    #[serde(skip)]
    pub bytes: Vec<u8>,
    /// There was more than `cap`.
    pub truncated: bool,
    /// Bytes decoded (stops counting shortly past `cap`).
    pub unpacked: u64,
}

/// Decode `src` (`input_len` compressed bytes) as `codec`, keeping the first `cap` bytes.
pub fn decompress(
    src: &mut dyn Read,
    codec: Codec,
    input_len: u64,
    cap: usize,
    limits: &Limits,
) -> anyhow::Result<Decoded> {
    let mut g = Guard::new(decoder(codec, Box::new(src))?, limits.clone(), input_len);
    let mut w = CappedBuf::new(cap);
    let truncated = match io::copy(&mut g, &mut w) {
        Ok(_) => false,
        Err(e) if is_cap_reached(&e) => true,
        Err(e) => return Err(anyhow::anyhow!("{} stream: {e}", codec.name())),
    };
    Ok(Decoded {
        truncated: truncated || w.seen > cap as u64,
        unpacked: w.seen,
        bytes: w.buf,
    })
}
