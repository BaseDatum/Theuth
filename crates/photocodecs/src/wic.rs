//! Windows Imaging Component: HEIC/HEIF (needs the "HEIF Image Extensions" + "HEVC Video Extensions" from the
//! Store) and camera RAW (the "Raw Image Extension"). The first frame is scaled (Fant) when an edge is asked for and
//! converted to 32-bit RGBA. WIC does not apply EXIF orientation; the caller does for RAW.

use image::RgbaImage;
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppRGBA, IWICBitmapSource, IWICImagingFactory,
    WICBitmapInterpolationModeFant, WICConvertBitmapSource, WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
};
use windows::core::Interface;

use crate::Error;

fn err(what: &str, e: windows::core::Error) -> Error {
    Error::Decode(format!("WIC {what}: {}", e.message()))
}

pub(crate) fn decode(bytes: &[u8], max_edge: Option<u32>) -> Result<RgbaImage, Error> {
    // SAFETY: COM calls on interfaces WIC returned; every buffer passed is sized for the call. A thread already
    // in another apartment returns RPC_E_CHANGED_MODE, which is fine for the in-proc factory.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| err("factory", e))?;
        let stream = factory.CreateStream().map_err(|e| err("stream", e))?;
        stream
            .InitializeFromMemory(bytes)
            .map_err(|e| err("stream", e))?;
        let decoder = factory
            .CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)
            .map_err(|e| err("no codec for this file", e))?;
        let frame = decoder.GetFrame(0).map_err(|e| err("frame", e))?;
        let (mut w, mut h) = (0u32, 0u32);
        frame.GetSize(&mut w, &mut h).map_err(|e| err("size", e))?;
        let mut source: IWICBitmapSource = frame.cast().map_err(|e| err("frame", e))?;
        if let Some(edge) = max_edge.filter(|e| w.max(h) > *e) {
            let (sw, sh) = crate::fit_size(w, h, edge);
            let scaler = factory.CreateBitmapScaler().map_err(|e| err("scaler", e))?;
            scaler
                .Initialize(&source, sw, sh, WICBitmapInterpolationModeFant)
                .map_err(|e| err("scale", e))?;
            source = scaler.cast().map_err(|e| err("scale", e))?;
            (w, h) = (sw, sh);
        }
        let rgba = WICConvertBitmapSource(&GUID_WICPixelFormat32bppRGBA, &source)
            .map_err(|e| err("convert", e))?;
        let stride = w
            .checked_mul(4)
            .ok_or_else(|| Error::TooLarge("image is too wide".into()))?;
        let len = usize::try_from(u64::from(stride) * u64::from(h))
            .map_err(|_| Error::TooLarge("image".into()))?;
        let mut buf = vec![0u8; len];
        rgba.CopyPixels(std::ptr::null(), stride, &mut buf)
            .map_err(|e| err("pixels", e))?;
        RgbaImage::from_raw(w, h, buf)
            .ok_or_else(|| Error::Decode("WIC returned a short buffer".into()))
    }
}
