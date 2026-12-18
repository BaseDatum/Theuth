# 253 — Build speed: caching that hits, artifacts that are shared, a shorter critical path

Status: **draft for owner sign-off · 2026-12-18.** Design only: nothing in the build configuration changes until the
owner rules on §8. Written against `bd/main` `a77d78d91`. All CI numbers come from runs that had already finished
(nothing was started, rerun or cancelled); the local experiment built one small crate.

The owner's ask (2026-12-18 08:14): *"I'm not convinced that caching is really working. It seems like we build from
scratch nearly every time. Someone recommended Bazel, but I'm sure there are other options. I want a plan for best
practices in rust for caching, crate layout, build systems, etc. I want a plan to make these builds actually fast with
good caching and sharing of artifacts."*

## 1. Summary

The owner is right, and the reason is specific: **the cache works for the code we did not write and misses for the code
we did.** sccache serves 96–98 % of third-party crates in seconds, but that is not where the time is. Each release
recompiles about 70–130 of our own crates (1.8 million lines) on 3- and 4-core runners, along a chain of 25 crates that
must compile one after another, and then does most of it a second time for the lite CLI.

The seven findings, each with its evidence in §2–§3:

1. **A 97 % hit rate bought 4 minutes out of 200.** macOS `cargo build --release -p theuth`: v2.47.2 with 2,282 hits and
   69 misses took 196 min; v2.48.0 with zero hits took 200 min.
2. **A one-crate release still rebuilt everything.** v2.49.1 → v2.49.2 is two commits touching one crate (`desktop`).
   The macOS job still missed 435 Rust compilations and ran 4 h 46 min. Cause: 41 crates take the workspace version,
   among them four that 64–65 other crates depend on, so the version bump changes the cache key of half the workspace.
3. **The lite build's thin LTO is 59–70 minutes of work no cache can store,** per platform, per release. The lite
   profile also shares 0 of its 2,744 compilation units with the full build.
4. **The "pruned target/ cache" on Wasabi has not saved once** in any run examined (v2.43.0 → v2.49.2, every platform).
   Its guard looks for `target/release/deps`, which Cargo 1.100 no longer creates.
5. **Locally nothing is shared at all.** `just` puts the rustup toolchain first on `PATH`, which bypasses mbx; agents
   build with `CARGO_TARGET_DIR=/tmp/…` and no wrapper; sccache is not installed. A new worktree is cold by construction.
6. **The same crate is compiled up to ten ways in one target directory.** `cargo build -p theuth`, `cargo test -p agent`
   and `cargo test --workspace` resolve different feature sets, so they share only 24–41 % of their library builds.
   Five everyday commands produce 6,269 library builds for 2,558 crates.
7. **The shape of the workspace caps what any cache or core count can do:** a 25-crate serial chain, and one crate
   (`agent`, 348,513 lines, 19 % of our Rust) that takes 16 minutes on the macOS runner before anything above it may start.

**Recommendation: stay on Cargo; do not adopt Bazel or Buck2.** The evidence does not justify it (§4.3): the misses come
from our own cache keys and crate graph, which Bazel would inherit unchanged, and the migration would mean maintaining a
second build system beside the one Tauri, iOS and 382 build scripts require. Phase 0 (days, configuration only) and
phase 1 (weeks, structural) are in §5–§6. Expected result, to be confirmed by the benchmark in §7: a hotfix release
goes from about 5 h to under 1 h, a broad release to about 2 h on today's runners or about 45 min with a 16-core macOS
runner, and a fresh local worktree stops being a cold build.

## 2. What we measured

Evidence commands are quoted so each number can be re-derived. `scripts/build-speed-bench.sh` (§7) wraps them.

### 2.1 Release runs, per job (minutes)

`gh api repos/BaseDatum/Theuth/actions/runs/<id>/jobs` for the last 40 Release runs; the 12 most recent that built:

| Tag (run) | Date | macOS | Linux x64 | Linux arm64 | Win x64 | Win arm64 | iOS | Publish | Run wall |
|---|---|---|---|---|---|---|---|---|---|
| v2.42.0 (47699587859) | 12-06 | 131 | 68 | 42 | 157 | 128 | 46 | 24 | 191 |
| v2.42.2 (47803361798) | 12-07 | 140 | 86 | 43 | 143 | 135 | 52 | 26 | 180 |
| v2.43.0 (48029787231) | 12-08 | 142 | 66 | 46 | 157 | 136 | 52 | 26 | 193 |
| v2.45.2 (48391662136) | 12-09 | 144 | 73 | 67 | 176 | 136 | 61 | 33 | 220 |
| v2.45.3 (48613418496) | 12-10 | 136 | 73 | 72 | 133 | 145 | 55 | 27 | 181 |
| v2.46.0 (49452741448) | 12-15 | 152 | 75 | 71 | 171 | 143 | 47 | 28 | 209 |
| v2.47.2 (49667899006) | 12-15 | 226 | 73 | 48 | 178 | 147 | 51 | 22 | 259 |
| v2.48.0 (49863956430) | 12-16 | 229 | 116 | 88 | 167 | 114 | 57 | 28 | 270 |
| v2.49.1 (50056532446) | 12-17 | 284 ✗ | 187 | 173 | 195 | 192 | 96 ✗ | – | 288 |
| v2.49.2 (50121375105) | 12-17 | **286** | 166 | 148 | 208 | 164 | 36 | 31 | 329 |
| th/release-speed dry run (50122203516) | 12-17 | 231 c | 226 | 151 | 231 c | 224 ✗ | 94 | – | 235 |
| th/release-speed dry run (50168427872) | 12-17 | 236 c | 167 | 89 | 302 | 164 | 96 | – | 604 |

✗ failed, c cancelled. In 11 days the macOS job went from 131 to 286 minutes; the job limit is 360. Runners
([GitHub docs](https://docs.github.com/en/actions/reference/runners/github-hosted-runners)): macOS arm64 standard = 3
cores (M1), 7 GB RAM; Linux and Windows standard on a public repository = 4 cores, 16 GB.

### 2.2 Where one release goes: v2.49.2, "Build macOS (aarch64)", 286 min

`gh api --allow-escape-sequences repos/BaseDatum/Theuth/actions/jobs/154547323208/logs`:

| Step | Minutes | Note |
|---|---|---|
| Free disk, toolchain, tools, caches | ~10 | |
| `cargo build --release -p theuth` | **149.6** | "Finished `release` profile … in 149m 38s" |
| Swift companion, sidecar staging | 1.7 | |
| `cargo tauri build` (desktop crate) | 3.1 | |
| Codesign, DMG, tarballs | 10.1 | DMG alone 8.2 |
| Notarize and staple | 7.6 | |
| Update payloads | 1.6 | |
| Save target/ cache | 0.0 | "Skipping … no non-empty deps/ directory" |
| `cargo build --profile release-lite … -p theuth` | **111.9** | of which the final ThinLTO link ≈ 59 |
| Upload artifacts | 1.1 | |

Compiling is 265 of 286 minutes (93 %). Packaging and notarization are 19.

### 2.3 sccache: hit rates and what the misses cost

From each job's "Show sccache stats" step. "Avg" is sccache's average compile time of a miss.

| Job | `cargo build -p theuth` | Rust hits | Rust misses | Avg miss | Misses × avg (CPU-min) |
|---|---|---|---|---|---|
| macOS v2.43.0 | 120 min | 2,268 | 77 | 193 s | 248 |
| macOS v2.45.3 | 115 min | 2,283 | 68 | 202 s | 228 |
| macOS v2.47.2 | **196 min** | 2,282 | 69 | 359 s | 413 |
| macOS v2.48.0 (cache cold) | **200 min** | 0 | 2,357 | 9 s | 363 |
| macOS v2.49.2 (full + lite) | 150 + 112 min | 4,208 | 435 | 56 s | 408 |
| Linux x64 v2.47.2 | 52 min | 2,447 | 63 | 115 s | 120 |
| Linux x64 v2.48.0 (mostly cold) | 99 min | 2,147 | 369 | 22 s | 134 |
| Linux x64 v2.49.2 (full + lite) | 70 + 78 min | 4,674 | 162 | 90 s | 244 |
| Windows x64 v2.49.2 | 177 min | 2,578 | 100 | 218 s | 363 |
| Windows arm64 v2.49.2 | 135 min | 2,578 | 99 | 160 s | 264 |
| iOS v2.49.2 | 24 min | 1,250 | 30 | 54 s | 27 |

Reading it:

- The hit rate is real (96–98 % of Rust, 100 % of C/C++ through the CMake launchers). It is also nearly irrelevant on
  macOS: the cold v2.48.0 build was 4 minutes slower than the 97 %-warm v2.47.2 build. On Linux a cold cache costs
  about 45 minutes (99 vs 52).
- The 63–100 misses per platform are our own crates, at 2–6 minutes each. They are the build.
- 480–520 calls per build are not cacheable by design: `crate-type (bin)` 256–288 (mostly build scripts),
  `proc-macro` 145–173, `cdylib` 7–12. This matches
  [sccache's documented limits](https://github.com/mozilla/sccache/blob/main/docs/Rust.md): "Crates that invoke the
  system linker cannot be cached."
- iOS is the proof of what a warm build looks like: 30 misses, 24 minutes.

### 2.4 The th/release-speed dry run measured a cold cache

Run 50168427872 changed `[profile.release]` (line tables, split debuginfo, strip), so every sccache key was new:

| Job | Rust hit rate | `cargo build` | Same job in v2.49.2 |
|---|---|---|---|
| Linux x64 | 0.8 % (24 / 2,999) | 136 min | 70 min at 96.7 % |
| Windows x64 | 0.0 % (0 / 2,797) | 265 min | 177 min at 96.3 % |
| iOS | 0.3 % (4 / 1,361) | 73 min | 24 min at 97.7 % |
| lite macOS (own job) | 0.1 % | 223 min | 112 min |
| lite Linux x64 (own job) | 0.2 % | 131 min | 78 min |
| macOS | 97.8 % (warmed by the earlier aborted run) | cancelled at 236 min; avg miss 340 s | avg miss 56 s |

So the run could not show an improvement even if there was one. It does show two things worth keeping: line tables for
every workspace crate raise the per-crate cost on the 7 GB macOS runner, and moving lite into its own job removes the
only sharing it had (the sccache daemon and the registry of the full build).

### 2.5 The two caches that are supposed to carry `target/`

| Cache | What it holds | Does it hit? | Evidence |
|---|---|---|---|
| sccache on Wasabi (`sccache/`) | rustc and C/C++ outputs per compilation | Yes, for third-party crates | §2.3 |
| Pruned `target/` on Wasabi (`scripts/ci-target-cache.sh`) | `.fingerprint/`, `build/`, `deps/` as one `.tar.zst` per platform | **Never.** Restore: "Wasabi target/ cache miss" in every build-job log read (20 jobs). Save: "Skipping target/ cache save …: no non-empty deps/ directory" in every one | logs of runs 48029787231 … 50168427872 |
| GitHub Actions cache | cargo registry, bun, runtime artifacts; check-ios `target/` | Partly | `gh api repos/BaseDatum/Theuth/actions/cache/usage` → 9.51 GB of 10 GB in 4 entries, **all from check-ios** (two 3.6–3.8 GB target caches, two 0.85 GB registries). No release-workflow entry survives |

Why the target cache never saves: the next step in the same job deletes `target/release/{deps,build,incremental,.fingerprint}`
and frees 19 GiB, so the tree is there. But CI runs `dtolnay/rust-toolchain@stable` = Cargo 1.100.1, where the
[new build-dir layout](https://blog.rust-lang.org/2026/03/13/call-for-testing-build-dir-layout-v2/) is always on
(`STABILIZED_BUILD_DIR_NEW_LAYOUT`: "build.build-dir-new-layout is now always enabled"). That layout has no top-level
`deps/` or `.fingerprint/`; everything lives under `build/<package>/<hash>/`. Both guards (`has_nonempty_deps` in the
`.sh`, `Test-Path …\deps` in the `.ps1`) therefore skip. This is an inference from the logs and the Cargo docs; phase 0
confirms it with one `ls target/release` in the workflow. `check-ios.yml` lists the same vanished paths in its
`actions/cache` step and works only because `build/` is also listed.

Check iOS (`check-ios.yml`, last 29 runs): job 6.6–20.7 min, median 12; the compile step 4.6–16.6 min. That workflow is
healthy. Its cost is the GitHub cache: a new 3.7 GB entry for every `Cargo.lock` change evicts everything else.

### 2.6 Local builds on 333 (16 cores, 128 GB)

| Fact | Evidence |
|---|---|
| `just` recipes never go through mbx | `justfile` lines 3–4: `export PATH := toolchain_bin + ":" + env("PATH")` |
| The release build running during this research used no cache | `ps`: `export PATH="$(just toolchain):$PATH"; export CARGO_TARGET_DIR=/tmp/release-2.50-target; cargo build -p theuth --bin t` |
| sccache is not installed locally | `which sccache` → not found |
| mbx store: 26.8 GiB in 39,394 objects, budget 40 GiB; 0 managed targets | `mbx cache stats`, `mbx doctor` |
| mbx has pruned 20.3 TiB since 2026-10-09 (9.6 TiB of targets, 10.7 TiB of cache objects), about 290 GiB a day against a 40 GiB budget | `mbx stats` |
| One full workspace build stores 8.4 GiB in mbx | knowledge `procedure/mbx-verify-cache-reuse` (2026-11) |
| Local toolchain is rustc 1.99.0; CI is 1.100.1 | `rustc -vV`; CI log line "rustc 1.100.1 (20ddd0171 2026-11-25)" |

mbx does share work when it is used (below, and 235 s → 86 s for `-p theuth` in November). It is not used, because of
recorded correctness incidents: a stale `btls-sys` artifact restored into a link, a build script's output replayed from
a deleted worktree, a 121 GB target moved out from under a reviewer, and `cargo tauri ios build` dying inside the shim.
Every agent brief now says to avoid it.

**Two-worktree experiment** (`cargo build -p wire --locked`, dev profile, `CARGO_BUILD_JOBS=4`, 78 crates, two fresh
detached worktrees of `a77d78d91`):

| Step | Wall | Crates compiled | Result |
|---|---|---|---|
| A. plain cargo, worktree 1, target dir 1 | 9 s | 78 | cold |
| B. plain cargo, worktree 2, target dir 2 | 11 s | 78 | **cold again: nothing shared** |
| C. plain cargo, worktree 2, target dir 1 | 1 s | 0 | fully fresh: Cargo's unit hash does not include the worktree path |
| D. plain cargo, worktree 1, target dir 1 again | 0 s | 0 | no thrash at the same commit |
| E. touch `crates/wire/src/lib.rs`, rebuild | 1 s | 1 | mtime fingerprint |
| F. mbx, worktree 1, fresh target | 11 s | 78 | "0 hits, 68 not looked up, 31 bypassed" |
| G. mbx, worktree 2, fresh target | 10 s | 78 (57 served) | "57 hits, 11 misses, 31 bypassed" |

So a shared `CARGO_TARGET_DIR` does reuse everything at the same commit, but it is one lock per directory (concurrent
builds queue), two branches overwrite each other's workspace crates, and build-script output keeps paths of the worktree
that ran it. That is why it has bitten us before. A compilation cache keyed per unit (sccache, mbx) is the right tool for
many worktrees; a shared target directory is not.

### 2.7 Feature unification: the same crate built many ways

`RUSTC_BOOTSTRAP=1 cargo <cmd> -Z unstable-options --unit-graph` prints the compilation units without building. Two
units are interchangeable only if package, features, profile and every dependency unit match.

| Of this command's library units … | `build -p theuth` has built | `build --workspace` | `test --workspace` | `test -p agent` |
|---|---|---|---|---|
| `build -p theuth` (2,646) | – | 79 % | 38 % | 24 % |
| `test --workspace` (2,796) | 36 % | 38 % | – | 16 % |
| `test -p agent` (1,556) | **41 %** | 40 % | 29 % | – |
| `test -p tools` (690) | 30 % | 29 % | 28 % | 43 % |

Across those five commands one target directory accumulates **6,269 library builds for 2,558 crates**; 1,824 crates are
built in more than one variant, eight of them in ten. Low-level crates (`libc`, `memchr`, `hashbrown`, `futures-util`,
`chrono`) get different features depending on which packages are selected, and everything above them is rebuilt.
This is the mechanism behind 80–350 GB target directories and behind "I only ran the tests and it rebuilt the world".

The same analysis for releases:

| Comparison | Units reusable |
|---|---|
| lite as built today (`release-lite` profile) vs full release | **0 of 2,744** (profile differs for 2,523, features for 221) |
| lite with the plain `release` profile vs full release | 1,615 of 2,744 (59 %); 83 of 84 workspace crates still differ |
| the same, with third-party features unified (simulated workspace-hack) | **2,710 of 2,744**; 27 workspace crates at the top of the graph rebuild |
| five dev commands with third-party features unified (simulated) | 2,636 library builds instead of 6,269; `test -p agent` reuses 99 % of `build -p theuth` |

### 2.8 The workspace's shape

`cargo metadata --format-version 1 --locked` and `wc -l`:

| Measure | Value |
|---|---|
| Workspace crates / vendored / all packages | 136 / 7 / 2,954 (2,709 registry, 102 git) |
| Our Rust | 1,799,984 lines; `agent` 348,513, `tools` 90,021, `tasks` 55,285, `autoresearch` 54,427, `document` 51,787 |
| Units in a full release build | 3,344 (2,444 packages, 303 build-script runs) |
| Units in `cargo test --workspace --no-run` | 3,889, of which **355 test executables** and 134 doctests |
| Crate names present in more than one version | 269 (405 extra copies): `windows-sys` ×6, `itertools` ×6, `quick-xml` ×6, `phf` ×6, `hashbrown` ×5, `syn` ×3 |
| Proc-macro crates / build scripts / `links` crates | 207 / 382 (16 ours) / 53 (boring-sys, btls-sys, aws-lc-sys, mlx-sys, ort-sys, onig_sys, libsqlite3-sys, manifold3d-sys, pyo3-ffi, …) |
| Longest chain of workspace crates under `theuth` | **25** |
| Crates taking the workspace version | 41 of 136; `photocodecs`, `imagecodecs`, `imagecodecs-modern` each have 65 dependent workspace crates, `access-rules` 64, `theuth-3d-spec` 49, `formats` 35 |

The chain: `runtime → wire → rpc-core → tools → secrets → mesh → document → knowledge → agent → link → cells →
sessionsync → tasks → roster → briefing → talk → meeting → double → dreaming → autoresearch → app → plugins →
rpc-compose → tui → theuth`. A crate cannot start until the one below it has produced its metadata, so this chain is a
floor that more cores do not lower. In the v2.49.2 logs the gap between "Compiling agent" and "Compiling link" is 16.1
min on macOS, 12.3 on Windows x64 and 3.9 on Linux x64; from the first chain crate to "Finished" is 144 of the 150
minutes on macOS.

Profiles and linkers as configured:

| Profile | Settings | Linker |
|---|---|---|
| `dev` | `debug = "line-tables-only"`, `opt-level = 0`, incremental off in gates (`CARGO_INCREMENTAL=0`), macOS split-debuginfo unpacked | macOS: Apple `ld`. Linux x64: `rust-lld` (default since 1.90). Linux arm64: lld via `scripts/aarch64-linux-lld-cc.sh`. Windows: `link.exe` |
| `release` | Cargo defaults: `opt-level = 3`, 16 codegen units, no LTO, no debuginfo; `microsandbox` 1 unit | same |
| `release-lite` | `release` + `lto = "thin"` + `strip = "symbols"` | same |

A debug `t` is about 3 GB because it statically links 2,444 packages with line tables; 355 test executables each link a
large part of the same graph.

## 3. Why caching is not working

| # | Root cause | Evidence | Effect |
|---|---|---|---|
| R1 | **The workspace version is part of 41 crates' cache key.** Library versions were frozen at 2.22.2 (`fa2e1b930`), but 41 crates added since use `version.workspace = true`, including four that 64–65 crates depend on | v2.49.1 → v2.49.2: `git diff --name-only` touches one crate; macOS still had 435 Rust misses, Linux x64 162 | Every tag recompiles most of our 1.8 M lines on every platform |
| R2 | **Lite is a different profile with thin LTO** | 0 of 2,744 units shared (§2.7). "Compiling theuth" → "Finished" is 59 min on macOS and 70 min on Linux x64 in lite, 11 and 7 in the full build | A second near-full build per platform, most of it in one link step that no cache can store |
| R3 | **Feature sets differ per cargo command** (resolver 3 unifies only over the selected packages) | §2.7: 24–41 % sharing between everyday commands | Third-party crates recompile locally when the command changes; target directories multiply |
| R4 | **The target cache script predates Cargo's new layout** | §2.5: never restored, never saved | The ~500 build scripts and proc-macros sccache cannot cache are rebuilt in every job |
| R5 | **No cache is wired into local builds** | §2.6 | Each worktree builds 2,400+ packages cold; 80–350 GB each |
| R6 | **The toolchain is not pinned** (`channel = "stable"`, CI `@stable`) | local 1.99.0 vs CI 1.100.1; the rustc hash is in every sccache key | Each Rust release silently empties every cache; local and CI can never share |
| R7 | **Whole-cache invalidations go unnoticed** | v2.48.0: 0 % Rust and C/C++ hits on macOS and a mostly cold Linux (cause not isolated; the lite feature split and a global macOS `rustflags` entry landed in that window) | +45 min on Linux, and nobody is told |
| R8 | **The misses that remain are large and serial**: a 25-crate chain, a 348 k-line crate, 3 cores and 7 GB on macOS | §2.3, §2.8 | Sets the floor: about 2 h on macOS even when the cache is perfect |
| R9 | **GitHub's 10 GB cache is full of check-ios targets** | §2.5 | Release jobs re-download the registry; minor |

R1, R2, R4, R6 and R7 are configuration. R3 and R5 are tooling. R8 is structure plus hardware.

## 4. Options compared

### 4.1 Caching and sharing

| Approach | Expected gain here | Effort | Risk / what breaks | Source |
|---|---|---|---|---|
| Freeze every library crate's version; only the binaries carry the product version | Hotfix release: workspace misses fall from ~100 to the crates actually touched. Broad release: little | Hours, plus a CI check | None; `platform::version` already exists for this | §2.8, R1 |
| Keep sccache; add `SCCACHE_BASEDIRS` | Lets a cache entry hit from a different checkout path (worktrees, CI vs local) | Hours | A crate that bakes `env!("CARGO_MANIFEST_DIR")` can point at another checkout; `SCCACHE_BASEDIRS_VERBATIM_ENV_DEPS` scopes that | [sccache README](https://github.com/mozilla/sccache/blob/main/README.md), [Rust.md](https://github.com/mozilla/sccache/blob/main/docs/Rust.md) |
| sccache for local builds, local disk store | A new worktree compiles only what its branch changed. To be measured (§7); mbx showed 235 s → 86 s for the same idea | Half a day | Not cached: incremental builds, `bin`, `proc-macro`, build scripts. Gates already run with incremental off | same |
| cargo-hakari (workspace-hack crate) | Simulated here: 6,269 → 2,636 library builds across five commands; `test -p agent` reuses 99 % of `build -p theuth` instead of 41 %. Upstream: "cumulative … up to 1.7x … individual commands 1.1x to 100x" | 1–2 days, plus a CI check | Every crate depends on one generated crate; lite must be checked for features it did not want | [cargo-hakari docs](https://docs.rs/cargo-hakari/latest/cargo_hakari/about/index.html) |
| Fix the pruned `target/` cache for the new layout | Saves rebuilding ~500 build scripts and proc-macros per job; estimate 5–15 min | Hours | mtime: `actions/checkout` stamps sources "now", so workspace crates still rebuild; third-party stay fresh because registry sources are treated as immutable | [users.rust-lang.org thread](https://users.rust-lang.org/t/ci-cache-git-clone-and-the-file-fingerprint-mtime/111853), [Cargo fingerprint docs](https://doc.rust-lang.org/nightly/nightly-rustc/cargo/compiler/fingerprint/index.html) |
| Swatinem/rust-cache | None beyond what we have: it caches `~/.cargo` and dependency artifacts in `target/`, by design not workspace crates, and lives in the 10 GB GitHub cache | – | Would refill the 10 GB cache | [rust-cache README](https://github.com/Swatinem/rust-cache/blob/master/README.md), [GitHub changelog on the 10 GB default](https://github.blog/changelog/2025-11-20-github-actions-cache-size-can-now-exceed-10-gb-per-repository/) |
| cargo-chef in the Dockerfiles | Docker (relay) is 44–63 min and has cache mounts but no dependency layer | Half a day | Docker only | [cargo-chef](https://github.com/LukeMathWalker/cargo-chef) |
| One shared `CARGO_TARGET_DIR` for all worktrees | Full reuse at the same commit (§2.6 C) | Minutes | One build at a time per directory; branches overwrite each other; build-script paths from deleted worktrees. Rejected | §2.6 |
| Wait for Cargo's per-user artifact cache | Would share registry crates across workspaces natively | – | Not shipped: build-dir split and the new layout are done, the shared cache itself is still "experiments" | [cargo#5931](https://github.com/rust-lang/cargo/issues/5931), [Rust project goal](https://goals.rust-lang.org/2025h2/cargo-build-dir-layout.html) |
| Content fingerprints instead of mtimes (`-Zchecksum-freshness`) | Would make restored `target/` trees robust | – | Nightly only | [Cargo unstable features](https://doc.rust-lang.org/cargo/reference/unstable.html#checksum-freshness) |

### 4.2 Compiler, linker and profile settings

| Setting | Expected gain here | Effort | Risk | Source |
|---|---|---|---|---|
| Drop `lto = "thin"` from lite, or build lite from the full build's artifacts | 59–70 min per platform per release | Minutes | Lite binary grows and may run slightly slower; measure both | §2.7, R2 |
| `[profile.dev.package."*"] debug = false` (no debuginfo for third-party crates) | Smaller `t`, smaller target dirs, faster links. Upstream measured 30–40 % faster incremental rebuilds with debuginfo off, less with line tables | Minutes | Backtraces show function names but no file:line inside dependencies | [Kobzol, 2025](https://kobzol.github.io/rust/rustc/2025/05/20/disable-debuginfo-to-improve-rust-compile-times.html), [Cargo profiles](https://doc.rust-lang.org/cargo/reference/profiles.html) |
| Faster linker | Little left: Linux already links with lld (1.90 made it the default: "linking is reduced 7x" on ripgrep); Apple's `ld` is already the fast one; Windows could try `rust-lld`/`lld-link` | Hours (Windows) | Windows PDB edge cases (the branch already hit LNK1140) | [Rust blog, 2025-09](https://blog.rust-lang.org/2025/09/01/rust-lld-on-1.90.0-stable/), [mold](https://github.com/rui314/mold), [wild](https://github.com/davidlattimore/wild) |
| Parallel front end (`-Zthreads`) | Would attack the serial chain directly; upstream reports up to 50 % on some crates | – | Nightly only; not for release builds on stable | [Rust blog, 2023-11](https://blog.rust-lang.org/2023/11/09/parallel-rustc/) |
| Cranelift backend for dev builds | Faster debug codegen | – | Nightly only; C-heavy and SIMD crates need care | [rustc_codegen_cranelift](https://github.com/rust-lang/rustc_codegen_cranelift) |
| `-Zshare-generics`, dynamic linking of the workspace in dev | Smaller links | Days | Nightly, or a `dylib` restructuring of 136 crates; not now | [perf book, build configuration](https://nnethercote.github.io/perf-book/build-configuration.html) |
| `codegen-units`, `opt-level` tweaks in release | None recommended: release already uses 16 units and no LTO | – | – | [Cargo profiles](https://doc.rust-lang.org/cargo/reference/profiles.html) |

### 4.3 Build systems

| System | What it would give | What it costs here | Who runs it | Verdict |
|---|---|---|---|---|
| **Bazel + rules_rust** (remote cache and execution: BuildBuddy, EngFlow, NativeLink) | Hermetic actions; remote cache that includes build scripts, proc-macros, links and test results; remote execution on many cores | `BUILD` files for 136 crates; 2,954 packages through `crate_universe`, including 382 build scripts and 53 `links` crates with CMake (boring-sys, btls-sys, aws-lc-sys, mlx-sys), 102 git dependencies and 7 patched vendored crates; no Tauri rules, and `cargo tauri build` / `cargo tauri ios build` and Xcode call Cargo themselves; rust-analyzer needs a generated `rust-project.json`; `cargo test`, `just`, mise and every agent brief change. Months, and Cargo stays alongside | OpenAI's Codex CLI added Bazel in January 2026 with BuildBuddy; its own doc says "Cargo remains the source of truth" and "as of 6/1/2026, this setup is still experimental" | **No.** See below |
| **Buck2 + reindeer** | Same model, faster core | Same costs; reindeer needs a hand-written fixup for each build-script crate; no Tauri or iOS story | Meta | No |
| **Nix + crane** | Reproducible Linux builds; dependencies cached as one derivation | Does not cover Windows MSVC, Xcode signing or notarization; the workspace is one derivation, so any change rebuilds all 136 crates, which is exactly our problem | Common for Linux services | No for releases; fine later for the Linux Docker images |
| **Pants** | – | No Rust backend to speak of | – | No |
| **Cargo + sccache + hakari + CI shape** | Fixes R1–R7 where they are; keeps Tauri, iOS, rust-analyzer and `cargo test` as they are | Days to weeks | Most large Cargo workspaces | **Yes** |

Why the evidence does not justify Bazel or Buck2:

- **The cache is not what is missing.** A Bazel remote cache keys a Rust library on the same inputs sccache does: the
  compiler, the flags, the sources and the dependency rlibs. With R1–R3 unfixed it would miss exactly where sccache
  misses; with them fixed, sccache hits.
- **The floor would not move.** Bazel compiles one crate per action with the same rustc. The 25-crate chain and the 348
  k-line crate take as long there.
- **What Bazel adds on top** is caching of build scripts, proc-macros, links and tests, and remote execution. The first
  is worth an estimated 5–15 minutes per job and the fixed target cache gets most of it. Remote execution for macOS
  needs Mac executors we would have to supply, which is the same as supplying a bigger Mac runner.
- **The cost is certain and large,** and it falls on the parts of this project that are furthest from Bazel's strengths:
  Tauri, Xcode, Swift, and C dependencies built by Cargo build scripts.

Revisit only if, after phases 0 and 1, a release build on a 16-core machine with a warm cache still takes more than 30
minutes, or if test-result caching becomes the bottleneck.

### 4.4 CI shape and hardware

| Approach | Expected gain | Effort | Risk | Source |
|---|---|---|---|---|
| Self-hosted macOS runner (16 cores, 128 GB class) for release jobs | `cargo build --release -p theuth` 150 min → an estimated 15–30 (333 did it in 9 m 17 s at v2.19.3 after a version bump; the workspace has grown since) | 1–2 days | The repo is public: GitHub says self-hosted runners "should almost never be used for public repositories". Release runs only on tags and manual dispatch, never on pull requests; restrict the runner group to that workflow and run each job in a throwaway VM. 333 is also the machine every agent builds on | [GitHub secure use](https://docs.github.com/en/actions/reference/security/secure-use) |
| `macos-26-xlarge` (5 cores M2, 14 GB) | Perhaps 150 → 90 min; removes the 7 GB memory squeeze | Minutes | Paid per minute, also on public repos | [Larger runners](https://docs.github.com/en/actions/reference/runners/larger-runners) |
| Larger Linux/Windows runners (8–16 cores) | Windows 177 → perhaps 90–110 min until the chain is shortened | Minutes | Paid; needs a Team plan | same |
| Nightly cache-warming build on `main` | With R1 fixed, a tag compiles only what changed since the last night | Half a day | Wasabi storage growth; standard runners are free on a public repo | §2.3 |
| Lite and full in one job, one target directory, one profile | With hakari: 27 crates instead of a second build | 1 day | Disk on hosted runners; lite needs a post-link `strip` | §2.7 |
| Compile once, package in parallel | Signing/notarization (19 min on macOS) off the compile path; small | 1 day | Artifact hand-off between jobs | §2.2 |
| ccache for C/C++ | None: the CMake launchers already give 100 % C/C++ hits | – | – | §2.3 |

## 5. Recommendation

Stay on Cargo. Fix the cache keys first, then the sharing, then the shape. In order of value per day of work:

- **Phase 0 (days; configuration only):** freeze versions, pin the toolchain, take thin LTO out of lite, repair or drop
  the target cache, give local builds a cache, turn off dependency debuginfo in dev, and decide the macOS runner.
- **Phase 1 (2–3 weeks; structural):** workspace-hack, lite built from the full build's artifacts, nightly cache
  warming, split `agent` and shorten the chain, one test binary per crate.
- **Phase 2 (only if the numbers ask for it):** local builds reading the CI cache, larger Windows runners, nightly-only
  compiler features for dev, a second look at Bazel against the criteria in §4.3.

```mermaid
flowchart TB
  subgraph NOW["Today: tag push, per platform"]
    direction LR
    a1["restore target/ cache<br/>always a miss"] --> a2["cargo build --release -p theuth<br/>~100 of our crates miss<br/>macOS 150 min"]
    a2 --> a3["tauri build, sign, notarize<br/>19 min"]
    a3 --> a4["save target/ cache<br/>always skipped"]
    a4 --> a5["cargo build --profile release-lite<br/>0 units shared, ThinLTO link 59–70 min<br/>macOS 112 min"]
  end
  subgraph NEXT["Proposed"]
    direction LR
    n0["nightly on main:<br/>release build per platform<br/>fills sccache"] -.-> b1
    b1["tag push: cargo build --release -p theuth<br/>only crates changed since last night miss"] --> b2["lite from the same target dir<br/>27 crates, no LTO"]
    b1 --> b3["package, sign, notarize<br/>parallel job"]
  end
  NOW ~~~ NEXT
```

## 6. Plan per phase

Times are estimates derived from §2 and are the targets the benchmark in §7 checks. "Hotfix" = a release touching a few
leaf crates (v2.49.2); "broad" = a release touching `agent` or `tools`, which rebuilds 16–21 crates of the chain.

### Phase 0: quick wins

| # | Change | Exact edit | Expected |
|---|---|---|---|
| 0.1 | Freeze library versions | In the 41 `crates/*/Cargo.toml` that have `version.workspace = true`, except the binaries `theuth`, `desktop`, `relay`, `netcapd` and the three `tauri-plugin-*`: `version = "2.49.2"  # frozen: only the binaries carry the product version`. Replace `env!("CARGO_PKG_VERSION")` in `m365` and `netmon` user-agent strings with `platform::version::get()`. Add to `just check`: fail if a non-binary crate uses the workspace version | Hotfix: workspace misses ~100 → under 10 per platform |
| 0.2 | Pin the toolchain | `rust-toolchain.toml`: `channel = "1.100.1"`; workflows: `dtolnay/rust-toolchain@master` with `toolchain: 1.100.1` (or read the file); mise follows the file. Bump on purpose, in its own commit | No silent cold caches; local = CI |
| 0.3 | Lite without thin LTO | `[profile.release-lite]`: remove `lto = "thin"` (keep `strip`). Record lite size and a startup timing before and after | −59 min macOS, −70 min Linux per release |
| 0.4 | Repair the target cache | `ci-target-cache.sh` / `.ps1`: guard on a non-empty `build/` instead of `deps/`; archive `build/` only; add `ls target/release` once to confirm the layout. Same path fix in `check-ios.yml`. If one release shows under 5 minutes saved, delete both scripts and the steps | 5–15 min per job, or less code |
| 0.5 | Make cold caches visible | After "Show sccache stats": fail-soft annotation when the Rust hit rate is below 80 % (`::warning::sccache cold: …`) | R7 is noticed the same day |
| 0.6 | A cache for local builds | Install sccache 0.21; in `justfile` export `RUSTC_WRAPPER=sccache`, `SCCACHE_DIR=~/Library/Caches/theuth-sccache`, `SCCACHE_CACHE_SIZE=80G`, `SCCACHE_BASEDIRS=$HOME/Develop/skymoore`, `SCCACHE_BASEDIRS_VERBATIM_ENV_DEPS=CARGO_MANIFEST_DIR,CARGO_MANIFEST_PATH`, and `CMAKE_{C,CXX}_COMPILER_LAUNCHER=sccache`; one line in the agent brief template. Run the §7 benchmark against mbx before removing `mr_boxington` from `mise.toml` | A fresh worktree compiles its own diff, not 2,400 packages |
| 0.7 | No debuginfo for dependencies in dev | `[profile.dev.package."*"] debug = false` (workspace crates keep line tables) | Smaller `t` and target dirs; measure both |
| 0.8 | Free the GitHub cache | `check-ios.yml`: drop the `Cache Cargo target` step in favour of sccache on Wasabi (same steps as `release.yml`) | Release registry caches survive |
| 0.9 | macOS runner | Owner decision (§8 Q1) | Self-hosted 16-core: full build 150 → 15–30 min |

Expected after phase 0, hosted runners, warm cache:

| Build | Today | Hotfix | Broad |
|---|---|---|---|
| macOS job | 286 min | 45–60 | 170–200 (60–75 with a 16-core runner) |
| Linux x64 job | 166 min | 30–40 | 90–110 |
| Windows x64 job | 208 min | 40–55 | 170–190 |
| Whole run (wall) | 5 h 29 | about 1 h | about 3 h 15 (2 h with the Mac runner; Windows then leads) |
| Local, new worktree, `cargo build -p theuth` debug | cold; about 4 min at 8 jobs in November, more now | – | 1–2 min, compiling only changed crates |

### Phase 1: structure

| # | Change | How | Expected |
|---|---|---|---|
| 1.1 | Workspace-hack | `cargo hakari init crates/workspace-hack`, `cargo hakari generate`, `cargo hakari manage-deps`; CI: `cargo hakari generate --diff` and `manage-deps --dry-run`. Check lite's dependency list and size before merging | Local: 6,269 → about 2,636 library builds across everyday commands; target dirs shrink by roughly half |
| 1.2 | Lite from the full build | `package-lite.sh`: `cargo build --release --no-default-features --features lite -p theuth --target-dir target` right after the full build, then `strip`; delete `[profile.release-lite]` | 27 workspace crates and one link: 10–25 min instead of 78–112 |
| 1.3 | Nightly cache warming | New `warm-cache.yml`, `schedule` + `workflow_dispatch`, same matrix as release, `cargo build --release -p theuth` (and the lite features) with sccache write; no packaging, no secrets beyond Wasabi | A tag pays only for commits since the last night |
| 1.4 | Split `agent`, shorten the chain | Target: no crate above 60 k lines, chain of 12 or fewer. Start from `cargo build --timings -p theuth` on 333 and `cargo llvm-lines -p agent`. Move types and traits that `link`, `cells`, `tasks`, `roster` and the rest need into small interface crates so those crates stop waiting on `agent`'s body; split `agent` along its existing modules (session store, model loop, skills, subagents). Do it between feature lanes, one split per merge | Broad release: chain time roughly halves; 16 cores become usable |
| 1.5 | One test binary per crate | Move `crates/*/tests/*.rs` into `tests/it/main.rs` modules (214 files today); keep doctests only where they document | Fewer than 150 links instead of 355; large cut in target size and test build time |
| 1.6 | Compile once, package in parallel | `release.yml`: build job uploads `target/release/{t,…}`; packaging/notarization job downloads it | Notarization off the compile path |
| 1.7 | Dependency layer in Docker builds | cargo-chef (or sccache with the Wasabi backend) in `deploy/relay`, `deploy/update`, `deploy/share-edge` | relay image 44–63 → about 15 min |
| 1.8 | Fewer duplicate versions | Work down `cargo tree -d`: `windows-sys`, `itertools`, `quick-xml`, `hashbrown`, `syn` 1 | Tens of crates, not hundreds; do it opportunistically |

Expected after phase 1, warm cache:

| Build | Hosted runners | With a 16-core macOS runner |
|---|---|---|
| Hotfix release, whole run | 45–60 min | 30–40 min |
| Broad release, whole run | about 2 h (Windows leads) | about 2 h until Windows gets more cores, then 45–60 min |
| Lite per platform | 10–25 min | under 10 |

### Phase 2: only if the numbers ask

- Local builds read the CI cache (sccache multi-level: local disk, then Wasabi read-only), once 0.2 makes keys comparable.
- 8-core Windows runners, or the P50 as a self-hosted Windows runner under the same rules as the Mac.
- Nightly-only speedups for dev (`-Zthreads`, Cranelift) behind an opt-in profile.
- Bazel against the §4.3 criteria.

## 7. How we will measure success

`scripts/build-speed-bench.sh` (added with this doc; read-only, builds nothing):

| Command | What it prints | Baseline (2026-12-18) | Target |
|---|---|---|---|
| `ci 10` | per-job minutes of the last 10 finished Release runs | macOS 286, Linux x64 166, Windows x64 208 (v2.49.2) | §6 tables |
| `sccache <run-id>` | cargo `Finished` times, Rust hits/misses, average miss, target-cache lines per build job | macOS 435 misses; "Skipping target/ cache save" everywhere | Hotfix: under 20 misses per platform; no "Skipping" |
| `units` | sharing matrix across everyday commands; lite vs full | 6,269 library builds for 2,558 crates (2.45 per crate); lite shares 0 of 2,254 library units (1,202 with the plain release profile) | under 1.1 per crate; lite shares over 95 % |
| `shape` | crate counts, duplicate versions, the longest workspace chain | chain 25; 269 duplicated names | chain 12 or fewer |

Three timings the script does not take, because they compile; run them by hand on an idle 333 before and after each phase,
`CARGO_BUILD_JOBS=8`, fresh detached worktree, fresh target directory:

1. `cargo build -p theuth` in a new worktree (the cold-worktree number), with and without the wrapper.
2. `touch crates/agent/src/lib.rs && cargo build -p theuth` (the edit loop), plus the size of `target/` and of `t`.
3. `cargo build --release -p theuth --timings` (per-crate times and the critical path, for 1.4).

A phase is done when two consecutive releases meet its table and the hit rate annotation (0.5) stays quiet.

## 8. Open questions for the owner

1. **macOS runner.** (a) A self-hosted Mac for release jobs only, in a throwaway VM, on which machine? 333 is where
   every agent builds; a release would compete with them. (b) `macos-26-xlarge`, paid per minute. (c) Stay on the
   3-core runner and accept about 3 h for a broad release until phase 1. Recommended: (a) on a Mac other than 333 if
   one exists, else (b) for the release workflow only.
2. **Lite and LTO.** May lite ship without thin LTO if its size and startup stay within a margin you name (suggest
   +15 % size)? If not, lite keeps a 60–70 minute uncacheable step per platform.
3. **mbx.** Retire it for theuth in favour of sccache (the same tool as CI) if the §7 benchmark shows sccache within
   20 % of mbx on a new worktree? mbx stays installed for other projects either way.
4. **Toolchain pinning.** Accept an exact Rust version in `rust-toolchain.toml`, bumped deliberately (suggest: the week
   after each stable release, in its own commit)?
5. **Dependency debuginfo in dev.** Accept backtraces without file:line inside third-party crates, in exchange for
   smaller and faster debug builds? `--profile dev-full` keeps everything.
6. **Nightly cache warming.** Accept one unattended release-profile build per platform per night on free hosted runners,
   and the Wasabi storage it adds (the cold populate in November was 24.6 GB)?
7. **Splitting `agent`.** It touches the crate every lane edits. Schedule it as its own lane with a freeze window, or
   interleave small splits between merges?
8. **Paid Windows runners.** After the Mac is fixed Windows x64 becomes the longest job (177 min of cargo). Is an 8- or
   16-core Windows runner worth paying for, or is the P50 as a self-hosted runner acceptable?
