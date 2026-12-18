//! Apple ImageIO (macOS, iOS): HEIC/HEIF and every camera RAW the OS knows, decoded by the system codec. The
//! picture comes from `CGImageSourceCreateThumbnailAtIndex` with the EXIF/HEIF transform applied (no
//! `MaxPixelSize` = full size) and is drawn into an 8-bit sRGB RGBA bitmap, which also converts Display P3 and
//! wide-gamut sources to sRGB.

use std::ffi::c_void;

use image::RgbaImage;
use objc2_core_foundation::{
    CFBoolean, CFData, CFDictionary, CFNumber, CFRetained, CFString, CFType, CGPoint, CGRect,
    CGSize,
};
use objc2_core_graphics::{
    CGBitmapContextCreate, CGColorSpace, CGContext, CGImage, CGImageAlphaInfo, kCGColorSpaceSRGB,
};
use objc2_image_io::{
    CGImageSource, kCGImageSourceCreateThumbnailFromImageAlways,
    kCGImageSourceCreateThumbnailWithTransform, kCGImageSourceShouldCacheImmediately,
    kCGImageSourceThumbnailMaxPixelSize, kCGImageSourceTypeIdentifierHint,
};

use crate::Error;

pub(crate) fn decode(bytes: &[u8], max_edge: Option<u32>, uti: &str) -> Result<RgbaImage, Error> {
    let data = CFData::from_bytes(bytes);
    // Without a type hint ImageIO reads a TIFF-based RAW as the TIFF thumbnail in IFD0 (or finds nothing).
    let hint = CFString::from_str(uti);
    // SAFETY: the extern static is an immutable CFString.
    let hint_key = unsafe { kCGImageSourceTypeIdentifierHint };
    let src_opts: CFRetained<CFDictionary<CFString, CFType>> =
        CFDictionary::from_slices(&[hint_key], &[hint.as_ref()]);
    // SAFETY: the one option is the documented type-identifier hint (a CFString); ImageIO retains `data`.
    let src = unsafe { CGImageSource::with_data(&data, Some(src_opts.as_opaque())) }
        .ok_or_else(|| Error::Decode("ImageIO does not recognise the file".into()))?;
    // SAFETY: `src` is a valid image source.
    if unsafe { src.count() } == 0 {
        return Err(Error::Decode("ImageIO found no image in the file".into()));
    }
    let yes: &CFType = CFBoolean::new(true).as_ref();
    let edge = max_edge.map(|e| CFNumber::new_i32(i32::try_from(e).unwrap_or(i32::MAX)));
    // SAFETY: the extern statics are immutable CFStrings provided by ImageIO.
    let (always, transform, cache, max) = unsafe {
        (
            kCGImageSourceCreateThumbnailFromImageAlways,
            kCGImageSourceCreateThumbnailWithTransform,
            kCGImageSourceShouldCacheImmediately,
            kCGImageSourceThumbnailMaxPixelSize,
        )
    };
    let mut keys: Vec<&CFString> = vec![always, transform, cache];
    let mut values: Vec<&CFType> = vec![yes, yes, yes];
    if let Some(n) = edge.as_deref() {
        keys.push(max);
        values.push(n.as_ref());
    }
    let opts: CFRetained<CFDictionary<CFString, CFType>> =
        CFDictionary::from_slices(&keys, &values);
    // SAFETY: keys are ImageIO option names with the value types it documents (booleans, a number).
    let img = unsafe { src.thumbnail_at_index(primary(&src), Some(opts.as_opaque())) }
        .ok_or_else(|| Error::Decode("ImageIO could not decode the image".into()))?;
    to_rgba(&img)
}

fn primary(src: &CGImageSource) -> usize {
    // SAFETY: valid source; the index is within `count()` per ImageIO's contract.
    unsafe { src.primary_image_index() }
}

fn to_rgba(img: &CGImage) -> Result<RgbaImage, Error> {
    let w = CGImage::width(Some(img));
    let h = CGImage::height(Some(img));
    if w == 0 || h == 0 {
        return Err(Error::Decode("ImageIO returned an empty image".into()));
    }
    let (wu, hu) = (
        u32::try_from(w).map_err(|_| too_big())?,
        u32::try_from(h).map_err(|_| too_big())?,
    );
    let row = w.checked_mul(4).ok_or_else(too_big)?;
    let mut buf = vec![0u8; row.checked_mul(h).ok_or_else(too_big)?];
    // SAFETY: the extern static is an immutable CFString.
    let space = CGColorSpace::with_name(Some(unsafe { kCGColorSpaceSRGB }))
        .ok_or_else(|| Error::Decode("no sRGB colour space".into()))?;
    // SAFETY: `buf` is `row * h` bytes and outlives `ctx`; RGBA8 premultiplied-last is a supported layout.
    let ctx: CFRetained<CGContext> = unsafe {
        CGBitmapContextCreate(
            buf.as_mut_ptr().cast::<c_void>(),
            w,
            h,
            8,
            row,
            Some(&space),
            CGImageAlphaInfo::PremultipliedLast.0,
        )
    }
    .ok_or_else(|| Error::Decode("could not create a bitmap context".into()))?;
    let rect = CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(w as f64, h as f64));
    CGContext::draw_image(Some(&ctx), rect, Some(img));
    drop(ctx);
    unpremultiply(&mut buf);
    RgbaImage::from_raw(wu, hu, buf).ok_or_else(|| Error::Decode("short bitmap".into()))
}

fn unpremultiply(buf: &mut [u8]) {
    for px in buf.as_chunks_mut::<4>().0 {
        let a = u16::from(px[3]);
        if a != 0 && a != 255 {
            for c in &mut px[..3] {
                *c = ((u16::from(*c) * 255 + a / 2) / a).min(255) as u8;
            }
        }
    }
}

fn too_big() -> Error {
    Error::TooLarge("decoded image is too large".into())
}
