# syntax=docker/dockerfile:1
# Linux `theuth` + `theuth-app-parser-<hash>` for the update bucket (design docs 39 §5.1, 46 §2.1). Build from the repo root:
#   docker build -f deploy/update/Dockerfile --output type=local,dest=target/linux-out .
# The output stage is `FROM scratch` with two files, so `--output type=local` yields
# `target/linux-out/t` and `target/linux-out/theuth-app-parser-<hash>` (the documents helper is compiled into `t`).
#
# The app-parser entry is the compatibility stub (crates/app-parser-stub; `t` validates apps in-process,
# docs/design/apps-inproc-as-built-P1.md), built by cargo with `t`. The documents helper is a
# `bun build --compile` executable: Bun is pinned by version + sha256 and used at build time only.
# The hash is packages/apps/generated/library-hash.txt, the value `theuth` embeds (scripts/app-parser-env.sh).
#
# Why ubuntu:24.04 and not musl/alpine?
#   glibc 2.39 is the oldest we support (Ubuntu 24.04+, Debian 13+, Fedora 40+, Homebrew on
#   Linux). musl is out: V8 (deno_core) ships no musl build, BoringSSL/btls-sys and aws-lc-sys
#   assume glibc, and keyring's dbus-secret-service dlopens system libraries at runtime.
#
# Why native only (no --platform, no QEMU)?
#   V8 and BoringSSL under emulation take hours. Run this on a box of the target arch
#   (arm64 Mac with Docker Desktop → linux-aarch64, x86_64 Linux → linux-x86_64).
#   `scripts/stage-linux.sh` uploads the result to staging/<ver>/ for release-s3.sh.

# ── toolchain ─────────────────────────────────────────────────────────────────
FROM ubuntu:24.04 AS toolchain
ARG TARGETARCH
ARG DEBIAN_FRONTEND=noninteractive
# Toolchain: obscura/btls/boringssl/aws-lc need clang+cmake+perl; libspa-sys runs bindgen (libclang).
# X11/xcb: enigo + xcap.  xdo/xkbcommon: enigo.  dbus: keyring (dbus-secret-service).
# pipewire/drm/gbm/wayland: xcap's Wayland capture path.  libssl-dev: openssl-probe stragglers.
# egl/gl: khronos-egl (wgpu/xcap GPU paths).  protoc: signal's spqr (prost-build); nasm: aws-lc-sys / boringssl assembly.
# asound/pulse/udev: meeting capture off macOS (flexaudio: cpal/ALSA mic, PipeWire + Pulse loopback; 58 step 10).
RUN apt-get update && apt-get install -y --no-install-recommends \
      curl ca-certificates git build-essential clang cmake llvm libclang-dev pkg-config perl unzip \
      protobuf-compiler libprotobuf-dev nasm \
      libxcb1-dev libxcb-shape0-dev libxcb-xfixes0-dev libxcb-render0-dev libxcb-randr0-dev \
      libx11-dev libxtst-dev libxdo-dev libxkbcommon-dev \
      libdbus-1-dev \
      libpipewire-0.3-dev libspa-0.2-dev libdrm-dev libgbm-dev libwayland-dev libegl1-mesa-dev libgl-dev \
      libasound2-dev libpulse-dev libudev-dev \
      libssl-dev libcap-ng-dev \
 && rm -rf /var/lib/apt/lists/*

# Bun, pinned (SHASUMS256.txt of the GitHub release). Bump both sums with the version.
ARG BUN_VERSION=1.4.5
ARG BUN_SHA256_X64=94559b3b528995a49452f9f2404cec74f2efd7d06e0a000a8cd214b02c3666eb
ARG BUN_SHA256_AARCH64=18656a3bf0ea5641f5796ae4213b75255579a70a0fded2f337933785568cdf84
RUN case "$TARGETARCH" in \
      amd64) bun_arch=x64; bun_sha="$BUN_SHA256_X64" ;; \
      arm64) bun_arch=aarch64; bun_sha="$BUN_SHA256_AARCH64" ;; \
      *) echo "unsupported TARGETARCH $TARGETARCH" >&2; exit 1 ;; \
    esac \
 && curl -fsSLo /tmp/bun.zip "https://github.com/oven-sh/bun/releases/download/bun-v${BUN_VERSION}/bun-linux-${bun_arch}.zip" \
 && echo "$bun_sha  /tmp/bun.zip" | sha256sum -c - \
 && unzip -q /tmp/bun.zip -d /tmp \
 && install -m 755 "/tmp/bun-linux-${bun_arch}/bun" /usr/local/bin/bun \
 && rm -rf /tmp/bun.zip "/tmp/bun-linux-${bun_arch}" \
 && bun --version | grep -qx "$BUN_VERSION"
ENV OPENUI_TELEMETRY_DISABLED=1 DO_NOT_TRACK=1

ENV RUSTUP_HOME=/usr/local/rustup CARGO_HOME=/usr/local/cargo PATH=/usr/local/cargo/bin:$PATH
WORKDIR /src
# Toolchain channel comes from the repo, so this layer only rebuilds when rust-toolchain.toml changes.
COPY rust-toolchain.toml ./
RUN curl -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain none \
 && rustup toolchain install "$(sed -n 's/^channel = "\(.*\)"/\1/p' rust-toolchain.toml)" --profile minimal
# cargo-chef (design doc 253 §6 row 1.7) from crates.io, pinned and --locked; rebuilt only with the toolchain.
RUN --mount=type=cache,id=theuth-update-cargo-registry-${TARGETARCH},target=/usr/local/cargo/registry \
    cargo install --locked cargo-chef --version 0.1.78

# ── dependency layer ──────────────────────────────────────────────────────────
# planner → cook → build, as deploy/relay/Dockerfile. `cook` compiles only the dependencies (the
# crates.io and git crates, and the vendor/ patches) from a recipe of the workspace manifests,
# Cargo.lock and .cargo/config.toml, so its layer is reused until a manifest, the lock, vendor/ or the
# toolchain changes; a source-only change recompiles just the workspace crates. The target dir lives
# in the layers (a cache mount on target/ would hide the cooked one); registry and git stay cache mounts.
FROM toolchain AS planner
ARG TARGETARCH
COPY . /src
# `prepare` reads metadata without resolving (--no-deps); the mounts only keep any fetch warm.
RUN --mount=type=cache,id=theuth-update-cargo-registry-${TARGETARCH},target=/usr/local/cargo/registry \
    --mount=type=cache,id=theuth-update-cargo-git-${TARGETARCH},target=/usr/local/cargo/git \
    cargo chef prepare --recipe-path /recipe.json

FROM toolchain AS cook
ARG TARGETARCH
COPY --from=planner /recipe.json /recipe.json
# Not in the recipe: the [patch.crates-io] path crates, and the aarch64 linker wrapper that the
# recipe's .cargo/config.toml names (scripts/aarch64-linux-lld-cc.sh, relative to the repo root).
COPY vendor ./vendor
COPY scripts/aarch64-linux-lld-cc.sh ./scripts/aarch64-linux-lld-cc.sh
RUN --mount=type=cache,id=theuth-update-cargo-registry-${TARGETARCH},target=/usr/local/cargo/registry \
    --mount=type=cache,id=theuth-update-cargo-git-${TARGETARCH},target=/usr/local/cargo/git \
    cargo chef cook --release -p theuth -p app-parser-stub --recipe-path /recipe.json

# ── build ─────────────────────────────────────────────────────────────────────
FROM cook AS build
ARG TARGETARCH
COPY . /src
# Cache ids are per-arch: builds of two arches in parallel race on a shared registry cache
# (`.cargo-ok`: File exists).
RUN --mount=type=cache,id=theuth-update-cargo-registry-${TARGETARCH},target=/usr/local/cargo/registry \
    --mount=type=cache,id=theuth-update-cargo-git-${TARGETARCH},target=/usr/local/cargo/git \
    cargo build --release -p theuth -p app-parser-stub \
 && cp target/release/t /t \
 && /t --version \
 && hash="$(tr -d '[:space:]' <packages/apps/generated/library-hash.txt)" \
 && echo "$hash" | grep -Eqx '[0-9a-f]{64}' \
 && install -m 755 target/release/theuth-app-parser-stub "/theuth-app-parser-$hash" \
 && "/theuth-app-parser-$hash" --version | grep -q "$hash" \
 && printf '' | "/theuth-app-parser-$hash"

# ── output ────────────────────────────────────────────────────────────────────
FROM scratch
COPY --from=build /t /theuth-app-parser-* /