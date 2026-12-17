//! Other Microsoft formats, read side (contract: docs/design/office-formats-contract.md): Outlook .msg/.pst,
//! Access .mdb/.accdb, EMF/WMF. Lane ms-misc owns this crate.

use formats::Registry;

/// Register every format of this crate.
pub fn register(_reg: &mut Registry) {}
