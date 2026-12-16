using System.Text.Json.Serialization;

namespace Theuth.Companion.Rpc;

/// <summary>One binary occurrence on a history row (<c>ContextAttachment</c> in <c>crates/agent/src/context.rs</c>).</summary>
public sealed record HistoryAttachment
{
    public string? Name { get; init; }
    public string? Mime { get; init; }
    public string? Path { get; init; }
    public bool? Removed { get; init; }
}

/// <summary>Vision consultation metadata (<c>VisionNote</c> in <c>crates/agent/src/vision.rs</c>).</summary>
public sealed record HistoryVision
{
    public string VisionModel { get; init; } = "";
    public ValueList<JsonValue>? Observations { get; init; }
}

/// <summary>Context membership of a history row (<c>ContextEntry</c> in <c>crates/agent/src/context.rs</c>).</summary>
public sealed record HistoryContext
{
    public bool? Removed { get; init; }
    public string? At { get; init; }
    public ValueList<HistoryAttachment>? Attachments { get; init; }
    public HistoryVision? Vision { get; init; }
}

/// <summary>Peer provenance (<c>PeerOrigin</c> in <c>crates/agent/src/communication.rs</c>).</summary>
public sealed record HistoryPeer
{
    public string From { get; init; } = "";
    public string? ContactMode { get; init; }
}

/// <summary>Messaging channel origin (<c>ChannelOrigin</c> in <c>crates/agent/src/communication.rs</c>).</summary>
public sealed record HistoryChannel
{
    public string Via { get; init; } = "";
    public string Chat { get; init; } = "";
    public string? Title { get; init; }
    public string? From { get; init; }
}

/// <summary>One advisor note (<c>AdvisoryNote</c> in <c>crates/agent/src/lib.rs</c>).</summary>
public sealed record HistoryAdvisoryNote
{
    public string Severity { get; init; } = "";
    public string Note { get; init; } = "";
}

/// <summary>Typed advisor card (<c>Advisory</c> in <c>crates/agent/src/lib.rs</c>).</summary>
public sealed record HistoryAdvisory
{
    public ValueList<HistoryAdvisoryNote>? Notes { get; init; }
    public string? Kind { get; init; }
    public string? Question { get; init; }
    public long? AtMs { get; init; }
}

/// <summary>Typed session move record (<c>SessionMoved</c> in <c>crates/agent/src/lib.rs</c>).</summary>
public sealed record HistoryMoved
{
    public string? To { get; init; }
    public string? From { get; init; }
    public string? Os { get; init; }
    public string? OsName { get; init; }
    public string? Arch { get; init; }
    public string? Host { get; init; }
    public string? Cwd { get; init; }
    public bool? CwdMissing { get; init; }
    public string? CwdWas { get; init; }
    public string? At { get; init; }
    public string? Reason { get; init; }
    public uint? JobsLeft { get; init; }
    public string? Runtime { get; init; }
    public string? Approvals { get; init; }
    public bool? Messaging { get; init; }
    public bool? Pending { get; init; }
}

/// <summary>
/// 189w + Lane 1 parity: one entry of <c>load_session</c>'s <c>history</c> (<c>HistoryEntry</c>, crates/agent/src/lib.rs, tagged by
/// <c>role</c>). All extended fields are optional so older engines decode cleanly.
/// </summary>
public sealed record TranscriptEntry
{
    public string Role { get; init; } = "";

    /// <summary>The row's text; null for a tool card (it has none).</summary>
    public string? Text { get; init; }

    /// <summary>
    /// A user row that opens a turn: its own seq. An assistant row: the seq of the user row that opened the turn it belongs to
    /// (design 29 §4.3). Null for a steer, a harness note and every other role. <c>TurnStarted.turn_seq</c> is the same number.
    /// </summary>
    public long? Turn { get; init; }

    public string? Name { get; init; }
    public JsonValue? Args { get; init; }
    public HistoryContext? Context { get; init; }
    public HistoryPeer? Peer { get; init; }
    public HistoryVision? Vision { get; init; }
    public HistoryChannel? Channel { get; init; }

    /// <summary>Tool result tuple <c>(output, is_error)</c> decoded tolerantly as a heterogeneous JSON array.</summary>
    public ValueList<JsonValue>? Result { get; init; }

    public ulong? ThinkingMs { get; init; }
    public uint? Epoch { get; init; }
    public string? Style { get; init; }
    public string? Summary { get; init; }
    public HistoryAdvisory? Advisory { get; init; }
    public HistoryMoved? Moved { get; init; }

    /// <summary>The tool result's output string (<c>result[0]</c>), when present.</summary>
    [JsonIgnore]
    public string? ResultOutput => Result is { Count: > 0 } && Result[0] is JsonValue.String s ? s.Value : null;

    /// <summary>The tool result's error flag (<c>result[1]</c>), when present.</summary>
    [JsonIgnore]
    public bool? ResultIsError => Result is { Count: >= 2 } && Result[1] is JsonValue.Bool b ? b.Value : null;
}

/// <summary>
/// 189w: <c>load_session</c>'s reply (<c>Loaded</c>, crates/agent/src/lib.rs:1264) — the part the Ask catch-up reads: the last
/// entries of the transcript (an in-flight round is not stored yet) and whether a turn is in flight.
/// </summary>
public sealed record SessionTail
{
    public ValueList<TranscriptEntry> History { get; init; } = new();

    /// <summary>A turn is in flight; its events keep streaming.</summary>
    public bool Running { get; init; }
}
