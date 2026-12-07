using Theuth.Companion.Core;
using Theuth.Companion.Rpc;

namespace Theuth.Companion.Core.Tests;

/// <summary>01a24f13-a2b8 stage 1: the Mac's single-capsule rail items and hover popovers (RailPillsModel.swift, RailPopoverPanel.swift), pure.</summary>
public sealed class RailItemsTests
{
    private static readonly DateTimeOffset Now = new(2026, 12, 7, 12, 0, 0, TimeSpan.Zero);

    private static SessionSummary S(string id, string title = "t", string? project = null, bool pinned = false, bool running = false,
        int agoMin = 5, string? parent = null, string? desk = null, bool archived = false, string? name = null) => new()
    {
        Id = id, Title = title, Project = project, Pinned = pinned, Running = running, Parent = parent, Desk = desk, Archived = archived, Name = name,
        UpdatedAt = Now.AddMinutes(-agoMin),
    };

    private static AgentInfo A(string id, string parent = "", AgentStateKind? kind = null, bool live = true, ushort children = 0, DateTimeOffset? finished = null, string name = "") => new()
    {
        Id = id, Name = name, Parent = parent, Last = "", FinishedAt = finished,
        WireActivity = new SessionActivity { State = kind is { } k ? new AgentState(k) : AgentState.Idle, Live = live, Children = children },
    };

    private static RailCapsuleModel Derive(IReadOnlyList<SessionSummary>? sessions = null, int needs = 0, int working = 0,
        IReadOnlyList<AgentInfo>? activity = null, IReadOnlyList<ProjectStyle>? styles = null, IReadOnlyList<RailAttentionFact>? facts = null) =>
        RailItemsModel.Derive(needs, working, facts ?? Array.Empty<RailAttentionFact>(), sessions ?? Array.Empty<SessionSummary>(),
            activity ?? Array.Empty<AgentInfo>(), styles ?? Array.Empty<ProjectStyle>(), Now);

    private static string[] Ids(RailCapsuleModel m) => m.Items.Select(i => i.Id).ToArray();

    // ---- #1 items ----

    [Fact]
    public void RailItems_OrderIsBroadcastInboxNewChatAgentsActivePinnedProjectsSettings()
    {
        var m = Derive(new[] { S("a", project: "Zed", pinned: true), S("b", project: "Alpha", agoMin: 1) });
        Assert.Equal(new[] { "broadcast", "inbox", "newChat", "agents", "active", "pinned", "project:Alpha", "project:Zed", "settings" }, Ids(m));
        Assert.Equal(new[] { RailGroup.Top, RailGroup.Top, RailGroup.Top, RailGroup.Top, RailGroup.Middle, RailGroup.Middle, RailGroup.Middle, RailGroup.Middle, RailGroup.Bottom },
            m.Items.Select(i => i.Group).ToArray());
    }

    [Fact]
    public void RailItems_PinnedHiddenWhenEmpty()
    {
        var none = Derive(new[] { S("a") });
        Assert.DoesNotContain("pinned", Ids(none));
        Assert.Equal(new[] { "broadcast", "inbox", "newChat", "agents", "active", "settings" }, Ids(none));
        Assert.Contains("pinned", Ids(Derive(new[] { S("a", pinned: true) })));
    }

    [Fact]
    public void RailItems_ProjectsCapAtThreeByActivityThenName()
    {
        var m = Derive(new[]
        {
            S("1", project: "delta", agoMin: 50), S("2", project: "Bravo", agoMin: 10), S("3", project: "alpha", agoMin: 10),
            S("4", project: "Charlie", agoMin: 90), S("5", project: "echo", agoMin: 5),
        });
        // echo (5 min) first; alpha and Bravo tie at 10 min, so by name ignoring case; then delta is the third; Charlie (90) is cut.
        Assert.Equal(new[] { "project:echo", "project:alpha", "project:Bravo" }, Ids(m).Where(i => i.StartsWith("project:")).ToArray());
    }

    [Fact]
    public void RailItems_ProjectsIgnoreBlankArchivedChildAndDeskSessions()
    {
        var m = Derive(new[]
        {
            S("1", project: "  "), S("2", project: "P", archived: true), S("3", project: "P", parent: "1"), S("4", project: "P", desk: "ops"), S("5", project: "Q"),
        });
        Assert.Equal(new[] { "project:Q" }, Ids(m).Where(i => i.StartsWith("project:")).ToArray());
    }

    [Fact]
    public void RailItems_InboxBadgeCapsAt99Plus()
    {
        Assert.Equal("99+", Derive(needs: 120).Item("inbox")!.BadgeText);
        Assert.Equal("99", Derive(needs: 99).Item("inbox")!.BadgeText);
        Assert.Equal("7", Derive(needs: 7).Item("inbox")!.BadgeText);
    }

    [Fact]
    public void RailItems_InboxBadgeHiddenAtZero()
    {
        Assert.Null(Derive(needs: 0).Item("inbox")!.BadgeText);
        Assert.All(Derive(needs: 3).Items.Where(i => i.Kind != RailItemKind.Inbox), i => Assert.Null(i.BadgeText));
    }

    [Fact]
    public void RailItems_TooltipsCountChatsAndNeedsYou()
    {
        var m = Derive(new[] { S("a", running: true), S("b", running: true, project: "P") }, needs: 2);
        Assert.Equal("Inbox · 2 need you", m.Item("inbox")!.Tooltip);
        Assert.Equal("Active · 2 chats", m.Item("active")!.Tooltip);
        Assert.Equal("P · 1 chat", m.Item("project:P")!.Tooltip);
        Assert.Equal("Broadcast", m.Item("broadcast")!.Tooltip);
        Assert.Equal("Inbox", Derive().Item("inbox")!.Tooltip);
        Assert.Equal("Active", Derive().Item("active")!.Tooltip);
    }

    [Fact]
    public void RailItems_ActiveRunningDotWhenAnythingRuns()
    {
        Assert.True(Derive(new[] { S("a", running: true) }).Item("active")!.RunningDot);
        Assert.True(Derive(working: 1).Item("active")!.RunningDot);
        Assert.False(Derive(new[] { S("a") }).Item("active")!.RunningDot);
    }

    [Fact]
    public void RailItems_PinnedAndProjectDotNeedARunningSubagent()
    {
        var sessions = new[] { S("root", pinned: true, project: "P"), S("sub", parent: "root", running: true, name: "worker") };
        var m = Derive(sessions);
        Assert.True(m.Item("pinned")!.RunningDot);
        Assert.True(m.Item("project:P")!.RunningDot);
        var quiet = Derive(new[] { S("root", pinned: true, project: "P") });
        Assert.False(quiet.Item("pinned")!.RunningDot);
        Assert.False(quiet.Item("project:P")!.RunningDot);
        // A running root with no subagent lights Active, not Pinned.
        var rootRuns = Derive(new[] { S("root", pinned: true, running: true) });
        Assert.True(rootRuns.Item("active")!.RunningDot);
        Assert.False(rootRuns.Item("pinned")!.RunningDot);
    }

    [Fact]
    public void RailItems_ActiveRowsSortNeedsYouRunningFinishedThenNewest()
    {
        var facts = new[]
        {
            new RailAttentionFact("n", NeedsYou: true, Finished: false, Now),
            new RailAttentionFact("f", NeedsYou: false, Finished: true, Now.AddMinutes(-3)),
        };
        var m = Derive(new[] { S("f", agoMin: 1), S("r2", running: true, agoMin: 9), S("n", agoMin: 40), S("r1", running: true, agoMin: 2), S("idle", agoMin: 0) }, facts: facts);
        var rows = m.Item("active")!.Popover!.Rows;
        Assert.Equal(new[] { "n", "r1", "r2", "f" }, rows.Select(r => r.Id).ToArray());
        Assert.Equal(new[] { RailRowStatus.NeedsYou, RailRowStatus.Running, RailRowStatus.Running, RailRowStatus.Finished }, rows.Select(r => r.Status).ToArray());
    }

    [Fact]
    public void RailItems_ActiveDropsOldFinishedAndIdle()
    {
        var facts = new[] { new RailAttentionFact("old", false, true, Now.AddMinutes(-31)) };
        var m = Derive(new[] { S("old"), S("idle") }, facts: facts);
        Assert.Empty(m.Item("active")!.Popover!.Rows);
        Assert.Equal("No active chats", m.Item("active")!.Popover!.EmptyText);
    }

    [Fact]
    public void RailItems_AwaitingOrApprovalActivityNeedsYou()
    {
        var m = Derive(new[] { S("a") }, activity: new[] { A("a", kind: AgentStateKind.Approval) });
        Assert.Equal(RailRowStatus.NeedsYou, m.Item("active")!.Popover!.Rows.Single().Status);
    }

    [Fact]
    public void RailItems_SubagentsAreChipsOnTheirRoot()
    {
        var sessions = new[] { S("root"), S("mid", parent: "root", running: true, name: "planner"), S("leaf", parent: "mid", running: true, title: "leaf title") };
        var row = Derive(sessions).Item("active")!.Popover!.Rows.Single();
        Assert.Equal("root", row.Id);
        Assert.Equal(2, row.RunningSubagentCount);
        Assert.Equal(new[] { "planner", "leaf title" }, row.RunningSubagents.Select(c => c.Name).ToArray());
        Assert.Equal(RailRowStatus.Running, row.Status);
    }

    [Fact]
    public void RailItems_ProjectStyleIsMatchedIgnoringCase()
    {
        var m = Derive(new[] { S("a", project: "Theuth") }, styles: new[] { new ProjectStyle { Name = "theuth", Icon = "Rocket", Color = "carnelian" } });
        var p = m.Item("project:Theuth")!;
        Assert.Equal("Rocket", p.IconName);
        Assert.Equal("carnelian", p.ColorKey);
        Assert.Equal("Rocket", p.Popover!.IconName);
        Assert.Equal("Theuth", p.Popover.Project);
    }

    [Fact]
    public void RailItems_CompactAge()
    {
        Assert.Equal("", RailItemsModel.CompactAge(null, Now));
        Assert.Equal("now", RailItemsModel.CompactAge(Now.AddSeconds(-59), Now));
        Assert.Equal("4m", RailItemsModel.CompactAge(Now.AddMinutes(-4), Now));
        Assert.Equal("2h", RailItemsModel.CompactAge(Now.AddHours(-2), Now));
        Assert.Equal("2d", RailItemsModel.CompactAge(Now.AddDays(-2), Now));
    }

    [Fact]
    public void RailItems_SizesMatchTheMac()
    {
        Assert.Equal(46, RailItemsModel.Width);
        Assert.Equal(32, RailItemsModel.CellSize);
        Assert.Equal(3, RailItemsModel.MaxProjects);
        Assert.Equal(8, RailItemsModel.PopoverCap);
        var m = Derive();
        Assert.Equal(16 + 6 * 32 + 5 * 2 + 18, m.CapsuleHeight); // broadcast inbox newChat agents active settings
    }

    // ---- #2 popover content ----

    [Fact]
    public void RailPopover_CapsAtEightRows()
    {
        var sessions = Enumerable.Range(0, 12).Select(i => S($"s{i:00}", running: true, agoMin: i)).ToArray();
        var sec = Derive(sessions).Item("active")!.Popover!;
        Assert.Equal(8, sec.Rows.Count);
        Assert.Equal(12, sec.TotalCount);
        Assert.Equal("Show all 12 in theuth →", sec.FooterText);
    }

    [Fact]
    public void RailPopover_ShowAllOpensTheFirstChatElseNew()
    {
        var sec = Derive(new[] { S("old", running: true, agoMin: 9), S("new", running: true, agoMin: 1) }).Item("active")!.Popover!;
        Assert.Equal("theuth://c/new", sec.ShowAllUrl.OriginalString);
        var empty = Derive().Item("active")!.Popover!;
        Assert.Equal("theuth://new", empty.ShowAllUrl.OriginalString);
        Assert.Null(empty.FooterText);
    }

    [Fact]
    public void RailPopover_PlainItemsHaveNoPopover()
    {
        var m = Derive(new[] { S("a", project: "P", pinned: true) });
        foreach (var id in new[] { "broadcast", "inbox", "newChat", "agents", "settings" }) Assert.False(m.Item(id)!.HasPopover);
        foreach (var id in new[] { "active", "pinned", "project:P" }) Assert.True(m.Item(id)!.HasPopover);
    }

    [Fact]
    public void RailPopover_OnlyProjectsOfferNewChat()
    {
        var m = Derive(new[] { S("a", project: "P", pinned: true, running: true) });
        Assert.Null(m.Item("active")!.Popover!.Project);
        Assert.Null(m.Item("pinned")!.Popover!.Project);
        Assert.Equal("P", m.Item("project:P")!.Popover!.Project);
    }

    // ---- #2 hover state machine ----

    private static TimeSpan T(double s) => TimeSpan.FromSeconds(s);

    [Fact]
    public void RailPopover_PlainItemShowsATooltip()
    {
        var m = new RailPopoverMachine();
        var step = m.HoverItem("settings", hasPopover: false, T(0));
        Assert.Equal(RailPopoverAction.ShowTooltip, step.Action);
        Assert.False(step.RefreshData);
        Assert.Equal(RailPopoverMode.Tooltip, m.Mode);
        Assert.Equal("settings", m.OwnerId);
    }

    [Fact]
    public void RailPopover_SectionItemOpensPopoverAndRefreshesOnce()
    {
        var m = new RailPopoverMachine();
        var first = m.HoverItem("active", true, T(0));
        Assert.Equal(RailPopoverAction.ShowPopover, first.Action);
        Assert.True(first.RefreshData);
        var again = m.HoverItem("active", true, T(0.05));
        Assert.Equal(RailPopoverAction.ShowPopover, again.Action);
        Assert.False(again.RefreshData); // same owner: no second list_sessions
        Assert.True(m.IsPopoverOpen);
    }

    [Fact]
    public void RailPopover_OwnerChangeSwitchesAndRefreshes()
    {
        var m = new RailPopoverMachine();
        m.HoverItem("active", true, T(0));
        var step = m.HoverItem("pinned", true, T(0.1));
        Assert.True(step.RefreshData);
        Assert.Equal("pinned", m.OwnerId);
        Assert.Equal(RailPopoverAction.ShowTooltip, m.HoverItem("agents", false, T(0.2)).Action);
        Assert.Equal("agents", m.OwnerId);
        Assert.False(m.IsPopoverOpen);
    }

    [Fact]
    public void RailPopover_ClosesAfterDelay()
    {
        var m = new RailPopoverMachine();
        m.HoverItem("active", true, T(0));
        m.HoverItem(null, false, T(1.0)); // pointer left the item
        Assert.True(m.ClosePending);
        Assert.Equal(RailPopoverAction.None, m.Tick(T(1.149), pointerHolds: false).Action); // 0.149 s: still open
        Assert.Equal(RailPopoverMode.Popover, m.Mode);
        Assert.Equal(RailPopoverAction.Hide, m.Tick(T(1.150), pointerHolds: false).Action); // 0.15 s
        Assert.Equal(RailPopoverMode.Hidden, m.Mode);
        Assert.Null(m.OwnerId);
        Assert.False(m.ClosePending);
    }

    [Fact]
    public void RailPopover_ReenterCancelsClose()
    {
        var m = new RailPopoverMachine();
        m.HoverItem("active", true, T(0));
        m.HoverItem(null, false, T(1.0));
        m.HoverPopover(inside: true, T(1.05)); // crossed the gap into the popover
        Assert.False(m.ClosePending);
        Assert.Equal(RailPopoverAction.None, m.Tick(T(2.0), false).Action);
        Assert.Equal(RailPopoverMode.Popover, m.Mode);
        // leaving the popover starts a fresh 0.15 s
        m.HoverPopover(inside: false, T(3.0));
        Assert.Equal(RailPopoverAction.None, m.Tick(T(3.1), false).Action);
        Assert.Equal(RailPopoverAction.Hide, m.Tick(T(3.15), false).Action);
    }

    [Fact]
    public void RailPopover_ReenteringAnItemCancelsClose()
    {
        var m = new RailPopoverMachine();
        m.HoverItem("pinned", true, T(0));
        m.HoverItem(null, false, T(1));
        m.HoverItem("pinned", true, T(1.1));
        Assert.False(m.ClosePending);
        Assert.Equal(RailPopoverAction.None, m.Tick(T(5), false).Action);
    }

    [Fact]
    public void RailPopover_PointerOverTheBridgeKeepsItOpen()
    {
        var m = new RailPopoverMachine();
        m.HoverItem("active", true, T(0));
        m.HoverItem(null, false, T(1));
        Assert.Equal(RailPopoverAction.None, m.Tick(T(1.2), pointerHolds: true).Action);
        Assert.Equal(RailPopoverMode.Popover, m.Mode);
        Assert.False(m.ClosePending); // the timer is spent; the next leave starts a new one
    }

    [Fact]
    public void RailPopover_ClickOpensAtOnceAndCloseIsIdempotent()
    {
        var m = new RailPopoverMachine();
        var step = m.ClickItem("project:P", true, T(0));
        Assert.Equal((RailPopoverAction.ShowPopover, true), (step.Action, step.RefreshData));
        Assert.Equal(RailPopoverAction.Hide, m.Close().Action);
        Assert.Equal(RailPopoverAction.None, m.Close().Action);
    }

    [Fact]
    public void RailPopover_HidingWhenNothingIsOpenDoesNotSchedule()
    {
        var m = new RailPopoverMachine();
        m.HoverItem(null, false, T(0));
        Assert.False(m.ClosePending);
        Assert.Equal(RailPopoverAction.None, m.HoverPopover(false, T(0)).Action);
    }

    [Fact]
    public void RailPopover_ModelChangeRedrawsOrClosesWhenTheOwnerVanishes()
    {
        var m = new RailPopoverMachine();
        m.HoverItem("pinned", true, T(0));
        Assert.Equal(RailPopoverAction.ShowPopover, m.ModelChanged(true, true).Action);
        Assert.Equal(RailPopoverAction.Hide, m.ModelChanged(ownerExists: false, ownerHasPopover: false).Action);
        Assert.Equal(RailPopoverAction.None, m.ModelChanged(true, true).Action);
    }

    // ---- show path ----

    private sealed class FakeHost : IRailShowHost
    {
        public readonly List<string> Calls = new();
        public void ExcludeFromCapture() => Calls.Add("exclude");
        public void Place() => Calls.Add("place");
        public void ShowPassive() => Calls.Add("show-passive");
    }

    [Fact]
    public void RailShow_ExcludesBeforeTheFirstShowAndNeverActivates()
    {
        var host = new FakeHost();
        var gate = new RailShowGate();
        gate.Show(host);
        gate.Show(host);
        Assert.Equal(new[] { "exclude", "place", "show-passive", "place", "show-passive" }, host.Calls.ToArray());
        Assert.True(gate.ShownOnce);
    }

    // ---- popover placement ----

    private static readonly RailRect Screen = new(0, 0, 1920, 1040);

    [Fact]
    public void RailPopover_OpensLeftOfARightRailAlignedToTheItem()
    {
        var rail = new RailRect(1866, 300, 46, 400);
        var anchor = new RailRect(1873, 420, 32, 32);
        var f = RailPopoverGeometry.Frame(RailDock.Right, rail, anchor, new RailSize(280, 200), isTooltip: false, Screen);
        Assert.Equal(new RailRect(1866 - 8 - 280, 420, 280, 200), f);
        var tip = RailPopoverGeometry.Frame(RailDock.Right, rail, anchor, new RailSize(80, 24), isTooltip: true, Screen);
        Assert.Equal(new RailRect(1866 - 6 - 80, 436 - 12, 80, 24), tip); // vertically centred on the item
    }

    [Fact]
    public void RailPopover_OpensRightOfALeftRailAndBelowATopRail()
    {
        var left = RailPopoverGeometry.Frame(RailDock.Left, new RailRect(8, 300, 46, 400), new RailRect(15, 420, 32, 32), new RailSize(280, 200), false, Screen);
        Assert.Equal(54 + 8, left.X);
        var top = RailPopoverGeometry.Frame(RailDock.Top, new RailRect(700, 8, 400, 46), new RailRect(800, 15, 32, 32), new RailSize(280, 200), false, Screen);
        Assert.Equal(62, top.Y);
        Assert.Equal(816 - 140, top.X); // centred under the item
    }

    [Fact]
    public void RailPopover_IsClampedToTheVisibleArea()
    {
        var f = RailPopoverGeometry.Frame(RailDock.Right, new RailRect(1866, 700, 46, 300), new RailRect(1873, 980, 32, 32), new RailSize(280, 420), false, Screen);
        Assert.Equal(1040 - 420, f.Y);
        var edge = RailPopoverGeometry.Frame(RailDock.Top, new RailRect(0, 8, 300, 46), new RailRect(10, 15, 32, 32), new RailSize(280, 100), false, Screen);
        Assert.Equal(0, edge.X);
    }

    [Fact]
    public void RailPopover_BridgeCoversTheGapBetweenRailAndPopover()
    {
        var rail = new RailRect(1866, 300, 46, 400);
        var pop = new RailRect(1578, 420, 280, 200); // right edge 1858, gap 8 to the rail
        var b = RailPopoverGeometry.HoldBridge(RailDock.Right, rail, pop);
        Assert.True(RailPopoverGeometry.Contains(b, 1862, 500));
        Assert.False(RailPopoverGeometry.Contains(b, 1862, 700)); // below the popover's range
        Assert.False(RailPopoverGeometry.Contains(b, 1500, 500));
    }
}
