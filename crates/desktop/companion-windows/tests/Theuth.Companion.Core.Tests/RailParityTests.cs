using Theuth.Companion.Core;

namespace Theuth.Companion.Core.Tests;

/// <summary>01a24f13-a24c: the Mac's rail Top dock, Dot collapsed shape, per-item badge / running dot / hover and their captions, on Windows.
/// Pure geometry first (the Mac's RailGeometryTests): the WinUI windows only call these.</summary>
public sealed class RailParityTests
{
    private static readonly RailRect Wa = new(0, 0, 1920, 1040);

    private static RailPills PillsWith(int inbox, params MarkState[] dotStates) => RailPills.Empty with
    {
        InboxCount = inbox,
        Connected = true,
        Dots = dotStates.Select((s, i) => new AgentDot($"a{i}", s, $"A{i}", "d", $"s{i}", false)).ToValueList(),
    };

    // ---- #5 Side: Top ----

    [Fact]
    public void RailSide_TopPersistsAndReloads()
    {
        var d = new SettingsStore();
        var s = new CompanionSettings { RailSide = "top" };
        s.Save(d);
        Assert.Equal("top", d.String("railSide")); // the Mac's storage key and value, so a shared settings file keeps it
        var back = CompanionSettings.Load(d);
        Assert.Equal("top", back.RailSide);
        Assert.Equal(s, back);
        Assert.Equal("top", CompanionSettings.EffectiveRailSide(back.RailSide));
        Assert.Equal("top", CompanionSettings.EffectiveRailSide("top", separatePills: true));
        // With Separate pills off Top degrades to right (placement only; the stored value is never rewritten).
        Assert.Equal("right", CompanionSettings.EffectiveRailSide("top", separatePills: false));
        Assert.Equal("left", CompanionSettings.EffectiveRailSide("left", separatePills: false));
        Assert.Equal("right", CompanionSettings.EffectiveRailSide("banana", separatePills: true));
        back.Save(d);
        Assert.Equal("top", d.String("railSide"));
    }

    [Fact]
    public void RailDock_ParsesRawAndFallsBackToRight()
    {
        Assert.Equal(RailDock.Left, RailDockText.FromRaw("left"));
        Assert.Equal(RailDock.Right, RailDockText.FromRaw("right"));
        Assert.Equal(RailDock.Top, RailDockText.FromRaw("top"));
        foreach (var junk in new[] { null, "", "Top", "LEFT", "banana" }) Assert.Equal(RailDock.Right, RailDockText.FromRaw(junk));
        Assert.Equal(new[] { "Left", "Right", "Top" }, new[] { RailDock.Left, RailDock.Right, RailDock.Top }.Select(x => x.Title()));
        Assert.Equal(new[] { "left", "right", "top" }, new[] { RailDock.Left, RailDock.Right, RailDock.Top }.Select(x => x.Raw()));
        Assert.True(RailDock.Top.IsHorizontal());
        Assert.False(RailDock.Left.IsHorizontal());
        Assert.Equal(new[] { RailDock.Right, RailDock.Left, RailDock.Top }, RailGeometry.AvailableDocks(true));
        Assert.Equal(new[] { RailDock.Right, RailDock.Left }, RailGeometry.AvailableDocks(false));
        Assert.Equal(RailDock.Right, RailGeometry.EffectiveDock(RailDock.Top, separatePills: false));
        Assert.Equal(RailDock.Top, RailGeometry.EffectiveDock(RailDock.Top, separatePills: true));
    }

    [Fact]
    public void RailGeometry_TopDockCentredBelowEdge()
    {
        var size = new RailSize(400, 64);
        var top = RailGeometry.WindowFrame(Wa, RailDock.Top, size);
        Assert.Equal(new RailRect(760, 0, 400, 64), top); // centred on the work area, flush to its top
        Assert.Equal(6, top.Y + RailPillsModel.Margin); // the capsule sits TopGap (6) below the edge
        Assert.Equal(RailPillsModel.Margin, RailGeometry.TopGap);
        // A top taskbar shrinks the work area: the rail stays below it.
        var withTaskbar = RailGeometry.WindowFrame(new RailRect(0, 48, 1920, 1032), RailDock.Top, size);
        Assert.Equal(new RailRect(760, 48, 400, 64), withTaskbar);
        // A second monitor to the left: centred on that work area, not on the desktop.
        Assert.Equal(new RailRect(-1160, 0, 400, 64), RailGeometry.WindowFrame(new RailRect(-1920, 0, 1920, 1040), RailDock.Top, size));
    }

    [Fact]
    public void RailGeometry_LeftRightFramesArePinned()
    {
        var size = new RailSize(64, 300);
        Assert.Equal(new RailRect(0, 370, 64, 300), RailGeometry.WindowFrame(Wa, RailDock.Left, size));
        Assert.Equal(new RailRect(1856, 370, 64, 300), RailGeometry.WindowFrame(Wa, RailDock.Right, size));
        Assert.Equal(new RailRect(1856, 395, 64, 250), RailGeometry.WindowFrame(Wa, RailDock.Right, new RailSize(64, 250)));
    }

    [Fact]
    public void RailGeometry_PanelsAndMenuOpenDownwardUnderTop()
    {
        var anchor = new RailRect(900, 6, 52, 52);
        var panel = new RailSize(360, 400);
        Assert.Equal(new RailPoint(746, 66), RailGeometry.AttachedPanelOrigin(RailDock.Top, anchor, panel, 8)); // below it, centred on the anchor: bottom 58 + gap 8
        // Today's side panels, pinned: beside the rail, vertically centred on the anchor.
        var side = new RailRect(0, 100, 52, 52);
        Assert.Equal(new RailPoint(60, 126 - 200), RailGeometry.AttachedPanelOrigin(RailDock.Left, side, panel, 8));
        var right = new RailRect(1860, 100, 52, 52);
        Assert.Equal(new RailPoint(1860 - 8 - 360, 126 - 200), RailGeometry.AttachedPanelOrigin(RailDock.Right, right, panel, 8));
        // The ··· menu: below a top pill at its left; beside a side rail at the pill's top (today: left of a right rail, right of a left rail).
        Assert.Equal(new RailPoint(900, 58), RailGeometry.MenuAnchor(RailDock.Top, anchor));
        Assert.Equal(new RailPoint(52, 100), RailGeometry.MenuAnchor(RailDock.Left, side));
        Assert.Equal(new RailPoint(1860, 100), RailGeometry.MenuAnchor(RailDock.Right, right));
    }

    [Fact]
    public void RailPills_TopLaysTheSamePillsAlongX()
    {
        var v = RailPillsModel.Layout(0);
        Assert.Equal(new[] { 0.0, 64, 128, 192 }, v.Select(s => s.Top)); // today, pinned
        Assert.Equal(236, RailPillsModel.StackHeight(0));
        var h = RailPillsModel.Slots(RailDock.Top, 0, 0);
        Assert.Equal(new[] { RailPillKind.Inbox, RailPillKind.Agents, RailPillKind.Actions, RailPillKind.More }, h.Select(s => s.Kind));
        Assert.Equal(new[] { 0.0, 64, 128, 248 }, h.Select(s => s.X));
        Assert.Equal(new[] { 52.0, 52, 108, 44 }, h.Select(s => s.Width));
        Assert.All(h, s => { Assert.Equal(0, s.Y); Assert.Equal(52, s.Height); });
        Assert.Equal(new RailSize(292, 52), RailPillsModel.StackSize(RailDock.Top, 0, 0));
        // Three agents: the agents pill grows along x (14 + 3×12 + 2×12 + 14 = 88).
        var three = RailPillsModel.Slots(RailDock.Top, 3, 0);
        Assert.Equal(88, three[1].Width);
        Assert.Equal(new RailSize(328, 52), RailPillsModel.StackSize(RailDock.Top, 3, 0));
        // Left/right slots are today's vertical stack.
        var side = RailPillsModel.Slots(RailDock.Right, 3, 0);
        Assert.All(side, s => { Assert.Equal(0, s.X); Assert.Equal(52, s.Width); });
        Assert.Equal(RailPillsModel.Layout(3).Select(s => (s.Top, s.Height)), side.Select(s => (s.Y, s.Height)));
        Assert.Equal(new RailSize(52, RailPillsModel.StackHeight(3)), RailPillsModel.StackSize(RailDock.Left, 3, 0));
    }

    // ---- #6 Collapsed shape ----

    [Fact]
    public void RailCollapsedShape_DefaultsToSliver()
    {
        Assert.Equal(RailCollapsedShape.Sliver, new CompanionSettings().CollapsedShape);
        Assert.Equal(RailCollapsedShape.Sliver, CompanionSettings.Load(new SettingsStore()).CollapsedShape);
        var d = new SettingsStore();
        d.Set("railCollapsedShape", "banana");
        Assert.Equal(RailCollapsedShape.Sliver, CompanionSettings.Load(d).CollapsedShape);
        Assert.Equal(RailCollapsedShape.Sliver, RailShapeText.FromRaw(null));
        Assert.Equal(RailCollapsedShape.Sliver, RailShapeText.FromRaw("Dot")); // case-sensitive like the dock
        Assert.Contains("railCollapsedShape", CompanionSettings.Key.All);
        Assert.Equal(new[] { "Sliver", "Dot" }, Enum.GetValues<RailCollapsedShape>().Select(x => x.Title()));
        // Today's collapsed output, pinned by literals: a 4 × 120 sliver filling its window.
        Assert.Equal(new RailSize(4, 120), RailGeometry.CollapsedVisualSize(RailCollapsedShape.Sliver, RailDock.Right));
        Assert.Equal(new RailSize(4, 120), RailGeometry.CollapsedWindowSize(RailCollapsedShape.Sliver, RailDock.Left));
        Assert.Equal(new RailSize(120, 4), RailGeometry.CollapsedWindowSize(RailCollapsedShape.Sliver, RailDock.Top));
        // Without Separate pills the shape is a sliver whatever is stored.
        Assert.Equal(RailCollapsedShape.Sliver, RailGeometry.EffectiveShape(RailCollapsedShape.Dot, separatePills: false));
        Assert.Equal(RailCollapsedShape.Dot, RailGeometry.EffectiveShape(RailCollapsedShape.Dot, separatePills: true));
        Assert.Equal(new[] { RailCollapsedShape.Sliver }, RailGeometry.AvailableShapes(false));
    }

    [Fact]
    public void RailCollapsedShape_DotPersists()
    {
        var d = new SettingsStore();
        var s = new CompanionSettings { CollapsedShape = RailCollapsedShape.Dot };
        Assert.NotEqual(new CompanionSettings(), s);
        s.Save(d);
        Assert.Equal("dot", d.String("railCollapsedShape"));
        var back = CompanionSettings.Load(d);
        Assert.Equal(RailCollapsedShape.Dot, back.CollapsedShape);
        Assert.Equal(s, back);
        Assert.Equal(s.GetHashCode(), back.GetHashCode());
        Assert.Equal("sliver", RailCollapsedShape.Sliver.Raw());
        // A neutral 12 epx circle in a 24 epx hover region, the sliver's own fill.
        Assert.Equal(new RailSize(12, 12), RailGeometry.CollapsedVisualSize(RailCollapsedShape.Dot, RailDock.Right));
        Assert.Equal(new RailSize(12, 12), RailGeometry.CollapsedVisualSize(RailCollapsedShape.Dot, RailDock.Top));
        Assert.Equal(new RailSize(24, 24), RailGeometry.CollapsedWindowSize(RailCollapsedShape.Dot, RailDock.Right));
        Assert.Equal(new RailSize(24, 24), RailGeometry.CollapsedWindowSize(RailCollapsedShape.Dot, RailDock.Top));
        Assert.Equal(RailGeometry.CollapsedFill(RailCollapsedShape.Sliver), RailGeometry.CollapsedFill(RailCollapsedShape.Dot));
        Assert.Equal(NativeLook.TextTertiary, RailGeometry.CollapsedFill(RailCollapsedShape.Dot)); // neutral: never a status colour
        // Docked: the 24 epx dot window is flush to the edge (right/left, centred) or to the top (centred).
        Assert.Equal(new RailRect(1896, 508, 24, 24), RailGeometry.WindowFrame(Wa, RailDock.Right, new RailSize(24, 24)));
        Assert.Equal(new RailRect(948, 0, 24, 24), RailGeometry.WindowFrame(Wa, RailDock.Top, new RailSize(24, 24)));
    }

    // ---- #9 Per-item badge, running dot, hover ----

    [Theory]
    [InlineData(-3, null)]
    [InlineData(0, null)]
    [InlineData(1, "1")]
    [InlineData(9, "9")]
    [InlineData(99, "99")]
    [InlineData(100, "99+")]
    [InlineData(100000, "99+")]
    public void RailItemBadge_CapsAt99Plus(int count, string? text)
    {
        Assert.Equal(text, RailItemBadge.Text(count));
        Assert.Equal(text, RailItems.State(RailPillKind.Inbox, PillsWith(count), null, null).BadgeText);
        // Only the inbox carries a badge.
        Assert.Null(RailItems.State(RailPillKind.Agents, PillsWith(count), null, null).BadgeText);
        Assert.Null(RailItems.State(RailPillKind.Actions, PillsWith(count), null, null).BadgeText);
    }

    [Fact]
    public void RailItem_RunningDotAndHover()
    {
        var idle = PillsWith(0, MarkState.Idle, MarkState.Finished);
        var busy = PillsWith(2, MarkState.Idle, MarkState.Working);
        Assert.False(RailItems.State(RailPillKind.Agents, idle, null, null).RunningDot);
        Assert.True(RailItems.State(RailPillKind.Agents, busy, null, null).RunningDot);
        Assert.False(RailItems.State(RailPillKind.Inbox, busy, null, null).RunningDot); // the dot belongs to the agents pill
        Assert.False(RailItems.State(RailPillKind.Agents, PillsWith(0), null, null).RunningDot);
        // A worker beyond the 12-dot cap still lights the dot (the Mac's anyRunning), and Derive sets it from every agent.
        Assert.True(RailItems.State(RailPillKind.Agents, idle with { AnyWorking = true }, null, null).RunningDot);
        // Highlight: hovered or its panel open, one pill at a time.
        Assert.False(RailItems.State(RailPillKind.Inbox, busy, null, null).Highlighted);
        Assert.True(RailItems.State(RailPillKind.Inbox, busy, RailPillKind.Inbox, null).Highlighted);
        Assert.False(RailItems.State(RailPillKind.Agents, busy, RailPillKind.Inbox, null).Highlighted);
        Assert.True(RailItems.State(RailPillKind.Agents, busy, null, RailPillKind.Agents).Highlighted);
        Assert.True(RailItems.State(RailPillKind.More, busy, RailPillKind.More, RailPillKind.Agents).Highlighted);
        // The highlight is the foreground ink at 11 % over the pill (the Mac's primary.opacity(0.11)).
        Assert.Equal(0.11, RailItems.HighlightAlpha);
        Assert.Equal(6, RailItems.RunningDotSize);
        Assert.Equal(((byte)57, (byte)57, (byte)57), RailItems.HighlightFill((32, 32, 32), (255, 255, 255)));
        Assert.Equal(((byte)227, (byte)227, (byte)227), RailItems.HighlightFill((255, 255, 255), (0, 0, 0)));
    }

    [Fact]
    public void RailItem_ActivePillFollowsTheOpenPanel()
    {
        // Mac activeItem: the pill whose panel is open stays highlighted; a panel opened elsewhere (tray, key) highlights nothing.
        Assert.Null(RailItems.ActivePill(inboxFromRail: false, agentsFromRail: false));
        Assert.Equal(RailPillKind.Inbox, RailItems.ActivePill(inboxFromRail: true, agentsFromRail: false));
        Assert.Equal(RailPillKind.Agents, RailItems.ActivePill(inboxFromRail: false, agentsFromRail: true));
        Assert.Equal(RailPillKind.Inbox, RailItems.ActivePill(inboxFromRail: true, agentsFromRail: true)); // one at a time: the inbox wins
        var p = PillsWith(2);
        Assert.True(RailItems.State(RailPillKind.Agents, p, null, RailItems.ActivePill(false, true)).Highlighted);
        Assert.False(RailItems.State(RailPillKind.Inbox, p, null, RailItems.ActivePill(false, true)).Highlighted);
        Assert.False(RailItems.State(RailPillKind.Agents, p, null, RailItems.ActivePill(false, false)).Highlighted); // closed: back to normal
    }

    [Fact]
    public void RailItem_RunningDotCountsWorkersBeyondTheDotCap()
    {
        var asks = Enumerable.Range(1, 13).Select(i => CoreFx.Item($"ask:{i}", AttentionKind.Ask, agent: "a", session: $"s{i}")).ToArray();
        var rail = RailModel.Derive(asks, Array.Empty<AgentSummary>(), new[] { Ww2Fx.Live("s-run", AgentState.Running) }, Ww2Fx.T0);
        var p = RailPillsModel.Derive(rail, true, false, null);
        Assert.Equal(RailPillsModel.MaxDots, p.Dots.Count);
        Assert.DoesNotContain(p.Dots, d => d.Spins); // the worker is the 14th dot: not drawn …
        Assert.True(p.AnyWorking); // … but it still counts
        Assert.True(RailItems.State(RailPillKind.Agents, p, null, null).RunningDot);
        Assert.False(RailPillsModel.Derive(RailModel.Derive(Array.Empty<AttentionItem>(), Array.Empty<AgentSummary>(), Array.Empty<AgentInfo>(), Ww2Fx.T0), true, false, null).AnyWorking);
    }

    // ---- #14 Captions ----

    /// <summary>The Mac's literal strings (SettingsWindow.swift:93,96,120,121); Windows swaps only platform nouns and units.</summary>
    private static string Windows(string mac) => mac
        .Replace("the menu bar's count", "the tray icon's count")
        .Replace("centred under the menu bar (below the notch on a notched display)", "centred under the top edge of the work area (below a top taskbar)")
        .Replace(" pt ", " px ");

    [Fact]
    public void SettingsCaptions_MatchMac()
    {
        Assert.Equal("Top and Dot need Separate pills.", RailCaptions.SeparatePills);
        Assert.Equal(RailCaptions.Top, Windows("Top: centred under the menu bar (below the notch on a notched display); popovers open downward."));
        Assert.Equal("Top: centred under the top edge of the work area (below a top taskbar); popovers open downward.", Windows("Top: centred under the menu bar (below the notch on a notched display); popovers open downward."));
                Assert.Equal(Windows("The rail stays a 4 pt sliver; the menu bar's count is the indicator. Hover the sliver to see it."),
            RailCaptions.Presence(RailPresence.AlwaysSliver, RailCollapsedShape.Sliver));
        Assert.Equal(Windows("The rail stays a 12 pt dot; the menu bar's count is the indicator. Hover the dot to see it."),
            RailCaptions.Presence(RailPresence.AlwaysSliver, RailCollapsedShape.Dot));
        Assert.Equal(Windows("Sliver when quiet: a 4 pt sliver after 8 s with nothing needing you and nothing working; hover reveals it."),
            RailCaptions.Presence(RailPresence.SliverWhenQuiet, RailCollapsedShape.Sliver));
        Assert.Equal(Windows("Sliver when quiet: a 12 pt dot after 8 s with nothing needing you and nothing working; hover reveals it."),
            RailCaptions.Presence(RailPresence.SliverWhenQuiet, RailCollapsedShape.Dot));
        Assert.Equal("The rail stays a 12 px dot; the tray icon's count is the indicator. Hover the dot to see it.",
            RailCaptions.Presence(RailPresence.AlwaysSliver, RailCollapsedShape.Dot));
    }
}
