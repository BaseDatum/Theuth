//! Native Rune desktop client for theuth (surface 1: RPC client, new chat, composer).
//!
//! CLI:
//! - `--live-check`: connect to the running local theuth engine (`~/.theuth/engine.json` +
//!   `~/.theuth/token`), verify RPC + event stream, and exit with `live_check::run()`'s code.
//! - Rune headless flags (`--scene`, `--snap`, `--tree`, `--theme`, `--size`, `--scale`,
//!   `--settle`, `--list-scenes`, …) pass directly through to `rune::App::run`.

#![deny(unsafe_code)]

mod app;
mod composer;
mod composer_meta;
mod gaps_scenes;
mod icons;
mod live_check;
mod new_chat;
mod panes;
mod rpc;
mod scenes;
mod session;
mod sidebar;
mod snapshot;
mod status;
mod term;
mod theme;
mod theme_kit;
mod three_d;
mod typst_doc;
mod ui;
mod web;
mod wire;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|arg| arg == "--live-check") {
        let code = live_check::run();
        std::process::exit(code);
    }
    if let Some(pos) = args.iter().position(|arg| arg == "--snap-diagrams") {
        let out_dir = args
            .get(pos + 1)
            .map(String::as_str)
            .unwrap_or("notes");
        let code = gaps_scenes::run_snap_diagrams(out_dir);
        std::process::exit(code);
    }

    #[cfg(target_os = "macos")]
    if !rune::is_headless() {
        rune::prewarm_gpu();
    }

    app::run();
}
