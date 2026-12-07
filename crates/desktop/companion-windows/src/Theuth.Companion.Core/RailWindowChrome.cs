namespace Theuth.Companion.Core;

/// <summary>01a24f60-3bfd: whether a window keeps the system's 1 px frame colour.</summary>
public enum WindowBorder { SystemDefault, None }

/// <summary>01a24f60-3bfd: Windows 11 corner rounding of a top-level window (DWMWA_WINDOW_CORNER_PREFERENCE).</summary>
public enum WindowCorners { SystemDefault, Round, DoNotRound }

/// <summary>What DWM draws around a window besides its content: the border colour and the corner rounding. Pure, so the rule is pinned by a test.</summary>
public readonly record struct WindowChrome(WindowBorder Border, WindowCorners Corners)
{
    /// <summary><c>DWMWA_COLOR_NONE</c>: DWM draws no border.</summary>
    public const uint DwmColorNone = 0xFFFFFFFE;

    /// <summary><c>DWMWA_COLOR_DEFAULT</c>: the system's own border colour.</summary>
    public const uint DwmColorDefault = 0xFFFFFFFF;

    /// <summary>The value for <c>DWMWA_BORDER_COLOR</c>.</summary>
    public uint BorderColor => Border == WindowBorder.None ? DwmColorNone : DwmColorDefault;

    /// <summary>The value for <c>DWMWA_WINDOW_CORNER_PREFERENCE</c> (DWMWCP_DEFAULT 0, DONOTROUND 1, ROUND 2).</summary>
    public int CornerPreference => Corners switch { WindowCorners.DoNotRound => 1, WindowCorners.Round => 2, _ => 0 };
}

/// <summary>The rail's windows (pills, dot, sliver, one-strip capsule) are shaped by <c>SetWindowRgn</c> and float on nothing, as on the Mac:
/// DWM must add neither its 1 px border nor rounded corners around the window rectangle.</summary>
public static class RailWindowChrome
{
    public static WindowChrome Rail => new(WindowBorder.SystemDefault, WindowCorners.SystemDefault);
}
