using Theuth.Companion.Core;
using Theuth.Companion.Rpc;
using Xunit;

namespace Theuth.Companion.Core.Tests;

/// <summary>a2b8 stage 2 fix 1: with the capsule flag on a Settings save never brings the pills or the strip back, and a side change moves the capsule.</summary>
public sealed class RailVisibilityTests
{
    [Fact]
    public void Surfaces_FlagOnSettingsSaveDoesNotResumeOldPills()
    {
        foreach (var railPills in new[] { true, false })
        {
            var d = RailVisibility.Decide(capsuleFlag: true, railPills);
            Assert.False(d.Pills);
            Assert.False(d.Strip);
            Assert.True(d.Capsule);
        }
        Assert.Equal(new RailVisibility.Decision(true, false, false), RailVisibility.Decide(false, true));
        Assert.Equal(new RailVisibility.Decision(false, true, false), RailVisibility.Decide(false, false));
    }

    [Fact]
    public void Surfaces_FlagOnSideChangeMovesCapsule()
    {
        Assert.True(RailVisibility.CapsuleMustMove("right", "left"));
        Assert.False(RailVisibility.CapsuleMustMove("right", "right"));
    }

    [Fact]
    public void PanelMode_NewChatListsKnownProjectsByRecencyThenStyledOnes()
    {
        var now = DateTimeOffset.UnixEpoch.AddDays(100);
        var sessions = new[]
        {
            new SessionSummary { Id = "a", Title = "a", Project = "Old", UpdatedAt = now.AddDays(-5) },
            new SessionSummary { Id = "b", Title = "b", Project = "New", UpdatedAt = now },
            new SessionSummary { Id = "c", Title = "c", Project = "Gone", UpdatedAt = now, Archived = true },
            new SessionSummary { Id = "d", Title = "d", Project = "Sub", UpdatedAt = now, Parent = "a" },
        };
        var styles = new[] { new ProjectStyle { Name = "zeta" }, new ProjectStyle { Name = "NEW" }, new ProjectStyle { Name = "Alpha" } };
        Assert.Equal(new[] { "New", "Old", "Alpha", "zeta" }, PanelProjects.Known(sessions, styles));
    }
}
