//! `<data_dir>/netmon/netmon.sqlite` (lane `core`): `rollups_1m` (30 days), `seen` (90 days: domain, ip, asn,
//! country, process, process→domain), `findings`, `dns_log`.

use std::path::{Path, PathBuf};

/// File name of the store under `<data_dir>/netmon/`.
pub const DB_FILE: &str = "netmon.sqlite";

/// Path of the store for `data_dir`.
pub fn db_path(data_dir: &Path) -> PathBuf {
    crate::netmon_dir(data_dir).join(DB_FILE)
}
