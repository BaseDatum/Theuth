namespace Theuth.Companion.Core;

/// <summary>A device-pixel rectangle: <c>Right</c> and <c>Bottom</c> are exclusive (the span <c>[Left, Right)</c>).</summary>
public readonly record struct DevRect(int Left, int Top, int Right, int Bottom)
{
    public int Width => Right - Left;
    public int Height => Bottom - Top;
}

/// <summary>The collapsed dot in device pixels: a square window of <see cref="Window"/> px holding a circle of <see cref="Diameter"/> px whose
/// top-left is (<see cref="Left"/>, <see cref="Top"/>); the same clear margin on every side, so the circle's centre is the window's centre exactly.</summary>
public readonly record struct RailDotPx(int Window, int Left, int Top, int Diameter);

/// <summary>01a24f80-0578: how the rail's regioned windows keep GDI's hard region edge from showing the anti-aliased capsule edge blended
/// against the window's black (a 1 px near-black rim on a light backdrop), where the dot sits in its window, and how epx map to device px.</summary>
public static class RailSurface
{
    /// <summary>The drawn shape extends this far (epx, before the DPI round-up) past the window region.</summary>
    public const double BleedEpx = 1;

    /// <summary>Whole device pixels the drawn shape extends past the region at <paramref name="scale"/>.</summary>
    public static int BleedPx(double scale) => Math.Max(1, (int)Math.Ceiling(BleedEpx * scale - 1e-9));

    /// <summary><see cref="BleedPx"/> back in epx at <paramref name="scale"/>.</summary>
    public static double BleedAt(double scale) => BleedPx(scale) / scale;

    /// <summary>The collapsed dot at <paramref name="scale"/>.</summary>
    public static RailDotPx DotPx(double scale)
    {
        int diameter = Math.Max(1, Round(RailGeometry.DotDiameter * scale));
        int margin = Math.Max(0, Round((RailGeometry.DotHoverSize - RailGeometry.DotDiameter) / 2 * scale));
        return new RailDotPx(diameter + 2 * margin, margin, margin, diameter); // window = circle + the same margin on all four sides
    }

    private static int Round(double v) => (int)Math.Round(v, MidpointRounding.AwayFromZero);

    /// <summary>The collapsed dot's coverage per pixel (0–255, row-major, <see cref="RailDotPx.Window"/> squared): the exact area of the circle in each pixel, 8 × 8 samples
    /// per pixel, so the edge is anti-aliased and symmetric about the window's centre (the Mac draws an anti-aliased <c>Circle()</c> on nothing).</summary>
    public static byte[] DotCoverage(RailDotPx dot)
    {
        const int S = 8;
        int w = dot.Window;
        var a = new byte[w * w];
        double c = dot.Left + dot.Diameter / 2.0, r = dot.Diameter / 2.0;
        for (int y = 0; y < w; y++)
        {
            for (int x = 0; x < w; x++)
            {
                int hit = 0;
                for (int sy = 0; sy < S; sy++)
                {
                    for (int sx = 0; sx < S; sx++)
                    {
                        double dx = x + (sx + 0.5) / S - c, dy = y + (sy + 0.5) / S - c;
                        if (dx * dx + dy * dy <= r * r) hit++;
                    }
                }
                a[y * w + x] = (byte)Math.Round(255.0 * hit / (S * S));
            }
        }
        return a;
    }

    /// <summary>An epx rectangle in device px: each edge rounded on its own, so neighbouring shapes keep their gaps at every scale.</summary>
    public static DevRect ToDevice(RailRect epx, double scale) =>
        new(Round(epx.X * scale), Round(epx.Y * scale), Round(epx.Right * scale), Round(epx.Bottom * scale));
}

/// <summary>01a24f80-0578: <c>WM_DPICHANGED</c> for the rail's windows.</summary>
public static class RailDpi
{
    /// <summary>The scale factor of a DPI (96 = 1.0).</summary>
    public static double ScaleOf(uint dpi) => dpi / 96.0;

    /// <summary>True when the rail has to lay out again: the scale actually changed.</summary>
    public static bool NeedsRelayout(double oldScale, double newScale) => Math.Abs(oldScale - newScale) > 0.001;

    /// <summary>01a250a3-e715: the answer to a live DPI change for a window whose XAML bakes in a scale-dependent size (the pill <c>bleed</c> is <c>RailSurface.BleedAt(Scale)</c>, read in Render):
    /// build the content again at the new scale, THEN lay the window out (Layout measures what Render built). Layout alone left the bleed stale until the next Render.</summary>
    public static void Relayout(Action render, Action layout)
    {
        render();
        layout();
    }
}
