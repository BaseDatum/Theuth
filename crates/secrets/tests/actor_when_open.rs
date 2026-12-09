//! End-to-end test of [`secrets::actor_when_open`] and [`secrets::wait_actor_from`] across a
//! sealed boot followed by `mark_plugins_started` and a delayed unseal.
//!
//! Lives in its own integration-test binary so `SecretsPlugin::start` (process-global seal gate
//! and `SECRETS_ACTOR`) cannot collide with other tests.

use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use runtime::{Plugin as _, Runtime};
use secrets::{ACTOR_WAIT_CAP, KeyStore, List, SecretsPlugin, Vault, VaultState, Zeroizing};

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
    let ready = Arc::new(tokio::sync::Notify::new());

    let (_tx, rx_unavail) = tokio::sync::watch::channel(VaultState::Unavailable);
    let res = tokio::time::timeout(
        Duration::from_secs(2),
        secrets::wait_actor_from(&rt, rx_unavail, || None, || None, &ready, ACTOR_WAIT_CAP),
    )
    .await
    .expect("unavailable vault must not hang");
    assert!(res.is_none());

    let (_tx2, rx_sealed) = tokio::sync::watch::channel(VaultState::Sealed);
    let rt2 = rt.clone();
    let ready2 = ready.clone();
    let task = tokio::spawn(async move {
        secrets::wait_actor_from(&rt2, rx_sealed, || None, || None, &ready2, ACTOR_WAIT_CAP).await
    });
    tokio::task::yield_now().await;
    assert!(!task.is_finished(), "must park while sealed");
    rt.shutdown.cancel();
    let res2 = tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .expect("shutdown must cancel wait_actor_from")
        .unwrap();
    assert!(res2.is_none());
}

#[tokio::test]
async fn wait_actor_from_returns_none_promptly_on_start_failure_after_unseal() {
    let dir = tempfile::tempdir().unwrap();
    let rt = Runtime::new(Default::default(), dir.path().to_path_buf());
    let vault = Arc::new(Vault::open(dir.path(), KeyStore::File).await.unwrap());

    let (tx, rx) = tokio::sync::watch::channel(VaultState::Sealed);
    let failed: Arc<OnceLock<String>> = Arc::new(OnceLock::new());
    let ready = Arc::new(tokio::sync::Notify::new());

    let rt_wait = rt.clone();
    let failed_check = failed.clone();
    let ready_wait = ready.clone();
    let waiter = tokio::spawn(async move {
        secrets::wait_actor_from(
            &rt_wait,
            rx,
            || None,
            move || failed_check.get().cloned(),
            &ready_wait,
            ACTOR_WAIT_CAP,
        )
        .await
    });

    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(!waiter.is_finished(), "must stay parked while sealed");

    tx.send_replace(VaultState::Unsealed(vault));
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(
        !waiter.is_finished(),
        "must wait for registration or failure after unseal"
    );

    let failed_at = Instant::now();
    let _ = failed.set("simulated finish_start failure".into());
    ready.notify_waiters();

    let res = tokio::time::timeout(Duration::from_secs(5), waiter)
        .await
        .expect("wait_actor_from must return promptly on recorded start failure")
        .unwrap();
    assert!(res.is_none());
    assert!(
        failed_at.elapsed() < Duration::from_secs(2),
        "must wake promptly on start failure instead of waiting for cap"
    );
}

#[tokio::test]
async fn wait_actor_from_returns_none_when_post_unseal_cap_elapses() {
    let dir = tempfile::tempdir().unwrap();
    let rt = Runtime::new(Default::default(), dir.path().to_path_buf());
    let vault = Arc::new(Vault::open(dir.path(), KeyStore::File).await.unwrap());

    let (tx, rx) = tokio::sync::watch::channel(VaultState::Sealed);
    let ready = Arc::new(tokio::sync::Notify::new());
    let cap = Duration::from_millis(200);

    let rt_wait = rt.clone();
    let ready_wait = ready.clone();
    let waiter = tokio::spawn(async move {
        secrets::wait_actor_from(&rt_wait, rx, || None, || None, &ready_wait, cap).await
    });

    // Cap applies only after unseal, never while sealed.
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert!(
        !waiter.is_finished(),
        "post-unseal cap must not expire while vault is still sealed"
    );

    let unsealed_at = Instant::now();
    tx.send_replace(VaultState::Unsealed(vault));

    let res = tokio::time::timeout(Duration::from_secs(5), waiter)
        .await
        .expect("wait_actor_from must return None once post-unseal cap elapses")
        .unwrap();
    assert!(res.is_none());
    assert!(
        unsealed_at.elapsed() >= Duration::from_millis(150)
            && unsealed_at.elapsed() < Duration::from_secs(2),
        "expected return near 200ms cap, elapsed {:?}",
        unsealed_at.elapsed()
    );
}
