using Theuth.Companion.Core;

namespace Theuth.Companion.Core.Tests;

/// <summary>
/// Desktop ↔ Companion capture-exclusion sync and ghost-safe affinity wiring across companion surfaces.
/// </summary>
public sealed class CaptureHiddenSyncTests
{
    [Fact]
    public void WireMessageIdAndEncodingRoundTrip()
    {
        Assert.Equal(0x8002u, CaptureHiddenWire.MessageId); // WM_APP + 2 (after HostWindow.TrayMessage = WM_APP + 1)
        Assert.Equal((nuint)1, CaptureHiddenWire.Encode(true));
        Assert.Equal((nuint)0, CaptureHiddenWire.Encode(false));
        Assert.True(CaptureHiddenWire.Decode(1));
        Assert.True(CaptureHiddenWire.Decode(42));
        Assert.False(CaptureHiddenWire.Decode(0));
    }

    [Fact]
    public void RailDotGateDefersUntilFirstShowThenSwitchesLive()
    {
        // Never-shown dot window: requesting exclusion or un-exclusion must never trigger SetWindowDisplayAffinity before first show.
        var g = new CaptureAffinityGate(applied: false);
        Assert.False(g.Request(hidden: true, shown: false));
        Assert.True(g.Pending);
        Assert.False(g.Applied);

        // Desktop turns capture hiding off before the dot is ever shown: nothing pending, zero affinity calls on first show.
        Assert.False(g.Request(hidden: false, shown: false));
        Assert.False(g.Pending);
        Assert.Null(g.Shown());

        // While visible, desktop turns capture hiding back on then off: both apply immediately.
        Assert.True(g.Request(hidden: true, shown: true));
        Assert.True(g.Applied);
        Assert.True(g.Request(hidden: false, shown: true));
        Assert.False(g.Applied);
    }

    [Fact]
    public void CompanionSurfacesWireDesktopCaptureHiddenMessageAndStartupSync()
    {
        var host = TrayMenuParityTests.ReadAppSource("Interop", "HostWindow.cs");
        Assert.Contains("CaptureHiddenWire.MessageId", host);
        Assert.Contains("CaptureHiddenWire.Decode(", host);
        Assert.Contains("CaptureHiddenRequested", host);

        var surfaces = TrayMenuParityTests.ReadAppSource("Windows", "Surfaces.cs");
        Assert.Contains("CaptureHiddenRequested", surfaces);

        var ww3 = ReadRootSource("WW3Install.cs");
        Assert.Contains("CaptureHiddenRequested", ww3);
        Assert.Contains("island.Model.HiddenFromCapture", ww3);

        var settings = TrayMenuParityTests.ReadAppSource("Settings", "SettingsWindow.cs");
        Assert.Contains("ToolWindow.RegisterCaptureTarget", settings);
        Assert.Contains("ToolWindow.EyeHidden", settings);

        var dot = TrayMenuParityTests.ReadAppSource("Windows", "RailDotWindow.cs");
        Assert.Contains("CaptureAffinityGate", dot);
        Assert.Contains("ToolWindow.RegisterCaptureTarget", dot);
    }

    private static string ReadRootSource(string file)
    {
        var d = new DirectoryInfo(AppContext.BaseDirectory);
        while (d is not null)
        {
            var p = Path.Combine(d.FullName, "src", "Theuth.Companion", file);
            if (File.Exists(p)) return File.ReadAllText(p);
            d = d.Parent;
        }
        throw new FileNotFoundException($"Could not locate src/Theuth.Companion/{file}");
    }
}
