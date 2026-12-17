//! 245: Shipped built-in tool profiles (const table, immutable at runtime).
//!
//! Built for any user install (no machine-specific names or third-party skill repos).
//! Every built-in carries [`crate::profiles::BASE_TOOLS`] automatically. Harness/setup
//! tools (`setup`) are `Off` unless explicitly included (only `everything`).
//!
//! User-copy semantics:
//! - Editing a built-in via `put_profile` writes `<data_dir>/profiles/<name>.yaml`,
//!   creating a user copy that shadows the shipped definition without ever mutating it.
//! - Duplicating a built-in via `put_profile` under a new name creates a separate user
//!   profile and leaves the shipped definition untouched.
//! - Deleting a user copy via `delete_profile` removes `<data_dir>/profiles/<name>.yaml`,
//!   immediately restoring visibility of the shipped built-in. Deleting an unedited
//!   built-in (no user copy on disk) is refused.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::builtins::CATEGORIES;
use crate::profiles::{GroupState, Profile, normalize_profile};

/// Origin of an effective profile returned by `profiles_list`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ProfileSource {
    /// Unmodified shipped built-in profile.
    Builtin,
    /// User-created profile, or a user-edited copy shadowing a shipped built-in.
    User,
    /// Profile created by accepting a plugin or MCP `suggested_profile` offer.
    Offer,
}

/// One profile entry together with its built-in and source metadata.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListedProfile {
    /// Effective normalized profile (user copy on disk if present, else shipped built-in).
    pub profile: Profile,
    /// Whether `profile.name` is one of the shipped built-in profile ids.
    pub builtin: bool,
    /// Effective origin (`Builtin`, `User`, or `Offer`).
    pub source: ProfileSource,
}

/// Static definition of one shipped built-in profile.
#[derive(Clone, Copy, Debug)]
pub struct BuiltinProfileDef {
    /// Canonical profile slug (`[a-z0-9][a-z0-9_-]*`).
    pub name: &'static str,
    /// One-line human-readable description.
    pub description: &'static str,
    /// Explicit group states (`(group_id, GroupState)`). Unlisted groups default to `Off`.
    /// When `all_groups` is true, every canonical group in [`CATEGORIES`] is `Included`.
    pub groups: &'static [(&'static str, GroupState)],
    /// Include every canonical group in [`CATEGORIES`] as `Included` (used by `everything`).
    pub all_groups: bool,
    /// Bundled skill names (or `"*"` for all skills).
    pub skills: &'static [&'static str],
    /// Allowed MCP server ids (empty = none by default; `"*"` = all).
    pub mcp: &'static [&'static str],
    /// Optional single tools explicitly included beyond groups and [`crate::profiles::BASE_TOOLS`].
    pub tools: &'static [&'static str],
}

impl BuiltinProfileDef {
    /// Materialize this shipped definition as a normalized [`Profile`].
    #[must_use]
    pub fn to_profile(&self) -> Profile {
        let mut groups: BTreeMap<String, GroupState> = BTreeMap::new();
        if self.all_groups {
            for cat in CATEGORIES {
                groups.insert(cat.id.to_owned(), GroupState::Included);
            }
        }
        for &(id, state) in self.groups {
            groups.insert(id.to_owned(), state);
        }
        let raw = Profile {
            name: self.name.to_owned(),
            description: Some(self.description.to_owned()),
            groups,
            skills: self.skills.iter().map(|s| (*s).to_owned()).collect(),
            mcp: self.mcp.iter().map(|m| (*m).to_owned()).collect(),
            tools: self.tools.iter().map(|t| (*t).to_owned()).collect(),
        };
        normalize_profile(raw).expect("shipped built-in profile must normalize cleanly")
    }
}

/// Skill names shipped/bundled by the theuth binary (`first_run` + core plugins).
///
/// Built-in profiles may reference only skills in this list (or `"*"`), guaranteeing every
/// built-in resolves cleanly on any fresh user install without third-party skill repos.
pub const BUNDLED_SKILLS: &[&str] = &[
    "apps",
    "autoresearch",
    "board",
    "cells",
    "codeindex",
    "decide",
    "decks",
    "double",
    "dreaming",
    "environments",
    "forma",
    "harness",
    "loops",
    "native-apps",
    "notes",
    "pdf",
    "routines",
    "svg-craft",
    "visualize",
    "whiteboard",
];

/// The 15 shipped built-in profiles (immutable const table).
///
/// Group-name mappings applied against `crates/tools/src/builtins.rs`:
/// - `scrape` → `web` (`scrape_url`, `crawl`, `map_site` live in `web`)
/// - `documents/notebooks` → `documents` (`doc_*`, `notebook_*`, `source_*`, `nb_search`, `insight_*`)
/// - `python` → base floor (`BASE_TOOLS`, always included)
/// - `briefs` → `meetings` (`brief_*` live in `meetings`)
/// - `roster/profiles` → `roster` (agent roster tools; profiles are RPC-managed)
/// - `message_user` → `interaction` (`interaction` contains only `message_user` + base `ask_user`)
pub const BUILTIN_PROFILES: &[BuiltinProfileDef] = &[
    BuiltinProfileDef {
        name: "coding",
        description: "Software development: files, shell, and code index, with sandbox and browser on request.",
        groups: &[
            ("files", GroupState::Included),
            ("shell", GroupState::Included),
            ("code", GroupState::Included),
            ("sandbox", GroupState::OnRequest),
            ("browser", GroupState::OnRequest),
        ],
        all_groups: false,
        skills: &[],
        mcp: &[],
        tools: &[],
    },
    BuiltinProfileDef {
        name: "testing",
        description: "QA and verification: files, shell, code index, browser, computer use, and sandboxes; setup, roster, and plugins off.",
        groups: &[
            ("files", GroupState::Included),
            ("shell", GroupState::Included),
            ("code", GroupState::Included),
            ("browser", GroupState::Included),
            ("computer", GroupState::Included),
            ("sandbox", GroupState::Included),
        ],
        all_groups: false,
        skills: &[],
        mcp: &[],
        tools: &[],
    },
    BuiltinProfileDef {
        name: "research",
        description: "Web search, scraping, browser automation, knowledge base, and documents/notebooks.",
        groups: &[
            ("web", GroupState::Included),
            ("browser", GroupState::Included),
            ("knowledge", GroupState::Included),
            ("documents", GroupState::Included),
        ],
        all_groups: false,
        skills: &[],
        mcp: &[],
        tools: &[],
    },
    BuiltinProfileDef {
        name: "writing",
        description: "Drafting and editing documents with visual previews and knowledge base access.",
        groups: &[
            ("documents", GroupState::Included),
            ("display", GroupState::Included),
            ("knowledge", GroupState::Included),
        ],
        all_groups: false,
        skills: &[],
        mcp: &[],
        tools: &[],
    },
    BuiltinProfileDef {
        name: "docs-and-slides",
        description: "Documents, collaborative decks, whiteboards, and visual previews.",
        groups: &[
            ("documents", GroupState::Included),
            ("decks", GroupState::Included),
            ("whiteboards", GroupState::Included),
            ("display", GroupState::Included),
        ],
        all_groups: false,
        skills: &["board", "decks", "notes", "pdf"],
        mcp: &[],
        tools: &[],
    },
    BuiltinProfileDef {
        name: "3d-modeling",
        description: "Parametric 3D modeling, SVG/image helpers, file I/O, and visual previews.",
        groups: &[
            ("3d", GroupState::Included),
            ("file-formats", GroupState::Included),
            ("svg-image", GroupState::Included),
            ("files", GroupState::Included),
            ("display", GroupState::Included),
        ],
        all_groups: false,
        skills: &["forma"],
        mcp: &[],
        tools: &[],
    },
    BuiltinProfileDef {
        name: "media-and-design",
        description: "SVG and image creation, media cards, interactive apps, and visual previews.",
        groups: &[
            ("svg-image", GroupState::Included),
            ("media", GroupState::Included),
            ("apps", GroupState::Included),
            ("display", GroupState::Included),
        ],
        all_groups: false,
        // Kept `svg-craft`; replaced unbundled UI/media skills with real bundled `apps` + `visualize`;
        // dropped unbundled third-party skills (`brandkit`, `device-frames`, `motion-film`,
        // `photographing-software`, `filming-software`, `imagegen-frontend-web`,
        // `imagegen-frontend-mobile`, `image-to-code`).
        skills: &["apps", "svg-craft", "visualize"],
        mcp: &[],
        tools: &[],
    },
    BuiltinProfileDef {
        name: "data-and-analysis",
        description: "Python runtime, bulk classification, autoresearch experiments, and files.",
        groups: &[
            ("decisions", GroupState::Included),
            ("autoresearch", GroupState::Included),
            ("files", GroupState::Included),
        ],
        all_groups: false,
        skills: &["autoresearch", "decide"],
        mcp: &[],
        tools: &[],
    },
    BuiltinProfileDef {
        name: "meetings",
        description: "Meeting transcripts, speaker profiles, briefs, and knowledge base access.",
        groups: &[
            ("meetings", GroupState::Included),
            ("knowledge", GroupState::Included),
        ],
        all_groups: false,
        skills: &[],
        mcp: &[],
        tools: &[],
    },
    BuiltinProfileDef {
        name: "computer-use",
        description: "Desktop automation (including AppleScript/Shortcuts) and web browser control.",
        groups: &[
            ("computer", GroupState::Included),
            ("browser", GroupState::Included),
        ],
        all_groups: false,
        skills: &["native-apps"],
        mcp: &[],
        tools: &[],
    },
    BuiltinProfileDef {
        name: "operations",
        description: "Shell, files, sandboxes, and scoped environments, with vault secrets on request and no MCP servers by default.",
        groups: &[
            ("shell", GroupState::Included),
            ("files", GroupState::Included),
            ("sandbox", GroupState::Included),
            ("environments", GroupState::Included),
            ("secrets", GroupState::OnRequest),
        ],
        all_groups: false,
        skills: &[],
        mcp: &[],
        tools: &[],
    },
    BuiltinProfileDef {
        name: "team-lead",
        description: "Coordinating tasks, subagents, peers, schedules, and agent roster.",
        groups: &[
            ("tasks", GroupState::Included),
            ("subagents", GroupState::Included),
            ("peers", GroupState::Included),
            ("schedules", GroupState::Included),
            ("roster", GroupState::Included),
        ],
        all_groups: false,
        skills: &["loops", "routines"],
        mcp: &[],
        tools: &[],
    },
    BuiltinProfileDef {
        name: "comms",
        description: "Messaging channels and direct user updates.",
        groups: &[
            ("channels", GroupState::Included),
            ("interaction", GroupState::Included),
        ],
        all_groups: false,
        skills: &[],
        mcp: &[],
        tools: &[],
    },
    BuiltinProfileDef {
        name: "minimal",
        description: "Base tool floor only (python, web search/read, load_skill, knowledge read, ask_user, show).",
        groups: &[],
        all_groups: false,
        skills: &[],
        mcp: &[],
        tools: &[],
    },
    BuiltinProfileDef {
        name: "everything",
        description: "Unrestricted access: every tool group, skill, and MCP server included.",
        groups: &[],
        all_groups: true,
        skills: &["*"],
        mcp: &["*"],
        tools: &[],
    },
];

/// Whether `name` matches one of the 15 shipped built-in profiles.
#[must_use]
pub fn is_builtin_profile(name: &str) -> bool {
    BUILTIN_PROFILES.iter().any(|b| b.name == name)
}

/// Return a fresh normalized copy of the shipped built-in profile `name`, if any.
///
/// Always reads from [`BUILTIN_PROFILES`] and is NEVER mutated by user edits.
#[must_use]
pub fn builtin_profile(name: &str) -> Option<Profile> {
    BUILTIN_PROFILES
        .iter()
        .find(|b| b.name == name)
        .map(BuiltinProfileDef::to_profile)
}

/// Return fresh normalized copies of all 15 shipped built-in profiles, sorted by name.
#[must_use]
pub fn builtin_profiles() -> Vec<Profile> {
    let mut out: Vec<Profile> = BUILTIN_PROFILES
        .iter()
        .map(BuiltinProfileDef::to_profile)
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;
    use crate::builtins;
    use crate::profiles::{BASE_TOOLS, resolve_profiles, validate_profile_name};

    #[test]
    fn all_builtins_resolve_with_known_groups_skills_and_tools() {
        assert_eq!(
            BUILTIN_PROFILES.len(),
            15,
            "expected exactly 15 shipped built-in profiles"
        );
        let bundled: BTreeSet<&str> = BUNDLED_SKILLS.iter().copied().collect();
        let mut seen_names: BTreeSet<&str> = BTreeSet::new();

        for def in BUILTIN_PROFILES {
            validate_profile_name(def.name)
                .unwrap_or_else(|e| panic!("invalid built-in name `{}`: {e}", def.name));
            assert!(
                seen_names.insert(def.name),
                "duplicate built-in name `{}`",
                def.name
            );
            assert!(
                !def.description.trim().is_empty(),
                "built-in `{}` must have a non-empty description",
                def.name
            );

            // Every group id must be a real canonical category in `builtins::CATEGORIES`.
            for &(group_id, _) in def.groups {
                assert!(
                    builtins::category(group_id).is_some(),
                    "built-in `{}` references unknown group `{group_id}`",
                    def.name
                );
            }

            // Every skill must be `*` or a real bundled skill that ships with theuth.
            for &skill in def.skills {
                assert!(
                    skill == "*" || bundled.contains(skill),
                    "built-in `{}` references unknown/unbundled skill `{skill}`",
                    def.name
                );
            }

            // Every explicit single tool must be a known native tool (in BASE_TOOLS or a
            // real non-fallback category in `builtins::CATEGORIES`).
            for &tool in def.tools {
                assert!(
                    BASE_TOOLS.contains(&tool) || builtins::category_of(tool) != builtins::OTHER,
                    "built-in `{}` references unknown single tool `{tool}`",
                    def.name
                );
            }

            // Every built-in must normalize and resolve cleanly into a SessionLoadout.
            let profile = def.to_profile();
            let loadout = resolve_profiles(std::slice::from_ref(&profile), &[], &[], 1_000)
                .unwrap_or_else(|e| panic!("built-in `{}` failed to resolve: {e}", def.name));

            // Base floor (including web search) is ALWAYS callable in every built-in.
            for base in BASE_TOOLS {
                assert!(
                    loadout.is_native_tool_callable(base),
                    "built-in `{}` missing base tool `{base}`",
                    def.name
                );
            }

            // Harness/setup tools are OFF unless explicitly named (only `everything`).
            if def.name != "everything" {
                assert_eq!(
                    loadout.effective_group_state("setup"),
                    GroupState::Off,
                    "built-in `{}` must keep `setup` off",
                    def.name
                );
            }
        }

        // Spot-check key owner rules on individual built-ins.
        let coding = resolve_profiles(&[builtin_profile("coding").unwrap()], &[], &[], 0).unwrap();
        assert_eq!(coding.effective_group_state("files"), GroupState::Included);
        assert_eq!(coding.effective_group_state("shell"), GroupState::Included);
        assert_eq!(coding.effective_group_state("code"), GroupState::Included);
        assert_eq!(
            coding.effective_group_state("sandbox"),
            GroupState::OnRequest
        );
        assert_eq!(
            coding.effective_group_state("browser"),
            GroupState::OnRequest
        );
        assert_eq!(coding.effective_group_state("setup"), GroupState::Off);

        let testing =
            resolve_profiles(&[builtin_profile("testing").unwrap()], &[], &[], 0).unwrap();
        for on in ["files", "shell", "code", "browser", "computer", "sandbox"] {
            assert_eq!(testing.effective_group_state(on), GroupState::Included);
        }
        for off in ["setup", "roster", "plugins"] {
            assert_eq!(testing.effective_group_state(off), GroupState::Off);
        }

        let ops = resolve_profiles(&[builtin_profile("operations").unwrap()], &[], &[], 0).unwrap();
        assert_eq!(ops.effective_group_state("secrets"), GroupState::OnRequest);
        assert!(!ops.all_mcp && ops.mcp_servers.is_empty());

        let comms = resolve_profiles(&[builtin_profile("comms").unwrap()], &[], &[], 0).unwrap();
        assert!(comms.is_native_tool_callable("message_user"));
        assert!(comms.is_native_tool_callable("slack_status"));

        let minimal =
            resolve_profiles(&[builtin_profile("minimal").unwrap()], &[], &[], 0).unwrap();
        for cat in CATEGORIES {
            assert_eq!(minimal.effective_group_state(cat.id), GroupState::Off);
        }
        assert!(minimal.is_native_tool_callable("search_web"));

        let everything =
            resolve_profiles(&[builtin_profile("everything").unwrap()], &[], &[], 0).unwrap();
        for cat in CATEGORIES {
            assert_eq!(
                everything.effective_group_state(cat.id),
                GroupState::Included
            );
        }
        assert!(everything.all_skills);
        assert!(everything.all_mcp);
    }
}
