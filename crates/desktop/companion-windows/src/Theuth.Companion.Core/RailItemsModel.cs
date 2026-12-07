using System.Globalization;
using Theuth.Companion.Rpc;

namespace Theuth.Companion.Core;

public enum RailItemKind { Broadcast, Inbox, NewChat, Agents, Active, Pinned, Project, Settings }

public enum RailGroup { Top, Middle, Bottom }

/// <summary>A popover row's dot: running (green, pulses) · needs you (accent) · idle (hollow) · finished (muted).</summary>
public enum RailRowStatus { Running, NeedsYou, Idle, Finished }

public sealed record RailSubagentChip(string Id, string Name);

public sealed record RailChatRow(string Id, string Title, RailRowStatus Status, bool Pinned, string? Project,
    ValueList<RailSubagentChip> RunningSubagents, int RunningSubagentCount, DateTimeOffset? UpdatedAt, string Age);

/// <summary>What the attention list says about one session (the join the Mac does with <c>AttentionItem</c>): needs you, or finished at <see cref="At"/>.</summary>
public readonly record struct RailAttentionFact(string? Session, bool NeedsYou, bool Finished, DateTimeOffset At);

/// <summary>A popover's content: a header (title, total) and at most <see cref="RailItemsModel.PopoverCap"/> rows; the footer links to the first row's chat, or a new one.</summary>
public sealed record RailPopoverSection(RailItemKind Kind, string Title, string? Project, string? IconName, string? ColorKey,
    ValueList<RailChatRow> Rows, int TotalCount, string? FirstSessionId)
{
    public string? FooterText => TotalCount > 0 ? $"Show all {TotalCount} in theuth →" : null;

    public string EmptyText => Kind == RailItemKind.Active ? "No active chats" : "No chats";

    /// <summary>The "Show all" target: the first chat (<c>theuth://c/&lt;id&gt;</c>) or a new one (<c>theuth://new</c>) — what the Mac's <c>onShowAll</c> opens.</summary>
    public Uri ShowAllUrl => FirstSessionId is { } s ? DeepLink.Session(s) : DeepLink.New;
}

/// <summary>One cell of the capsule (Mac <c>RailPills.Item</c>).</summary>
public sealed record RailCapsuleItem(RailItemKind Kind, RailGroup Group, string Label, string Tooltip, int Badge, bool RunningDot,
    string? IconName, string? ColorKey, RailPopoverSection? Popover, string? ProjectName = null)
{
    public string Id => Kind == RailItemKind.Project ? "project:" + ProjectName : Kind switch
    {
        RailItemKind.Broadcast => "broadcast", RailItemKind.Inbox => "inbox", RailItemKind.NewChat => "newChat", RailItemKind.Agents => "agents",
        RailItemKind.Active => "active", RailItemKind.Pinned => "pinned", _ => "settings",
    };

    /// <summary>"99+" above 99, nothing at 0.</summary>
    public string? BadgeText => RailItemBadge.Text(Badge);

    public bool HasPopover => Popover is not null;
}

/// <summary>The single-capsule rail (Mac <c>RailPills</c> in <c>RailPillsModel.swift</c>): Broadcast · Inbox · New chat · Agents | Active · Pinned (if any) · ≤ 3 Projects | Settings.</summary>
public sealed record RailCapsuleModel(ValueList<RailCapsuleItem> Items, int NeedsYouCount, int RunningCount)
{
    public RailCapsuleItem? Item(string id) => Items.FirstOrDefault(i => i.Id == id);

    public IEnumerable<RailCapsuleItem> In(RailGroup g) => Items.Where(i => i.Group == g);

    /// <summary>The capsule's height in epx: padding + cells + gaps + two separators (the Mac's <c>capsuleHeight</c>).</summary>
    public double CapsuleHeight
    {
        get
        {
            double n = Items.Count;
            return 16 + n * RailItemsModel.CellSize + Math.Max(0, n - 1) * RailItemsModel.CellGap + 2 * 9;
        }
    }

    public static RailCapsuleModel Empty { get; } = RailItemsModel.Derive(0, 0, Array.Empty<RailAttentionFact>(), Array.Empty<SessionSummary>(), Array.Empty<AgentInfo>(), Array.Empty<ProjectStyle>(), DateTimeOffset.UnixEpoch);
}

public static class RailItemsModel
{
    public const double Width = 46;
    public const double CellSize = 32;
    public const double CellGap = 2;
    public const int MaxProjects = 3;
    public const int PopoverCap = 8;
    public static readonly TimeSpan RecentFinishWindow = TimeSpan.FromMinutes(30);

    /// <summary>Compact relative age for popover rows: "now", "4m", "2h", "2d".</summary>
    public static string CompactAge(DateTimeOffset? date, DateTimeOffset now)
    {
        if (date is not { } d) return "";
        int s = Math.Max(0, (int)(now - d).TotalSeconds);
        if (s < 60) return "now";
        if (s < 3600) return (s / 60).ToString(CultureInfo.InvariantCulture) + "m";
        if (s < 86_400) return (s / 3600).ToString(CultureInfo.InvariantCulture) + "h";
        return (s / 86_400).ToString(CultureInfo.InvariantCulture) + "d";
    }

    /// <summary>The attention items the capsule joins on: which sessions need you, and when each last finished.</summary>
    public static IReadOnlyList<RailAttentionFact> Facts(IEnumerable<AttentionItem> items) =>
        items.Select(i => new RailAttentionFact(i.Session, i.Kind.NeedsYou, i.Kind.Tag == AttentionKindTag.Finished, i.WaitingSince)).ToList();

    private sealed record Eval(SessionSummary S, RailChatRow Row, bool IsActive, bool IsRunning, DateTimeOffset Sort);

    public static RailCapsuleModel Derive(int needsYouCount, int workingCount, IReadOnlyList<RailAttentionFact> facts,
        IReadOnlyList<SessionSummary> sessions, IReadOnlyList<AgentInfo> activity, IReadOnlyList<ProjectStyle> styles, DateTimeOffset now)
    {
        var needsYouSessions = new HashSet<string>(facts.Where(f => f.NeedsYou && f.Session is not null).Select(f => f.Session!), StringComparer.Ordinal);
        var finishedAt = new Dictionary<string, DateTimeOffset>(StringComparer.Ordinal);
        foreach (var f in facts.Where(f => f.Finished && f.Session is not null))
            if (!finishedAt.TryGetValue(f.Session!, out var prev) || f.At > prev) finishedAt[f.Session!] = f.At;

        var activityById = new Dictionary<string, AgentInfo>(StringComparer.Ordinal);
        foreach (var a in activity) activityById.TryAdd(a.Id, a);
        var parentById = new Dictionary<string, string>(StringComparer.Ordinal);
        foreach (var s in sessions) if (s.Parent is { Length: > 0 } p) parentById.TryAdd(s.Id, p);
        foreach (var a in activity) if (a.Parent.Length > 0) parentById.TryAdd(a.Id, a.Parent);

        string RootId(string id)
        {
            var cur = id;
            for (int i = 0; i < 16 && parentById.TryGetValue(cur, out var p) && p.Length > 0; i++) cur = p;
            return cur;
        }

        var subs = new Dictionary<string, List<RailSubagentChip>>(StringComparer.Ordinal);
        var seen = new HashSet<string>(StringComparer.Ordinal);
        foreach (var s in sessions.Where(s => s.Parent is not null && !s.Archived && s.Running))
        {
            var label = !string.IsNullOrEmpty(s.Name) ? s.Name! : s.Title.Length == 0 ? Prefix(s.Id) : s.Title;
            Add(subs, RootId(s.Id), new RailSubagentChip(s.Id, label));
            seen.Add(s.Id);
        }
        foreach (var a in activity.Where(a => a.Parent.Length > 0 && a.Activity.Live && a.Activity.State.Kind == AgentStateKind.Running && !seen.Contains(a.Id)))
        {
            Add(subs, RootId(a.Id), new RailSubagentChip(a.Id, a.Name.Length == 0 ? Prefix(a.Id) : a.Name));
            seen.Add(a.Id);
        }

        Eval Info(SessionSummary s)
        {
            activityById.TryGetValue(s.Id, out var act);
            subs.TryGetValue(s.Id, out var chips);
            chips ??= new();
            int subCount = Math.Max(chips.Count, act?.Activity.Children ?? 0);
            bool awaiting = act?.Activity.State.Kind is AgentStateKind.Approval or AgentStateKind.Awaiting;
            bool needs = needsYouSessions.Contains(s.Id) || awaiting;
            bool running = s.Running || (act?.Activity is { Live: true } la && la.State.Kind == AgentStateKind.Running) || subCount > 0;
            DateTimeOffset? lastFinished = s.FinishedAt ?? act?.FinishedAt ?? (finishedAt.TryGetValue(s.Id, out var fa) ? fa : null);
            bool recent = lastFinished is { } lf && now - lf <= RecentFinishWindow && now - lf >= TimeSpan.FromSeconds(-60);
            var status = needs ? RailRowStatus.NeedsYou : running ? RailRowStatus.Running : recent ? RailRowStatus.Finished
                : act?.Activity.Live == true ? RailRowStatus.Idle : lastFinished is not null ? RailRowStatus.Finished : RailRowStatus.Idle;
            var title = s.Title.Trim().Length > 0 ? s.Title.Trim() : (s.Name ?? "Untitled chat");
            var ts = s.UpdatedAt ?? lastFinished; // fix 4, Mac RailPillsModel.swift:302,328: age = updatedAt ?? lastFinished (lastFinished starts at finishedAt)
            var row = new RailChatRow(s.Id, title, status, s.Pinned, s.Project, chips.ToValueList(), subCount, ts, CompactAge(ts, now));
            return new Eval(s, row, needs || running || recent, running, ts ?? DateTimeOffset.MinValue);
        }

        var evaluated = sessions.Where(s => s.Parent is null && s.Desk is null && !s.Archived).Select(Info).ToList();
        static int Rank(RailRowStatus s) => s switch { RailRowStatus.NeedsYou => 0, RailRowStatus.Running => 1, RailRowStatus.Finished => 2, _ => 3 };
        static int Newest(Eval a, Eval b) => b.Sort.CompareTo(a.Sort) is var c && c != 0 ? c : string.CompareOrdinal(a.S.Id, b.S.Id);

        var active = evaluated.Where(e => e.IsActive).ToList();
        active.Sort((a, b) => Rank(a.Row.Status) is var ra && Rank(b.Row.Status) is var rb && ra != rb ? ra.CompareTo(rb) : Newest(a, b));
        var activeRows = active.Select(e => e.Row).ToList();
        int runningSessions = Math.Max(evaluated.Count(e => e.IsRunning), workingCount);
        bool anyRunning = runningSessions > 0 || sessions.Any(s => !s.Archived && s.Running);

        var pinned = evaluated.Where(e => e.S.Pinned).ToList();
        pinned.Sort(Newest);
        var pinnedRows = pinned.Select(e => e.Row).ToList();

        var projects = evaluated.Where(e => !string.IsNullOrWhiteSpace(e.S.Project))
            .GroupBy(e => e.S.Project!.Trim(), StringComparer.Ordinal)
            .Select(g => { var l = g.ToList(); l.Sort(Newest); return (Name: g.Key, Latest: l[0].Sort, Rows: l.Select(e => e.Row).ToList()); })
            .OrderByDescending(p => p.Latest).ThenBy(p => p.Name, StringComparer.OrdinalIgnoreCase).ThenBy(p => p.Name, StringComparer.Ordinal)
            .Take(MaxProjects).ToList();

        static string Tip(string title, int n) => n == 0 ? title : $"{title} · {n} {(n == 1 ? "chat" : "chats")}";
        RailPopoverSection Section(RailItemKind k, string title, string? project, string? icon, string? color, List<RailChatRow> rows) =>
            new(k, title, project, icon, color, rows.Take(PopoverCap).ToValueList(), rows.Count, rows.FirstOrDefault()?.Id);

        var items = new List<RailCapsuleItem>
        {
            new(RailItemKind.Broadcast, RailGroup.Top, "Broadcast", "Broadcast", 0, false, null, null, null),
            new(RailItemKind.Inbox, RailGroup.Top, "Inbox", needsYouCount > 0 ? $"Inbox · {needsYouCount} need you" : "Inbox", Math.Max(0, needsYouCount), false, null, null, null),
            new(RailItemKind.NewChat, RailGroup.Top, "New chat", "New chat", 0, false, null, null, null),
            new(RailItemKind.Agents, RailGroup.Top, "Agents", "Agents", 0, false, null, null, null),
            new(RailItemKind.Active, RailGroup.Middle, "Active", Tip("Active", activeRows.Count), 0, anyRunning, null, null,
                Section(RailItemKind.Active, "Active", null, null, null, activeRows)),
        };
        if (pinnedRows.Count > 0)
            items.Add(new(RailItemKind.Pinned, RailGroup.Middle, "Pinned", Tip("Pinned", pinnedRows.Count), 0, pinnedRows.Any(r => r.RunningSubagentCount > 0), null, null,
                Section(RailItemKind.Pinned, "Pinned", null, null, null, pinnedRows)));
        foreach (var p in projects)
        {
            var st = styles.FirstOrDefault(x => x.Name == p.Name) ?? styles.FirstOrDefault(x => string.Equals(x.Name, p.Name, StringComparison.OrdinalIgnoreCase));
            items.Add(new(RailItemKind.Project, RailGroup.Middle, p.Name, Tip(p.Name, p.Rows.Count), 0, p.Rows.Any(r => r.RunningSubagentCount > 0), st?.Icon, st?.Color,
                Section(RailItemKind.Project, p.Name, p.Name, st?.Icon, st?.Color, p.Rows), p.Name));
        }
        items.Add(new(RailItemKind.Settings, RailGroup.Bottom, "Settings", "Settings", 0, false, null, null, null));
        return new RailCapsuleModel(items.ToValueList(), needsYouCount, runningSessions);
    }

    private static string Prefix(string id) => id.Length <= 8 ? id : id[..8];

    private static void Add(Dictionary<string, List<RailSubagentChip>> d, string k, RailSubagentChip c)
    {
        if (!d.TryGetValue(k, out var l)) d[k] = l = new();
        l.Add(c);
    }
}
