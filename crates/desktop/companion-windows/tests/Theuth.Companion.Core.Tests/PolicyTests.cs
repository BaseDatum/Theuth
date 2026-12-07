namespace Theuth.Companion.Core.Tests;

// Port of PolicyTests.swift. Swift's `#expect` captured operands as values, so every reducer call was hoisted into a
// `let`; the C# asserts read the same way.

internal static class PolicyFx
{
    public static readonly DateTimeOffset T0 = DateTimeOffset.FromUnixTimeSeconds(1_791_448_800);

    /// <summary>An attention item without an <c>alert</c> (must never notify).</summary>
    public static AttentionItem Unalerted(string id, AttentionKind kind, string agent = "w2", string? detail = null) => new()
    {
        Id = id,
        Kind = kind,
        Title = $"title {id}",
        Detail = detail,
        AtMs = 1_791_448_000_000,
        Agent = agent,
        Approval = kind == AttentionKind.Approval ? $"ap-{id}" : null,
        Alert = null,
    };

    /// <summary>An attention item carrying an engine <c>alert</c> (or explicitly blanked).</summary>
    public static AttentionItem Alerted(string id, AttentionKind kind, AlertClass cls = AlertClass.NeedsYou, ulong episode = 1,
        bool blanked = false, string agent = "w2", string session = "s1", string? detail = null) => new()
    {
        Id = id,
        Kind = kind,
        Title = $"title {id}",
        Detail = detail,
        AtMs = 1_791_448_000_000,
        Agent = agent,
        Session = session,
        Approval = kind == AttentionKind.Approval ? $"ap-{id}" : null,
        Alert = blanked ? null : new Alert($"{id}@{episode}", cls, $"why {id}", episode),
    };

    public static DateTimeOffset At(double s) => T0.AddSeconds(s);

    /// <summary>A policy primed with an empty list so every later item is "new".</summary>
    public static NotificationPolicy Primed(NotificationPrefs? prefs = null)
    {
        var p = new NotificationPolicy(prefs ?? new NotificationPrefs());
        _ = p.Update(Array.Empty<AttentionItem>(), At(-1));
        return p;
    }
}

public sealed class PolicyClassTests
{
    private static readonly DateTimeOffset T0 = PolicyFx.T0;

    [Fact]
    public void OnlyAlertBearingItemsNotify()
    {
        // Without an alert, every kind maps to Never and never posts.
        var allKinds = new[]
        {
            AttentionKind.Approval, AttentionKind.Ask, AttentionKind.Decision, AttentionKind.Secret, AttentionKind.Handoff,
            AttentionKind.Review, AttentionKind.Hire, AttentionKind.Finished, AttentionKind.Blocked, AttentionKind.Budget,
            AttentionKind.Node, AttentionKind.Show, AttentionKind.Resume, AttentionKind.Other("later"),
        };
        Assert.All(allKinds, k => Assert.Equal(NotificationClass.Never, NotificationPolicy.ClassOf(PolicyFx.Unalerted("x", k))));
        Assert.Equal(NotificationClass.Never, NotificationPolicy.ClassOf(PolicyFx.Unalerted("b", AttentionKind.Budget, detail: "paused at the cap")));

        var p = PolicyFx.Primed();
        var items = allKinds.Select((k, i) => PolicyFx.Unalerted($"{k.RawValue}:{i}", k, detail: k == AttentionKind.Budget ? "paused at the cap" : null)).ToList();
        Assert.True(p.Update(items, T0).IsEmpty);
        Assert.True(p.HeldCount == 0 && !p.InFlood);
        Assert.True(p.Breakpoint(PolicyFx.At(1)).IsEmpty);
        Assert.True(p.Tick(PolicyFx.At(130)).IsEmpty);

        // With an alert, the engine's AlertClass rules: needs_you → Blocking, finished → Deferrable.
        Assert.Equal(NotificationClass.Blocking, NotificationPolicy.ClassOf(PolicyFx.Alerted("review:1", AttentionKind.Review, AlertClass.NeedsYou)));
        Assert.Equal(NotificationClass.Blocking, NotificationPolicy.ClassOf(PolicyFx.Alerted("budget:1", AttentionKind.Budget, AlertClass.NeedsYou, detail: "paused at the cap")));
        Assert.Equal(NotificationClass.Deferrable, NotificationPolicy.ClassOf(PolicyFx.Alerted("finished:1", AttentionKind.Finished, AlertClass.Finished)));
        Assert.Equal(NotificationClass.Deferrable, NotificationPolicy.ClassOf(PolicyFx.Alerted("ask:1", AttentionKind.Ask, AlertClass.Finished)));
    }

    [Fact]
    public void BlockingAlertIsImmediateActiveSilent()
    {
        var p = PolicyFx.Primed();
        var output = p.Update(new[] { PolicyFx.Alerted("ask:1", AttentionKind.Ask, AlertClass.NeedsYou), PolicyFx.Unalerted("approval:1", AttentionKind.Approval), PolicyFx.Unalerted("show:1", AttentionKind.Show) }, T0);
        var b = Assert.Single(output.Post);
        Assert.True(b.Id == "ask:1@1" && b.Body == "why ask:1" && b.Category == BannerCategory.Question && b.Level == BannerLevel.Active && !b.Sound && b.Thread == "w2");
        Assert.Equal(new[] { "ask:1" }, b.ItemIds);
        Assert.Empty(output.Withdraw);
    }

    [Fact]
    public void FirstSnapshotIsSeededNotPosted()
    {
        var p = new NotificationPolicy();
        var seed = p.Update(new[] { PolicyFx.Alerted("ask:old", AttentionKind.Ask, AlertClass.NeedsYou), PolicyFx.Alerted("finished:old", AttentionKind.Finished, AlertClass.Finished) }, T0);
        Assert.True(seed.IsEmpty);
        var output = p.Update(new[] { PolicyFx.Alerted("ask:old", AttentionKind.Ask, AlertClass.NeedsYou), PolicyFx.Alerted("finished:old", AttentionKind.Finished, AlertClass.Finished), PolicyFx.Alerted("ask:new", AttentionKind.Ask, AlertClass.NeedsYou) }, PolicyFx.At(1));
        Assert.Equal(new[] { "ask:new@1" }, output.Post.Select(b => b.Id)); // only the genuinely new alert posts
    }
}

public sealed class PolicyDeferralTests
{
    private static readonly DateTimeOffset T0 = PolicyFx.T0;
    private static DateTimeOffset At(double s) => PolicyFx.At(s);

    [Fact]
    public void HeldUntilBreakpointThenOneBatch()
    {
        var p = PolicyFx.Primed(new NotificationPrefs { Blocking = NotifyMode.AtBreak });
        var a = p.Update(new[] { PolicyFx.Alerted("review:1", AttentionKind.Review, AlertClass.NeedsYou) }, T0);
        var b2 = p.Update(new[] { PolicyFx.Alerted("review:1", AttentionKind.Review, AlertClass.NeedsYou), PolicyFx.Alerted("finished:1", AttentionKind.Finished, AlertClass.Finished, agent: "w1") }, At(10));
        Assert.True(a.IsEmpty && b2.IsEmpty && p.HeldCount == 2);
        var early = p.Tick(At(60));
        Assert.True(early.IsEmpty); // the cap has not elapsed
        var output = p.Breakpoint(At(70));
        var b = Assert.Single(output.Post);
        Assert.True(b.Category == BannerCategory.Batch && b.Level == BannerLevel.Passive && !b.Sound && b.Body == "1 for later · 1 finished");
        Assert.Equal(new HashSet<string> { "review:1", "finished:1" }, b.ItemIds.ToHashSet());
        Assert.Equal(0, p.HeldCount);
    }

    [Fact]
    public void BlankingAHeldItemsAlertDropsItFromTheBatch()
    {
        var p = PolicyFx.Primed();
        _ = p.Update(new[] { PolicyFx.Alerted("finished:1", AttentionKind.Finished, AlertClass.Finished), PolicyFx.Alerted("finished:2", AttentionKind.Finished, AlertClass.Finished) }, T0);
        Assert.Equal(2, p.HeldCount);
        _ = p.Update(new[] { PolicyFx.Alerted("finished:1", AttentionKind.Finished, AlertClass.Finished, blanked: true), PolicyFx.Alerted("finished:2", AttentionKind.Finished, AlertClass.Finished) }, At(5));
        Assert.Equal(1, p.HeldCount);
        var output = p.Breakpoint(At(10));
        var b = Assert.Single(output.Post);
        Assert.Equal("finished:2@1", b.Id);
        Assert.Equal(new[] { "finished:2" }, b.ItemIds);
    }

    [Fact]
    public void SingleHeldItemKeepsItsOwnCategory()
    {
        var p = PolicyFx.Primed();
        _ = p.Update(new[] { PolicyFx.Alerted("finished:1", AttentionKind.Finished, AlertClass.Finished) }, T0);
        var output = p.Breakpoint(At(5));
        Assert.Equal(new[] { BannerCategory.Finished }, output.Post.Select(b => b.Category));
        Assert.Equal(new[] { BannerLevel.Passive }, output.Post.Select(b => b.Level));
        Assert.Equal(new[] { false }, output.Post.Select(b => b.Sound));
    }

    [Fact]
    public void TwoMinuteCapReleasesWithoutBreakpoint()
    {
        var p = PolicyFx.Primed();
        _ = p.Update(new[] { PolicyFx.Alerted("finished:1", AttentionKind.Finished, AlertClass.Finished) }, T0);
        var before = p.Tick(At(119));
        var after = p.Tick(At(120));
        Assert.True(before.IsEmpty);
        Assert.Equal(new[] { "finished:1@1" }, after.Post.Select(b => b.Id));
    }

    [Fact]
    public void SteadyStateOneDeferrablePerTwoMinutes()
    {
        var p = PolicyFx.Primed();
        _ = p.Update(new[] { PolicyFx.Alerted("finished:1", AttentionKind.Finished, AlertClass.Finished) }, T0);
        var first = p.Breakpoint(At(1));
        Assert.Single(first.Post);
        _ = p.Update(new[] { PolicyFx.Alerted("finished:1", AttentionKind.Finished, AlertClass.Finished), PolicyFx.Alerted("finished:2", AttentionKind.Finished, AlertClass.Finished) }, At(30));
        var inWindow = p.Breakpoint(At(40));
        Assert.True(inWindow.IsEmpty); // held even at a breakpoint inside the rate window
        var edge = p.Tick(At(120));
        var past = p.Tick(At(121));
        Assert.True(edge.IsEmpty);
        Assert.Equal(new[] { "finished:2@1" }, past.Post.Select(b => b.Id)); // the pending breakpoint releases once the window passes
    }

    [Fact]
    public void PerClassModesOverrideTheDefaults()
    {
        var prefs = new NotificationPrefs { Blocking = NotifyMode.AtBreak, Deferrable = NotifyMode.Immediate };
        var p = PolicyFx.Primed(prefs);
        var output = p.Update(new[] { PolicyFx.Alerted("ask:1", AttentionKind.Ask, AlertClass.NeedsYou), PolicyFx.Alerted("finished:1", AttentionKind.Finished, AlertClass.Finished) }, T0);
        Assert.Equal(new[] { "finished:1@1" }, output.Post.Select(b => b.Id));
        Assert.Equal(new[] { BannerLevel.Passive }, output.Post.Select(b => b.Level));
        Assert.Equal(1, p.HeldCount);
        var released = p.Breakpoint(At(1));
        Assert.Equal(new[] { "ask:1@1" }, released.Post.Select(b => b.Id));
    }
}

public sealed class PolicyFloodPauseWithdrawTests
{
    private static readonly DateTimeOffset T0 = PolicyFx.T0;
    private static DateTimeOffset At(double s) => PolicyFx.At(s);

    [Fact]
    public void FloodOnlyCountsAlertBearingNeedsYouItems()
    {
        var p = PolicyFx.Primed();
        // 12 unalerted items must never enter flood or post a summary banner.
        var unalertedItems = Enumerable.Range(1, 12).Select(i => PolicyFx.Unalerted($"ask:{i}", AttentionKind.Ask, agent: $"w{i}")).ToList();
        Assert.True(p.Update(unalertedItems, T0).IsEmpty);
        Assert.False(p.InFlood);

        // 11 alert-bearing needs_you items enter flood with one summary banner.
        var items = Enumerable.Range(1, 11).Select(i => PolicyFx.Alerted($"ask:{i}", AttentionKind.Ask, AlertClass.NeedsYou, agent: $"w{i}")).ToList();
        var enter = p.Update(items, At(1));
        Assert.Equal(new[] { Banner.FloodId }, enter.Post.Select(b => b.Id));
        Assert.Equal("11 agents need you — open the panel", enter.Post.First().Body);
        Assert.True(p.InFlood);
        items.Add(PolicyFx.Alerted("ask:12", AttentionKind.Ask, AlertClass.NeedsYou));
        var more = p.Update(items, At(2));
        Assert.True(more.IsEmpty); // no per-item banners while flooded
        var refreshed = p.Breakpoint(At(3));
        Assert.Equal(new[] { "12 agents need you — open the panel" }, refreshed.Post.Select(b => b.Body)); // the count refreshes at a breakpoint
        var drained = p.Update(items.Take(5).ToList(), At(4));
        Assert.Equal(new[] { Banner.FloodId }, drained.Withdraw);
        Assert.False(p.InFlood);
    }

    [Fact]
    public void FloodStaysSilentWhenBlockingIsOff()
    {
        var p = PolicyFx.Primed(new NotificationPrefs { Blocking = NotifyMode.Off });
        var items = Enumerable.Range(1, 12).Select(i => PolicyFx.Alerted($"ask:{i}", AttentionKind.Ask, AlertClass.NeedsYou, agent: $"w{i}")).ToList();
        Assert.True(p.Update(items, T0).IsEmpty);
        Assert.False(p.InFlood);
    }

    [Fact]
    public void AnsweredElsewhereWithdrawsItsBanner()
    {
        var p = PolicyFx.Primed();
        _ = p.Update(new[] { PolicyFx.Alerted("ask:1", AttentionKind.Ask, AlertClass.NeedsYou), PolicyFx.Alerted("ask:2", AttentionKind.Ask, AlertClass.NeedsYou) }, T0);
        var output = p.Update(new[] { PolicyFx.Alerted("ask:2", AttentionKind.Ask, AlertClass.NeedsYou) }, At(1));
        Assert.Equal(new[] { "ask:1@1" }, output.Withdraw);
        Assert.Empty(output.Post);
        // A held item that disappears is dropped silently; a batch is withdrawn once every item is gone.
        _ = p.Update(new[] { PolicyFx.Alerted("ask:2", AttentionKind.Ask, AlertClass.NeedsYou), PolicyFx.Alerted("finished:1", AttentionKind.Finished, AlertClass.Finished), PolicyFx.Alerted("finished:2", AttentionKind.Finished, AlertClass.Finished) }, At(2));
        var batch = p.Breakpoint(At(3)).Post.First();
        var partial = p.Update(new[] { PolicyFx.Alerted("ask:2", AttentionKind.Ask, AlertClass.NeedsYou), PolicyFx.Alerted("finished:2", AttentionKind.Finished, AlertClass.Finished) }, At(4));
        var gone = p.Update(new[] { PolicyFx.Alerted("ask:2", AttentionKind.Ask, AlertClass.NeedsYou) }, At(5));
        Assert.Empty(partial.Withdraw);
        Assert.Equal(new[] { batch.Id }, gone.Withdraw);
    }

    [Fact]
    public void PauseDeliversNothingAndEndsOnTick()
    {
        var p = PolicyFx.Primed();
        p.Pause(At(3600));
        var a = p.Update(new[] { PolicyFx.Alerted("ask:1", AttentionKind.Ask, AlertClass.NeedsYou), PolicyFx.Alerted("finished:1", AttentionKind.Finished, AlertClass.Finished) }, T0);
        var b = p.Breakpoint(At(1));
        Assert.True(a.IsEmpty && b.IsEmpty);
        Assert.True(p.IsPaused(At(3599)) && !p.IsPaused(At(3600)));
        _ = p.Tick(At(3600));
        Assert.Null(p.PausedUntil);
        var after = p.Update(new[] { PolicyFx.Alerted("ask:1", AttentionKind.Ask, AlertClass.NeedsYou), PolicyFx.Alerted("ask:2", AttentionKind.Ask, AlertClass.NeedsYou) }, At(3601));
        Assert.Equal(new[] { "ask:2@1" }, after.Post.Select(x => x.Id)); // the item that arrived during the pause was seen
    }
}

public sealed class PolicyAlertTests
{
    private static readonly DateTimeOffset T0 = PolicyFx.T0;
    private static DateTimeOffset At(double s) => PolicyFx.At(s);

    [Fact]
    public void OneBannerPerAlertIdWithWhyAsBody()
    {
        var p = PolicyFx.Primed();
        var first = p.Update(new[] { PolicyFx.Alerted("ask:1", AttentionKind.Ask, AlertClass.NeedsYou), PolicyFx.Alerted("show:1", AttentionKind.Show, AlertClass.NeedsYou, blanked: true) }, T0);
        var b = Assert.Single(first.Post);
        Assert.True(b.Id == "ask:1@1" && b.Body == "why ask:1" && b.Category == BannerCategory.Question && b.Level == BannerLevel.Active);
        Assert.Equal(new[] { "ask:1" }, b.ItemIds);
        var again = p.Update(new[] { PolicyFx.Alerted("ask:1", AttentionKind.Ask, AlertClass.NeedsYou) }, At(5));
        Assert.True(again.IsEmpty); // the same episode never posts twice
        // Blanked by the engine (the session is in view there) → nothing; back with the same id → still nothing.
        var blanked = p.Update(new[] { PolicyFx.Alerted("ask:1", AttentionKind.Ask, AlertClass.NeedsYou, blanked: true) }, At(6));
        var back = p.Update(new[] { PolicyFx.Alerted("ask:1", AttentionKind.Ask, AlertClass.NeedsYou) }, At(7));
        Assert.True(blanked.IsEmpty && back.IsEmpty);
        // A new episode (the item left and returned) is a new id.
        var gone = p.Update(Array.Empty<AttentionItem>(), At(8));
        Assert.Equal(new[] { "ask:1@1" }, gone.Withdraw);
        var episode2 = p.Update(new[] { PolicyFx.Alerted("ask:1", AttentionKind.Ask, AlertClass.NeedsYou, episode: 9) }, At(9));
        Assert.Equal(new[] { "ask:1@9" }, episode2.Post.Select(x => x.Id));
    }

    [Fact]
    public void EngineClassRulesAndAbsentAlertNeverNotifies()
    {
        var p = PolicyFx.Primed();
        var output = p.Update(new[] { PolicyFx.Alerted("finished:s1:t", AttentionKind.Finished, AlertClass.Finished), PolicyFx.Alerted("review:1", AttentionKind.Review, AlertClass.NeedsYou) }, T0);
        Assert.Equal(new[] { "review:1@1" }, output.Post.Select(b => b.Id));
        Assert.Equal(1, p.HeldCount);
        var quiet = p.Update(new[] { PolicyFx.Alerted("approval:9", AttentionKind.Approval, AlertClass.NeedsYou, blanked: true), PolicyFx.Unalerted("ask:9", AttentionKind.Ask), PolicyFx.Unalerted("node:9", AttentionKind.Node) }, At(1));
        Assert.Empty(quiet.Post);
    }

    [Fact]
    public void PausedPostsNothing()
    {
        var p = PolicyFx.Primed();
        p.Pause(At(3600));
        var during = p.Update(new[] { PolicyFx.Alerted("ask:1", AttentionKind.Ask, AlertClass.NeedsYou) }, At(10));
        Assert.True(during.IsEmpty && p.IsPaused(At(10)));
        _ = p.Tick(At(3601));
        Assert.False(p.IsPaused(At(3601)));
        var after = p.Update(new[] { PolicyFx.Alerted("ask:1", AttentionKind.Ask, AlertClass.NeedsYou), PolicyFx.Alerted("ask:2", AttentionKind.Ask, AlertClass.NeedsYou) }, At(3602));
        Assert.Equal(new[] { "ask:2@1" }, after.Post.Select(b => b.Id));
    }
}

public sealed class BreakpointDetectorTests
{
    private static BreakpointDetector.Signal App(string? id) => new BreakpointDetector.Signal.AppActivated(id);
    private static BreakpointDetector.Signal Idle(double s) => new BreakpointDetector.Signal.Idle(s);

    [Fact]
    public void AppSwitchFiresOncePerChangeAndIgnoresSelf()
    {
        var own = @"C:\Users\user\AppData\Local\theuth\companion\Theuth.Companion.exe";
        var d = new BreakpointDetector(own);
        var r = new[]
        {
            d.Feed(App(@"C:\Program Files\theuth\theuth-desktop.exe")), d.Feed(App(@"C:\Program Files\Mozilla Firefox\firefox.exe")),
            d.Feed(App(@"C:\Program Files\Mozilla Firefox\firefox.exe")), d.Feed(App(own)),
            d.Feed(App(@"C:\Program Files\theuth\theuth-desktop.exe")),
        };
        Assert.Equal(new[] { false, true, false, false, true }, r); // seed · switch · same app · our own panel · switch
    }

    [Fact]
    public void IdleFiresOncePerStretch()
    {
        var d = new BreakpointDetector(null);
        var r = new[] { d.Feed(Idle(19.9)), d.Feed(Idle(20)), d.Feed(Idle(21)), d.Feed(Idle(90)), d.Feed(Idle(0.3)), d.Feed(Idle(20.5)) };
        Assert.Equal(new[] { false, true, false, false, false, true }, r); // once per pause; typing resumed → a new pause fires again
    }
}

public sealed class DoubleTapDetectorTests
{
    private const Modifiers O = Modifiers.Alt;
    private const Modifiers N = Modifiers.None;

    private static bool[] Run((Modifiers Mods, double T)[] steps, int? cancelBefore = null)
    {
        var d = new DoubleTapDetector();
        return steps.Select((s, i) =>
        {
            if (i == cancelBefore) d.Cancel();
            return d.Feed(s.Mods, s.T);
        }).ToArray();
    }

    [Fact]
    public void DoubleTap() => Assert.Equal(new[] { false, false, false, true }, Run(new[] { (O, 0.0), (N, 0.08), (O, 0.18), (N, 0.26) }));

    [Fact]
    public void TapThenHold() => Assert.DoesNotContain(true, Run(new[] { (O, 0.0), (N, 0.08), (O, 0.18), (N, 1.0) }));

    [Fact]
    public void LongHoldThenTap() => Assert.DoesNotContain(true, Run(new[] { (O, 0.0), (N, 0.60), (O, 0.70), (N, 0.75) }));

    [Fact]
    public void ChordReleaseThenTap() =>
        Assert.DoesNotContain(true, Run(new[] { (O, 0.0), (Modifiers.Alt | Modifiers.Win, 0.05), (O, 0.10), (N, 0.15), (O, 0.20), (N, 0.25) }));

    [Fact]
    public void TwoTapsTooFarApart() => Assert.DoesNotContain(true, Run(new[] { (O, 0.0), (N, 0.05), (O, 0.40), (N, 0.45) }));

    [Fact]
    public void ThirdTapCompletesWithTheSecond() =>
        Assert.True(Run(new[] { (O, 0.0), (N, 0.05), (O, 0.40), (N, 0.45), (O, 0.55), (N, 0.60) })[^1]);

    [Fact]
    public void AutoRepeatDuplicateIgnored() => Assert.True(Run(new[] { (O, 0.0), (O, 0.03), (N, 0.08), (O, 0.18), (N, 0.26) })[^1]);

    [Fact]
    public void KeyBetweenTapsCancels() =>
        Assert.DoesNotContain(true, Run(new[] { (O, 0.0), (N, 0.05), (O, 0.15), (N, 0.20) }, cancelBefore: 2));

    [Fact]
    public void ShiftBetweenTapsCancels() =>
        Assert.DoesNotContain(true, Run(new[] { (O, 0.0), (N, 0.05), (Modifiers.Shift, 0.10), (N, 0.15), (O, 0.20), (N, 0.25) }));

    [Fact]
    public void CapsLockIsMaskedByTheSource()
    {
        // The keyboard-hook source drops Caps Lock before feeding; the detector only ever sees the modifier bits.
        Assert.True(Run(new[] { (O, 0.0), (N, 0.08), (O, 0.18), (N, 0.26) })[^1]);
    }
}

public sealed class SettingsPersistenceTests
{
    [Fact]
    public void RoundTripAndDefaults()
    {
        var d = new SettingsStore();
        Assert.Equal(new CompanionSettings(), CompanionSettings.Load(d)); // empty defaults = the design's defaults
        var s = new CompanionSettings { RailSide = "left", RailPresence = RailPresence.AlwaysSliver, DoubleTapAlt = true, UndoDelay = 7 };
        s.Keys.Set(new Chord("n", 'N'), KeyAction.Next);
        s.Notify = s.Notify with { Blocking = NotifyMode.AtBreak, Deferrable = NotifyMode.Off };
        s.LaunchAtLogin = true;
        s.Save(d);
        var back = CompanionSettings.Load(d);
        Assert.Equal(5, back.UndoDelay); // clamped 0–5
        back.UndoDelay = 7;
        Assert.Equal(s, back);
        // W1's keys are the ones the Store and the rail already read.
        Assert.True(d.String("railSide") == "left" && d.Double("undoDelay") == 5);
        Assert.Equal("{ \"launch_at_login\": true }\n", s.LoginItemJson);
    }

    [Theory]
    [InlineData("top")] // written by the macOS companion's Top dock into the shared settings
    [InlineData("banana")]
    [InlineData("")]
    [InlineData("Left")] // case-sensitive: only the exact "left" is left
    public void UnknownRailSideLoadsWithoutErrorAndPlacesAtTheDefaultRight(string stored)
    {
        var d = new SettingsStore();
        d.Set("railSide", stored);
        var s = CompanionSettings.Load(d);
        Assert.Equal(stored, s.RailSide); // read as stored: no rewrite, no exception
        Assert.Equal("right", CompanionSettings.EffectiveRailSide(s.RailSide)); // the side the rail windows place at
        Assert.Equal("right", CompanionSettings.EffectiveRailSide(new CompanionSettings().RailSide));
        Assert.Equal("left", CompanionSettings.EffectiveRailSide("left"));
        s.Save(d); // a Windows save keeps the stored value, so the shared file does not lose the Mac's Top choice
        Assert.Equal(stored, d.String("railSide"));
    }

    [Fact]
    public void RailPillsEscapeHatchDefaultsOnAndRoundTrips()
    {
        // 149 §3.8 (recheck N4): pills by default; off = the pre-149 single strip; an absent key means pills.
        var d = new SettingsStore();
        Assert.True(CompanionSettings.Load(d).RailPills);
        var s = new CompanionSettings { RailPills = false };
        Assert.NotEqual(new CompanionSettings(), s);
        s.Save(d);
        Assert.False(d.Bool("railPills"));
        Assert.False(CompanionSettings.Load(d).RailPills);
        d.Remove("railPills");
        Assert.True(CompanionSettings.Load(d).RailPills);
        Assert.Contains("railPills", CompanionSettings.Key.All);
    }

    [Fact]
    public void W2CollapseToggleMigratesToPresence()
    {
        var d = new SettingsStore();
        d.Set("railCollapse", false);
        Assert.Equal(RailPresence.Expanded, CompanionSettings.Load(d).RailPresence);
        d.Set("railCollapse", true);
        Assert.Equal(RailPresence.SliverWhenQuiet, CompanionSettings.Load(d).RailPresence);
        d.Set("railPresence", "alwaysSliver");
        Assert.Equal(RailPresence.AlwaysSliver, CompanionSettings.Load(d).RailPresence); // the new key wins
    }

    // MARK: C# addition — the Windows store is a file (design 134 D12).

    [Fact]
    public void TheSettingsFileRoundTripsAndToleratesGarbage()
    {
        var dir = Path.Combine(Path.GetTempPath(), "theuth-companion-" + Guid.NewGuid().ToString("N"));
        var path = Path.Combine(dir, "companion", "settings.json");
        try
        {
            var s = new CompanionSettings { RailSide = "left", UndoDelay = 1.5, LaunchAtLogin = true };
            s.Keys.Set(null, KeyAction.Clear);
            s.Save(SettingsStore.Load(path));
            Assert.True(File.Exists(path));
            Assert.Equal(s, CompanionSettings.Load(SettingsStore.Load(path)));
            File.WriteAllText(path, "{ not json");
            Assert.Equal(new CompanionSettings(), CompanionSettings.Load(SettingsStore.Load(path)));
            Assert.EndsWith(Path.Combine("theuth", "companion", "settings.json"), SettingsStore.DefaultPath);
        }
        finally
        {
            if (Directory.Exists(dir)) Directory.Delete(dir, recursive: true);
        }
    }
}
