//! Country and ASN of an IP from memory-mapped MaxMind-format databases (251 A1.3, C7):
//! **DB-IP Lite** Country + ASN (CC BY 4.0) downloaded on first use into `<data_dir>/netmon/geo/`, refreshed
//! monthly, attribution in `geo/ATTRIBUTION` and on every card that shows a country or ASN; or **GeoLite2**
//! when the user stored their own MaxMind licence key in the vault as [`GEOLITE2_KEY_SECRET`]. Nothing is
//! bundled.
//!
//! A lookup never waits for the network: before the first download finishes it answers `None` and
//! [`Geo::status`] says the download is running. Installs are atomic (`.part` file, then rename to a new
//! versioned name; installed files are never written again), and only the current and previous version stay
//! (GeoLite2: only the current one, per its EULA).

use std::collections::HashMap;
use std::io::Read;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use chrono::{Datelike, TimeZone, Utc};
use maxminddb::{Mmap, PathElement, Reader};
use serde::Serialize;

/// Vault secret holding the user's own MaxMind GeoLite2 licence key (used only when present).
pub const GEOLITE2_KEY_SECRET: &str = "netmon.geolite2.key";
/// Attribution text for DB-IP Lite (CC BY 4.0).
pub const DBIP_ATTRIBUTION: &str = crate::cards::DBIP_ATTRIBUTION;
/// Attribution text for GeoLite2.
pub const GEOLITE2_ATTRIBUTION: &str = "This product includes GeoLite2 data created by MaxMind, available from https://www.maxmind.com";
/// Largest compressed download accepted.
pub const MAX_DOWNLOAD: usize = 128 << 20;
/// Largest decompressed database accepted.
pub const MAX_DB: usize = 512 << 20;
/// Least time between two automatic update attempts in one process.
pub const RETRY_AFTER: Duration = Duration::from_secs(6 * 3600);
/// GeoLite2 is refreshed when older than this (MaxMind updates twice a week; its EULA wants updates used).
pub const GEOLITE2_MAX_AGE: Duration = Duration::from_secs(7 * 86_400);

const ATTRIBUTION_FILE: &str = "ATTRIBUTION";
const ATTRIBUTION_TEXT: &str = "IP geolocation by DB-IP.com (https://db-ip.com), licensed under CC BY 4.0 \
     (https://creativecommons.org/licenses/by/4.0/). Files: dbip-country-lite-YYYY-MM.mmdb, \
     dbip-asn-lite-YYYY-MM.mmdb, downloaded from https://download.db-ip.com/free/ and not modified.\n\
     GeoLite2 files (geolite2-*.mmdb), when present, were downloaded with the user's own MaxMind licence key: \
     This product includes GeoLite2 data created by MaxMind, available from https://www.maxmind.com\n";

/// Where the databases come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Provider {
    /// DB-IP Lite (default, CC BY 4.0).
    Dbip,
    /// MaxMind GeoLite2 (the user's own key).
    Geolite2,
}

impl Provider {
    /// Attribution line for cards.
    pub fn attribution(self) -> &'static str {
        match self {
            Self::Dbip => DBIP_ATTRIBUTION,
            Self::Geolite2 => GEOLITE2_ATTRIBUTION,
        }
    }

    /// Licence of the data.
    pub fn licence(self) -> &'static str {
        match self {
            Self::Dbip => "CC BY 4.0",
            Self::Geolite2 => "GeoLite2 EULA + CC BY-SA 4.0",
        }
    }

    fn prefix(self, e: Edition) -> &'static str {
        match (self, e) {
            (Self::Dbip, Edition::Country) => "dbip-country-lite-",
            (Self::Dbip, Edition::Asn) => "dbip-asn-lite-",
            (Self::Geolite2, Edition::Country) => "geolite2-country-",
            (Self::Geolite2, Edition::Asn) => "geolite2-asn-",
        }
    }

    fn keep(self) -> usize {
        match self {
            Self::Dbip => 2,
            Self::Geolite2 => 1,
        }
    }
}

/// Which database.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Edition {
    /// IP → country.
    Country,
    /// IP → autonomous system.
    Asn,
}

impl Edition {
    const ALL: [Edition; 2] = [Edition::Country, Edition::Asn];

    fn dbip_name(self) -> &'static str {
        match self {
            Self::Country => "country",
            Self::Asn => "asn",
        }
    }

    fn geolite2_name(self) -> &'static str {
        match self {
            Self::Country => "GeoLite2-Country",
            Self::Asn => "GeoLite2-ASN",
        }
    }
}

/// Country and AS of one address.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GeoAnswer {
    /// ISO 3166-1 alpha-2 code.
    pub country: Option<String>,
    /// AS number.
    pub asn: Option<u32>,
    /// AS organisation.
    pub as_name: Option<String>,
}

/// One installed database.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DbInfo {
    /// Which database.
    pub edition: Edition,
    /// Provider.
    pub provider: Provider,
    /// File name under `geo/`.
    pub file: String,
    /// Version from the file name (`2026-12`, GeoLite2 `2026-12-16`).
    pub version: String,
    /// Build time of the data (unix seconds, from the database metadata).
    pub build_epoch: u64,
    /// Bytes on disk.
    pub size: u64,
}

/// What [`Geo::status`] reports (for `net_status` and `net_lists`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct GeoStatus {
    /// Provider of the loaded databases (or the one that will be downloaded).
    pub provider: Provider,
    /// Loaded databases.
    pub databases: Vec<DbInfo>,
    /// A download is running.
    pub downloading: bool,
    /// Last download error in this process.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    /// Attribution line to show with any country/ASN.
    pub attribution: &'static str,
    /// Licence of the data.
    pub licence: &'static str,
    /// Where the files live.
    pub dir: String,
}

/// Result of one update of one edition.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct GeoUpdate {
    /// Which database.
    pub edition: Edition,
    /// Provider used.
    pub provider: Provider,
    /// `installed`, `current` (nothing newer) or `error`.
    pub status: String,
    /// Installed/current version.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Error text.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// AS number → name and announced prefixes, built from one pass over the ASN database.
#[derive(Debug, Default)]
pub struct AsnIndex {
    by_asn: HashMap<u32, (String, Vec<String>)>,
}

/// Most prefixes kept per AS in [`AsnIndex`].
pub const MAX_PREFIXES_PER_AS: usize = 2_000;

impl AsnIndex {
    /// Name and prefixes of `asn`.
    pub fn get(&self, asn: u32) -> Option<(&str, &[String])> {
        self.by_asn
            .get(&asn)
            .map(|(n, p)| (n.as_str(), p.as_slice()))
    }
}

struct Db {
    reader: Reader<Mmap>,
    info: DbInfo,
    asn_index: OnceLock<AsnIndex>,
}

#[derive(Default)]
struct Dbs {
    country: Option<Arc<Db>>,
    asn: Option<Arc<Db>>,
}

#[derive(Default)]
struct Task {
    running: bool,
    last_check: Option<Instant>,
    last_error: Option<String>,
}

/// The geo databases of one data dir.
pub struct Geo {
    dir: PathBuf,
    dbs: RwLock<Dbs>,
    loaded: OnceLock<()>,
    task: Mutex<Task>,
    task_done: Condvar,
}

impl std::fmt::Debug for Geo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Geo")
            .field("dir", &self.dir)
            .finish_non_exhaustive()
    }
}

/// `YYYY-MM` of `now` minus `back` months.
pub fn month(now: chrono::DateTime<Utc>, back: u32) -> String {
    let total = now.year() * 12 + now.month0() as i32 - back as i32;
    format!(
        "{:04}-{:02}",
        total.div_euclid(12),
        total.rem_euclid(12) + 1
    )
}

/// DB-IP Lite download URL of `edition` for month `ym` (`YYYY-MM`).
pub fn dbip_url(edition: Edition, ym: &str) -> String {
    format!(
        "https://download.db-ip.com/free/dbip-{}-lite-{ym}.mmdb.gz",
        edition.dbip_name()
    )
}

fn geolite2_url(edition: Edition, key: &str) -> String {
    format!(
        "https://download.maxmind.com/app/geoip_download?edition_id={}&license_key={key}&suffix=tar.gz",
        edition.geolite2_name()
    )
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Decompress gzip `bytes`, refusing more than [`MAX_DB`].
pub fn gunzip(bytes: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    flate2::read::GzDecoder::new(bytes)
        .take(MAX_DB as u64 + 1)
        .read_to_end(&mut out)
        .map_err(|e| format!("gzip: {e}"))?;
    if out.len() > MAX_DB {
        return Err(format!("database larger than {MAX_DB} bytes"));
    }
    Ok(out)
}

/// The first `*.mmdb` member of a (ustar) tar archive.
fn untar_mmdb(tar: &[u8]) -> Result<Vec<u8>, String> {
    let mut at = 0;
    while at + 512 <= tar.len() {
        let h = &tar[at..at + 512];
        if h.iter().all(|b| *b == 0) {
            break;
        }
        let field = |r: std::ops::Range<usize>| {
            let b = &h[r];
            String::from_utf8_lossy(&b[..b.iter().position(|c| *c == 0).unwrap_or(b.len())])
                .into_owned()
        };
        let name = field(0..100);
        let size = usize::from_str_radix(field(124..136).trim(), 8)
            .map_err(|e| format!("tar size: {e}"))?;
        let kind = h[156];
        let body = at + 512;
        if body + size > tar.len() {
            return Err("truncated tar archive".into());
        }
        if (kind == b'0' || kind == 0) && name.ends_with(".mmdb") {
            return Ok(tar[body..body + size].to_vec());
        }
        at = body + size.div_ceil(512) * 512;
    }
    Err("no .mmdb file in the archive".into())
}

/// Check that `bytes` is a readable database of `edition` built within the last 400 days (and not in the
/// future); returns its build epoch.
pub fn validate(bytes: &[u8], edition: Edition) -> Result<u64, String> {
    let r = Reader::from_source(bytes).map_err(|e| format!("not a MaxMind DB: {e}"))?;
    let m = r.metadata();
    let ty = m.database_type.to_ascii_lowercase();
    let want = match edition {
        Edition::Country => "country",
        Edition::Asn => "asn",
    };
    if !ty.contains(want) {
        return Err(format!(
            "database type {:?} is not a {want} database",
            m.database_type
        ));
    }
    let now = now_secs();
    if m.build_epoch > now + 2 * 86_400 || m.build_epoch + 400 * 86_400 < now {
        return Err(format!(
            "implausible build time {} (unix seconds)",
            m.build_epoch
        ));
    }
    Ok(m.build_epoch)
}

fn open_db(path: &Path, edition: Edition, provider: Provider) -> Result<Db, String> {
    // SAFETY: files under geo/ are written once as `.part`, renamed into place and never modified or truncated
    // afterwards (a new version gets a new name; pruning unlinks, which leaves existing mappings intact).
    let reader = unsafe { Reader::open_mmap(path) }.map_err(|e| e.to_string())?;
    let file = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_owned();
    let version = file
        .strip_prefix(provider.prefix(edition))
        .and_then(|v| v.strip_suffix(".mmdb"))
        .unwrap_or_default()
        .to_owned();
    let info = DbInfo {
        edition,
        provider,
        version,
        build_epoch: reader.metadata().build_epoch,
        size: std::fs::metadata(path).map_or(0, |m| m.len()),
        file,
    };
    Ok(Db {
        reader,
        info,
        asn_index: OnceLock::new(),
    })
}

/// Installed files of `provider`/`edition`, newest first.
fn installed(dir: &Path, provider: Provider, edition: Edition) -> Vec<PathBuf> {
    let prefix = provider.prefix(edition);
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with(prefix) && n.ends_with(".mmdb"))
        })
        .collect();
    v.sort();
    v.reverse();
    v
}

fn key_present() -> bool {
    super::vault_has(GEOLITE2_KEY_SECRET)
}

impl Geo {
    /// The databases under `geo_dir` (`<data_dir>/netmon/geo`); nothing is read until the first lookup.
    pub fn new(geo_dir: PathBuf) -> Self {
        Self {
            dir: geo_dir,
            dbs: RwLock::new(Dbs::default()),
            loaded: OnceLock::new(),
            task: Mutex::new(Task::default()),
            task_done: Condvar::new(),
        }
    }

    /// The directory.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn provider_on_disk(&self) -> Provider {
        if key_present() && !installed(&self.dir, Provider::Geolite2, Edition::Country).is_empty() {
            Provider::Geolite2
        } else {
            Provider::Dbip
        }
    }

    /// (Re)open the newest installed databases.
    pub fn reload(&self) {
        let provider = self.provider_on_disk();
        let mut dbs = Dbs::default();
        for e in Edition::ALL {
            let db = installed(&self.dir, provider, e).into_iter().find_map(|p| match open_db(&p, e, provider) {
                Ok(db) => Some(Arc::new(db)),
                Err(err) => {
                    tracing::warn!(path = %p.display(), %err, "netmon geo: cannot open database");
                    None
                }
            });
            match e {
                Edition::Country => dbs.country = db,
                Edition::Asn => dbs.asn = db,
            }
        }
        if let Ok(mut g) = self.dbs.write() {
            *g = dbs;
        }
    }

    fn ensure_loaded(&self) {
        self.loaded.get_or_init(|| self.reload());
    }

    fn country_db(&self) -> Option<Arc<Db>> {
        self.ensure_loaded();
        self.dbs.read().ok()?.country.clone()
    }

    fn asn_db(&self) -> Option<Arc<Db>> {
        self.ensure_loaded();
        self.dbs.read().ok()?.asn.clone()
    }

    /// Country code of `ip` (hot path: one tree walk, one string decode).
    pub fn country(&self, ip: IpAddr) -> Option<String> {
        let db = self.country_db()?;
        country_of(&db.reader, ip)
    }

    /// Country and AS of `ip`; all `None` while no database is installed.
    pub fn lookup(&self, ip: IpAddr) -> GeoAnswer {
        let mut a = GeoAnswer {
            country: self.country(ip),
            ..GeoAnswer::default()
        };
        if let Some(db) = self.asn_db()
            && let Ok(r) = db.reader.lookup(ip)
            && let Ok(Some(rec)) = r.decode::<maxminddb::geoip2::Asn>()
        {
            a.asn = rec.autonomous_system_number;
            a.as_name = rec.autonomous_system_organization.map(str::to_owned);
        }
        a
    }

    /// Name and prefixes of AS `asn` from the ASN database (the index is built on first use: one pass over the
    /// database, run it off the async runtime). `None` without an ASN database or for an unknown AS.
    pub fn asn_info(&self, asn: u32) -> Option<(String, Vec<String>)> {
        let db = self.asn_db()?;
        let idx = db.asn_index.get_or_init(|| build_asn_index(&db.reader));
        idx.get(asn).map(|(n, p)| (n.to_owned(), p.to_vec()))
    }

    /// Provider whose attribution must be shown with answers from the loaded databases.
    pub fn provider(&self) -> Provider {
        self.country_db()
            .or_else(|| self.asn_db())
            .map_or(Provider::Dbip, |d| d.info.provider)
    }

    /// Whether both databases are loaded.
    pub fn ready(&self) -> bool {
        self.country_db().is_some() && self.asn_db().is_some()
    }

    /// Loaded databases, download state, attribution.
    pub fn status(&self) -> GeoStatus {
        let dbs: Vec<DbInfo> = [self.country_db(), self.asn_db()]
            .into_iter()
            .flatten()
            .map(|d| d.info.clone())
            .collect();
        let provider = dbs.first().map_or(
            if key_present() {
                Provider::Geolite2
            } else {
                Provider::Dbip
            },
            |d| d.provider,
        );
        let (downloading, last_error) = self
            .task
            .lock()
            .map(|t| (t.running, t.last_error.clone()))
            .unwrap_or((false, None));
        GeoStatus {
            provider,
            databases: dbs,
            downloading,
            last_error,
            attribution: provider.attribution(),
            licence: provider.licence(),
            dir: self.dir.display().to_string(),
        }
    }

    /// Whether an update is due: a database is missing, DB-IP is not this month's, GeoLite2 is older than
    /// [`GEOLITE2_MAX_AGE`], or the key was added since the DB-IP files were installed.
    pub fn update_due(&self) -> bool {
        let this_month = month(Utc::now(), 0);
        let key = key_present();
        [self.country_db(), self.asn_db()].iter().any(|d| match d {
            None => true,
            Some(d) => match d.info.provider {
                Provider::Dbip => key || d.info.version != this_month,
                Provider::Geolite2 => d.info.build_epoch + GEOLITE2_MAX_AGE.as_secs() < now_secs(),
            },
        })
    }

    /// Start a background update when one is due; checks at most once per [`RETRY_AFTER`] per process, so the
    /// hot path costs one lock. Never blocks.
    pub fn ensure(self: &Arc<Self>) {
        {
            let Ok(mut t) = self.task.lock() else { return };
            if t.running || t.last_check.is_some_and(|a| a.elapsed() < RETRY_AFTER) {
                return;
            }
            t.last_check = Some(Instant::now());
        }
        if !self.update_due() {
            return;
        }
        {
            let Ok(mut t) = self.task.lock() else { return };
            if t.running {
                return;
            }
            t.running = true;
        }
        let me = self.clone();
        let spawned = std::thread::Builder::new()
            .name("netmon-geo-download".into())
            .spawn(move || {
                let result = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|e| e.to_string())
                    .map(|rt| rt.block_on(me.update_inner(false)));
                me.finish(match result {
                    Ok(r) => r.iter().find_map(|u| u.error.clone()),
                    Err(e) => Some(e),
                });
            });
        if let Err(e) = spawned {
            self.finish(Some(e.to_string()));
        }
    }

    fn finish(&self, error: Option<String>) {
        if let Ok(mut t) = self.task.lock() {
            t.running = false;
            t.last_error = error;
        }
        self.task_done.notify_all();
    }

    /// Wait up to `timeout` for a running download to finish; returns [`Geo::ready`].
    pub fn wait_ready(&self, timeout: Duration) -> bool {
        let until = Instant::now() + timeout;
        if let Ok(mut t) = self.task.lock() {
            while t.running {
                let now = Instant::now();
                if now >= until {
                    break;
                }
                match self.task_done.wait_timeout(t, until - now) {
                    Ok((g, _)) => t = g,
                    Err(_) => break,
                }
            }
        }
        self.ready()
    }

    /// Download and install what is due now (`force`: both editions regardless of age). Waits for a running
    /// background download first instead of racing it.
    pub async fn update(self: &Arc<Self>, force: bool) -> Vec<GeoUpdate> {
        loop {
            {
                let Ok(mut t) = self.task.lock() else {
                    return Vec::new();
                };
                if !t.running {
                    t.running = true;
                    t.last_check = Some(Instant::now());
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        let r = self.update_inner(force).await;
        self.finish(r.iter().find_map(|u| u.error.clone()));
        r
    }

    async fn update_inner(&self, force: bool) -> Vec<GeoUpdate> {
        if let Err(e) = std::fs::create_dir_all(&self.dir) {
            return Edition::ALL
                .iter()
                .map(|e2| GeoUpdate {
                    edition: *e2,
                    provider: Provider::Dbip,
                    status: "error".into(),
                    version: None,
                    error: Some(format!("create {}: {e}", self.dir.display())),
                })
                .collect();
        }
        let _ = std::fs::write(self.dir.join(ATTRIBUTION_FILE), ATTRIBUTION_TEXT);
        let client = super::http_client();
        let key = super::vault_secret(GEOLITE2_KEY_SECRET);
        let mut out = Vec::new();
        for e in Edition::ALL {
            let mut r = match &key {
                Some(k) => self.update_geolite2(&client, e, k, force).await,
                None => self.update_dbip(&client, e, force).await,
            };
            if key.is_some() && r.error.is_some() {
                // GeoLite2 failed (bad key, quota): keep country/ASN working with DB-IP.
                let fallback = self.update_dbip(&client, e, force).await;
                let gl_err = r.error.take();
                r = fallback;
                r.error = match (gl_err, r.error.take()) {
                    (Some(g), None) => Some(format!("GeoLite2: {g}; using DB-IP")),
                    (Some(g), Some(d)) => Some(format!("GeoLite2: {g}; DB-IP: {d}")),
                    (None, d) => d,
                };
            }
            out.push(r);
        }
        self.reload();
        let _ = self.loaded.set(());
        out
    }

    async fn update_dbip(&self, client: &reqwest::Client, e: Edition, force: bool) -> GeoUpdate {
        let now = Utc::now();
        let have: Vec<String> = installed(&self.dir, Provider::Dbip, e)
            .iter()
            .filter_map(|p| {
                p.file_name()?
                    .to_str()?
                    .strip_prefix(Provider::Dbip.prefix(e))?
                    .strip_suffix(".mmdb")
                    .map(str::to_owned)
            })
            .collect();
        let mut last_err = None;
        for back in 0..2 {
            let ym = month(now, back);
            if !force && have.contains(&ym) {
                return GeoUpdate {
                    edition: e,
                    provider: Provider::Dbip,
                    status: "current".into(),
                    version: Some(ym),
                    error: None,
                };
            }
            match super::download(client, &dbip_url(e, &ym), MAX_DOWNLOAD).await {
                Ok(None) => continue, // not published yet: try last month
                Ok(Some(gz)) => match self.install_gz(Provider::Dbip, e, &ym, &gz) {
                    Ok(()) => {
                        return GeoUpdate {
                            edition: e,
                            provider: Provider::Dbip,
                            status: "installed".into(),
                            version: Some(ym),
                            error: None,
                        };
                    }
                    Err(err) => last_err = Some(err),
                },
                Err(err) => {
                    last_err = Some(err);
                    break;
                }
            }
        }
        let error = last_err.unwrap_or_else(|| "no DB-IP release for this or last month".into());
        GeoUpdate {
            edition: e,
            provider: Provider::Dbip,
            status: "error".into(),
            version: None,
            error: Some(error),
        }
    }

    async fn update_geolite2(
        &self,
        client: &reqwest::Client,
        e: Edition,
        key: &str,
        force: bool,
    ) -> GeoUpdate {
        let fresh = installed(&self.dir, Provider::Geolite2, e)
            .first()
            .and_then(|p| open_db(p, e, Provider::Geolite2).ok());
        if !force
            && let Some(db) =
                fresh.filter(|d| d.info.build_epoch + GEOLITE2_MAX_AGE.as_secs() >= now_secs())
        {
            return GeoUpdate {
                edition: e,
                provider: Provider::Geolite2,
                status: "current".into(),
                version: Some(db.info.version),
                error: None,
            };
        }
        let result = async {
            let tgz = super::download(client, &geolite2_url(e, key), MAX_DOWNLOAD)
                .await?
                .ok_or_else(|| "MaxMind answered 404 (check the licence key)".to_owned())?;
            let mmdb = untar_mmdb(&gunzip(&tgz)?)?;
            let epoch = validate(&mmdb, e)?;
            let day = Utc
                .timestamp_opt(epoch as i64, 0)
                .single()
                .unwrap_or_else(Utc::now)
                .format("%Y-%m-%d")
                .to_string();
            self.install(Provider::Geolite2, e, &day, &mmdb)?;
            Ok::<_, String>(day)
        }
        .await;
        match result {
            Ok(v) => GeoUpdate {
                edition: e,
                provider: Provider::Geolite2,
                status: "installed".into(),
                version: Some(v),
                error: None,
            },
            Err(err) => GeoUpdate {
                edition: e,
                provider: Provider::Geolite2,
                status: "error".into(),
                version: None,
                error: Some(err),
            },
        }
    }

    /// Validate and install a gzip-compressed database as version `version`.
    pub fn install_gz(
        &self,
        provider: Provider,
        e: Edition,
        version: &str,
        gz: &[u8],
    ) -> Result<(), String> {
        let bytes = gunzip(gz)?;
        validate(&bytes, e)?;
        self.install(provider, e, version, &bytes)
    }

    /// Atomically install validated `bytes` as `<prefix><version>.mmdb`, then prune old versions.
    fn install(
        &self,
        provider: Provider,
        e: Edition,
        version: &str,
        bytes: &[u8],
    ) -> Result<(), String> {
        use std::io::Write;
        std::fs::create_dir_all(&self.dir).map_err(|err| err.to_string())?;
        let name = format!("{}{version}.mmdb", provider.prefix(e));
        let part = self.dir.join(format!(".{name}.part"));
        let write = || -> std::io::Result<()> {
            let mut f = std::fs::File::create(&part)?;
            f.write_all(bytes)?;
            f.sync_all()?;
            std::fs::rename(&part, self.dir.join(&name))
        };
        if let Err(err) = write() {
            let _ = std::fs::remove_file(&part);
            return Err(format!("install {name}: {err}"));
        }
        for old in installed(&self.dir, provider, e)
            .into_iter()
            .skip(provider.keep())
        {
            // On Windows a mapped file cannot be removed; it goes on the next prune.
            let _ = std::fs::remove_file(old);
        }
        Ok(())
    }
}

fn country_of<S: AsRef<[u8]>>(reader: &Reader<S>, ip: IpAddr) -> Option<String> {
    const PATH: [PathElement<'static>; 2] =
        [PathElement::Key("country"), PathElement::Key("iso_code")];
    let r = reader.lookup(ip).ok()?;
    r.decode_path::<&str>(&PATH)
        .ok()
        .flatten()
        .map(str::to_owned)
}

fn build_asn_index<S: AsRef<[u8]>>(reader: &Reader<S>) -> AsnIndex {
    let mut by_asn: HashMap<u32, (String, Vec<String>)> = HashMap::new();
    let Ok(it) = reader.networks(Default::default()) else {
        return AsnIndex::default();
    };
    for r in it.flatten() {
        let (Ok(net), Ok(Some(rec))) = (r.network(), r.decode::<maxminddb::geoip2::Asn>()) else {
            continue;
        };
        let Some(n) = rec.autonomous_system_number else {
            continue;
        };
        let e = by_asn.entry(n).or_insert_with(|| {
            (
                rec.autonomous_system_organization
                    .unwrap_or_default()
                    .to_owned(),
                Vec::new(),
            )
        });
        if e.1.len() < MAX_PREFIXES_PER_AS {
            e.1.push(net.to_string());
        }
    }
    AsnIndex { by_asn }
}

#[cfg(test)]
mod tests {
    use super::super::testdb;
    use super::*;

    fn geo_with(dir: &Path, ym: &str) -> Arc<Geo> {
        let g = Arc::new(Geo::new(dir.join("geo")));
        let epoch = now_secs() - 86_400;
        g.install_gz(
            Provider::Dbip,
            Edition::Country,
            ym,
            &testdb::gzip(&testdb::country_db(epoch)),
        )
        .unwrap();
        g.install_gz(
            Provider::Dbip,
            Edition::Asn,
            ym,
            &testdb::gzip(&testdb::asn_db(epoch)),
        )
        .unwrap();
        g.reload();
        g
    }

    #[test]
    fn months_roll_over_years() {
        let jan = Utc.with_ymd_and_hms(2027, 1, 3, 0, 0, 0).unwrap();
        assert_eq!(month(jan, 0), "2027-01");
        assert_eq!(month(jan, 1), "2026-12");
        assert_eq!(month(jan, 13), "2025-12");
        assert_eq!(
            dbip_url(Edition::Asn, "2026-12"),
            "https://download.db-ip.com/free/dbip-asn-lite-2026-12.mmdb.gz"
        );
    }

    #[test]
    fn lookups_answer_country_and_as_from_installed_databases() {
        let dir = tempfile::tempdir().unwrap();
        let g = geo_with(dir.path(), &month(Utc::now(), 0));
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        assert_eq!(
            g.lookup(ip("1.1.1.1")),
            GeoAnswer {
                country: Some("AU".into()),
                asn: Some(13335),
                as_name: Some("Cloudflare, Inc.".into())
            }
        );
        assert_eq!(g.country(ip("8.8.8.8")).as_deref(), Some("US"));
        assert_eq!(g.lookup(ip("2606:4700::1111")).asn, Some(13335));
        assert_eq!(
            g.lookup(ip("81.2.69.160")),
            GeoAnswer {
                country: Some("GB".into()),
                asn: None,
                as_name: None
            }
        );
        assert_eq!(g.lookup(ip("9.9.9.9")), GeoAnswer::default());
        let (name, prefixes) = g.asn_info(13335).unwrap();
        assert_eq!(name, "Cloudflare, Inc.");
        assert_eq!(
            prefixes,
            vec!["1.1.1.0/24".to_owned(), "2606:4700::/32".to_owned()]
        );
        assert!(g.asn_info(64_512).is_none());
        let st = g.status();
        assert_eq!(st.provider, Provider::Dbip);
        assert_eq!(st.attribution, "IP geolocation by DB-IP.com");
        assert_eq!(st.databases.len(), 2);
        assert!(!g.update_due(), "this month's databases are current");
        assert!(
            std::fs::read_dir(g.dir())
                .unwrap()
                .flatten()
                .all(|e| !e.file_name().to_string_lossy().ends_with(".part"))
        );
    }

    #[test]
    fn no_database_answers_none_and_is_due() {
        let dir = tempfile::tempdir().unwrap();
        let g = Geo::new(dir.path().join("geo"));
        assert_eq!(g.lookup("1.1.1.1".parse().unwrap()), GeoAnswer::default());
        assert!(g.update_due());
        assert!(!g.ready());
    }

    #[test]
    fn last_months_database_is_due_and_two_versions_are_kept() {
        let dir = tempfile::tempdir().unwrap();
        let g = geo_with(dir.path(), "2026-10");
        assert!(g.update_due());
        let epoch = now_secs() - 3600;
        for ym in ["2026-11", "2026-12"] {
            g.install_gz(
                Provider::Dbip,
                Edition::Country,
                ym,
                &testdb::gzip(&testdb::country_db(epoch)),
            )
            .unwrap();
        }
        let names: Vec<String> = installed(g.dir(), Provider::Dbip, Edition::Country)
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            names,
            [
                "dbip-country-lite-2026-12.mmdb",
                "dbip-country-lite-2026-11.mmdb"
            ]
        );
        g.reload();
        assert_eq!(g.status().databases[0].version, "2026-12");
    }

    #[test]
    fn invalid_downloads_are_rejected_and_not_installed() {
        let dir = tempfile::tempdir().unwrap();
        let g = Geo::new(dir.path().join("geo"));
        let now = now_secs();
        let err = g
            .install_gz(
                Provider::Dbip,
                Edition::Country,
                "2026-12",
                b"<html>not found</html>",
            )
            .unwrap_err();
        assert!(err.starts_with("gzip"), "{err}");
        let err = g
            .install_gz(
                Provider::Dbip,
                Edition::Country,
                "2026-12",
                &testdb::gzip(b"garbage"),
            )
            .unwrap_err();
        assert!(err.contains("not a MaxMind DB"), "{err}");
        let err = g
            .install_gz(
                Provider::Dbip,
                Edition::Country,
                "2026-12",
                &testdb::gzip(&testdb::asn_db(now)),
            )
            .unwrap_err();
        assert!(err.contains("not a country database"), "{err}");
        let err = g
            .install_gz(
                Provider::Dbip,
                Edition::Country,
                "2026-12",
                &testdb::gzip(&testdb::country_db(now - 500 * 86_400)),
            )
            .unwrap_err();
        assert!(err.contains("implausible build time"), "{err}");
        assert!(installed(g.dir(), Provider::Dbip, Edition::Country).is_empty());
    }

    #[test]
    fn geolite2_tarball_member_is_found() {
        let db = testdb::country_db(now_secs());
        let mut tar = Vec::new();
        let header = |name: &str, size: usize, kind: u8| {
            let mut h = vec![0u8; 512];
            h[..name.len()].copy_from_slice(name.as_bytes());
            let s = format!("{size:011o}\0");
            h[124..136].copy_from_slice(s.as_bytes());
            h[156] = kind;
            h
        };
        tar.extend(header("GeoLite2-Country_20261216/", 0, b'5'));
        tar.extend(header("GeoLite2-Country_20261216/COPYRIGHT.txt", 3, b'0'));
        tar.extend(b"abc");
        tar.extend(vec![0u8; 509]);
        tar.extend(header(
            "GeoLite2-Country_20261216/GeoLite2-Country.mmdb",
            db.len(),
            b'0',
        ));
        tar.extend(&db);
        tar.extend(vec![0u8; 1024]);
        assert_eq!(untar_mmdb(&tar).unwrap(), db);
        assert!(untar_mmdb(&tar[..512 * 3]).is_err());
    }

    /// `cargo test -p netmon --release -- --ignored bench_country_lookups --nocapture` with the real DB-IP
    /// country database at `$NETMON_BENCH_DB` (default `/tmp/netmon-bench/dbip-country-lite.mmdb`).
    #[test]
    #[ignore = "needs the real DB-IP country database in /tmp"]
    fn bench_country_lookups() {
        let path = std::env::var("NETMON_BENCH_DB")
            .unwrap_or_else(|_| "/tmp/netmon-bench/dbip-country-lite.mmdb".into());
        // SAFETY: the benchmark file is not modified while mapped.
        let reader = unsafe { Reader::open_mmap(&path) }.expect("open the benchmark database");
        let n = 2_000_000u32;
        let mut x = 0x9e37_79b9u32;
        let ips: Vec<IpAddr> = (0..n)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                IpAddr::from(x.to_be_bytes())
            })
            .collect();
        let t = Instant::now();
        let found = ips
            .iter()
            .filter(|ip| country_of(&reader, **ip).is_some())
            .count();
        let secs = t.elapsed().as_secs_f64();
        let rate = f64::from(n) / secs;
        println!("{n} lookups in {secs:.3} s = {rate:.0} lookups/s ({found} with a country)");
        assert!(rate >= 1_000_000.0, "{rate:.0} lookups/s");
    }
}
