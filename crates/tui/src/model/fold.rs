//! Folding of consecutive finished tool calls into one transcript line.
//!
//! The entries are never changed: a *run* is derived from them on every
//! layout (`fold_runs`), so history, persistence and replay see one
//! `Entry::Tool` per call as before. A run's first entry draws the whole run
//! and its other entries draw nothing (height 0), which keeps the window,
//! scroll and anchor arithmetic in entry indices.
//!
//! Every row is built to fit its width (no wrapping), so heights are exact:
//! a collapsed run is 1 row (+1 error row when a call failed), an expanded
//! one `1 + calls + 1` plus the output rows of calls opened with Enter.

use super::*;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::deliverable::is_deliverable;

/// One unit of the folded transcript.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Item {
    /// An entry drawn on its own (a lone tool row, a deliverable card, text…).
    Entry(usize),
    /// Two or more consecutive non-deliverable tool calls.
    Run(Run),
}

/// A foldable run of tool calls.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Run {
    /// Entries of the run; every one is an `Entry::Tool`.
    pub range: Range<usize>,
    /// Call id of the first entry: the run's identity while it grows.
    pub key: String,
    /// The last call still without a result: the run draws as a spinner line.
    pub running: Option<usize>,
    /// The first finished call that errored.
    pub failed: Option<usize>,
}

/// What an entry index is drawn as.
#[derive(Debug)]
pub(crate) enum Role {
    /// Its own row(s).
    Own,
    /// The first entry of a run: draws the whole run.
    Head(Run),
    /// Another entry of a run: draws nothing.
    Member,
}

/// Colour family of one styled segment of a row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    /// Secondary text (the `▸`, tool names, tree glyphs).
    Dim,
    /// Primary text.
    Plain,
    /// A tool's name.
    Tool,
    /// `✓`.
    Ok,
    /// `✗` and the failure line.
    Err,
    /// Spinner and running text.
    Busy,
}

/// One screen row: styled segments that together fit the width it was built for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    /// `(text, tone)` in drawing order.
    pub segs: Vec<(String, Tone)>,
}

impl Row {
    fn new() -> Self {
        Self { segs: Vec::new() }
    }
    fn push(mut self, text: impl Into<String>, tone: Tone) -> Self {
        let text = text.into();
        if !text.is_empty() {
            self.segs.push((text, tone));
        }
        self
    }
    /// The row without styling.
    pub fn text(&self) -> String {
        self.segs.iter().map(|(t, _)| t.as_str()).collect()
    }
    /// Cut the row to `cols` columns: whole trailing segments first, then
    /// the last kept one with an ellipsis. The safety net behind the
    /// per-field budgets, so no row ever wraps.
    fn clamp(mut self, cols: usize) -> Self {
        let mut used = 0;
        let mut keep = 0;
        for (text, _) in &self.segs {
            if used + text.width() > cols {
                break;
            }
            used += text.width();
            keep += 1;
        }
        if keep < self.segs.len() {
            let (text, tone) = self.segs[keep].clone();
            self.segs.truncate(keep);
            let rest = fit(&text, cols - used);
            if !rest.is_empty() {
                self.segs.push((rest, tone));
            }
        }
        self
    }
}

/// `s` as one line of at most `cols` columns: control characters dropped
/// (a tab is a space), an ellipsis marking the cut, never splitting a wide
/// character.
pub(crate) fn fit(s: &str, cols: usize) -> String {
    let s: String = s
        .chars()
        .filter_map(|c| match c {
            '\t' => Some(' '),
            c if c.is_control() => None,
            c => Some(c),
        })
        .collect();
    if s.width() <= cols {
        return s;
    }
    if cols == 0 {
        return String::new();
    }
    let mut out = String::new();
    let mut used = 0;
    for c in s.chars() {
        let w = c.width().unwrap_or(0);
        if used + w > cols - 1 {
            break;
        }
        used += w;
        out.push(c);
    }
    out.push('…');
    out
}

/// The tool name without the `↳ ` mark of a call made inside a python cell.
fn plain_name(name: &str) -> &str {
    name.strip_prefix("↳ ").unwrap_or(name)
}

/// One-line summary of a call's argument lines: the values, `$ ` and `key: `
/// dropped (`path: justfile` → `justfile`); a shell call is its command.
fn arg_summary(name: &str, args: &[String]) -> String {
    if plain_name(name) == "shell" {
        return args
            .first()
            .map(|l| l.strip_prefix("$ ").unwrap_or(l).to_owned())
            .unwrap_or_default();
    }
    let values: Vec<&str> = args
        .iter()
        .map(|l| l.split_once(": ").map_or(l.as_str(), |(_, v)| v))
        .filter(|v| !v.is_empty() && *v != "false")
        .collect();
    values.join(" ")
}

fn flat(line: &markdown::Line) -> String {
    line.iter().map(|s| s.text.as_str()).collect()
}

/// Lines of an opened call's output, as drawn.
pub(crate) fn output_len(e: &Entry) -> usize {
    match e {
        Entry::Tool {
            expanded: Some(t), ..
        } => t.view().lines().count(),
        _ => 0,
    }
}
fn output_lines(e: &Entry) -> Vec<String> {
    match e {
        Entry::Tool {
            expanded: Some(t), ..
        } => t.view().lines().map(flat).collect(),
        _ => Vec::new(),
    }
}

/// First non-empty line of a failed call's output.
fn first_error_line(output: &str) -> &str {
    output
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("error")
}

/// Fold `entries` by the deliverable rule alone.
pub fn fold_runs(entries: &[Entry]) -> Vec<Item> {
    fold_with(
        entries,
        &|e| matches!(e, Entry::Tool { name, args, .. } if !is_deliverable(name, args)),
    )
}

fn fold_with(entries: &[Entry], foldable: &dyn Fn(&Entry) -> bool) -> Vec<Item> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < entries.len() {
        if !foldable(&entries[i]) {
            out.push(Item::Entry(i));
            i += 1;
            continue;
        }
        let mut end = i + 1;
        while end < entries.len() && foldable(&entries[end]) {
            end += 1;
        }
        if end - i < 2 {
            out.push(Item::Entry(i));
        } else {
            out.push(Item::Run(Run::new(entries, i..end)));
        }
        i = end;
    }
    out
}

impl Run {
    fn new(entries: &[Entry], range: Range<usize>) -> Self {
        let key = entries[range.start].key().unwrap_or_default().to_owned();
        let mut running = None;
        let mut failed = None;
        for i in range.clone() {
            match &entries[i] {
                Entry::Tool { result: None, .. } => running = Some(i),
                Entry::Tool {
                    result: Some((_, true)),
                    ..
                } if failed.is_none() => failed = Some(i),
                _ => {}
            }
        }
        Self {
            range,
            key,
            running,
            failed,
        }
    }
}

impl Model {
    /// The folded transcript as it is drawn now: the setting, deliverables and
    /// owner-decorated calls decide what folds.
    pub fn items(&self) -> Vec<Item> {
        if self.tool_runs_unfolded {
            return (0..self.entries.len()).map(Item::Entry).collect();
        }
        fold_with(&self.entries, &|e| match e {
            Entry::Tool {
                call_id,
                name,
                args,
                ..
            } => {
                if is_deliverable(name, args) {
                    return false;
                }
                // A call an owner decorates (a job's live tail, an artifact card) keeps its own row.
                let (replacement, appended) = self.components.entry_layout(call_id, 80);
                replacement.is_none() && appended == 0
            }
            _ => false,
        })
    }

    pub(crate) fn roles(&self) -> Vec<Role> {
        let mut roles: Vec<Role> = (0..self.entries.len()).map(|_| Role::Member).collect();
        for item in self.items() {
            match item {
                Item::Entry(i) => roles[i] = Role::Own,
                Item::Run(run) => {
                    let head = run.range.start;
                    roles[head] = Role::Head(run);
                }
            }
        }
        roles
    }

    /// Rows entry `i` contributes given its `role`.
    pub(crate) fn role_height(&self, role: &Role, i: usize, width: usize) -> usize {
        match role {
            Role::Own => self.entry_height(&self.entries[i], width),
            Role::Head(run) => self.run_height(run),
            Role::Member => 0,
        }
    }

    /// Rows `item` draws at `width`; exact, and equal to `run_rows(..).len()`
    /// for a run.
    pub fn item_height(&self, item: &Item, width: usize) -> usize {
        match item {
            Item::Entry(i) => self.entry_height(&self.entries[*i], width),
            Item::Run(run) => self.run_height(run),
        }
    }

    fn run_height(&self, run: &Run) -> usize {
        if self.expanded_runs.contains(&run.key) {
            2 + run.range.len()
                + self.entries[run.range.clone()]
                    .iter()
                    .map(output_len)
                    .sum::<usize>()
        } else {
            1 + usize::from(run.failed.is_some())
        }
    }

    /// Rows of a run at `width`.
    pub fn run_rows(&self, run: &Run, spinner: &str, width: usize) -> Vec<Row> {
        let calls = &self.entries[run.range.clone()];
        let n = calls.len();
        let expanded = self.expanded_runs.contains(&run.key);
        let name_of = |e: &Entry| match e {
            Entry::Tool { name, .. } => plain_name(name).to_owned(),
            _ => String::new(),
        };
        // First three distinct tools, in call order.
        let mut names: Vec<String> = Vec::new();
        for e in calls {
            let name = name_of(e);
            if !names.contains(&name) {
                names.push(name);
            }
        }
        let listed = names.iter().take(3).cloned().collect::<Vec<_>>().join(", ")
            + if names.len() > 3 { ", …" } else { "" };
        let count = format!("{n} tools");
        let mut rows = Vec::new();
        let mark = match (run.running, run.failed) {
            (Some(_), _) => (spinner.to_owned(), Tone::Busy),
            (None, Some(_)) => ("✗".to_owned(), Tone::Err),
            (None, None) => ("✓".to_owned(), Tone::Ok),
        };
        let head = if expanded { "▾ " } else { "▸ " };
        if let (Some(at), false) = (run.running, expanded) {
            let Entry::Tool { name, args, .. } = &self.entries[at] else {
                unreachable!("runs hold tool calls")
            };
            let detail = self
                .entry_summary(&self.entries[at])
                .unwrap_or_else(|| arg_summary(name, args));
            let now = format!("{} {detail}", plain_name(name));
            let lead = format!("{spinner} {count} · now: ");
            rows.push(
                Row::new()
                    .push(format!("{spinner} "), Tone::Busy)
                    .push(format!("{count} · now: "), Tone::Dim)
                    .push(
                        fit(now.trim_end(), width.saturating_sub(lead.width())),
                        Tone::Plain,
                    ),
            );
        } else {
            let fixed = head.width() + count.width() + 3 + 1 + mark.0.width();
            rows.push(
                Row::new()
                    .push(head, Tone::Dim)
                    .push(count, Tone::Plain)
                    .push(" · ", Tone::Dim)
                    .push(fit(&listed, width.saturating_sub(fixed)), Tone::Dim)
                    .push(" ", Tone::Plain)
                    .push(mark.0, mark.1),
            );
        }
        if !expanded {
            if let Some(at) = run.failed
                && let Entry::Tool {
                    name,
                    result: Some((output, _)),
                    ..
                } = &self.entries[at]
            {
                let line = format!("  {}: {}", plain_name(name), first_error_line(output));
                rows.push(Row::new().push(fit(&line, width), Tone::Err));
            }
            return rows.into_iter().map(|r| r.clamp(width)).collect();
        }
        let pad = calls
            .iter()
            .enumerate()
            .map(|(k, e)| self.call_label(calls, k, e).width())
            .max()
            .unwrap_or(0)
            .min(16);
        for (k, e) in calls.iter().enumerate() {
            let Entry::Tool {
                call_id,
                args,
                result,
                ..
            } = e
            else {
                unreachable!("runs hold tool calls")
            };
            let label = self.call_label(calls, k, e);
            let lead = if self.call_cursor.as_deref() == Some(call_id) {
                "› ├ "
            } else {
                "  ├ "
            };
            let name_cols = label.width().max(pad);
            let left = lead.width() + name_cols;
            let (mark, tone, text) = match result {
                None => (spinner.to_owned(), Tone::Busy, "running…".to_owned()),
                Some((output, true)) => ("✗".to_owned(), Tone::Err, result_line(output)),
                Some((output, false)) => ("✓".to_owned(), Tone::Ok, result_line(output)),
            };
            let summary = match e {
                Entry::Tool { name, .. } => arg_summary(name, args),
                _ => String::new(),
            };
            let (args_f, right_f) = split_columns(
                &summary,
                &format!("{mark} {}", fit(&text, usize::MAX)),
                width.saturating_sub(left),
            );
            let mut row = Row::new()
                .push(lead, Tone::Dim)
                .push(format!("{label:<name_cols$}"), Tone::Tool);
            if !args_f.is_empty() {
                row = row.push(format!("  {args_f}"), Tone::Plain);
            }
            if !right_f.is_empty() {
                row = row.push("  ", Tone::Plain).push(right_f, tone);
            }
            rows.push(row.clamp(width));
            for line in output_lines(e) {
                rows.push(
                    Row::new()
                        .push("  │   ", Tone::Dim)
                        .push(fit(&line, width.saturating_sub(6)), Tone::Plain)
                        .clamp(width),
                );
            }
        }
        rows.push(Row::new().push("  ╰", Tone::Dim));
        rows.into_iter().map(|r| r.clamp(width)).collect()
    }

    /// A call's name in an open run: the python call heading its cell calls
    /// is the group's `code` row.
    fn call_label(&self, calls: &[Entry], k: usize, e: &Entry) -> String {
        let Entry::Tool { call_id, name, .. } = e else {
            return String::new();
        };
        let heads_cells = name == "python"
            && calls.get(k + 1).is_some_and(|n| matches!(n, Entry::Tool { call_id: c, .. } if c.starts_with(&format!("{call_id}."))));
        if heads_cells {
            "code".to_owned()
        } else {
            name.clone()
        }
    }

    /// Rows of a lone tool call: `▸ name  args  ✓ result`, then the opened
    /// output. No border, no margins; the arguments are one summary.
    pub(crate) fn tool_rows(
        e: &Entry,
        spinner: &str,
        summary: Option<String>,
        width: usize,
    ) -> Vec<Row> {
        let Entry::Tool {
            name, args, result, ..
        } = e
        else {
            return Vec::new();
        };
        let (mark, tone, text) = match result {
            None => (
                spinner.to_owned(),
                Tone::Busy,
                summary.unwrap_or_else(|| "running…".to_owned()),
            ),
            Some((output, true)) => ("✗".to_owned(), Tone::Err, result_line(output)),
            Some((output, false)) => ("✓".to_owned(), Tone::Ok, result_line(output)),
        };
        let lead = "▸ ";
        let left = lead.width() + name.width();
        let (args_f, right_f) = split_columns(
            &arg_summary(name, args),
            &format!("{mark} {}", fit(&text, usize::MAX)),
            width.saturating_sub(left),
        );
        let mut row = Row::new()
            .push(lead, Tone::Tool)
            .push(name.clone(), Tone::Tool);
        if !args_f.is_empty() {
            row = row.push(format!("  {args_f}"), Tone::Plain);
        }
        if !right_f.is_empty() {
            row = row.push("  ", Tone::Plain).push(right_f, tone);
        }
        let mut rows = vec![row.clamp(width)];
        for line in output_lines(e) {
            rows.push(
                Row::new()
                    .push("  ", Tone::Dim)
                    .push(fit(&line, width.saturating_sub(2)), Tone::Plain)
                    .clamp(width),
            );
        }
        rows
    }

    /// Select the next (`delta > 0`) or previous call of the newest expanded run.
    pub fn select_call(&mut self, delta: isize) -> bool {
        let Some(run) = self.latest_open_run() else {
            return false;
        };
        let ids: Vec<String> = self.entries[run.range.clone()]
            .iter()
            .filter_map(|e| e.key().map(str::to_owned))
            .collect();
        let at = self
            .call_cursor
            .as_ref()
            .and_then(|c| ids.iter().position(|id| id == c));
        let n = ids.len() as isize;
        let next = match at {
            None if delta > 0 => 0,
            None => n - 1,
            Some(p) => (p as isize + delta).rem_euclid(n),
        };
        self.call_cursor = Some(ids[next as usize].clone());
        true
    }

    /// Show or hide the output of the selected call (Enter).
    pub fn toggle_call_output(&mut self) -> bool {
        let Some(run) = self.latest_open_run() else {
            return false;
        };
        let Some(cursor) = self.call_cursor.clone() else {
            return false;
        };
        let Some(index) = run
            .range
            .clone()
            .find(|&i| self.entries[i].key() == Some(cursor.as_str()))
        else {
            return false;
        };
        let Entry::Tool {
            result: Some((output, _)),
            expanded,
            ..
        } = &mut self.entries[index]
        else {
            return false;
        };
        *expanded = match expanded.take() {
            Some(_) => None,
            None => Some(Box::new(markdown::Text::complete(&output_markdown(output)))),
        };
        self.clamp_anchor(run.range.start);
        true
    }

    /// The newest run drawn open.
    fn latest_open_run(&self) -> Option<Run> {
        self.items().into_iter().rev().find_map(|item| match item {
            Item::Run(run) if self.expanded_runs.contains(&run.key) => Some(run),
            _ => None,
        })
    }

    /// Open or close a run (Ctrl+O).
    pub(super) fn toggle_run(&mut self, run: &Run) {
        if !self.expanded_runs.remove(&run.key) {
            self.expanded_runs.insert(run.key.clone());
        }
        self.clamp_anchor(run.range.start);
    }

    /// A pinned reader sitting inside a run that just shrank stays on its last row.
    fn clamp_anchor(&mut self, head: usize) {
        let Some((i, r)) = self.anchor else { return };
        if i != head {
            return;
        }
        let roles = self.roles();
        let h = roles
            .get(i)
            .map_or(1, |role| self.role_height(role, i, self.width));
        self.anchor = Some((i, r.min(h.saturating_sub(1))));
    }
}

/// Split `cols` columns between a call's argument summary and its result so
/// both stay readable: the result takes what it needs up to half, the
/// arguments the rest. Two columns of gap before each part.
fn split_columns(args: &str, result: &str, cols: usize) -> (String, String) {
    let cols = cols.saturating_sub(2);
    let result_cols = if args.is_empty() {
        result.width().min(cols)
    } else {
        result.width().min(cols / 2)
    };
    let result_f = fit(result, result_cols);
    let args_cols = cols.saturating_sub(result_f.width() + if result_f.is_empty() { 0 } else { 2 });
    (fit(args, args_cols), result_f)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(id: &str, name: &str, args: &[&str], result: Option<(&str, bool)>) -> Entry {
        Entry::Tool {
            call_id: id.into(),
            name: name.into(),
            args: args.iter().map(|s| (*s).to_owned()).collect(),
            result: result.map(|(o, e)| (o.to_owned(), e)),
            expanded: None,
        }
    }
    fn done(id: &str, name: &str, args: &[&str]) -> Entry {
        call(id, name, args, Some(("ok", false)))
    }
    fn model(entries: Vec<Entry>) -> Model {
        let mut m = Model::new(String::new(), false);
        m.entries = entries;
        m
    }
    fn reads(n: usize) -> Vec<Entry> {
        (0..n)
            .map(|i| {
                if i % 2 == 0 {
                    done(&format!("c{i}"), "read_file", &["path: a.rs"])
                } else {
                    done(&format!("c{i}"), "grep", &["pattern: x"])
                }
            })
            .collect()
    }
    fn heights(m: &Model, width: usize) -> Vec<usize> {
        m.items().iter().map(|i| m.item_height(i, width)).collect()
    }

    #[test]
    fn ten_calls_fold_to_one_line_and_ctrl_o_toggles_the_run() {
        let mut m = model(reads(10));
        let items = m.items();
        assert_eq!(items.len(), 1);
        let Item::Run(run) = &items[0] else {
            panic!("{items:?}")
        };
        assert_eq!(run.range, 0..10);
        assert_eq!(run.key, "c0");
        assert_eq!(heights(&m, 80), [1]);
        let rows = m.run_rows(run, "⠋", 80);
        assert_eq!(rows.len(), 1);
        assert!(
            rows[0].text().starts_with("▸ 10 tools · read_file, grep"),
            "{}",
            rows[0].text()
        );
        assert!(rows[0].text().ends_with('✓'));
        m.toggle_card();
        assert_eq!(heights(&m, 80), [1 + 10 + 1]);
        let rows = m.run_rows(run, "⠋", 80);
        assert_eq!(rows.len(), 12);
        assert!(rows[0].text().starts_with("▾ 10 tools"));
        assert!(
            rows[1].text().starts_with("  ├ read_file"),
            "{}",
            rows[1].text()
        );
        assert_eq!(rows[11].text(), "  ╰");
        m.toggle_card();
        assert_eq!(heights(&m, 80), [1]);
    }

    #[test]
    fn a_run_stays_open_while_it_grows_and_never_changes_height_collapsed() {
        let mut m = model(reads(3));
        assert_eq!(heights(&m, 80), [1]);
        m.entries.push(done("c3", "shell", &["$ ls"]));
        assert_eq!(heights(&m, 80), [1]);
        m.toggle_card();
        assert_eq!(heights(&m, 80), [6]);
        m.entries.push(done("c4", "shell", &["$ pwd"]));
        assert_eq!(
            heights(&m, 80),
            [7],
            "expanded state keyed by the first call survives re-folding"
        );
        let Item::Run(run) = &m.items()[0] else {
            panic!()
        };
        assert_eq!(run.range, 0..5);
    }

    #[test]
    fn deliverables_split_a_run() {
        let mut entries = reads(3);
        entries.push(done("s", "show", &["name: a.md"]));
        entries.extend((0..3).map(|i| done(&format!("d{i}"), "grep", &["pattern: y"])));
        entries.push(done("q", "ask_user", &["question: ok?"]));
        entries.push(done("e1", "shell", &["$ a"]));
        entries.push(done("e2", "shell", &["$ b"]));
        let m = model(entries);
        let items = m.items();
        let ranges: Vec<_> = items
            .iter()
            .map(|i| match i {
                Item::Entry(n) => (*n)..*n + 1,
                Item::Run(r) => r.range.clone(),
            })
            .collect();
        assert_eq!(ranges, [0..3, 3..4, 4..7, 7..8, 8..10]);
        assert!(matches!(items[1], Item::Entry(3)) && matches!(items[3], Item::Entry(7)));
    }

    #[test]
    fn a_lone_call_is_a_single_row_not_a_run() {
        let m = model(vec![done("a", "read_file", &["path: x"])]);
        assert_eq!(m.items(), [Item::Entry(0)]);
        assert_eq!(m.item_height(&Item::Entry(0), 80), 1);
    }

    #[test]
    fn running_last_call_is_a_spinner_line_with_the_current_call() {
        let mut entries = reads(3);
        entries.push(call("r", "shell", &["$ cargo test -p tui"], None));
        let m = model(entries);
        let Item::Run(run) = &m.items()[0] else {
            panic!()
        };
        assert_eq!(run.running, Some(3));
        let rows = m.run_rows(run, "⠹", 80);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].text(), "⠹ 4 tools · now: shell cargo test -p tui");
        assert_eq!(rows[0].segs[0].1, Tone::Busy);
    }

    #[test]
    fn a_failed_call_turns_the_run_red_with_its_first_error_line() {
        let mut entries = reads(2);
        entries.push(done("e", "edit", &["path: a.rs"]));
        entries.push(call(
            "f",
            "shell",
            &["$ cargo build"],
            Some(("error[E0599]: no method named `x`\n  --> src/a.rs:1", true)),
        ));
        let m = model(entries);
        let Item::Run(run) = &m.items()[0] else {
            panic!()
        };
        assert_eq!(run.failed, Some(3));
        assert_eq!(m.item_height(&m.items()[0], 80), 2);
        let rows = m.run_rows(run, "⠹", 80);
        assert_eq!(rows[0].text(), "▸ 4 tools · read_file, grep, edit, … ✗");
        assert_eq!(rows[0].segs.last().unwrap(), &("✗".to_owned(), Tone::Err));
        assert_eq!(rows[1].text(), "  shell: error[E0599]: no method named `x`");
        assert!(rows[1].segs.iter().all(|(_, tone)| *tone == Tone::Err));
    }

    #[test]
    fn a_python_call_and_its_cell_calls_are_one_group_with_a_code_row() {
        let m = {
            let mut m = model(vec![
                done("p1", "python", &["code: print(read_file('a'))"]),
                done("p1.1", "↳ read_file", &["path: a"]),
                done("p1.2", "↳ grep", &["pattern: b"]),
            ]);
            m.toggle_card();
            m
        };
        let items = m.items();
        let [Item::Run(run)] = items.as_slice() else {
            panic!("{items:?}")
        };
        assert_eq!(run.range, 0..3);
        let rows = m.run_rows(run, "⠋", 80);
        assert_eq!(rows.len(), 5);
        assert!(rows[1].text().starts_with("  ├ code"), "{}", rows[1].text());
        assert!(rows[2].text().contains("↳ read_file"), "{}", rows[2].text());
    }

    #[test]
    fn enter_on_a_selected_call_shows_its_output_rows() {
        let mut m = model(reads(3));
        m.entries[1] = call(
            "c1",
            "grep",
            &["pattern: x"],
            Some(("one\ntwo\nthree", false)),
        );
        assert!(!m.select_call(1), "collapsed: nothing to select");
        m.toggle_card();
        assert_eq!(heights(&m, 80), [5]);
        assert!(m.select_call(1));
        assert!(m.select_call(1));
        assert!(m.toggle_call_output());
        let h = heights(&m, 80)[0];
        assert!(h > 5, "{h}");
        let Item::Run(run) = &m.items()[0] else {
            panic!()
        };
        let rows = m.run_rows(run, "⠋", 80);
        assert_eq!(rows.len(), h);
        assert!(rows.iter().any(|r| r.text().contains("two")));
        assert!(m.toggle_call_output());
        assert_eq!(heights(&m, 80), [5]);
    }

    #[test]
    fn rows_fit_the_width_with_wide_characters() {
        let long = "路径/很长很长很长很长很长很长很长很长的文件名.rs ".repeat(6);
        let mut entries = vec![call(
            "a",
            "read_file",
            &[&format!("path: {long}")],
            Some(("十四行十四行十四行十四行十四行 214 lines", false)),
        )];
        entries.extend(reads(2));
        let mut m = model(entries);
        m.toggle_card();
        for width in [20, 40, 80] {
            let Item::Run(run) = &m.items()[0] else {
                panic!()
            };
            for row in m.run_rows(run, "⠋", width) {
                let w = unicode_width::UnicodeWidthStr::width(row.text().as_str());
                assert!(w <= width, "{w} > {width}: {}", row.text());
            }
            assert_eq!(
                m.run_rows(run, "⠋", width).len(),
                m.item_height(&m.items()[0], width)
            );
        }
    }

    #[test]
    fn the_setting_turns_folding_off() {
        let mut m = model(reads(4));
        m.tool_runs_unfolded = true;
        assert_eq!(
            m.items(),
            [
                Item::Entry(0),
                Item::Entry(1),
                Item::Entry(2),
                Item::Entry(3)
            ]
        );
    }
}
