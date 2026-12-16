using Theuth.Companion.Rpc;

namespace Theuth.Companion.Core;

/// <summary>The four pills of the 149 rail (design 149 §3.1, D1; Windows form §7.4 #2), top to bottom.</summary>
public enum RailPillKind { Inbox, Agents, Actions, More }

/// <summary>One dot on the agents pill: a live agent (or a session that needs you). <see cref="Hollow"/> = owned elsewhere (E7 fallback).</summary>
public sealed record AgentDot(string Id, MarkState State, string Label, string Detail, string? Session, bool Hollow)
{
    public bool Gold => State.Kind == MarkStateKind.NeedsYou;
    public bool Spins => State.Kind == MarkStateKind.Working;
}

/// <summary>What the rail draws (Swift <c>RailPillsModel</c>): the inbox count, the agent dots, the actions pill's recording state.</summary>
public sealed record RailPills
{
    /// <summary>Gold badge on the inbox pill when &gt; 0 (gold only then, 149 §3.1).</summary>
    public required int InboxCount { get; init; }

    public bool InboxGold => InboxCount > 0;

    /// <summary>false → a carnelian 4 epx dot on the inbox pill (today's <c>RailPanel.swift:148-156</c>).</summary>
    public required bool Connected { get; init; }

    /// <summary>≤ <see cref="RailPillsModel.MaxDots"/> dots, needs-you first, then working · idle · finished · error · lapsed.</summary>
    public required ValueList<AgentDot> Dots { get; init; }

    /// <summary>Dots beyond the cap, drawn as <c>+N</c> under the last dot.</summary>
    public required int Overflow { get; init; }

    /// <summary>The Ask bar (or a row mic) records: the actions pill shows the level bars instead of the mic glyph.</summary>
    public required bool Recording { get; init; }

    /// <summary>The last <c>DictationLevel</c> packet, oldest first (one bar per value, newest right, D8).</summary>
    public required ValueList<float> Levels { get; init; }

    /// <summary>Any agent works, including those beyond the dot cap (the agents pill's running dot, the Mac's <c>anyRunning</c>).</summary>
    public bool AnyWorking { get; init; }

    /// <summary>The hovered dot's id (grows 1.4×, 120 ms) or null.</summary>
    public string? Hovered { get; init; }

    /// <summary>Nothing needs you and nothing works: the collapse rule (<see cref="RailCollapse"/>) may fold the stack to the sliver.</summary>
    public required bool Quiet { get; init; }

    public static RailPills Empty { get; } = new()
    {
        InboxCount = 0, Connected = false, Dots = new(), Overflow = 0, Recording = false, Levels = new(), Quiet = true,
    };
}

/// <summary>Geometry of the pill stack in effective pixels (D1: 52 pt capsules, 12 pt gaps; the Mac's points are Windows' epx).</summary>
public readonly record struct PillSlot(RailPillKind Kind, double Top, double Height);

/// <summary>A pill's rectangle inside the stack, from (0, 0) at the stack's top-left (effective px). The vertical stack is today's; Top lays the same pills along x.</summary>
public readonly record struct PillRect(RailPillKind Kind, double X, double Y, double Width, double Height);

public static class RailPillsModel
{
    public const double PillWidth = 52;
    public const double Gap = 12;
    public const double Radius = 26;
    public const double MoreHeight = 44;
    public const double DotSize = 12;
    public const double DotGap = 12;
    public const double DotPad = 14;
    public const int MaxDots = 12;

    /// <summary>Hover grow (<c>scaleEffect(1.4)</c>, 120 ms).</summary>
    public const double HoverScale = 1.4;
    public const int HoverMs = 120;

    /// <summary>The working arc's period (0.38 s); under Reduce Motion the rail keeps the opacity beat instead.</summary>
    public const double SpinnerSeconds = 0.38;

    /// <summary>Room around the stack so a hovered dot's 1.4× grow is not clipped by the window: the window is <see cref="PillWidth"/> + 2 × this.</summary>
    public const double Margin = 6;

    public static double WindowWidth => PillWidth + 2 * Margin;

    /// <summary>
    /// Pills from the rail (<see cref="RailModel.Derive"/> unchanged): one dot per agent / live session — gold when an item
    /// needs you for that session (a needs-you mark and an agent mark of one session fold into one gold dot), spinner when
    /// working, hollow when <paramref name="remoteSessions"/> owns it. Needs-you first, then the agent zone's order.
    /// <para>149 recheck N2 (§3.1): a needs-you item with no session (a hire proposal, a seeded or engine-level item) is not an
    /// agent — it counts in the inbox badge only, never as a dot; the Mac's <c>RailPills.derive</c> still carries every mark.</para>
    /// </summary>
    public static RailPills Derive(Rail rail, bool connected, bool recording, IReadOnlyList<float>? levels,
        string? hovered = null, IReadOnlySet<string>? remoteSessions = null)
    {
        var dots = new List<AgentDot>();
        var seen = new HashSet<string>(StringComparer.Ordinal);
        foreach (var m in rail.NeedsYou)
        {
            if (m.Session is not { } s) continue; // inbox only (N2)
            if (!seen.Add(s)) continue;
            dots.Add(new AgentDot(m.Id, m.State, m.Label, m.Detail, m.Session, false));
        }
        foreach (var m in rail.Agents)
        {
            if (m.Session is { } s && !seen.Add(s)) continue; // the needs-you dot already stands for this session
            bool hollow = m.Session is { } rs && remoteSessions is not null && remoteSessions.Contains(rs);
            dots.Add(new AgentDot(m.Id, m.State, m.Label, m.Detail, m.Session, hollow));
        }
        int overflow = rail.Overflow + Math.Max(0, dots.Count - MaxDots);
        return new RailPills
        {
            InboxCount = rail.NeedsYouCount,
            Connected = connected,
            Dots = dots.Take(MaxDots).ToValueList(),
            Overflow = overflow,
            AnyWorking = rail.WorkingCount > 0 || dots.Any(d => d.Spins), // the rail caps its marks at 12; WorkingCount covers every agent
            Recording = recording,
            Levels = (levels ?? Array.Empty<float>()).ToValueList(),
            Hovered = hovered,
            Quiet = rail.Quiet,
        };
    }

    /// <summary>The agents pill grows with its dots (≥ a 52 epx circle; the pill stays when there are no agents, 149 §3.1).</summary>
    public static double AgentsPillHeight(int dots, int overflow = 0)
    {
        if (dots <= 0) return PillWidth;
        double h = DotPad * 2 + dots * DotSize + (dots - 1) * DotGap + (overflow > 0 ? DotGap : 0);
        return Math.Max(PillWidth, h);
    }

    /// <summary>Top and height of every pill, top to bottom, from y = 0 (the window's top edge).</summary>
    public static IReadOnlyList<PillSlot> Layout(int dots, int overflow = 0)
    {
        var slots = new List<PillSlot>(4);
        double y = 0;
        void Add(RailPillKind k, double h)
        {
            slots.Add(new PillSlot(k, y, h));
            y += h + Gap;
        }
        Add(RailPillKind.Inbox, PillWidth);
        Add(RailPillKind.Agents, AgentsPillHeight(dots, overflow));
        Add(RailPillKind.Actions, PillWidth);
        Add(RailPillKind.More, MoreHeight);
        return slots;
    }

    public static double StackHeight(int dots, int overflow = 0)
    {
        var l = Layout(dots, overflow);
        var last = l[^1];
        return last.Top + last.Height;
    }

    /// <summary>The actions pill's length along x under the Top dock: ask · mic · point side by side.</summary>
    public const double ActionsLength = 108;

    /// <summary>Under the Top dock the "+N" overflow text needs more room along x than the 12 epx of the vertical pill.</summary>
    public const double OverflowRun = 24;

    /// <summary>The agents pill's length along the dock axis (height in a vertical rail, width under Top).</summary>
    public static double AgentsPillLength(RailDock dock, int dots, int overflow) =>
        !dock.IsHorizontal() ? AgentsPillHeight(dots, overflow)
        : dots <= 0 ? PillWidth
        : Math.Max(PillWidth, DotPad * 2 + dots * DotSize + (dots - 1) * DotGap + (overflow > 0 ? OverflowRun : 0));

    /// <summary>The four pills' rectangles. Left/right: today's vertical stack (<see cref="Layout"/>). Top: the same pills in the same
    /// order along x, each 52 epx tall; the more pill is 44 epx wide.</summary>
    public static IReadOnlyList<PillRect> Slots(RailDock dock, int dots, int overflow = 0)
    {
        var rects = new List<PillRect>(4);
        if (!dock.IsHorizontal())
        {
            foreach (var s in Layout(dots, overflow)) rects.Add(new PillRect(s.Kind, 0, s.Top, PillWidth, s.Height));
            return rects;
        }
        double x = 0;
        void Add(RailPillKind k, double w)
        {
            rects.Add(new PillRect(k, x, 0, w, PillWidth));
            x += w + Gap;
        }
        Add(RailPillKind.Inbox, PillWidth);
        Add(RailPillKind.Agents, AgentsPillLength(dock, dots, overflow));
        Add(RailPillKind.Actions, ActionsLength);
        Add(RailPillKind.More, MoreHeight);
        return rects;
    }

    /// <summary>The whole pill stack (without the window margins).</summary>
    public static RailSize StackSize(RailDock dock, int dots, int overflow = 0)
    {
        var last = Slots(dock, dots, overflow)[^1];
        return new RailSize(last.X + last.Width, last.Y + last.Height);
    }

    /// <summary>The dot's scale: 1.4 while hovered (also under Reduce Motion — a scale without animation is still a state).</summary>
    public static double DotScale(bool hovered) => hovered ? HoverScale : 1;

    /// <summary>Narrator / tooltip line for a pill.</summary>
    public static string Describe(RailPillKind kind, RailPills p) => kind switch
    {
        RailPillKind.Inbox => p.InboxCount == 0 ? "Inbox, nothing needs you" : p.InboxCount == 1 ? "Inbox, 1 needs you" : $"Inbox, {p.InboxCount} need you",
        RailPillKind.Agents => p.Dots.Count == 0 ? "Agents, none running" : $"Agents, {p.Dots.Count + p.Overflow}",
        RailPillKind.Actions => p.Recording ? "Listening" : "Ask theuth, talk, point",
        RailPillKind.More => "More",
        _ => "",
    };
}
