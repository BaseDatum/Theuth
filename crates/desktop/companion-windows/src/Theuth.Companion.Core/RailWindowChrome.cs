namespace Theuth.Companion.Core;

/// <summary>01a24f60-3bfd: whether a window keeps the system's 1 px frame colour.</summary>
public enum WindowBorder { SystemDefault, None }

/// <summary>01a24f60-3bfd: Windows 11 corner rounding of a top-level window (DWMWA_WINDOW_CORNER_PREFERENCE).</summary>
public enum WindowCorners { SystemDefault, Round, DoNotRound }

/// <summary>What DWM draws around a window besides its content: the border colour and the corner rounding. Pure, so the rule is pinned by a test.</summary>
public readonly record struct WindowChrome(WindowBorder Border, WindowCorners Corners, int NonClientInset = 0)
{
    /// <summary><c>WS_CAPTION | WS_THICKFRAME | WS_SYSMENU</c>: the style bits that give a top-level window a non-client frame. A window with
    /// <see cref="NonClientInset"/> 0 clears all of them (the OverlappedPresenter leaves <c>WS_DLGFRAME | WS_SYSMENU</c>, a 3 px frame, on a "borderless" window).</summary>
    public const uint FrameStyleMask = 0x00C00000 | 0x00040000 | 0x00080000;

    /// <summary><c>DWMWA_COLOR_NONE</c>: DWM draws no border.</summary>
    public const uint DwmColorNone = 0xFFFFFFFE;

    /// <summary><c>DWMWA_COLOR_DEFAULT</c>: the system's own border colour.</summary>
    public const uint DwmColorDefault = 0xFFFFFFFF;

    /// <summary>The window style with the non-client frame bits (<see cref="FrameStyleMask"/>) cleared when this chrome has no non-client area (<see cref="NonClientInset"/> 0); unchanged otherwise.</summary>
    public uint FrameStyle(uint style) => NonClientInset == 0 ? style & ~FrameStyleMask : style;

    /// <summary>The value for <c>DWMWA_BORDER_COLOR</c>.</summary>
    public uint BorderColor => Border == WindowBorder.None ? DwmColorNone : DwmColorDefault;

    /// <summary>The value for <c>DWMWA_WINDOW_CORNER_PREFERENCE</c> (DWMWCP_DEFAULT 0, DONOTROUND 1, ROUND 2).</summary>
    public int CornerPreference => Corners switch { WindowCorners.DoNotRound => 1, WindowCorners.Round => 2, _ => 0 };
}

/// <summary>The rail's windows (pills, dot, sliver, one-strip capsule) are shaped by <c>SetWindowRgn</c> and float on nothing, as on the Mac:
/// no DWM border, no rounded corners and no non-client frame, so the client area is the whole window and the XAML content sits at (0,0)
/// where the window region is measured from (a 3 px dialog frame shifted the content by (3,3) and clipped it, which drew the dot low-right).</summary>
public static class RailWindowChrome
{
    public static WindowChrome Rail => new(WindowBorder.None, WindowCorners.DoNotRound, NonClientInset: 0);
}
