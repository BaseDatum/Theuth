//! Typst Universe packages (`@preview/*`), offline-first (design doc 250 §1).
//!
//! Cache layout is typst-kit's: `<data_dir>/typst/packages/<namespace>/<name>/<version>/`. A cache
//! hit never touches the network; a miss in the `preview` namespace downloads the archive from
//! `packages.typst.org` once (when [`crate::Config::network`] allows) and unpacks it into the cache
//! atomically. Other namespaces are served from the cache directory only, so a user may drop a
//! local package there by hand.

use std::any::Any;
use std::io::{self, Read};
use std::path::PathBuf;
use std::sync::LazyLock;
use std::time::Duration;

use parking_lot::Mutex;
use typst::diag::{FileError, PackageError};
use typst::syntax::package::PackageSpec;
use typst_kit::downloader::Downloader;
use typst_kit::packages::{FsPackages, UniversePackages};

/// Largest package archive accepted.
const MAX_ARCHIVE: u64 = 64 * 1024 * 1024;

/// The package directory for `spec`, downloading it on a cache miss.
pub(crate) fn obtain(spec: &PackageSpec) -> Result<PathBuf, FileError> {
    let Some(cache_dir) = crate::config().package_dir() else {
        return Err(FileError::Package(PackageError::Other(Some(
            "packages are unavailable: the engine has no data directory".into(),
        ))));
    };
    let dir = cache_dir.join(format!("{}/{}/{}", spec.namespace, spec.name, spec.version));
    if dir.is_dir() {
        return Ok(dir);
    }
    if spec.namespace != UniversePackages::NAMESPACE {
        return Err(FileError::Package(PackageError::NotFound(spec.clone())));
    }
    if !crate::config().network {
        return Err(FileError::Package(PackageError::NetworkFailed(Some(
            format!("{spec} is not in the package cache and downloads are off").into(),
        ))));
    }
    // One download at a time: two documents importing the same new package fetch it once.
    let _guard = DOWNLOADING.lock();
    if dir.is_dir() {
        return Ok(dir);
    }
    let mut archive = UNIVERSE.package(spec).map_err(FileError::Package)?;
    FsPackages::new(&cache_dir)
        .store(spec, |tmp| {
            archive
                .unpack(tmp)
                .map_err(|e| PackageError::MalformedArchive(Some(e.to_string().into())))
        })
        .map_err(FileError::Package)?;
    tracing::info!(%spec, "typst package downloaded");
    if dir.is_dir() {
        Ok(dir)
    } else {
        Err(FileError::Package(PackageError::NotFound(spec.clone())))
    }
}

static DOWNLOADING: Mutex<()> = Mutex::new(());
static UNIVERSE: LazyLock<UniversePackages> = LazyLock::new(|| UniversePackages::new(Ureq::new()));

/// typst-kit's [`Downloader`] over ureq + rustls (no native-tls/openssl, builds for iOS).
struct Ureq(ureq::Agent);

impl Ureq {
    fn new() -> Self {
        let config = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(60)))
            .user_agent(format!("theuth-typeset/{}", platform::version::get()))
            .build();
        Self(config.into())
    }

    fn get(&self, url: &str) -> io::Result<ureq::Body> {
        match self.0.get(url).call() {
            Ok(resp) => Ok(resp.into_body()),
            Err(ureq::Error::StatusCode(404)) => Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("{url}: not found"),
            )),
            Err(e) => Err(io::Error::other(e)),
        }
    }
}

impl Downloader for Ureq {
    fn stream(&self, _key: &dyn Any, url: &str) -> io::Result<(Option<usize>, Box<dyn Read>)> {
        let body = self.get(url)?;
        let hint = body.content_length().and_then(|n| usize::try_from(n).ok());
        Ok((hint, Box::new(body.into_reader())))
    }

    fn download(&self, _key: &dyn Any, url: &str) -> io::Result<Vec<u8>> {
        self.get(url)?
            .with_config()
            .limit(MAX_ARCHIVE)
            .read_to_vec()
            .map_err(io::Error::other)
    }
}
