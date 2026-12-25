//! Image limits per provider, applied to the request at send time.
//!
//! theuth has no size cap of its own on an attachment: the file is stored and
//! kept as the user gave it. What a provider will take is another matter, so
//! the request builder fits every image part of a request to the limits of the
//! adapter it goes to ([`limit_for`]) — scaled down with its aspect ratio kept
//! and re-encoded until it fits ([`tools::images::fit_to`]) — instead of
//! refusing it or letting the provider answer 400. Only the copy in the
//! request changes; the history row and the stored file stay the original.
//! Audio and other files are never transformed here.

use std::borrow::Cow;

use genai::adapter::AdapterKind;
use genai::chat::{Binary, BinarySource, ChatRequest, ContentPart};
use tools::images::{self, ImageLimit};

/// Raw bytes that base64-encode to at most `n` characters.
const fn raw_of_base64(n: u64) -> u64 {
    n / 4 * 3
}

/// Anthropic: "The maximum size per image is 10 MB (base64-encoded) on the
/// Claude API and Claude Models on Google Cloud" (5 MB on Amazon Bedrock, see
/// [`BEDROCK`]); "the maximum dimensions for each image are 8000x8000 px".
/// Supported formats: JPEG, PNG, GIF, and WebP.
/// The docs also set a stricter per-image dimension once a request holds more
/// than 20 images; that case is not special-cased. Decimal MB is read, the
/// lower of the two readings. Checked against the docs 2026-12-25.
/// <https://docs.anthropic.com/en/docs/build-with-claude/vision#evaluate-image-size>
const ANTHROPIC: ImageLimit = ImageLimit {
    max_bytes: raw_of_base64(10_000_000),
    max_edge: 8000,
    max_pixels: None,
    mimes: images::ALL_MIMES,
};

/// Claude on Amazon Bedrock: "5 MB (base64-encoded)" per image (same Anthropic
/// page as above); Bedrock's Converse limit of 8,000 px height and width is the
/// one the Nova guide gives. The older Converse figure, 3.75 MB, is this one as
/// raw bytes (5 MB of base64 = 3.75 MB), so the two agree. Bedrock Converse
/// accepts `png`, `jpeg`, `gif`, and `webp`.
/// <https://docs.anthropic.com/en/docs/build-with-claude/vision#evaluate-image-size>
/// and <https://docs.aws.amazon.com/nova/latest/userguide/modalities-image.html>.
const BEDROCK: ImageLimit = ImageLimit {
    max_bytes: raw_of_base64(5_000_000),
    max_edge: 8000,
    max_pixels: None,
    mimes: images::ALL_MIMES,
};

/// Vertex AI serves both Gemini (no GIF) and Claude (10 MB / 8000 px), so it
/// takes the intersection: Anthropic's size/edge cap and Gemini's media-type
/// allowlist (`NO_GIF_MIMES`).
const VERTEX: ImageLimit = ImageLimit {
    mimes: images::NO_GIF_MIMES,
    ..ANTHROPIC
};

/// Every adapter with no documented limit of its own (MiniMax, OpenRouter and
/// the other aggregators, which can route to Claude, Gemini, local servers, ...):
/// Bedrock's byte/edge caps with [`images::NO_GIF_MIMES`] so an image goes
/// through whatever sits behind.
const FALLBACK: ImageLimit = ImageLimit {
    mimes: images::NO_GIF_MIMES,
    ..BEDROCK
};

/// OpenAI (Chat Completions and Responses): the image input requirements give
/// "up to 512 MB total payload per request" and 1,500 images, no per-image
/// byte or pixel limit (the model resizes). Supported formats: PNG, JPEG, WebP,
/// and non-animated GIF (animated GIFs are flattened to still PNG at ingest).
/// The one number is the request payload, read in decimal MB as base64.
/// Checked 2026-12-25.
/// <https://platform.openai.com/docs/guides/images-vision#image-input-requirements>
const OPENAI: ImageLimit = ImageLimit {
    max_bytes: raw_of_base64(512 * 1000 * 1000),
    max_edge: u32::MAX,
    max_pixels: None,
    mimes: images::ALL_MIMES,
};

/// Gemini API: "Inline data: max file size 100 MB per request or payload" (raised
/// from 20 MB, Jan 2026); no per-image or pixel limit. Supported image MIME types:
/// `image/png`, `image/jpeg`, `image/webp` (plus HEIC/HEIF; GIF is not listed).
/// One image is held to the whole payload figure, read as base64. Checked 2026-12-25.
/// <https://ai.google.dev/gemini-api/docs/file-input-methods>
/// and <https://ai.google.dev/gemini-api/docs/image-understanding>.
const GEMINI: ImageLimit = ImageLimit {
    max_bytes: raw_of_base64(100 * 1000 * 1000),
    max_edge: u32::MAX,
    max_pixels: None,
    mimes: images::NO_GIF_MIMES,
};

/// Groq vision: checked 2026-12-25 against
/// <https://console.groq.com/docs/vision> and
/// <https://console.groq.com/docs/model/qwen/qwen3.8-27b>. The current docs
/// state only "Maximum allowed size for a request containing an image URL as
/// input is 20MB" (`MAX FILE SIZE: 20 MB` on the model card) and do not publish
/// a base64 request-size limit, pixel cap, or GIF support. Keep the conservative
/// 4 MB (base64) byte cap and 33 MP (33,177,600 px) limit from Groq's earlier
/// vision docs, and convert GIF via `NO_GIF_MIMES`.
const GROQ: ImageLimit = ImageLimit {
    max_bytes: raw_of_base64(4 * 1000 * 1000),
    max_edge: u32::MAX,
    max_pixels: Some(33_177_600),
    mimes: images::NO_GIF_MIMES,
};

/// xAI: "Maximum image size: 25 MiB per image", any pixel size; supported
/// image file types: JPEG, PNG, WebP, and ICO (no GIF). Checked 2026-12-25
/// (page last updated 2026-12-16). Read as base64.
/// <https://docs.x.ai/developers/model-capabilities/images/understanding>
const XAI: ImageLimit = ImageLimit {
    max_bytes: raw_of_base64(25 * 1024 * 1024),
    max_edge: u32::MAX,
    max_pixels: None,
    mimes: images::NO_GIF_MIMES,
};

/// Mistral: "The current file size limit is 10Mb." Supported formats: PNG,
/// JPEG, WebP, and GIF. Read as if it counts the base64 text. Checked 2026-12-25.
/// <https://docs.mistral.ai/capabilities/vision/>
const MISTRAL: ImageLimit = ImageLimit {
    max_bytes: raw_of_base64(10 * 1000 * 1000),
    max_edge: u32::MAX,
    max_pixels: None,
    mimes: images::ALL_MIMES,
};

/// What `kind` accepts of one image part. Vertex serves Gemini ("maximum inline
/// part size 256 MB", 30 MiB on non-migrated endpoints,
/// <https://cloud.google.com/vertex-ai/generative-ai/docs/multimodal/image-understanding>)
/// and Claude ("Claude Models on Google Cloud": 10 MB, the Anthropic page
/// above), so it takes the intersection ([`VERTEX`]).
#[must_use]
pub(crate) fn limit_for(kind: AdapterKind) -> ImageLimit {
    use AdapterKind::*;
    match kind {
        Anthropic => ANTHROPIC,
        Vertex => VERTEX,
        BedrockSigv4 | BedrockApi => BEDROCK,
        OpenAI | OpenAIResp => OPENAI,
        Gemini | GeminiIx => GEMINI,
        Groq => GROQ,
        Xai => XAI,
        Mistral => MISTRAL,
        _ => FALLBACK,
    }
}

/// Raw size of the base64 payload `data` (padding discounted).
fn raw_len(data: &str) -> u64 {
    let pad = data.bytes().rev().take(2).filter(|&c| c == b'=').count();
    (data.len() as u64 / 4 * 3).saturating_sub(pad as u64)
}

/// Longest base64 prefix (a multiple of 4 characters) decoded to read an
/// image header: PNG keeps its size in the first bytes, JPEG within the first
/// segments.
const HEADER_CHARS: usize = 128 * 1024;

fn base64_of(b: &Binary) -> Option<&str> {
    match &b.source {
        BinarySource::Base64(s) if b.is_image() => Some(&**s),
        _ => None,
    }
}

/// Whether the image part `b` needs fitting for `limit`: because its media type
/// is outside the provider's allowlist, its base64 length exceeds `max_bytes`,
/// or the pixel size in its header exceeds `max_edge`/`max_pixels`. Cheap —
/// nothing past the header is decoded.
fn over(b: &Binary, limit: &ImageLimit) -> bool {
    use base64::Engine as _;
    let Some(data) = base64_of(b) else {
        return false;
    };
    if !limit.admits_mime(&b.content_type) {
        return true;
    }
    if raw_len(data) > limit.max_bytes {
        return true;
    }
    if limit.max_edge == u32::MAX && limit.max_pixels.is_none() {
        return false;
    }
    let prefix = &data[..data.len().min(HEADER_CHARS) / 4 * 4];
    let Ok(head) = base64::engine::general_purpose::STANDARD.decode(prefix) else {
        return false;
    };
    // `exceeds` weighs the bytes it is given; only the header's dimensions matter here.
    images::exceeds(
        &head,
        &ImageLimit {
            max_bytes: u64::MAX,
            ..*limit
        },
    )
}

/// Calls `f` on every image of `req`: user-message parts and the pictures of tool results.
fn for_each_image(req: &mut ChatRequest, mut f: impl FnMut(&mut Binary)) {
    for part in req.messages.iter_mut().flat_map(|m| m.content.iter_mut()) {
        match part {
            ContentPart::Binary(b) if b.is_image() => f(b),
            ContentPart::ToolResponse(r) => r
                .images
                .iter_mut()
                .filter(|b| b.is_image())
                .for_each(&mut f),
            _ => {}
        }
    }
}

/// Whether any image in `req` is over the limit of `kind` (the cheap test
/// that decides whether [`fit_request`]'s decoding is worth a blocking thread).
#[must_use]
pub(crate) fn needs_fit(req: &mut ChatRequest, kind: AdapterKind) -> bool {
    let limit = limit_for(kind);
    let mut any = false;
    for_each_image(req, |b| any = any || over(b, &limit));
    any
}

/// Fit every image of `req` that is over the limit of `kind` to it: scaled
/// down, aspect ratio kept, re-encoded. An image within the limit is left as
/// it is, byte for byte. One log line per image changed. An image that cannot
/// be decoded (or would not fit at any size) stays as it is: the provider's
/// own error is the answer, as for any other file. A panic inside the decoder
/// is caught the same way: that image is sent as it is, with a warning, and the
/// turn goes on. Returns how many changed.
/// Blocking (decode and encode): callers run it on a blocking thread.
pub(crate) fn fit_request(req: &mut ChatRequest, kind: AdapterKind) -> usize {
    fit_request_with(req, kind, images::fit_to)
}

/// The image fitter [`fit_request`] runs ([`images::fit_to`]; a test's own).
type Fitter = for<'a> fn(&'a [u8], &ImageLimit) -> Result<images::Fitted<'a>, String>;

fn fit_request_with(req: &mut ChatRequest, kind: AdapterKind, fit: Fitter) -> usize {
    let limit = limit_for(kind);
    let mut changed = 0;
    for_each_image(req, |b| {
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            fit_binary(b, &limit, kind, fit)
        })) {
            Ok(c) => changed += usize::from(c),
            Err(_) => tracing::warn!(
                ?kind,
                "image decoder panicked while downscaling for the provider; sent as is"
            ),
        }
    });
    changed
}

/// [`fit_request`] for one image; whether it was replaced. `b` is written only
/// at the end, so a panic before that leaves it as it was.
fn fit_binary(b: &mut Binary, limit: &ImageLimit, kind: AdapterKind, fit: Fitter) -> bool {
    use base64::Engine as _;
    if !over(b, limit) {
        return false;
    }
    let Some(data) = base64_of(b) else {
        return false;
    };
    let Ok(raw) = base64::engine::general_purpose::STANDARD.decode(data) else {
        return false;
    };
    let fitted = match fit(&raw, limit) {
        Ok(f) => f,
        Err(e) => {
            tracing::warn!(?kind, error = %e, "image over the provider limit could not be downscaled; sent as is");
            return false;
        }
    };
    if matches!(fitted.bytes, Cow::Borrowed(_)) {
        if b.content_type.eq_ignore_ascii_case(fitted.mime) {
            return false;
        }
        b.content_type = fitted.mime.to_owned();
        return true;
    }
    let (sw, sh) = fitted.source;
    let (nw, nh) = fitted.scaled.unwrap_or(fitted.source);
    tracing::info!(
        ?kind,
        "image downscaled for the provider: {sw}x{sh} {} B -> {nw}x{nh} {} B ({})",
        raw.len(),
        fitted.bytes.len(),
        fitted.mime
    );
    let encoded = base64::engine::general_purpose::STANDARD.encode(&fitted.bytes);
    b.content_type = fitted.mime.to_owned();
    b.source = BinarySource::Base64(encoded.into());
    true
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use base64::Engine as _;
    use genai::chat::{ChatMessage, MessageContent};
    use image::{ImageFormat, Rgb, RgbImage};
    use runtime::SessionId;

    use super::*;
    use crate::frame::{Frame, Transport};

    fn encode(img: &RgbImage) -> Vec<u8> {
        let mut out = Cursor::new(Vec::new());
        img.write_to(&mut out, ImageFormat::Png).unwrap();
        out.into_inner()
    }

    /// `w`×`h` PNG of pseudo-random pixels: incompressible, so large.
    fn noise_png(w: u32, h: u32) -> Vec<u8> {
        let mut s = 0x9e37_79b9u32;
        encode(&RgbImage::from_fn(w, h, |_, _| {
            s ^= s << 13;
            s ^= s >> 17;
            s ^= s << 5;
            let [a, b, c, _] = s.to_le_bytes();
            Rgb([a, b, c])
        }))
    }

    fn user_with(png: &[u8]) -> ChatMessage {
        ChatMessage::user(MessageContent::from_parts(vec![
            ContentPart::Text("look".into()),
            ContentPart::Binary(Binary::from_base64(
                "image/png",
                base64::engine::general_purpose::STANDARD.encode(png),
                Some("shot.png".into()),
            )),
        ]))
    }

    /// The request the builder makes for a history of `msg`.
    fn request_for(msg: &ChatMessage, t: Transport) -> ChatRequest {
        let history = std::slice::from_ref(msg);
        let frame = Frame {
            tools: &[],
            system: "s",
            head: None,
            history,
            trailer: None,
            vision: true,
            strip_reasoning: false,
            max_tokens: None,
        };
        frame.request(t, SessionId::new(), None).0
    }

    fn image_of(req: &ChatRequest) -> (Vec<u8>, String) {
        let b = req
            .messages
            .iter()
            .flat_map(|m| m.content.parts())
            .find_map(|p| match p {
                ContentPart::Binary(b) => Some(b),
                _ => None,
            })
            .expect("an image part");
        let BinarySource::Base64(s) = &b.source else {
            panic!("base64 source")
        };
        (
            base64::engine::general_purpose::STANDARD
                .decode(&**s)
                .unwrap(),
            b.content_type.clone(),
        )
    }

    fn dims(bytes: &[u8]) -> (u32, u32) {
        image::ImageReader::new(Cursor::new(bytes))
            .with_guessed_format()
            .unwrap()
            .into_dimensions()
            .unwrap()
    }

    #[test]
    fn an_image_over_the_byte_limit_arrives_under_it_with_its_aspect_ratio() {
        // 2000×1500 noise is ~9 MB as PNG: over Anthropic's, Bedrock's, Groq's and Mistral's limits.
        let png = noise_png(2000, 1500);
        let kind = AdapterKind::Anthropic;
        let limit = limit_for(kind);
        assert!(png.len() as u64 > limit.max_bytes, "{}", png.len());
        let msg = user_with(&png);
        let mut req = request_for(&msg, Transport::Anthropic);

        assert!(needs_fit(&mut req, kind));
        assert_eq!(fit_request(&mut req, kind), 1);

        let (out, mime) = image_of(&req);
        assert!(out.len() as u64 <= limit.max_bytes, "{}", out.len());
        assert_eq!(mime, "image/jpeg");
        let (w, h) = dims(&out);
        assert!(w <= 2000 && h <= 1500, "{w}x{h}");
        // 4:3 kept, to a pixel of rounding.
        assert!(
            (i64::from(w) * 1500 - i64::from(h) * 2000).abs() <= 2000,
            "{w}x{h}"
        );
        // The history row the request was built from is still the original.
        let (kept, kept_mime) = image_of(&ChatRequest::new(vec![msg]));
        assert_eq!(kept, png);
        assert_eq!(kept_mime, "image/png");
    }

    #[test]
    fn an_image_over_the_pixel_limit_arrives_under_it_with_its_aspect_ratio() {
        // 10 000×200 is tiny as PNG but past Anthropic's 8000 px side.
        let png = encode(&RgbImage::from_pixel(10_000, 200, Rgb([9, 9, 9])));
        let kind = AdapterKind::Anthropic;
        assert!(png.len() as u64 <= limit_for(kind).max_bytes);
        let msg = user_with(&png);
        let mut req = request_for(&msg, Transport::Anthropic);

        assert!(needs_fit(&mut req, kind));
        assert_eq!(fit_request(&mut req, kind), 1);

        let (out, mime) = image_of(&req);
        assert_eq!(mime, "image/png");
        let (w, h) = dims(&out);
        assert_eq!((w, h), (8000, 160));
    }

    #[test]
    fn an_image_under_the_limit_is_unchanged() {
        let png = noise_png(300, 200);
        for kind in [
            AdapterKind::Anthropic,
            AdapterKind::OpenAI,
            AdapterKind::Gemini,
            AdapterKind::BedrockSigv4,
            AdapterKind::Groq,
            AdapterKind::Ollama,
        ] {
            let msg = user_with(&png);
            let mut req = request_for(&msg, Transport::Plain);
            assert!(!needs_fit(&mut req, kind), "{kind:?}");
            assert_eq!(fit_request(&mut req, kind), 0, "{kind:?}");
            let (out, mime) = image_of(&req);
            assert_eq!(out, png, "{kind:?}");
            assert_eq!(mime, "image/png");
        }
    }

    #[test]
    fn the_limit_follows_the_provider() {
        // ~9 MB: over Anthropic's and Bedrock's limits, under OpenAI's and Gemini's.
        let png = noise_png(2000, 1500);
        let msg = user_with(&png);
        for (kind, changed) in [
            (AdapterKind::Anthropic, 1),
            (AdapterKind::BedrockSigv4, 1),
            (AdapterKind::OpenAI, 0),
            (AdapterKind::OpenAIResp, 0),
        ] {
            let mut req = request_for(&msg, Transport::Plain);
            assert_eq!(fit_request(&mut req, kind), changed, "{kind:?}");
        }
    }

    #[test]
    fn an_image_in_a_tool_result_is_fitted_too() {
        let png = noise_png(2000, 1500);
        let b64 = base64::engine::general_purpose::STANDARD.encode(&png);
        let mut r = genai::chat::ToolResponse::new("c1", "ok");
        r.images.push(Binary::from_base64("image/png", b64, None));
        let mut req = ChatRequest::new(vec![ChatMessage::from(vec![r])]);
        assert_eq!(fit_request(&mut req, AdapterKind::Anthropic), 1);
    }

    #[test]
    fn a_pdf_and_audio_are_never_touched() {
        let big = base64::engine::general_purpose::STANDARD.encode(vec![7u8; 6 * 1024 * 1024]);
        let mut req = ChatRequest::new(vec![ChatMessage::user(MessageContent::from_parts(vec![
            ContentPart::Binary(Binary::from_base64("application/pdf", big.clone(), None)),
            ContentPart::Binary(Binary::from_base64("audio/mpeg", big.clone(), None)),
        ]))]);
        assert!(!needs_fit(&mut req, AdapterKind::Anthropic));
        assert_eq!(fit_request(&mut req, AdapterKind::Anthropic), 0);
    }

    /// A panic inside the decoder does not fail the turn: the image goes as
    /// it was attached.
    #[test]
    fn a_decoder_panic_sends_the_original() {
        fn panics<'a>(_: &'a [u8], _: &ImageLimit) -> Result<images::Fitted<'a>, String> {
            panic!("decoder bug");
        }
        let png = noise_png(2000, 1500);
        let mut req = request_for(&user_with(&png), Transport::Plain);
        assert_eq!(
            fit_request_with(&mut req, AdapterKind::Anthropic, panics),
            0
        );
        let (out, mime) = image_of(&req);
        assert_eq!(out, png, "the original bytes");
        assert_eq!(mime, "image/png");
    }

    fn encode_as(format: ImageFormat, w: u32, h: u32) -> Vec<u8> {
        let img = RgbImage::from_pixel(w, h, Rgb([12, 34, 56]));
        let mut out = Cursor::new(Vec::new());
        img.write_to(&mut out, format).unwrap();
        out.into_inner()
    }

    fn user_with_mime(bytes: &[u8], mime: &str, name: &str) -> ChatMessage {
        ChatMessage::user(MessageContent::from_parts(vec![
            ContentPart::Text("look".into()),
            ContentPart::Binary(Binary::from_base64(
                mime,
                base64::engine::general_purpose::STANDARD.encode(bytes),
                Some(name.into()),
            )),
        ]))
    }

    #[test]
    fn under_limit_gif_passes_through_or_converts_by_provider_allowlist() {
        let gif = encode_as(ImageFormat::Gif, 16, 12);
        let msg = user_with_mime(&gif, "image/gif", "still.gif");

        for kind in [
            AdapterKind::Anthropic,
            AdapterKind::OpenAI,
            AdapterKind::OpenAIResp,
            AdapterKind::BedrockSigv4,
            AdapterKind::Mistral,
        ] {
            let mut req = request_for(&msg, Transport::Plain);
            assert!(!needs_fit(&mut req, kind), "{kind:?}");
            assert_eq!(fit_request(&mut req, kind), 0, "{kind:?}");
            let (out, mime) = image_of(&req);
            assert_eq!(out, gif, "{kind:?}");
            assert_eq!(mime, "image/gif", "{kind:?}");
        }

        for kind in [
            AdapterKind::Gemini,
            AdapterKind::GeminiIx,
            AdapterKind::Vertex,
            AdapterKind::Xai,
            AdapterKind::Groq,
        ] {
            let mut req = request_for(&msg, Transport::Plain);
            assert!(needs_fit(&mut req, kind), "{kind:?} must convert GIF");
            assert_eq!(fit_request(&mut req, kind), 1, "{kind:?}");
            let (out, mime) = image_of(&req);
            assert_eq!(mime, "image/png", "{kind:?}");
            assert_eq!(images::sniff(&out), Some(ImageFormat::Png), "{kind:?}");
        }
    }

    #[test]
    fn under_limit_webp_passes_through_for_vision_providers() {
        let webp = encode_as(ImageFormat::WebP, 16, 12);
        let msg = user_with_mime(&webp, "image/webp", "still.webp");

        for kind in [
            AdapterKind::Anthropic,
            AdapterKind::OpenAI,
            AdapterKind::OpenAIResp,
            AdapterKind::BedrockSigv4,
            AdapterKind::Gemini,
            AdapterKind::GeminiIx,
            AdapterKind::Vertex,
            AdapterKind::Xai,
            AdapterKind::Groq,
            AdapterKind::Mistral,
        ] {
            let mut req = request_for(&msg, Transport::Plain);
            assert!(!needs_fit(&mut req, kind), "{kind:?}");
            assert_eq!(fit_request(&mut req, kind), 0, "{kind:?}");
            let (out, mime) = image_of(&req);
            assert_eq!(out, webp, "{kind:?}");
            assert_eq!(mime, "image/webp", "{kind:?}");
        }
    }
}
