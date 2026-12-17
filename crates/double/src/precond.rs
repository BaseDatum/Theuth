//! Local preconditions (126 §8.2). All required for Tier B/C, re-checked every
//! 60 s while waiting and while running; Tier A ignores the window and the
//! power precondition (it is < 2 min of CPU) but still yields to a live meeting
//! / talk / dictation.
//!
//! Sensors come through [`Sensors`] so tests inject fakes; [`Live`] is the
//! real one: `platform::idle` / `platform::power` plus one status `ask` to the
//! meeting, talk and dictation actors (`meeting::MeetingStatus` →
//! `Status.state != Idle`; `talk::TalkStatus` → `TalkState.active.is_some()`;
//! `voice::dictation::DictationStatus` → `DictationState.active.is_some()`).
//!
//! Unknown is conservative where the stakes are the user's: an unknown idle
//! time counts as *not idle* and an unknown power source as *battery*, so an
//! engine on Linux/Windows (no probe yet) waits instead of training under the
//! user. Unknown thermal, load, disk and memory pass: they protect the
//! machine, and the kernel throttles on its own.

use std::path::PathBuf;

use chrono::{NaiveDateTime, NaiveTime};
use platform::power::{MemoryPressure, Power, Thermal};

use crate::config::Training;
use crate::types::Tier;

/// 1-minute load must stay under `cores / 2`.
pub const LOAD_CORES_DIV: f64 = 2.0;
/// Free disk required.
pub const MIN_FREE_DISK: u64 = 10 * 1024 * 1024 * 1024;

/// Which precondition fails.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Blocker {
    /// Outside `training.window`.
    Window,
    /// On battery (or unknown).
    Power,
    /// User active within `idle_min` (or unknown).
    Idle,
    /// A capture is live: `meeting` | `talk` | `dictation`.
    Live(&'static str),
    /// 1-minute load ≥ cores / 2.
    Load,
    /// Thermal state not nominal.
    Thermal,
    /// Free disk < 10 GB.
    Disk,
    /// Memory pressure not normal.
    Memory,
}

impl std::fmt::Display for Blocker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Window => f.write_str("outside the window"),
            Self::Power => f.write_str("on battery"),
            Self::Idle => f.write_str("user active"),
            Self::Live(what) => write!(f, "{what} live"),
            Self::Load => f.write_str("load high"),
            Self::Thermal => f.write_str("thermal"),
            Self::Disk => f.write_str("disk < 10 GB"),
            Self::Memory => f.write_str("memory pressure"),
        }
    }
}

/// What the preconditions read. Every method is a point reading.
#[async_trait::async_trait]
pub trait Sensors: Send + Sync {
    /// Local wall-clock date and time.
    fn now_local(&self) -> NaiveDateTime;
    /// Seconds since the last user input; `None` = unknown.
    fn idle_secs(&self) -> Option<f64>;
    /// Mains or battery.
    fn power(&self) -> Power;
    /// Thermal state.
    fn thermal(&self) -> Thermal;
    /// 1-minute load average.
    fn load1(&self) -> Option<f64>;
    /// Logical cores.
    fn cores(&self) -> usize;
    /// Free bytes under the data dir.
    fn free_disk(&self) -> Option<u64>;
    /// Memory pressure.
    fn memory(&self) -> MemoryPressure;
    /// The live capture, if one runs: `meeting` | `talk` | `dictation`.
    async fn live_capture(&self) -> Option<&'static str>;
}

/// `HH:MM-HH:MM`, wrapping past midnight when `end <= start`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Window {
    /// Start, inclusive.
    pub start: NaiveTime,
    /// End, exclusive.
    pub end: NaiveTime,
}

impl Window {
    /// Parse `training.window`; `None` on anything but `HH:MM-HH:MM`.
    pub fn parse(s: &str) -> Option<Self> {
        let (a, b) = s.trim().split_once('-')?;
        let t = |x: &str| NaiveTime::parse_from_str(x.trim(), "%H:%M").ok();
        Some(Self {
            start: t(a)?,
            end: t(b)?,
        })
    }

    /// Whether `t` is inside.
    pub fn contains(&self, t: NaiveTime) -> bool {
        if self.start < self.end {
            t >= self.start && t < self.end
        } else {
            t >= self.start || t < self.end
        }
    }

    /// The window's start on the night `t` belongs to, as minutes since midnight
    /// of a reference: identifies "tonight" for the run cap.
    pub fn night_of(&self, date: chrono::NaiveDate, t: NaiveTime) -> chrono::NaiveDate {
        if self.start >= self.end && t < self.end {
            date.pred_opt().unwrap_or(date)
        } else {
            date
        }
    }
}

/// The failing preconditions for `tier` under `cfg`; empty = go.
pub async fn check(tier: Tier, cfg: &Training, s: &dyn Sensors) -> Vec<Blocker> {
    let mut out = Vec::new();
    if let Some(what) = s.live_capture().await {
        out.push(Blocker::Live(what));
    }
    if tier == Tier::A {
        return out;
    }
    let window = Window::parse(&cfg.window).unwrap_or_else(|| {
        Window::parse(&Training::default().window).expect("default window parses")
    });
    if !window.contains(s.now_local().time()) {
        out.push(Blocker::Window);
    }
    if s.power() != Power::Ac {
        out.push(Blocker::Power);
    }
    if !s
        .idle_secs()
        .is_some_and(|i| i >= f64::from(cfg.idle_min) * 60.0)
    {
        out.push(Blocker::Idle);
    }
    if let Some(l) = s.load1()
        && l >= s.cores().max(1) as f64 / LOAD_CORES_DIV
    {
        out.push(Blocker::Load);
    }
    if !matches!(s.thermal(), Thermal::Nominal | Thermal::Unknown) {
        out.push(Blocker::Thermal);
    }
    if s.free_disk().is_some_and(|b| b < MIN_FREE_DISK) {
        out.push(Blocker::Disk);
    }
    if !matches!(s.memory(), MemoryPressure::Normal | MemoryPressure::Unknown) {
        out.push(Blocker::Memory);
    }
    out
}

/// The real sensors.
pub struct Live {
    /// Where free disk is measured.
    pub data_dir: PathBuf,
}

#[async_trait::async_trait]
impl Sensors for Live {
    fn now_local(&self) -> NaiveDateTime {
        chrono::Local::now().naive_local()
    }
    fn idle_secs(&self) -> Option<f64> {
        platform::idle::idle_secs()
    }
    fn power(&self) -> Power {
        platform::power::power()
    }
    fn thermal(&self) -> Thermal {
        platform::power::thermal()
    }
    fn load1(&self) -> Option<f64> {
        platform::power::load1()
    }
    fn cores(&self) -> usize {
        std::thread::available_parallelism().map_or(1, |n| n.get())
    }
    fn free_disk(&self) -> Option<u64> {
        platform::power::free_disk_bytes(&self.data_dir)
    }
    fn memory(&self) -> MemoryPressure {
        platform::power::memory_pressure()
    }
    async fn live_capture(&self) -> Option<&'static str> {
        use kameo::actor::ActorRef;
        #[cfg(feature = "meeting")]
        if let Ok(Some(m)) = ActorRef::<meeting::Meeting>::lookup(meeting::MEETING_ACTOR)
            && let Ok(s) = m.ask(meeting::MeetingStatus).await
            && s.state != meeting::MeetingState::Idle
        {
            return Some("meeting");
        }
        #[cfg(feature = "talk")]
        if let Ok(Some(t)) = ActorRef::<talk::Talk>::lookup(talk::TALK_ACTOR)
            && let Ok(s) = t.ask(talk::TalkStatus).await
            && s.active.is_some()
        {
            return Some("talk");
        }
        if let Ok(Some(d)) = ActorRef::<voice::Dictation>::lookup(voice::DICTATION_ACTOR)
            && let Ok(s) = d.ask(voice::DictationStatus).await
            && s.active.is_some()
        {
            return Some("dictation");
        }
        None
    }
}

#[cfg(test)]
pub(crate) mod fake {
    use super::*;
    use parking_lot::Mutex;

    /// 2026-10-07 at `h:m` local.
    pub fn at(h: u32, m: u32) -> NaiveDateTime {
        chrono::NaiveDate::from_ymd_opt(2026, 10, 7)
            .unwrap()
            .and_hms_opt(h, m, 0)
            .unwrap()
    }

    /// Every reading settable; green by default.
    #[derive(Debug)]
    pub struct Fake {
        pub now: Mutex<NaiveDateTime>,
        pub idle: Mutex<Option<f64>>,
        pub power: Mutex<Power>,
        pub thermal: Mutex<Thermal>,
        pub load: Mutex<Option<f64>>,
        pub cores: usize,
        pub disk: Mutex<Option<u64>>,
        pub memory: Mutex<MemoryPressure>,
        pub live: Mutex<Option<&'static str>>,
    }

    impl Fake {
        pub fn green() -> Self {
            Self {
                now: Mutex::new(at(3, 0)),
                idle: Mutex::new(Some(20.0 * 60.0)),
                power: Mutex::new(Power::Ac),
                thermal: Mutex::new(Thermal::Nominal),
                load: Mutex::new(Some(1.0)),
                cores: 8,
                disk: Mutex::new(Some(100 << 30)),
                memory: Mutex::new(MemoryPressure::Normal),
                live: Mutex::new(None),
            }
        }
    }

    #[async_trait::async_trait]
    impl Sensors for Fake {
        fn now_local(&self) -> NaiveDateTime {
            *self.now.lock()
        }
        fn idle_secs(&self) -> Option<f64> {
            *self.idle.lock()
        }
        fn power(&self) -> Power {
            *self.power.lock()
        }
        fn thermal(&self) -> Thermal {
            *self.thermal.lock()
        }
        fn load1(&self) -> Option<f64> {
            *self.load.lock()
        }
        fn cores(&self) -> usize {
            self.cores
        }
        fn free_disk(&self) -> Option<u64> {
            *self.disk.lock()
        }
        fn memory(&self) -> MemoryPressure {
            *self.memory.lock()
        }
        async fn live_capture(&self) -> Option<&'static str> {
            *self.live.lock()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fake::{Fake, at};
    use super::*;

    fn cfg() -> Training {
        Training::default()
    }

    #[tokio::test]
    async fn every_precondition_blocks_and_unblocks() {
        let s = Fake::green();
        assert!(check(Tier::B, &cfg(), &s).await.is_empty());

        *s.now.lock() = at(12, 0);
        assert_eq!(check(Tier::B, &cfg(), &s).await, vec![Blocker::Window]);
        *s.now.lock() = at(3, 0);

        *s.power.lock() = Power::Battery;
        assert_eq!(check(Tier::B, &cfg(), &s).await, vec![Blocker::Power]);
        *s.power.lock() = Power::Unknown;
        assert_eq!(check(Tier::B, &cfg(), &s).await, vec![Blocker::Power]);
        *s.power.lock() = Power::Ac;

        *s.idle.lock() = Some(14.0 * 60.0);
        assert_eq!(check(Tier::B, &cfg(), &s).await, vec![Blocker::Idle]);
        *s.idle.lock() = None;
        assert_eq!(check(Tier::B, &cfg(), &s).await, vec![Blocker::Idle]);
        *s.idle.lock() = Some(15.0 * 60.0);
        assert!(check(Tier::B, &cfg(), &s).await.is_empty());

        *s.live.lock() = Some("meeting");
        assert_eq!(
            check(Tier::B, &cfg(), &s).await,
            vec![Blocker::Live("meeting")]
        );
        *s.live.lock() = None;

        *s.load.lock() = Some(4.0); // cores 8 → limit 4
        assert_eq!(check(Tier::B, &cfg(), &s).await, vec![Blocker::Load]);
        *s.load.lock() = None;
        assert!(check(Tier::B, &cfg(), &s).await.is_empty());
        *s.load.lock() = Some(1.0);

        *s.thermal.lock() = Thermal::Fair;
        assert_eq!(check(Tier::B, &cfg(), &s).await, vec![Blocker::Thermal]);
        *s.thermal.lock() = Thermal::Unknown;
        assert!(check(Tier::B, &cfg(), &s).await.is_empty());
        *s.thermal.lock() = Thermal::Nominal;

        *s.disk.lock() = Some(9 << 30);
        assert_eq!(check(Tier::B, &cfg(), &s).await, vec![Blocker::Disk]);
        *s.disk.lock() = Some(100 << 30);

        *s.memory.lock() = MemoryPressure::Warn;
        assert_eq!(check(Tier::B, &cfg(), &s).await, vec![Blocker::Memory]);
        *s.memory.lock() = MemoryPressure::Normal;
        assert!(check(Tier::B, &cfg(), &s).await.is_empty());
    }

    #[tokio::test]
    async fn tier_a_only_yields_to_live_captures() {
        let s = Fake::green();
        *s.now.lock() = at(14, 0);
        *s.power.lock() = Power::Battery;
        *s.idle.lock() = Some(0.0);
        assert!(check(Tier::A, &cfg(), &s).await.is_empty());
        *s.live.lock() = Some("dictation");
        assert_eq!(
            check(Tier::A, &cfg(), &s).await,
            vec![Blocker::Live("dictation")]
        );
    }

    #[test]
    fn window_parses_and_wraps() {
        let w = Window::parse("02:00-06:00").unwrap();
        assert!(w.contains(NaiveTime::from_hms_opt(2, 0, 0).unwrap()));
        assert!(!w.contains(NaiveTime::from_hms_opt(6, 0, 0).unwrap()));
        let w = Window::parse("23:00-05:00").unwrap();
        assert!(w.contains(NaiveTime::from_hms_opt(23, 30, 0).unwrap()));
        assert!(w.contains(NaiveTime::from_hms_opt(1, 0, 0).unwrap()));
        assert!(!w.contains(NaiveTime::from_hms_opt(12, 0, 0).unwrap()));
        let d = chrono::NaiveDate::from_ymd_opt(2026, 10, 7).unwrap();
        assert_eq!(
            w.night_of(d, NaiveTime::from_hms_opt(1, 0, 0).unwrap()),
            d.pred_opt().unwrap()
        );
        assert_eq!(
            w.night_of(d, NaiveTime::from_hms_opt(23, 30, 0).unwrap()),
            d
        );
        assert!(Window::parse("2-6").is_none());
    }
}
