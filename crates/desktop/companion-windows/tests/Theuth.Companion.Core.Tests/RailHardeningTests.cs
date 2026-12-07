using Theuth.Companion.Core;

namespace Theuth.Companion.Core.Tests;

/// <summary>01a250a3-e715: four hardening follow-ups to the 0578 rail work (eng-lead's review of 7ff54dd28). The native calls sit behind small Core seams
/// (<see cref="IDotGdi"/>, <see cref="IRegionApi"/>, <see cref="RailDpi.Relayout"/>) so the ownership and failure rules run here against fakes; the source guards are
/// secondary and only pin that the WinUI project goes through those seams.</summary>
public sealed class RailHardeningTests
{
    // ---- 1. DPI: the XAML bleed is recomputed on a live DPI change -------------------------------------------------------------------------------

    /// <summary>A stand-in for RailPillsWindow: Render bakes <c>RailSurface.BleedAt(Scale)</c> into the XAML (as the pill borders do), Layout only moves the window.</summary>
    private sealed class FakePillsWindow
    {
        public double Scale = 1.0;
        public double RenderedBleed;
        public readonly List<string> Calls = new();
        public FakePillsWindow() => Render();
        public void Render() { Calls.Add("render"); RenderedBleed = RailSurface.BleedAt(Scale); }
        public void Layout() => Calls.Add("layout");
        public void OnDpiChanged() => RailDpi.Relayout(Render, Layout);
    }

    [Theory]
    [InlineData(1.0, 1.25)]
    [InlineData(1.0, 1.5)]
    [InlineData(1.5, 2.0)]
    [InlineData(2.0, 1.25)]
    public void OnDpiChanged_RendersAgainSoTheBleedFollowsTheNewScale(double from, double to)
    {
        var w = new FakePillsWindow { Scale = from };
        w.Render();
        w.Calls.Clear();
        w.Scale = to;
        w.OnDpiChanged();
        Assert.Equal(new[] { "render", "layout" }, w.Calls);                               // render first: Layout measures what Render built
        Assert.Equal(RailSurface.BleedAt(to), w.RenderedBleed, 9);
        Assert.NotEqual(RailSurface.BleedAt(from), w.RenderedBleed);                       // the cases above all change the bleed: a layout-only handler would leave it stale
    }

    [Fact]
    public void RailPillsWindow_OnDpiChanged_GoesThroughTheRerenderSeam()
    {
        Assert.Contains("protected override void OnDpiChanged() => RailDpi.Relayout(Render, Layout);", Source("RailPillsWindow.cs"));
    }

    // ---- 2. dot window: 32-bpp top-down DIB, every handle checked, nothing leaked, no blank show ------------------------------------------------

    [Theory]
    [InlineData(24)]
    [InlineData(36)]
    [InlineData(48)]
    public void DotDib_HeaderIs32BppTopDownBiRgb(int w)
    {
        var h = RailDotBitmap.Header(w);
        Assert.Equal(40u, h.Size);                  // sizeof(BITMAPINFOHEADER)
        Assert.Equal(w, h.Width);
        Assert.Equal(-w, h.Height);                 // negative: top-down, so row 0 of the pixel array is the top row (as CreateBitmap's data was)
        Assert.Equal((ushort)1, h.Planes);
        Assert.Equal((ushort)32, h.BitCount);
        Assert.Equal(0u, h.Compression);            // BI_RGB
        Assert.Equal((uint)(w * w * 4), h.SizeImage);
    }

    [Fact]
    public void DotDib_PixelsArePremultipliedBgraOfTheCoverage()
    {
        var dot = RailSurface.DotPx(2.0);
        var cov = RailSurface.DotCoverage(dot);
        int w = dot.Window, mid = (w / 2) * w + w / 2;
        var px = RailDotBitmap.Premultiplied(cov, 255, 200, 100, 50);                    // r=200 g=100 b=50, opaque
        Assert.Equal(w * w * 4, px.Length);
        Assert.Equal(new byte[] { 50, 100, 200, 255 }, px[(mid * 4)..(mid * 4 + 4)]);    // centre: solid, B G R A
        Assert.Equal(new byte[] { 0, 0, 0, 0 }, px[0..4]);                               // corner: clear
        // a half-transparent fill: colour channels are scaled by the same alpha (premultiplied), not left straight
        var half = RailDotBitmap.Premultiplied(cov, 128, 200, 100, 50);
        int alpha = 255 * 128 / 255;
        Assert.Equal(new byte[] { (byte)(50 * alpha / 255), (byte)(100 * alpha / 255), (byte)(200 * alpha / 255), (byte)alpha }, half[(mid * 4)..(mid * 4 + 4)]);
        // an anti-aliased rim pixel: every colour channel <= alpha (valid premultiplied data for AC_SRC_ALPHA)
        for (int i = 0; i < cov.Length; i++)
        {
            Assert.True(px[i * 4] <= px[i * 4 + 3] && px[i * 4 + 1] <= px[i * 4 + 3] && px[i * 4 + 2] <= px[i * 4 + 3]);
        }
    }

    [Fact]
    public void DotDib_PixelsAreIdenticalToWhatTheOldInlineLoopMade()
    {
        foreach (double scale in new[] { 1.0, 1.25, 1.5, 2.0 })
        {
            var dot = RailSurface.DotPx(scale);
            var cov = RailSurface.DotCoverage(dot);
            byte a = 255, r = 0x80, g = 0x7F, b = 0x33;
            var old = new byte[dot.Window * dot.Window * 4];          // the loop from RailDotWindow.Show at 7ff54dd28, verbatim
            for (int i = 0; i < cov.Length; i++)
            {
                int alpha = cov[i] * a / 255;
                old[i * 4 + 0] = (byte)(b * alpha / 255);
                old[i * 4 + 1] = (byte)(g * alpha / 255);
                old[i * 4 + 2] = (byte)(r * alpha / 255);
                old[i * 4 + 3] = (byte)alpha;
            }
            Assert.Equal(old, RailDotBitmap.Premultiplied(cov, a, r, g, b));
        }
    }

    /// <summary>A fake GDI that records every create/release so a test can assert nothing is left open.</summary>
    private sealed class FakeGdi : IDotGdi
    {
        public bool FailDc, FailMem, FailDib, FailBits, FailSelect, FailUpdate;
        public readonly List<string> Log = new();
        public readonly HashSet<nint> Open = new();
        private nint next = 100;
        public bool Shown;
        public int DibWidth;

        private nint Make(string what) { var h = next++; Open.Add(h); Log.Add($"{what}={h}"); return h; }
        public nint GetScreenDc() => FailDc ? 0 : Make("getdc");
        public nint CreateCompatibleDc(nint screen) => FailMem ? 0 : Make("memdc");
        public nint CreateDibSection(nint screen, int w, out nint bits)
        {
            DibWidth = w;
            bits = FailBits ? 0 : 7777;
            return FailDib ? 0 : Make("dib");
        }
        public void CopyBits(byte[] px, nint bits) => Log.Add($"copy {px.Length}");
        public nint SelectObject(nint dc, nint obj) { Log.Add($"select {dc},{obj}"); return FailSelect ? 0 : 55; }
        public bool UpdateLayered(nint screen, nint mem, int x, int y, int w) { Log.Add("update"); return !FailUpdate; }
        public void ShowTopmost(int x, int y, int w) { Log.Add("show"); Shown = true; }
        public bool DeleteObject(nint o) { Log.Add($"delobj {o}"); return Open.Remove(o); }
        public bool DeleteDc(nint dc) { Log.Add($"deldc {dc}"); return Open.Remove(dc); }
        public int ReleaseDc(nint dc) { Log.Add($"relDc {dc}"); return Open.Remove(dc) ? 1 : 0; }
    }

    private static RailDotResult Present(FakeGdi g) => RailDotPresenter.Present(g, 10, 20, 24, new byte[24 * 24 * 4]);

    [Fact]
    public void DotPresent_Success_ShowsOnceAndReleasesEverything()
    {
        var g = new FakeGdi();
        Assert.Equal(RailDotResult.Shown, Present(g));
        Assert.True(g.Shown);
        Assert.Empty(g.Open);                                  // screen DC released, memory DC and DIB deleted
        Assert.Equal(24, g.DibWidth);
        Assert.Contains("select 101,55", g.Log);               // the old bitmap is put back before the DC goes
        Assert.True(g.Log.IndexOf("select 101,55") < g.Log.IndexOf("deldc 101"));
        Assert.True(g.Log.IndexOf("deldc 101") < g.Log.IndexOf("delobj 102"), "deselect, then delete the DC, then the bitmap");
    }

    [Theory]
    [InlineData("dc")]
    [InlineData("mem")]
    [InlineData("dib")]
    [InlineData("bits")]
    [InlineData("select")]
    public void DotPresent_EveryHandleFailureFailsCleanlyWithoutShowing(string failing)
    {
        var g = new FakeGdi { FailDc = failing == "dc", FailMem = failing == "mem", FailDib = failing == "dib", FailBits = failing == "bits", FailSelect = failing == "select" };
        Assert.Equal(RailDotResult.Failed, Present(g));
        Assert.False(g.Shown);
        Assert.DoesNotContain("update", g.Log);
        Assert.Empty(g.Open);                                  // whatever was created before the failure is released
    }

    [Fact]
    public void DotPresent_UpdateLayeredWindowFailureReleasesEverythingAndSkipsTheShow()
    {
        var g = new FakeGdi { FailUpdate = true };
        Assert.Equal(RailDotResult.NotShown, Present(g));
        Assert.False(g.Shown);                                 // no SWP_SHOWWINDOW for a window with no bitmap (it would be a blank black dot)
        Assert.DoesNotContain("show", g.Log);
        Assert.Empty(g.Open);
    }

    [Fact]
    public void RailDotWindow_UsesTheDibSeamAndNotCreateBitmap()
    {
        var src = Source("RailDotWindow.cs");
        Assert.Contains("RailDotPresenter.Present(", src);
        Assert.Contains("CreateDIBSection", src);
        Assert.DoesNotContain("CreateBitmap(", src);
    }

    // ---- 3. SetWindowRgn ownership ---------------------------------------------------------------------------------------------------------------

    private sealed class FakeRegions : IRegionApi
    {
        public int SetResult;
        public readonly List<nint> Deleted = new();
        public nint SetWith;
        public int SetWindowRgn(nint hwnd, nint rgn) { SetWith = rgn; return SetResult; }
        public bool DeleteObject(nint rgn) { Deleted.Add(rgn); return true; }
    }

    [Fact]
    public void SetWindowRgn_Failure_DeletesTheRegionExactlyOnce()
    {
        var api = new FakeRegions { SetResult = 0 };
        Assert.False(RegionOwnership.Assign(api, 1, 4242));
        Assert.Equal(new nint[] { 4242 }, api.Deleted);        // the system did not take it: it is still ours
    }

    [Fact]
    public void SetWindowRgn_Success_NeverDeletesTheRegion()
    {
        var api = new FakeRegions { SetResult = 1 };
        Assert.True(RegionOwnership.Assign(api, 1, 4242));
        Assert.Empty(api.Deleted);                             // the system owns it now
    }

    [Fact]
    public void SetWindowRgn_NullRegionIsNeverDeleted_AndFailureIsReported()
    {
        var api = new FakeRegions { SetResult = 0 };
        Assert.False(RegionOwnership.Assign(api, 1, 0));       // "no region" (back to a rectangle) has nothing to free
        Assert.Empty(api.Deleted);
    }

    [Fact]
    public void Shape_EveryRegionAssignmentGoesThroughTheOwnershipRule()
    {
        var src = SourceIn(Path.Combine("Interop", "Ww2Native.cs"));
        Assert.Equal(4, System.Text.RegularExpressions.Regex.Matches(src, System.Text.RegularExpressions.Regex.Escape("RegionOwnership.Assign(")).Count); // Set (no blobs, blobs), Empty, Clear
        Assert.DoesNotContain("SetWindowRgn(H(hwnd)", src);
    }

    // ----------------------------------------------------------------------------------------------------------------------------------------------

    private static string Source(string file) => SourceIn(Path.Combine("Windows", file));

    private static string SourceIn(string rel)
    {
        var d = new DirectoryInfo(AppContext.BaseDirectory);
        while (d is not null)
        {
            var p = Path.Combine(d.FullName, "src", "Theuth.Companion", rel);
            if (File.Exists(p)) return File.ReadAllText(p);
            d = d.Parent;
        }
        throw new FileNotFoundException($"src/Theuth.Companion/{rel} not found above {AppContext.BaseDirectory}");
    }
}
