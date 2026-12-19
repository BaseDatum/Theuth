//! Shared Deck runtime UI types & stream frame helpers.
//!
//! Owned by lane `deck-runtime`.

#![allow(dead_code, unused_imports, unused_variables)]

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DeckRefreshInterval {
    #[default]
    Manual,
    Every1m,
    Every5m,
    Every15m,
    Every1h,
    Daily,
}
