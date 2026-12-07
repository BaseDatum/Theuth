using Theuth.Companion.Rpc;

namespace Theuth.Companion.Core;

/// <summary>01a24f13-a2b8 stage 2 (fix 1): which old rail windows are on when the capsule flag is on (never the four pills or the strip) and when the capsule must move.</summary>
public static class RailVisibility
{
    public readonly record struct Decision(bool Pills, bool Strip, bool Capsule);

    /// <summary>After any Settings save: flag on = capsule only; flag off = the pre-stage-1 rule (pills when Settings › Separate pills is on, else the strip).</summary>
    public static Decision Decide(bool capsuleFlag, bool railPills) =>
        capsuleFlag ? new(false, false, true) : new(railPills, !railPills, false);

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
