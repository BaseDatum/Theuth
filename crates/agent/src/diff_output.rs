//! Display-only diff payloads carried by the existing output string: no wire/schema migration.
use std::borrow::Cow;

const START: &str = "\n<theuth-diff-result>\n";
const END: &str = "\n</theuth-diff-result>";
pub(crate) const ACP_START: &str = "\n<theuth-acp-diff>\n";
pub(crate) const ACP_END: &str = "\n</theuth-acp-diff>";
pub(crate) const INVOKE_START: &str = "\n<theuth-invoke-record>\n";
pub(crate) const INVOKE_END: &str = "\n</theuth-invoke-record>";

/// Neutralise carrier open/close tags in untrusted model text so they cannot
/// spoof UI metadata records or truncate visible output when stripped/displayed.
fn neutralise_carrier_tags(text: &str) -> Cow<'_, str> {
    const TAGS: [&str; 6] = [
        "<theuth-invoke-record>",
        "</theuth-invoke-record>",
        "<theuth-diff-result>",
        "</theuth-diff-result>",
        "<theuth-acp-diff>",
        "</theuth-acp-diff>",
    ];
    if !TAGS.iter().any(|tag| text.contains(tag)) {
        return Cow::Borrowed(text);
    }
    let mut out = text.to_owned();
    for tag in TAGS {
        out = out.replace(tag, &format!("&lt;{}", &tag[1..]));
    }
    Cow::Owned(out)
}

/// Attach display-only `InvokeCallRecord` JSON to a finished `invoke` tool output
/// so the UI can aggregate per-cell invoke cards without polluting Python return values.
/// Any carrier open/close tags already present in `text` are neutralised first.
pub(crate) fn attach_invoke(text: &str, record: &crate::invoke::InvokeCallRecord) -> String {
    let safe = neutralise_carrier_tags(text);
    match serde_json::to_string(record) {
        Ok(json) => format!("{safe}{INVOKE_START}{json}{INVOKE_END}"),
        Err(_) => safe.into_owned(),
    }
}

/// Extract the trailing `InvokeCallRecord` anchored at the very end of `output`,
/// returning `(visible_text_before_carrier, record)`.
pub(crate) fn split_invoke_record(
    output: &str,
) -> Option<(&str, crate::invoke::InvokeCallRecord)> {
    let before_end = output.strip_suffix(INVOKE_END)?;
    let (range_start, json) = if let Some(idx) = before_end.rfind(INVOKE_START) {
        (idx, &before_end[idx + INVOKE_START.len()..])
    } else if let Some(rest) = before_end.strip_prefix("<theuth-invoke-record>\n") {
        (0, rest)
    } else {
        return None;
    };
    if json.contains('\n') {
        return None;
    }
    let record = serde_json::from_str(json).ok()?;
    Some((&output[..range_start], record))
}

fn trailing_invoke_range(text: &str) -> Option<std::ops::Range<usize>> {
    let (prefix, _) = split_invoke_record(text)?;
    Some(prefix.len()..text.len())
}

/// Retain native structured diffs in the journal and Python child events, not just their receipts.
pub(crate) fn native<'a>(text: &'a str, structured: Option<&serde_json::Value>) -> Cow<'a, str> {
    let Some(data) = structured.filter(|v| {
        v.get("diff").is_some_and(serde_json::Value::is_string)
            || v.get("files")
                .and_then(serde_json::Value::as_array)
                .is_some_and(|files| {
                    files
                        .iter()
                        .any(|f| f.get("diff").is_some_and(serde_json::Value::is_string))
                })
    }) else {
        return Cow::Borrowed(text);
    };
    Cow::Owned(format!("{text}{START}{data}{END}"))
}

/// Complete display blocks, including only the newline introduced by the carrier.
///
/// `<theuth-invoke-record>` is only recognised as a single valid record anchored at
/// the end of `text`, so an unclosed or spoofed opener in untrusted model output can
/// never swallow real text up to the real closer.
fn carriers(text: &str) -> impl Iterator<Item = std::ops::Range<usize>> + '_ {
    let mut invoke_tail = trailing_invoke_range(text);
    let diff_limit = invoke_tail.as_ref().map_or(text.len(), |r| r.start);
    let prefix = &text[..diff_limit];
    let mut scan = 0;
    std::iter::from_fn(move || {
        loop {
            let found = [
                (
                    "<theuth-diff-result>",
                    "</theuth-diff-result>",
                    "\n</theuth-diff-result>",
                ),
                (
                    "<theuth-acp-diff>",
                    "</theuth-acp-diff>",
                    "\n</theuth-acp-diff>",
                ),
            ]
            .into_iter()
            .filter_map(|(open, close, line_close)| {
                prefix[scan..]
                    .match_indices(open)
                    .map(|(i, _)| scan + i)
                    .find(|&i| {
                        (i == 0 || prefix.as_bytes()[i - 1] == b'\n')
                            && prefix[i + open.len()..].starts_with('\n')
                    })
                    .map(|i| (i, open, close, line_close))
            })
            .min_by_key(|(i, _, _, _)| *i);
            let Some((start, open, close, line_close)) = found else {
                return invoke_tail.take();
            };
            let body = start + open.len();
            // Only framed carrier lines are metadata; marker literals in a receipt's code/diff stay data.
            let ending = prefix[body..].find(line_close).map(|i| body + i + 1);
            let Some(end) = ending else {
                scan = body;
                continue;
            };
            let from = start - usize::from(start > scan && prefix.as_bytes()[start - 1] == b'\n');
            scan = end + close.len();
            return Some(from..scan);
        }
    })
}

/// Remove every complete display carrier, leaving receipts byte-for-byte unchanged.
pub(crate) fn strip(text: &str) -> Cow<'_, str> {
    let mut blocks = carriers(text);
    let Some(first) = blocks.next() else {
        return Cow::Borrowed(text);
    };
    let mut clean = text[..first.start].to_owned();
    let mut kept = first.end;
    for block in blocks {
        clean.push_str(&text[kept..block.start]);
        kept = block.end;
    }
    clean.push_str(&text[kept..]);
    Cow::Owned(clean)
}

/// Reattach UI metadata after bounding the receipt, never through the model's truncation/spill path.
pub(crate) fn carry(mut receipt: String, original: &str) -> String {
    for block in carriers(original) {
        receipt.push_str(&original[block]);
    }
    receipt
}

/// Clean only model-facing copies; stored rows, UI events, images and call ids stay untouched.
pub(crate) fn strip_message(message: &mut genai::chat::ChatMessage) {
    use genai::chat::ContentPart;
    for part in message.content.iter_mut() {
        let text = match part {
            ContentPart::Text(text) => text,
            ContentPart::ToolResponse(result) => &mut result.content,
            _ => continue,
        };
        if let Cow::Owned(clean) = strip(text) {
            *text = clean;
        }
    }
}

/// Do not cut a display carrier in half; native patches are tool-bounded and the UI caps ACP rows.
pub(crate) fn display(text: &str, max: usize) -> String {
    let (body, invoke_tail) = match trailing_invoke_range(text) {
        Some(range) => (&text[..range.start], &text[range.start..]),
        None => (text, ""),
    };
    let shown_body = if let Some(i) = [START, ACP_START]
        .into_iter()
        .filter_map(|m| body.find(m))
        .min()
    {
        format!("{}{}", crate::frame::truncate(&body[..i], max), &body[i..])
    } else {
        crate::frame::truncate(body, max)
    };
    if invoke_tail.is_empty() {
        shown_body
    } else {
        format!("{shown_body}{invoke_tail}")
    }
}

#[cfg(test)]
pub(crate) fn carried(receipt: &str) -> String {
    let data = serde_json::json!({"diff": "metadata".repeat(2000)});
    format!(
        "{}{ACP_START}--- a/f\n+++ b/f\n@@ -1 +1 @@\n-old\n+new\n{ACP_END}",
        native(receipt, Some(&data))
    )
}
#[cfg(test)]
mod tests {
    #[test]
    fn diff_carrier_strip_preserves_receipts_and_ignores_quoted_closers() {
        for receipt in ["receipt", "é receipt\n", ""] {
            let input = carried(receipt);
            assert_eq!(strip(&input), receipt);
            assert_eq!(
                strip(&carry("bounded receipt".into(), &input)),
                "bounded receipt"
            );
        }
        assert!(matches!(strip("ordinary output"), Cow::Borrowed(_)));
        assert_eq!(
            strip(
                "before\n<theuth-diff-result>\n{}\n</theuth-diff-result>\nafter\n<theuth-acp-diff>\nx\n</theuth-acp-diff>\ntail"
            ),
            "before\nafter\ntail"
        );
        let incomplete = "keep\n<theuth-diff-result>\nunclosed";
        assert!(matches!(strip(incomplete), Cow::Borrowed(_)));
        let data = serde_json::json!({"diff": "quoted </theuth-diff-result> then data"});
        assert_eq!(strip(&native("receipt", Some(&data))), "receipt");
        let input = format!("{}\nbetween{}\nafter", carried("before"), carried(""));
        assert_eq!(strip(&input), "before\nbetween\nafter");
        let quoted = "+const OPEN: &str = \"<theuth-diff-result>\";\n+const CLOSE: &str = \"</theuth-diff-result>\";";
        assert!(matches!(strip(quoted), Cow::Borrowed(_)));
        assert_eq!(strip(&carried(quoted)), quoted);
    }

    use super::*;
    use serde_json::json;

    #[test]
    fn acp_native_diff_carrier_survives_display_cap() {
        let data = json!({"files": [{"path": "a.rs", "snapshot": "abcd1234", "diff": format!("--- a/a.rs\n+++ b/a.rs\n@@ -1 +1 @@\n-{}\n+new\n", "old".repeat(1000))}]});
        let full = native("moved lines", Some(&data));
        let shown = display(&full, 20);
        let payload = shown
            .split_once(START)
            .unwrap()
            .1
            .strip_suffix(END)
            .unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(payload).unwrap(),
            data
        );
        assert!(shown.starts_with("moved lines"));
        assert_eq!(native("ordinary output", None), "ordinary output");
    }
}
