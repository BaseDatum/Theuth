# syntax=docker/dockerfile:1
# theuth-relay + browser UI (design doc 31 §5.4 / §7.6) + theuth.io page. Build from the repo root:
#   docker build -f deploy/relay/Dockerfile -t theuth-relay .
# Static musl binary, rustls (no OpenSSL), `FROM scratch`. UI is Vite `dist/` at `/web` (port 8787);
# the marketing page is Vite `dist/` at `/site` (port 8788, `--site`).
#
# Why BUILDPLATFORM on the UI stage?
#   Bun SIGILL/segfaults under QEMU (classic arm64 host → linux/amd64). The Vite
#   output is arch-independent, so the SPA always compiles on the native builder.

# ── UI (always native) ────────────────────────────────────────────────────────
FROM --platform=$BUILDPLATFORM oven/bun:1.4-alpine AS web
# Layout matches the repo: ui tsconfig/vite resolve `@theuth/apps` and the
# patched `@openuidev/*` install at ../../../packages/apps (46), and
# `@theuth/documents` from source (59). vite.config.ts also reads
# ../tauri.conf.json for __APP_VERSION__. Documents is consumed from source
# against the UI's `@blocknote/core` (vite `documentsDeps`); no bun install.
WORKDIR /src/crates/desktop/ui
COPY crates/desktop/tauri.conf.json /src/crates/desktop/tauri.conf.json
COPY packages/apps /src/packages/apps
RUN bun install --frozen-lockfile --cwd /src/packages/apps
COPY packages/documents /src/packages/documents
COPY crates/desktop/ui/package.json crates/desktop/ui/bun.lock ./
RUN bun install --frozen-lockfile
# `tsc -b` type-checks the UI's tests too; attach.test.ts imports a fixture from crates/agent.
COPY crates/agent/tests/fixtures/attach_markers.json /src/crates/agent/tests/fixtures/attach_markers.json
COPY crates/desktop/ui/ ./
RUN bun run build

# ── theuth.io page (always native) ────────────────────────────────────────────
# vite.config.ts reads ../crates/desktop/tauri.conf.json for __APP_VERSION__ (copied above).
FROM --platform=$BUILDPLATFORM oven/bun:1.4-alpine AS site
WORKDIR /src/site
ARG VITE_UMAMI_WEBSITE_ID=""
ARG VITE_UMAMI_DOMAINS="theuth.io,www.theuth.io"
ENV VITE_UMAMI_WEBSITE_ID=$VITE_UMAMI_WEBSITE_ID
ENV VITE_UMAMI_DOMAINS=$VITE_UMAMI_DOMAINS
COPY crates/desktop/tauri.conf.json /src/crates/desktop/tauri.conf.json
COPY site/package.json site/bun.lock ./
RUN bun install --frozen-lockfile
COPY site/ ./
RUN bun run build

# ── relay ─────────────────────────────────────────────────────────────────────
# Copy relay and its in-repo dependencies (`platform`: SIGTERM stop; `pqsig`:
# ML-DSA-65 signature verification). The workspace [patch.crates-io] block pulls
# git forks (btls-sys → boringssl submodule, anydoc, brush, …) that -p relay
# never uses; resolving them under buildx is what broke the amd64 build. Both
# `platform` and `pqsig` use only crates.io deps and have no further path deps,
# so neither reintroduces those forks.
#
# Dependency layer (design doc 253 §6 row 1.7): cargo-chef splits the build into
# planner → cook → build. `cook` compiles only the crates.io dependencies from a
# recipe of the manifests and Cargo.lock, so its layer is reused (locally, and in
# CI through the buildx cache that release.yml exports with mode=max) until a
# manifest or the lock changes; a source-only change recompiles just relay,
# platform and pqsig. The registry lives in the cook layer rather than a cache
# mount: cache mounts are never exported to the buildx cache, so on a fresh CI
# runner they are empty, and the final build must not depend on them.
FROM rust:1-alpine AS chef
# build-base/cmake/perl/linux-headers: aws-lc-sys (rustls' provider) compiles C.
RUN apk add --no-cache build-base cmake perl linux-headers ca-certificates
# cargo-chef from crates.io, pinned and --locked. A debug build: it only reads
# manifests and runs cargo, and this layer runs under QEMU for the foreign arch.
# It is rebuilt only when the base image changes.
RUN cargo install --locked --debug cargo-chef --version 0.1.78 \
 && rm -rf /usr/local/cargo/registry
WORKDIR /src
# Install the repo's toolchain once here, so planner and build do not each fetch it.
COPY rust-toolchain.toml ./
RUN rustup toolchain install \
 && rustc -vV
ENV RUSTFLAGS="-C target-feature=+crt-static"

# The narrowed workspace: only what -p relay needs (crates/relay/tests/dockerfile_copies.rs
# checks these COPY lines and the members list).
FROM chef AS source
COPY Cargo.toml Cargo.lock ./
COPY crates/relay ./crates/relay
COPY crates/platform ./crates/platform
COPY crates/pqsig ./crates/pqsig
RUN sed -i 's|members = \["crates/\*"\]|members = ["crates/relay", "crates/platform", "crates/pqsig"]|' Cargo.toml \
 && sed -i '/^\[patch\.crates-io\]/,$d' Cargo.toml

FROM chef AS planner
COPY --from=source /src ./
RUN cargo chef prepare --recipe-path recipe.json

FROM chef AS build
COPY --from=planner /src/recipe.json recipe.json
# The cacheable layer: dependencies only, same profile, target and RUSTFLAGS as the build below.
RUN target="$(rustc -vV | sed -n 's/^host: //p')" \
 && cargo chef cook --release -p relay --target "$target" --recipe-path recipe.json
COPY --from=source /src ./
RUN target="$(rustc -vV | sed -n 's/^host: //p')" \
 && cargo build --release -p relay --target "$target" \
 && cp "target/$target/release/theuth-relay" /theuth-relay

# ── runtime ───────────────────────────────────────────────────────────────────
FROM scratch
COPY --from=build /theuth-relay /theuth-relay
# TLS client (DigitalOcean OAuth) needs a CA bundle; scratch has none.
# reqwest panics at startup without one: "No CA certificates were loaded from the system".
COPY --from=build /etc/ssl/certs/ca-certificates.crt /etc/ssl/certs/ca-certificates.crt
ENV SSL_CERT_FILE=/etc/ssl/certs/ca-certificates.crt
COPY --from=web --chown=65532:65532 /src/crates/desktop/ui/dist /web
COPY --from=site --chown=65532:65532 /src/site/dist /site
USER 65532
EXPOSE 8787 8788
ENTRYPOINT ["/theuth-relay"]
CMD ["--listen", "0.0.0.0:8787", "--web", "/web", "--site", "/site", "--site-listen", "0.0.0.0:8788"]