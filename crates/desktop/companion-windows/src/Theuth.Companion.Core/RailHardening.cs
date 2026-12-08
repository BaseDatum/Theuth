namespace Theuth.Companion.Core;

/// <summary>01a250a3-e715: the rail dot's layered window is drawn from a 32-bpp top-down DIB section. The header and the premultiplied pixels are pure (tested here);
/// <see cref="RailDotWindow"/> in the WinUI project implements <see cref="IDotGdi"/> with the real GDI calls.</summary>
public readonly record struct RailDibHeader(uint Size, int Width, int Height, ushort Planes, ushort BitCount, uint Compression, uint SizeImage);

public static class RailDotBitmap
{
    /// <summary>The <c>BITMAPINFOHEADER</c> of a <paramref name="w"/> × <paramref name="w"/> dot: 32 bpp, <c>BI_RGB</c>, a NEGATIVE height (top-down: row 0 is the top row).</summary>
    public static RailDibHeader Header(int w) => new(40, w, -w, 1, 32, 0, (uint)(w * w * 4));

    /// <summary>Premultiplied BGRA from the pure coverage × the fill colour (alpha <paramref name="a"/>): exactly the pixels the dot window has always drawn.</summary>
    public static byte[] Premultiplied(byte[] coverage, byte a, byte r, byte g, byte b)
    {
        var px = new byte[coverage.Length * 4];
        for (int i = 0; i < coverage.Length; i++)
        {
            int alpha = coverage[i] * a / 255;
            px[i * 4 + 0] = (byte)(b * alpha / 255);
            px[i * 4 + 1] = (byte)(g * alpha / 255);
            px[i * 4 + 2] = (byte)(r * alpha / 255);
            px[i * 4 + 3] = (byte)alpha;
        }
        return px;
    }
}

/// <summary>The GDI/USER calls the dot window needs, so the handle bookkeeping of <see cref="RailDotPresenter"/> runs against a fake in the tests.</summary>
public interface IDotGdi
{
    /// <summary><c>GetDC(NULL)</c>: 0 on failure.</summary>
    nint GetScreenDc();
    /// <summary><c>CreateCompatibleDC</c>: 0 on failure.</summary>
    nint CreateCompatibleDc(nint screen);
    /// <summary><c>CreateDIBSection</c> with <see cref="RailDotBitmap.Header"/>: the bitmap, and the pixel memory it owns in <paramref name="bits"/>; 0 on failure.</summary>
    nint CreateDibSection(nint screen, int w, out nint bits);
    /// <summary>Copies the premultiplied pixels into the DIB's memory.</summary>
    void CopyBits(byte[] px, nint bits);
    /// <summary><c>SelectObject</c>: the previous object, 0 on failure.</summary>
    nint SelectObject(nint dc, nint obj);
    /// <summary><c>UpdateLayeredWindow</c> (ULW_ALPHA, AC_SRC_ALPHA): false on failure.</summary>
    bool UpdateLayered(nint screen, nint mem, int x, int y, int w);
    /// <summary><c>SetWindowPos(HWND_TOPMOST, … SWP_NOACTIVATE | SWP_SHOWWINDOW)</c>.</summary>
    void ShowTopmost(int x, int y, int w);
    bool DeleteObject(nint obj);
    bool DeleteDc(nint dc);
    int ReleaseDc(nint dc);
}

public enum RailDotResult
{
    /// <summary>A handle could not be made: nothing was drawn or shown (the caller keeps the regioned circle).</summary>
    Failed,
    /// <summary><c>UpdateLayeredWindow</c> failed: the window has no bitmap, so it was NOT shown (a shown one would be a blank dot).</summary>
    NotShown,
    /// <summary>Drawn and shown.</summary>
    Shown,
}

public static class RailDotPresenter
{
    /// <summary>Draws <paramref name="px"/> (BGRA, <paramref name="w"/> × <paramref name="w"/>) into the layered window and shows it. Every handle that was made is released on every path:
    /// the old bitmap is selected back, then the memory DC, the DIB and the screen DC go.</summary>
    public static RailDotResult Present(IDotGdi gdi, int x, int y, int w, byte[] px)
    {
        nint screen = 0, mem = 0, bmp = 0, old = 0;
        try
        {
            screen = gdi.GetScreenDc();
            if (screen == 0) return RailDotResult.Failed;
            mem = gdi.CreateCompatibleDc(screen);
            if (mem == 0) return RailDotResult.Failed;
            bmp = gdi.CreateDibSection(screen, w, out nint bits);
            if (bmp == 0 || bits == 0) return RailDotResult.Failed;
            gdi.CopyBits(px, bits);
            old = gdi.SelectObject(mem, bmp);
            if (old == 0) return RailDotResult.Failed;
            if (!gdi.UpdateLayered(screen, mem, x, y, w)) return RailDotResult.NotShown;
            gdi.ShowTopmost(x, y, w);
            return RailDotResult.Shown;
        }
        finally
        {
            if (mem != 0)
            {
                if (old != 0) gdi.SelectObject(mem, old);
                gdi.DeleteDc(mem);
            }
            if (bmp != 0) gdi.DeleteObject(bmp);
            if (screen != 0) gdi.ReleaseDc(screen);
        }
    }
}

/// <summary>The two GDI calls behind <see cref="RegionOwnership"/>.</summary>
public interface IRegionApi
{
    /// <summary><c>SetWindowRgn(hwnd, rgn, TRUE)</c>: 0 on failure.</summary>
    int SetWindowRgn(nint hwnd, nint rgn);
    bool DeleteObject(nint rgn);
}

public static class RegionOwnership
{
    /// <summary>Gives <paramref name="rgn"/> to the window. On success the system owns the region (never delete it); when <c>SetWindowRgn</c> returns 0 it did not take it, so it is still
    /// ours and is deleted here, once. A 0 region ("back to a rectangle") has nothing to free.</summary>
    public static bool Assign(IRegionApi api, nint hwnd, nint rgn)
    {
        if (api.SetWindowRgn(hwnd, rgn) != 0) return true;
        if (rgn != 0) api.DeleteObject(rgn);
        return false;
    }
}
