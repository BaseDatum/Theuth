//! Integration tests of `rpc-compose`, linked as one test binary (design 253 §6, row 1.5): each
//! former `tests/<name>.rs` is the module `<name>` here. Run one with
//! `cargo test -p rpc-compose --test it -- <name>::`.
//! The other `tests/*.rs` files stay separate binaries: they need a process of their own.

mod wire_parity_inc2;
mod wire_parity_inc3;
mod wire_parity_inc4;
mod wire_parity_inc5;
mod wire_parity_inc6;
mod wire_parity_inc7;
mod wire_topics;
