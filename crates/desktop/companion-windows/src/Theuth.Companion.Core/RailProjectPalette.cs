namespace Theuth.Companion.Core;

/// <summary>
/// Mineral project colour palette and Lucide-to-Segoe-Fluent-Icons glyph mapping, ported from Mac <c>LucideIcons.swift</c>
/// (<c>ProjectColorPalette</c> and <c>LucideIcon.projectIcon</c>). Pure so both the capsule, popover, and panel chat share one table.
/// </summary>
public static class RailProjectPalette
{
    private static readonly Dictionary<string, string> LegacyColors = new(StringComparer.OrdinalIgnoreCase)
    {
        ["red"] = "carnelian",
        ["orange"] = "ochre",
        ["amber"] = "sand",
        ["green"] = "malachite",
        ["teal"] = "faience",
        ["blue"] = "lapis",
        ["indigo"] = "slate",
        ["violet"] = "plum",
        ["pink"] = "plum",
        ["gray"] = "umber",
    };

    private static readonly Dictionary<string, (uint Light, uint Dark)> Minerals = new(StringComparer.OrdinalIgnoreCase)
    {
        ["ochre"] = (0x1D5F82, 0x52A2CC),
        ["carnelian"] = (0x8F2F1F, 0xD95038),
        ["malachite"] = (0x265C47, 0x4F9C7C),
        ["faience"] = (0x3D6B66, 0x5B8F8A),
        ["lapis"] = (0x3C5A86, 0x6F8FC0),
        ["nile"] = (0x6B7A24, 0x98A145),
        ["umber"] = (0x7A4A2A, 0xB07A55),
        ["slate"] = (0x566472, 0x8A9AAA),
        ["sand"] = (0x8A6F42, 0xB89A63),
        ["plum"] = (0x7D3F5C, 0xB0708F),
    };

    private static readonly Dictionary<string, string> ProjectGlyphs = new(StringComparer.OrdinalIgnoreCase)
    {
        ["Zap"] = "\uE945",
        ["Folder"] = "\uE8B7",
        ["Briefcase"] = "\uE821",
        ["Code"] = "\uE943",
        ["Terminal"] = "\uE756",
        ["Bug"] = "\uEBE8",
        ["Database"] = "\uEDA2",
        ["Server"] = "\uE977",
        ["Cloud"] = "\uE753",
        ["Globe"] = "\uE774",
        ["Book"] = "\uE82D",
        ["FileText"] = "\uE8A5",
        ["MessageSquare"] = "\uE8BD",
        ["Mic"] = "\uE720",
        ["Music"] = "\uE8D6",
        ["Camera"] = "\uE722",
        ["Heart"] = "\uEB51",
        ["Star"] = "\uE734",
        ["Flag"] = "\uE7C1",
        ["Rocket"] = "\uE709",
        ["Wrench"] = "\uE90F",
        ["FlaskConical"] = "\uE95E",
        ["Shield"] = "\uEA18",
        ["House"] = "\uE80F",
    };

    /// <summary>Canonical mineral key (resolving legacy aliases like <c>red</c> → <c>carnelian</c>), or null when unknown/empty.</summary>
    public static string? ResolveColorKey(string? key)
    {
        if (string.IsNullOrWhiteSpace(key)) return null;
        var raw = key.Trim().ToLowerInvariant();
        if (LegacyColors.TryGetValue(raw, out var mapped)) raw = mapped;
        return Minerals.ContainsKey(raw) ? raw : null;
    }

    /// <summary>Adaptive light/dark RGB for a mineral or legacy project colour key; null when unknown/empty (caller falls back to <see cref="NativeLook.TextTertiary"/>).</summary>
    public static (byte R, byte G, byte B)? RgbFor(string? key, bool dark)
    {
        if (ResolveColorKey(key) is not { } resolved) return null;
        var (lightHex, darkHex) = Minerals[resolved];
        uint hex = dark ? darkHex : lightHex;
        return ((byte)((hex >> 16) & 0xFF), (byte)((hex >> 8) & 0xFF), (byte)(hex & 0xFF));
    }

    /// <summary>Resolves a Lucide project icon name (e.g. <c>"Rocket"</c>, <c>"FlaskConical"</c>, or kebab-case <c>"flask-conical"</c>) to a verified Segoe Fluent Icons glyph; defaults to Folder (<c>\uE8B7</c>).</summary>
    public static string GlyphFor(string? iconName)
    {
        if (string.IsNullOrWhiteSpace(iconName)) return "\uE8B7";
        var key = iconName.Trim().Replace("-", "");
        return ProjectGlyphs.TryGetValue(key, out var glyph) ? glyph : "\uE8B7";
    }
}
