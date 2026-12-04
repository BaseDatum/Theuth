//! Election by stability (67 §4.3, §4.5): a pure function every engine runs
//! over the same inputs, so no message ever says "you are hub". [`Follower`]
//! is the other half: how a plugin tracks whether *this* engine holds the
//! lease (67 §4.4; roster, slack, signal, link each keep one).

use crate::types::{EngineClass, EngineId, HubPref, LeaseState};

/// Where this engine stands with the lease. Duties are on until the mesh
/// says otherwise: an engine without a mesh is its own hub.
#[derive(Clone, Debug)]
pub struct Follower {
    /// This engine's id, once the mesh answered `Status`.
    pub self_id: Option<String>,
    /// Whether the duties are on.
    pub holding: bool,
    /// The last lease seen: `Some(holder)` once one arrived.
    seen: Option<Option<String>>,
}

impl Default for Follower {
    fn default() -> Self {
        Self {
            self_id: None,
            holding: true,
            seen: None,
        }
    }
}

impl Follower {
    /// The engine id is known: re-evaluate the last lease seen.
    /// `Some(true)` = just gained, `Some(false)` = just lost, `None` = unchanged.
    pub fn set_self(&mut self, id: String) -> Option<bool> {
        self.self_id = Some(id);
        self.settle()
    }

    /// A lease event. `Some(true)` = just gained (holder is us), `Some(false)`
    /// = just lost (someone else or nobody holds), `None` = unchanged. Before
    /// `self_id` is known nothing changes: the lease is remembered and
    /// [`Self::set_self`] resolves it.
    pub fn observe(&mut self, lease: &LeaseState) -> Option<bool> {
        self.seen = Some(lease.holder.as_ref().map(|h| h.0.clone()));
        self.settle()
    }

    fn settle(&mut self) -> Option<bool> {
        let me = self.self_id.as_deref()?;
        let holder = self.seen.as_ref()?;
        let want = holder.as_deref() == Some(me);
        if want == self.holding {
            return None;
        }
        self.holding = want;
        Some(want)
    }
}

/// One connected, heartbeating engine (this one included) as the election sees it.
#[derive(Clone, Debug, PartialEq)]
pub struct Candidate {
    /// Endpoint id (the final tie-break, ascending).
    pub id: EngineId,
    /// `Prefer` first; `Never` is filtered out.
    pub hub_pref: HubPref,
    /// Peer-observed availability over 30 days, 0..=1.
    pub availability_30d: f32,
    /// Machine class; `Server` and `Container` rank equal and highest.
    pub class: EngineClass,
    /// Process start (ms); older = more uptime.
    pub uptime_since_ms: u64,
    /// Identity creation (ms); the probation clock.
    pub first_seen_ms: u64,
    /// Since when it has been continuously connected to this engine (ms); the
    /// handover-grace clock. For self: process start.
    pub connected_since_ms: u64,
}

/// Availability bucketed so noise does not flip elections: 3 = ≥ 99.9 %,
/// 2 = ≥ 99 %, 1 = ≥ 95 %, 0 = less.
pub fn bucket(availability: f32) -> u8 {
    if availability >= 0.999 {
        3
    } else if availability >= 0.99 {
        2
    } else if availability >= 0.95 {
        1
    } else {
        0
    }
}

/// `Server` = `Container` > `Desktop` > `Laptop` = `Vm` (79 decision 9).
pub fn class_rank(c: EngineClass) -> u8 {
    match c {
        EngineClass::Server | EngineClass::Container => 2,
        EngineClass::Desktop => 1,
        EngineClass::Laptop | EngineClass::Vm => 0,
    }
}

/// Sort key: larger is better except `id`, which breaks ties ascending.
fn key(
    c: &Candidate,
) -> (
    bool,
    u8,
    u8,
    std::cmp::Reverse<u64>,
    std::cmp::Reverse<String>,
) {
    (
        c.hub_pref == HubPref::Prefer,
        bucket(c.availability_30d),
        class_rank(c.class),
        std::cmp::Reverse(c.uptime_since_ms),
        std::cmp::Reverse(c.id.0.clone()),
    )
}

/// How long a `mesh_force_hub` directive remains active (ms).
pub const FORCE_WINDOW_MS: u64 = 120_000;

/// Replicated `mesh_meta["hub_force"]` directive: elect `target` immediately.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct HubForce {
    /// Engine id to promote immediately.
    pub target: EngineId,
    /// When the force was requested (ms since epoch).
    pub at_ms: u64,
}

/// Returns the forced candidate if `force` is currently active:
/// - within [`FORCE_WINDOW_MS`] (120 s) of `now_ms`,
/// - newer than the incumbent's lease start (`force.at_ms > incumbent_since_ms`) when an incumbent exists,
/// - `target` is connected (present in `candidates`) and not [`HubPref::Never`].
pub fn active_force<'a>(
    candidates: &'a [Candidate],
    incumbent: Option<&EngineId>,
    incumbent_since_ms: u64,
    now_ms: u64,
    force: Option<&HubForce>,
) -> Option<&'a Candidate> {
    let f = force?;
    if now_ms.saturating_sub(f.at_ms) >= FORCE_WINDOW_MS {
        return None;
    }
    if incumbent.is_some() && f.at_ms <= incumbent_since_ms {
        return None;
    }
    candidates
        .iter()
        .find(|c| c.id == f.target && c.hub_pref != HubPref::Never)
}

/// Who holds the lease. `incumbent` is the holder as this engine last
/// computed it (started at `incumbent_since_ms`). An active [`HubForce`]
/// (`now_ms - at_ms < 120 s`, `at_ms > incumbent_since_ms`, target connected
/// and not `Never`) wins immediately, bypassing probation, handover grace,
/// and any `Prefer` incumbent. Otherwise guards against flapping (67 §4.5): a
/// candidate first seen less than `probation_ms` ago cannot outrank the
/// incumbent, and a better candidate must have been connected for
/// `handover_ms` before the incumbent yields — except a `Prefer` challenger
/// over a non-`Prefer` incumbent, which takes the lease once proven: the
/// operator named it hub (a restarted preferred hub must not wait out the
/// grace behind a stand-in). `Prefer` vs `Prefer` keeps the grace. Both guards
/// apply only while the incumbent is itself still a candidate.
pub fn elect(
    candidates: &[Candidate],
    incumbent: Option<&EngineId>,
    incumbent_since_ms: u64,
    now_ms: u64,
    probation_ms: u64,
    handover_ms: u64,
    force: Option<&HubForce>,
) -> Option<EngineId> {
    if let Some(forced) = active_force(candidates, incumbent, incumbent_since_ms, now_ms, force) {
        return Some(forced.id.clone());
    }
    let mut ranked: Vec<&Candidate> = candidates
        .iter()
        .filter(|c| c.hub_pref != HubPref::Never)
        .collect();
    ranked.sort_by_key(|c| std::cmp::Reverse(key(c)));
    let incumbent = ranked.iter().find(|c| Some(&c.id) == incumbent).copied();
    let Some(inc) = incumbent else {
        return ranked.first().map(|c| c.id.clone());
    };
    let inc_prefers = inc.hub_pref == HubPref::Prefer;
    for c in &ranked {
        if c.id == inc.id {
            return Some(inc.id.clone());
        }
        let proven = now_ms.saturating_sub(c.first_seen_ms) >= probation_ms;
        let stable = (c.hub_pref == HubPref::Prefer && !inc_prefers)
            || now_ms.saturating_sub(c.connected_since_ms) >= handover_ms;
        if proven && stable {
            return Some(c.id.clone());
        }
    }
    Some(inc.id.clone())
}

/// 182 S9: the holder a just-(re)started engine follows instead of electing:
/// the longest-up connected claimer that has been up longer than this engine
/// (`started_ms`). A `Prefer` engine follows only a `Prefer` elder — it does
/// not defer to a stand-in hub it outranks.
pub fn restart_elder(
    candidates: &[Candidate],
    claimers: &[EngineId],
    self_pref: HubPref,
    started_ms: u64,
) -> Option<EngineId> {
    candidates
        .iter()
        .filter(|c| claimers.contains(&c.id) && c.uptime_since_ms < started_ms)
        .filter(|c| self_pref != HubPref::Prefer || c.hub_pref == HubPref::Prefer)
        .min_by_key(|c| (c.uptime_since_ms, c.id.0.clone()))
        .map(|c| c.id.clone())
}

/// 182 D5: [`elect`] when the lease may be held twice. `claimers` are the
/// connected peers whose last heartbeat said they hold the lease.
/// - An active [`HubForce`] always wins immediately (bypassing dual-holder,
///   claimer grace, probation, and handover).
/// - This engine holds it and so does a claimer (a first pairing, a
///   partition heal): no grace — the best of us by rank wins at once (every
///   side computes the same winner from the same rows); probation still
///   holds: a proven holder beats one first seen less than `probation_ms`
///   ago. While a claimer's `engine_stats` row has not replicated, the
///   lowest engine id among us wins.
/// - This engine holds nothing but a claimer does (it joined a mesh that has
///   a holder): the claimer is the incumbent, so the handover grace keeps it.
/// - The incumbent is a claimer whose row has not replicated yet: it stays.
#[allow(clippy::too_many_arguments)]
pub fn resolve(
    candidates: &[Candidate],
    incumbent: Option<&EngineId>,
    incumbent_since_ms: u64,
    self_id: &EngineId,
    claimers: &[EngineId],
    now_ms: u64,
    probation_ms: u64,
    handover_ms: u64,
    force: Option<&HubForce>,
) -> Option<EngineId> {
    if let Some(forced) = active_force(candidates, incumbent, incumbent_since_ms, now_ms, force) {
        return Some(forced.id.clone());
    }
    let known = |id: &EngineId| candidates.iter().any(|c| &c.id == id);
    match incumbent {
        Some(inc) if inc == self_id && !claimers.is_empty() => {
            let mut both: Vec<&EngineId> = claimers.iter().chain([self_id]).collect();
            if both.iter().all(|id| known(id)) {
                let mine: Vec<&Candidate> = candidates
                    .iter()
                    .filter(|c| both.contains(&&c.id))
                    .collect();
                let proven =
                    |c: &&Candidate| now_ms.saturating_sub(c.first_seen_ms) >= probation_ms;
                let pool: Vec<Candidate> = if mine.iter().any(proven) {
                    mine.into_iter().filter(proven).cloned().collect()
                } else {
                    mine.into_iter().cloned().collect()
                };
                return elect(&pool, None, 0, now_ms, probation_ms, handover_ms, None);
            }
            both.sort();
            both.first().map(|id| (*id).clone())
        }
        Some(inc) if !known(inc) && claimers.contains(inc) => Some(inc.clone()),
        None => match claimers.iter().min() {
            Some(c) if known(c) => elect(
                candidates,
                Some(c),
                incumbent_since_ms,
                now_ms,
                probation_ms,
                handover_ms,
                None,
            ),
            Some(c) => Some(c.clone()),
            None => elect(candidates, None, 0, now_ms, probation_ms, handover_ms, None),
        },
        _ => elect(
            candidates,
            incumbent,
            incumbent_since_ms,
            now_ms,
            probation_ms,
            handover_ms,
            None,
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOUR: u64 = 3_600_000;
    const NOW: u64 = 100 * 24 * HOUR;
    const PROBATION: u64 = 6 * HOUR;
    const HANDOVER: u64 = 10 * 60_000;

    fn cand(id: &str, class: EngineClass) -> Candidate {
        Candidate {
            id: EngineId(id.into()),
            hub_pref: HubPref::Eligible,
            availability_30d: 1.0,
            class,
            uptime_since_ms: NOW - 24 * HOUR,
            first_seen_ms: NOW - 30 * 24 * HOUR,
            connected_since_ms: NOW - 24 * HOUR,
        }
    }

    fn id(s: &str) -> Option<EngineId> {
        Some(EngineId(s.into()))
    }

    fn lease(holder: Option<&str>) -> LeaseState {
        LeaseState {
            holder: holder.map(|h| EngineId(h.to_owned())),
            since_ms: 0,
            reason: "test".into(),
        }
    }

    fn elect_plain(
        candidates: &[Candidate],
        incumbent: Option<&EngineId>,
        now_ms: u64,
        probation_ms: u64,
        handover_ms: u64,
    ) -> Option<EngineId> {
        elect(
            candidates,
            incumbent,
            0,
            now_ms,
            probation_ms,
            handover_ms,
            None,
        )
    }

    #[test]
    fn vm_ranks_with_laptop_and_never_above_it() {
        // Equal availability and uptime: the tie falls to the ascending id, so
        // put the vm first alphabetically — it still must not win by class.
        let laptop = cand("b-laptop", EngineClass::Laptop);
        let vm = cand("a-vm", EngineClass::Vm);
        assert_eq!(class_rank(vm.class), class_rank(laptop.class));
        assert_eq!(
            elect_plain(
                &[vm.clone(), laptop.clone()],
                None,
                NOW,
                PROBATION,
                HANDOVER
            ),
            id("a-vm"),
            "equal class: id tie-break only"
        );
        let mut older = laptop.clone();
        older.uptime_since_ms -= HOUR;
        assert_eq!(
            elect_plain(&[vm.clone(), older], None, NOW, PROBATION, HANDOVER),
            id("b-laptop"),
            "more uptime on the laptop wins; vm has no class edge"
        );
        assert_eq!(
            elect_plain(
                &[vm, cand("c-desktop", EngineClass::Desktop)],
                None,
                NOW,
                PROBATION,
                HANDOVER
            ),
            id("c-desktop")
        );
        let mut never = cand("a-never-vm", EngineClass::Vm);
        never.hub_pref = HubPref::Never;
        assert_eq!(
            elect_plain(&[never, laptop], None, NOW, PROBATION, HANDOVER),
            id("b-laptop"),
            "hub: never is filtered"
        );
    }

    #[test]
    fn follower_tracks_the_lease() {
        let mut f = Follower::default();
        assert!(f.holding, "duties on until the mesh says otherwise");
        assert_eq!(
            f.observe(&lease(Some("b"))),
            None,
            "unknown self: remembered, nothing moves"
        );
        assert!(f.holding);
        assert_eq!(
            f.set_self("a".into()),
            Some(false),
            "self known: someone else holds"
        );
        assert_eq!(f.observe(&lease(Some("a"))), Some(true));
        assert_eq!(
            f.observe(&lease(Some("a"))),
            None,
            "same holder again is no change"
        );
        assert_eq!(f.observe(&lease(Some("b"))), Some(false));
        assert_eq!(
            f.observe(&lease(None)),
            None,
            "nobody after someone else: still lost"
        );
        assert_eq!(f.observe(&lease(Some("a"))), Some(true));
    }

    #[test]
    fn set_self_without_a_lease_is_no_change() {
        let mut f = Follower::default();
        assert_eq!(f.set_self("a".into()), None);
        assert!(f.holding);
        assert_eq!(
            f.observe(&lease(None)),
            Some(false),
            "holder None is a loss"
        );
        assert_eq!(f.observe(&lease(None)), None);
    }

    #[test]
    fn server_beats_laptop_regardless_of_id() {
        let c = [
            cand("a-laptop", EngineClass::Laptop),
            cand("z-server", EngineClass::Server),
        ];
        assert_eq!(
            elect_plain(&c, None, NOW, PROBATION, HANDOVER),
            id("z-server")
        );
        let c = [
            cand("z-laptop", EngineClass::Laptop),
            cand("a-server", EngineClass::Server),
        ];
        assert_eq!(
            elect_plain(&c, None, NOW, PROBATION, HANDOVER),
            id("a-server")
        );
        // Container ranks as server; equal class → older uptime, then id.
        let mut older = cand("b", EngineClass::Container);
        older.uptime_since_ms -= HOUR;
        assert_eq!(
            elect_plain(
                &[cand("a", EngineClass::Server), older],
                None,
                NOW,
                PROBATION,
                HANDOVER
            ),
            id("b")
        );
        assert_eq!(
            elect_plain(
                &[
                    cand("b", EngineClass::Server),
                    cand("a", EngineClass::Server)
                ],
                None,
                NOW,
                PROBATION,
                HANDOVER
            ),
            id("a")
        );
    }

    #[test]
    fn prefer_beats_everything() {
        let mut laptop = cand("laptop", EngineClass::Laptop);
        laptop.hub_pref = HubPref::Prefer;
        laptop.availability_30d = 0.5;
        let c = [cand("server", EngineClass::Server), laptop];
        assert_eq!(
            elect_plain(&c, id("server").as_ref(), NOW, PROBATION, HANDOVER),
            id("laptop")
        );
        // Never is out even when alone.
        let mut never = cand("never", EngineClass::Server);
        never.hub_pref = HubPref::Never;
        assert_eq!(elect_plain(&[never], None, NOW, PROBATION, HANDOVER), None);
    }

    #[test]
    fn probation_blocks_a_newcomer() {
        let mut newcomer = cand("server", EngineClass::Server);
        newcomer.first_seen_ms = NOW - HOUR;
        let c = [cand("laptop", EngineClass::Laptop), newcomer.clone()];
        // With an incumbent the newcomer waits; without one it wins outright.
        assert_eq!(
            elect_plain(&c, id("laptop").as_ref(), NOW, PROBATION, HANDOVER),
            id("laptop")
        );
        assert_eq!(
            elect_plain(&c, None, NOW, PROBATION, HANDOVER),
            id("server")
        );
        // Probation over → takes it.
        assert_eq!(
            elect_plain(
                &c,
                id("laptop").as_ref(),
                NOW + PROBATION,
                PROBATION,
                HANDOVER
            ),
            id("server")
        );
    }

    #[test]
    fn grace_delays_handover() {
        let mut better = cand("server", EngineClass::Server);
        better.connected_since_ms = NOW - 60_000;
        let c = [cand("desktop", EngineClass::Desktop), better];
        assert_eq!(
            elect_plain(&c, id("desktop").as_ref(), NOW, PROBATION, HANDOVER),
            id("desktop")
        );
        assert_eq!(
            elect_plain(
                &c,
                id("desktop").as_ref(),
                NOW + HANDOVER,
                PROBATION,
                HANDOVER
            ),
            id("server")
        );
        // An incumbent that is gone (not a candidate) yields at once.
        assert_eq!(
            elect_plain(&c[1..], id("desktop").as_ref(), NOW, PROBATION, HANDOVER),
            id("server")
        );
    }

    #[test]
    fn lone_laptop_is_hub() {
        let mut lone = cand("laptop", EngineClass::Laptop);
        lone.availability_30d = 0.3;
        lone.first_seen_ms = NOW;
        assert_eq!(
            elect_plain(&[lone], None, NOW, PROBATION, HANDOVER),
            id("laptop")
        );
        assert_eq!(elect_plain(&[], None, NOW, PROBATION, HANDOVER), None);
    }

    #[test]
    fn buckets() {
        assert_eq!(bucket(1.0), 3);
        assert_eq!(bucket(0.995), 2);
        assert_eq!(bucket(0.96), 1);
        assert_eq!(bucket(0.9), 0);
    }

    /// 182 D5: two holders that meet (a first pairing, a partition heal)
    /// resolve at once by rank — both sides compute the same winner, no
    /// handover grace; before the peer's stats row replicated, by lowest id.
    /// An engine joining a mesh with a holder keeps that holder (grace).
    #[test]
    fn two_lease_holders_resolve_at_once_on_pairing() {
        let mut a = cand("a-laptop", EngineClass::Laptop);
        let mut b = cand("b-desktop", EngineClass::Desktop);
        // Just paired: connected a second ago, B first seen long ago (proven).
        a.connected_since_ms = NOW - 1_000;
        b.connected_since_ms = NOW - 1_000;
        let (ia, ib) = (a.id.clone(), b.id.clone());
        let both = [a.clone(), b.clone()];
        // `me` holds (or not: `inc`) and `claimer`'s heartbeat says it holds.
        let r = |cands: &[Candidate], inc: Option<&EngineId>, me: &EngineId, claimer: &EngineId| {
            resolve(
                cands,
                inc,
                0,
                me,
                std::slice::from_ref(claimer),
                NOW,
                PROBATION,
                HANDOVER,
                None,
            )
        };
        let (on_a, on_b) = (r(&both, Some(&ia), &ia, &ib), r(&both, Some(&ib), &ib, &ia));
        assert_eq!(
            on_a,
            id("b-desktop"),
            "the desktop outranks the laptop at once"
        );
        assert_eq!(on_a, on_b, "both sides pick the same holder");
        assert_eq!(
            elect_plain(&both, Some(&ia), NOW, PROBATION, HANDOVER),
            id("a-laptop"),
            "plain election would keep both incumbents for the handover grace"
        );
        // Probation still holds between two holders: a new server does not beat a proven laptop.
        let mut fresh = cand("c-server", EngineClass::Server);
        fresh.first_seen_ms = NOW - 1_000;
        let ic = fresh.id.clone();
        let pair = [a.clone(), fresh.clone()];
        assert_eq!(r(&pair, Some(&ic), &ic, &ia), id("a-laptop"));
        assert_eq!(r(&pair, Some(&ia), &ia, &ic), id("a-laptop"));
        // B's row not here yet: the lowest id among the holders, on both sides.
        assert_eq!(r(&[a.clone()], Some(&ia), &ia, &ib), id("a-laptop"));
        assert_eq!(r(&[b.clone()], Some(&ib), &ib, &ia), id("a-laptop"));
        // A holds alone; B joins holding nothing: A stays (the grace), though B ranks higher.
        assert_eq!(r(&both, None, &ib, &ia), id("a-laptop"));
        // B's incumbent is A, whose row has not replicated to B yet: still A.
        assert_eq!(r(&[b.clone()], Some(&ia), &ib, &ia), id("a-laptop"));
        // No claimers: plain election.
        assert_eq!(
            resolve(
                &both,
                Some(&ia),
                0,
                &ia,
                &[],
                NOW,
                PROBATION,
                HANDOVER,
                None
            ),
            elect_plain(&both, Some(&ia), NOW, PROBATION, HANDOVER)
        );
    }

    /// A `Prefer` challenger takes the lease from a non-`Prefer` incumbent
    /// as soon as it is proven — no handover grace.
    #[test]
    fn prefer_challenger_preempts_a_non_prefer_incumbent_at_once() {
        let p50 = cand("p50", EngineClass::Desktop);
        let mut hub = cand("hub", EngineClass::Desktop);
        hub.hub_pref = HubPref::Prefer;
        hub.connected_since_ms = NOW - 1_000;
        hub.uptime_since_ms = NOW - 1_000;
        let c = [p50.clone(), hub.clone()];
        assert_eq!(
            elect_plain(&c, id("p50").as_ref(), NOW, PROBATION, HANDOVER),
            id("hub")
        );
        // Probation still applies to a Prefer newcomer.
        let mut fresh = hub.clone();
        fresh.first_seen_ms = NOW - HOUR;
        assert_eq!(
            elect_plain(&[p50, fresh], id("p50").as_ref(), NOW, PROBATION, HANDOVER),
            id("p50")
        );
    }

    /// Two `Prefer` engines: the better one still waits out the grace.
    #[test]
    fn prefer_vs_prefer_keeps_the_grace() {
        let mut inc = cand("desktop", EngineClass::Desktop);
        inc.hub_pref = HubPref::Prefer;
        let mut better = cand("server", EngineClass::Server);
        better.hub_pref = HubPref::Prefer;
        better.connected_since_ms = NOW - 60_000;
        let c = [inc, better];
        assert_eq!(
            elect_plain(&c, id("desktop").as_ref(), NOW, PROBATION, HANDOVER),
            id("desktop")
        );
        assert_eq!(
            elect_plain(
                &c,
                id("desktop").as_ref(),
                NOW + HANDOVER,
                PROBATION,
                HANDOVER
            ),
            id("server")
        );
    }

    /// The incident: a restarted `Prefer` engine sees a long-up non-`Prefer`
    /// claimer. It must not follow it as an elder, and the election it runs
    /// instead (holding nothing, the claimer its incumbent) picks itself; the
    /// claimer's own election agrees. A non-`Prefer` restarter still follows,
    /// and a `Prefer` restarter still follows a `Prefer` elder.
    #[test]
    fn restarted_prefer_engine_does_not_follow_a_non_prefer_elder() {
        let p50 = cand("p50", EngineClass::Desktop);
        let started = NOW - 5_000;
        let mut hub = cand("hub", EngineClass::Desktop);
        hub.hub_pref = HubPref::Prefer;
        hub.uptime_since_ms = started;
        hub.connected_since_ms = started;
        let (ih, ip) = (hub.id.clone(), p50.id.clone());
        let c = [hub.clone(), p50.clone()];
        let claimers = std::slice::from_ref(&ip);
        assert_eq!(restart_elder(&c, claimers, HubPref::Prefer, started), None);
        assert_eq!(
            resolve(&c, None, 0, &ih, claimers, NOW, PROBATION, HANDOVER, None),
            id("hub"),
            "on the restarted hub"
        );
        assert_eq!(
            resolve(&c, Some(&ip), 0, &ip, &[], NOW, PROBATION, HANDOVER, None),
            id("hub"),
            "on p50"
        );
        assert_eq!(
            restart_elder(&c, claimers, HubPref::Eligible, started),
            id("p50")
        );
        let mut pref_elder = p50;
        pref_elder.hub_pref = HubPref::Prefer;
        assert_eq!(
            restart_elder(&[hub, pref_elder], claimers, HubPref::Prefer, started),
            id("p50")
        );
    }

    /// Active force wins immediately over a `Prefer` incumbent, even when the
    /// target is a lower-class newcomer inside both probation and handover grace.
    #[test]
    fn force_wins_immediately_over_prefer_incumbent() {
        let mut inc = cand("server", EngineClass::Server);
        inc.hub_pref = HubPref::Prefer;
        let mut target = cand("laptop", EngineClass::Laptop);
        target.hub_pref = HubPref::Eligible;
        target.first_seen_ms = NOW - 1_000; // in 6h probation
        target.connected_since_ms = NOW - 1_000; // in 10m handover
        let c = [inc.clone(), target.clone()];
        let force = HubForce {
            target: target.id.clone(),
            at_ms: NOW,
        };
        // Without force, incumbent stays.
        assert_eq!(
            elect(
                &c,
                Some(&inc.id),
                NOW - 60_000,
                NOW,
                PROBATION,
                HANDOVER,
                None
            ),
            id("server")
        );
        // With active force (at_ms > since_ms, within 120 s), target wins immediately.
        assert_eq!(
            elect(
                &c,
                Some(&inc.id),
                NOW - 60_000,
                NOW,
                PROBATION,
                HANDOVER,
                Some(&force)
            ),
            id("laptop")
        );
        // Also bypasses claimer / dual-holder logic in `resolve`.
        assert_eq!(
            resolve(
                &c,
                Some(&inc.id),
                NOW - 60_000,
                &inc.id,
                std::slice::from_ref(&inc.id),
                NOW,
                PROBATION,
                HANDOVER,
                Some(&force),
            ),
            id("laptop")
        );
        // Once incumbent changed at or after `force.at_ms`, the force stops firing.
        assert_eq!(
            elect(
                &c,
                Some(&inc.id),
                NOW,
                NOW + 1_000,
                PROBATION,
                HANDOVER,
                Some(&force)
            ),
            id("server"),
            "at_ms <= incumbent_since_ms does not re-fire"
        );
    }

    /// Expired force (>= 120 s) is ignored; normal election rules apply.
    #[test]
    fn expired_force_is_ignored() {
        let mut inc = cand("server", EngineClass::Server);
        inc.hub_pref = HubPref::Prefer;
        let target = cand("laptop", EngineClass::Laptop);
        let c = [inc.clone(), target.clone()];
        let force = HubForce {
            target: target.id.clone(),
            at_ms: NOW - FORCE_WINDOW_MS,
        };
        assert_eq!(
            elect(
                &c,
                Some(&inc.id),
                NOW - HOUR,
                NOW,
                PROBATION,
                HANDOVER,
                Some(&force)
            ),
            id("server"),
            "at exactly FORCE_WINDOW_MS the force has expired"
        );
        // 1 ms before expiry it is still active.
        let fresh = HubForce {
            target: target.id.clone(),
            at_ms: NOW - FORCE_WINDOW_MS + 1,
        };
        assert_eq!(
            elect(
                &c,
                Some(&inc.id),
                NOW - HOUR,
                NOW,
                PROBATION,
                HANDOVER,
                Some(&fresh)
            ),
            id("laptop")
        );
    }

    /// A `Never` target (or an offline/missing target) is refused even under an active force.
    #[test]
    fn force_refuses_never_and_offline_targets() {
        let inc = cand("server", EngineClass::Server);
        let mut never = cand("laptop", EngineClass::Laptop);
        never.hub_pref = HubPref::Never;
        let c = [inc.clone(), never.clone()];
        let force_never = HubForce {
            target: never.id.clone(),
            at_ms: NOW,
        };
        assert_eq!(
            elect(
                &c,
                Some(&inc.id),
                NOW - 60_000,
                NOW,
                PROBATION,
                HANDOVER,
                Some(&force_never)
            ),
            id("server"),
            "Never target refused"
        );
        // Even with no incumbent, a Never target cannot win.
        assert_eq!(
            elect(
                &[never],
                None,
                0,
                NOW,
                PROBATION,
                HANDOVER,
                Some(&force_never)
            ),
            None
        );
        // Disconnected target (absent from candidates) is ignored.
        let force_offline = HubForce {
            target: EngineId("offline-peer".into()),
            at_ms: NOW,
        };
        assert_eq!(
            elect(
                std::slice::from_ref(&inc),
                Some(&inc.id),
                NOW - 60_000,
                NOW,
                PROBATION,
                HANDOVER,
                Some(&force_offline)
            ),
            id("server")
        );
    }
}
