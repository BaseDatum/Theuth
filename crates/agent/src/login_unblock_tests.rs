//! A provider sign-in never waits behind slow work: the `login` RPC returns its URL, with the
//! loopback callback bound, while the `Agents` mailbox is held by another handler, while the read
//! pool of `sessions.sqlite` is saturated, and when the tile host reads `oauth_in_tile` through the
//! `Agents` actor (as the engine's host did: from inside the actor's own `Login` handler that was a
//! self-`ask`, a permanent deadlock of the whole supervisor).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use kameo::actor::{ActorRef, Spawn as _};
use kameo::message::{Context, Message};
use runtime::Runtime;
use tokio::sync::oneshot;

use crate::login_tile_tests::{ONE_AT_A_TIME, idp, register};
use crate::rpc_settings::AgentSettingsApiServer as _;
use crate::{AGENT_ACTOR, Agents};

/// How long the `login` RPC may take, whatever the actor and the pool are doing.
const BOUND: Duration = Duration::from_secs(5);

/// The engine's tile host (`artifact::oauth_tile::Host`): `wanted` is its body,
/// [`crate::oauth_tile_wanted`] (before the fix: an `ask(DurableStore)` of the `Agents` actor,
/// then `oauth_in_tile` from the read pool). No client is connected (`emit` says so), and the
/// "system browser" only records the URL.
#[derive(Default)]
struct EngineHost {
    system_urls: Mutex<Vec<String>>,
}

#[async_trait::async_trait]
impl oauth::TileHost for EngineHost {
    async fn wanted(&self) -> bool {
        crate::oauth_tile_wanted().await
    }

    async fn emit(&self, _: &oauth::tile::FlowInfo, _: oauth::Phase, _: Option<&str>) -> bool {
        false
    }

    fn open_system(&self, url: &str) {
        self.system_urls.lock().unwrap().push(url.to_owned());
    }
}

/// Test-only: occupy the `Agents` mailbox until `release` fires (a slow `ListModels`, say).
struct Hold {
    started: oneshot::Sender<()>,
    release: oneshot::Receiver<()>,
}

impl Message<Hold> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: Hold, _: &mut Context<Self, ()>) {
        let _ = m.started.send(());
        let _ = m.release.await;
    }
}

/// What a test does to the engine while the sign-in starts.
enum Load {
    /// Nothing: only the host's read through the actor.
    None,
    /// Another handler holds the `Agents` mailbox.
    ActorHeld,
    /// Every connection of the read pool is checked out.
    PoolSaturated,
}

/// Start a sign-in of made-up provider `ns` through the `login` RPC under `load`; assert it
/// answers within [`BOUND`] with the authorize URL, that the loopback callback accepts a
/// connection, and that the URL opened in the (recorded) system browser.
fn login_under(ns: &'static str, load: Load) {
    crate::with_test_registry(async move {
        let _one = ONE_AT_A_TIME.lock().await;
        let host = Arc::new(EngineHost::default());
        oauth::set_host(Some(host.clone()));
        let origin = idp().await;
        register(ns, &origin);
        let scratch = crate::test_dir("login-unblock");
        let rt = Runtime::new(figment::Figment::new(), scratch.path().to_path_buf());
        let a = crate::supervisor::bare_agents(rt.clone(), None, false).await;
        let store = a.store.clone();
        let sign_ins = a.sign_ins();
        let agents: ActorRef<Agents> = Agents::spawn(a);
        // As the engine's `start` does: sign-ins reachable without the mailbox.
        sign_ins.with_agents(agents.clone()).install();
        if let Ok(Some(prev)) = ActorRef::<Agents>::lookup(AGENT_ACTOR) {
            prev.kill();
            prev.wait_for_shutdown().await;
        }
        kameo::registry::ACTOR_REGISTRY
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(AGENT_ACTOR);
        agents.register(AGENT_ACTOR).unwrap();

        let mut release = None;
        let mut held_conns = Vec::new();
        match load {
            Load::None => {}
            Load::ActorHeld => {
                let (started, started_rx) = oneshot::channel();
                let (release_tx, release_rx) = oneshot::channel();
                agents
                    .tell(Hold {
                        started,
                        release: release_rx,
                    })
                    .await
                    .unwrap();
                started_rx.await.unwrap();
                release = Some(release_tx);
            }
            Load::PoolSaturated => {
                for _ in 0..4 {
                    held_conns.push(store.pool().acquire().await.unwrap());
                }
            }
        }

        let server = rpc_core::Server::new(rt.clone());
        let t0 = std::time::Instant::now();
        let url = tokio::time::timeout(BOUND, server.login(ns.to_owned()))
            .await
            .unwrap_or_else(|_| panic!("`login` did not answer within {BOUND:?}"))
            .expect("sign-in starts");
        let took = t0.elapsed();
        assert!(url.starts_with(&format!("{origin}/authorize")), "{url}");
        let redirect = url::Url::parse(&url)
            .unwrap()
            .query_pairs()
            .find(|(k, _)| k == "redirect_uri")
            .map(|(_, v)| v.into_owned())
            .expect("redirect_uri");
        let port = url::Url::parse(&redirect).unwrap().port().expect("port");
        tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .expect("the loopback callback is bound when `login` answers");
        assert_eq!(
            *host.system_urls.lock().unwrap(),
            vec![url],
            "the URL opened in the system browser"
        );
        eprintln!("login answered in {took:?}");

        drop(release);
        drop(held_conns);
        crate::supervisor::SignIns::uninstall();
        oauth::set_host(None);
        agents.kill();
        agents.wait_for_shutdown().await;
        kameo::registry::ACTOR_REGISTRY
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(AGENT_ACTOR);
    });
}

#[test]
fn login_rpc_answers_while_the_agents_mailbox_is_held() {
    login_under("unblock-held", Load::ActorHeld);
}

#[test]
fn login_rpc_answers_when_the_tile_host_reads_through_the_agents_actor() {
    login_under("unblock-host", Load::None);
}

#[test]
fn login_rpc_answers_while_the_read_pool_is_saturated() {
    login_under("unblock-pool", Load::PoolSaturated);
}
