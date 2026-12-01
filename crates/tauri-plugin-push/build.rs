//! 42 §6: generate ACL permissions (`allow-register`, `allow-unregister`, `allow-status`,
//! `allow-ready`, bundled by `permissions/default.toml` as `push:default`) and register the Kotlin
//! Android plugin library in `android/`.

/// The commands JS may invoke as `plugin:push|<command>`.
const COMMANDS: &[&str] = &["register", "unregister", "status", "ready"];

fn main() {
    tauri_plugin::Builder::new(COMMANDS)
        .android_path("android")
        .try_build()
        .expect("tauri-plugin-push build");
}
