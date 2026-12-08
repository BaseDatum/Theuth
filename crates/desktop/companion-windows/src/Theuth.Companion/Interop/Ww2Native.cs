using System.Runtime.InteropServices;
using Theuth.Companion.Core;
using Windows.Win32.Foundation;

namespace Theuth.Companion.Interop;

/// <summary>
/// 149 WW2 (§7.4 #2): the Win32 calls the pill rail and the rounded panels need beyond W2's <c>NativeMethods.txt</c> —
/// declared here (not in the shared CsWin32 list) so sibling waves never merge over them. A window's shape comes from
/// <c>SetWindowRgn</c> (a union of capsules: the gaps between pills are then outside the window, so clicks there pass
/// through and nothing is painted); the panels and the Ask bar take DWM's rounded corners, which keep the system shadow.
/// </summary>
internal static class Shape
{
    private const int RGN_OR = 2;
    private const uint DWMWA_WINDOW_CORNER_PREFERENCE = 33;
    private const int DWMWCP_ROUND = 2;
    private const int DWMWCP_DONOTROUND = 1;

    [DllImport("gdi32.dll", SetLastError = true)]
    private static extern nint CreateRoundRectRgn(int x1, int y1, int x2, int y2, int w, int h);

    [DllImport("gdi32.dll", SetLastError = true)]
    private static extern nint CreateEllipticRgn(int x1, int y1, int x2, int y2);

    [DllImport("gdi32.dll", SetLastError = true)]
    private static extern int CombineRgn(nint dst, nint src1, nint src2, int mode);

    [DllImport("gdi32.dll", SetLastError = true)]
    private static extern bool DeleteObject(nint obj);

    [DllImport("user32.dll", SetLastError = true)]
    private static extern int SetWindowRgn(nint hwnd, nint rgn, bool redraw);

    /// <summary>01a250a3-e715: the real GDI behind <see cref="RegionOwnership"/>.</summary>
    private sealed class Gdi : IRegionApi
    {
        public int SetWindowRgn(nint hwnd, nint rgn) => Shape.SetWindowRgn(hwnd, rgn, true);
        public bool DeleteObject(nint rgn) => Shape.DeleteObject(rgn);
    }

    private static readonly Gdi Regions = new();

    /// <summary>CsWin32's <c>HWND.Value</c> is a <c>void*</c> in this generator version.</summary>
    private static unsafe nint H(HWND h) => (nint)h.Value;

    [DllImport("dwmapi.dll")]
    private static extern int DwmSetWindowAttribute(nint hwnd, uint attr, ref int value, int size);

    /// <summary>A capsule or ellipse in window coordinates (physical px). <paramref name="Radius"/> ≥ half the short side makes a capsule.</summary>
    public readonly record struct Blob(int Left, int Top, int Right, int Bottom, int Radius, bool Ellipse = false);

    /// <summary>Shape the window as the union of <paramref name="blobs"/>; the system owns the region afterwards. Empty → the whole rectangle.</summary>
    public static bool Set(HWND hwnd, IReadOnlyList<Blob> blobs)
    {
        if (blobs.Count == 0) return RegionOwnership.Assign(Regions, H(hwnd), 0);
        nint all = 0;
        foreach (var b in blobs)
        {
            // GDI's round-rect ellipse size is the full width/height of the corner ellipse; the right/bottom edges are exclusive.
            nint r = b.Ellipse
                ? CreateEllipticRgn(b.Left, b.Top, b.Right + 1, b.Bottom + 1)
                : CreateRoundRectRgn(b.Left, b.Top, b.Right + 1, b.Bottom + 1, b.Radius * 2, b.Radius * 2);
            if (r == 0) continue;
            if (all == 0)
            {
                all = r;
                continue;
            }
            CombineRgn(all, all, r, RGN_OR);
            DeleteObject(r);
        }
        if (all == 0) return false;
        return RegionOwnership.Assign(Regions, H(hwnd), all); // the system owns the region on success; a failed SetWindowRgn leaves it ours, and Assign deletes it
    }

    [DllImport("gdi32.dll", SetLastError = true)]
    private static extern nint CreateRectRgn(int x1, int y1, int x2, int y2);

    /// <summary>01a24f80-0578: nothing of the window is shown or hit (an empty region); the window keeps its rectangle for the cursor poll.</summary>
    public static bool Empty(HWND hwnd) => RegionOwnership.Assign(Regions, H(hwnd), CreateRectRgn(0, 0, 0, 0));

    /// <summary>Back to a rectangle.</summary>
    public static void Clear(HWND hwnd) => RegionOwnership.Assign(Regions, H(hwnd), 0);

    private const uint DWMWA_BORDER_COLOR = 34;

    /// <summary>01a24f60-3bfd: DWM's border colour and corner preference from the pure <see cref="WindowChrome"/>; each failure is logged (Windows 10 refuses both).</summary>
    public static void ApplyChrome(HWND hwnd, WindowChrome chrome, string who)
    {
        int corner = chrome.CornerPreference;
        int hr1 = DwmSetWindowAttribute(H(hwnd), DWMWA_WINDOW_CORNER_PREFERENCE, ref corner, sizeof(int));
        int border = unchecked((int)chrome.BorderColor);
        int hr2 = DwmSetWindowAttribute(H(hwnd), DWMWA_BORDER_COLOR, ref border, sizeof(int));
        Log.Write($"{who}: chrome corner={corner} (hr 0x{hr1:X8}) border=0x{border:X8} (hr 0x{hr2:X8})");
    }

    /// <summary>DWM's rounded corners (Windows 11; ~8 px, the system shadow stays). False when DWM refused (Windows 10).</summary>
    public static bool RoundCorners(HWND hwnd, bool round = true)
    {
        int v = round ? DWMWCP_ROUND : DWMWCP_DONOTROUND;
        return DwmSetWindowAttribute(H(hwnd), DWMWA_WINDOW_CORNER_PREFERENCE, ref v, sizeof(int)) == 0;
    }
}
