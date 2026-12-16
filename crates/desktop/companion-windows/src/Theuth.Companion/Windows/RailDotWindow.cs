using System.Runtime.InteropServices;
using Theuth.Companion.Core;

namespace Theuth.Companion.Ui;

/// <summary>
/// 01a24f80-0578: the collapsed rail dot as its own layered window with per-pixel alpha (<c>UpdateLayeredWindow</c>), the way the Mac draws an anti-aliased
/// <c>Circle()</c> on nothing. The rail's WinUI window is shaped by <c>SetWindowRgn</c>, whose edge is hard and whose uncovered pixels are the window's black, so
/// it cannot show an anti-aliased circle; this window carries only the pixels (<see cref="RailSurface.DotCoverage"/> × the fill colour) and no input
/// (<c>WS_EX_TRANSPARENT | WS_EX_NOACTIVATE</c>): the rail window still owns the hover and the click. Plain Win32, no XAML.
/// </summary>
internal sealed class RailDotWindow : IDisposable
{
    private const string ClassName = "TheuthRailDot";
    private delegate nint WndProc(nint h, uint msg, nint w, nint l);
    private static readonly WndProc Proc = (h, m, w, l) => DefWindowProcW(h, m, w, l); // pinned for the process
    private static bool registered;
    private nint hwnd;
    private readonly bool excludeFromCapture;
    private readonly CaptureAffinityGate captureGate = new(applied: false);
    private readonly Action unregisterCapture;
    private bool shown;

    public RailDotWindow(bool excludeFromCapture)
    {
        this.excludeFromCapture = excludeFromCapture;
        captureGate.Request(excludeFromCapture && ToolWindow.EyeHidden, shown: false);
        unregisterCapture = ToolWindow.RegisterCaptureTarget(SetHiddenFromCapture);
    }

    public bool Created => hwnd != 0;

    /// <summary>Updates capture exclusion through <see cref="CaptureAffinityGate"/> (ghost-safe).</summary>
    public void SetHiddenFromCapture(bool hidden)
    {
        bool effective = excludeFromCapture && hidden;
        if (captureGate.Request(effective, shown) && hwnd != 0) ApplyAffinity(effective);
    }

    private void ApplyAffinity(bool exclude)
    {
        if (!SetWindowDisplayAffinity(hwnd, exclude ? 0x11u : 0u))
            Log.Write($"rail dot: SetWindowDisplayAffinity({(exclude ? "exclude" : "none")}) failed {Marshal.GetLastWin32Error()}");
    }

    /// <summary>Draws the dot (premultiplied BGRA from the pure coverage) at screen (<paramref name="x"/>, <paramref name="y"/>) and shows it on top without activating.
    /// False when the window or its bitmap could not be made (the caller keeps the regioned circle).</summary>
    public bool Show(int x, int y, RailDotPx dot, byte a, byte r, byte g, byte b)
    {
        if (hwnd == 0 && !Create()) return false;
        int w = dot.Window;
        var px = RailDotBitmap.Premultiplied(RailSurface.DotCoverage(dot), a, r, g, b);
        var result = RailDotPresenter.Present(new Gdi(hwnd), x, y, w, px);
        if (result != RailDotResult.Shown) return false; // a missing handle or a failed UpdateLayeredWindow (logged where it failed): the dot is not shown blank, the caller keeps the regioned circle
        shown = true;
        if (captureGate.Shown() is { } after) ApplyAffinity(after);
        return true;
    }

    /// <summary>The real GDI behind <see cref="IDotGdi"/> (01a250a3-e715): a 32-bpp top-down DIB section instead of <c>CreateBitmap</c>; the handle bookkeeping is in the pure <see cref="RailDotPresenter"/>.</summary>
    private sealed class Gdi(nint hwnd) : IDotGdi
    {
        public nint GetScreenDc() => GetDC(0);
        public nint CreateCompatibleDc(nint screen) => CreateCompatibleDC(screen);

        public nint CreateDibSection(nint screen, int w, out nint bits)
        {
            var h = RailDotBitmap.Header(w);
            var bmi = new BITMAPINFOHEADER { Size = h.Size, Width = h.Width, Height = h.Height, Planes = h.Planes, BitCount = h.BitCount, Compression = h.Compression, SizeImage = h.SizeImage };
            nint bmp = CreateDIBSection(screen, ref bmi, 0 /* DIB_RGB_COLORS */, out bits, 0, 0);
            if (bmp == 0 || bits == 0) Log.Write($"rail dot: CreateDIBSection failed {Marshal.GetLastWin32Error()}");
            return bmp;
        }

        public void CopyBits(byte[] px, nint bits) => Marshal.Copy(px, 0, bits, px.Length);
        public nint SelectObject(nint dc, nint obj) => RailDotWindow.SelectObject(dc, obj);

        public bool UpdateLayered(nint screen, nint mem, int x, int y, int w)
        {
            var pos = new POINT { X = x, Y = y };
            var size = new SIZE { W = w, H = w };
            var src = new POINT();
            var blend = new BLENDFUNCTION { BlendOp = 0, BlendFlags = 0, SourceConstantAlpha = 255, AlphaFormat = 1 }; // AC_SRC_OVER, AC_SRC_ALPHA
            bool ok = UpdateLayeredWindow(hwnd, screen, ref pos, ref size, mem, ref src, 0, ref blend, 2); // ULW_ALPHA
            if (!ok) Log.Write($"rail dot: UpdateLayeredWindow failed {Marshal.GetLastWin32Error()}");
            return ok;
        }

        public void ShowTopmost(int x, int y, int w) => SetWindowPos(hwnd, -1, x, y, w, w, 0x0010 | 0x0040); // HWND_TOPMOST, SWP_NOACTIVATE | SWP_SHOWWINDOW
        public bool DeleteObject(nint obj) => RailDotWindow.DeleteObject(obj);
        public bool DeleteDc(nint dc) => RailDotWindow.DeleteDC(dc);
        public int ReleaseDc(nint dc) => ReleaseDC(0, dc);
    }

    public void Hide()
    {
        shown = false;
        if (hwnd != 0) ShowWindow(hwnd, 0);
    }

    public void Dispose()
    {
        unregisterCapture();
        shown = false;
        if (hwnd != 0) DestroyWindow(hwnd);
        hwnd = 0;
    }

    private bool Create()
    {
        nint inst = GetModuleHandleW(null);
        if (!registered)
        {
            var wc = new WNDCLASSEX { Size = (uint)Marshal.SizeOf<WNDCLASSEX>(), WndProc = Marshal.GetFunctionPointerForDelegate(Proc), Instance = inst, ClassName = ClassName };
            if (RegisterClassExW(ref wc) == 0 && Marshal.GetLastWin32Error() != 1410) { Log.Write($"rail dot: RegisterClassEx failed {Marshal.GetLastWin32Error()}"); return false; } // 1410 = already registered
            registered = true;
        }
        // WS_POPUP; WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE
        hwnd = CreateWindowExW(0x00000008 | 0x00000080 | 0x00080000 | 0x00000020 | 0x08000000, ClassName, "theuth rail dot", 0x80000000, 0, 0, 1, 1, 0, 0, inst, 0);
        if (hwnd == 0) { Log.Write($"rail dot: CreateWindowEx failed {Marshal.GetLastWin32Error()}"); return false; }
        return true;
    }

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    private struct WNDCLASSEX
    {
        public uint Size, Style;
        public nint WndProc;
        public int ClsExtra, WndExtra;
        public nint Instance, Icon, Cursor, Background, MenuName;
        [MarshalAs(UnmanagedType.LPWStr)] public string ClassName;
        public nint IconSm;
    }

    [StructLayout(LayoutKind.Sequential)] private struct POINT { public int X, Y; }
    [StructLayout(LayoutKind.Sequential)] private struct SIZE { public int W, H; }
    [StructLayout(LayoutKind.Sequential)] private struct BLENDFUNCTION { public byte BlendOp, BlendFlags, SourceConstantAlpha, AlphaFormat; }

    [DllImport("user32.dll", SetLastError = true, CharSet = CharSet.Unicode)] private static extern ushort RegisterClassExW(ref WNDCLASSEX wc);
    [DllImport("user32.dll", SetLastError = true, CharSet = CharSet.Unicode)] private static extern nint CreateWindowExW(uint ex, string cls, string title, uint style, int x, int y, int w, int h, nint parent, nint menu, nint inst, nint param);
    [DllImport("user32.dll", SetLastError = true)] private static extern bool DestroyWindow(nint h);
    [DllImport("user32.dll")] private static extern nint DefWindowProcW(nint h, uint msg, nint w, nint l);
    [DllImport("user32.dll", SetLastError = true)] private static extern bool UpdateLayeredWindow(nint h, nint dst, ref POINT pos, ref SIZE size, nint src, ref POINT srcPos, uint key, ref BLENDFUNCTION blend, uint flags);
    [DllImport("user32.dll")] private static extern nint GetDC(nint h);
    [DllImport("user32.dll")] private static extern int ReleaseDC(nint h, nint dc);
    [DllImport("user32.dll")] private static extern bool ShowWindow(nint h, int cmd);
    [DllImport("user32.dll", SetLastError = true)] private static extern bool SetWindowPos(nint h, nint after, int x, int y, int w, int h2, uint flags);
    [DllImport("user32.dll", SetLastError = true)] private static extern bool SetWindowDisplayAffinity(nint h, uint affinity);
    [StructLayout(LayoutKind.Sequential)] private struct BITMAPINFOHEADER { public uint Size; public int Width, Height; public ushort Planes, BitCount; public uint Compression, SizeImage; public int XPelsPerMeter, YPelsPerMeter; public uint ClrUsed, ClrImportant; }
    [DllImport("gdi32.dll", SetLastError = true)] private static extern nint CreateDIBSection(nint dc, ref BITMAPINFOHEADER bmi, uint usage, out nint bits, nint section, uint offset);
    [DllImport("gdi32.dll")] private static extern nint CreateCompatibleDC(nint dc);
    [DllImport("gdi32.dll")] private static extern nint SelectObject(nint dc, nint obj);
    [DllImport("gdi32.dll")] private static extern bool DeleteObject(nint obj);
    [DllImport("gdi32.dll")] private static extern bool DeleteDC(nint dc);
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode)] private static extern nint GetModuleHandleW(string? name);
}
