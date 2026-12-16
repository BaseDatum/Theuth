using System.Text.RegularExpressions;
using Xunit;
using Theuth.Companion.Core;

namespace Theuth.Companion.Core.Tests;

/// <summary>
/// 01a24f13-a183 / 01a24f30: the order of the island's show and capture-affinity calls. A recording fake stands in for
/// the window and its show callback; the rule is in <see cref="CaptureAffinityGate"/> (never shown: after the first show;
/// shown once: an EXCLUDE at once and never after a show; only NONE may wait until after the next show).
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

    private static (IslandShowSequence seq, Recorder rec, CaptureAffinityGate gate) Make(bool excludedAtCreation, bool wireHooks = false)
    {
        var rec = new Recorder();
        var gate = new CaptureAffinityGate(excludedAtCreation);
        IslandShowSequence? seq = null;
        Action showCallback = wireHooks
            ? () => ShowHooks.Run(() => { }, rec.Show, () => seq!.AfterShow())
            : rec.Show;
        seq = new IslandShowSequence(gate, rec, showCallback);
        return (seq, rec, gate);
    }

    [Fact]
    public void NeverShownWindowGetsNoAffinityCallBeforeItsFirstShow()
    {
        var (seq, rec, _) = Make(excludedAtCreation: true);
        Assert.False(seq.SetExcluded(false)); // the saved eye state is mirrored at launch, window never shown
        Assert.Empty(rec.Calls);
        seq.Show();
        Assert.Equal("show,none", rec.Order); // ghost fix: the change comes right AFTER the first show
    }

    [Fact]
    public void NeverShownWindowExcludeIsAlsoDeferredUntilAfterTheFirstShow()
    {
        var (seq, rec, _) = Make(excludedAtCreation: false);
        Assert.False(seq.SetExcluded(true));
        Assert.Empty(rec.Calls);
        seq.Show();
        Assert.Equal("show,exclude", rec.Order);
    }

    [Fact]
    public void ExcludeRequestedWhileHiddenAfterAShowIsAppliedAtOnceNeverAfterTheNextShow()
    {
        var (seq, rec, gate) = Make(excludedAtCreation: false, wireHooks: true);
        seq.Show(); // shown once, eye "visible"
        seq.Hide();
        rec.Calls.Clear();
        Assert.True(seq.SetExcluded(true)); // hidden now, eye switched to exclude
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
        var (seq, rec, gate) = Make(excludedAtCreation: false, wireHooks: true);
        seq.Show();
        seq.Hide();
        rec.Calls.Clear();
        seq.SetExcluded(true);  // exclude (applied at once)
        seq.SetExcluded(false); // un-exclude while hidden: may wait until after the show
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
        var (seq, rec, gate) = Make(excludedAtCreation: true, wireHooks: true);
        seq.Show(); // shown once, excluded
        seq.Hide();
        rec.Calls.Clear();
        seq.SetExcluded(false); // pending NONE
        seq.SetExcluded(true);  // back to exclude: nothing to do
        Assert.Empty(rec.Calls);
        seq.Show();
        Assert.Equal("show", rec.Order);
        Assert.True(gate.Applied);
    }

    [Fact]
    public void ShownWindowStillAppliesBothDirectionsAtOnce()
    {
        var (seq, rec, _) = Make(excludedAtCreation: false, wireHooks: true);
        seq.Show();
        rec.Calls.Clear();
        Assert.True(seq.ToggleExcluded());
        Assert.True(seq.ToggleExcluded());
        Assert.Equal("exclude,none", rec.Order);
    }

    [Theory]
    [InlineData("hide,exclude,show")]
    [InlineData("exclude,hide,show")]
    [InlineData("hide,none,exclude,show")]
    [InlineData("hide,exclude,none,exclude,show")]
    [InlineData("none,hide,exclude,show")]
    [InlineData("hide,toggle,show")]
    [InlineData("toggle,hide,show")]
    public void ForEveryCallerOrderAfterFirstShow_ExcludeIsRecordedBeforeShowNeverAfter(string script)
    {
        // 01a24f30 behavioural test: start from an already-shown, visible (not excluded) island and run every order of
        // hide / exclude / none / toggle / show. Whenever the sequence ends on a show with HiddenFromCapture == true,
        // the last recorded "exclude" MUST strictly precede the last "show" and ZERO affinity calls may follow that show.
        var (seq, rec, gate) = Make(excludedAtCreation: false, wireHooks: true);
        seq.Show(); // first show establishes EverShown
        rec.Calls.Clear();

        foreach (var step in script.Split(','))
        {
            switch (step)
            {
                case "hide": seq.Hide(); break;
                case "show": seq.Show(); break;
                case "exclude": seq.SetExcluded(true); break;
                case "none": seq.SetExcluded(false); break;
                case "toggle": seq.ToggleExcluded(); break;
                default: throw new InvalidOperationException(step);
            }
        }

        Assert.True(seq.HiddenFromCapture);
        Assert.True(gate.Applied);
        int showIdx = rec.Calls.LastIndexOf("show");
        int excludeIdx = rec.Calls.LastIndexOf("exclude");
        Assert.True(showIdx >= 0, $"expected a show in [{rec.Order}]");
        Assert.True(excludeIdx >= 0 && excludeIdx < showIdx,
            $"expected exclude strictly before show for '{script}', got [{rec.Order}]");
        // No affinity call (neither exclude nor none) may occur after the show (catches mutation C).
        Assert.Equal(rec.Calls.Count - 1, showIdx);
    }

    [Fact]
    public void CaptureAffinityGateHasNoDeadBeforeShowMethod()
    {
        // 01a24f30: BeforeShow was unreachable because Request(true, shown: false) applies immediately once EverShown is true.
        Assert.Null(typeof(CaptureAffinityGate).GetMethod("BeforeShow"));
        Assert.Null(typeof(IslandShowSequence).GetMethod("BeforeShow"));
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
    public void IslandWindowOnlyForwardsAffinityAndShowToIslandShowSequence()
    {
        // 01a24f30: IslandWindow delegates all eye-toggle + show/hide orchestration to Core's IslandShowSequence.
        // Any reworded regression that re-applies affinity after ShowPassive / Show in IslandWindow.cs fails here:
        // SetWindowDisplayAffinity and ApplyAffinity may each appear only ONCE (in the explicit IAffinityTarget impl),
        // and ShowPassive may appear only ONCE (as the callback passed to IslandShowSequence).
        var src = StripCommentsAndStrings(Source("Island", "IslandWindow.cs"));
        Assert.Contains("new IslandShowSequence(new CaptureAffinityGate(ExcludedFromCapture), this, ShowPassive)", src);
        Assert.Contains("protected override void OnAfterShow() => affinitySequence.AfterShow();", src);
        Assert.Contains("affinitySequence.Show();", src);
        Assert.Contains("affinitySequence.Hide();", src);
        Assert.DoesNotContain("affinityGate", src);

        int setWdaCalls = Regex.Matches(src, @"\bSetWindowDisplayAffinity\b").Count;
        Assert.Equal(1, setWdaCalls); // strictly inside IAffinityTarget.ApplyAffinity
        int applyAffinityMentions = Regex.Matches(src, @"\bApplyAffinity\b").Count;
        Assert.Equal(1, applyAffinityMentions); // strictly the explicit interface declaration, never called from IslandWindow
        int showPassiveMentions = Regex.Matches(src, @"\bShowPassive\b").Count;
        Assert.Equal(1, showPassiveMentions); // strictly passed as callback to IslandShowSequence, never called directly in ShowOn
        int showActiveMentions = Regex.Matches(src, @"\bShowActive\b").Count;
        Assert.Equal(0, showActiveMentions);
    }

    private static string StripCommentsAndStrings(string src)
    {
        // Strip comments and string literals so log text does not count as code calls while any real call anywhere in code does.
        var noBlock = Regex.Replace(src, @"/\*.*?\*/", "", RegexOptions.Singleline);
        var noLine = Regex.Replace(noBlock, @"//[^\r\n]*", "");
        return Regex.Replace(noLine, @"\$?""(?:\\.|[^""\\])*""", "\"\"");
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
