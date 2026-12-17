# Test inputs

No files are stored here: every test input is generated inside the unit tests.

| input | how it is made | licence |
|---|---|---|
| SQLite databases | `rusqlite` in `sqlite.rs` tests (tables, index, view, trigger, blob) | ours |
| TrueType fonts | `crates/artifact/fonts/Newsreader.ttf`, `Newsreader-Italic.ttf` (already in the repo) | SIL OFL 1.1, see `crates/artifact/fonts/OFL.txt` |
| WOFF 1.0, TTC | wrapped from the Newsreader files in `font.rs` tests (uncompressed WOFF tables, rebased TTC offsets) | OFL 1.1 (derived) |
| BSON, MessagePack, CBOR, Avro | written with `bson`, `rmpv`, `ciborium`, `apache-avro` in `serial.rs` tests | ours |
| iCalendar, vCard | hand-written strings in `calendar.rs` tests | ours |
