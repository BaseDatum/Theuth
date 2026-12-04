//! Per-session loopback TCP relays for exact `host:port` rules (design doc 232 §23.3).
//!
//! For `fence >= standard`, every concrete `host:port` or `ip:port` host rule gets a
//! tokio loopback listener `127.0.0.1:N` inside the daemon. Sandboxed processes are
//! granted kernel-level outbound TCP access ONLY to `localhost:N` (instead of a
//! port-wide `*:port` Seatbelt rule), making exact-host enforcement real on macOS.
//!
//! On every accepted connection, the relay resolves DNS inside the daemon, re-checks
//! `(host, port)` and **every** resolved IP against the session's [`HostRuleSet`]
//! (backed by [`access_rules`], refusing private/LAN/tailnet/metadata IPs unless
//! explicitly listed), and connects directly to a validated `SocketAddr`.

use std::collections::{BTreeMap, HashMap};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use parking_lot::{Mutex, RwLock};
use runtime::SessionId;
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tools::spawn_wrap::RelayInfo;

use crate::proxy::HostResolver;
use crate::rules::{HostRuleSet, RelayTarget};

/// Per-connection DNS lookup timeout for relays.
const RELAY_DNS_TIMEOUT: Duration = Duration::from_secs(5);
/// Per-address upstream TCP connect timeout for relays.
const RELAY_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// Format the environment variable exported for a relay target:
/// `THEUTH_RELAY_<HOST_UPPER_SNAKE>_<PORT>` (§23.3).
///
/// Examples:
/// - `("db.example.com", 5432)` → `"THEUTH_RELAY_DB_EXAMPLE_COM_5432"`
/// - `("10.40.0.5", 5432)` → `"THEUTH_RELAY_10_40_0_5_5432"`
/// - `("my-db.internal", 6379)` → `"THEUTH_RELAY_MY_DB_INTERNAL_6379"`
#[must_use]
pub fn relay_env_var_name(host: &str, port: u16) -> String {
    let stripped = host
        .trim()
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host.trim())
        .trim_end_matches('.');

    let mut upper = String::with_capacity(stripped.len());
    let mut prev_underscore = false;
    for ch in stripped.chars() {
        if ch.is_ascii_alphanumeric() {
            upper.push(ch.to_ascii_uppercase());
            prev_underscore = false;
        } else if !prev_underscore && !upper.is_empty() {
            upper.push('_');
            prev_underscore = true;
        }
    }
    let clean = upper.trim_matches('_');
    if clean.is_empty() {
        format!("THEUTH_RELAY_HOST_{port}")
    } else {
        format!("THEUTH_RELAY_{clean}_{port}")
    }
}

struct RelayHandle {
    target: RelayTarget,
    local_port: u16,
    shutdown: CancellationToken,
    task: Mutex<Option<JoinHandle<()>>>,
}

impl RelayHandle {
    fn shutdown(&self) {
        self.shutdown.cancel();
        if let Some(handle) = self.task.lock().take() {
            handle.abort();
        }
    }
}

impl Drop for RelayHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Manages all active loopback TCP relays for a single guarded session.
pub struct SessionRelays {
    session: SessionId,
    resolver: Arc<dyn HostResolver>,
    rules: Arc<RwLock<HostRuleSet>>,
    relays: Mutex<HashMap<String, Arc<RelayHandle>>>,
}

impl SessionRelays {
    /// Create a new relay manager sharing the session's live [`HostRuleSet`].
    #[must_use]
    pub fn new(
        session: SessionId,
        resolver: Arc<dyn HostResolver>,
        rules: Arc<RwLock<HostRuleSet>>,
    ) -> Self {
        Self {
            session,
            resolver,
            rules,
            relays: Mutex::new(HashMap::new()),
        }
    }

    /// Reconcile active relay listeners against `targets`:
    /// - Keeps existing listeners whose `target` is still present (preserving their ports).
    /// - Starts new loopback listeners for newly added targets.
    /// - Shuts down listeners for removed targets.
    pub async fn sync(&self, targets: &[RelayTarget]) -> anyhow::Result<()> {
        let wanted: HashMap<String, RelayTarget> = targets
            .iter()
            .cloned()
            .map(|t| (t.target.clone(), t))
            .collect();

        // Remove stale relays first.
        let removed: Vec<Arc<RelayHandle>> = {
            let mut map = self.relays.lock();
            let stale_keys: Vec<String> = map
                .keys()
                .filter(|k| !wanted.contains_key(*k))
                .cloned()
                .collect();
            stale_keys
                .into_iter()
                .filter_map(|k| map.remove(&k))
                .collect()
        };
        for handle in removed {
            handle.shutdown();
        }

        // Determine targets needing new listeners.
        let to_start: Vec<RelayTarget> = {
            let map = self.relays.lock();
            targets
                .iter()
                .filter(|t| !map.contains_key(&t.target))
                .cloned()
                .collect()
        };

        for target in to_start {
            let handle = self.start_one(target.clone()).await?;
            let mut map = self.relays.lock();
            if let Some(prev) = map.insert(target.target.clone(), handle) {
                prev.shutdown();
            }
        }

        Ok(())
    }

    async fn start_one(&self, target: RelayTarget) -> anyhow::Result<Arc<RelayHandle>> {
        let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .await
            .with_context(|| format!("bind loopback relay for {}", target.target))?;
        let local_port = listener
            .local_addr()
            .context("query relay local_addr")?
            .port();

        let shutdown = CancellationToken::new();
        let loop_shutdown = shutdown.clone();
        let session = self.session;
        let resolver = self.resolver.clone();
        let rules = self.rules.clone();
        let loop_target = target.clone();

        let task = tokio::spawn(async move {
            relay_accept_loop(
                listener,
                session,
                loop_target,
                resolver,
                rules,
                loop_shutdown,
            )
            .await;
        });

        tracing::info!(
            session = %self.session,
            target = %target.target,
            local_port,
            "guard session TCP relay started"
        );

        Ok(Arc::new(RelayHandle {
            target,
            local_port,
            shutdown,
            task: Mutex::new(Some(task)),
        }))
    }

    /// Return sorted [`RelayInfo`] entries for every active relay in this session.
    #[must_use]
    pub fn infos(&self) -> Vec<RelayInfo> {
        let mut out: Vec<RelayInfo> = self
            .relays
            .lock()
            .values()
            .map(|h| RelayInfo {
                target: h.target.target.clone(),
                local_port: h.local_port,
            })
            .collect();
        out.sort();
        out
    }

    /// Return sorted local loopback ports bound by active relays.
    #[must_use]
    pub fn local_ports(&self) -> Vec<u16> {
        let mut ports: Vec<u16> = self.relays.lock().values().map(|h| h.local_port).collect();
        ports.sort_unstable();
        ports.dedup();
        ports
    }

    /// Return `THEUTH_RELAY_<HOST_UPPER_SNAKE>_<PORT>=127.0.0.1:<local_port>` env vars
    /// for all active relays.
    #[must_use]
    pub fn env_vars(&self) -> BTreeMap<String, String> {
        let mut out = BTreeMap::new();
        for handle in self.relays.lock().values() {
            let key = relay_env_var_name(&handle.target.host, handle.target.port);
            let val = format!("127.0.0.1:{}", handle.local_port);
            out.insert(key, val);
        }
        out
    }

    /// Shut down every active relay listener in this session.
    pub fn shutdown(&self) {
        let handles: Vec<Arc<RelayHandle>> = {
            let mut map = self.relays.lock();
            map.drain().map(|(_, v)| v).collect()
        };
        for handle in handles {
            handle.shutdown();
        }
    }
}

impl Drop for SessionRelays {
    fn drop(&mut self) {
        self.shutdown();
    }
}

async fn relay_accept_loop(
    listener: TcpListener,
    session: SessionId,
    target: RelayTarget,
    resolver: Arc<dyn HostResolver>,
    rules: Arc<RwLock<HostRuleSet>>,
    shutdown: CancellationToken,
) {
    loop {
        tokio::select! {
            biased;
            () = shutdown.cancelled() => break,
            res = listener.accept() => {
                match res {
                    Ok((client, _peer)) => {
                        let t = target.clone();
                        let r = resolver.clone();
                        let rules_ref = rules.clone();
                        tokio::spawn(async move {
                            handle_relay_connection(client, session, &t, r.as_ref(), &rules_ref).await;
                        });
                    }
                    Err(err) => {
                        tracing::warn!(
                            session = %session,
                            target = %target.target,
                            error = %err,
                            "guard relay accept error"
                        );
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                }
            }
        }
    }
}

async fn handle_relay_connection(
    mut client: TcpStream,
    session: SessionId,
    target: &RelayTarget,
    resolver: &dyn HostResolver,
    rules: &RwLock<HostRuleSet>,
) {
    // 1. Resolve target host inside the daemon (or parse IP literal directly).
    let resolved_ips = if let Ok(ip) = target.host.parse::<IpAddr>() {
        vec![ip]
    } else {
        match tokio::time::timeout(
            RELAY_DNS_TIMEOUT,
            resolver.resolve(&target.host, target.port),
        )
        .await
        {
            Ok(Ok(ips)) if !ips.is_empty() => ips,
            Ok(Ok(_)) => {
                tracing::warn!(
                    session = %session,
                    target = %target.target,
                    "guard relay DNS returned no records"
                );
                return;
            }
            Ok(Err(err)) => {
                tracing::warn!(
                    session = %session,
                    target = %target.target,
                    error = %err,
                    "guard relay DNS lookup failed"
                );
                return;
            }
            Err(_) => {
                tracing::warn!(
                    session = %session,
                    target = %target.target,
                    "guard relay DNS lookup timed out"
                );
                return;
            }
        }
    };

    // 2. Re-check target + EVERY resolved IP against access-rules via HostRuleSet
    //    (refuses private/LAN/Tailscale/metadata IPs unless explicitly listed).
    let eval = {
        let rs = rules.read();
        rs.evaluate_resolved(&target.host, target.port, &resolved_ips)
    };
    if !eval.is_allowed() {
        tracing::warn!(
            session = %session,
            target = %target.target,
            resolved_ips = ?resolved_ips,
            rule = ?eval.matched_rule,
            reason = %eval.reason,
            "guard relay denied connection after DNS check"
        );
        return;
    }

    // 3. Connect directly to a validated SocketAddr (no TOCTOU re-resolution).
    let mut connected = None;
    for ip in resolved_ips {
        let addr = SocketAddr::new(ip, target.port);
        match tokio::time::timeout(RELAY_CONNECT_TIMEOUT, TcpStream::connect(addr)).await {
            Ok(Ok(stream)) => {
                connected = Some(stream);
                break;
            }
            Ok(Err(err)) => {
                tracing::debug!(
                    session = %session,
                    target = %target.target,
                    %addr,
                    error = %err,
                    "guard relay upstream connect failed"
                );
            }
            Err(_) => {
                tracing::debug!(
                    session = %session,
                    target = %target.target,
                    %addr,
                    "guard relay upstream connect timed out"
                );
            }
        }
    }

    let Some(mut upstream) = connected else {
        return;
    };

    let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    struct StaticResolver {
        ips: Vec<IpAddr>,
    }

    #[async_trait]
    impl HostResolver for StaticResolver {
        async fn resolve(&self, _host: &str, _port: u16) -> std::io::Result<Vec<IpAddr>> {
            Ok(self.ips.clone())
        }
    }

    #[test]
    fn relay_env_var_name_formats_host_and_ip() {
        assert_eq!(
            relay_env_var_name("db.example.com", 5432),
            "THEUTH_RELAY_DB_EXAMPLE_COM_5432"
        );
        assert_eq!(
            relay_env_var_name("10.40.0.5", 5432),
            "THEUTH_RELAY_10_40_0_5_5432"
        );
        assert_eq!(
            relay_env_var_name("my-svc.prod.internal.", 6379),
            "THEUTH_RELAY_MY_SVC_PROD_INTERNAL_6379"
        );
        assert_eq!(
            relay_env_var_name("[fd7a:115c::1]", 443),
            "THEUTH_RELAY_FD7A_115C_1_443"
        );
    }

    #[tokio::test]
    async fn relay_forwards_allowed_target_and_blocks_private_dns_rebind() {
        // Start an echo test listener on loopback.
        let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_port = upstream.local_addr().unwrap().port();
        let srv = tokio::spawn(async move {
            if let Ok((mut s, _)) = upstream.accept().await {
                let mut buf = [0u8; 4];
                if s.read_exact(&mut buf).await.is_ok() {
                    let _ = s.write_all(&buf).await;
                }
            }
        });

        // 1. Explicitly listed 127.0.0.1:<port> forwards traffic cleanly.
        let rules = Arc::new(RwLock::new(
            HostRuleSet::parse_all_with_fence(
                [format!("127.0.0.1:{upstream_port}")],
                access_rules::Fence::Standard,
            )
            .unwrap(),
        ));
        let relays = SessionRelays::new(
            SessionId::new(),
            Arc::new(StaticResolver {
                ips: vec!["127.0.0.1".parse().unwrap()],
            }),
            rules.clone(),
        );
        let targets = rules.read().relay_targets();
        relays.sync(&targets).await.unwrap();
        let infos = relays.infos();
        assert_eq!(infos.len(), 1);
        assert_eq!(infos[0].target, format!("127.0.0.1:{upstream_port}"));

        let mut client = TcpStream::connect(("127.0.0.1", infos[0].local_port))
            .await
            .unwrap();
        client.write_all(b"ping").await.unwrap();
        let mut resp = [0u8; 4];
        client.read_exact(&mut resp).await.unwrap();
        assert_eq!(&resp, b"ping");
        srv.await.unwrap();
        relays.shutdown();

        // 2. Hostname rule whose DNS resolves to unlisted private IP (127.0.0.1) is refused!
        let bad_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let bad_port = bad_listener.local_addr().unwrap().port();
        let rebind_rules = Arc::new(RwLock::new(
            HostRuleSet::parse_all_with_fence(
                [format!("db.example.com:{bad_port}")],
                access_rules::Fence::Standard,
            )
            .unwrap(),
        ));
        let rebind_relays = SessionRelays::new(
            SessionId::new(),
            Arc::new(StaticResolver {
                ips: vec!["127.0.0.1".parse().unwrap()],
            }),
            rebind_rules.clone(),
        );
        let rebind_targets = rebind_rules.read().relay_targets();
        rebind_relays.sync(&rebind_targets).await.unwrap();
        let rebind_port = rebind_relays.infos()[0].local_port;

        let mut c = TcpStream::connect(("127.0.0.1", rebind_port))
            .await
            .unwrap();
        let mut b = [0u8; 1];
        // Relay must close the connection immediately without forwarding.
        let n = c.read(&mut b).await.unwrap();
        assert_eq!(n, 0, "rebind to unlisted private IP must be refused");
        rebind_relays.shutdown();
        drop(bad_listener);
    }
}
