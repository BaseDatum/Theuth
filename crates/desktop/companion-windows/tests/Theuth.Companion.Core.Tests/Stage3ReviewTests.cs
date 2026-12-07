using System.Text;
using Theuth.Companion.Core;
using Theuth.Companion.Rpc;

namespace Theuth.Companion.Core.Tests;

/// <summary>01a24f13-a2b8 stage 3: the six review fixes of stage 2. Where a window cannot be unit-tested the test is a guard on its source.</summary>
public sealed class Stage3ReviewTests
{
    private static readonly DateTimeOffset Now = new(2026, 12, 7, 12, 0, 0, TimeSpan.Zero);

    private static string Src(string rel)
    {
        var dir = new DirectoryInfo(AppContext.BaseDirectory);
        while (dir is not null && !File.Exists(Path.Combine(dir.FullName, "src", "Theuth.Companion", "Windows", "Surfaces.cs"))) dir = dir.Parent;
        Assert.NotNull(dir);
        return File.ReadAllText(Path.Combine(dir!.FullName, "src", rel.Replace('/', Path.DirectorySeparatorChar)));
    }

    // fix 1
    [Fact]
    public void Fix1_TheLiveRailIsTheCapsuleWhenItExists()
    {
        Assert.Equal("cap", RailForegroundPick.Choose(true, true, "cap", "pills", "strip"));
        Assert.Equal("cap", RailForegroundPick.Choose(true, false, "cap", "pills", "strip"));
        Assert.Equal("pills", RailForegroundPick.Choose(false, true, "cap", "pills", "strip"));
        Assert.Equal("strip", RailForegroundPick.Choose(false, false, "cap", "pills", "strip"));
    }

    [Fact]
    public void Fix1_GuardSurfacesUsesTheCapsulesLastForeignAndNewChatKeepsTheActivation()
    {
        var surfaces = Src("Theuth.Companion/Windows/Surfaces.cs");
        Assert.Contains("RailForegroundPick.Choose(capsule is not null, strip.Suspended, capsule?.LastForeign ?? default", surfaces);
        Assert.Contains("\"newChat\" or \"settings\"", Src("Theuth.Companion/Windows/RailCapsuleWindow.cs"));
    }

    // fix 2
    [Fact]
    public void Fix2_GuardModePanelIsLazyDisposedAndDetached()
    {
        var surfaces = Src("Theuth.Companion/Windows/Surfaces.cs");
        Assert.Contains("private PanelModeWindow? modePanel;", surfaces);
        Assert.Contains("modePanel ??= new PanelModeWindow(", surfaces);
        Assert.Contains("modePanel?.CloseForGood()", surfaces);
        Assert.DoesNotContain("modePanel = new PanelModeWindow(", surfaces.Replace("modePanel ??= new PanelModeWindow(", ""));
        var panel = Src("Theuth.Companion/Windows/PanelModeWindow.cs");
        Assert.Contains("unfollowTheme = Theme.Follow(", panel);
        Assert.Contains("unfollowTheme?.Invoke();", panel);
        Assert.Contains("timer.Stop(); // fix 2", panel);
    }

    // fix 3
    [Fact]
    public void Fix3_GuardProjectChoiceUpdatesTheComposerAndTargetResets()
    {
        var panel = Src("Theuth.Companion/Windows/PanelModeWindow.cs");
        Assert.Contains("projectBox.SelectionChanged += (_, _) => { if (!suppressBoxEvents) Render(); };", panel);
        var reset = panel[panel.IndexOf("private void ResetFields()", StringComparison.Ordinal)..];
        Assert.Contains("targetBox.SelectedIndex = 0;", reset[..reset.IndexOf("PopulateProjects();", StringComparison.Ordinal)]);
    }

    // fix 4
    [Fact]
    public void Fix4_FinishedAtMakesARowFinishedAndTheAgeIsUpdatedAtFirst()
    {
        var s = new SessionSummary { Id = "f", Title = "t", FinishedAt = Now.AddMinutes(-1), UpdatedAt = Now.AddHours(-3) };
        var m = RailItemsModel.Derive(0, 0, Array.Empty<RailAttentionFact>(), new[] { s }, Array.Empty<AgentInfo>(), Array.Empty<ProjectStyle>(), Now);
        var rows = m.Item("active")!.Popover!.Rows;
        var row = Assert.Single(rows);
        Assert.Equal(RailRowStatus.Finished, row.Status);
        Assert.Equal(Now.AddHours(-3), row.UpdatedAt);
        Assert.Equal(RailItemsModel.CompactAge(Now.AddHours(-3), Now), row.Age);
    }

    [Fact]
    public void Fix4_FinishedAtDecodesFromTheWire()
    {
        var s = TheuthJson.Deserialize<SessionSummary>(Encoding.UTF8.GetBytes("{\"id\":\"x\",\"title\":\"t\",\"finished_at\":\"2026-12-07T11:59:00Z\"}"));
        Assert.Equal(new DateTimeOffset(2026, 12, 7, 11, 59, 0, TimeSpan.Zero), s.FinishedAt);
    }

    // fix 5
    [Fact]
    public void Fix5_GuardApplySideRefreshesBeforeLayout()
    {
        var w = Src("Theuth.Companion/Windows/RailCapsuleWindow.cs");
        var body = w[w.IndexOf("public void ApplySide(string side)", StringComparison.Ordinal)..];
        body = body[..body.IndexOf("public IReadOnlyList<ProjectStyle> Styles", StringComparison.Ordinal)];
        Assert.True(body.IndexOf("Refresh();", StringComparison.Ordinal) is var r && r > 0 && r < body.IndexOf("Layout();", StringComparison.Ordinal));
    }

    // fix 6
    [Fact]
    public void Fix6_GuardPopoverDotUsesTheResolvedTheme() =>
        Assert.Contains("dark: Theme.Resolve(theme) == ElementTheme.Dark", Src("Theuth.Companion/Windows/RailPopoverWindow.cs"));
}
