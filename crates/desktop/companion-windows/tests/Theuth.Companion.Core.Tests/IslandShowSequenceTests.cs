using Xunit;
using Theuth.Companion.Core;

namespace Theuth.Companion.Core.Tests;

/// <summary>
/// 01a24f13-a183: the order of the island's show and capture-affinity calls. A recording fake stands in for the window; the rule is
/// in <see cref="CaptureAffinityGate"/> (never shown: after the first show; shown once: an EXCLUDE at once / before the next show).
/// </summary>
public sealed class IslandShowSequenceTests
{
    private sealed class Recorder : IAffinityTarget
    {
        public readonly List<string> Calls = new();
        public void ApplyAffinity(bool exclude) => Calls.Add(exclude ? "exclude" : "none");
        public void Show() => Calls.Add("show");
        public string Order => string.Join(",", Calls);
    }

    private static (IslandShowSequence seq, Recorder rec, CaptureAffinityGate gate) Make(bool excludedAtCreation)
    {
        var rec = new Recorder();
        var gate = new CaptureAffinityGate(excludedAtCreation);
        return (new IslandShowSequence(gate, rec), rec, gate);
    }

    [Fact]
    public void NeverShownWindowGetsNoAffinityCallBeforeItsFirstShow()
    {
        var (seq, rec, _) = Make(excludedAtCreation: true);
        Assert.False(seq.SetExcluded(false, isShown: false)); // the saved eye state is mirrored at launch, window never shown
        Assert.Empty(rec.Calls);
        seq.Show();
        Assert.Equal("show,none", rec.Order); // ghost fix: the change comes right AFTER the first show
    }

    [Fact]
    public void NeverShownWindowExcludeIsAlsoDeferredUntilAfterTheFirstShow()
    {
        var (seq, rec, _) = Make(excludedAtCreation: false);
        Assert.False(seq.SetExcluded(true, isShown: false));
        Assert.Empty(rec.Calls);
        seq.Show();
        Assert.Equal("show,exclude", rec.Order);
    }

    [Fact]
    public void ExcludeRequestedWhileHiddenAfterAShowIsAppliedAtOnceNeverAfterTheNextShow()
    {
        var (seq, rec, gate) = Make(excludedAtCreation: false);
        seq.Show(); // shown once, eye "visible"
        rec.Calls.Clear();
        Assert.True(seq.SetExcluded(true, isShown: false)); // hidden now, eye switched to exclude
        Assert.Equal("exclude", rec.Order); // applied immediately
        Assert.False(gate.Pending);
        seq.Show();
        Assert.Equal("exclude,show", rec.Order); // no show before the exclude, nothing after it
    }

    [Fact]
    public void GateAppliesExcludeAtOnceOnceShownOnceAndDefersItBeforeThat()
    {
        var never = new CaptureAffinityGate(applied: false);
        Assert.False(never.Request(true, shown: false)); // ghost rule: never shown
        Assert.True(never.Pending);
        Assert.Null(never.BeforeShow()); // still never shown: after the first show, not before
        Assert.True(never.Shown());
        Assert.True(never.Applied);

        var once = new CaptureAffinityGate(applied: false);
        Assert.Null(once.Shown());
        Assert.True(once.EverShown);
        Assert.True(once.Request(true, shown: false)); // hidden but shown before: no ghost, no leak
        Assert.True(once.Applied);
    }

    [Fact]
    public void ExcludeThenUnexcludeWhileHiddenEndsNoneAndNoExcludeFollowsTheShow()
    {
        var (seq, rec, gate) = Make(excludedAtCreation: false);
        seq.Show();
        rec.Calls.Clear();
        seq.SetExcluded(true, isShown: false);  // exclude (applied at once)
        seq.SetExcluded(false, isShown: false); // un-exclude while hidden: may wait until after the show
        Assert.Equal("exclude", rec.Order);
        Assert.True(gate.Pending);
        seq.Show();
        Assert.Equal("exclude,show,none", rec.Order); // final state NONE; no EXCLUDE after the show
        Assert.False(gate.Applied);
        Assert.False(gate.Pending);
    }

    [Fact]
    public void UnexcludeThenExcludeWhileHiddenNeverLeavesAnExcludePendingAfterTheShow()
    {
        var (seq, rec, gate) = Make(excludedAtCreation: true);
        seq.Show(); // shown once, excluded (never shown: the creation affinity stays)
        rec.Calls.Clear();
        seq.SetExcluded(false, isShown: false); // pending NONE
        seq.SetExcluded(true, isShown: false);  // back to exclude: nothing to do
        Assert.Empty(rec.Calls);
        seq.Show();
        Assert.Equal("show", rec.Order);
        Assert.True(gate.Applied);
    }

    [Fact]
    public void ShownWindowStillAppliesBothDirectionsAtOnce()
    {
        var (seq, rec, _) = Make(excludedAtCreation: false);
        seq.Show();
        rec.Calls.Clear();
        Assert.True(seq.SetExcluded(true, isShown: true));
        Assert.True(seq.SetExcluded(false, isShown: true));
        Assert.Equal("exclude,none", rec.Order);
    }

    [Fact]
    public void EveryShowRunsBeforeThenShowThenAfter()
    {
        var order = new List<string>();
        ShowHooks.Run(() => order.Add("before"), () => order.Add("show"), () => order.Add("after"));
        Assert.Equal(new[] { "before", "show", "after" }, order);
    }

    [Fact]
    public void ToolWindowRunsTheHooksInBothShowPassiveAndShowActive()
    {
        // ToolWindow is WinUI (not in this assembly): read its source and require both public shows to go through ShowHooks with the hooks.
        var src = Source("Windows", "ToolWindow.cs");
        Assert.Contains("protected virtual void OnBeforeShow()", src);
        Assert.Contains("protected virtual void OnAfterShow()", src);
        var passive = src.Substring(src.IndexOf("public void ShowPassive()", StringComparison.Ordinal), 160);
        Assert.Contains("ShowHooks.Run(OnBeforeShow, () => AppWindow.Show(false), OnAfterShow)", passive);
        var active = src.Substring(src.IndexOf("public bool ShowActive()", StringComparison.Ordinal), 200);
        Assert.Contains("ShowHooks.Run(OnBeforeShow, () => AppWindow.Show(true), OnAfterShow)", active);
    }

    [Fact]
    public void IslandAppliesAffinityOnlyThroughTheHooks()
    {
        var src = Source("Island", "IslandWindow.cs");
        Assert.Contains("protected override void OnBeforeShow() => affinitySequence.BeforeShow();", src);
        Assert.Contains("protected override void OnAfterShow() => affinitySequence.AfterShow();", src);
        Assert.DoesNotContain("affinityGate.Shown()", src); // ShowOn must not run its own show-then-affinity order
        Assert.DoesNotContain("affinityGate.Request(", src);
    }

    private static string Source(string folder, string file)
    {
        var d = new DirectoryInfo(AppContext.BaseDirectory);
        while (d is not null)
        {
            var p = Path.Combine(d.FullName, "src", "Theuth.Companion", folder, file);
            if (File.Exists(p)) return File.ReadAllText(p);
            d = d.Parent;
        }
        throw new FileNotFoundException($"src/Theuth.Companion/{folder}/{file} not found above {AppContext.BaseDirectory}");
    }
}