//! Integration tests of `secrets-bitwarden`, linked as one test binary (design 253 §6, row 1.5): each
//! former `tests/<name>.rs` is the module `<name>` here. Run one with
//! `cargo test -p secrets-bitwarden --test it -- <name>::`.

mod vaultwarden;
mod vaultwarden_send;
mod vaultwarden_sso;
