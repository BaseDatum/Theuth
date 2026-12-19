//! Unified Secrets Vault list item types.
//!
//! Owned by lane `secrets-vault-list`.

#![allow(dead_code, unused_imports, unused_variables)]

#[derive(Clone, Debug)]
pub enum VaultListItem {
    Local { key: String, title: String, kind: String },
    External { conn_id: String, key: String, title: String },
    Send { id: String, title: String },
}
