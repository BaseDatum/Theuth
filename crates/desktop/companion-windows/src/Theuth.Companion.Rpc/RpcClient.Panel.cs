using System.Text.Json.Serialization;

namespace Theuth.Companion.Rpc;

/// <summary>a2b8 stage 2: <c>broadcast</c> outcome per recipient (<c>BroadcastOutcome</c>, lib.rs, tagged by <c>outcome</c>: started · queued · skipped · failed).</summary>
public sealed record BroadcastOutcome
{
    [JsonPropertyName("outcome")] public string Outcome { get; init; } = "";
    public string? Reason { get; init; }
    public string? Error { get; init; }
    public bool Sent => Outcome is "started" or "queued";
}

public sealed record BroadcastRow
{
    public string Session { get; init; } = "";
    public string Title { get; init; } = "";
    public string? Parent { get; init; }
    public BroadcastOutcome Outcome { get; init; } = new();
}

/// <summary><c>broadcast</c> reply (<c>BroadcastReceipt</c>): one row per resolved session.</summary>
public sealed record BroadcastReceipt
{
    public string Id { get; init; } = "";
    public ValueList<BroadcastRow> Rows { get; init; } = new();
    public int SentCount => Rows.Count(r => r.Outcome.Sent);
}

/// <summary><c>create_session</c> reply (<c>SessionOpen</c>): the opened session and its root.</summary>
public sealed record SessionOpen
{
    public string Session { get; init; } = "";
    public string Root { get; init; } = "";
}

/// <summary>a2b8 stage 2: the calls the panel's new-chat and broadcast modes make (Mac RpcClient.swift:319-331; engine rpc_turns.rs:111, rpc_sessions.rs:25,106).</summary>
public sealed partial class RpcClient
{
    /// <summary><c>create_session({project})</c> → <see cref="SessionOpen"/> (hub / newer engines; callers fall back to <see cref="NewSessionAsync"/>).</summary>
    public Task<SessionOpen> CreateSessionAsync(string? project) =>
        CallAsync<SessionOpen>("create_session", new Dictionary<string, object?> { ["project"] = project });

    /// <summary><c>new_session()</c> → the new session id.</summary>
    public Task<string> NewSessionAsync() => CallAsync<string>("new_session");

    /// <summary><c>set_session_project(session, project)</c>.</summary>
    public Task SetSessionProjectAsync(string session, string? project) => CallRawAsync("set_session_project", session, project);

    /// <summary><c>broadcast({targets:{kind:running|roots|sessions,ids?}, text, files, dry_run})</c>; <paramref name="kind"/> is <c>running</c> or <c>roots</c>, or <c>sessions</c> with <paramref name="ids"/>.</summary>
    public Task<BroadcastReceipt> BroadcastAsync(string kind, IReadOnlyList<string>? ids, string text, bool dryRun = false)
    {
        var targets = new Dictionary<string, object?> { ["kind"] = kind };
        if (ids is not null) targets["ids"] = ids.ToArray();
        return CallAsync<BroadcastReceipt>("broadcast", new Dictionary<string, object?> { ["targets"] = targets, ["text"] = text, ["files"] = Array.Empty<string>(), ["dry_run"] = dryRun });
    }
}
