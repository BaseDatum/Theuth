//! Plain-text status rendering and indicator mapping for TUI, agent tools, and diagnostics.

use crate::contract::{ChannelState, IMessageStatus, strings};

const MAX_LABEL_CHARS: usize = 16;
const MAX_TOOLTIP_CHARS: usize = 200;

fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_owned()
    } else if max_chars > 1 {
        let mut out: String = s.chars().take(max_chars - 1).collect();
        out.push('…');
        out
    } else {
        s.chars().take(max_chars).collect()
    }
}

fn format_cert_days(days: Option<i64>) -> String {
    match days {
        Some(d) => format!("{d}d"),
        None => "n/a".to_owned(),
    }
}

fn active_handle(status: &IMessageStatus) -> &str {
    status
        .self_handle
        .as_deref()
        .filter(|h| !h.is_empty())
        .or(match &status.state {
            ChannelState::Connected { handle } if !handle.is_empty() => Some(handle.as_str()),
            _ => None,
        })
        .unwrap_or("None")
}

/// Concise human-readable description of a [`ChannelState`].
#[must_use]
pub fn phase_summary(state: &ChannelState) -> String {
    match state {
        ChannelState::Unconfigured => "Not signed in".to_owned(),
        ChannelState::AwaitingTwoFactor { .. } => {
            "Waiting for 6-digit Apple ID verification code".to_owned()
        }
        ChannelState::NeedsRegistration { handles, .. } => {
            if handles.is_empty() {
                "Signed in — complete one-time SEP BAA device registration".to_owned()
            } else {
                format!(
                    "Signed in — complete one-time SEP BAA registration (handles: {})",
                    handles.join(", ")
                )
            }
        }
        ChannelState::Connecting => "Connecting to Apple APNs courier".to_owned(),
        ChannelState::Connected { handle } => format!("Connected as {handle}"),
        ChannelState::Disconnected {
            retry_in_secs,
            reason,
        } => format!("Disconnected ({reason}), retrying in {retry_in_secs}s"),
        ChannelState::Blocked { reason } => {
            if reason.is_empty() || reason == strings::APPLE_BLOCKED_HINT {
                strings::APPLE_BLOCKED_HINT.to_owned()
            } else {
                format!("{} (details: {reason})", strings::APPLE_BLOCKED_HINT)
            }
        }
        ChannelState::Error { message } => format!("Error: {message}"),
        ChannelState::DaemonOnly => "Daemon only (run `t --headless`)".to_owned(),
    }
}

/// Map [`ChannelState`] to `(dot, label, tooltip)` for status indicators.
#[must_use]
pub fn status_indicator(state: &ChannelState) -> (&'static str, String, String) {
    let (dot, label, tooltip) = match state {
        ChannelState::Unconfigured => (
            "off",
            "Not signed in",
            "Not signed in — press Sign in with Apple ID".to_owned(),
        ),
        ChannelState::AwaitingTwoFactor { .. } => (
            "warn",
            "2FA needed",
            "Waiting for 6-digit Apple ID verification code".to_owned(),
        ),
        ChannelState::NeedsRegistration { .. } => (
            "warn",
            "Register BAA",
            "Signed in — complete one-time SEP BAA registration".to_owned(),
        ),
        ChannelState::Connecting => (
            "busy",
            "Connecting",
            "Connecting to Apple APNs courier".to_owned(),
        ),
        ChannelState::Connected { handle } => ("ok", "Connected", format!("Connected as {handle}")),
        ChannelState::Disconnected {
            retry_in_secs,
            reason,
        } => (
            "warn",
            "Reconnecting",
            format!("Disconnected ({reason}), retrying in {retry_in_secs}s"),
        ),
        ChannelState::Blocked { .. } => {
            ("error", "Blocked", strings::APPLE_BLOCKED_HINT.to_owned())
        }
        ChannelState::Error { message } => ("error", "Error", message.chars().take(180).collect()),
        ChannelState::DaemonOnly => (
            "off",
            "Daemon only",
            "iMessage only connects in daemon mode (`t --headless`)".to_owned(),
        ),
    };

    (
        dot,
        truncate_chars(label, MAX_LABEL_CHARS),
        truncate_chars(&tooltip, MAX_TOOLTIP_CHARS),
    )
}

/// Render a plain-text status summary (used by `imessage_status` tool and TUI).
#[must_use]
pub fn render_text_fallback(status: &IMessageStatus) -> String {
    let apple_id_display = status
        .apple_id_masked
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or("Not signed in");
    let owner_display = status
        .owner
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or("Not set");
    let baa_display = status
        .baa_signer
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or("Not configured");
    let doctor_summary = if status.doctor.summary.is_empty() {
        format!(
            "ok={} (IDS auth: {}, APNs push: {}, Madrid: {})",
            status.doctor.ok,
            format_cert_days(status.doctor.ids_auth_cert_days),
            format_cert_days(status.doctor.push_cert_days),
            format_cert_days(status.doctor.madrid_cert_days),
        )
    } else {
        format!(
            "{} (IDS auth: {}, APNs push: {}, Madrid: {})",
            status.doctor.summary,
            format_cert_days(status.doctor.ids_auth_cert_days),
            format_cert_days(status.doctor.push_cert_days),
            format_cert_days(status.doctor.madrid_cert_days),
        )
    };

    [
        format!("State: {}", phase_summary(&status.state)),
        format!("Handle: {}", active_handle(status)),
        format!("Apple ID: {apple_id_display}"),
        format!("Owner: {owner_display}"),
        format!("Allowed: {}", status.allowed.len()),
        format!("Bound threads: {}", status.threads.len()),
        format!("BAA signer: {baa_display}"),
        format!("Doctor: {doctor_summary}"),
        format!(
            "Messages: sent={}, received={}",
            status.sent_count, status.received_count
        ),
    ]
    .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract::{DoctorReport, ThreadBinding};

    fn sample_status(state: ChannelState) -> IMessageStatus {
        IMessageStatus {
            state,
            apple_id_masked: Some("a***@example.com".to_owned()),
            self_handle: Some("mailto:alice@example.com".to_owned()),
            owner: Some("mailto:owner@example.com".to_owned()),
            allowed: vec![
                "mailto:friend@example.com".to_owned(),
                "tel:+15550102000".to_owned(),
            ],
            threads: vec![ThreadBinding {
                chat_id: "mailto:owner@example.com".to_owned(),
                session: "sess-1".to_owned(),
                chat_kind: "dm".to_owned(),
                title: None,
                updated_ms: 1_700_000_000_000,
            }],
            doctor: DoctorReport {
                ok: true,
                adi_provisioned: true,
                signed_in: true,
                ids_auth_cert_days: Some(85),
                push_cert_days: Some(300),
                madrid_cert_days: Some(60),
                default_handle: Some("mailto:alice@example.com".to_owned()),
                summary: "All certificates healthy".to_owned(),
            },
            baa_signer: Some("https://baa.internal/sign".to_owned()),
            sent_count: 12,
            received_count: 34,
        }
    }

    fn all_states() -> Vec<ChannelState> {
        vec![
            ChannelState::Unconfigured,
            ChannelState::AwaitingTwoFactor {
                apple_id: "alice@example.com".to_owned(),
            },
            ChannelState::NeedsRegistration {
                apple_id: "alice@example.com".to_owned(),
                handles: vec!["mailto:alice@example.com".to_owned()],
            },
            ChannelState::Connecting,
            ChannelState::Connected {
                handle: "mailto:alice@example.com".to_owned(),
            },
            ChannelState::Disconnected {
                retry_in_secs: 16,
                reason: "courier EOF".to_owned(),
            },
            ChannelState::Blocked {
                reason: "Apple error 6005".to_owned(),
            },
            ChannelState::Error {
                message: "x".repeat(400),
            },
            ChannelState::DaemonOnly,
        ]
    }

    #[test]
    fn status_indicator_respects_label_and_tooltip_length_caps_for_every_state() {
        let mut states = all_states();
        states.push(ChannelState::Connected {
            handle: format!("mailto:{}@example.com", "a".repeat(260)),
        });
        states.push(ChannelState::Disconnected {
            retry_in_secs: 300,
            reason: "r".repeat(300),
        });

        for state in &states {
            let (dot, label, tooltip) = status_indicator(state);
            assert!(
                matches!(dot, "ok" | "busy" | "warn" | "error" | "off"),
                "unexpected dot {dot:?} for {state:?}"
            );
            assert!(
                label.chars().count() <= 16,
                "label too long ({}) for {state:?}: {label:?}",
                label.chars().count()
            );
            assert!(
                tooltip.chars().count() <= 200,
                "tooltip too long ({}) for {state:?}: {tooltip:?}",
                tooltip.chars().count()
            );
        }

        assert_eq!(
            status_indicator(&ChannelState::Unconfigured),
            (
                "off",
                "Not signed in".to_owned(),
                "Not signed in — press Sign in with Apple ID".to_owned()
            )
        );
        assert_eq!(
            status_indicator(&ChannelState::Blocked {
                reason: "6005".to_owned()
            }),
            (
                "error",
                "Blocked".to_owned(),
                strings::APPLE_BLOCKED_HINT.to_owned()
            )
        );
    }

    #[test]
    fn render_text_fallback_includes_owner_and_counts_without_secrets() {
        let status = sample_status(ChannelState::Connected {
            handle: "mailto:alice@example.com".to_owned(),
        });
        let text = render_text_fallback(&status);
        assert!(text.contains("State: Connected as mailto:alice@example.com"));
        assert!(text.contains("Handle: mailto:alice@example.com"));
        assert!(text.contains("Apple ID: a***@example.com"));
        assert!(text.contains("Owner: mailto:owner@example.com"));
        assert!(text.contains("Allowed: 2"));
        assert!(text.contains("Bound threads: 1"));
        assert!(text.contains("All certificates healthy"));
        assert!(text.contains("sent=12"));
        assert!(text.contains("received=34"));
        assert!(!text.to_ascii_lowercase().contains("password"));
    }
}
