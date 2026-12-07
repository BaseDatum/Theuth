using Theuth.Companion.Core;

namespace Theuth.Companion.Core.Tests;

/// <summary>01a24f60-3bfd: the collapsed dot is centred in its 24 epx window, and the rail's windows carry no DWM border or rounded corners.</summary>
public sealed class RailDotChromeTests
{
    [Theory]
    [InlineData(RailDock.Right)]
    [InlineData(RailDock.Left)]
    [InlineData(RailDock.Top)]
    public void RailDot_IsCentredInItsWindow(RailDock dock)
    {
        var window = RailGeometry.CollapsedWindowSize(RailCollapsedShape.Dot, dock);
        Assert.Equal(new RailSize(24, 24), window);
        var dot = RailGeometry.DotRect(window);
        Assert.Equal(new RailRect(6, 6, 12, 12), dot); // literal: 6 epx clear on every side
        Assert.Equal(window.Width / 2, dot.CenterX);
        Assert.Equal(window.Height / 2, dot.CenterY);
    }

    [Theory]
    [InlineData(24, 24, 6, 6)]
    [InlineData(32, 32, 10, 10)] // a larger hover region (a hover-expanded dot target) keeps the dot centred
    [InlineData(40, 24, 14, 6)]
    [InlineData(12, 12, 0, 0)]
    public void RailDot_HoverExpandedStaysCentred(double w, double h, double x, double y)
    {
        var dot = RailGeometry.DotRect(new RailSize(w, h));
        Assert.Equal(new RailRect(x, y, 12, 12), dot);
        Assert.Equal(w / 2, dot.CenterX);
        Assert.Equal(h / 2, dot.CenterY);
    }

    [Fact]
    public void RailDot_FillsTheWindowSymmetrically()
    {
        var w = RailGeometry.CollapsedWindowSize(RailCollapsedShape.Dot, RailDock.Right);
        var d = RailGeometry.DotRect(w);
        Assert.Equal(d.X, w.Width - d.Right);   // left gap == right gap
        Assert.Equal(d.Y, w.Height - d.Bottom); // top gap == bottom gap
    }

    [Theory]
    [InlineData(RailDock.Right)]
    [InlineData(RailDock.Left)]
    [InlineData(RailDock.Top)]
    public void RailDot_RegionIsTheDotOnly(RailDock dock)
    {
        Assert.Equal(new RailRect(6, 6, 12, 12), RailGeometry.CollapsedRegion(RailCollapsedShape.Dot, dock)); // no square around the dot
    }

    [Fact]
    public void RailSliver_RegionIsTheWholeWindow()
    {
        Assert.Equal(new RailRect(0, 0, 4, 120), RailGeometry.CollapsedRegion(RailCollapsedShape.Sliver, RailDock.Right));
        Assert.Equal(new RailRect(0, 0, 120, 4), RailGeometry.CollapsedRegion(RailCollapsedShape.Sliver, RailDock.Top));
    }

    [Fact]
    public void RailWindowChrome_HasNoBorderAndNoRoundedCorners()
    {
        var c = RailWindowChrome.Rail;
        Assert.Equal(WindowBorder.None, c.Border);
        Assert.Equal(WindowCorners.DoNotRound, c.Corners);
        Assert.Equal(0xFFFFFFFEu, c.BorderColor);  // DWMWA_COLOR_NONE
        Assert.Equal(1, c.CornerPreference);       // DWMWCP_DONOTROUND
    }

    [Fact]
    public void RailWindowChrome_HasNoNonClientFrame()
    {
        Assert.Equal(0, RailWindowChrome.Rail.NonClientInset); // client area == window, so content at (0,0) lines up with the window region
        Assert.Equal(0x00CC0000u, WindowChrome.FrameStyleMask); // WS_CAPTION | WS_THICKFRAME | WS_SYSMENU
    }

    [Fact]
    public void WindowChrome_MapsToTheDwmValues()
    {
        Assert.Equal(0xFFFFFFFFu, new WindowChrome(WindowBorder.SystemDefault, WindowCorners.SystemDefault).BorderColor);
        Assert.Equal(0, new WindowChrome(WindowBorder.SystemDefault, WindowCorners.SystemDefault).CornerPreference);
        Assert.Equal(2, new WindowChrome(WindowBorder.None, WindowCorners.Round).CornerPreference);
    }
}
