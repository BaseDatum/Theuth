//! `theuth-relay`: a stateless relay that maps a harness id to one harness
//! WebSocket and copies opaque encrypted frames between it and that
//! harness's devices (design doc 31 §5), routes push notifications
//! (design doc 42 §4–§5), and hosts the encrypted widget snapshot mailbox (T-822).

mod claim;
mod cookie;
mod frame;
mod oauth_do;
/// Push notification routing, APNs/FCM senders, and `/push/v1` server.
pub mod push;
/// Wire push record encoder/decoder.
pub mod record;
/// Stateless WebSocket relay core and metrics.
pub mod relay;
mod site;
mod stage;
mod web;
/// Encrypted per-device widget snapshot mailbox (`/widgets/v1/mailbox/*`).
pub mod widgets;

use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use anyhow::{Context, bail};
use axum::Router;
use axum::extract::connect_info::ConnectInfo;
use axum::extract::ws::WebSocketUpgrade;
use axum::extract::{Path, RawQuery, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum_server::Handle;
use axum_server::accept::NoDelayAcceptor;
use axum_server::tls_rustls::{RustlsAcceptor, RustlsConfig};
use base64::Engine;
use clap::{Parser, Subcommand};
use tokio::task::JoinSet;

use crate::push::{Push, PushConfig, ServeMode};
use crate::relay::Relay;

/// `theuth-relay --listen 0.0.0.0:8787 [--tls <cert.pem> <key.pem>] [--web <dir>] [--site <dir> --site-listen 0.0.0.0:8788] [--max-conns 64] [--cookie-secret <hex>]`
#[derive(Parser, Debug)]
#[command(
    name = "theuth-relay",
    version,
    about = "Stateless encrypted-frame relay between theuth harnesses and devices"
)]
struct Cli {
    /// Optional subcommand (e.g. `theuth-relay push send ...`).
    #[command(subcommand)]
    cmd: Option<Cmd>,
    /// Address to listen on.
    #[arg(long, default_value = "0.0.0.0:8787")]
    listen: SocketAddr,
    /// Terminate TLS in-process: certificate chain and private key PEM files.
    #[arg(long, num_args = 2, value_names = ["CERT", "KEY"])]
    tls: Option<Vec<PathBuf>>,
    /// Serve this directory (the UI bundle) at `/`, `/link` and `/assets/*`.
    #[arg(long)]
    web: Option<PathBuf>,
    /// Optional separate origin (`https://sandbox.theuth.io`) serving `/mcp-sandbox.html` for MCP Apps (design 246 §9 Q4).
    #[arg(long, env = "THEUTH_RELAY_MCP_SANDBOX_ORIGIN")]
    mcp_sandbox_origin: Option<String>,
    /// Optional dedicated listener serving ONLY `/mcp-sandbox.html` (no cookies, no UI bundle, no WS).
    #[arg(long, env = "THEUTH_RELAY_MCP_SANDBOX_LISTEN")]
    mcp_sandbox_listen: Option<SocketAddr>,
    /// Serve this directory (the theuth.io marketing page) on `--site-listen`, plain static files.
    #[arg(long)]
    site: Option<PathBuf>,
    /// Address for `--site`.
    #[arg(long, default_value = "0.0.0.0:8788")]
    site_listen: SocketAddr,
    /// Optional Umami website id injected into HTML served from `--site`; empty/absent disables tracking.
    #[arg(long, env = "THEUTH_SITE_UMAMI_WEBSITE_ID")]
    site_umami_website_id: Option<String>,
    /// Comma-separated hostnames for Umami `data-domains` on `--site`.
    #[arg(long, env = "THEUTH_SITE_UMAMI_DOMAINS", default_value = site::DEFAULT_UMAMI_DOMAINS)]
    site_umami_domains: String,
    /// Device conns per harness before `CLOSE 3`.
    #[arg(long, default_value_t = 64)]
    max_conns: usize,
    /// Hex secret for the browser cookie HMAC; empty or absent → random per start.
    #[arg(long, env = "THEUTH_RELAY_COOKIE_SECRET")]
    cookie_secret: Option<String>,
    /// DigitalOcean OAuth app client id (cloud-node sign-in); empty or absent → `/oauth/digitalocean/*` answer 503.
    #[arg(long, env = "THEUTH_DO_OAUTH_CLIENT_ID", hide_env_values = true)]
    do_oauth_client_id: Option<String>,
    /// DigitalOcean OAuth app client secret; empty or absent → `/oauth/digitalocean/*` answer 503.
    #[arg(long, env = "THEUTH_DO_OAUTH_CLIENT_SECRET", hide_env_values = true)]
    do_oauth_client_secret: Option<String>,
    /// `redirect_uri` registered with the DigitalOcean OAuth app (self-hosted relays change it).
    #[arg(long, env = "THEUTH_DO_OAUTH_REDIRECT", default_value = oauth_do::DEFAULT_REDIRECT)]
    do_oauth_redirect: String,
    /// DigitalOcean's token endpoint (tests).
    #[arg(long, env = "THEUTH_DO_OAUTH_TOKEN_URL", default_value = oauth_do::TOKEN_URL, hide = true)]
    do_oauth_token_url: String,

    // --- Push notification flags (design doc 42, contract §4.1) ---
    /// APNs `.p8` key file path or inline PEM; absent file disables APNs route with a warning.
    #[arg(long, env = "THEUTH_RELAY_APNS_KEY", hide_env_values = true)]
    apns_key: Option<String>,
    /// 10-char Apple APNs Key ID.
    #[arg(long, env = "THEUTH_RELAY_APNS_KEY_ID")]
    apns_key_id: Option<String>,
    /// 10-char Apple Team ID.
    #[arg(long, env = "THEUTH_RELAY_APNS_TEAM")]
    apns_team: Option<String>,
    /// APNs bundle IDs (`apns-topic`), comma-separated or repeated.
    #[arg(long, env = "THEUTH_RELAY_APNS_TOPICS", value_delimiter = ',')]
    apns_topic: Vec<String>,
    /// Optional separate APNs sandbox `.p8` key file path or inline PEM (when primary key is prod-only).
    #[arg(long, env = "THEUTH_RELAY_APNS_SANDBOX_KEY", hide_env_values = true)]
    apns_sandbox_key: Option<String>,
    /// Optional 10-char Apple APNs sandbox Key ID (required when `--apns-sandbox-key` is set).
    #[arg(long, env = "THEUTH_RELAY_APNS_SANDBOX_KEY_ID")]
    apns_sandbox_key_id: Option<String>,
    /// Optional 10-char Apple APNs sandbox Team ID (defaults to `--apns-team` when omitted).
    #[arg(long, env = "THEUTH_RELAY_APNS_SANDBOX_TEAM")]
    apns_sandbox_team: Option<String>,
    /// FCM service-account JSON file path or inline JSON; absent file disables FCM route with a warning.
    #[arg(long, env = "THEUTH_RELAY_FCM_CREDENTIALS", hide_env_values = true)]
    fcm_credentials: Option<String>,
    /// FCM Android package names, comma-separated or repeated.
    #[arg(long, env = "THEUTH_RELAY_FCM_PACKAGES", value_delimiter = ',')]
    fcm_package: Vec<String>,
    /// Upstream push relay URL or `none` to disable forwarding.
    #[arg(long, env = "THEUTH_RELAY_PUSH_UPSTREAM", default_value = push::DEFAULT_UPSTREAM)]
    push_upstream: String,
    /// Serve `GET`/`POST /push/v1` (`off`, `open`, `registered`).
    #[arg(long, env = "THEUTH_RELAY_PUSH_SERVE", value_enum, default_value_t = ServeMode::Off)]
    push_serve: ServeMode,
    /// YAML caller allowlist/quotas file; reloaded on `SIGHUP`.
    #[arg(long, env = "THEUTH_RELAY_PUSH_CALLERS")]
    push_callers: Option<PathBuf>,
    /// Caller Ed25519 key (path or 43-char base64url 32-byte seed).
    #[arg(long, env = "THEUTH_RELAY_PUSH_KEY", hide_env_values = true)]
    push_key: Option<String>,
    /// Global `/push/v1` rate cap (requests/sec).
    #[arg(long, env = "THEUTH_RELAY_PUSH_MAX_PER_SEC", default_value_t = 200)]
    push_max_per_sec: u32,
    /// Number of trusted appending proxies for `X-Forwarded-For` (`0` = TCP peer).
    #[arg(long, env = "THEUTH_RELAY_PROXY_HOPS", default_value_t = 0)]
    proxy_hops: usize,
    /// Override APNs base URL (debug builds / tests only).
    #[cfg(debug_assertions)]
    #[arg(long, env = "THEUTH_RELAY_APNS_HOST", hide = true)]
    apns_host: Option<String>,
    /// Override FCM base URL (debug builds / tests only).
    #[cfg(debug_assertions)]
    #[arg(long, env = "THEUTH_RELAY_FCM_HOST", hide = true)]
    fcm_host: Option<String>,
}

#[derive(Subcommand, Debug)]
enum Cmd {
    /// Push notification utilities.
    Push {
        #[command(subcommand)]
        cmd: PushCmd,
    },
}

#[derive(Subcommand, Debug)]
enum PushCmd {
    /// Sign and send one push record to a `/push/v1` endpoint.
    Send(push::SendArgs),
}

/// Router state.
#[derive(Clone)]
pub struct App {
    relay: Arc<Relay>,
    web: Option<Arc<web::Web>>,
    oauth: Arc<oauth_do::DoOauth>,
    /// Link-claim rendezvous of phone-made cloud nodes (`claim`, 224 §16.12).
    claims: Arc<claim::Claims>,
    /// Encrypted per-device widget snapshot mailbox (`widgets`, T-822).
    widgets: Arc<widgets::WidgetMailboxes>,
    /// Trusted appending proxy count (`--proxy-hops`).
    proxy_hops: usize,
    /// Whether TLS is terminated in-process (`--tls`).
    tls: bool,
}

impl App {
    /// Construct a minimal in-process relay [`App`] for integration tests (with push + widget mailbox).
    #[doc(hidden)]
    pub fn for_inproc_test(
        push_cfg: PushConfig,
    ) -> anyhow::Result<(Self, Arc<Relay>, Arc<widgets::WidgetMailboxes>)> {
        let push = Arc::new(Push::from_config(push_cfg)?);
        let relay = Arc::new(Relay::with_push(64, push));
        let widgets = Arc::new(widgets::WidgetMailboxes::default());
        let app = Self {
            relay: relay.clone(),
            web: None,
            oauth: Arc::new(oauth_do::DoOauth::new(None)),
            claims: Arc::default(),
            widgets: widgets.clone(),
            proxy_hops: 0,
            tls: false,
        };
        Ok((app, relay, widgets))
    }
}

/// Binary entrypoint for `theuth-relay`.
pub fn main_entry() -> anyhow::Result<()> {
    platform::version::set(env!("CARGO_PKG_VERSION"));
    let cli = Cli::parse();
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    tracing_subscriber::fmt().with_env_filter(filter).init();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    if let Some(Cmd::Push {
        cmd: PushCmd::Send(mut args),
    }) = cli.cmd
    {
        if args.push_key.is_none() {
            args.push_key = cli.push_key;
        }
        let cookie_secret = decode_cookie_secret(cli.cookie_secret.as_deref())?;
        let (status, body) = rt.block_on(push::execute_send(&args, cookie_secret.as_deref()))?;
        if body.is_empty() {
            println!("{}", status.as_u16());
        } else {
            println!("{} {body}", status.as_u16());
        }
        if status != StatusCode::NO_CONTENT {
            std::process::exit(1);
        }
        return Ok(());
    }
    rt.block_on(run(cli))
}

fn decode_cookie_secret(raw: Option<&str>) -> anyhow::Result<Option<Vec<u8>>> {
    match raw {
        None | Some("") => Ok(None),
        Some(s) => Ok(Some(hex::decode(s).context("--cookie-secret must be hex")?)),
    }
}

/// Build the main HTTP/WS router for `app`.
pub fn build_router(app: App) -> Router {
    let proxy_hops = app.proxy_hops;
    build_router_with_stages(
        app,
        Arc::new(stage::Stages::default().with_proxy_hops(proxy_hops)),
    )
}

pub(crate) fn build_router_with_stages(app: App, stages: Arc<stage::Stages>) -> Router {
    let has_web = app.web.is_some();
    let mut router = Router::new()
        .route("/h/{id}", get(socket))
        .route("/healthz", get(|| async { "ok" }))
        .route("/metrics", get(metrics))
        .merge(oauth_do::routes())
        .merge(claim::routes())
        .merge(widgets::routes())
        .merge(push::routes());
    if has_web {
        router = router
            .route("/mcp-sandbox-origin", get(web::mcp_sandbox_origin_json))
            .fallback(web::pages);
    }
    router.with_state(app).merge(stage::routes(stages))
}

async fn run(cli: Cli) -> anyhow::Result<()> {
    let tls = match cli.tls.as_deref() {
        None => None,
        Some([cert, key]) => {
            if rustls::crypto::CryptoProvider::get_default().is_none() {
                let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
            }
            Some(
                RustlsConfig::from_pem_file(cert, key)
                    .await
                    .with_context(|| format!("--tls {} {}", cert.display(), key.display()))?,
            )
        }
        Some(_) => bail!("--tls takes exactly <cert.pem> <key.pem>"),
    };
    let secret = decode_cookie_secret(cli.cookie_secret.as_deref())?;

    #[cfg(debug_assertions)]
    let (apns_host, fcm_host) = (cli.apns_host, cli.fcm_host);
    #[cfg(not(debug_assertions))]
    let (apns_host, fcm_host) = (None, None);

    let push = Arc::new(Push::from_config(PushConfig {
        apns_key: cli.apns_key,
        apns_key_id: cli.apns_key_id,
        apns_team: cli.apns_team,
        apns_topics: cli.apns_topic,
        apns_sandbox_key: cli.apns_sandbox_key,
        apns_sandbox_key_id: cli.apns_sandbox_key_id,
        apns_sandbox_team: cli.apns_sandbox_team,
        fcm_credentials: cli.fcm_credentials,
        fcm_packages: cli.fcm_package,
        push_upstream: cli.push_upstream,
        push_serve: cli.push_serve,
        push_callers: cli.push_callers,
        push_key: cli.push_key,
        push_max_per_sec: cli.push_max_per_sec,
        cookie_secret: secret.clone(),
        apns_host,
        fcm_host,
        ..Default::default()
    })?);

    let web = cli.web.as_deref().map(|dir| {
        Arc::new(
            web::Web::new(dir, cookie::Signer::new(secret), tls.is_some())
                .with_mcp_sandbox_origin(cli.mcp_sandbox_origin.clone()),
        )
    });
    let relay = Arc::new(Relay::with_push(cli.max_conns, push.clone()));
    push.spawn_background(relay.shutdown.clone());

    let app = App {
        relay: relay.clone(),
        web: web.clone(),
        oauth: Arc::new(oauth_do::DoOauth::new(oauth_do::Config::from_parts(
            cli.do_oauth_client_id,
            cli.do_oauth_client_secret,
            cli.do_oauth_redirect,
            cli.do_oauth_token_url,
        ))),
        claims: Arc::default(),
        widgets: Arc::default(),
        proxy_hops: cli.proxy_hops,
        tls: tls.is_some(),
    };

    let router = build_router(app);

    let handle = Handle::new();
    let mut servers = JoinSet::new();
    servers.spawn(serve(cli.listen, tls.clone(), router, handle.clone()));
    if let Some(dir) = cli.site.as_deref() {
        let site = site::Site::new(
            dir,
            cli.site_umami_website_id.as_deref(),
            Some(cli.site_umami_domains.as_str()),
        )
        .router();
        servers.spawn(serve(cli.site_listen, tls.clone(), site, handle.clone()));
    }
    if let Some(sandbox_addr) = cli.mcp_sandbox_listen {
        servers.spawn(serve(
            sandbox_addr,
            tls.clone(),
            web::mcp_sandbox_router(),
            handle.clone(),
        ));
    }
    tracing::info!(
        listen = %cli.listen,
        tls = cli.tls.is_some(),
        web = ?cli.web,
        site = ?cli.site,
        max_conns = cli.max_conns,
        proxy_hops = cli.proxy_hops,
        push_serve = ?push.serve_mode(),
        push_upstream = %push.upstream_display(),
        push_routes = ?push.route_summary(),
        push_caller_key = %push.identity().key_prefix(),
        push_caller_source = ?push.identity().source(),
        "theuth-relay up"
    );

    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        r = platform::process::stop_signal() => r?,
        r = servers.join_next() => return r.expect("one server")?.context("serve"),
    }
    tracing::info!("shutting down");
    handle.graceful_shutdown(Some(Duration::from_secs(5)));
    relay.stop();
    let drain = tokio::time::Instant::now() + Duration::from_secs(3);
    while relay.metrics.sockets.load(Ordering::Relaxed) > 0 && tokio::time::Instant::now() < drain {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    while let Some(r) = servers.join_next().await {
        r?.context("serve")?;
    }
    Ok(())
}

/// One listener. TCP_NODELAY: a relayed frame must not wait for Nagle behind a previous small write.
async fn serve(
    addr: SocketAddr,
    tls: Option<RustlsConfig>,
    router: Router,
    handle: Handle<SocketAddr>,
) -> std::io::Result<()> {
    let svc = router.into_make_service_with_connect_info::<SocketAddr>();
    let server = axum_server::bind(addr).handle(handle);
    match tls {
        Some(cfg) => {
            server
                .acceptor(RustlsAcceptor::new(cfg).acceptor(NoDelayAcceptor))
                .serve(svc)
                .await
        }
        None => server.acceptor(NoDelayAcceptor).serve(svc).await,
    }
}

async fn metrics(State(app): State<App>) -> String {
    let mut s = app.relay.render_metrics();
    app.widgets.render_metrics(&mut s);
    s
}

/// `/h/<id>`: device socket, or the harness uplink with `?role=harness`.
async fn socket(
    State(app): State<App>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Path(id): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    let Some(id) = decode_id(&id) else {
        return (StatusCode::BAD_REQUEST, "bad harness id").into_response();
    };
    if !app.relay.allow(client_ip(&headers, addr, app.proxy_hops)) {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    }
    if let Some(web) = app.web.as_deref()
        && !web::same_origin_ok(web, &headers)
    {
        app.relay
            .metrics
            .cookie_rejected
            .fetch_add(1, Ordering::Relaxed);
        return StatusCode::FORBIDDEN.into_response();
    }
    let ws = ws
        .protocols([relay::PROTOCOL_V3, relay::PROTOCOL_V2, relay::PROTOCOL])
        .max_message_size(frame::MAX_MESSAGE)
        .max_frame_size(frame::MAX_MESSAGE)
        .read_buffer_size(4096);
    let Some(selected) = ws.selected_protocol() else {
        return (
            StatusCode::BAD_REQUEST,
            "Sec-WebSocket-Protocol: theuth-link-3, theuth-link-2, or theuth-link-1 required",
        )
            .into_response();
    };
    let v2 = selected == relay::PROTOCOL_V3 || selected == relay::PROTOCOL_V2;
    let harness = query
        .as_deref()
        .is_some_and(|q| q.split('&').any(|kv| kv == "role=harness"));
    let relay = app.relay.clone();
    ws.on_upgrade(move |sock| async move {
        if harness {
            relay::uplink(relay, id, v2, sock).await
        } else {
            relay::device(relay, id, sock).await
        }
    })
}

/// base64url (no pad) of exactly 32 bytes.
fn decode_id(s: &str) -> Option<[u8; 32]> {
    let v = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(s)
        .ok()?;
    v.try_into().ok()
}

/// Extract the client IP using `--proxy-hops` trusted appending proxies (contract §4.1):
/// `0` = TCP peer; `n > 0` = `n`-th valid IP from the right in `X-Forwarded-For`
/// (falling back to the TCP peer if fewer than `n` valid IPs are present).
pub(crate) fn client_ip(h: &HeaderMap, addr: SocketAddr, proxy_hops: usize) -> IpAddr {
    if proxy_hops == 0 {
        return addr.ip();
    }
    let ips: Vec<IpAddr> = h
        .get_all("x-forwarded-for")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .filter_map(|s| s.trim().parse::<IpAddr>().ok())
        .collect();
    ips.len()
        .checked_sub(proxy_hops)
        .map(|idx| ips[idx])
        .unwrap_or_else(|| addr.ip())
}
