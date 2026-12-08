//! Pure resolution of Bitwarden organisation and collection names (or UUIDs) to ids.
//!
//! Operates on a [`Directory`] snapshot built from the connection's synced organisations and
//! decrypted collections so it is unit-testable without network I/O.

use bitwarden_collections::collection::CollectionId;
use bitwarden_core::OrganizationId;
use secrets::external::ExtError;

/// Synced organisation and collection directory for one Bitwarden connection.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Directory {
    /// `(org_id, org_name)`.
    pub orgs: Vec<(OrganizationId, String)>,
    /// `(collection_id, org_id, collection_name)`.
    pub collections: Vec<(CollectionId, OrganizationId, String)>,
}

impl Directory {
    /// Resolve an organisation name or UUID string to an [`OrganizationId`].
    ///
    /// - A value that parses as a UUID passes through unchanged.
    /// - Otherwise, a case-insensitive exact match on synced organisation names: one match wins;
    ///   zero or multiple matches return an error listing candidates as `name (id)`.
    pub fn resolve_org(&self, value: &str) -> Result<OrganizationId, ExtError> {
        if let Ok(uuid) = uuid::Uuid::parse_str(value) {
            return Ok(OrganizationId::new(uuid));
        }
        let needle = value.to_lowercase();
        let matches: Vec<(String, &str)> = self
            .orgs
            .iter()
            .filter(|(_, name)| name.to_lowercase() == needle)
            .map(|(id, name)| (id.to_string(), name.as_str()))
            .collect();
        match matches.as_slice() {
            [(id, _)] => Ok(OrganizationId::new(
                uuid::Uuid::parse_str(id).expect("OrganizationId formats as UUID"),
            )),
            [] => {
                let available = format_candidates(
                    self.orgs
                        .iter()
                        .map(|(id, name)| (id.to_string(), name.as_str())),
                );
                if available.is_empty() {
                    Err(ExtError::Sdk(format!(
                        "unknown organisation {value:?}; no organisations are synced on this connection"
                    )))
                } else {
                    Err(ExtError::Sdk(format!(
                        "unknown organisation {value:?}; available: {available}"
                    )))
                }
            }
            _ => Err(ExtError::Sdk(format!(
                "ambiguous organisation {value:?}; matches: {}",
                format_candidates(matches.into_iter())
            ))),
        }
    }

    /// Resolve a collection name or UUID string within `org` to a [`CollectionId`].
    ///
    /// - A value that parses as a UUID passes through unchanged.
    /// - Otherwise, a case-insensitive exact match among collections belonging to `org` only.
    ///   A collection name that exists only in another organisation is an error naming `org`
    ///   and listing the collections of `org` as `name (id)`.
    pub fn resolve_collection(
        &self,
        org: OrganizationId,
        value: &str,
    ) -> Result<CollectionId, ExtError> {
        if let Ok(uuid) = uuid::Uuid::parse_str(value) {
            return Ok(CollectionId::new(uuid));
        }
        let org_label = self.org_label(org);
        let in_org: Vec<(String, &str)> = self
            .collections
            .iter()
            .filter(|(_, c_org, _)| *c_org == org)
            .map(|(id, _, name)| (id.to_string(), name.as_str()))
            .collect();
        let needle = value.to_lowercase();
        let matches: Vec<(String, &str)> = in_org
            .iter()
            .filter(|(_, name)| name.to_lowercase() == needle)
            .cloned()
            .collect();
        match matches.as_slice() {
            [(id, _)] => Ok(CollectionId::new(
                uuid::Uuid::parse_str(id).expect("CollectionId formats as UUID"),
            )),
            [] => {
                let available = format_candidates(in_org.into_iter());
                if available.is_empty() {
                    Err(ExtError::Sdk(format!(
                        "unknown collection {value:?} in organisation {org_label}; no collections in this organisation"
                    )))
                } else {
                    Err(ExtError::Sdk(format!(
                        "unknown collection {value:?} in organisation {org_label}; available: {available}"
                    )))
                }
            }
            _ => Err(ExtError::Sdk(format!(
                "ambiguous collection {value:?} in organisation {org_label}; matches: {}",
                format_candidates(matches.into_iter())
            ))),
        }
    }

    /// Resolve an optional organisation and its collections together.
    pub fn resolve_destination(
        &self,
        org: Option<&str>,
        collections: &[&str],
    ) -> Result<(Option<OrganizationId>, Vec<CollectionId>), ExtError> {
        if org.is_none() && !collections.is_empty() {
            return Err(ExtError::Unsupported(
                "collections hold organisation items; choose the organisation too".into(),
            ));
        }
        let org_id = org.map(|o| self.resolve_org(o)).transpose()?;
        let col_ids = match org_id {
            Some(oid) => collections
                .iter()
                .map(|c| self.resolve_collection(oid, c))
                .collect::<Result<Vec<_>, _>>()?,
            None => Vec::new(),
        };
        Ok((org_id, col_ids))
    }

    fn org_label(&self, org: OrganizationId) -> String {
        match self
            .orgs
            .iter()
            .find(|(id, name)| *id == org && !name.is_empty())
        {
            Some((_, name)) => format!("{name} ({org})"),
            None => org.to_string(),
        }
    }
}

/// Format `(id, name)` candidates deterministically as `name (id)`, comma-separated.
fn format_candidates<'a>(items: impl Iterator<Item = (String, &'a str)>) -> String {
    let mut list: Vec<(String, &str)> = items.collect();
    list.sort_by(|(id_a, name_a), (id_b, name_b)| {
        name_a
            .to_lowercase()
            .cmp(&name_b.to_lowercase())
            .then_with(|| id_a.cmp(id_b))
    });
    list.into_iter()
        .map(|(id, name)| format!("{name} ({id})"))
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn org_id(n: u128) -> OrganizationId {
        OrganizationId::new(uuid::Uuid::from_u128(n))
    }

    fn col_id(n: u128) -> CollectionId {
        CollectionId::new(uuid::Uuid::from_u128(n))
    }

    fn sample_directory() -> Directory {
        let icd = org_id(0x1111_1111_1111_1111_1111_1111_1111_1111);
        let acme = org_id(0x2222_2222_2222_2222_2222_2222_2222_2222);
        let sre_icd = col_id(0xaaaa_aaaa_aaaa_aaaa_aaaa_aaaa_aaaa_aaaa);
        let eng_icd = col_id(0xbbbb_bbbb_bbbb_bbbb_bbbb_bbbb_bbbb_bbbb);
        let ops_acme = col_id(0xcccc_cccc_cccc_cccc_cccc_cccc_cccc_cccc);
        Directory {
            orgs: vec![
                (icd, "Institutional Cash Distributors".into()),
                (acme, "Acme Corp".into()),
            ],
            collections: vec![
                (sre_icd, icd, "sre".into()),
                (eng_icd, icd, "Engineering".into()),
                (ops_acme, acme, "ops-only".into()),
            ],
        }
    }

    #[test]
    fn org_resolves_by_case_insensitive_name_and_uuid_passthrough() {
        let dir = sample_directory();
        let icd = org_id(0x1111_1111_1111_1111_1111_1111_1111_1111);

        assert_eq!(
            dir.resolve_org("Institutional Cash Distributors").unwrap(),
            icd
        );
        assert_eq!(
            dir.resolve_org("institutional cash distributors").unwrap(),
            icd
        );
        assert_eq!(
            dir.resolve_org("INSTITUTIONAL CASH DISTRIBUTORS").unwrap(),
            icd
        );

        // UUID passthrough works for known and unknown UUIDs alike.
        let known_uuid = icd.to_string();
        assert_eq!(dir.resolve_org(&known_uuid).unwrap(), icd);
        let raw_uuid = "99999999-9999-9999-9999-999999999999";
        assert_eq!(
            dir.resolve_org(raw_uuid).unwrap(),
            OrganizationId::new(uuid::Uuid::parse_str(raw_uuid).unwrap())
        );
    }

    #[test]
    fn unknown_org_lists_available_candidates_with_ids() {
        let dir = sample_directory();
        let icd = org_id(0x1111_1111_1111_1111_1111_1111_1111_1111);
        let acme = org_id(0x2222_2222_2222_2222_2222_2222_2222_2222);

        let err = dir.resolve_org("No Such Org").unwrap_err().to_string();
        assert!(err.contains("No Such Org"), "{err}");
        assert!(
            err.contains(&format!("Acme Corp ({acme})")),
            "must list Acme Corp with id: {err}"
        );
        assert!(
            err.contains(&format!("Institutional Cash Distributors ({icd})")),
            "must list ICD with id: {err}"
        );
    }

    #[test]
    fn ambiguous_org_lists_both_matching_candidates_with_ids() {
        let dup1 = org_id(0x1000);
        let dup2 = org_id(0x2000);
        let other = org_id(0x3000);
        let dir = Directory {
            orgs: vec![
                (dup1, "Shared Org".into()),
                (dup2, "shared org".into()),
                (other, "Other Org".into()),
            ],
            collections: vec![],
        };

        let err = dir.resolve_org("SHARED ORG").unwrap_err().to_string();
        assert!(err.contains("ambiguous"), "{err}");
        assert!(err.contains(&format!("Shared Org ({dup1})")), "{err}");
        assert!(err.contains(&format!("shared org ({dup2})")), "{err}");
        assert!(
            !err.contains(&other.to_string()),
            "should only list matching candidates: {err}"
        );
    }

    #[test]
    fn collection_resolves_inside_org_and_rejects_other_orgs_collection() {
        let dir = sample_directory();
        let icd = org_id(0x1111_1111_1111_1111_1111_1111_1111_1111);
        let sre_icd = col_id(0xaaaa_aaaa_aaaa_aaaa_aaaa_aaaa_aaaa_aaaa);
        let eng_icd = col_id(0xbbbb_bbbb_bbbb_bbbb_bbbb_bbbb_bbbb_bbbb);
        let ops_acme = col_id(0xcccc_cccc_cccc_cccc_cccc_cccc_cccc_cccc);

        // Case-insensitive match inside the resolved org.
        assert_eq!(dir.resolve_collection(icd, "sre").unwrap(), sre_icd);
        assert_eq!(dir.resolve_collection(icd, "SRE").unwrap(), sre_icd);
        assert_eq!(dir.resolve_collection(icd, "engineering").unwrap(), eng_icd);

        // UUID passthrough.
        let raw = "88888888-8888-8888-8888-888888888888";
        assert_eq!(
            dir.resolve_collection(icd, raw).unwrap(),
            CollectionId::new(uuid::Uuid::parse_str(raw).unwrap())
        );

        // Collection that exists ONLY in another org fails, naming the searched org and listing
        // only that org's collections.
        let err = dir
            .resolve_collection(icd, "ops-only")
            .unwrap_err()
            .to_string();
        assert!(err.contains("ops-only"), "{err}");
        assert!(
            err.contains(&format!("Institutional Cash Distributors ({icd})")),
            "must name the searched org: {err}"
        );
        assert!(err.contains(&format!("sre ({sre_icd})")), "{err}");
        assert!(err.contains(&format!("Engineering ({eng_icd})")), "{err}");
        assert!(
            !err.contains(&ops_acme.to_string()),
            "must not list collections from another org: {err}"
        );
    }

    #[test]
    fn ambiguous_collection_in_same_org_lists_both_candidates_with_ids() {
        let icd = org_id(0x1111);
        let c1 = col_id(0xaaaa);
        let c2 = col_id(0xbbbb);
        let dir = Directory {
            orgs: vec![(icd, "ICD".into())],
            collections: vec![(c1, icd, "SRE".into()), (c2, icd, "sre".into())],
        };
        let err = dir.resolve_collection(icd, "sre").unwrap_err().to_string();
        assert!(err.contains("ambiguous"), "{err}");
        assert!(err.contains(&format!("ICD ({icd})")), "{err}");
        assert!(err.contains(&format!("SRE ({c1})")), "{err}");
        assert!(err.contains(&format!("sre ({c2})")), "{err}");
    }
}
