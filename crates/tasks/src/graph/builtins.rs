//! D17 built-in graph definitions embedded in the binary.
//!
//! Built-ins are approved by construction, shown read-only in the Graphs view,
//! and (except `freeform`) can be overridden by an approved file of the same
//! name in `<data_dir>/graphs/<name>.md`.
//!
//! Piece (A) defines the eight graphs structurally; piece (D) enriches their
//! stage filing briefs.

use crate::graph::file::{GraphSpec, parse_and_validate_builtin};

/// One embedded built-in graph definition.
#[derive(Clone, Copy, Debug)]
pub struct BuiltinGraph {
    /// Graph name (`[a-z0-9-]{1,32}`).
    pub name: &'static str,
    /// Embedded markdown + YAML front-matter definition.
    pub text: &'static str,
}

/// Built-in `freeform` graph definition (today's routing, non-overridable).
pub const FREEFORM_MD: &str = r#"---
title: Freeform
description: Today's routing — no fixed stages.
for: [general, freeform]
status: approved
---
Default routing with no fixed stages. Use when work does not fit a structured execution graph.
"#;

/// Built-in `simple` graph definition (`do` → `check`).
pub const SIMPLE_MD: &str = r#"---
title: Simple
description: One doer executes, one reviewer checks.
for: [general, simple]
status: approved
start: do
stages:
  do:
    role: doer
    next:
      - { when: done, to: check }
  check:
    role: reviewer
    verdict: true
    next:
      - { when: accept, to: end }
      - { when: send_back, to: do, limit: 2, over: manager }
---
Pick this for straightforward work that needs a second pair of eyes before closing.
"#;

/// Built-in `software-fix` graph definition (`prepare` → `build` → `gate` → `merge`).
pub const SOFTWARE_FIX_MD: &str = r#"---
title: Software fix
description: Prepare worktree, build fix, run gate, merge on the same tree.
for: [software, bugfix]
status: approved
params:
  repo: { required: true, pattern: "^/[^\\s]+$" }
  base: { default: "main", pattern: "^[A-Za-z0-9._/-]+$" }
  check: { default: "just check" }
requires: [done_when]
lock: cargo
cleanup: true
start: prepare
stages:
  prepare:
    action: { worktree: { repo: "{{params.repo}}", ref: "{{params.base}}" } }
    tree: new
    next:
      - { when: exit_ok, to: build }
      - { when: exit_fail, to: manager }
  build:
    role: builder
    tree: { same_as: prepare }
    next:
      - { when: done, to: gate }
  gate:
    action: { run: "{{params.check}}", cwd: tree, timeout: 30m }
    next:
      - { when: exit_ok, to: merge }
      - { when: exit_fail, to: build, limit: 2, over: manager }
  merge:
    role: merger
    tree: { same_as: prepare }
    next:
      - { when: done, to: end }
---
Pick this for a focused bug fix verified by an automated check gate and explicit done_when criteria.
"#;

/// Built-in `software-feature` graph definition (D1).
pub const SOFTWARE_FEATURE_MD: &str = r#"---
title: Software feature
description: Build, gate, review on the same tree, merge, release check.
for: [software, code-change]
status: approved
params:
  repo: { required: true, pattern: "^/[^\\s]+$" }
  base: { default: "main", pattern: "^[A-Za-z0-9._/-]+$" }
  check: { default: "just check" }
lock: cargo
cleanup: true
start: prepare
stages:
  prepare:
    action: { worktree: { repo: "{{params.repo}}", ref: "{{params.base}}" } }
    tree: new
    next:
      - { when: exit_ok, to: build }
      - { when: exit_fail, to: manager }
  build:
    role: builder
    tree: { same_as: prepare }
    next:
      - { when: done, to: gate }
  gate:
    action: { run: "{{params.check}}", cwd: tree, timeout: 30m }
    next:
      - { when: exit_ok, to: review }
      - { when: exit_fail, to: build, limit: 2, over: manager }
  review:
    role: reviewer
    verdict: true
    tree: { same_as: prepare }
    next:
      - { when: accept, to: merge }
      - { when: send_back, to: build, limit: 2, over: manager }
  merge:
    role: merger
    tree: { same_as: prepare }
    next:
      - { when: done, to: release_check }
  release_check:
    action: { run: "just release-check", cwd: tree, timeout: 20m }
    next:
      - { when: exit_ok, to: end }
      - { when: exit_fail, to: manager }
---
Pick this for a change that adds behaviour and needs a second pair of eyes.
"#;

/// Built-in `release` graph definition (`prepare` → `cut` → `verify` → `approve` → `publish`).
pub const RELEASE_MD: &str = r#"---
title: Release
description: Prepare worktree, cut release, verify smoke check, user approval, publish.
for: [software, release]
status: approved
params:
  repo: { required: true, pattern: "^/[^\\s]+$" }
  base: { default: "main", pattern: "^[A-Za-z0-9._/-]+$" }
  smoke: { default: "just smoke" }
cleanup: true
start: prepare
stages:
  prepare:
    action: { worktree: { repo: "{{params.repo}}", ref: "{{params.base}}" } }
    tree: new
    next:
      - { when: exit_ok, to: cut }
      - { when: exit_fail, to: manager }
  cut:
    role: releaser
    tree: { same_as: prepare }
    next:
      - { when: done, to: verify }
  verify:
    action: { run: "{{params.smoke}}", cwd: tree, timeout: 20m }
    next:
      - { when: exit_ok, to: approve }
      - { when: exit_fail, to: cut, limit: 2, over: manager }
  approve:
    role: user
    verdict: true
    next:
      - { when: accept, to: publish }
      - { when: send_back, to: cut }
  publish:
    role: releaser
    tree: { same_as: prepare }
    next:
      - { when: done, to: end }
---
Pick this for cutting, smoke-verifying, approving, and publishing a release.
"#;

/// Built-in `research` graph definition (`research` → `write_up` → `read`).
pub const RESEARCH_MD: &str = r#"---
title: Research
description: Investigate, write up findings, and hand to the user to read.
for: [research, analysis]
status: approved
start: research
stages:
  research:
    role: researcher
    next:
      - { when: done, to: write_up }
  write_up:
    role: writer
    next:
      - { when: done, to: read }
  read:
    role: user
    verdict: true
    next:
      - { when: accept, to: end }
      - { when: send_back, to: write_up }
---
Pick this for open-ended research that finishes with a written report for the user.
"#;

/// Built-in `content` graph definition (`draft` → `edit` → `approve`).
pub const CONTENT_MD: &str = r#"---
title: Content
description: Draft, edit, and get user sign-off on written content.
for: [content, writing]
status: approved
start: draft
stages:
  draft:
    role: writer
    next:
      - { when: done, to: edit }
  edit:
    role: editor
    verdict: true
    next:
      - { when: accept, to: approve }
      - { when: send_back, to: draft, limit: 2, over: manager }
  approve:
    role: user
    verdict: true
    next:
      - { when: accept, to: end }
      - { when: send_back, to: draft }
---
Pick this for editorial pieces, docs, or posts that go through editing and user approval.
"#;

/// Built-in `errand` graph definition (`do` → `confirm`).
pub const ERRAND_MD: &str = r#"---
title: Errand
description: Execute an errand and confirm completion with the user.
for: [errand, ops, personal]
status: approved
start: do
stages:
  do:
    role: doer
    next:
      - { when: done, to: confirm }
  confirm:
    role: user
    verdict: true
    next:
      - { when: accept, to: end }
      - { when: send_back, to: do }
---
Pick this for a quick real-world or operational errand confirmed by the user.
"#;

/// All eight built-in graphs of 243 D17 in display order.
pub const BUILTINS: &[BuiltinGraph] = &[
    BuiltinGraph {
        name: "freeform",
        text: FREEFORM_MD,
    },
    BuiltinGraph {
        name: "simple",
        text: SIMPLE_MD,
    },
    BuiltinGraph {
        name: "software-fix",
        text: SOFTWARE_FIX_MD,
    },
    BuiltinGraph {
        name: "software-feature",
        text: SOFTWARE_FEATURE_MD,
    },
    BuiltinGraph {
        name: "release",
        text: RELEASE_MD,
    },
    BuiltinGraph {
        name: "research",
        text: RESEARCH_MD,
    },
    BuiltinGraph {
        name: "content",
        text: CONTENT_MD,
    },
    BuiltinGraph {
        name: "errand",
        text: ERRAND_MD,
    },
];

/// Look up an embedded built-in graph by name.
pub fn builtin_by_name(name: &str) -> Option<&'static BuiltinGraph> {
    BUILTINS.iter().find(|b| b.name == name)
}

/// Parse and validate a built-in graph by name.
pub fn parse_builtin(name: &str) -> Option<GraphSpec> {
    let b = builtin_by_name(name)?;
    Some(
        parse_and_validate_builtin(b.name, b.text)
            .unwrap_or_else(|e| panic!("built-in graph '{}' failed validation: {e}", b.name)),
    )
}
