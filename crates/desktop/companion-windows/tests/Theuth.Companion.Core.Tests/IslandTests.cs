namespace Theuth.Companion.Core.Tests;

// 149 WW3: IslandModel (placement per display, snap-back distance, off-screen frame rejected, persistence); island fix: D1 open
// while live, no collapse on pointer leave, explicit collapse per meeting, D2 shown iff live, no linger; per-display drag memory
// and MeetingReducer (one case per event, the brief-stack rule of meeting.ts:181-190, cursor moves, hydrate).

public sealed class IslandModelTests
{
    private static readonly IslandDisplay Primary = new(@"\\.\DISPLAY1", new PxRect(0, 0, 1024, 728), 1.0, true);
    private static readonly IslandDisplay Second = new(@"\\.\DISPLAY2", new PxRect(1024, -200, 2560, 1400), 2.0, false);
    private static readonly (int, int) Size = (300, 36);

    [Fact]
    public void DefaultIsTopCentreOfTheWorkArea()
    {
        var f = IslandModel.DefaultFrame(Primary, Size);
        Assert.Equal(new PxRect(362, 6, 300, 36), f);
        // A top taskbar (work area starts at y=40) and a 2× monitor: the gap scales.
        var topBar = Primary with { WorkArea = new PxRect(0, 40, 1024, 688), Scale = 2.0 };
        Assert.Equal(new PxRect(362, 52, 300, 36), IslandModel.DefaultFrame(topBar, Size));
    }

    [Fact]
    public void PlaceUsesTheDefaultUntilADragIsRemembered()
    {
        var m = new IslandModel();
        var (f0, saved0) = m.Place(Primary, Size);
        Assert.False(saved0);
        Assert.Equal(IslandModel.DefaultFrame(Primary, Size), f0);
        Assert.False(m.Detached);

        var dragged = new PxRect(600, 300, 300, 36);
        Assert.Equal(dragged, m.DragEnded(Primary, dragged));
        Assert.True(m.Detached);
        Assert.Equal(IslandMode.Closed, m.Mode); // island fix: dragging the pill does not open it (the shape is not the place)
        var (f1, saved1) = m.Place(Primary, Size);
        Assert.True(saved1);
        Assert.Equal(dragged, f1);
        // Memory is per display: the second monitor still gets its default.
        var (f2, saved2) = m.Place(Second, Size);
        Assert.False(saved2);
        Assert.Equal(IslandModel.DefaultFrame(Second, Size), f2);
    }

    [Fact]
    public void SnapBackWithinFortyPointsClearsTheMemory()
    {
        var m = new IslandModel();
        var def = IslandModel.DefaultFrame(Primary, Size);
        // 39 px off → snaps back (1× scale).
        var near = def with { X = def.X + 39 };
        Assert.Equal(def, m.DragEnded(Primary, near));
        Assert.Empty(m.Frames);
        Assert.False(m.Detached);
        // 41 px off → kept.
        var far = def with { X = def.X + 41 };
        Assert.Equal(far, m.DragEnded(Primary, far));
        Assert.Single(m.Frames);
        // On a 2× monitor the threshold is 80 physical px.
        var def2 = IslandModel.DefaultFrame(Second, Size);
        Assert.Equal(def2, m.DragEnded(Second, def2 with { Y = def2.Y + 79 }));
        Assert.False(m.Detached); // the window snapped back on DISPLAY2; DISPLAY1's memory is per display
        Assert.Single(m.Frames);
        Assert.Equal(def, m.SnapBack(Primary, Size)); // double-click
        Assert.Empty(m.Frames);
        Assert.False(m.Detached);
    }

    [Fact]
    public void OffScreenMemoryIsRejectedAndForgotten()
    {
        var m = new IslandModel();
        m.LoadFrames("""{"\\\\.\\DISPLAY1":[2000,2000]}""");
        Assert.Single(m.Frames);
        var (f, saved) = m.Place(Primary, Size);
        Assert.False(saved);
        Assert.Equal(IslandModel.DefaultFrame(Primary, Size), f);
        Assert.Empty(m.Frames);
        // Partly on screen is fine (the user can still grab it).
        m.LoadFrames("""{"\\\\.\\DISPLAY1":[900,700]}""");
        var (f2, saved2) = m.Place(Primary, Size);
        Assert.True(saved2);
        Assert.Equal(new PxRect(900, 700, 300, 36), f2);
    }

    [Fact]
    public void FramesRoundTripThroughJsonAndTheStore()
    {
        var m = new IslandModel();
        m.DragEnded(Primary, new PxRect(10, 20, 300, 36));
        m.DragEnded(Second, new PxRect(1324, 100, 300, 36)); // (300, 300) relative to the work area
        Assert.Equal("""{"\\\\.\\DISPLAY1":[10,20],"\\\\.\\DISPLAY2":[300,300]}""", m.FramesJson);
        var store = new SettingsStore();
        m.AlwaysShow = true;
        m.Save(store);
        m.HiddenFromCapture = false;
        m.Save(store);
        var back = new IslandModel();
        back.Load(store);
        Assert.Equal(m.FramesJson, back.FramesJson);
        Assert.True(back.AlwaysShow);
        Assert.False(back.HiddenFromCapture);
        Assert.True(new IslandModel().HiddenFromCapture); // the default: hidden
        back.ResetAll();
        back.Save(store);
        Assert.False(store.Contains(IslandModel.FramesKey));
        var bad = new IslandModel();
        bad.LoadFrames("not json");
        Assert.Empty(bad.Frames);
        bad.LoadFrames("""{"x":[1],"y":["a","b"],"z":[3,4]}""");
        Assert.Equal(new[] { "z" }, bad.Frames.Keys.ToArray());
    }

    // MARK: island fix (Sky 2026-10-09 15:50) — D1 open while live · D2 visibility, no linger · D3 per-display memory

    [Fact]
    public void TextOnAnAccentFillStaysReadable() // island fix R1
    {
        // build-B's indigo accent in dark: fill #2C06AB, Windows' on-accent text black → 1.7:1 — flip to white (≈12:1).
        Assert.False(NativeLook.OnAccentReadable((0x2C, 0x06, 0xAB), (0, 0, 0)));
        Assert.True(NativeLook.OnAccentReadable((0x2C, 0x06, 0xAB), (255, 255, 255)));
        // The default blue accent in dark (#60CDFF) with black text, and in light (#005FB8) with white text, stay as Windows made them.
        Assert.True(NativeLook.OnAccentReadable((0x60, 0xCD, 0xFF), (0, 0, 0)));
        Assert.True(NativeLook.OnAccentReadable((0x00, 0x5F, 0xB8), (255, 255, 255)));
        Assert.Equal(21, NativeLook.Contrast((0, 0, 0), (255, 255, 255)), 3);
        Assert.Equal(1, NativeLook.Contrast((10, 20, 30), (10, 20, 30)), 3);
        Assert.Equal(((byte)255, (byte)255, (byte)255), NativeLook.BestTextOn((0x2C, 0x06, 0xAB)));
        Assert.Equal(((byte)0, (byte)0, (byte)0), NativeLook.BestTextOn((0x60, 0xCD, 0xFF)));
    }

    [Fact]
    public void ShownIffLiveOrAlwaysShow_NoLinger()
    {
        var m = new IslandModel();
        foreach (var live in new[] { "Starting", "Recording", "Paused", "Stopping" }) Assert.True(m.ShouldShow(live), live);
        // Done / Failed (and every other non-live word) hide at once: there is no 10-minute linger after the last topic/brief.
        foreach (var off in new[] { "Idle", "Post", "Review", "Summarizing", "Done", "Failed" }) Assert.False(m.ShouldShow(off), off);
        Assert.True(IslandModel.CloseAnimation <= TimeSpan.FromMilliseconds(300)); // D2: the close animation, then gone
        m.AlwaysShow = true;
        Assert.True(m.ShouldShow("Idle")); // the idle wordmark
        Assert.True(m.ShouldShow("Done"));
    }

    [Fact]
    public void AnEngineGoneForTheGraceEndsTheLiveMeeting()
    {
        Assert.Equal("Recording", IslandModel.EffectiveState("Recording", null));
        Assert.Equal("Stopping", IslandModel.EffectiveState("Stopping", TimeSpan.FromSeconds(2.9)));
        Assert.Equal("Failed", IslandModel.EffectiveState("Stopping", IslandModel.EngineLostGrace));
        Assert.Equal("Failed", IslandModel.EffectiveState("Paused", TimeSpan.FromMinutes(1)));
        Assert.Equal("Idle", IslandModel.EffectiveState("Idle", TimeSpan.FromMinutes(1)));
        Assert.False(new IslandModel().ShouldShow(IslandModel.EffectiveState("Stopping", TimeSpan.FromSeconds(5))));
    }

    [Fact]
    public void OpenWhileLiveInEveryLiveState()
    {
        var m = new IslandModel();
        Assert.Equal(IslandMode.Closed, m.Mode);
        foreach (var s in new[] { "Starting", "Recording", "Paused", "Stopping" })
        {
            m.Present("m1", s);
            Assert.Equal(IslandMode.Open, m.Mode); // strip + brief pane, no hover needed
            Assert.Equal("m1", m.Meeting);
        }
        m.Present("m1", "Done");
        Assert.Equal(IslandMode.Closed, m.Mode);
        Assert.Null(m.Meeting);
        m.Present(null, "Idle");
        Assert.Equal(IslandMode.Closed, m.Mode); // nothing live: the closed pill is only the idle wordmark (with Always show)
    }

    [Fact]
    public void PointerLeaveNeverCollapses()
    {
        var m = new IslandModel();
        m.Present("m1", "Recording");
        for (int i = 0; i < 5; i++) Assert.Equal(IslandMode.Open, m.PointerLeft());
        Assert.Equal(IslandMode.Open, m.Mode);
        m.Present("m1", "Paused"); // a state change while the pointer is away keeps it open too
        Assert.Equal(IslandMode.Open, m.PointerLeft());
    }

    [Fact]
    public void ExplicitCollapseIsRememberedPerMeeting()
    {
        var m = new IslandModel();
        Assert.False(m.Collapse()); // nothing live: nothing to collapse
        m.Present("m1", "Recording");
        Assert.True(m.Collapse());
        Assert.Equal(IslandMode.Closed, m.Mode);
        Assert.True(m.IsCollapsed("m1"));
        Assert.False(m.Collapse()); // already closed
        // Every later state of the same meeting stays collapsed (pause, resume, stopping)…
        foreach (var s in new[] { "Paused", "Recording", "Stopping" })
        {
            m.Present("m1", s);
            Assert.Equal(IslandMode.Closed, m.Mode);
        }
        // …and a new meeting opens again: the memory is per meeting, not a global preference.
        m.Present("m1", "Done");
        m.Present("m2", "Starting");
        Assert.Equal(IslandMode.Open, m.Mode);
        Assert.False(m.IsCollapsed("m2"));
        // A click on m2's collapsed pill opens it and forgets m2's collapse; m1's stays remembered.
        Assert.True(m.Collapse());
        Assert.True(m.Expand());
        Assert.Equal(IslandMode.Open, m.Mode);
        Assert.False(m.IsCollapsed("m2"));
        Assert.True(m.IsCollapsed("m1"));
        m.Present("m2", "Recording");
        Assert.Equal(IslandMode.Open, m.Mode);
        // The idle wordmark cannot be expanded (its click opens theuth://meetings).
        m.Present(null, "Idle");
        Assert.False(m.Expand());
        Assert.Equal(IslandMode.Closed, m.Mode);
    }

    [Fact]
    public void PlacementMemoryIsPerDisplayAcrossADragBetweenMonitors()
    {
        // build-B has one display: the second-monitor drag is proven here. A drag that ends on DISPLAY2 remembers DISPLAY2's
        // offset (relative to its work area) and leaves DISPLAY1's alone; each display then places from its own memory.
        var m = new IslandModel();
        var on1 = new PxRect(100, 300, 440, 254);
        Assert.Equal(on1, m.DragEnded(Primary, on1));
        var on2 = new PxRect(1024 + 1800, -200 + 600, 880, 508); // the same window at 2×, far from DISPLAY2's default
        Assert.Equal(Second, IslandModel.DisplayFor(new[] { Primary, Second }, on2));
        Assert.Equal(on2, m.DragEnded(Second, on2));
        Assert.Equal((100, 300), m.Frames[Primary.Device]);
        Assert.Equal((1800, 600), m.Frames[Second.Device]);
        Assert.Equal((new PxRect(100, 300, 440, 254), true), m.Place(Primary, (440, 254)));
        Assert.Equal((new PxRect(2824, 400, 880, 508), true), m.Place(Second, (880, 508)));
        // The second monitor moves in the virtual-screen layout: its island moves with it.
        var moved = Second with { WorkArea = new PxRect(-2560, 0, 2560, 1400) };
        Assert.Equal(new PxRect(-760, 600, 880, 508), m.Place(moved, (880, 508)).Frame);
        // Double-click on DISPLAY2 resets DISPLAY2 only.
        m.SnapBack(Second, (880, 508));
        Assert.False(m.Frames.ContainsKey(Second.Device));
        Assert.True(m.Frames.ContainsKey(Primary.Device));
    }

    [Fact]
    public void GrabOffsetScalesWhenADragCrossesIntoADifferentDpi()
    {
        // The window is grabbed 30 px right of its left edge at 1×; on a 2× monitor the same spot is 60 px in.
        Assert.Equal((60, 24), IslandModel.ScaleGrab((30, 12), 1.0, 2.0));
        Assert.Equal((15, 6), IslandModel.ScaleGrab((30, 12), 2.0, 1.0));
        Assert.Equal((30, 12), IslandModel.ScaleGrab((30, 12), 1.5, 1.5));
        Assert.Equal((30, 12), IslandModel.ScaleGrab((30, 12), 0, 2.0)); // a bad scale changes nothing
    }

    [Fact]
    public void DisplayLookupAndClock()
    {
        var displays = new[] { Second, Primary };
        Assert.Equal(Primary, IslandModel.DisplayFor(displays, new PxRect(362, 6, 300, 36)));
        Assert.Equal(Second, IslandModel.DisplayFor(displays, new PxRect(2000, 0, 300, 36)));
        Assert.Equal(Primary, IslandModel.DisplayFor(displays, new PxRect(-5000, -5000, 300, 36))); // nowhere → primary
        Assert.Null(IslandModel.DisplayFor(Array.Empty<IslandDisplay>(), new PxRect(0, 0, 1, 1)));
        Assert.Equal("12:31", IslandModel.Clock(751_000));
        Assert.Equal("75:05", IslandModel.Clock(4_505_000));
    }
}

public sealed class MeetingReducerTests
{
    private static readonly DateTimeOffset T0 = new(2026, 10, 9, 2, 0, 0, TimeSpan.Zero);
    private static MeetingTopic Topic(string id, long at = 1000) => new(id, $"topic {id}", at);
    private static MeetingBrief Brief(string id, string source, string? topic = null, long at = 2000) => new(id, topic, $"brief {id}", new[] { "a", "b" }, source, at);
    private static MeetingSnapshot R(MeetingSnapshot s, MeetingChange e, DateTimeOffset? now = null) => MeetingReducer.Reduce(s, e, now ?? T0);

    private static MeetingSnapshot Recording() => R(MeetingSnapshot.Empty, new MeetingChange.Started("m1", "s1"));

    [Fact]
    public void BriefWalkWrapsAndPillsWalkToTheirBrief() // island fix §N + D3
    {
        var s = Recording() with
        {
            Topics = new[] { Topic("t1"), Topic("t2") with { Brief = "b2" }, Topic("t3") },
            Briefs = new[] { Brief("b1", "Auto", "t1"), Brief("b2", "Tap", "t2"), Brief("b3", "Deeper", "t1") },
            Cursor = 2,
        };
        // J/↓ (-1, older) from the newest steps to the older brief, and from the oldest wraps to the newest;
        // K/↑ (+1, newer) from the oldest steps to the newer brief, and from the newest wraps to the oldest.
        Assert.Equal(-1, MeetingReducer.NextBriefDelta);
        Assert.Equal(+1, MeetingReducer.PreviousBriefDelta);
        Assert.Equal(1, MeetingReducer.CycleIndex(s, MeetingReducer.NextBriefDelta));     // J from newest (2) → older (1)
        Assert.Equal(0, MeetingReducer.CycleIndex(s, MeetingReducer.PreviousBriefDelta)); // K from newest (2) wraps → oldest (0)
        var first = MeetingReducer.ShowAt(s, 0);
        Assert.Equal("b1", first.Current?.Id);
        Assert.Equal(2, MeetingReducer.CycleIndex(first, MeetingReducer.NextBriefDelta));     // J from oldest (0) wraps → newest (2)
        Assert.Equal(1, MeetingReducer.CycleIndex(first, MeetingReducer.PreviousBriefDelta)); // K from oldest (0) → newer (1)
        // Focused topic follows the shown brief's topic and E dismisses the focused topic (not always Topics[0]).
        Assert.Equal(1, MeetingReducer.FocusedTopicAfterBriefMove(MeetingReducer.ShowAt(s, 1), 0));
        Assert.Equal("t2", MeetingReducer.FocusedTopicId(s, 1));
        Assert.Equal("t3", MeetingReducer.FocusedTopicId(s, 99)); // clamped
        Assert.Null(MeetingReducer.FocusedTopicId(Recording(), 0));
        // A pill walks to its topic's brief (its own brief id first, else the newest naming it); none → -1 (tap asks for one).
        Assert.Equal(1, MeetingReducer.TopicBriefIndex(s, "t2"));
        Assert.Equal(2, MeetingReducer.TopicBriefIndex(s, "t1"));
        Assert.Equal(-1, MeetingReducer.TopicBriefIndex(s, "t3"));
        Assert.Equal(-1, MeetingReducer.CycleIndex(Recording(), +1));
        Assert.Same(s, MeetingReducer.ShowAt(s, 2)); // already there
        Assert.Equal(0, MeetingReducer.ShowAt(s, -5).Cursor); // clamped
    }

    [Fact]
    public void StartedResetsAndRecords()
    {
        var s = Recording();
        Assert.Equal("m1", s.Meeting);
        Assert.Equal("s1", s.Session);
        Assert.Equal("Recording", s.State);
        Assert.Equal(T0, s.ClockAt);
        Assert.Equal(-1, s.Cursor);
        Assert.Null(s.Current);
        Assert.True(s.IsLive);
    }

    [Fact]
    public void StateCarriesTheClockAndEndsTheCues()
    {
        var s = Recording() with { Listening = true, ApprovalWaiting = true, Activity = "thinking…" };
        // Another meeting's State is ignored.
        Assert.Same(s, R(s, new MeetingChange.State("other", "Paused", Array.Empty<string>())));
        var t1 = T0 + TimeSpan.FromSeconds(10);
        var p = R(s, new MeetingChange.State("m1", "Paused", new[] { "MicNoAec" }), t1);
        Assert.Equal(10_000, p.ElapsedMs);
        Assert.Equal(t1, p.ClockAt);
        Assert.True(p.Listening && p.ApprovalWaiting); // live: cues kept
        Assert.Equal("thinking…", p.Activity);
        Assert.Equal(new[] { "MicNoAec" }, p.Degraded);
        Assert.Equal(10_000, p.Elapsed(t1 + TimeSpan.FromSeconds(5))); // paused: the clock stands
        var d = R(p, new MeetingChange.State("m1", "Done", Array.Empty<string>()), t1 + TimeSpan.FromSeconds(5));
        Assert.False(d.Listening || d.ApprovalWaiting);
        Assert.Null(d.Activity);
        Assert.False(d.IsLive);
    }

    [Fact]
    public void TopicsAddReplaceAndRemove()
    {
        var s = Recording();
        s = R(s, new MeetingChange.TopicAdded("m1", Topic("t1")));
        s = R(s, new MeetingChange.TopicAdded("m1", Topic("t2")));
        s = R(s, new MeetingChange.TopicAdded("m1", Topic("t1", 5000))); // re-add moves it to the end
        Assert.Equal(new[] { "t2", "t1" }, s.Topics.Select(t => t.Id));
        Assert.Equal(5000, s.LastTopicOrBriefMs);
        s = MeetingReducer.MarkTapped(s, "t1");
        s = MeetingReducer.MarkTapped(s, "t1");
        Assert.Equal(new[] { "t1" }, s.Tapped);
        s = R(s, new MeetingChange.TopicRemoved("m1", "t1", "Viewed"));
        Assert.Equal(new[] { "t2" }, s.Topics.Select(t => t.Id));
        Assert.Empty(s.Tapped);
    }

    [Fact]
    public void BriefStackRuleAutoQueuesBehindASteppedBackCursor()
    {
        var s = Recording();
        s = R(s, new MeetingChange.Brief("m1", Brief("b1", "Auto")));
        Assert.Equal(0, s.Cursor);
        s = R(s, new MeetingChange.Brief("m1", Brief("b2", "Auto")));
        Assert.Equal(1, s.Cursor); // at the top: an Auto shows
        Assert.Equal(0, s.Unseen);
        s = MeetingReducer.Move(s, -1);
        Assert.Equal(0, s.Cursor);
        s = R(s, new MeetingChange.Brief("m1", Brief("b3", "Auto")));
        s = R(s, new MeetingChange.Brief("m1", Brief("b4", "Cache")));
        Assert.Equal(0, s.Cursor); // stepped back: queued
        Assert.Equal(2, s.Unseen);
        Assert.Equal("b1", s.Current!.Id);
        // Anything the user asked for jumps and clears the badge and the tapped mark.
        s = MeetingReducer.MarkTapped(s, "t9");
        s = R(s, new MeetingChange.Brief("m1", Brief("b5", "Tap", topic: "t9")));
        Assert.Equal(4, s.Cursor);
        Assert.Equal(0, s.Unseen);
        Assert.Empty(s.Tapped);
        Assert.Equal("b5", s.Current!.Id);
    }

    [Fact]
    public void MoveEatsTheBadgeUpwardsAndLeavesItDownwards()
    {
        var s = Recording();
        foreach (var id in new[] { "b1", "b2", "b3", "b4" }) s = R(s, new MeetingChange.Brief("m1", Brief(id, "Auto")));
        s = MeetingReducer.Move(s, -3);
        Assert.Equal(0, s.Cursor);
        s = s with { Unseen = 3 };
        s = MeetingReducer.Move(s, +1);
        Assert.Equal(1, s.Cursor);
        Assert.Equal(2, s.Unseen);
        s = MeetingReducer.Move(s, -1);
        Assert.Equal(2, s.Unseen); // down leaves it
        s = MeetingReducer.Move(s, +10);
        Assert.Equal(3, s.Cursor); // clamped
        Assert.Equal(0, s.Unseen);
        Assert.Same(s, MeetingReducer.Move(s, +1)); // no change → same instance
        Assert.Same(MeetingSnapshot.Empty, MeetingReducer.Move(MeetingSnapshot.Empty, +1));
    }

    [Fact]
    public void CuesPostReviewDeletedAndActivity()
    {
        var s = Recording();
        s = R(s, new MeetingChange.Listening("m1", true));
        s = R(s, new MeetingChange.ApprovalWaiting("m1", true));
        Assert.True(s.Listening && s.ApprovalWaiting);
        s = R(s, new MeetingChange.Activity("s1", "read_file…"));
        Assert.Equal("read_file…", s.Activity);
        Assert.Same(s, R(s, new MeetingChange.Activity("other", null)));
        s = R(s, new MeetingChange.PostProgress("m1", "Transcribing", 40));
        Assert.Equal("Post", s.State);
        Assert.Equal(("Transcribing", 40), s.Progress);
        s = R(s, new MeetingChange.State("m1", "Post", Array.Empty<string>(), "Diarizing"));
        Assert.NotNull(s.Progress); // a Post state keeps the progress
        Assert.Same(s, R(s, new MeetingChange.ReviewReady("other")));
        s = R(s, new MeetingChange.ReviewReady("m1"));
        Assert.Equal("Review", s.State);
        Assert.Null(s.Progress);
        Assert.Same(s, R(s, new MeetingChange.Deleted("other")));
        Assert.Same(MeetingSnapshot.Empty, R(s, new MeetingChange.Deleted("m1")));
    }

    [Fact]
    public void OracleRowsReplaceByBatchAndCap()
    {
        var s = Recording();
        s = R(s, new MeetingChange.OracleDeciding("m1", "batch-1"));
        Assert.Equal("batch-1", s.Deciding);
        s = R(s, new MeetingChange.OracleDecision("m1", new MeetingOracleRow("batch-1", "skip", false, null)));
        Assert.Null(s.Deciding);
        s = R(s, new MeetingChange.OracleDecision("m1", new MeetingOracleRow("batch-1", "brief", true, true))); // outcome update replaces
        Assert.Single(s.Oracle);
        Assert.Equal("brief", s.Oracle[0].Disposition);
        for (int i = 0; i < 60; i++) s = R(s, new MeetingChange.OracleDecision("m1", new MeetingOracleRow($"b{i}", "escalate", false, false)));
        Assert.Equal(MeetingReducer.OracleKeep, s.Oracle.Count);
        Assert.Equal("0 skipped · 0 briefs · 50 escalated · 0 tier 2 calls · agreed 0 %", MeetingReducer.OracleSummary(s.Oracle));
        Assert.Null(MeetingReducer.OracleSummary(Array.Empty<MeetingOracleRow>()));
        Assert.Equal("1 skipped · 1 brief · 0 escalated · 1 tier 2 call",
            MeetingReducer.OracleSummary(new[] { new MeetingOracleRow("x", "skip", true, null), new MeetingOracleRow("y", "brief", false, null) }));
    }

    [Fact]
    public void UtterancesRollPartialsAndRelabelCommittedRows()
    {
        var s = Recording();
        s = R(s, new MeetingChange.Utterance("m1", "System", 100, "hel", false, Final: false, null));
        s = R(s, new MeetingChange.Utterance("m1", "System", 100, "hello th", false, Final: false, null));
        Assert.Single(s.Lines); // the open row is replaced in place
        Assert.True(s.Lines[0].Open);
        s = R(s, new MeetingChange.Utterance("m1", "Mic", 120, "yes", true, Final: true, null));
        s = R(s, new MeetingChange.Utterance("m1", "System", 100, "hello there", false, Final: true, null));
        Assert.Equal(new[] { "yes", "hello there" }, s.Lines.Select(l => l.Text));
        Assert.Equal(new[] { "me:", "them:" }, s.Lines.Select(l => l.Who));
        // A labelled re-publish updates the committed row in place (07 §3).
        s = R(s, new MeetingChange.Utterance("m1", "System", 100, "hello there", false, Final: true, "s2"));
        Assert.Equal(2, s.Lines.Count);
        Assert.Equal("Speaker 2:", s.Lines[1].Who);
        Assert.Same(s, R(s, new MeetingChange.Utterance("other", "Mic", 1, "x", false, true, null)));
        for (int i = 0; i < 250; i++) s = R(s, new MeetingChange.Utterance("m1", "Mic", 1000 + i, $"l{i}", false, true, null));
        Assert.Equal(MeetingReducer.LinesKeep, s.Lines.Count);
    }

    [Fact]
    public void HydratePlacesTheCursorOnTheStatusBrief()
    {
        var briefs = new[] { Brief("b1", "Auto"), Brief("b2", "Tap"), Brief("b3", "Auto") };
        var s = MeetingReducer.Hydrate("m1", "s1", "Recording", Array.Empty<string>(), 5000, "b2", new[] { Topic("t1") }, true, briefs, Array.Empty<MeetingLine>(), T0);
        Assert.Equal(1, s.Cursor);
        Assert.Equal(5000, s.ElapsedMs);
        Assert.True(s.ApprovalWaiting);
        Assert.Equal(5000 + 2000, s.Elapsed(T0 + TimeSpan.FromSeconds(2)));
        var top = MeetingReducer.Hydrate("m1", "s1", "Recording", Array.Empty<string>(), 0, "missing", Array.Empty<MeetingTopic>(), false, briefs, Array.Empty<MeetingLine>(), T0);
        Assert.Equal(2, top.Cursor);
        var none = MeetingReducer.Hydrate(null, null, "Idle", Array.Empty<string>(), 0, null, Array.Empty<MeetingTopic>(), false, Array.Empty<MeetingBrief>(), Array.Empty<MeetingLine>(), T0);
        Assert.Equal(-1, none.Cursor);
        Assert.Null(none.LastTopicOrBriefMs);
    }

    // MARK: 158 §5 — the prompt (W1W)

    private static readonly MeetingProcess Zoom = new(4242, "Zoom.exe", null, true);
    private static MeetingDetection Zoomed() => new(Zoom, "zoom.exe", "2026-10-10T10:00:00Z", Array.Empty<MeetingProcess>());

    [Fact]
    public void DetectedPromptsAndClearsByAppId()
    {
        var s = R(MeetingSnapshot.Empty, new MeetingChange.Detected(Zoomed()));
        var p = Assert.IsType<MeetingPrompt.Detected>(s.Prompt);
        Assert.Equal("zoom.exe", p.Detection.AppId);
        Assert.Null(s.Meeting); // no meeting yet — the prompt alone shows the island
        // Another app's clear is not ours; ours (Not now / Never / Released) ends the prompt.
        Assert.Same(s, R(s, new MeetingChange.DetectionCleared("teams.exe", "NotNow")));
        Assert.Null(R(s, new MeetingChange.DetectionCleared("zoom.exe", "NotNow")).Prompt);
        Assert.Null(R(s, new MeetingChange.DetectionCleared("zoom.exe", "Never")).Prompt);
        // Start recording → `Started` resets the slice, prompt included (the engine's `Cleared::Started` then finds nothing).
        Assert.Null(R(s, new MeetingChange.Started("m1", "s1")).Prompt);
    }

    [Fact]
    public void AppReleasedAsksToStopWhileLiveAndEndsWithTheRecording()
    {
        var s = Recording();
        var stop = R(s, new MeetingChange.AppReleased("m1", Zoom, 30));
        Assert.Equal(new MeetingPrompt.Stop("m1", Zoom, 30), stop.Prompt);
        // Re-sent every 30 s: the newer count replaces the older.
        Assert.Equal(60u, Assert.IsType<MeetingPrompt.Stop>(R(stop, new MeetingChange.AppReleased("m1", Zoom, 60)).Prompt).ReleasedForS);
        // Another meeting's, or not live: ignored.
        Assert.Same(s, R(s, new MeetingChange.AppReleased("m2", Zoom, 30)));
        Assert.Null(R(R(s, new MeetingChange.State("m1", "Done", Array.Empty<string>())), new MeetingChange.AppReleased("m1", Zoom, 30)).Prompt);
        // Stop → Stopping clears it; Paused keeps it (still live).
        Assert.Null(R(stop, new MeetingChange.State("m1", "Stopping", Array.Empty<string>())).Prompt);
        Assert.NotNull(R(stop, new MeetingChange.State("m1", "Paused", Array.Empty<string>())).Prompt);
        // A detection prompt is not the meeting's: a State change leaves it.
        var det = R(MeetingSnapshot.Empty, new MeetingChange.Detected(Zoomed()));
        Assert.NotNull(R(det, new MeetingChange.State("m9", "Done", Array.Empty<string>())).Prompt);
    }

    // MARK: 158 §5.2 (c) / §9.4 — the upcoming brief and the project chip (W3W)

    private static readonly MeetingEventRef Weekly = new("ics:weekly:", "Weekly sync", "2026-10-10T10:04:00Z", "2026-10-10T10:34:00Z", new[] { "Priya Shah", "Tom Okafor" });
    private static readonly DateTimeOffset T10 = new(2026, 10, 10, 10, 0, 0, TimeSpan.Zero);

    [Fact]
    public void UpcomingShowsAloneOrAboveTheDetectionAndClearsAtStartPlusFiveOrOnStart()
    {
        var up = new MeetingChange.Upcoming(Weekly, "theuth", new[] { "Last time: cutover moved to Nov 3" });
        var s = MeetingReducer.Reduce(MeetingSnapshot.Empty, up, T10);
        var u = Assert.IsType<MeetingUpcoming>(s.Upcoming);
        Assert.Equal(("ics:weekly:", "theuth", 1), (u.Event.Id, u.Project, u.Brief.Count));
        Assert.True(s.Prompting);
        Assert.Null(s.Prompt);
        // Both apply (different events): the detection prompt arrives and the upcoming brief stays above it; its clear leaves the brief.
        var both = R(s, new MeetingChange.Detected(Zoomed()));
        Assert.NotNull(both.Prompt);
        Assert.Same(u, both.Upcoming);
        Assert.False(both.UpcomingMerged);
        Assert.Same(u, R(both, new MeetingChange.DetectionCleared("zoom.exe", "NotNow")).Upcoming);
        // A re-send with `brief: null` keeps the bullets it had (an empty brief never replaces a non-empty one); a newer event replaces.
        Assert.Equal(u.Brief, MeetingReducer.Reduce(s, new MeetingChange.Upcoming(Weekly, null, null), T10).Upcoming!.Brief);
        Assert.Equal("ics:other:", MeetingReducer.Reduce(s, new MeetingChange.Upcoming(Weekly with { Id = "ics:other:" }, null, null), T10).Upcoming!.Event.Id);
        Assert.Empty(MeetingReducer.Reduce(s, new MeetingChange.Upcoming(Weekly with { Id = "ics:other:" }, null, null), T10).Upcoming!.Brief);
        // Never beside a live meeting: ignored while live, cleared when the meeting goes live.
        var live = Recording();
        Assert.Same(live, MeetingReducer.Reduce(live, up, T10));
        Assert.Null(R(s, new MeetingChange.State("m1", "Recording", Array.Empty<string>())).Upcoming);
        Assert.NotNull(R(s, new MeetingChange.State("m1", "Done", Array.Empty<string>())).Upcoming);
        // §9.4: clears at start + 5 min, not before; a meeting starting empties the slice.
        Assert.Same(s, MeetingReducer.Expire(s, T10 + TimeSpan.FromMinutes(9)));
        Assert.Null(MeetingReducer.Expire(s, T10 + TimeSpan.FromMinutes(9) + TimeSpan.FromSeconds(1)).Upcoming);
        Assert.Null(R(s, new MeetingChange.Started("m1", "s1")).Upcoming);
        Assert.False(R(s, new MeetingChange.Started("m1", "s1")).Prompting);
    }

    [Fact]
    public void DismissedUpcomingIgnoresTheEnginesResends()
    {
        var up = new MeetingChange.Upcoming(Weekly, "theuth", Array.Empty<string>());
        var s = MeetingReducer.DismissUpcoming(MeetingReducer.Reduce(MeetingSnapshot.Empty, up, T10));
        Assert.Null(s.Upcoming);
        Assert.Equal("ics:weekly:", s.UpcomingDismissed);
        Assert.Same(s, MeetingReducer.Reduce(s, up, T10)); // the one-minute tick re-sends it: ignored
        Assert.NotNull(MeetingReducer.Reduce(s, new MeetingChange.Upcoming(Weekly with { Id = "ics:next:" }, null, null), T10).Upcoming); // another event shows
        Assert.Same(MeetingSnapshot.Empty, MeetingReducer.DismissUpcoming(MeetingSnapshot.Empty)); // nothing to dismiss
    }

    [Fact]
    public void ADetectionOfTheSameEventMergesTheUpcomingIntoOnePane()
    {
        var s = MeetingReducer.Reduce(MeetingSnapshot.Empty, new MeetingChange.Upcoming(Weekly, "theuth", new[] { "Open: SRE-2386 owner still unassigned" }), T10);
        // The engine's `Detected` names the same event, no brief / project of its own: the prompt shows the upcoming's bullets and chip.
        var merged = R(s, new MeetingChange.Detected(Zoomed() with { Event = Weekly }));
        Assert.True(merged.UpcomingMerged);
        Assert.NotNull(merged.Upcoming); // kept: Not now on the prompt leaves the card standing alone again
        var shown = merged.DetectedShown!;
        Assert.Equal(("theuth", "Open: SRE-2386 owner still unassigned"), (shown.Project, Assert.Single(shown.Brief!)));
        Assert.Equal(("zoom.exe", "ics:weekly:"), (shown.AppId, shown.Event!.Id));
        Assert.False(R(merged, new MeetingChange.DetectionCleared("zoom.exe", "NotNow")).UpcomingMerged);
        // The detection's own non-empty brief / project win; an empty one does not replace the upcoming's.
        var own = R(s, new MeetingChange.Detected(Zoomed() with { Event = Weekly, Project = "ops", Brief = new[] { "own" } })).DetectedShown!;
        Assert.Equal(("ops", "own"), (own.Project, Assert.Single(own.Brief!)));
        var empty = R(s, new MeetingChange.Detected(Zoomed() with { Event = Weekly, Brief = Array.Empty<string>() })).DetectedShown!;
        Assert.Equal("Open: SRE-2386 owner still unassigned", Assert.Single(empty.Brief!));
        // Unmerged: the detection is shown as it came.
        var plain = R(s, new MeetingChange.Detected(Zoomed()));
        Assert.Null(plain.DetectedShown!.Brief);
        Assert.Null(MeetingSnapshot.Empty.DetectedShown);
    }

    [Fact]
    public void UpcomingCopyAndTheEventLine()
    {
        var u = new MeetingUpcoming(Weekly, "theuth", Array.Empty<string>());
        Assert.Equal("In 4 min · Weekly sync", u.Headline(T10));
        Assert.Equal("In 1 min · Weekly sync", u.Headline(T10 + TimeSpan.FromSeconds(3 * 60 + 30))); // ceil: 30 s left is still "1 min"
        Assert.Equal("Now · Weekly sync", u.Headline(T10 + TimeSpan.FromMinutes(6)));
        Assert.Equal("From the last meetings in theuth · attendees Priya Shah, Tom Okafor", u.SourceLine);
        Assert.Equal("From the last meetings in theuth", (u with { Event = Weekly with { Attendees = Array.Empty<string>() } }).SourceLine);
        Assert.Null((u with { Project = null }).SourceLine); // §9.4: no project, no brief source
        Assert.False(u.Expired(T10 + TimeSpan.FromMinutes(9)));
        Assert.True(u.Expired(T10 + TimeSpan.FromMinutes(10)));
        // (b): "<Title> · <hh:mm>–<hh:mm>" in local time; the title alone when the times do not parse.
        var local = Weekly.StartAt!.Value.ToLocalTime();
        Assert.Equal($"Weekly sync · {local:HH:mm}–{local + TimeSpan.FromMinutes(30):HH:mm}", Weekly.Line);
        Assert.Equal("Weekly sync", (Weekly with { Start = "soon", End = "" }).Line);
        Assert.Equal("Weekly sync", new MeetingUpcoming(Weekly with { Start = "" }, null, Array.Empty<string>()).Headline(T10));
    }

    [Fact]
    public void APromptShowsAndOpensTheIslandWithoutAMeeting_AndGoesWithoutLinger()
    {
        var m = new IslandModel();
        m.Present(null, "Idle", prompt: true);
        Assert.True(m.HasPrompt);
        Assert.True(m.ShouldShow("Idle"));
        Assert.Equal(IslandMode.Open, m.Mode); // the prompt is content, not a pill
        Assert.Null(m.Meeting);
        Assert.False(m.Collapse()); // answered, not hidden
        m.Present(null, "Idle", prompt: false);
        Assert.False(m.ShouldShow("Idle")); // D2 no-linger: gone at once when the prompt clears
        Assert.Equal(IslandMode.Closed, m.Mode);
        // The stop prompt re-opens a meeting the user had collapsed, and stays open until answered.
        m.Present("m1", "Recording");
        Assert.True(m.Collapse());
        m.Present("m1", "Recording", prompt: true);
        Assert.Equal(IslandMode.Open, m.Mode);
        Assert.False(m.Collapse());
        m.Present("m1", "Recording", prompt: false);
        Assert.Equal(IslandMode.Closed, m.Mode); // the per-meeting collapse memory still stands
    }

    // MARK: Lane 3 — 173 capture health warnings, keptReleasedForS mute, detected Title/Context, calendar mapping

    [Fact]
    public void KeepRecordingMutesGrowingAppReleasedCountsAndRePromptsOnFreshEpisode()
    {
        var s = Recording();
        var stop30 = R(s, new MeetingChange.AppReleased("m1", Zoom, 30));
        Assert.IsType<MeetingPrompt.Stop>(stop30.Prompt);
        var kept = MeetingReducer.KeepRecording(stop30);
        Assert.Null(kept.Prompt);
        Assert.Equal(30u, kept.KeptReleasedForS);
        // Engine re-sends every 30 s with growing counts (60, 90): suppressed.
        Assert.Same(kept, R(kept, new MeetingChange.AppReleased("m1", Zoom, 60)));
        Assert.Same(kept, R(kept, new MeetingChange.AppReleased("m1", Zoom, 90)));
        // Fresh release episode (smaller or equal count): asks again and clears the mute.
        var fresh = R(kept, new MeetingChange.AppReleased("m1", Zoom, 30));
        var p = Assert.IsType<MeetingPrompt.Stop>(fresh.Prompt);
        Assert.Equal(30u, p.ReleasedForS);
        Assert.Null(fresh.KeptReleasedForS);
        // Ending the recording clears KeptReleasedForS too.
        Assert.Null(R(kept, new MeetingChange.State("m1", "Done", Array.Empty<string>())).KeptReleasedForS);
    }

    [Fact]
    public void DetectedStartMetadataPassesTitleAndTruncatedContext()
    {
        var detNoEvent = Zoomed();
        Assert.Equal((null, null), MeetingReducer.DetectedStartMetadata(detNoEvent));
        var longDesc = new string('x', 1200);
        var ev = Weekly with { Description = longDesc };
        var det = detNoEvent with { Event = ev };
        var (title, ctx) = MeetingReducer.DetectedStartMetadata(det);
        Assert.Equal("Weekly sync", title);
        Assert.Equal(1000, ctx!.Length);
    }

    [Fact]
    public void CaptureHealthReducesRendersWarningsBadgesAndCollapsedPill()
    {
        var s = R(MeetingSnapshot.Empty, new MeetingChange.Started("m1", "s1", "Zoom"));
        Assert.Equal("Zoom", s.App);
        Assert.True(s.Capture.IsOk);
        Assert.Null(MeetingReducer.CaptureWarning(s.Capture, s.App));
        Assert.Null(MeetingReducer.CaptureBadge(s.Capture));
        Assert.Null(MeetingReducer.CapturePill(s.Capture, s.App));

        // Another meeting's Capture event is ignored.
        var rec = new MeetingCaptureStatus(MeetingCaptureHealth.Ok, new MeetingCaptureHealth("Recovering", "Stalled", "2026-10-10T10:15:00Z"));
        Assert.Same(s, R(s, new MeetingChange.Capture("other", rec)));

        var s1 = R(s, new MeetingChange.Capture("m1", rec));
        Assert.Contains("Not hearing Zoom since", MeetingReducer.CaptureWarning(s1.Capture, s1.App));
        Assert.Contains("reconnecting…", MeetingReducer.CaptureWarning(s1.Capture, s1.App));
        Assert.Equal("reconnecting audio", MeetingReducer.CaptureBadge(s1.Capture));
        Assert.Equal("Not hearing Zoom", MeetingReducer.CapturePill(s1.Capture, s1.App));

        // Both tracks lost: system first, then mic joined with " · ".
        var bothLost = new MeetingCaptureStatus(
            new MeetingCaptureHealth("Lost", "PermissionDenied", "2026-10-10T10:16:00Z"),
            new MeetingCaptureHealth("Lost", "Silent", "2026-10-10T10:15:00Z"));
        var s2 = R(s1, new MeetingChange.Capture("m1", bothLost));
        var warn = MeetingReducer.CaptureWarning(s2.Capture, s2.App)!;
        Assert.Contains("Still silent — check the output device", warn);
        Assert.Contains(" · ", warn);
        Assert.Contains("Microphone permission is off", warn);
        Assert.Equal("system audio lost", MeetingReducer.CaptureBadge(s2.Capture));
        Assert.Equal("Not hearing Zoom", MeetingReducer.CapturePill(s2.Capture, s2.App));

        // System degraded fallback + StripBadges dedupes against SystemAudioFallback degradation.
        var degraded = new MeetingCaptureStatus(MeetingCaptureHealth.Ok, new MeetingCaptureHealth("Degraded", "Silent"));
        var s3 = R(s2, new MeetingChange.Capture("m1", degraded));
        s3 = R(s3, new MeetingChange.State("m1", "Recording", new[] { "MicNoAec", "PermissionDenied:Microphone", """SystemAudioFallback:{"reason":"Silent","at_ms":10,"until_ms":null}""" }));
        Assert.Equal("Zoom's audio tap failed; recording all system audio instead", MeetingReducer.CaptureWarning(s3.Capture, s3.App));
        Assert.Equal("Recording all system audio", MeetingReducer.CapturePill(s3.Capture, s3.App));
        var badges = MeetingReducer.StripBadges(s3);
        Assert.Equal(new[] { "headphones recommended", "system audio fallback" }, badges);

        // Mic-only warning when system is Ok.
        var micLost = new MeetingCaptureStatus(new MeetingCaptureHealth("Lost", "Failed", "2026-10-10T10:20:00Z"), MeetingCaptureHealth.Ok);
        var s4 = R(s3, new MeetingChange.Capture("m1", micLost));
        Assert.Equal("mic lost", MeetingReducer.CaptureBadge(s4.Capture));
        Assert.Equal("Not hearing your microphone", MeetingReducer.CapturePill(s4.Capture, s4.App));

        // Leaving live state resets Capture to Ok.
        var done = R(s4, new MeetingChange.State("m1", "Done", Array.Empty<string>()));
        Assert.True(done.Capture.IsOk);
    }

    [Fact]
    public void CalendarMappingExtractsJoinLinksAndMapsFieldsToCalEvent()
    {
        // Google redirect unwrap + meeting host matching.
        var wrapped = new Uri("https://www.google.com/url?q=https%3A%2F%2Fus02web.zoom.us%2Fj%2F123456&sa=D");
        var found = CalendarJoinLink.Find(wrapped, null, null);
        Assert.Equal("https://us02web.zoom.us/j/123456", found!.AbsoluteUri);
        Assert.Equal("us02web.zoom.us", found.Host);

        // Bare link in notes with trailing punctuation; non-meeting URI ignored.
        var fromNotes = CalendarJoinLink.Find(new Uri("https://example.com/agenda"), "Room 4", "Join at meet.google.com/abc-defg-hij.");
        Assert.Equal("https://meet.google.com/abc-defg-hij", fromNotes!.AbsoluteUri);
        Assert.Equal("meet.google.com", fromNotes.Host);

        // Teams & Webex hosts match; unrelated URL returns null.
        Assert.Equal("teams.microsoft.com", CalendarJoinLink.Find(null, "https://teams.microsoft.com/l/meetup-join/xyz", null)!.Host);
        Assert.Equal("acme.webex.com", CalendarJoinLink.Find(null, null, "https://acme.webex.com/meet/room")!.Host);
        Assert.Null(CalendarJoinLink.Find(new Uri("https://example.com"), "Cafe", "No link here"));

        // Full CalEvent mapping: id, RFC 3339 UTC whole seconds, attendee email local-part fallback, mailto: strip, ICS status.
        var start = new DateTimeOffset(2026, 10, 10, 14, 0, 0, TimeSpan.FromHours(2)); // 12:00 UTC
        var end = start.AddMinutes(30);
        var occ = start;
        var fields = new CalendarEventFields(
            Uid: "uid-42",
            Title: "Weekly sync",
            Start: start,
            End: end,
            IsAllDay: false,
            Tz: "Europe/Berlin",
            Location: "https://teams.live.com/meet/999",
            Notes: "Agenda notes",
            Organizer: new CalendarPerson("", "mailto:alice@example.com", CalendarResponseStatus.Accepted),
            Attendees: new[]
            {
                new CalendarPerson("Bob", "bob@example.com", CalendarResponseStatus.Tentative, IsMe: true),
                new CalendarPerson(null, "mailto:carol@example.com", CalendarResponseStatus.Declined),
                new CalendarPerson("Dan", null, CalendarResponseStatus.Pending),
            },
            Occurrence: occ,
            Cancelled: false);

        var cal = CalendarMapping.ToCalEvent(fields);
        Assert.Equal("eventkit:uid-42:2026-10-10T12:00:00Z", cal.Id);
        Assert.Equal("eventkit", cal.Source);
        Assert.Equal("2026-10-10T12:00:00Z", cal.Start);
        Assert.Equal("2026-10-10T12:30:00Z", cal.End);
        Assert.Equal("2026-10-10T12:00:00Z", cal.RecurrenceId);
        Assert.Equal("https://teams.live.com/meet/999", cal.JoinUrl);
        Assert.Equal("teams.live.com", cal.JoinHost);
        Assert.Equal(("alice", "alice@example.com", "ACCEPTED"), (cal.Organizer!.Name, cal.Organizer.Email, cal.Organizer.Status));
        Assert.Equal(3, cal.Attendees.Count);
        Assert.Equal(("Bob", "TENTATIVE", true), (cal.Attendees[0].Name, cal.Attendees[0].Status, cal.Attendees[0].IsMe));
        Assert.Equal(("carol", "carol@example.com", "DECLINED"), (cal.Attendees[1].Name, cal.Attendees[1].Email, cal.Attendees[1].Status));
        Assert.Equal(("Dan", null, "NEEDS-ACTION"), (cal.Attendees[2].Name, cal.Attendees[2].Email, cal.Attendees[2].Status));

        // Window is -1d .. +14d; EventKit stream toggle decodes.
        var (w0, w1) = CalendarMapping.Window(T10);
        Assert.Equal(T10 - TimeSpan.FromDays(1), w0);
        Assert.Equal(T10 + TimeSpan.FromDays(14), w1);
        Assert.True(CalendarMapping.DecodeEventKitToggle("EventKit", """{"type":"EventKit","enabled":true}"""u8));
        Assert.False(CalendarMapping.DecodeEventKitToggle("EventKit", """{"type":"EventKit","enabled":false}"""u8));
        Assert.Null(CalendarMapping.DecodeEventKitToggle("SourcesChanged", """{"type":"SourcesChanged"}"""u8));
    }
}