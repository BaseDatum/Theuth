//! `--site <dir>`: serve the `theuth.io` static site with CSP and optional runtime Umami injection.

use std::path::Path;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::header::{
    CONTENT_LENGTH, CONTENT_SECURITY_POLICY, CONTENT_TYPE, REFERRER_POLICY, X_CONTENT_TYPE_OPTIONS,
    X_FRAME_OPTIONS,
};
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use tower::ServiceExt;
use tower_http::services::{ServeDir, ServeFile};

/// Public Umami tracker script URL (hosted on Private Base analytics edge).
pub const UMAMI_SCRIPT_SRC: &str = "https://analytics.privatebase.io/script.js";

/// Default `data-domains` value so local/dev previews are not counted in production analytics.
pub const DEFAULT_UMAMI_DOMAINS: &str = "theuth.io,www.theuth.io";

/// Maximum HTML payload rewritten in memory when injecting the runtime Umami script tag.
const MAX_HTML_REWRITE_BYTES: usize = 8 * 1024 * 1024;

/// Content-Security-Policy for the `theuth.io` static site.
///
/// React Router prerendered HTML and `root.tsx` use inline scripts (hydration + theme sync),
/// Tailwind/Fumadocs use inline styles, `styles.css` uses an inline `data:` SVG grain texture,
/// the release/star counters query `https://api.github.com`, and Umami loads from and posts to
/// `https://analytics.privatebase.io`.
pub const SITE_CSP: &str = "default-src 'self'; script-src 'self' 'unsafe-inline' https://analytics.privatebase.io; style-src 'self' 'unsafe-inline'; img-src 'self' data:; font-src 'self' data:; connect-src 'self' https://analytics.privatebase.io https://api.github.com; frame-ancestors 'none'; base-uri 'self'; form-action 'self'";

/// Static-serving state for `--site`.
#[derive(Clone)]
pub struct Site {
    files: ServeDir<ServeFile>,
    umami_tag: Option<Arc<str>>,
}

impl Site {
    /// Serve `dir` with `index.html` fallback, security headers, and optional runtime Umami script.
    pub fn new(dir: &Path, umami_website_id: Option<&str>, umami_domains: Option<&str>) -> Self {
        let files = ServeDir::new(dir).fallback(ServeFile::new(dir.join("index.html")));
        let umami_tag = build_umami_tag(umami_website_id, umami_domains).map(Arc::<str>::from);
        Self { files, umami_tag }
    }

    /// Build the Axum router for `--site-listen`.
    pub fn router(self) -> Router {
        Router::new().fallback(handle).with_state(self)
    }
}

fn clean_website_id(raw: Option<&str>) -> Option<&str> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        Some(trimmed)
    } else {
        tracing::warn!("ignoring invalid --site-umami-website-id value");
        None
    }
}

fn clean_domains(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() {
        return None;
    }
    let cleaned: Vec<&str> = trimmed
        .split(',')
        .map(str::trim)
        .filter(|d| {
            !d.is_empty()
                && d.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b':'))
        })
        .collect();
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned.join(","))
    }
}

fn build_umami_tag(website_id: Option<&str>, domains: Option<&str>) -> Option<String> {
    let id = clean_website_id(website_id)?;
    let domains_attr = match clean_domains(domains) {
        Some(d) => format!(r#" data-domains="{d}""#),
        None => String::new(),
    };
    Some(format!(
        r#"<script defer src="{UMAMI_SCRIPT_SRC}" data-website-id="{id}"{domains_attr} data-do-not-track="true" data-exclude-search="true" data-exclude-hash="true"></script>"#
    ))
}

fn is_html_response(res: &Response) -> bool {
    res.headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.to_ascii_lowercase().starts_with("text/html"))
}

fn inject_umami_tag(html: &str, tag: &str) -> Option<String> {
    // Avoid double-injecting if the tracker was already baked in at build time.
    if html.contains(UMAMI_SCRIPT_SRC) {
        return None;
    }
    let lower = html.to_ascii_lowercase();
    let idx = lower.find("</head>")?;
    let mut out = String::with_capacity(html.len() + tag.len());
    out.push_str(&html[..idx]);
    out.push_str(tag);
    out.push_str(&html[idx..]);
    Some(out)
}

fn apply_security_headers(res: &mut Response) {
    let h = res.headers_mut();
    h.insert(CONTENT_SECURITY_POLICY, HeaderValue::from_static(SITE_CSP));
    h.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    h.insert(X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    h.insert(
        REFERRER_POLICY,
        HeaderValue::from_static("strict-origin-when-cross-origin"),
    );
}

async fn handle(State(site): State<Site>, req: Request) -> Response {
    let res = match site.files.clone().oneshot(req).await {
        Ok(r) => r,
        Err(e) => match e {},
    };
    let mut res = res.map(Body::new);
    apply_security_headers(&mut res);

    if let Some(tag) = site.umami_tag.as_deref()
        && res.status() == StatusCode::OK
        && is_html_response(&res)
    {
        let (mut parts, body) = res.into_parts();
        match axum::body::to_bytes(body, MAX_HTML_REWRITE_BYTES).await {
            Ok(bytes) => {
                if let Ok(html) = std::str::from_utf8(&bytes)
                    && let Some(injected) = inject_umami_tag(html, tag)
                {
                    let len = injected.len();
                    parts.headers.remove(CONTENT_LENGTH);
                    if let Ok(v) = HeaderValue::from_str(&len.to_string()) {
                        parts.headers.insert(CONTENT_LENGTH, v);
                    }
                    return Response::from_parts(parts, Body::from(injected));
                }
                return Response::from_parts(parts, Body::from(bytes));
            }
            Err(_) => {
                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
            }
        }
    }

    res
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_site_dir() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("theuth-relay-site-{}", rand::random::<u64>()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("index.html"),
            "<!doctype html><html><head><title>theuth</title></head><body>hi</body></html>",
        )
        .unwrap();
        std::fs::write(
            dir.join("baked.html"),
            format!(
                r#"<!doctype html><html><head><script defer src="{UMAMI_SCRIPT_SRC}" data-website-id="baked-id"></script></head><body>hi</body></html>"#
            ),
        )
        .unwrap();
        std::fs::write(dir.join("app.js"), "console.log('ok');").unwrap();
        dir
    }

    #[tokio::test]
    async fn serves_csp_without_umami_when_id_empty() {
        let dir = temp_site_dir();
        for id in [None, Some(""), Some("   ")] {
            let router = Site::new(&dir, id, Some(DEFAULT_UMAMI_DOMAINS)).router();
            let req = Request::builder().uri("/").body(Body::empty()).unwrap();
            let res = router.oneshot(req).await.unwrap();
            assert_eq!(res.status(), StatusCode::OK);
            let csp = res
                .headers()
                .get(CONTENT_SECURITY_POLICY)
                .unwrap()
                .to_str()
                .unwrap();
            assert!(
                csp.contains("script-src 'self' 'unsafe-inline' https://analytics.privatebase.io")
            );
            assert!(csp.contains(
                "connect-src 'self' https://analytics.privatebase.io https://api.github.com"
            ));
            assert_eq!(
                res.headers().get(X_CONTENT_TYPE_OPTIONS).unwrap(),
                "nosniff"
            );
            assert_eq!(res.headers().get(X_FRAME_OPTIONS).unwrap(), "DENY");
            let body = axum::body::to_bytes(res.into_body(), 1 << 16)
                .await
                .unwrap();
            let html = std::str::from_utf8(&body).unwrap();
            assert!(!html.contains(UMAMI_SCRIPT_SRC));
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn injects_umami_script_into_html_and_skips_assets_and_baked_html() {
        let dir = temp_site_dir();
        let id = "11111111-2222-3333-4444-555555555555";
        let router = Site::new(&dir, Some(id), Some(DEFAULT_UMAMI_DOMAINS)).router();

        // Standard HTML page receives injected script with updated Content-Length.
        let req = Request::builder().uri("/").body(Body::empty()).unwrap();
        let res = router.clone().oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let declared_len: usize = res
            .headers()
            .get(CONTENT_LENGTH)
            .unwrap()
            .to_str()
            .unwrap()
            .parse()
            .unwrap();
        let body = axum::body::to_bytes(res.into_body(), 1 << 16)
            .await
            .unwrap();
        assert_eq!(declared_len, body.len());
        let html = std::str::from_utf8(&body).unwrap();
        assert!(html.contains(r#"<script defer src="https://analytics.privatebase.io/script.js" data-website-id="11111111-2222-3333-4444-555555555555" data-domains="theuth.io,www.theuth.io" data-do-not-track="true" data-exclude-search="true" data-exclude-hash="true"></script></head>"#));

        // HTML with build-time script already present is not double-injected.
        let req = Request::builder()
            .uri("/baked.html")
            .body(Body::empty())
            .unwrap();
        let res = router.clone().oneshot(req).await.unwrap();
        let body = axum::body::to_bytes(res.into_body(), 1 << 16)
            .await
            .unwrap();
        let html = std::str::from_utf8(&body).unwrap();
        assert_eq!(html.matches(UMAMI_SCRIPT_SRC).count(), 1);
        assert!(html.contains("baked-id"));

        // Non-HTML assets are left untouched.
        let req = Request::builder()
            .uri("/app.js")
            .body(Body::empty())
            .unwrap();
        let res = router.oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let body = axum::body::to_bytes(res.into_body(), 1 << 16)
            .await
            .unwrap();
        assert_eq!(&body[..], b"console.log('ok');");

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn rejects_unsafe_website_id_values() {
        assert!(build_umami_tag(Some(r#"abc" onclick="alert(1)"#), Some("theuth.io")).is_none());
        assert!(build_umami_tag(Some("abc<script>"), Some("theuth.io")).is_none());
        assert!(
            build_umami_tag(Some("abdf203f-4483-488f-9106-624ced2df851"), Some(""))
                .is_some_and(|t| !t.contains("data-domains"))
        );
    }
}
