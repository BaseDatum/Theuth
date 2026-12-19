//! Search and category/connection filtering for the Secrets Vault.
//!
//! Owned by lane `secrets-vault-list`.

#![allow(dead_code, unused_imports, unused_variables)]

use super::types::VaultListItem;

pub fn filter_items(_items: &[VaultListItem], _query: &str, _kind: Option<&str>) -> Vec<usize> {
    todo!("lane secrets-vault-list: vaultFilter")
}
