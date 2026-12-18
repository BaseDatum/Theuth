//! `--web <dir>`: serve the UI bundle with CSP and the `__Host-link` cookie (design doc 31 §7.6).

use std::path::Path;

use axum::Router;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::header::{
    CACHE_CONTROL, CONTENT_SECURITY_POLICY, CONTENT_TYPE, COOKIE, HOST, ORIGIN, REFERRER_POLICY,
    SET_COOKIE, X_CONTENT_TYPE_OPTIONS,
};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use tower::ServiceExt;
use tower_http::services::{ServeDir, ServeFile};

use crate::App;
use crate::cookie::{self, Signer};

/// CSP on every served page (streamdown needs inline styles; images may come from the web).
pub const CSP: &str = "default-src 'self'; connect-src 'self' wss: ws:; img-src 'self' data: blob: https: http:; style-src 'self' 'unsafe-inline'";

/// Strict CSP for the dedicated SEP-1865 double-iframe `/mcp-sandbox.html` proxy document.
pub const MCP_SANDBOX_CSP: &str = "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; frame-src blob: data: 'self'; object-src 'none'; base-uri 'none'; form-action 'none'";

/// Minimal SEP-1865 double-iframe sandbox proxy served at `/mcp-sandbox.html` on a distinct
/// origin (design 246 §3 & §9 Q4). Never sets cookies, never shares storage with the chat origin,
/// and mounts untrusted HTML inside an inner `<iframe sandbox="allow-scripts allow-forms">` with
/// a strictly validated `<meta http-equiv="Content-Security-Policy">`.
pub const MCP_SANDBOX_HTML: &str = r#"<!doctype html>
<html>
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<style>html,body,iframe{margin:0;padding:0;width:100%;height:100%;border:0;overflow:hidden;background:transparent;display:block}</style>
</head>
<body>
<script>
(function () {
  var inner = null;
  var DOMAIN_RE = /^(?:https|wss):\/\/(?:\*\.)?[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?(?:\.[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?)*(?::[1-9][0-9]{0,4})?$/i;
  function cleanDomains(list) {
    if (!Array.isArray(list)) return [];
    var out = [];
    for (var i = 0; i < list.length; i++) {
      var s = typeof list[i] === 'string' ? list[i] : '';
      if (!s || s.length > 255 || !DOMAIN_RE.test(s)) continue;
      var schemeIdx = s.indexOf('://');
      var rest = s.slice(schemeIdx + 3);
      var colon = rest.lastIndexOf(':');
      var host = colon >= 0 ? rest.slice(0, colon) : rest;
      if (colon >= 0) {
        var port = Number(rest.slice(colon + 1));
        if (!(port >= 1 && port <= 65535)) continue;
      }
      if (host.indexOf('*.') === 0 && host.slice(2).split('.').length < 2) continue;
      var norm = s.slice(0, schemeIdx + 3).toLowerCase() + rest.toLowerCase();
      if (out.indexOf(norm) === -1) out.push(norm);
    }
    return out;
  }
  function buildMetaCsp(csp) {
    var c = csp && typeof csp === 'object' ? csp : {};
    var res = cleanDomains(c.resourceDomains);
    var conn = cleanDomains(c.connectDomains);
    var frm = cleanDomains(c.frameDomains);
    var base = cleanDomains(c.baseUriDomains);
    var ss = res.length ? "'self' 'unsafe-inline' " + res.join(' ') : "'self' 'unsafe-inline'";
    var mm = res.length ? "'self' data: " + res.join(' ') : "'self' data:";
    return [
      "default-src 'none'",
      "object-src 'none'",
      "form-action 'none'",
      "script-src " + ss,
      "style-src " + ss,
      "img-src " + mm,
      "font-src " + mm,
      "media-src " + mm,
      "connect-src " + (conn.length ? conn.join(' ') : "'none'"),
      "frame-src " + (frm.length ? frm.join(' ') : "'none'"),
      "base-uri " + (base.length ? base.join(' ') : "'none'")
    ].join('; ');
  }
  function injectMetaCsp(html, policy) {
    var meta = '<meta http-equiv="Content-Security-Policy" content="' + policy.replace(/"/g, '&quot;') + '">';
    if (/<head\b[^>]*>/i.test(html)) {
      return html.replace(/<head\b[^>]*>/i, function (m) { return m + meta; });
    }
    if (/<html\b[^>]*>/i.test(html)) {
      return html.replace(/<html\b[^>]*>/i, function (m) { return m + '<head>' + meta + '</head>'; });
    }
    return '<!doctype html><head>' + meta + '</head>' + html;
  }
  function mountResource(params) {
    var html = params && typeof params.html === 'string' ? params.html : '';
    var policy = buildMetaCsp(params && params.csp);
    if (inner && inner.parentNode) inner.parentNode.removeChild(inner);
    inner = document.createElement('iframe');
    inner.setAttribute('sandbox', 'allow-scripts allow-forms');
    inner.setAttribute('allow', '');
    inner.setAttribute('referrerpolicy', 'no-referrer');
    inner.srcdoc = injectMetaCsp(html, policy);
    document.body.appendChild(inner);
  }
  window.addEventListener('message', function (ev) {
    if (ev.source === window.parent) {
      var d = ev.data;
      if (d && d.jsonrpc === '2.0' && d.method === 'ui/notifications/sandbox-resource-ready') {
        mountResource(d.params || {});
        return;
      }
      if (inner && inner.contentWindow) {
        inner.contentWindow.postMessage(d, '*');
      }
      return;
    }
    if (inner && ev.source === inner.contentWindow) {
      var msg = ev.data;
      if (msg && typeof msg === 'object' && typeof msg.method === 'string' && msg.method.indexOf('ui/notifications/sandbox-') === 0) {
        return;
      }
      window.parent.postMessage(msg, '*');
    }
  });
  window.parent.postMessage({ jsonrpc: '2.0', method: 'ui/notifications/sandbox-proxy-ready', params: {} }, '*');
})();
</script>
</body>
</html>"#;

/// Static-serving state.
pub struct Web {
    /// Cookie HMAC.
    pub signer: Signer,
    /// `dir`, any non-file path → `index.html`.
    pub files: ServeDir<ServeFile>,
    /// Listening with `--tls`, so our own origin is `https://` unless a proxy says otherwise.
    pub tls: bool,
    /// Optional distinct sandbox origin (`https://sandbox.theuth.io`) for SEP-1865 double-iframe proxy.
    pub mcp_sandbox_origin: Option<String>,
}

impl Web {
    /// Serve `dir`.
    pub fn new(dir: &Path, signer: Signer, tls: bool) -> Self {
        let files = ServeDir::new(dir).fallback(ServeFile::new(dir.join("index.html")));
        Self {
            signer,
            files,
            tls,
            mcp_sandbox_origin: None,
        }
    }

    /// Configure the distinct origin serving `/mcp-sandbox.html` (design 246 §9 Q4).
    pub fn with_mcp_sandbox_origin(mut self, origin: Option<String>) -> Self {
        self.mcp_sandbox_origin = origin
            .map(|o| o.trim().trim_end_matches('/').to_owned())
            .filter(|o| o.starts_with("https://") || o.starts_with("http://"));
        self
    }

    /// Host[:port] portion of `mcp_sandbox_origin`, if configured.
    fn sandbox_host(&self) -> Option<&str> {
        self.mcp_sandbox_origin
            .as_deref()
            .and_then(|o| o.split_once("://").map(|(_, rest)| rest))
    }

    /// Page CSP, allowing `frame-src` for the dedicated sandbox origin when configured.
    fn page_csp(&self) -> String {
        match &self.mcp_sandbox_origin {
            Some(origin) => format!("{CSP}; frame-src {origin}"),
            None => CSP.to_owned(),
        }
    }
}

/// Serve the minimal `/mcp-sandbox.html` double-iframe proxy with strict headers and no cookies.
pub async fn mcp_sandbox_page() -> Response {
    Response::builder()
        .status(StatusCode::OK)
        .header(CONTENT_TYPE, "text/html; charset=utf-8")
        .header(CONTENT_SECURITY_POLICY, MCP_SANDBOX_CSP)
        .header(X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(CACHE_CONTROL, "no-store")
        .header(REFERRER_POLICY, "no-referrer")
        .body(Body::from(MCP_SANDBOX_HTML))
        .expect("static headers")
}

/// Dedicated router for `--mcp-sandbox-listen`: serves ONLY `/mcp-sandbox.html` and 404 elsewhere.
pub fn mcp_sandbox_router() -> Router {
    Router::new()
        .route("/mcp-sandbox.html", get(mcp_sandbox_page))
        .fallback(|| async { StatusCode::NOT_FOUND })
}

/// Discovery endpoint on the main web origin (`GET /mcp-sandbox-origin`) returning the configured
/// separate sandbox origin for `!isTauri()` web clients.
pub async fn mcp_sandbox_origin_json(State(app): State<App>) -> Response {
    let origin = app
        .web
        .as_deref()
        .and_then(|w| w.mcp_sandbox_origin.as_deref());
    let body = serde_json::json!({ "origin": origin }).to_string();
    Response::builder()
        .status(StatusCode::OK)
        .header(CONTENT_TYPE, "application/json")
        .header(CACHE_CONTROL, "no-store")
        .body(Body::from(body))
        .expect("static headers")
}

fn header(h: &HeaderMap, name: impl axum::http::header::AsHeaderName) -> Option<&str> {
    h.get(name).and_then(|v| v.to_str().ok())
}

fn valid_cookie(web: &Web, h: &HeaderMap) -> bool {
    header(h, COOKIE)
        .and_then(cookie::from_header)
        .is_some_and(|v| web.signer.verify(v))
}

/// `false` when the upgrade's `Origin` is the relay's own origin and no valid
/// cookie rides along. Other or absent origins (native apps) pass.
pub fn same_origin_ok(web: &Web, h: &HeaderMap) -> bool {
    let (Some(origin), Some(host)) = (header(h, ORIGIN), header(h, HOST)) else {
        return true;
    };
    let scheme = header(h, "x-forwarded-proto").unwrap_or(if web.tls { "https" } else { "http" });
    let ours = origin
        .strip_prefix(scheme)
        .and_then(|r| r.strip_prefix("://"))
        .is_some_and(|origin_host| origin_host.eq_ignore_ascii_case(host));
    !ours || valid_cookie(web, h)
}

/// Fallback handler: the UI bundle, CSP, and a cookie when none (or a bad one) is present.
/// When the request targets the configured separate sandbox host, only `/mcp-sandbox.html` is
/// served (never cookies, never the chat bundle).
pub async fn pages(State(app): State<App>, req: Request) -> Response {
    let Some(web) = app.web.as_deref() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if let Some(sandbox_host) = web.sandbox_host()
        && header(req.headers(), HOST).is_some_and(|h| h.eq_ignore_ascii_case(sandbox_host))
    {
        return if req.uri().path() == "/mcp-sandbox.html" {
            mcp_sandbox_page().await
        } else {
            StatusCode::NOT_FOUND.into_response()
        };
    }
    let has_cookie = valid_cookie(web, req.headers());
    let res = match web.files.clone().oneshot(req).await {
        Ok(r) => r,
        Err(e) => match e {},
    };
    let mut res = res.map(Body::new);
    if let Ok(csp) = HeaderValue::from_str(&web.page_csp()) {
        res.headers_mut().insert(CONTENT_SECURITY_POLICY, csp);
    }
    if !has_cookie && let Ok(v) = HeaderValue::from_str(&web.signer.set_cookie()) {
        res.headers_mut().append(SET_COOKIE, v);
    }
    res
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use axum::Router;
    use axum::routing::get;

    use super::*;
    use crate::relay::Relay;

    /// A `--web` dir with one `index.html`, and the router `main` builds around it.
    fn app() -> (Router, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("theuth-relay-web-{}", rand::random::<u64>()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("index.html"), "<!doctype html><div id=root></div>").unwrap();
        let web = Arc::new(Web::new(&dir, Signer::new(None), false));
        let app = App {
            relay: Arc::new(Relay::new(64)),
            web: Some(web),
            oauth: Arc::new(crate::oauth_do::DoOauth::new(None)),
            claims: Arc::default(),
            widgets: Arc::default(),
            proxy_hops: 0,
            tls: false,
        };
        let router = Router::new()
            .route("/healthz", get(|| async { "ok" }))
            .fallback(pages)
            .with_state(app);
        (router, dir)
    }

    /// 59 §8.2, decision 12: `/d` (and `/d/`) is the same bundle `/link` serves, same CSP, cookie
    /// issued; the share link's payload is a URL fragment, which no HTTP request line carries — the
    /// server sees `/d` and nothing else (§8.7).
    #[tokio::test]
    async fn d_serves_the_bundle_with_csp() {
        let (router, dir) = app();
        for path in ["/d", "/d/", "/link", "/"] {
            let req = Request::builder().uri(path).body(Body::empty()).unwrap();
            assert!(req.uri().to_string().find('#').is_none());
            let res = router.clone().oneshot(req).await.unwrap();
            assert_eq!(res.status(), StatusCode::OK, "{path}");
            assert_eq!(
                res.headers().get(CONTENT_SECURITY_POLICY).unwrap(),
                CSP,
                "{path}"
            );
            assert!(
                res.headers()
                    .get(SET_COOKIE)
                    .is_some_and(|c| c.to_str().unwrap().starts_with("__Host-link="))
            );
            let body = axum::body::to_bytes(res.into_body(), 1 << 16)
                .await
                .unwrap();
            assert_eq!(&body[..], b"<!doctype html><div id=root></div>", "{path}");
        }
        // Browsers never send the fragment (RFC 9112 §3.2); were one to arrive, `http` keeps it out of
        // the path and query, which is all the relay ever reads or could log.
        let uri: axum::http::Uri = "/d#1.h.d.s".parse().unwrap();
        assert_eq!((uri.path(), uri.query()), ("/d", None));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn mcp_sandbox_router_serves_only_proxy_without_cookies() {
        let router = mcp_sandbox_router();
        let req = Request::builder()
            .uri("/mcp-sandbox.html")
            .body(Body::empty())
            .unwrap();
        let res = router.clone().oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(
            res.headers().get(CONTENT_SECURITY_POLICY).unwrap(),
            MCP_SANDBOX_CSP
        );
        assert!(res.headers().get(SET_COOKIE).is_none());
        assert_eq!(
            res.headers().get(X_CONTENT_TYPE_OPTIONS).unwrap(),
            "nosniff"
        );
        assert_eq!(res.headers().get(CACHE_CONTROL).unwrap(), "no-store");
        assert_eq!(res.headers().get(REFERRER_POLICY).unwrap(), "no-referrer");
        let body = axum::body::to_bytes(res.into_body(), 1 << 16)
            .await
            .unwrap();
        let html = std::str::from_utf8(&body).unwrap();
        assert!(html.contains("ui/notifications/sandbox-proxy-ready"));
        assert!(html.contains("ui/notifications/sandbox-resource-ready"));
        assert!(html.contains("allow-scripts allow-forms"));

        for other in ["/", "/index.html", "/h/abc"] {
            let req = Request::builder().uri(other).body(Body::empty()).unwrap();
            let res = router.clone().oneshot(req).await.unwrap();
            assert_eq!(res.status(), StatusCode::NOT_FOUND, "{other}");
        }
    }

    #[tokio::test]
    async fn sandbox_host_isolates_proxy_and_main_origin_exposes_frame_src() {
        let dir = std::env::temp_dir().join(format!("theuth-relay-sbx-{}", rand::random::<u64>()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("index.html"), "<!doctype html><div id=root></div>").unwrap();
        let web = Arc::new(
            Web::new(&dir, Signer::new(None), true)
                .with_mcp_sandbox_origin(Some("https://sandbox.theuth.io/".into())),
        );
        let app = App {
            relay: Arc::new(Relay::new(64)),
            web: Some(web),
            oauth: Arc::new(crate::oauth_do::DoOauth::new(None)),
            claims: Arc::default(),
            widgets: Arc::default(),
            proxy_hops: 0,
            tls: true,
        };
        let router = Router::new()
            .route("/mcp-sandbox-origin", get(mcp_sandbox_origin_json))
            .fallback(pages)
            .with_state(app);

        // Sandbox host serves proxy with no cookies and refuses `/`.
        let sbx_ok = Request::builder()
            .uri("/mcp-sandbox.html")
            .header(HOST, "sandbox.theuth.io")
            .body(Body::empty())
            .unwrap();
        let res = router.clone().oneshot(sbx_ok).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        assert!(res.headers().get(SET_COOKIE).is_none());

        let sbx_root = Request::builder()
            .uri("/")
            .header(HOST, "sandbox.theuth.io")
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            router.clone().oneshot(sbx_root).await.unwrap().status(),
            StatusCode::NOT_FOUND
        );

        // Main host serves chat bundle with frame-src for sandbox origin and discovery endpoint.
        let main_req = Request::builder()
            .uri("/")
            .header(HOST, "app.theuth.io")
            .body(Body::empty())
            .unwrap();
        let main_res = router.clone().oneshot(main_req).await.unwrap();
        assert_eq!(main_res.status(), StatusCode::OK);
        assert!(
            main_res
                .headers()
                .get(CONTENT_SECURITY_POLICY)
                .unwrap()
                .to_str()
                .unwrap()
                .contains("frame-src https://sandbox.theuth.io")
        );

        let origin_req = Request::builder()
            .uri("/mcp-sandbox-origin")
            .header(HOST, "app.theuth.io")
            .body(Body::empty())
            .unwrap();
        let origin_res = router.clone().oneshot(origin_req).await.unwrap();
        let body = axum::body::to_bytes(origin_res.into_body(), 1 << 16)
            .await
            .unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&body).unwrap(),
            serde_json::json!({ "origin": "https://sandbox.theuth.io" })
        );

        let _ = std::fs::remove_dir_all(dir);
    }
}
