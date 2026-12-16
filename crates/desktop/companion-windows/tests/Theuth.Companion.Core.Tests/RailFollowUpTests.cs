using System.Text.RegularExpressions;
using Theuth.Companion.Core;

namespace Theuth.Companion.Core.Tests;

/// <summary>01a24f80-0578: the five rail follow-ups (pill rim, dot, frame style, the one-strip rail, DPI). Pure rules are tested on real values;
/// the WinUI wiring (which cannot load in this project) is pinned by source guards, and the live evidence is the shots script's diag.</summary>
public sealed class RailFollowUpTests
{
    // ---- 1. pill rim -----------------------------------------------------------------------------------------------------------------------------

    private static bool InRound(double x, double y, double l, double t, double r, double b, double rad)
    {
        const double eps = 1e-6;
        if (x < l - eps || x > r + eps || y < t - eps || y > b + eps) return false;
        double cx = x < l + rad ? l + rad : x > r - rad ? r - rad : x;
        double cy = y < t + rad ? t + rad : y > b - rad ? b - rad : y;
        return (x - cx) * (x - cx) + (y - cy) * (y - cy) <= rad * rad + eps;
    }

    /// <summary>The rule behind the rim: the window region (GDI, hard edge) cuts the pill at its nominal outline; the drawn pill is anti-aliased, so its edge
    /// pixels are part cover, part black window. Every pixel the region keeps must therefore be fully covered by the drawn shape: all four corners of
    /// the pixel inside the drawn outline, which is the region's outline grown by the bleed.</summary>
    [Theory]
    [InlineData(1.0, 52, 52)]
    [InlineData(1.0, 52, 170)]
    [InlineData(1.0, 170, 52)]
    [InlineData(1.25, 52, 112)]
    [InlineData(1.5, 52, 170)]
    [InlineData(2.0, 52, 170)]
    public void PillRim_EveryRegionPixelIsFullyCoveredByTheDrawnPill(double scale, double wEpx, double hEpx)
    {
        var rect = ToPx(new RailRect(6, 6, wEpx, hEpx), scale);
        int rad = (int)Math.Round(26 * scale, MidpointRounding.AwayFromZero);
        int bleed = RailSurface.BleedPx(scale);
        int uncovered = 0;
        for (int j = rect.Top; j < rect.Bottom; j++)
        {
            for (int i = rect.Left; i < rect.Right; i++)
            {
                if (!InRound(i + 0.5, j + 0.5, rect.Left, rect.Top, rect.Right, rect.Bottom, rad)) continue; // not in the region
                foreach (var (cx, cy) in new[] { (i, j), (i + 1, j), (i, j + 1), (i + 1, j + 1) })
                {
                    if (!InRound(cx, cy, rect.Left - bleed, rect.Top - bleed, rect.Right + bleed, rect.Bottom + bleed, rad + bleed)) uncovered++;
                }
            }
        }
        Assert.Equal(0, uncovered);
    }

    private static DevRect ToPx(RailRect r, double scale) => RailSurface.ToDevice(r, scale);

    [Theory]
    [InlineData(1.0, 1)]
    [InlineData(1.25, 2)]
    [InlineData(1.5, 2)]
    [InlineData(2.0, 2)]
    [InlineData(3.0, 3)]
    public void PillRim_BleedIsAWholeNumberOfAtLeastOnePhysicalPixel(double scale, int expectedPx)
    {
        Assert.Equal(expectedPx, RailSurface.BleedPx(scale));
        Assert.Equal(expectedPx, RailSurface.BleedAt(scale) * scale, 6);
    }

    [Fact]
    public void RailSurface_ToDevice_RoundsEveryEdgeOnItsOwn()
    {
        Assert.Equal(new DevRect(6, 6, 18, 18), RailSurface.ToDevice(new RailRect(6, 6, 12, 12), 1.0));
        Assert.Equal(new DevRect(9, 9, 27, 27), RailSurface.ToDevice(new RailRect(6, 6, 12, 12), 1.5));
        Assert.Equal(new DevRect(8, 8, 23, 23), RailSurface.ToDevice(new RailRect(6, 6, 12, 12), 1.25)); // 7.5 → 8, 22.5 → 23
        // two stacked capsules 12 epx apart keep their gap to within a pixel at 125 %
        var a = RailSurface.ToDevice(new RailRect(6, 6, 52, 52), 1.25);
        var b = RailSurface.ToDevice(new RailRect(6, 70, 52, 52), 1.25);
        Assert.InRange(b.Top - a.Bottom, 14, 16);
    }

    // ---- 2. dot ----------------------------------------------------------------------------------------------------------------------------------

    [Theory]
    [InlineData(1.0, 24, 6, 12)]
    [InlineData(1.5, 36, 9, 18)]
    [InlineData(2.0, 48, 12, 24)]
    public void RailDot_PlacementInDevicePixels(double scale, int window, int left, int diameter)
    {
        Assert.Equal(new RailDotPx(window, left, left, diameter), RailSurface.DotPx(scale));
    }

    [Theory]
    [InlineData(1.0)]
    [InlineData(1.25)]
    [InlineData(1.5)]
    [InlineData(1.75)]
    [InlineData(2.0)]
    [InlineData(3.0)]
    public void RailDot_IsCentredToTheDevicePixelAtEveryScale(double scale)
    {
        var d = RailSurface.DotPx(scale);
        Assert.Equal(d.Window, d.Left * 2 + d.Diameter);   // equal margin left and right: the circle's centre is the window's centre exactly
        Assert.Equal(d.Left, d.Top);
        Assert.InRange(d.Diameter, 12 * scale - 0.5, 12 * scale + 0.5);
        Assert.True(d.Window >= Math.Round(24 * scale) - 1, "the hover target is not smaller than 24 epx");
    }

    // ---- 3. style bits ---------------------------------------------------------------------------------------------------------------------------

    [Fact]
    public void FrameStyle_ClearsTheStyleTheOverlappedPresenterLeaves()
    {
        // the value a live rail window still showed after 3bfd (diag: style=0x14480000): WS_VISIBLE | WS_CLIPSIBLINGS | WS_DLGFRAME | WS_SYSMENU
        Assert.Equal(0x14000000u, RailWindowChrome.Rail.FrameStyle(0x14480000u));
        Assert.Equal(0x14000000u, RailWindowChrome.Rail.FrameStyle(0x14CC0000u)); // a full caption + thick frame + sysmenu too
        Assert.Equal(0x14000000u, RailWindowChrome.Rail.FrameStyle(0x14000000u)); // idempotent
    }

    [Fact]
    public void FrameStyle_IsLeftAloneWhenTheChromeKeepsItsNonClientArea()
    {
        Assert.Equal(0x14480000u, new WindowChrome(WindowBorder.SystemDefault, WindowCorners.SystemDefault, NonClientInset: 3).FrameStyle(0x14480000u));
    }

    [Fact]
    public void ToolWindow_AppliesTheFrameStyleThroughTheCoreFunctionAndKeepsItCleared()
    {
        var src = Source("ToolWindow.cs");
        Assert.True(Regex.Matches(src, Regex.Escape("frameChrome.FrameStyle(")).Count >= 2, "once to clear now, once for every later style change");
        Assert.Contains("0x007C /* WM_STYLECHANGING */", src);                       // the presenter's later SetWindowLong cannot bring the bits back
        Assert.DoesNotContain("ClearStyleBits(Hwnd, WindowChrome.FrameStyleMask)", src); // not the constant masked by hand, bypassing the Core rule
    }

    // ---- 4. the one-strip rail -------------------------------------------------------------------------------------------------------------------

    [Theory]
    [InlineData("RailCapsuleWindow.cs")]
    [InlineData("RailPillsWindow.cs")]
    [InlineData("RailWindow.cs")]
    public void EveryRailWindowOptsInToTheChromelessFrame(string file)
    {
        Assert.Contains("UseChrome(RailWindowChrome.Rail);", Source(file));
    }

    // ---- 5. DPI ----------------------------------------------------------------------------------------------------------------------------------

    [Theory]
    [InlineData(96u, 1.0)]
    [InlineData(120u, 1.25)]
    [InlineData(144u, 1.5)]
    [InlineData(192u, 2.0)]
    public void RailDpi_ScaleOf(uint dpi, double scale) => Assert.Equal(scale, RailDpi.ScaleOf(dpi), 9);

    [Fact]
    public void RailDpi_RelayoutOnlyWhenTheScaleChanged()
    {
        Assert.False(RailDpi.NeedsRelayout(1.0, 1.0));
        Assert.False(RailDpi.NeedsRelayout(1.5, 1.5 + 1e-9));
        Assert.True(RailDpi.NeedsRelayout(1.0, 1.25));
        Assert.True(RailDpi.NeedsRelayout(2.0, 1.0));
    }

    [Fact]
    public void ToolWindow_AnswersWmDpiChangedThroughTheCoreRule()
    {
        var src = Source("ToolWindow.cs");
        Assert.Contains("0x02E0 /* WM_DPICHANGED */", src);
        Assert.Contains("RailDpi.NeedsRelayout(", src);
        Assert.Contains("protected virtual void OnDpiChanged()", src);
    }

    [Fact]
    public void RailWindow_LaysOutAgainOnADpiChange()
    {
        Assert.Contains("protected override void OnDpiChanged() => Layout();", Source("RailWindow.cs"));
        // RailPillsWindow and RailCapsuleWindow also render again (their XAML bakes in the bleed): see RailHardeningTests
        Assert.Contains("RailDpi.Relayout(Render, Layout)", Source("RailPillsWindow.cs"));
        Assert.Contains("RailDpi.Relayout(Render, Layout)", Source("RailCapsuleWindow.cs"));
    }

    [Fact]
    public void RailCapsuleWindow_SupportsCollapseDotBleedAndSingleDisconnectedDot()
    {
        var cap = Source("RailCapsuleWindow.cs");
        Assert.Contains("new RailDotWindow(", cap);
        Assert.Contains("RailSurface.BleedAt(", cap);
        Assert.Contains("BackgroundSizing = BackgroundSizing.OuterBorderEdge", cap);
        Assert.Contains("RailStatus.RailOpacity(", cap);
        Assert.Contains("RailStatus.DisconnectedDotSize", cap);
        Assert.Contains("SettingsMenuRequested", cap);
    }

    [Fact]
    public void RailPillsWindow_HasNoDuplicateDisconnectedDotInInbox()
    {
        var pills = Source("RailPillsWindow.cs");
        Assert.Contains("RailStatus.RailOpacity(", pills);
        Assert.DoesNotContain("4×4 dot under the icon", pills);
        Assert.DoesNotContain("new Ellipse { Width = 4, Height = 4", pills);
    }

    [Fact]
    public void RailPillsWindow_UsesThePureSurfaceRules()
    {
        var src = Source("RailPillsWindow.cs");
        Assert.Contains("RailSurface.BleedAt(", src);   // the drawn capsule is larger than its region
        Assert.Contains("RailSurface.ToDevice(", src);  // the region is built from the pure epx → device rule
        Assert.Contains("RailSurface.DotPx(", src);     // the dot's window, region and drawing share one placement
    }

    /// <summary>The proven cause of the rim (0578 shots): the pill's 1 epx hairline is the translucent CardStroke, and a WinUI Border paints its Background only
    /// INSIDE the border, so the hairline composited over the window's black (000000) instead of over the pill fill (1D1D1D).</summary>
    [Fact]
    public void RailPillsWindow_PaintsThePillFillUnderItsHairline()
    {
        Assert.Contains("BackgroundSizing = BackgroundSizing.OuterBorderEdge", Source("RailPillsWindow.cs"));
    }

    /// <summary>A SetWindowRgn region has a hard edge; the collapsed dot is a per-pixel-alpha layered window (the Mac draws an anti-aliased circle on nothing).</summary>
    [Fact]
    public void RailPillsWindow_DrawsTheCollapsedDotAsAnAntiAliasedLayeredWindow()
    {
        Assert.Contains("new RailDotWindow(", Source("RailPillsWindow.cs"));
        var dot = TrySource("RailDotWindow.cs");
        Assert.Contains("UpdateLayeredWindow", dot);
        Assert.Contains("RailSurface.DotCoverage(", dot); // the pixels come from the pure, tested coverage
    }

    [Theory]
    [InlineData(1.0)]
    [InlineData(1.5)]
    [InlineData(2.0)]
    public void RailDot_CoverageIsAnAntiAliasedCircleCentredOnTheWindow(double scale)
    {
        var dot = RailSurface.DotPx(scale);
        var a = RailSurface.DotCoverage(dot);
        int w = dot.Window;
        Assert.Equal(w * w, a.Length);
        double area = 0, sx = 0, sy = 0;
        int partial = 0;
        for (int y = 0; y < w; y++)
        {
            for (int x = 0; x < w; x++)
            {
                double c = a[y * w + x] / 255.0;
                area += c;
                sx += c * (x + 0.5);
                sy += c * (y + 0.5);
                if (a[y * w + x] is > 0 and < 255) partial++;
                Assert.Equal(a[y * w + x], a[y * w + (w - 1 - x)]);   // mirror symmetric in x
                Assert.Equal(a[y * w + x], a[(w - 1 - y) * w + x]);   // and in y
            }
        }
        double r = dot.Diameter / 2.0;
        Assert.Equal(Math.PI * r * r, area, 0.5);                      // the disc's area: a 12 px circle, not 11
        Assert.Equal(w / 2.0, sx / area, 6);                           // the centre is the window's centre to the sub-pixel
        Assert.Equal(w / 2.0, sy / area, 6);
        Assert.True(partial >= 8, "the rim is anti-aliased, not a hard edge");
        Assert.Equal(255, a[(w / 2) * w + w / 2]);                     // solid inside
        Assert.Equal(0, a[0]);                                         // clear in the corner
    }

    private static string TrySource(string file)
    {
        try { return Source(file); } catch (FileNotFoundException) { return ""; }
    }

    private static string Source(string file)
    {
        var d = new DirectoryInfo(AppContext.BaseDirectory);
        while (d is not null)
        {
            var p = Path.Combine(d.FullName, "src", "Theuth.Companion", "Windows", file);
            if (File.Exists(p)) return File.ReadAllText(p);
            d = d.Parent;
        }
        throw new FileNotFoundException($"src/Theuth.Companion/Windows/{file} not found above {AppContext.BaseDirectory}");
    }
}
