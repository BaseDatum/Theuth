//! `download_file`: stream a remote URL directly to disk with no size cap,
//! incremental SHA-256 hashing, vault `{{secret:...}}` header expansion (via
//! `ToolRegistry::invoke`, matching `http_request`), cross-origin auth header
//! stripping, SSRF protection, and magic-byte sniffing that rejects HTML/JSON
//! error pages when media was expected.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use reqwest::header::{HeaderName, HeaderValue};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tools::mcp::media::{
    MediaKind, ext_for_mime, kind_from_mime, looks_like_html, looks_like_json, sniff_bytes,
};
use tools::mcp::provenance::{Provenance, host_of_url, write_sidecar};
use tools::{Risk, Tool, ToolCx, ToolOutput};

use crate::SharedConfig;
use crate::fetch::{DownloadOpts, download};

/// Expected media category for [`DownloadFileArgs::expected_kind`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ExpectedKind {
    /// Any image format (PNG, JPEG, GIF, WebP, etc.).
    Image,
    /// Any audio format (MP3, WAV, OGG, FLAC, M4A, AAC, etc.).
    Audio,
    /// Any video format (MP4, WebM, MOV, M4V, etc.).
    Video,
    /// Any image, audio, or video media file.
    Media,
}

impl ExpectedKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Image => "image",
            Self::Audio => "audio",
            Self::Video => "video",
            Self::Media => "media",
        }
    }

    fn matches(self, kind: MediaKind) -> bool {
        match self {
            Self::Image => kind == MediaKind::Image,
            Self::Audio => kind == MediaKind::Audio,
            Self::Video => kind == MediaKind::Video,
            Self::Media => matches!(kind, MediaKind::Image | MediaKind::Audio | MediaKind::Video),
        }
    }
}

/// Arguments for [`DownloadFileTool`].
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct DownloadFileArgs {
    /// Absolute http(s) URL to download (no embedded credentials).
    pub url: String,
    /// Optional destination file path. When omitted, saves content-addressed
    /// under the session media directory with a sniffed extension.
    #[serde(default)]
    pub path: Option<String>,
    /// Optional request headers. For a secret, put its `{{secret:NAME}}`
    /// placeholder as the value; the harness expands it before sending.
    /// Auth/credential headers are stripped automatically on cross-origin redirects.
    /// `Host` and `Content-Length` are set by the client and rejected here.
    #[serde(default)]
    pub headers: Option<BTreeMap<String, String>>,
    /// Optional expected media kind (`"image"`, `"audio"`, `"video"`, or `"media"`).
    /// When set, leading bytes are sniffed and HTML/JSON error pages or
    /// mismatched content types are rejected and deleted.
    #[serde(default)]
    pub expected_kind: Option<ExpectedKind>,
    /// Optional generation provenance metadata written to `<file>.provenance.json`
    /// alongside the saved file (`source_host` is populated automatically from the
    /// final URL without query strings or credentials).
    #[serde(default)]
    pub provenance: Option<Provenance>,
}

/// Machine-readable result returned in `ToolOutput.structured`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DownloadFileResult {
    /// Local path where the file was saved.
    pub path: String,
    /// Total bytes written.
    pub bytes: u64,
    /// Sniffed (or response-declared) MIME type.
    pub mime: String,
    /// Lowercase hex SHA-256 of the downloaded bytes.
    pub sha256: String,
    /// Final URL after redirects.
    pub final_url: String,
}

/// Runtime tool `download_file`: streams remote files (such as generated videos,
/// audio, and images from expiring provider CDN URLs) straight to local disk.
pub struct DownloadFileTool {
    /// Live `web` config (consults `allow_private_network`).
    pub cfg: SharedConfig,
}

/// Validate caller headers using the same rules as `http_request`.
fn prepare_headers(
    raw: Option<&BTreeMap<String, String>>,
) -> Result<Vec<(String, String)>, String> {
    let mut headers = Vec::new();
    for (name, value) in raw.into_iter().flatten() {
        if HeaderName::from_bytes(name.as_bytes()).is_err() {
            return Err(format!("invalid header name `{name}`"));
        }
        if name.eq_ignore_ascii_case("host") || name.eq_ignore_ascii_case("content-length") {
            return Err(format!(
                "header `{name}` is set by the client; do not pass it"
            ));
        }
        if HeaderValue::from_str(value).is_err() {
            return Err(format!("invalid value for header `{name}`"));
        }
        headers.push((name.to_ascii_lowercase(), value.clone()));
    }
    Ok(headers)
}

/// Extract a short printable snippet of an unexpected text/HTML/JSON error body
/// for diagnostics (never raw binary).
fn error_snippet(head: &[u8]) -> String {
    let s = String::from_utf8_lossy(&head[..head.len().min(200)]);
    let compact: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if compact.len() > 160 {
        let end = compact.floor_char_boundary(160);
        format!("{}…", &compact[..end])
    } else {
        compact
    }
}

/// Validate the sniffed bytes against `expected_kind`, rejecting HTML/JSON error
/// pages and mismatched media kinds. Returns `(resolved_mime, resolved_ext)`.
pub(crate) fn validate_and_resolve_type(
    expected: Option<ExpectedKind>,
    head: &[u8],
    declared_mime: Option<&str>,
    bytes: u64,
) -> Result<(String, &'static str), String> {
    let sniffed = sniff_bytes(head);
    let primary_declared = declared_mime
        .map(|ct| {
            ct.split(';')
                .next()
                .unwrap_or(ct)
                .trim()
                .to_ascii_lowercase()
        })
        .filter(|ct| !ct.is_empty());

    if let Some(exp) = expected {
        if bytes == 0 || head.is_empty() {
            return Err(format!(
                "expected {}, got empty response body",
                exp.as_str()
            ));
        }
        if let Some(s) = sniffed {
            // EBML/WebM magic bytes do not distinguish audio-only WebM from video WebM.
            if exp == ExpectedKind::Audio
                && s.mime == "video/webm"
                && primary_declared.as_deref() == Some("audio/webm")
            {
                return Ok(("audio/webm".to_owned(), "webm"));
            }
            if !exp.matches(s.kind) {
                return Err(format!(
                    "expected {}, got {} ({})",
                    exp.as_str(),
                    s.mime,
                    s.kind.as_str()
                ));
            }
            return Ok((s.mime.to_owned(), s.ext));
        }
        if looks_like_html(head) {
            return Err(format!(
                "expected {}, got HTML error page ({})",
                exp.as_str(),
                error_snippet(head)
            ));
        }
        if looks_like_json(head) {
            return Err(format!(
                "expected {}, got JSON error body ({})",
                exp.as_str(),
                error_snippet(head)
            ));
        }
        if let Some(ct) = primary_declared.as_deref() {
            if matches!(
                ct,
                "text/html"
                    | "application/xhtml+xml"
                    | "application/json"
                    | "text/json"
                    | "text/plain"
            ) || ct.ends_with("+json")
                || ct.starts_with("text/")
            {
                return Err(format!(
                    "expected {}, got {ct} response ({})",
                    exp.as_str(),
                    error_snippet(head)
                ));
            }
            let declared_kind = kind_from_mime(ct);
            if exp.matches(declared_kind) {
                let ext = ext_for_mime(ct).unwrap_or("bin");
                return Ok((ct.to_owned(), ext));
            }
        }
        return Err(format!(
            "expected {}, got unrecognized content ({})",
            exp.as_str(),
            primary_declared.as_deref().unwrap_or("unknown type")
        ));
    }

    if let Some(s) = sniffed {
        return Ok((s.mime.to_owned(), s.ext));
    }
    if let Some(ct) = primary_declared {
        let ext = ext_for_mime(&ct).unwrap_or("bin");
        return Ok((ct, ext));
    }
    if looks_like_html(head) {
        return Ok(("text/html".to_owned(), "html"));
    }
    if looks_like_json(head) {
        return Ok(("application/json".to_owned(), "json"));
    }
    Ok(("application/octet-stream".to_owned(), "bin"))
}

/// Remove a staging temp file if we exit early before renaming it into place.
struct TempCleanup {
    path: PathBuf,
    armed: bool,
}

impl TempCleanup {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TempCleanup {
    fn drop(&mut self) {
        if self.armed {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

#[async_trait::async_trait]
impl Tool for DownloadFileTool {
    const NAME: &'static str = "download_file";
    const RISK: Risk = Risk::Mutating;
    const RETURNS: &'static str = "dict";
    // Default `CONSUMES_SECRETS = true`: `ToolRegistry::invoke` expands
    // `{{secret:NAME}}` and external secret placeholders in `args.headers`
    // before `call` runs and scrubs output afterwards, matching `http_request`.
    type Args = DownloadFileArgs;

    fn description(&self) -> String {
        "Stream a remote URL directly to a local file with no size cap and return \
         {path, bytes, mime, sha256, final_url}. Use this for generated videos, audio, \
         large images, or expiring provider CDN links (then call show{path} to display \
         as a media card). For authenticated endpoints, pass headers with {{secret:NAME}} \
         placeholders; auth headers are stripped automatically on cross-origin redirects. \
         Pass expected_kind (image|audio|video|media) to sniff leading bytes and reject \
         HTML/JSON error pages, and optional provenance metadata to record beside the \
         file in <file>.provenance.json."
            .to_owned()
    }

    async fn call(&self, a: DownloadFileArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let headers = match prepare_headers(a.headers.as_ref()) {
            Ok(h) => h,
            Err(e) => return Ok(ToolOutput::err(e)),
        };

        let explicit_path = a
            .path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);

        let default_dir = cx.resources.dir("media").join(cx.session.to_string());
        let stage_dir: PathBuf = match &explicit_path {
            Some(p) => p
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .map(Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from(".")),
            None => default_dir.clone(),
        };
        if let Err(e) = tokio::fs::create_dir_all(&stage_dir).await {
            return Ok(ToolOutput::err(format!(
                "could not create download directory {}: {e}",
                stage_dir.display()
            )));
        }

        let part_path = stage_dir.join(format!(".download-{}.part", uuid::Uuid::new_v4()));
        let mut cleanup = TempCleanup::new(part_path.clone());

        let allow_private_cfg = self
            .cfg
            .read()
            .map(|c| c.allow_private_network)
            .unwrap_or(false);
        let allow_private = allow_private_cfg && tools::egress::lan();

        let opts = DownloadOpts {
            max_bytes: u64::MAX,
            headers,
            allow_private,
            allow_http: true,
            cancel: cx.cancel.clone(),
            ..DownloadOpts::default()
        };

        let got = match download(&a.url, &part_path, &opts).await {
            Ok(d) => d,
            Err(e) => return Ok(ToolOutput::err(format!("download_file failed: {e}"))),
        };

        let (mime, ext) = match validate_and_resolve_type(
            a.expected_kind,
            &got.head,
            got.media_type.as_deref(),
            got.bytes,
        ) {
            Ok(v) => v,
            Err(e) => return Ok(ToolOutput::err(format!("download_file rejected: {e}"))),
        };

        let dest = match explicit_path {
            Some(p) => p,
            None => default_dir.join(format!("{}.{ext}", &got.sha256[..16])),
        };
        if let Err(e) = tokio::fs::rename(&part_path, &dest).await {
            return Ok(ToolOutput::err(format!(
                "could not finalize download at {}: {e}",
                dest.display()
            )));
        }
        cleanup.disarm();

        let base_prov = Provenance {
            tool: Some(Self::NAME.to_owned()),
            source_host: host_of_url(&got.final_url).or_else(|| host_of_url(&a.url)),
            ..Provenance::default()
        };
        let prov = match a.provenance {
            Some(caller) => base_prov.merge(caller),
            None => base_prov,
        };
        if let Err(e) = write_sidecar(&dest, &prov) {
            tracing::warn!(
                path = %dest.display(),
                error = %e,
                "download_file: failed to write provenance sidecar"
            );
        }

        let res = DownloadFileResult {
            path: dest.display().to_string(),
            bytes: got.bytes,
            mime: mime.clone(),
            sha256: got.sha256.clone(),
            final_url: got.final_url.clone(),
        };
        let summary = format!(
            "downloaded {} ({}, {}) to {}",
            res.final_url,
            res.mime,
            platform::fmt::bytes(res.bytes),
            res.path
        );
        Ok(ToolOutput {
            content: summary,
            is_error: false,
            structured: serde_json::to_value(&res).ok(),
            files: Vec::new(),
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, RwLock};

    use tools::resources::SessionResources;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

    use super::*;
    use crate::WebConfig;

    fn tool(allow_private_network: bool) -> DownloadFileTool {
        let cfg = WebConfig {
            allow_private_network,
            ..WebConfig::default()
        };
        DownloadFileTool {
            cfg: Arc::new(RwLock::new(cfg)),
        }
    }

    fn cx(dir: &Path) -> ToolCx {
        ToolCx {
            session: runtime::SessionId::new(),
            call_id: "dl-1".into(),
            quiet: false,
            resources: SessionResources::durable_arc(dir),
            cancel: tools::CancellationToken::new(),
            promote_after: None,
        }
    }

    #[tokio::test]
    async fn redirect_strips_auth_headers_across_origins_but_keeps_non_auth_and_same_origin() {
        let origin_a = MockServer::start().await;
        let origin_b = MockServer::start().await;

        let mp4 = b"\x00\x00\x00\x18ftypisom\x00\x00\x02\x00moov-payload";

        // Same-origin hop on origin_a: /start -> /mid (must keep auth headers)
        Mock::given(method("GET"))
            .and(path("/start"))
            .and(header("authorization", "Bearer top-secret"))
            .and(header("x-goog-api-key", "g-key-123"))
            .and(header("accept", "video/mp4"))
            .respond_with(ResponseTemplate::new(302).insert_header("location", "/mid"))
            .mount(&origin_a)
            .await;

        // Cross-origin hop: origin_a /mid -> origin_b /final (must strip auth headers)
        Mock::given(method("GET"))
            .and(path("/mid"))
            .and(header("authorization", "Bearer top-secret"))
            .and(header("x-goog-api-key", "g-key-123"))
            .respond_with(
                ResponseTemplate::new(302)
                    .insert_header("location", format!("{}/final", origin_b.uri())),
            )
            .mount(&origin_a)
            .await;

        struct AssertNoAuth(&'static [u8]);
        impl Respond for AssertNoAuth {
            fn respond(&self, req: &Request) -> ResponseTemplate {
                assert!(
                    req.headers.get("authorization").is_none(),
                    "Authorization leaked cross-origin!"
                );
                assert!(
                    req.headers.get("x-goog-api-key").is_none(),
                    "x-goog-api-key leaked cross-origin!"
                );
                assert!(
                    req.headers.get("cookie").is_none(),
                    "Cookie leaked cross-origin!"
                );
                assert_eq!(
                    req.headers.get("accept").and_then(|v| v.to_str().ok()),
                    Some("video/mp4"),
                    "non-auth Accept header should be preserved"
                );
                ResponseTemplate::new(200)
                    .insert_header("content-type", "application/octet-stream")
                    .set_body_bytes(self.0)
            }
        }

        Mock::given(method("GET"))
            .and(path("/final"))
            .respond_with(AssertNoAuth(mp4))
            .mount(&origin_b)
            .await;

        let dir = tempfile::tempdir().unwrap();
        let t = tool(true);
        let args = DownloadFileArgs {
            url: format!("{}/start", origin_a.uri()),
            path: None,
            headers: Some(BTreeMap::from([
                ("Authorization".into(), "Bearer top-secret".into()),
                ("x-goog-api-key".into(), "g-key-123".into()),
                ("Cookie".into(), "sid=abc".into()),
                ("Accept".into(), "video/mp4".into()),
            ])),
            expected_kind: Some(ExpectedKind::Video),
            provenance: None,
        };

        let out = tools::egress::scope(true, t.call(args, cx(dir.path())))
            .await
            .unwrap();
        assert!(!out.is_error, "{}", out.content);
        let parsed: DownloadFileResult = serde_json::from_value(out.structured.unwrap()).unwrap();
        assert_eq!(parsed.bytes, mp4.len() as u64);
        assert_eq!(parsed.mime, "video/mp4");
        assert_eq!(parsed.sha256, platform::sha256::hex(mp4));
        assert_eq!(parsed.final_url, format!("{}/final", origin_b.uri()));
        assert!(parsed.path.ends_with(".mp4"), "{}", parsed.path);
        assert_eq!(std::fs::read(&parsed.path).unwrap(), mp4);
    }

    #[tokio::test]
    async fn sniff_rejects_html_and_json_error_bodies_when_media_expected() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/expired.mp4"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "video/mp4")
                    .set_body_string("<!DOCTYPE html><html><body>403 Link Expired</body></html>"),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/error.wav"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "application/octet-stream")
                    .set_body_string(r#"{"error":"rate_limited","message":"try again"}"#),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/wrong.mp4"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_bytes(b"\x89PNG\r\n\x1a\nfake-png-bytes".to_vec()),
            )
            .mount(&server)
            .await;

        let dir = tempfile::tempdir().unwrap();
        let t = tool(true);

        // HTML error body rejected even when Content-Type lies and claims video/mp4.
        let dest_html = dir.path().join("out-html.mp4");
        let out = tools::egress::scope(
            true,
            t.call(
                DownloadFileArgs {
                    url: format!("{}/expired.mp4", server.uri()),
                    path: Some(dest_html.display().to_string()),
                    headers: None,
                    expected_kind: Some(ExpectedKind::Video),
                    provenance: None,
                },
                cx(dir.path()),
            ),
        )
        .await
        .unwrap();
        assert!(out.is_error, "HTML body must be rejected: {}", out.content);
        assert!(out.content.contains("HTML"), "{}", out.content);
        assert!(!dest_html.exists(), "rejected file must not remain on disk");
        assert!(
            !tools::mcp::provenance::sidecar_path(&dest_html).exists(),
            "rejected download must not write provenance sidecar"
        );

        // JSON error body rejected when audio expected.
        let dest_json = dir.path().join("out-json.wav");
        let out = tools::egress::scope(
            true,
            t.call(
                DownloadFileArgs {
                    url: format!("{}/error.wav", server.uri()),
                    path: Some(dest_json.display().to_string()),
                    headers: None,
                    expected_kind: Some(ExpectedKind::Audio),
                    provenance: None,
                },
                cx(dir.path()),
            ),
        )
        .await
        .unwrap();
        assert!(out.is_error, "JSON body must be rejected: {}", out.content);
        assert!(out.content.contains("JSON"), "{}", out.content);
        assert!(!dest_json.exists());

        // PNG bytes rejected when video expected.
        let dest_wrong = dir.path().join("out-wrong.mp4");
        let out = tools::egress::scope(
            true,
            t.call(
                DownloadFileArgs {
                    url: format!("{}/wrong.mp4", server.uri()),
                    path: Some(dest_wrong.display().to_string()),
                    headers: None,
                    expected_kind: Some(ExpectedKind::Video),
                    provenance: None,
                },
                cx(dir.path()),
            ),
        )
        .await
        .unwrap();
        assert!(out.is_error, "PNG must be rejected when video expected");
        assert!(out.content.contains("image/png"), "{}", out.content);
        assert!(!dest_wrong.exists());
    }

    #[tokio::test]
    async fn ssrf_guard_blocks_loopback_unless_config_and_egress_opt_into_lan() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/clip.wav"))
            .respond_with(
                ResponseTemplate::new(200).set_body_bytes(b"RIFF\x24\x00\x00\x00WAVEfmt ".to_vec()),
            )
            .mount(&server)
            .await;

        let dir = tempfile::tempdir().unwrap();
        let args = || DownloadFileArgs {
            url: format!("{}/clip.wav", server.uri()),
            path: None,
            headers: None,
            expected_kind: Some(ExpectedKind::Audio),
            provenance: None,
        };

        // Config disables private network -> refused even with egress::lan() = true.
        let out = tools::egress::scope(true, tool(false).call(args(), cx(dir.path())))
            .await
            .unwrap();
        assert!(out.is_error);
        assert!(
            out.content.contains("not a public address"),
            "{}",
            out.content
        );

        // Config enables private network, but restricted egress (lan = false) -> refused.
        let out = tools::egress::scope(false, tool(true).call(args(), cx(dir.path())))
            .await
            .unwrap();
        assert!(out.is_error);
        assert!(
            out.content.contains("not a public address"),
            "{}",
            out.content
        );

        // Both config and egress allow LAN -> succeeds!
        let out = tools::egress::scope(true, tool(true).call(args(), cx(dir.path())))
            .await
            .unwrap();
        assert!(!out.is_error, "{}", out.content);
    }

    #[tokio::test]
    async fn writes_provenance_sidecar_with_stripped_source_host() {
        let server = MockServer::start().await;
        let mp4 = b"\x00\x00\x00\x18ftypisom\x00\x00\x02\x00moov-body";
        Mock::given(method("GET"))
            .and(path("/signed/render.mp4"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "video/mp4")
                    .set_body_bytes(mp4.to_vec()),
            )
            .mount(&server)
            .await;

        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("clip.mp4");
        let t = tool(true);
        let out = tools::egress::scope(
            true,
            t.call(
                DownloadFileArgs {
                    url: format!(
                        "{}/signed/render.mp4?X-Amz-Signature=super-secret-token&Expires=9999",
                        server.uri()
                    ),
                    path: Some(dest.display().to_string()),
                    headers: None,
                    expected_kind: Some(ExpectedKind::Video),
                    provenance: Some(Provenance {
                        provider: Some("higgsfield".into()),
                        server: Some("higgsfield-mcp".into()),
                        tool: Some("generate_video".into()),
                        model: Some("kling-v3".into()),
                        prompt: Some("golden hour dolly shot".into()),
                        params: Some(serde_json::json!({ "duration": 5, "aspect_ratio": "16:9" })),
                        seed: Some(serde_json::json!(12345)),
                        request_id: Some("req-abc".into()),
                        cost: Some(serde_json::json!({ "usd": 0.35 })),
                        source_host: None,
                        inputs: vec!["call_01".into()],
                        created_at: None,
                    }),
                },
                cx(dir.path()),
            ),
        )
        .await
        .unwrap();
        assert!(!out.is_error, "{}", out.content);

        let sidecar = tools::mcp::provenance::sidecar_path(&dest);
        assert!(
            sidecar.is_file(),
            "expected provenance sidecar at {:?}",
            sidecar
        );
        let raw = std::fs::read_to_string(&sidecar).unwrap();
        assert!(
            !raw.contains("super-secret-token"),
            "signed query string leaked into provenance: {raw}"
        );
        let parsed: Provenance = serde_json::from_str(&raw).unwrap();
        assert_eq!(parsed.provider.as_deref(), Some("higgsfield"));
        assert_eq!(parsed.server.as_deref(), Some("higgsfield-mcp"));
        assert_eq!(parsed.tool.as_deref(), Some("generate_video"));
        assert_eq!(parsed.model.as_deref(), Some("kling-v3"));
        assert_eq!(parsed.prompt.as_deref(), Some("golden hour dolly shot"));
        assert_eq!(parsed.seed, Some(serde_json::json!(12345)));
        assert_eq!(parsed.request_id.as_deref(), Some("req-abc"));
        assert_eq!(parsed.cost, Some(serde_json::json!({ "usd": 0.35 })));
        assert_eq!(parsed.inputs, vec!["call_01"]);
        assert_eq!(parsed.source_host, host_of_url(&server.uri()));
        assert!(parsed.created_at.is_some());

        // Default provenance when caller passes `provenance: None`.
        let dest_default = dir.path().join("clip-default.mp4");
        let out = tools::egress::scope(
            true,
            t.call(
                DownloadFileArgs {
                    url: format!("{}/signed/render.mp4?token=secret2", server.uri()),
                    path: Some(dest_default.display().to_string()),
                    headers: None,
                    expected_kind: Some(ExpectedKind::Video),
                    provenance: None,
                },
                cx(dir.path()),
            ),
        )
        .await
        .unwrap();
        assert!(!out.is_error, "{}", out.content);
        let sidecar_default = tools::mcp::provenance::sidecar_path(&dest_default);
        let raw_default = std::fs::read_to_string(&sidecar_default).unwrap();
        assert!(!raw_default.contains("secret2"));
        let parsed_default: Provenance = serde_json::from_str(&raw_default).unwrap();
        assert_eq!(parsed_default.tool.as_deref(), Some("download_file"));
        assert_eq!(parsed_default.source_host, host_of_url(&server.uri()));
        assert!(parsed_default.created_at.is_some());
    }
}
