//! End-to-end test of [`webprofile::WebProfilePlugin::start`] with a delayed vault unseal.
//!
//! Lives in its own integration-test binary so installing the process-global seal gate and
//! registering `WEBPROFILE_ACTOR` cannot collide with other tests.

use std::path::Path;
use std::time::Duration;

use runtime::{Plugin as _, Runtime};
use webprofile::{
    Cookie, CookieChange, Handle, ProfileError, ProfileMode, Push, WRITER_TILE, WebProfilePlugin,
};

struct NoTestKeychain;

impl secrets::envelope::Keychain for NoTestKeychain {
    fn read(&self, _: &Path) -> anyhow::Result<Option<[u8; 32]>> {
        Ok(None)
    }
    fn write(&self, _: &Path, _: &[u8; 32]) -> anyhow::Result<()> {
        anyhow::bail!("no keychain in tests")
    }
}

#[tokio::test]
async fn plugin_start_waits_for_delayed_unseal_then_opens() {
    const PW: &str = "correct-horse-battery-staple";
    let dir = tempfile::tempdir().unwrap();

    {
        let gate =
            secrets::seal::Gate::boot_with(dir.path(), secrets::KeyStore::File, &NoTestKeychain)
                .await
                .unwrap();
        gate.add_password(secrets::Zeroizing::new(PW.into()))
            .await
            .unwrap();
    }
    let gate = secrets::seal::Gate::boot_with(dir.path(), secrets::KeyStore::Auto, &NoTestKeychain)
        .await
        .unwrap();
    assert!(gate.is_sealed());
    secrets::seal::install(gate.clone());

    let rt = Runtime::new(Default::default(), dir.path().to_path_buf());
    Box::new(WebProfilePlugin).start(&rt).await.unwrap();
    rt.mark_plugins_started();

    let wp = Handle::lookup().expect("WebProfilePlugin must register WEBPROFILE_ACTOR");

    // Give the spawned startup task a moment to react to the sealed vault.
    tokio::time::sleep(Duration::from_millis(50)).await;
    match wp.status().await {
        Err(ProfileError::Unavailable(msg)) => {
            assert!(
                !msg.contains("secrets vault unavailable"),
                "sealed vault must not mark profile permanently off: {msg}"
            );
        }
        other => panic!("expected Unavailable while sealed, got {other:?}"),
    }

    // Late unseal: the plugin opens the profile without restart.
    gate.unseal_password(secrets::Zeroizing::new(PW.into()))
        .await
        .unwrap();

    let status = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match wp.status().await {
                Ok(s) => return s,
                Err(ProfileError::Unavailable(msg))
                    if msg.contains("secrets vault unavailable") =>
                {
                    panic!("webprofile stayed off after late unseal: {msg}");
                }
                Err(_) => tokio::time::sleep(Duration::from_millis(20)).await,
            }
        }
    })
    .await
    .expect("webprofile should open after late vault unseal");
    assert_eq!(status.profile, ProfileMode::Shared);

    let pushed = wp
        .push(Push {
            epoch: status.epoch,
            writer: format!("{WRITER_TILE}late-unseal"),
            basis_ms: None,
            changes: vec![CookieChange::Set {
                cookie: Cookie {
                    name: "auth".into(),
                    value: "late-unseal-token".into(),
                    domain: "example.org".into(),
                    host_only: true,
                    path: "/".into(),
                    expires: None,
                    secure: true,
                    http_only: true,
                    same_site: "Lax".into(),
                    partitioned: false,
                },
            }],
            storage: vec![],
        })
        .await
        .expect("push should succeed after late unseal");
    assert_eq!(pushed.sites, vec!["example.org".to_owned()]);

    rt.shutdown.cancel();
}
