//! End-to-end test of [`secrets::actor_when_open`] and [`secrets::wait_actor_from`] across a
//! sealed boot followed by `mark_plugins_started` and a delayed unseal.
//!
//! Lives in its own integration-test binary so `SecretsPlugin::start` (process-global seal gate
//! and `SECRETS_ACTOR`) cannot collide with other tests.

use std::time::Duration;

use runtime::{Plugin as _, Runtime};
use secrets::{List, SecretsPlugin, VaultState, Zeroizing};

#[tokio::test]
async fn actor_when_open_survives_mark_plugins_started_and_late_unseal() {
    const PW: &str = "correct-horse-battery-staple";
    let dir = tempfile::tempdir().unwrap();
    secrets::envelope::init_password(dir.path(), PW).unwrap();

    let rt = Runtime::new(Default::default(), dir.path().to_path_buf());
    Box::new(SecretsPlugin).start(&rt).await.unwrap();
    rt.mark_plugins_started();

    assert!(
        secrets::actor().is_none(),
        "SecretsActor must not exist while vault is sealed"
    );
    let gate = secrets::seal::installed().expect("SecretsPlugin must install seal gate");
    assert!(gate.is_sealed());

    let rt_wait = rt.clone();
    let waiter = tokio::spawn(async move { secrets::actor_when_open(&rt_wait).await });
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        !waiter.is_finished(),
        "actor_when_open must stay parked while sealed even after mark_plugins_started"
    );

    gate.unseal_password(Zeroizing::new(PW.into()))
        .await
        .unwrap();

    let actor = tokio::time::timeout(Duration::from_secs(5), waiter)
        .await
        .expect("actor_when_open should resolve after unseal")
        .unwrap()
        .expect("actor_when_open should return SecretsActor");
    let list = actor
        .ask(List)
        .await
        .expect("SecretsActor should answer List");
    assert!(list.secrets.is_empty());

    rt.shutdown.cancel();
}

#[tokio::test]
async fn wait_actor_from_returns_none_on_unavailable_and_shutdown() {
    let dir = tempfile::tempdir().unwrap();
    let rt = Runtime::new(Default::default(), dir.path().to_path_buf());

    let (_tx, rx_unavail) = tokio::sync::watch::channel(VaultState::Unavailable);
    let res = tokio::time::timeout(
        Duration::from_secs(2),
        secrets::wait_actor_from(&rt, rx_unavail, || None),
    )
    .await
    .expect("unavailable vault must not hang");
    assert!(res.is_none());

    let (_tx2, rx_sealed) = tokio::sync::watch::channel(VaultState::Sealed);
    let rt2 = rt.clone();
    let task =
        tokio::spawn(async move { secrets::wait_actor_from(&rt2, rx_sealed, || None).await });
    tokio::task::yield_now().await;
    assert!(!task.is_finished(), "must park while sealed");
    rt.shutdown.cancel();
    let res2 = tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .expect("shutdown must cancel wait_actor_from")
        .unwrap();
    assert!(res2.is_none());
}
