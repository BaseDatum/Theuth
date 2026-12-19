//! All 14 unified Library sources (`components/library/sources/*`).
//!
//! - `sources-a`: artifacts, web_archives, knowledge, skills, notes, boards, helpers
//! - `sources-b`: whiteboards, decks, terminals, terminal_history, notebooks, asks, meetings, briefs
//!
//! INVARIANT: Secrets are intentionally NOT registered here.

// Owned by lane `library-sources-a`
pub mod artifacts;
pub mod boards;
pub mod helpers;
pub mod knowledge;
pub mod notes;
pub mod skills;
pub mod web_archives;

// Owned by lane `library-sources-b`
pub mod asks;
pub mod briefs;
pub mod decks;
pub mod meetings;
pub mod notebooks;
pub mod terminal_history;
pub mod terminals;
pub mod whiteboards;

use crate::library::sources_registry::LibrarySource;

/// Frozen ordered registry of all 14 sources matching `librarySources.ts` (`ALL_SOURCES`).
pub static ALL_SOURCES: &[&'static dyn LibrarySource] = &[
    &artifacts::SOURCE,
    &web_archives::SOURCE,
    &knowledge::SOURCE,
    &skills::SOURCE,
    &notes::SOURCE,
    &boards::SOURCE,
    &whiteboards::SOURCE,
    &decks::SOURCE,
    &terminals::SOURCE,
    &terminal_history::SOURCE,
    &notebooks::SOURCE,
    &asks::SOURCE,
    &meetings::SOURCE,
    &briefs::SOURCE,
];
