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
    private bool affinitySet;

    public RailDotWindow(bool excludeFromCapture) => this.excludeFromCapture = excludeFromCapture;

    public bool Created => hwnd != 0;

    /// <summary>Draws the dot (premultiplied BGRA from the pure coverage) at screen (<paramref name="x"/>, <paramref name="y"/>) and shows it on top without activating.
    /// False when the window or its bitmap could not be made (the caller keeps the regioned circle).</summary>
    public bool Show(int x, int y, RailDotPx dot, byte a, byte r, byte g, byte b)
    {
        if (hwnd == 0 && !Create()) return false;
        int w = dot.Window;
        var cov = RailSurface.DotCoverage(dot);
        var px = new byte[w * w * 4];
        for (int i = 0; i < cov.Length; i++)
        {
            int alpha = cov[i] * a / 255;
            px[i * 4 + 0] = (byte)(b * alpha / 255);
            px[i * 4 + 1] = (byte)(g * alpha / 255);
            px[i * 4 + 2] = (byte)(r * alpha / 255);
            px[i * 4 + 3] = (byte)alpha;
        }
        var handle = GCHandle.Alloc(px, GCHandleType.Pinned);
        nint bmp = 0, screen = 0, mem = 0, old = 0;
        try
        {
            bmp = CreateBitmap(w, w, 1, 32, handle.AddrOfPinnedObject());
            screen = GetDC(0);
            mem = CreateCompatibleDC(screen);
            old = SelectObject(mem, bmp);
            var pos = new POINT { X = x, Y = y };
            var size = new SIZE { W = w, H = w };
            var src = new POINT();
            var blend = new BLENDFUNCTION { BlendOp = 0, BlendFlags = 0, SourceConstantAlpha = 255, AlphaFormat = 1 }; // AC_SRC_OVER, AC_SRC_ALPHA
            bool ok = UpdateLayeredWindow(hwnd, screen, ref pos, ref size, mem, ref src, 0, ref blend, 2); // ULW_ALPHA
            SetWindowPos(hwnd, -1, x, y, w, w, 0x0010 | 0x0040); // HWND_TOPMOST, SWP_NOACTIVATE | SWP_SHOWWINDOW
            if (excludeFromCapture && !affinitySet) // only once the window has been shown: affinity on a never-shown window leaves a white ghost
            {
                affinitySet = true;
                if (!SetWindowDisplayAffinity(hwnd, 0x11)) Log.Write($"rail dot: SetWindowDisplayAffinity failed {Marshal.GetLastWin32Error()}");
            }
            return ok;
        }
        finally
        {
            if (mem != 0) { if (old != 0) SelectObject(mem, old); DeleteDC(mem); }
            if (bmp != 0) DeleteObject(bmp);
            if (screen != 0) ReleaseDC(0, screen);
            handle.Free();
        }
    }

    public void Hide()
    {
        if (hwnd != 0) ShowWindow(hwnd, 0);
    }

    public void Dispose()
    {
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
    [DllImport("gdi32.dll")] private static extern nint CreateBitmap(int w, int h, uint planes, uint bits, nint data);
    [DllImport("gdi32.dll")] private static extern nint CreateCompatibleDC(nint dc);
    [DllImport("gdi32.dll")] private static extern nint SelectObject(nint dc, nint obj);
    [DllImport("gdi32.dll")] private static extern bool DeleteObject(nint obj);
    [DllImport("gdi32.dll")] private static extern bool DeleteDC(nint dc);
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode)] private static extern nint GetModuleHandleW(string? name);
}
