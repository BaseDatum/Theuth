# syntax=docker/dockerfile:1
# theuth-share-edge (design doc 210 §8.4). Build from the repo root:
#   docker build -f deploy/share-edge/Dockerfile -t theuth-share-edge .
#   just share-edge-docker-push            # linux/amd64 + linux/arm64, pushed to ghcr
# Static musl binary, rustls (no OpenSSL), `FROM scratch`, as deploy/relay/Dockerfile.
#
# Cross-compiled: the build stage runs on $BUILDPLATFORM and cargo-zigbuild (zig as the C compiler
# and linker for aws-lc-sys and the bundled SQLite) targets $TARGETARCH's musl triple, so no Rust or
# C runs under QEMU when an arm64 Mac builds the amd64 image (or the reverse).
#
# Reproducibility: the build starts from the repo's committed Cargo.lock. Only share-edge and its
# in-repo path dependencies (`share-proto`, `platform`) are copied, and the workspace
# [patch.crates-io] block is cut (it pulls git forks and `vendor/` crates the edge never uses, as for
# the relay). The one patch the edge does reach is `vendor/libsqlite3-sys` (SQLCipher over BoringSSL,
# for the Signal store); without it the lock's path entry is orphaned, so `cargo metadata` re-resolves
# once (cargo keeps every existing lock entry and adds only the missing crates.io `libsqlite3-sys`), and
# `cargo update --precise` pins that to 0.36.0, the version the vendored copy forks, with its `bundled`
# SQLite (sqlx's feature). The edge does not use SQLCipher. The build then runs `--locked`.

FROM --platform=$BUILDPLATFORM rust:1-trixie AS chef
# Zig + cargo-zigbuild from PyPI, pinned.
RUN apt-get update \
 && apt-get install -y --no-install-recommends python3-pip \
 && rm -rf /var/lib/apt/lists/* \
 && pip3 install --break-system-packages --no-cache-dir ziglang==0.17.1 cargo-zigbuild==0.25.0
# Dependency layer (design doc 253 §6 row 1.7): cargo-chef splits the build into planner → cook →
# build, as deploy/relay/Dockerfile. `cook` compiles only the crates.io dependencies from a recipe of
# the manifests and Cargo.lock, so its layer is reused (locally, and in CI through the buildx cache that
# release.yml exports with mode=max) until a manifest or the lock changes. The registry lives in the
# layers rather than a cache mount: cache mounts are never exported to the buildx cache. cargo-chef from
# crates.io, pinned and --locked; it is rebuilt only when the base image changes.
RUN cargo install --locked cargo-chef --version 0.1.78 \
 && rm -rf /usr/local/cargo/registry
WORKDIR /src
# Install the repo's toolchain once here, so planner and build do not each fetch it.
COPY rust-toolchain.toml ./
RUN rustup toolchain install \
 && rustc -vV

# The narrowed workspace (crates/relay/tests/dockerfile_copies.rs checks these COPY lines and the
# members list). Trim the workspace, drop the patches, re-resolve and pin libsqlite3-sys (see the header).
FROM chef AS source
COPY Cargo.toml Cargo.lock ./
COPY crates/share-edge ./crates/share-edge
COPY crates/share-proto ./crates/share-proto
COPY crates/platform ./crates/platform
COPY crates/pqsig ./crates/pqsig
RUN sed -i 's|members = \["crates/\*"\]|members = ["crates/share-edge", "crates/share-proto", "crates/platform", "crates/pqsig"]|' Cargo.toml \
 && sed -i '/^\[patch\.crates-io\]/,$d' Cargo.toml \
 && cargo metadata --format-version 1 >/dev/null \
 && cargo update -p libsqlite3-sys --precise 0.36.0

FROM chef AS planner
COPY --from=source /src ./
RUN cargo chef prepare --recipe-path recipe.json

FROM chef AS build
ARG TARGETARCH
RUN case "$TARGETARCH" in \
      amd64) echo x86_64-unknown-linux-musl ;; \
      arm64) echo aarch64-unknown-linux-musl ;; \
      *) echo "unsupported TARGETARCH $TARGETARCH" >&2; exit 1 ;; \
    esac > /target \
 && rustup target add "$(cat /target)"
# Cargo features of share-edge, e.g. `--build-arg FEATURES=k8s` (the edge manages its Ingresses; rwx-dev overlay).
ARG FEATURES=""
COPY --from=planner /src/recipe.json recipe.json
# The cacheable layer: dependencies only, with the same target, features and --locked lock as below.
RUN target="$(cat /target)" \
 && cargo chef cook --zigbuild --locked --release -p share-edge ${FEATURES:+--features "$FEATURES"} --target "$target" --recipe-path recipe.json
COPY --from=source /src ./
RUN target="$(cat /target)" \
 && cargo zigbuild --locked --release -p share-edge ${FEATURES:+--features "$FEATURES"} --target "$target" \
 && cp "target/$target/release/theuth-share-edge" /theuth-share-edge

FROM scratch
COPY --from=build /theuth-share-edge /theuth-share-edge
# TLS clients (ACME, Porkbun, Kubernetes API, iroh relay) need a CA bundle; scratch has none.
COPY --from=build /etc/ssl/certs/ca-certificates.crt /etc/ssl/certs/ca-certificates.crt
ENV SSL_CERT_FILE=/etc/ssl/certs/ca-certificates.crt
USER 65532:65532
# 8443/tcp visitors (the Service or host maps 443), 7850/udp iroh, 9090/tcp /healthz and /metrics.
EXPOSE 8443/tcp 7850/udp 9090/tcp
ENTRYPOINT ["/theuth-share-edge"]
CMD ["run", "--config", "/etc/theuth-share-edge/config.yaml"]