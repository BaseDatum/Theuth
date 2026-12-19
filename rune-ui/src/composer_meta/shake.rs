//! Port of `crates/desktop/ui/src/components/chat/shake.ts`.
//!
//! Pure model for the Shake Context picker (`ContextPicker.tsx`): target keys, `remove_with`
//! closure & owner subsumption, categories, groups, token sums, `/shake` word preselection,
//! and review summary lines.

use std::collections::{BTreeSet, HashMap, VecDeque};

use rune::Color;

use crate::theme::Tok;
use crate::wire::types::{
    AgentContextTarget, AgentContextTargetInput, ContextItem, ContextKind, ContextOwner,
};

/// `/shake <word>` (197 §7): literal categories, not a selector language.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ShakeWord {
    Images,
    Documents,
    Surfaces,
    Tools,
    Notes,
    Agents,
    Messages,
    Summary,
}

impl ShakeWord {
    pub const fn empty_message(self) -> &'static str {
        match self {
            Self::Images => "No images in current context",
            Self::Documents => "No documents in current context",
            Self::Surfaces => "No surfaces or diagrams in current context",
            Self::Tools => "No tool exchanges in current context",
            Self::Notes => "No harness notes in current context",
            Self::Agents => "No agent messages in current context",
            Self::Messages => "No messages in current context",
            Self::Summary => "No summary in current context",
        }
    }
}

fn owner_key(owner: &ContextOwner) -> String {
    match owner {
        ContextOwner::Message { seq } => format!("m{seq}"),
        ContextOwner::Head { epoch } => format!("h{epoch}"),
    }
}

/// Convert an output `AgentContextTarget` into the input enum expected by `methods::RemoveContext`.
pub fn to_input_target(t: &AgentContextTarget) -> AgentContextTargetInput {
    match t {
        AgentContextTarget::Message { seq } => AgentContextTargetInput::Message { seq: *seq },
        AgentContextTarget::Head { epoch } => AgentContextTargetInput::Head { epoch: *epoch },
        AgentContextTarget::Binary { owner, part, image } => AgentContextTargetInput::Binary {
            owner: owner.clone(),
            part: *part,
            image: *image,
        },
        AgentContextTarget::Fence { owner, part, index } => AgentContextTargetInput::Fence {
            owner: owner.clone(),
            part: *part,
            index: *index,
        },
        AgentContextTarget::Source { owner, part } => AgentContextTargetInput::Source {
            owner: owner.clone(),
            part: *part,
        },
    }
}

/// Stable identity of a target; `part`/`image`/`index` address original stored arrays.
pub fn target_key(t: &AgentContextTarget) -> String {
    match t {
        AgentContextTarget::Message { seq } => format!("m{seq}"),
        AgentContextTarget::Head { epoch } => format!("h{epoch}"),
        AgentContextTarget::Binary { owner, part, image } => match image {
            Some(img) => format!("{}/{part}.{img}", owner_key(owner)),
            None => format!("{}/{part}", owner_key(owner)),
        },
        AgentContextTarget::Fence { owner, part, index } => {
            format!("{}#f{part}.{index}", owner_key(owner))
        }
        AgentContextTarget::Source { owner, part } => format!("{}#s{part}", owner_key(owner)),
    }
}

fn target_owner_key(t: &AgentContextTarget) -> Option<String> {
    match t {
        AgentContextTarget::Binary { owner, .. }
        | AgentContextTarget::Fence { owner, .. }
        | AgentContextTarget::Source { owner, .. } => Some(owner_key(owner)),
        AgentContextTarget::Message { .. } | AgentContextTarget::Head { .. } => None,
    }
}

/// The exact set `remove_context` receives: selected targets plus their `remove_with` closure
/// (iterated until stable), deduped; a whole message or head subsumes its own binaries, fences
/// and sources.
pub fn expand(
    items: &[ContextItem],
    selected: &BTreeSet<String>,
) -> (Vec<AgentContextTarget>, Vec<ContextItem>) {
    let by_key: HashMap<String, &ContextItem> = items
        .iter()
        .map(|i| (target_key(&i.target), i))
        .collect();
    let mut set_order: Vec<String> = Vec::new();
    let mut set_map: HashMap<String, AgentContextTarget> = HashMap::new();
    let mut companions: Vec<ContextItem> = Vec::new();
    let mut queue: VecDeque<String> = selected.iter().cloned().collect();

    while let Some(k) = queue.pop_front() {
        if set_map.contains_key(&k) {
            continue;
        }
        let Some(&item) = by_key.get(&k) else {
            continue;
        };
        set_order.push(k.clone());
        set_map.insert(k.clone(), item.target.clone());
        if !selected.contains(&k) {
            companions.push(item.clone());
        }
        for rw in &item.remove_with {
            queue.push_back(target_key(rw));
        }
    }

    let targets: Vec<AgentContextTarget> = set_order
        .into_iter()
        .filter_map(|k| set_map.get(&k).cloned())
        .filter(|t| {
            target_owner_key(t)
                .as_ref()
                .is_none_or(|ok| !set_map.contains_key(ok))
        })
        .collect();
    (targets, companions)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Section {
    Output,
    Conversation,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SwatchToken {
    Chart1,
    Chart2,
    Chart3,
    Chart4,
    Chart5,
    Chart6,
    FgPrimary,
    FgTertiary,
}

impl SwatchToken {
    pub fn resolve(self, t: &Tok) -> Color {
        match self {
            Self::Chart1 => t.chart_1,
            Self::Chart2 => t.chart_2,
            Self::Chart3 => t.chart_3,
            Self::Chart4 => t.chart_4,
            Self::Chart5 => t.chart_5,
            Self::Chart6 => t.chart_6,
            Self::FgPrimary => t.fg_primary,
            Self::FgTertiary => t.fg_tertiary,
        }
    }
}

pub const TOOL_GROUPS: usize = 6;

#[derive(Clone, Debug)]
pub struct Group {
    pub id: String,
    pub name: String,
    pub noun: String,
    pub items: Vec<ContextItem>,
    pub keys: Vec<String>,
    pub tokens: u64,
}

#[derive(Clone, Debug)]
pub struct Category {
    pub kind: ContextKind,
    pub kind_key: &'static str,
    pub section: Section,
    pub name: &'static str,
    pub color: SwatchToken,
    pub groups: Vec<Group>,
    pub keys: Vec<String>,
    pub tokens: u64,
    pub count: usize,
}

struct CatSpec {
    kind: ContextKind,
    kind_key: &'static str,
    section: Section,
    name: &'static str,
    color: SwatchToken,
}

const CAT_SPECS: &[CatSpec] = &[
    CatSpec { kind: ContextKind::Image, kind_key: "image", section: Section::Output, name: "Images", color: SwatchToken::Chart1 },
    CatSpec { kind: ContextKind::Surface, kind_key: "surface", section: Section::Output, name: "Surfaces & diagrams", color: SwatchToken::Chart2 },
    CatSpec { kind: ContextKind::Tool, kind_key: "tool", section: Section::Output, name: "Tool output", color: SwatchToken::Chart3 },
    CatSpec { kind: ContextKind::Note, kind_key: "note", section: Section::Output, name: "Harness notes", color: SwatchToken::Chart4 },
    CatSpec { kind: ContextKind::Peer, kind_key: "peer", section: Section::Output, name: "Agent messages", color: SwatchToken::Chart5 },
    CatSpec { kind: ContextKind::Document, kind_key: "document", section: Section::Output, name: "Documents", color: SwatchToken::Chart6 },
    CatSpec { kind: ContextKind::User, kind_key: "user", section: Section::Conversation, name: "Your messages", color: SwatchToken::FgPrimary },
    CatSpec { kind: ContextKind::Assistant, kind_key: "assistant", section: Section::Conversation, name: "My replies", color: SwatchToken::FgPrimary },
    CatSpec { kind: ContextKind::Message, kind_key: "message", section: Section::Conversation, name: "Message", color: SwatchToken::FgPrimary },
    CatSpec { kind: ContextKind::Summary, kind_key: "summary", section: Section::Conversation, name: "Summary", color: SwatchToken::FgPrimary },
];

fn named_groups(kind: &ContextKind) -> &'static [(&'static str, &'static str, &'static str)] {
    match kind {
        ContextKind::Image => &[
            ("screenshot", "screenshot", "screenshots"),
            ("attachment", "attachment", "attachments"),
            ("tool", "from tools", "from tools"),
            ("summary", "summary image", "summary images"),
        ],
        ContextKind::Surface => &[
            ("diagram", "diagram in a reply", "diagrams in replies"),
            ("page", "page", "pages"),
            ("app", "app", "apps"),
            ("file", "file shown", "files shown"),
        ],
        ContextKind::Note => &[
            ("knowledge", "knowledge hint", "knowledge hints"),
            ("todo", "todo snapshot", "todo snapshots"),
            ("time", "time stamp", "time stamps"),
            ("notice", "notice", "notices"),
        ],
        _ => &[],
    }
}

fn capitalize_first(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) => format!("{}{}", c.to_uppercase(), chars.as_str()),
        None => String::new(),
    }
}

fn sum_tokens(items: &[ContextItem]) -> u64 {
    items.iter().map(|i| u64::from(i.tokens)).sum()
}

fn make_group_plain(kind_key: &str, id: &str, name: String, items: Vec<ContextItem>) -> Group {
    let keys = items.iter().map(|i| target_key(&i.target)).collect();
    let tokens = sum_tokens(&items);
    Group {
        id: format!("{kind_key}/{id}"),
        noun: name.clone(),
        name,
        items,
        keys,
        tokens,
    }
}

fn make_group_pair(
    kind_key: &str,
    id: &str,
    one: &str,
    many: &str,
    items: Vec<ContextItem>,
) -> Group {
    let noun = if items.len() == 1 { one } else { many }.to_owned();
    let name = capitalize_first(&noun);
    let keys = items.iter().map(|i| target_key(&i.target)).collect();
    let tokens = sum_tokens(&items);
    Group {
        id: format!("{kind_key}/{id}"),
        name,
        noun,
        items,
        keys,
        tokens,
    }
}

pub fn kind_key_str(kind: &ContextKind) -> &'static str {
    match kind {
        ContextKind::Image => "image",
        ContextKind::Surface => "surface",
        ContextKind::Tool => "tool",
        ContextKind::Note => "note",
        ContextKind::Peer => "peer",
        ContextKind::Document => "document",
        ContextKind::User => "user",
        ContextKind::Assistant => "assistant",
        ContextKind::Message => "message",
        ContextKind::Summary => "summary",
    }
}

/// The inventory by section -> category -> group, categories without items left out; items keep
/// snapshot order.
pub fn catalog(items: &[ContextItem]) -> Vec<Category> {
    let mut by_kind: HashMap<&'static str, HashMap<String, Vec<ContextItem>>> = HashMap::new();
    for item in items {
        let kk = kind_key_str(&item.kind);
        by_kind
            .entry(kk)
            .or_default()
            .entry(item.group.clone())
            .or_default()
            .push(item.clone());
    }

    let mut out = Vec::new();
    for spec in CAT_SPECS {
        let Some(found) = by_kind.remove(spec.kind_key) else {
            continue;
        };
        let groups: Vec<Group> = if matches!(spec.kind, ContextKind::Tool) {
            let mut ranked: Vec<Group> = found
                .into_iter()
                .map(|(id, list)| make_group_plain(spec.kind_key, &id, id.clone(), list))
                .collect();
            ranked.sort_by(|a, b| b.tokens.cmp(&a.tokens));
            let mut head: Vec<Group> = ranked.drain(..ranked.len().min(TOOL_GROUPS)).collect();
            let rest_keys: BTreeSet<String> = ranked
                .into_iter()
                .flat_map(|g| g.keys.into_iter())
                .collect();
            if !rest_keys.is_empty() {
                let rest_items: Vec<ContextItem> = items
                    .iter()
                    .filter(|i| rest_keys.contains(&target_key(&i.target)))
                    .cloned()
                    .collect();
                head.push(make_group_pair(
                    spec.kind_key,
                    "",
                    "other tool",
                    "other tools",
                    rest_items,
                ));
            }
            head
        } else {
            let named = named_groups(&spec.kind);
            let mut entries: Vec<(String, Vec<ContextItem>)> = found.into_iter().collect();
            entries.sort_by(|(a, _), (b, _)| {
                let ra = named.iter().position(|(k, _, _)| *k == a.as_str()).unwrap_or(named.len());
                let rb = named.iter().position(|(k, _, _)| *k == b.as_str()).unwrap_or(named.len());
                ra.cmp(&rb).then_with(|| a.cmp(b))
            });
            entries
                .into_iter()
                .map(|(id, list)| {
                    if let Some(&(_, one, many)) = named.iter().find(|(k, _, _)| *k == id.as_str()) {
                        make_group_pair(spec.kind_key, &id, one, many, list)
                    } else if !named.is_empty() {
                        make_group_plain(spec.kind_key, &id, id.clone(), list)
                    } else {
                        make_group_plain(spec.kind_key, &id, spec.name.to_owned(), list)
                    }
                })
                .collect()
        };

        let keys: Vec<String> = groups.iter().flat_map(|g| g.keys.iter().cloned()).collect();
        let tokens: u64 = groups.iter().map(|g| g.tokens).sum();
        let count = keys.len();
        out.push(Category {
            kind: spec.kind.clone(),
            kind_key: spec.kind_key,
            section: spec.section,
            name: spec.name,
            color: spec.color,
            groups,
            keys,
            tokens,
            count,
        });
    }
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tri {
    None,
    Some,
    All,
}

pub fn tri(keys: &[String], selected: &BTreeSet<String>) -> Tri {
    let n = keys.iter().filter(|k| selected.contains(*k)).count();
    if n == 0 {
        Tri::None
    } else if n == keys.len() {
        Tri::All
    } else {
        Tri::Some
    }
}

/// A tri-state click: all selected clears them, anything less selects them all.
pub fn toggle(keys: &[String], selected: &mut BTreeSet<String>) {
    if tri(keys, selected) == Tri::All {
        for k in keys {
            selected.remove(k);
        }
    } else {
        for k in keys {
            selected.insert(k.clone());
        }
    }
}

/// The tokens the closed target set removes; a part whose owner row is also in the set counts once.
pub fn selected_tokens(items: &[ContextItem], selected: &BTreeSet<String>) -> u64 {
    let by_key: HashMap<String, &ContextItem> = items
        .iter()
        .map(|i| (target_key(&i.target), i))
        .collect();
    let (targets, _) = expand(items, selected);
    targets
        .iter()
        .map(|t| by_key.get(&target_key(t)).map_or(0, |i| u64::from(i.tokens)))
        .sum()
}

pub fn word_kinds(word: ShakeWord) -> &'static [&'static str] {
    match word {
        ShakeWord::Images => &["image"],
        ShakeWord::Documents => &["document"],
        ShakeWord::Surfaces => &["surface"],
        ShakeWord::Tools => &["tool"],
        ShakeWord::Notes => &["note"],
        ShakeWord::Agents => &["peer"],
        ShakeWord::Messages => &["user", "assistant", "message"],
        ShakeWord::Summary => &["summary"],
    }
}

pub fn preselect(word: ShakeWord, items: &[ContextItem]) -> BTreeSet<String> {
    if word == ShakeWord::Messages {
        return BTreeSet::new();
    }
    let want = word_kinds(word)[0];
    items
        .iter()
        .filter(|i| kind_key_str(&i.kind) == want)
        .map(|i| target_key(&i.target))
        .collect()
}

#[derive(Clone, Debug)]
pub struct ReviewLine {
    pub label: String,
    pub tokens: u64,
}

#[derive(Clone, Debug)]
pub struct Review {
    pub lines: Vec<ReviewLine>,
    pub companions_count: usize,
    pub companions_tokens: u64,
    pub summary: bool,
    pub diagrams: bool,
    pub cards: bool,
}

/// 197 §8 review: a line per category, or per group when the category is partly selected.
pub fn review(cats: &[Category], items: &[ContextItem], selected: &BTreeSet<String>) -> Review {
    let (targets, companions) = expand(items, selected);
    let closed: BTreeSet<String> = targets.iter().map(target_key).collect();
    let by_key: HashMap<String, &ContextItem> = items
        .iter()
        .map(|i| (target_key(&i.target), i))
        .collect();
    let counted = |keys: &[String]| -> u64 {
        keys.iter()
            .filter(|k| selected.contains(*k) && closed.contains(*k))
            .map(|k| by_key.get(k).map_or(0, |i| u64::from(i.tokens)))
            .sum()
    };

    let mut lines = Vec::new();
    for c in cats {
        let n = c.keys.iter().filter(|k| selected.contains(*k)).count();
        if n == 0 {
            continue;
        }
        if n == c.count || c.groups.len() == 1 {
            let prefix = if n == c.count {
                format!("All {}", c.count)
            } else {
                format!("{n} of {}", c.count)
            };
            lines.push(ReviewLine {
                label: format!("{prefix} · {}", c.name),
                tokens: counted(&c.keys),
            });
            continue;
        }
        for g in &c.groups {
            let gn = g.keys.iter().filter(|k| selected.contains(*k)).count();
            if gn == 0 {
                continue;
            }
            let qty = if gn == g.keys.len() {
                format!("all {gn}")
            } else {
                format!("{gn} of {}", g.keys.len())
            };
            lines.push(ReviewLine {
                label: format!("{} › {} ({qty})", c.name, g.name),
                tokens: counted(&g.keys),
            });
        }
    }

    let summary = targets.iter().any(|t| {
        matches!(
            t,
            AgentContextTarget::Head { .. }
                | AgentContextTarget::Binary {
                    owner: ContextOwner::Head { .. },
                    ..
                }
        )
    });
    let diagrams = targets.iter().any(|t| matches!(t, AgentContextTarget::Fence { .. }));
    let cards = targets.iter().any(|t| matches!(t, AgentContextTarget::Source { .. }));

    Review {
        lines,
        companions_count: companions.len(),
        companions_tokens: sum_tokens(&companions),
        summary,
        diagrams,
        cards,
    }
}

/// `~840`, `~1.2k`, `~48k`.
pub fn approx(x: u64) -> String {
    if x >= 10_000 {
        format!("~{:.0}k", (x as f64) / 1000.0)
    } else if x >= 1000 {
        format!("~{:.1}k", (x as f64) / 1000.0)
    } else {
        format!("~{x}")
    }
}
