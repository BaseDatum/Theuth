//! Skills library source (`components/library/sources/skills.ts`).
//! Owned by lane `library-sources-a`.

use rune::Tx;
use serde_json::json;

use crate::app::State;
use crate::library::sources::helpers::{
    build_search_text, handle_common_row_action, handle_fetch_error, push_toast, remove_source_row,
    rpc_error_message, set_source_loading, set_source_rows, set_source_unavailable,
    source_capability_allowed,
};
use crate::library::sources_registry::{
    LibraryItemType, LibraryRow, LibrarySource, LibrarySubType, RowAction, RowStatusTone,
};
use crate::panes::{DragPayload, TileKind};
use crate::rpc::Requirements;
use crate::status::NoticeKind;
use crate::wire::methods::{ListSkills, RemoveSkill};
use crate::wire::types::SkillMeta;

const SOURCE_ID: &str = "skills";

const SKILLS_REQUIREMENTS: Requirements<'static> = Requirements {
    methods: &[
        "add_skill",
        "list_skills",
        "load_session",
        "load_skill",
        "remove_skill",
    ],
    topics: &["agent.events@1"],
    fields: &[],
};

/// Map one [`SkillMeta`] record into a normalized [`LibraryRow`].
pub fn skill_to_library_row(sk: &SkillMeta) -> LibraryRow {
    let origin_label = sk
        .repo
        .as_deref()
        .map(str::trim)
        .filter(|r| !r.is_empty())
        .unwrap_or("local");

    // Match the declared sub_types (`local`, `repo`, `always`) so sub-type chips & omnibox
    // tokens always filter accurately while `subtitle` preserves the exact repo name or `"local"`.
    let sub_type = if sk.always {
        "always"
    } else if sk.repo.as_deref().is_some_and(|r| !r.trim().is_empty()) {
        "repo"
    } else {
        "local"
    };

    let meta = {
        let d = sk.description.trim();
        if d.is_empty() {
            None
        } else {
            Some(d.to_string())
        }
    };
    let route_path = format!("/skills/{}", sk.name);
    let tile_props = json!({
        "skill": sk.name,
        "repo": sk.repo,
        "always": sk.always,
    });
    let search_text = build_search_text(&[
        Some(&sk.name),
        Some(origin_label),
        Some(sub_type),
        meta.as_deref(),
        Some(&sk.path),
        sk.always.then_some("always"),
    ]);

    LibraryRow {
        key: format!("skill:{}", sk.name),
        id: sk.name.clone(),
        item_type: LibraryItemType::Skill,
        sub_type: Some(sub_type.to_string()),
        title: sk.name.clone(),
        subtitle: Some(origin_label.to_string()),
        meta,
        project: None,
        updated_ms: 0,
        search_text,
        status_label: sk.always.then(|| "always".to_string()),
        status_tone: sk.always.then_some(RowStatusTone::Info),
        pinned: sk.always,
        route_path,
        tile_kind: Some(TileKind::Skill),
        tile_props: tile_props.clone(),
        drag_payload: Some(DragPayload::Tile {
            kind: TileKind::Skill,
            props: tile_props,
            key: Some(sk.name.clone()),
            title: sk.name.clone(),
        }),
        attach_ref: None,
        can_popout: false,
        can_delete: false,
        thumbnail_b64: None,
        site: None,
        extra_actions: Vec::new(),
    }
}

pub struct SkillsSource;
pub static SOURCE: SkillsSource = SkillsSource;

impl LibrarySource for SkillsSource {
    fn source_id(&self) -> &'static str {
        SOURCE_ID
    }
    fn item_type(&self) -> LibraryItemType {
        LibraryItemType::Skill
    }
    fn aliases(&self) -> &'static [&'static str] {
        &["skills"]
    }
    fn is_global(&self) -> bool {
        true
    }
    fn sub_types(&self) -> &'static [LibrarySubType] {
        &[
            LibrarySubType { value: "local", label: "Local" },
            LibrarySubType { value: "repo", label: "Repo" },
            LibrarySubType { value: "always", label: "Always" },
        ]
    }
    fn fetch(&self, s: &mut State) {
        if !source_capability_allowed(s, Some(&SKILLS_REQUIREMENTS), &["list_skills"]) {
            set_source_unavailable(s, SOURCE_ID);
            return;
        }
        // Instant revisit: seed from `s.library.skills` cache while the refresh RPC runs.
        let already_loaded = s
            .library
            .items
            .by_source
            .get(SOURCE_ID)
            .is_some_and(|e| e.loaded);
        if !already_loaded && s.library.skills.loaded && !s.library.skills.skills.is_empty() {
            let rows = s
                .library
                .skills
                .skills
                .iter()
                .map(skill_to_library_row)
                .collect();
            set_source_rows(s, SOURCE_ID, rows);
        }

        set_source_loading(s, SOURCE_ID);
        s.rpc.call::<ListSkills>((), move |s, res, _tx| match res {
            Ok(list) => {
                s.library.skills.skills = list.clone();
                s.library.skills.loaded = true;
                s.library.skills.loading = false;
                s.library.skills.error = None;
                let rows = list.iter().map(skill_to_library_row).collect();
                set_source_rows(s, SOURCE_ID, rows);
            }
            Err(err) => {
                handle_fetch_error(s, SOURCE_ID, &err);
            }
        });
    }
    fn execute_action(&self, s: &mut State, row: &LibraryRow, action: RowAction, tx: &mut Tx) {
        let Some(remaining) =
            handle_common_row_action(s, row, action, Some("Copied skill name"), tx)
        else {
            return;
        };
        if matches!(remaining, RowAction::Delete) {
            let name = row.id.clone();
            let title = row.title.clone();
            remove_source_row(s, SOURCE_ID, &row.key);
            s.library.skills.skills.retain(|sk| sk.name != name);
            s.rpc
                .call::<RemoveSkill>((name,), move |s, res, _tx| match res {
                    Ok(()) => {
                        push_toast(s, NoticeKind::Done, format!("Removed skill \"{title}\""));
                        SOURCE.fetch(s);
                    }
                    Err(err) => {
                        push_toast(
                            s,
                            NoticeKind::Error,
                            format!(
                                "Failed to remove skill \"{title}\": {}",
                                rpc_error_message(&err)
                            ),
                        );
                        SOURCE.fetch(s);
                    }
                });
        }
    }
}
