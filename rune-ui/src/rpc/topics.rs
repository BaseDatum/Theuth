//! Subscription metadata and versioned/legacy topic routing (port of `rpc/topics.ts`).

use std::collections::HashSet;

use serde_json::Value;

/// Subscription wire metadata (matching OpenRPC `x-theuth.subscriptions`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SubscriptionMeta {
    pub subscribe: &'static str,
    pub unsubscribe: &'static str,
    pub notification: &'static str,
}

/// Known JSON-RPC subscriptions declared in `openrpc-v1.json`.
pub const SUBSCRIPTIONS: &[SubscriptionMeta] = &[
    SubscriptionMeta {
        subscribe: "subscribe_events",
        unsubscribe: "unsubscribe_events",
        notification: "subscribe_events",
    },
    SubscriptionMeta {
        subscribe: "subscribe_topics",
        unsubscribe: "unsubscribe_topics",
        notification: "subscribe_topics",
    },
    SubscriptionMeta {
        subscribe: "subscribe_pty",
        unsubscribe: "unsubscribe_pty",
        notification: "subscribe_pty",
    },
    SubscriptionMeta {
        subscribe: "subscribe_shell",
        unsubscribe: "unsubscribe_shell",
        notification: "subscribe_shell",
    },
    SubscriptionMeta {
        subscribe: "subscribe_file_view",
        unsubscribe: "unsubscribe_file_view",
        notification: "subscribe_file_view",
    },
    SubscriptionMeta {
        subscribe: "cell_attach",
        unsubscribe: "cell_detach",
        notification: "cell_attach",
    },
    SubscriptionMeta {
        subscribe: "deck_subscribe",
        unsubscribe: "deck_unsubscribe",
        notification: "deck_subscribe",
    },
    SubscriptionMeta {
        subscribe: "doc_subscribe",
        unsubscribe: "doc_unsubscribe",
        notification: "doc_subscribe",
    },
];

/// Look up subscription wire metadata by subscribe method name.
pub fn subscription_meta(method: &str) -> Option<&'static SubscriptionMeta> {
    SUBSCRIPTIONS.iter().find(|s| s.subscribe == method)
}

/// A validated topic event envelope (`<topic>@<version>` + unwrapped inner event object).
#[derive(Clone, Debug)]
pub struct TopicEvent {
    pub key: String,
    pub event: Value,
}

/// Parse and structurally validate one `subscribe_topics` notification payload
/// (`{ topic: string, version: positive int, event: object }`).
///
/// Unknown topics (not present in `known_topics`, when provided) are ignored silently
/// for forward compatibility without invoking `malformed`.
pub fn read_topic(
    value: &Value,
    known_topics: Option<&HashSet<String>>,
    malformed: &mut dyn FnMut(),
) -> Option<TopicEvent> {
    let Some(obj) = value.as_object() else {
        malformed();
        return None;
    };
    let Some(topic) = obj.get("topic").and_then(Value::as_str) else {
        malformed();
        return None;
    };
    let Some(version) = obj.get("version").and_then(Value::as_u64) else {
        malformed();
        return None;
    };
    if version == 0 {
        malformed();
        return None;
    }
    let key = format!("{topic}@{version}");
    if let Some(known) = known_topics
        && !known.contains(&key)
    {
        return None;
    }
    let Some(event) = obj.get("event") else {
        malformed();
        return None;
    };
    if !event.is_object() {
        malformed();
        return None;
    }
    Some(TopicEvent {
        key,
        event: event.clone(),
    })
}

/// Parse one legacy unwrapped `subscribe_events` notification payload (`{ type: string, ... }`).
///
/// Maps unambiguous legacy event tags to their canonical `<topic>@1` key while still
/// returning a best-effort `"legacy@1"` key for any other valid `{ type: string }` payload
/// so callers deserializing `crate::wire::Event` receive every event.
pub fn read_legacy(value: &Value, malformed: &mut dyn FnMut()) -> Option<TopicEvent> {
    let Some(obj) = value.as_object() else {
        malformed();
        return None;
    };
    let Some(tag) = obj.get("type").and_then(Value::as_str) else {
        malformed();
        return None;
    };
    let key = legacy_topic_for_tag(tag).unwrap_or("legacy@1");
    Some(TopicEvent {
        key: key.to_owned(),
        event: value.clone(),
    })
}

fn legacy_topic_for_tag(tag: &str) -> Option<&'static str> {
    match tag {
        "PendingPrompts" | "Lagged" => Some("rpc.stream@1"),
        "TurnStarted"
        | "TextDelta"
        | "ReasoningDelta"
        | "ReasoningDone"
        | "ToolCallPending"
        | "ToolCallProgress"
        | "ToolCallStarted"
        | "ToolCallFinished"
        | "TurnFinished"
        | "Error"
        | "InputQueued"
        | "InputInjected"
        | "InputCancelled"
        | "SubagentSpawned"
        | "StreamForked"
        | "ObservedChildChanged"
        | "TitleChanged"
        | "Compacting"
        | "Compacted"
        | "ContextChanged"
        | "SessionDeleted"
        | "SessionClosing"
        | "ModelUsageChanged"
        | "SessionMetadataChanged"
        | "SessionOwnerChanged"
        | "AdvisorChanged"
        | "KnowledgeHarvesterChanged"
        | "Suggestions"
        | "StatusChanged"
        | "TodoChanged"
        | "TurnResumed"
        | "ResumeReport"
        | "TurnSuspended"
        | "Harvesting"
        | "Harvested"
        | "VisionProgress"
        | "AdvisoryAdded"
        | "BrowserShowLive" => Some("agent.events@1"),
        "ProjectsChanged" => Some("agent.projects@1"),
        "EndlessProgress" => Some("agent.endless-progress@1"),
        "LoginFinished" => Some("agent.login@1"),
        "CommunicationChanged" => Some("agent.communication@1"),
        "PeerMessageChanged" => Some("agent.peer-message@1"),
        "PeerDelivered" => Some("agent.peer-delivered@1"),
        "McpProgress" => Some("tools.mcp-progress@1"),
        "ApprovalsChanged" => Some("tools.approvals-changed@1"),
        "ApprovalRequested" => Some("tools.approval-requested@1"),
        "ApprovalResolved" => Some("tools.approval-resolved@1"),
        "AskRequested" => Some("tools.ask-requested@1"),
        "AskResolved" => Some("tools.ask-resolved@1"),
        "JobStarted" | "JobOutput" | "JobScreen" | "JobIdle" | "JobFinished" => {
            Some("tools.jobs@1")
        }
        "ReminderSet" | "ReminderFired" | "ReminderCancelled" => Some("tools.reminders@1"),
        "KnowledgeChanged" => Some("knowledge.changed@1"),
        "ArtifactShown" => Some("artifact.shown@1"),
        "DocumentChanged" => Some("document.changed@1"),
        "SecretsChanged"
        | "SecretRequested"
        | "SecretResolved"
        | "SecretsRotation"
        | "ExternalUnlockRequested"
        | "ExternalUnlockResolved" => Some("secrets.events@1"),
        "A2aChanged" => Some("a2a.changed@1"),
        "PluginState" | "PluginsChanged" => Some("plugins.ui@1"),
        "EnvironmentsChanged" | "SessionEnvironmentsChanged" | "LoginState" => {
            Some("environments.changed@1")
        }
        _ => None,
    }
}
