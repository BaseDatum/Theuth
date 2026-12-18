//! Without the replica plugin the roster starts local-only: its agents mirror is still written.

#![cfg(not(target_os = "ios"))]

use runtime::{Plugin as _, Runtime};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn roster_starts_local_only_without_the_replica_plugin() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("agents")).unwrap();
    std::fs::write(dir.path().join("agents").join("hans.md"), "Notes.\n").unwrap();
    let rt = Runtime::new(Default::default(), dir.path().to_path_buf());
    assert!(replica::actor().is_none());
    Box::new(roster::RosterPlugin).start(&rt).await.unwrap();
    let store = roster::store::Store::open(&dir.path().join(roster::DB))
        .await
        .unwrap();
    assert_eq!(store.agent_names().await.unwrap(), ["hans"]);
}
