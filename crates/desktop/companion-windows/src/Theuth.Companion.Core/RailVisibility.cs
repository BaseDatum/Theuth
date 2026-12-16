using Theuth.Companion.Rpc;

namespace Theuth.Companion.Core;

/// <summary>Rail layout variant (Settings › Rail): single capsule is the default (matching macOS); four separate pills and the 26 px strip stay as non-default options.</summary>
public enum RailStyle { Capsule, Pills, Strip }

public static class RailStyleText
{
    public static RailStyle? FromRaw(string? raw) => raw switch
    {
        "capsule" => RailStyle.Capsule,
        "pills" => RailStyle.Pills,
        "strip" => RailStyle.Strip,
        _ => null,
    };

    public static string Raw(this RailStyle style) => style switch
    {
        RailStyle.Pills => "pills",
        RailStyle.Strip => "strip",
        _ => "capsule",
    };

    public static string Title(this RailStyle style) => style switch
    {
        RailStyle.Pills => "Separate pills",
        RailStyle.Strip => "Single strip (26 px)",
        _ => "Single capsule",
    };

    /// <summary>Resolves the active rail style from persisted settings: an explicit <c>railStyle</c> wins; otherwise existing users with <c>railPills == false</c> keep the 26 px strip and everyone else gets the default capsule.</summary>
    public static RailStyle Resolve(string? storedStyle, bool railPills) =>
        FromRaw(storedStyle) ?? (railPills ? RailStyle.Capsule : RailStyle.Strip);

    /// <summary>Whether Top dock and Dot collapsed shape are available for this style (both capsule and separate pills support them; the 26 px strip does not).</summary>
    public static bool SupportsTopAndDot(this RailStyle style) => style != RailStyle.Strip;
}

/// <summary>Which rail window is shown and when the capsule must move.</summary>
public static class RailVisibility
{
    public readonly record struct Decision(bool Pills, bool Strip, bool Capsule);

    /// <summary>Stage-2 compatibility overload: flag on = capsule only; flag off = pills when <paramref name="railPills"/> else strip.</summary>
    public static Decision Decide(bool capsuleFlag, bool railPills) =>
        capsuleFlag ? new(false, false, true) : new(railPills, !railPills, false);

    /// <summary>Live rail cutover: picks exactly one rail window from <paramref name="style"/> (or an explicit CLI override).</summary>
    public static Decision Decide(RailStyle style, RailStyle? cliOverride = null) => (cliOverride ?? style) switch
    {
        RailStyle.Pills => new(Pills: true, Strip: false, Capsule: false),
        RailStyle.Strip => new(Pills: false, Strip: true, Capsule: false),
        _ => new(Pills: false, Strip: false, Capsule: true),
    };

    /// <summary>The capsule follows the side setting: true when the effective side differs from where it is.</summary>
    public static bool CapsuleMustMove(string currentSide, string settingsSide) =>
        !string.Equals(currentSide, CompanionSettings.EffectiveRailSide(settingsSide), StringComparison.Ordinal);
}

public static class PanelProjects
{
    /// <summary>Mac <c>Store.knownProjects</c>: projects of non-archived roots by latest activity, then styled projects without sessions (case-insensitive name order).</summary>
    public static IReadOnlyList<string> Known(IReadOnlyList<SessionSummary> sessions, IReadOnlyList<ProjectStyle> styles)
    {
        var latest = new Dictionary<string, DateTimeOffset>(StringComparer.Ordinal);
        foreach (var s in sessions.Where(s => s.Parent is null && s.Desk is null && !s.Archived))
        {
            var p = s.Project?.Trim();
            if (string.IsNullOrEmpty(p)) continue;
            var ts = s.UpdatedAt ?? DateTimeOffset.MinValue;
            if (!latest.TryGetValue(p, out var prev) || ts > prev) latest[p] = ts;
        }
        var names = latest.OrderByDescending(kv => kv.Value).ThenBy(kv => kv.Key, StringComparer.OrdinalIgnoreCase).Select(kv => kv.Key).ToList();
        var seen = new HashSet<string>(names.Select(n => n.ToLowerInvariant()));
        names.AddRange(styles.Select(s => s.Name).Where(n => !seen.Contains(n.ToLowerInvariant())).OrderBy(n => n, StringComparer.OrdinalIgnoreCase));
        return names;
    }
}

