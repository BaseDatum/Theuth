namespace Theuth.Companion.Core;

/// <summary>
/// a2b8 stage 2 (fix 4): the popover's needs-you dot. The Mac fills it with the system accent (<c>Color.accentColor</c>, RailPopoverPanel.swift:480); on this machine the
/// accent is a dark indigo (#2C06AB) that vanishes on the dark card, and Windows' own accent-text brush (#3408CD) is no better. The dot keeps the accent's hue and is
/// lightened until it reads on the card; the light appearance keeps the accent exactly as the Mac does.
/// </summary>
public static class NeedsYouDot
{
    /// <summary>The dark popover card's surface (approximate; the popover is #202020-ish Mica Base).</summary>
    public static readonly (byte R, byte G, byte B) DarkCard = (32, 32, 32);

    /// <summary>Graphical objects need 3:1 (WCAG 1.4.11).</summary>
    public const double MinContrast = 3.0;

    public static (byte R, byte G, byte B) Color((byte R, byte G, byte B) accent, bool dark)
    {
        if (!dark) return accent;
        var c = accent;
        for (int step = 1; step <= 20 && NativeLook.Contrast(c, DarkCard) < MinContrast; step++)
        {
            double t = step * 0.05; // mix toward white
            c = ((byte)Math.Round(accent.R + (255 - accent.R) * t), (byte)Math.Round(accent.G + (255 - accent.G) * t), (byte)Math.Round(accent.B + (255 - accent.B) * t));
        }
        return c;
    }
}
