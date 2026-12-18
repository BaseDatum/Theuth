//! Local `axum` fixture site integration tests for `webarchive` (design doc 252 §13 P1).
//!
//! No live internet is touched: every capture runs against an ephemeral loopback `axum` server
//! serving an article (with lazy images, a web font, an iframe, inline scripts, and hidden inputs),
//! a login wall, a PDF URL, an oversized 30 MB image, and a gzip bomb.

use std::io::Write;
use std::net::SocketAddr;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{StatusCode, header};
use axum::response::{Html, Response};
use axum::routing::get;
use flate2::Compression;
use flate2::write::GzEncoder;
use image::{DynamicImage, ImageFormat, RgbaImage};
use tokio::net::TcpListener;
use web::fetch::Fetcher as WebFetcher;
use webarchive::{
    CaptureInput, CaptureOptions, CaptureSource, FormatStatus, STRICT_CSP, SnapshotStatus,
    TileSnapshotInput, capture_page,
};

fn tiny_png(w: u32, h: u32, color: [u8; 4]) -> Vec<u8> {
    let img = RgbaImage::from_pixel(w, h, image::Rgba(color));
    let mut buf = std::io::Cursor::new(Vec::new());
    DynamicImage::ImageRgba8(img)
        .write_to(&mut buf, ImageFormat::Png)
        .unwrap();
    buf.into_inner()
}

fn minimal_pdf() -> Vec<u8> {
    // Minimal valid single-page PDF with visible text "Hello PDF Archive".
    b"%PDF-1.4\n\
1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n\
2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 >> endobj\n\
3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >> endobj\n\
4 0 obj << /Length 44 >> stream\nBT /F1 18 Tf 72 720 Td (Hello PDF Archive) Tj ET\nendstream endobj\n\
5 0 obj << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> endobj\n\
xref\n0 6\n0000000000 65535 f \n0000000009 00000 n \n0000000058 00000 n \n0000000115 00000 n \n0000000241 00000 n \n0000000334 00000 n \n\
trailer << /Size 6 /Root 1 0 R >>\nstartxref\n404\n%%EOF\n"
        .to_vec()
}

async fn start_fixture_server() -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let hero_png = Arc::new(tiny_png(640, 400, [30, 100, 220, 255]));
    let lazy_png = Arc::new(tiny_png(320, 200, [20, 180, 100, 255]));
    let fake_font = Arc::new(vec![b'w', b'O', b'F', b'2', 0, 1, 2, 3, 4, 5, 6, 7]);
    let pdf_bytes = Arc::new(minimal_pdf());

    let hero_clone = hero_png.clone();
    let lazy_clone = lazy_png.clone();
    let font_clone = fake_font.clone();
    let pdf_clone = pdf_bytes.clone();

    let app = Router::new()
        .route(
            "/article",
            get(|| async {
                Html(
                    r#"<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <title>Why the borrow checker rejects this loop</title>
  <meta name="author" content="Jonathan Corbet">
  <meta property="og:site_name" content="Fixture Weekly">
  <meta property="og:image" content="/assets/hero.png">
  <link rel="canonical" href="/article">
  <link rel="stylesheet" href="/assets/style.css">
  <script>window.__EVIL__ = true;</script>
  <script id="__NEXT_DATA__" type="application/json">{"session":"secret-tok"}</script>
</head>
<body onload="evil()">
  <article>
    <h1>Why the borrow checker rejects this loop</h1>
    <p class="byline">By Jonathan Corbet</p>
    <p>Two-phase borrows were meant to make the common case of calling a method on a vector while indexing it compile without ceremony. The trouble starts when the loop body holds a mutable reference across the call, and the compiler has to decide which borrow comes first in the control flow graph.</p>
    <figure>
      <img src="/assets/hero.png" alt="Borrow graph">
      <figcaption>Figure 1: borrow graph</figcaption>
    </figure>
    <p>Polonius, the long-awaited reformulation of the Rust borrow checker, accepts this example cleanly because it tracks loan liveness per point rather than per lexical or coarse NLL region. Until Polonius lands on stable, developers restructure loops using indices or split borrows.</p>
    <img loading="lazy" src="data:image/gif;base64,R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7" data-src="/assets/lazy.png" alt="Lazy diagram">
    <iframe src="/embed"></iframe>
    <form action="https://evil.example/post">
      <input type="hidden" name="csrf" value="secret_csrf_token">
      <input type="password" value="my_secret_pw">
    </form>
    <p>Read more at <a href="https://rust-lang.org/learn?token=secret123&page=1">Rust Docs</a>.</p>
  </article>
</body>
</html>"#,
                )
            }),
        )
        .route(
            "/assets/style.css",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/css")],
                    "@font-face { font-family: 'TestFont'; src: url('/assets/test.woff2') format('woff2'); } body { font-family: 'TestFont', serif; }",
                )
            }),
        )
        .route(
            "/assets/hero.png",
            get(move || {
                let bytes = hero_clone.clone();
                async move { ([(header::CONTENT_TYPE, "image/png")], bytes.as_ref().clone()) }
            }),
        )
        .route(
            "/assets/lazy.png",
            get(move || {
                let bytes = lazy_clone.clone();
                async move { ([(header::CONTENT_TYPE, "image/png")], bytes.as_ref().clone()) }
            }),
        )
        .route(
            "/assets/test.woff2",
            get(move || {
                let bytes = font_clone.clone();
                async move { ([(header::CONTENT_TYPE, "font/woff2")], bytes.as_ref().clone()) }
            }),
        )
        .route(
            "/embed",
            get(|| async {
                Html("<html><body><p>Embedded frame content</p><script>alert(1)</script></body></html>")
            }),
        )
        .route(
            "/login-wall",
            get(|| async {
                Html(
                    r#"<!doctype html><html><head><title>Sign in</title></head>
                    <body><h1>Sign in to continue</h1>
                    <form action="/auth"><input type="email" name="u"><input type="password" name="p"><button>Log in</button></form>
                    </body></html>"#,
                )
            }),
        )
        .route(
            "/paper.pdf",
            get(move || {
                let bytes = pdf_clone.clone();
                async move {
                    (
                        [(header::CONTENT_TYPE, "application/pdf")],
                        bytes.as_ref().clone(),
                    )
                }
            }),
        )
        .route(
            "/oversized-page",
            get(|| async {
                Html(
                    r#"<!doctype html><html><head><title>Big Media</title></head>
                    <body><article><h1>Big Media</h1>
                    <p>This article references a thirty megabyte image and a gzip bomb so we verify the size caps hold cleanly without aborting the capture.</p>
                    <p>Additional prose paragraph so reader extraction recognises this as a full article with enough body content for testing.</p>
                    <img src="/assets/huge-30mb.png" alt="Huge">
                    <img src="/assets/bomb.png" alt="Bomb">
                    </article></body></html>"#,
                )
            }),
        )
        .route(
            "/assets/huge-30mb.png",
            get(|| async {
                // Real 30 MiB response so hyper's Content-Length matches the body and TheuthFetcher rejects >8 MiB.
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, "image/png")
                    .body(Body::from(vec![0u8; 30 * 1024 * 1024]))
                    .unwrap()
            }),
        )
        .route(
            "/assets/bomb.png",
            get(|| async {
                let zeros = vec![0u8; 512 * 1024];
                let mut enc = GzEncoder::new(Vec::new(), Compression::best());
                enc.write_all(&zeros).unwrap();
                let gz = enc.finish().unwrap();
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, "image/png")
                    .header(header::CONTENT_ENCODING, "gzip")
                    .body(Body::from(gz))
                    .unwrap()
            }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (addr, handle)
}

fn local_fetcher(addr: SocketAddr) -> Arc<WebFetcher> {
    let cfg = web::WebConfig {
        allow_private_network: true,
        ..Default::default()
    };
    Arc::new(
        WebFetcher::from_config(&cfg)
            .expect("local test fetcher")
            .allowing(vec![addr]),
    )
}

#[tokio::test]
async fn captures_fixture_article_end_to_end_with_inlined_assets_and_strict_sanitisation() {
    let (addr, server) = start_fixture_server().await;
    let url = format!("http://{addr}/article");
    let opts = CaptureOptions {
        credentialed: true,
        ..CaptureOptions::default()
    };
    let out = capture_page(
        CaptureInput::Url {
            url: url.clone(),
            prefetched: None,
        },
        local_fetcher(addr),
        opts,
    )
    .await
    .expect("capture article");

    assert_eq!(out.manifest.derived_status(), SnapshotStatus::Ok);
    assert_eq!(out.manifest.formats.reader_md.status, FormatStatus::ok());
    assert_eq!(out.manifest.formats.reader_html.status, FormatStatus::ok());
    assert_eq!(out.manifest.formats.page_html.status, FormatStatus::ok());
    assert_eq!(out.manifest.formats.thumb.status, FormatStatus::ok());
    assert_eq!(out.manifest.formats.shot.status, FormatStatus::pending());
    assert!(out.manifest.words > 30);

    let (_, page_bytes, _) = out.blobs.page_html.as_ref().expect("page.html blob");
    let page_html = String::from_utf8_lossy(page_bytes);
    let lower = page_html.to_ascii_lowercase();
    assert!(!lower.contains("<script"), "script survived in page.html");
    assert!(!lower.contains("onload="), "onload survived in page.html");
    assert!(!lower.contains("secret_csrf_token"), "CSRF token survived");
    assert!(!lower.contains("my_secret_pw"), "password value survived");
    assert!(!lower.contains("secret-tok"), "__NEXT_DATA__ survived");
    assert!(
        page_html.contains(STRICT_CSP),
        "strict CSP missing from page.html"
    );
    // No http(s):// in resource src attributes or CSS url(...)!
    assert!(
        !lower.contains(&format!("src=\"http://{addr}")),
        "external img/iframe src survived: {page_html}"
    );
    assert!(
        !lower.contains(&format!("href=\"http://{addr}/assets/style.css")),
        "external stylesheet href survived"
    );
    assert!(
        page_html.contains("data:image/png;base64,"),
        "images not inlined"
    );
    assert!(
        page_html.contains("data:font/woff2;base64,"),
        "web font not inlined"
    );
    assert!(
        !page_html.contains("token=secret123"),
        "credentialed token query param survived"
    );

    // Reader HTML also has inlined data: images and no external http img src.
    let (_, reader_html_bytes, _) = out.blobs.reader_html.as_ref().expect("reader.html");
    let reader_html = String::from_utf8_lossy(reader_html_bytes);
    assert!(
        reader_html.contains("data:image/"),
        "reader image not inlined"
    );
    assert!(!reader_html.contains("<script"), "script in reader.html");

    server.abort();
}

#[tokio::test]
async fn captures_login_wall_as_failed_login() {
    let (addr, server) = start_fixture_server().await;
    let url = format!("http://{addr}/login-wall");
    let out = capture_page(
        CaptureInput::Url {
            url,
            prefetched: None,
        },
        local_fetcher(addr),
        CaptureOptions::default(),
    )
    .await
    .expect("capture login wall");

    assert_eq!(out.manifest.derived_status(), SnapshotStatus::Failed);
    assert_eq!(
        out.manifest.formats.reader_md.status,
        FormatStatus::failed("login")
    );
    assert_eq!(
        out.manifest.formats.page_html.status,
        FormatStatus::failed("login")
    );
    assert!(
        out.manifest
            .why
            .as_deref()
            .unwrap_or("")
            .to_ascii_lowercase()
            .contains("login")
    );
    server.abort();
}

#[tokio::test]
async fn captures_pdf_url_directly() {
    let (addr, server) = start_fixture_server().await;
    let url = format!("http://{addr}/paper.pdf");
    let out = capture_page(
        CaptureInput::Url {
            url,
            prefetched: None,
        },
        local_fetcher(addr),
        CaptureOptions::default(),
    )
    .await
    .expect("capture pdf");

    assert_eq!(out.manifest.derived_status(), SnapshotStatus::Ok);
    assert_eq!(out.manifest.formats.pdf.status, FormatStatus::ok());
    assert_eq!(out.manifest.formats.page_html.status, FormatStatus::off());
    assert!(out.blobs.pdf.is_some());
    server.abort();
}

#[tokio::test]
async fn enforces_30mb_asset_cap_and_gzip_bomb_guard() {
    let (addr, server) = start_fixture_server().await;
    let url = format!("http://{addr}/oversized-page");
    let out = capture_page(
        CaptureInput::Url {
            url,
            prefetched: None,
        },
        local_fetcher(addr),
        CaptureOptions::default(),
    )
    .await
    .expect("capture oversized page");

    assert_eq!(out.manifest.formats.reader_md.status, FormatStatus::ok());
    assert!(
        out.manifest.formats.page_html.status == FormatStatus::partial()
            || out.manifest.formats.page_html.status == FormatStatus::ok()
    );
    assert!(
        out.manifest
            .skipped
            .iter()
            .any(|s| s.url.contains("huge-30mb.png") && s.why == "max_asset_size"),
        "expected 30MB image to be skipped: {:?}",
        out.manifest.skipped
    );
    assert!(
        out.manifest
            .skipped
            .iter()
            .any(|s| s.url.contains("bomb.png") && s.why == "inflate_limit"),
        "expected gzip bomb to be rejected by inflate_limit: {:?}",
        out.manifest.skipped
    );
    server.abort();
}

#[tokio::test]
async fn captures_from_tile_dom_with_stitched_screenshots() {
    let (addr, server) = start_fixture_server().await;
    let snapshot_json = serde_json::json!({
        "url": format!("http://{addr}/article"),
        "title": "Signed-in Tile Article",
        "contentType": "text/html",
        "html": format!(
            r#"<!doctype html><html><head><title>Signed-in Tile Article</title></head>
            <body><article><h1>Signed-in Tile Article</h1>
            <p>This content came straight from the user's live signed-in web view tile DOM with paywall lifted.</p>
            <img src="http://{addr}/assets/hero.png" alt="Hero">
            </article></body></html>"#
        ),
    })
    .to_string();

    let shot1 = tiny_png(1280, 800, [10, 40, 90, 255]);
    let shot2 = tiny_png(1280, 600, [20, 80, 140, 255]);
    let out = capture_page(
        CaptureInput::Tile(TileSnapshotInput {
            snapshot_json,
            screenshots: vec![shot1, shot2],
        }),
        local_fetcher(addr),
        CaptureOptions {
            source: CaptureSource::Tile,
            credentialed: true,
            ..CaptureOptions::default()
        },
    )
    .await
    .expect("capture tile");

    assert_eq!(out.manifest.derived_status(), SnapshotStatus::Ok);
    assert_eq!(out.manifest.formats.shot.status, FormatStatus::ok());
    assert_eq!(out.manifest.formats.shot.w, Some(1280));
    assert_eq!(out.manifest.formats.shot.h, Some(1400));
    assert_eq!(out.manifest.formats.shot.truncated, Some(false));
    assert_eq!(out.manifest.formats.thumb.status, FormatStatus::ok());
    assert!(out.manifest.credentialed);
    server.abort();
}
