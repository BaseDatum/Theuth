# Relay deployment

Two processes on `*.theuth.io`, one certificate:

| Process | Host | Serves | Ports (container) |
|---|---|---|---|
| `theuth-relay` (`crates/relay`, design doc 31) | `relay.theuth.io`, `app.theuth.io`, `theuth.io` | device ↔ engine link over WebSocket, browser UI, site | 8787/tcp, 8788/tcp |
| `iroh-relay` (upstream, design doc 67 §4.2) | `iroh.relay.theuth.io` | engine ↔ engine mesh fallback and QUIC hole-punch probe | 8443/tcp, 7842/udp, 8080/tcp, 9090/tcp |

- `compose.yaml` — single host: `theuth-relay` behind Caddy (automatic TLS), `iroh-relay` beside it.
- `k8s/base` + `k8s/rwx-dev` — kustomize; HAProxy ingress, cert-manager certificate `theuth-io-cert-tls`.
- The Secret `theuth-relay` (`cookie-secret`, the HMAC key behind the `__Host-link` cookie) is **not** in this repo: create it out of band before the first apply — `kubectl -n theuth create secret generic theuth-relay --from-literal=cookie-secret="$(openssl rand -hex 32)"`. Rotating it drops every existing `__Host-link` cookie; browsers re-fetch on the next page load.
- `Dockerfile` builds `theuth-relay`; `Dockerfile.iroh-relay` builds the upstream `iroh-relay` binary.

## theuth relay

See `crates/relay` and design doc 31 §5. Stateless per connection except the in-memory uplink table, so the ingress hashes on URI (`/h/<id>`).

## Push

Push notifications wake suspended iOS and Android phones when a paired engine has an alert (design doc [`docs/design/42-push.md`](../../docs/design/42-push.md)).

### Default forwarding (`https://relay.theuth.io`)

Apple only accepts APNs pushes signed by the publisher of the app bundle ID (`io.theuth.ios`), and Google only accepts FCM pushes from the Firebase project registered for the Android package (`io.theuth.android`). Because a self-hosted relay does not hold the official app's publisher credentials, `theuth-relay` defaults `--push-upstream` (`THEUTH_RELAY_PUSH_UPSTREAM`) to `https://relay.theuth.io` (and `compose.yaml` exposes it as `PUSH_UPSTREAM:-https://relay.theuth.io`).

- **What is forwarded:** zero message content, zero session IDs, zero titles — only the versioned binary push record (`event` byte `1` Response ready / `2` Needs you / `3` Turn failed, `family` APNs/FCM, `app` ID, APNs `sandbox` flag, and device token/FID) sent to `POST https://relay.theuth.io/push/v1`.
- **Caller identity:** every forwarded request is signed with an Ed25519 caller key (derived from `THEUTH_RELAY_PUSH_KEY` / `--push-key`, else HMAC-derived from `THEUTH_RELAY_COOKIE_SECRET`, else random per start). No upstream registration is required while `relay.theuth.io` runs `--push-serve open`.
- **Discovery & liveness:** on startup and hourly, the relay fetches `GET <upstream>/push/v1` and exposes `push_upstream_ok` (`0` or `1`) on `/metrics`.
- **Proxy depth:** `compose.yaml` sets `THEUTH_RELAY_PROXY_HOPS=${PROXY_HOPS:-1}` because Caddy appends one `X-Forwarded-For` hop. Set `0` if exposing `theuth-relay` directly without a reverse proxy.

### Opting out

To disable upstream push forwarding completely (no outbound requests to `relay.theuth.io`), set `--push-upstream none` (case-insensitive):

```sh
# Docker Compose
RELAY_HOST=relay.example.com PUSH_UPSTREAM=none docker compose -f deploy/relay/compose.yaml up -d

# Bare binary / env
THEUTH_RELAY_PUSH_UPSTREAM=none theuth-relay --listen 0.0.0.0:8787 --web /web
# or: theuth-relay --push-upstream none …
```

With no local provider routes and `--push-upstream none`, the relay clears capability bit `0` in `Noise_NK` msg1 so engines do not send `0x05 PUSH` frames (and any unexpected push frame is dropped and counted in `push_dropped`). Phones fall back to local notifications while awake.

### Self-hosters with their own app build

A relay routes pushes by `(family, app)` first, then falls back to `--push-upstream` (if not `none`), so mixed fleets work: you can deliver pushes directly for your own custom bundle ID / package name while still forwarding official app builds (or disabling upstream with `--push-upstream none`).

Configure local provider routes via CLI flags or environment variables:

| Purpose | CLI flag | Environment variable |
|---|---|---|
| APNs `.p8` key (path or inline PEM) | `--apns-key` | `THEUTH_RELAY_APNS_KEY` |
| APNs 10-char Key ID | `--apns-key-id` | `THEUTH_RELAY_APNS_KEY_ID` |
| APNs 10-char Team ID | `--apns-team` | `THEUTH_RELAY_APNS_TEAM` |
| APNs bundle ID(s), comma-separated | `--apns-topic` | `THEUTH_RELAY_APNS_TOPICS` |
| FCM service-account JSON (path or inline) | `--fcm-credentials` | `THEUTH_RELAY_FCM_CREDENTIALS` |
| FCM Android package(s), comma-separated | `--fcm-package` | `THEUTH_RELAY_FCM_PACKAGES` |
| Serve `/push/v1` for downstream relays | `--push-serve off\|open\|registered` | `THEUTH_RELAY_PUSH_SERVE` (default `off`) |
| Registered-mode caller allowlist YAML | `--push-callers <path>` | `THEUTH_RELAY_PUSH_CALLERS` (reloaded on `SIGHUP`) |
| Persistent Ed25519 caller/self key seed | `--push-key <path\|base64url>` | `THEUTH_RELAY_PUSH_KEY` |
| Global `/push/v1` rate cap | `--push-max-per-sec <n>` | `THEUTH_RELAY_PUSH_MAX_PER_SEC` (default `200`) |
| Trusted reverse-proxy XFF hops | `--proxy-hops <n>` | `THEUTH_RELAY_PROXY_HOPS` (default `0`) |

Mount key files read-only (`0400`, owned by `65532:65532`) into the container (e.g. `/run/secrets/theuth-relay/{apns.p8,fcm.json}`). See [`docs/push-setup.md`](../../docs/push-setup.md) for creating Apple APNs and Firebase FCM credentials and testing delivery with `theuth-relay push send`.

## iroh relay

Engines default to `mesh.relay: https://iroh.relay.theuth.io` (`crates/mesh/src/config.rs`); `mesh.relay: public` uses n0's relays instead, `mesh.relay: ""` disables relaying (LAN only).

**What it is.** The stock `iroh-relay` server from the iroh project, version-pinned to the `iroh` line in the workspace `Cargo.toml` (1.2.x). No theuth code. Locally: `cargo install iroh-relay --version 1.2.0 --features server`, then `iroh-relay --config-path deploy/relay/iroh-relay.toml`.

**Config** is `iroh-relay.toml`: relay + QUIC address discovery on, metrics on, `access = "everyone"` (the mesh is pairwise authenticated by key, 67 §15; switch to `access.allowlist = [...]` with engine ids if abused).

**Ports.** Three, and why each exists:

| Port | Why |
|---|---|
| 8443/tcp (public 443) | the relay itself: HTTPS + WebSocket. TLS is terminated **in the process**, not at the proxy — see below |
| 7842/udp | QUIC address discovery. Engines send a probe and learn their public address for hole punching. UDP cannot ride an HTTP ingress, which is why the mesh relay is a *subdomain* and not a path under `relay.theuth.io` |
| 8080/tcp | plain-HTTP captive portal / probe target; not exposed publicly |
| 9090/tcp | Prometheus metrics; cluster-internal |

**Certificate.** The QUIC listener needs the private key in-process, so `iroh-relay` serves TLS itself with the same certificate the ingress uses for `relay.theuth.io`: the cert-manager secret `theuth-io-cert-tls` is mounted at `/certs` (`cert_mode = "Reloading"` picks up renewals). `k8s/rwx-dev/ingress.yaml` lists `iroh.relay.theuth.io` under `tls.hosts` so cert-manager adds the SAN (the deployed certificate is a SAN list, not a wildcard — the design doc's "same wildcard certificate" is that list). `k8s/rwx-dev/ingress-iroh.yaml` passes 443 through by SNI (`haproxy.org/ssl-passthrough`) to the pod's 8443; `Service iroh-relay-quic` (type LoadBalancer) exposes 7842/udp. DNS: `iroh.relay.theuth.io` → the ingress address (443/tcp) and the UDP LoadBalancer address (7842/udp) — one IP if the cluster can give both to one Service, else two A records are fine (iroh dials the relay URL over HTTPS and probes UDP on the same name).

With compose, Caddy already owns 443, so `iroh-relay` publishes 8443 and 7842/udp directly and reads `./certs/tls.crt|tls.key` (copy Caddy's certificate for the host there on renewal, or give the mesh relay its own IP and publish `443:8443`). Set `mesh.relay: https://iroh.relay.example.com:8443` on engines if you keep the non-default port.

**Health.** `curl -sk https://iroh.relay.theuth.io/` returns the relay's landing page; metrics on `:9090/metrics`. An engine reports its relay status in `t mesh status` (peers' `addrs` show `https://iroh.relay.theuth.io./` once connected).
