//! The `typst` skill body (design doc 250 §6); the docs lane owns `typst.md`.

/// The `typst` skill (front matter `name: typst`), for `theuth` to write to `<data_dir>/skills/typst.md`.
pub fn skill() -> String {
    include_str!("../typst.md").to_owned()
}
