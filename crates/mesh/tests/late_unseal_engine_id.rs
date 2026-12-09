//! End-to-end test that [`mesh::tell_secrets_engine`] waits across a sealed boot and
//! `mark_plugins_started`, then delivers `SetEngine` once the vault unseals.

#![cfg(not(target_os = "ios"))]

use std::time::Duration;

use mesh::EngineId;
use runtime::{Plugin as _, Runtime};
use secrets::{ListRequests, Request, SecretRequestField, SecretsPlugin, Zeroizing};

#[tokio::test]
async fn tell_secrets_engine_delivers_engine_id_after_late_unseal() {
    const PW: &str = "correct-horse-battery-staple";
    let dir = tempfile::tempdir().unwrap();
    secrets::envelope::init_password(dir.path(), PW).unwrap();

    let rt = Runtime::new(Default::default(), dir.path().to_path_buf());
    Box::new(SecretsPlugin).start(&rt).await.unwrap();
    let teller = tokio::spawn(mesh::tell_secrets_engine(
        rt.clone(),
        EngineId("engine-late-unseal".into()),
    ));
    rt.mark_plugins_started();

    let gate = secrets::seal::installed().expect("SecretsPlugin must install seal gate");
    assert!(gate.is_sealed());
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert!(
        !teller.is_finished(),
        "tell_secrets_engine must wait for late unseal instead of exiting at mark_plugins_started"
    );

    gate.unseal_password(Zeroizing::new(PW.into()))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), teller)
        .await
        .expect("tell_secrets_engine should finish after unseal")
        .unwrap();

    let actor = secrets::actor_when_open(&rt)
        .await
        .expect("SecretsActor should be registered");
    let asker = actor.clone();
    tokio::spawn(async move {
        let _ = asker
            .ask(Request {
                session: runtime::SessionId::new(),
                title: None,
                fields: vec![SecretRequestField {
                    name: "TOKEN".into(),
                    label: "a token".into(),
                    masked: true,
                    current: None,
                    note: None,
                }],
                id: None,
                expires: None,
            })
            .await;
    });

    let row = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let rows = actor
                .ask(ListRequests {
                    unanswered_only: true,
                })
                .await
                .unwrap();
            if let Some(r) = rows.into_iter().next() {
                return r;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("secret request row should appear");

    assert_eq!(row.engine, "engine-late-unseal");
    rt.shutdown.cancel();
}
