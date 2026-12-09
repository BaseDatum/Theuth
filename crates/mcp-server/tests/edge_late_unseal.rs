//! End-to-end test that [`mcp_server::edge::boot`] scrubs a stale edge token once a
//! vault that started sealed is unsealed later.

use std::path::Path;
use std::time::Duration;

use mcp_server::edge::EDGE_TOKEN_SECRET;
use runtime::Runtime;
use secrets::Zeroizing;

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
async fn edge_boot_scrubs_stale_token_after_late_unseal() {
    const PW: &str = "correct-horse-battery-staple";
    let dir = tempfile::tempdir().unwrap();

    // Seed a stale local edge token in a password-sealed vault.
    {
        let gate =
            secrets::seal::Gate::boot_with(dir.path(), secrets::KeyStore::File, &NoTestKeychain)
                .await
                .unwrap();
        gate.require()
            .unwrap()
            .set_local_secret(EDGE_TOKEN_SECRET, b"thmcp_stale_token_from_previous_run")
            .await
            .unwrap();
        gate.add_password(Zeroizing::new(PW.into())).await.unwrap();
    }

    let gate = secrets::seal::Gate::boot_with(dir.path(), secrets::KeyStore::Auto, &NoTestKeychain)
        .await
        .unwrap();
    assert!(gate.is_sealed());
    secrets::seal::install(gate.clone());

    let rt = Runtime::new(Default::default(), dir.path().to_path_buf());
    mcp_server::edge::boot(&rt);
    rt.mark_plugins_started();

    // Give boot's spawned task a moment to park on the sealed vault.
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(gate.is_sealed());

    // Unseal: the boot cleanup task must wake and delete the stale edge token.
    gate.unseal_password(Zeroizing::new(PW.into()))
        .await
        .unwrap();
    let vault = gate.require().unwrap();

    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if vault
                .local_secret(EDGE_TOKEN_SECRET)
                .await
                .unwrap()
                .is_none()
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("stale edge token should be scrubbed after late vault unseal");

    rt.shutdown.cancel();
}
