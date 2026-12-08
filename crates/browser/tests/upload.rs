//! Offline integration test for `browser_upload` on the headless obscura path:
//! a loopback fixture page with `<input type=file id=f>` whose `change` handler
//! writes each file's name and byte size into the DOM. Runs offline in CI with
//! no `#[ignore]` or env gate (same convention as `tests/live.rs`).

use std::io::{Read, Write};
use std::net::TcpListener;

use browser::{BrowserConfig, Browsers};
use kameo::actor::Spawn;
use runtime::SessionId;
use serde_json::{Value, json};
use tools::{DynTool, Risk, ToolCx, ToolOutput};

const PAGE: &str = r#"<!doctype html><html><head><title>Upload fixture</title></head><body>
<h1>UPLOAD_FIXTURE</h1>
<input type="file" id="f" aria-label="Attachment">
<div id="out">none</div>
<script>
document.getElementById('f').addEventListener('change', function () {
  var items = Array.from(this.files).map(function (file) {
    return file.name + ':' + file.size;
  });
  document.getElementById('out').textContent = items.join(',');
});
</script>
</body></html>"#;

/// Minimal HTTP/1.1 loopback server serving [`PAGE`].
fn serve() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { continue };
            std::thread::spawn(move || {
                let mut buf = [0u8; 4096];
                let _ = s.read(&mut buf);
                let _ = write!(
                    s,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{PAGE}",
                    PAGE.len()
                );
                let _ = s.flush();
            });
        }
    });
    port
}

/// Minimal valid 1x1 PNG (67 bytes).
fn sample_png() -> Vec<u8> {
    // 1x1 transparent PNG
    vec![
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, // PNG signature
        0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52, // IHDR length + type
        0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, // 1x1
        0x08, 0x06, 0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4, 0x89, // RGBA + CRC
        0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, // IDAT
        0x78, 0x9C, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01, // data
        0x0D, 0x0A, 0x2D, 0xB4, // CRC
        0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, // IEND
        0xAE, 0x42, 0x60, 0x82, // CRC
    ]
}

struct Kit {
    tools: Vec<DynTool>,
    session: SessionId,
    data_dir: std::path::PathBuf,
}

impl Kit {
    async fn call(&self, name: &str, args: Value) -> ToolOutput {
        let tool = self
            .tools
            .iter()
            .find(|t| t.spec().name == name)
            .unwrap_or_else(|| panic!("no tool {name}"));
        let cx = ToolCx {
            session: self.session,
            call_id: "c1".to_owned(),
            quiet: false,
            resources: tools::SessionResources::durable_arc(&self.data_dir),
            cancel: tools::CancellationToken::new(),
            promote_after: None,
        };
        tools::egress::scope(true, tool.call(args, cx))
            .await
            .expect(name)
    }

    async fn ok(&self, name: &str, args: Value) -> String {
        let out = self.call(name, args).await;
        assert!(!out.is_error, "{name} failed: {}", out.content);
        out.content
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn browser_upload_sets_file_input_and_fires_change() {
    // SAFETY: first thing in the only test of this binary; nothing has read the env yet.
    unsafe { std::env::set_var("OBSCURA_ALLOW_PRIVATE_NETWORK", "1") };
    let cfg = BrowserConfig {
        allow_private_network: true,
        stealth: true,
        max_chars: 4000,
        ..Default::default()
    };
    browser::warmup(&cfg);

    let port = serve();
    let dir = tempfile::tempdir().expect("tempdir");
    let png_bytes = sample_png();
    let png_path = dir.path().join("issue-shot.png");
    std::fs::write(&png_path, &png_bytes).expect("write png");

    let rt = runtime::Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
    let actor = Browsers::spawn(Browsers::new(cfg.clone()));
    let kit = Kit {
        tools: browser::tools::all(actor, cfg, rt),
        session: SessionId::new(),
        data_dir: dir.path().to_path_buf(),
    };

    // Risk is Mutating so every call is approved by the user.
    let upload_tool = kit
        .tools
        .iter()
        .find(|t| t.spec().name == "browser_upload")
        .expect("browser_upload registered");
    assert_eq!(upload_tool.spec().risk, Risk::Mutating);

    let open = kit
        .ok(
            "browser_open",
            json!({ "url": format!("http://127.0.0.1:{port}/") }),
        )
        .await;
    assert!(open.contains("UPLOAD_FIXTURE"), "{open}");

    // Upload by CSS selector with a temp PNG of known size.
    let reply = kit
        .ok(
            "browser_upload",
            json!({
                "selector": "#f",
                "paths": [png_path.display().to_string()],
            }),
        )
        .await;
    let want_len = png_bytes.len();
    assert!(
        reply.contains(&format!("issue-shot.png ({want_len} bytes)")),
        "upload reply: {reply}"
    );

    // Read the DOM written by the input's `change` handler: name and size must match.
    let dom = kit
        .ok(
            "browser_eval",
            json!({ "expression": "document.getElementById('out').textContent" }),
        )
        .await;
    assert_eq!(dom, format!("issue-shot.png:{want_len}"));

    // Upload by ref from `browser_elements` with a second PNG.
    let elements = kit.ok("browser_elements", json!({})).await;
    let file_ref = elements
        .lines()
        .find(|l| l.starts_with("ref=") && l.contains("type=\"file\""))
        .and_then(|l| l.split_whitespace().next())
        .and_then(|r| r.strip_prefix("ref="))
        .unwrap_or_else(|| panic!("no file input ref in:\n{elements}"));

    let png2_path = dir.path().join("second.png");
    let mut png2 = sample_png();
    png2.extend_from_slice(&[0u8; 13]);
    std::fs::write(&png2_path, &png2).expect("write png2");
    let reply2 = kit
        .ok(
            "browser_upload",
            json!({
                "ref": file_ref,
                "paths": [png2_path.display().to_string()],
            }),
        )
        .await;
    assert!(
        reply2.contains(&format!("second.png ({} bytes)", png2.len())),
        "ref upload reply: {reply2}"
    );
    let dom2 = kit
        .ok(
            "browser_eval",
            json!({ "expression": "document.getElementById('out').textContent" }),
        )
        .await;
    assert_eq!(dom2, format!("second.png:{}", png2.len()));

    // Missing file and directory are rejected with clear errors.
    let missing = kit
        .call(
            "browser_upload",
            json!({
                "selector": "#f",
                "paths": [dir.path().join("nope.png").display().to_string()],
            }),
        )
        .await;
    assert!(missing.is_error, "{}", missing.content);
    assert!(
        missing.content.contains("file not found"),
        "{}",
        missing.content
    );

    let is_dir = kit
        .call(
            "browser_upload",
            json!({
                "selector": "#f",
                "paths": [dir.path().display().to_string()],
            }),
        )
        .await;
    assert!(is_dir.is_error, "{}", is_dir.content);
    assert!(is_dir.content.contains("directory"), "{}", is_dir.content);

    kit.ok("browser_close", json!({})).await;
}
