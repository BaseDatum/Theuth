//! Tauri build script: embeds `tauri.conf.json` and the capability set.
fn main() {
    // tauri-build embeds icons/icon.ico as the exe's Windows icon resource but does not tell Cargo to
    // re-run when it changes, so a cached build (CI rust-cache) can keep shipping the old icon.
    println!("cargo:rerun-if-changed=icons/icon.ico");

    // `tauri-cli` < 2.12 (e.g. 2.11.4) sets `STATIC_VCRUNTIME=true` in the environment before
    // invoking `cargo build`, which causes `tauri-build` >= 2.7 to emit a deprecation warning even
    // when configured via `WindowsAttributes` (and `tauri-cli` < 2.12 rejects
    // `build.windows.staticVCRuntime` in `tauri.conf.json` via `deny_unknown_fields`).
    // Preserve static VC runtime linking on Windows (and any explicit `STATIC_VCRUNTIME=false`
    // override) through the non-deprecated `WindowsAttributes::static_vc_runtime` API.
    let static_vc_runtime = match std::env::var_os("STATIC_VCRUNTIME") {
        Some(value) => {
            // SAFETY: build.rs is single-threaded here; no other threads have been spawned.
            unsafe {
                std::env::remove_var("STATIC_VCRUNTIME");
            }
            value != "false"
        }
        None => true,
    };

    // `plugin:m365|capture` (src/m365): the sign-in pages' one command; `capabilities/m365.json` grants
    // `m365:allow-capture` to the `m365` / `m365-teams` windows' own page origins only.
    let attrs = tauri_build::Attributes::new()
        .plugin(
            "m365",
            tauri_build::InlinedPlugin::new().commands(&["capture"]),
        )
        .windows_attributes(
            tauri_build::WindowsAttributes::new().static_vc_runtime(static_vc_runtime),
        );
    if let Err(error) = tauri_build::try_build(attrs) {
        panic!("failed to run tauri-build: {error:#}");
    }
}
