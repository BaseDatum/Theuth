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
    public static int BleedPx(double scale) => 0;

    /// <summary><see cref="BleedPx"/> back in epx at <paramref name="scale"/>.</summary>
    public static double BleedAt(double scale) => 0;

    /// <summary>The collapsed dot at <paramref name="scale"/>.</summary>
    public static RailDotPx DotPx(double scale) => default;

    /// <summary>An epx rectangle in device px: each edge rounded on its own, so neighbouring shapes keep their gaps at every scale.</summary>
    public static DevRect ToDevice(RailRect epx, double scale) => default;
}

/// <summary>01a24f80-0578: <c>WM_DPICHANGED</c> for the rail's windows.</summary>
public static class RailDpi
{
    /// <summary>The scale factor of a DPI (96 = 1.0).</summary>
    public static double ScaleOf(uint dpi) => 0;

    /// <summary>True when the rail has to lay out again: the scale actually changed.</summary>
    public static bool NeedsRelayout(double oldScale, double newScale) => false;
}
