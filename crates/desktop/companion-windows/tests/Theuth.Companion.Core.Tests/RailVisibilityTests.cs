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

    [Fact]
    public void RailStyle_DefaultsToCapsuleAndPreservesExplicitOptions()
    {
        // Fresh user with no explicit choice -> Capsule default.
        Assert.Equal(RailStyle.Capsule, RailStyleText.Resolve(null, railPills: true));
        // Existing user who explicitly opted into the 26 px strip (railPills=false, no railStyle) -> Strip.
        Assert.Equal(RailStyle.Strip, RailStyleText.Resolve(null, railPills: false));
        // Explicit railStyle wins over legacy railPills.
        Assert.Equal(RailStyle.Capsule, RailStyleText.Resolve("capsule", railPills: false));
        Assert.Equal(RailStyle.Pills, RailStyleText.Resolve("pills", railPills: true));
        Assert.Equal(RailStyle.Strip, RailStyleText.Resolve("strip", railPills: true));

        Assert.Equal(new RailVisibility.Decision(false, false, true), RailVisibility.Decide(RailStyle.Capsule, null));
        Assert.Equal(new RailVisibility.Decision(true, false, false), RailVisibility.Decide(RailStyle.Pills, null));
        Assert.Equal(new RailVisibility.Decision(false, true, false), RailVisibility.Decide(RailStyle.Strip, null));
        // CLI override beats setting.
        Assert.Equal(new RailVisibility.Decision(false, false, true), RailVisibility.Decide(RailStyle.Pills, RailStyle.Capsule));
        Assert.Equal(new RailVisibility.Decision(true, false, false), RailVisibility.Decide(RailStyle.Capsule, RailStyle.Pills));
    }

    [Fact]
    public void RailStatus_DisconnectedDimsTo062WithSingleFivePxDot()
    {
        Assert.Equal(0.62, RailStatus.DisconnectedOpacity, 6);
        Assert.Equal(5, RailStatus.DisconnectedDotSize);
        Assert.Equal(1.0, RailStatus.RailOpacity(RpcClient.State.Open), 6);
        Assert.Equal(0.62, RailStatus.RailOpacity(RpcClient.State.Connecting), 6);
        Assert.Equal(0.62, RailStatus.RailOpacity(RpcClient.State.Reconnecting), 6);
        Assert.Equal(0.62, RailStatus.RailOpacity(RpcClient.State.Closed), 6);
        Assert.False(RailStatus.SettingsDotVisible(RpcClient.State.Open));
        Assert.True(RailStatus.SettingsDotVisible(RpcClient.State.Connecting));
        Assert.True(RailStatus.SettingsDotVisible(RpcClient.State.Reconnecting));
        Assert.True(RailStatus.SettingsDotVisible(RpcClient.State.Closed));
    }

    [Fact]
    public void RailProjectPalette_MapsIconsAndMineralTints()
    {
        Assert.Equal("\uE8B7", RailProjectPalette.GlyphFor(null));
        Assert.Equal("\uE756", RailProjectPalette.GlyphFor("Terminal"));
        Assert.Equal("\uE943", RailProjectPalette.GlyphFor("Code"));
        Assert.Equal("\uE95E", RailProjectPalette.GlyphFor("FlaskConical"));
        Assert.Equal("\uE95E", RailProjectPalette.GlyphFor("flask-conical"));
        // Mineral colors resolve differently for light vs dark and support legacy aliases.
        var lightMalachite = RailProjectPalette.RgbFor("malachite", dark: false);
        var darkMalachite = RailProjectPalette.RgbFor("malachite", dark: true);
        Assert.NotNull(lightMalachite);
        Assert.NotNull(darkMalachite);
        Assert.NotEqual(lightMalachite, darkMalachite);
        Assert.Equal(lightMalachite, RailProjectPalette.RgbFor("green", dark: false));
        Assert.Null(RailProjectPalette.RgbFor("unknown-swatch", dark: false));
    }

    [Fact]
    public void CompanionSettings_RoundTripsRailStyle()
    {
        var tempDir = Path.Combine(Path.GetTempPath(), "theuth-rail-style-" + Guid.NewGuid().ToString("N"));
        try
        {
            var path = Path.Combine(tempDir, "settings.json");
            var def = new CompanionSettings();
            Assert.Equal(RailStyle.Capsule, def.EffectiveRailStyle);

            var custom = def.Clone();
            custom.RailStyle = "pills";
            custom.RailPills = true;
            custom.Save(new SettingsStore(path));
            var loaded = CompanionSettings.Load(SettingsStore.Load(path));
            Assert.Equal("pills", loaded.RailStyle);
            Assert.Equal(RailStyle.Pills, loaded.EffectiveRailStyle);
        }
        finally
        {
            if (Directory.Exists(tempDir)) Directory.Delete(tempDir, recursive: true);
        }
    }
}

