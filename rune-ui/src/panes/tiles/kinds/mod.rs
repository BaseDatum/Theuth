//! One Rust file per React tile kind in `crates/desktop/ui/src/components/tiles/kinds/*.tsx`.
//! Real Surface 3 bodies: `artifact`, `context`, `diagram`, `diff`, `file`, `jobs`, `media`, `view` (partial).
//! Not-yet-ported surfaces get a real `TileFrame` with a clearly-marked placeholder body.
//! Owned by lane `panes-adapter-tiles`.

pub mod archive;
pub mod artifact;
pub mod browser;
pub mod codemap;
pub mod context;
pub mod diagram;
pub mod diff;
pub mod file;
pub mod jobs;
pub mod media;
pub mod memory;
pub mod new_task;
pub mod note;
pub mod plugin;
pub mod prompt;
pub mod skill;
pub mod tasks_graph;
pub mod terminals;
pub mod view;
pub mod vm;
pub mod whiteboard;
pub mod window;
