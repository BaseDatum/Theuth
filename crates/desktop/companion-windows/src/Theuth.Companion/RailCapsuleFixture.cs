using Theuth.Companion.Rpc;

namespace Theuth.Companion;

/// <summary>
/// <c>--rail-capsule-fixture</c> (a2b8): fake sessions, subagents and project styles for the capsule rail, so its popovers can be shown
/// (Active over 8 rows with a "Show all 11", Pinned, three projects, a running subagent chip, a needs-you row) without the user's own chats.
/// Only the capsule reads it; real engine data is not touched.
/// </summary>
internal static class RailCapsuleFixture
{
    public static bool Enabled { get; } = Environment.GetCommandLineArgs().Contains("--rail-capsule-fixture");

    public static IReadOnlyList<ProjectStyle> Styles { get; } = new[]
    {
        new ProjectStyle { Name = "Theuth", Icon = "Rocket", Color = "carnelian" },
        new ProjectStyle { Name = "Home", Icon = "House", Color = "faience" },
    };

    public static IReadOnlyList<SessionSummary> Sessions(DateTimeOffset now)
    {
        var l = new List<SessionSummary>
        {
            S("a1", "Fix login redirect loop", now.AddMinutes(-1), project: "Theuth", pinned: true, running: true),
            S("a1s1", "tests", now.AddMinutes(-1), parent: "a1", running: true),
            S("a1s2", "lint", now.AddMinutes(-1), parent: "a1", running: true),
            S("a2", "Approve the schema migration", now.AddMinutes(-3), project: "Theuth"),
            S("a3", "Refactor the rail capsule", now.AddMinutes(-6), project: "Theuth", running: true),
            S("a4", "Plan the Q1 offsite", now.AddMinutes(-14), project: "Home"),
            S("a5", "Benchmark embeddings", now.AddHours(-3), project: "Research", pinned: true),
            S("a6", "Summarise the board meeting", now.AddMinutes(-9), running: true),
        };
        for (int i = 7; i <= 12; i++) l.Add(S($"a{i}", $"Scratch chat {i}", now.AddMinutes(-10 - i), running: true));
        return l;
    }

    public static IReadOnlyList<AgentInfo> Activity(DateTimeOffset now) => new[]
    {
        new AgentInfo { Id = "a2", Name = "", Parent = "", Last = "", WireActivity = new SessionActivity { State = new AgentState(AgentStateKind.Approval, null, "write_file"), Live = true } },
        new AgentInfo { Id = "a4", Name = "", Parent = "", Last = "", FinishedAt = now.AddMinutes(-4), WireActivity = new SessionActivity { State = AgentState.Idle, Live = false } },
    };

    private static SessionSummary S(string id, string title, DateTimeOffset at, string? project = null, bool pinned = false, bool running = false, string? parent = null) => new()
    {
        Id = id, Title = title, Project = project, Pinned = pinned, Running = running, Parent = parent, UpdatedAt = at, Name = parent is null ? null : title,
    };
}
