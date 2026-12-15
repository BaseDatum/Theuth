//! Builds the Swift `tauri-plugin-call` static library for iOS and generates plugin permissions.

const COMMANDS: &[&str] = &[];

fn main() {
    tauri_plugin::Builder::new(COMMANDS)
        .ios_path("ios")
        .try_build()
        .expect("tauri-plugin-call build");
}
