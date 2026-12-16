using System.Globalization;

namespace Theuth.Companion.Core;

/// <summary>Settings › Rail "Side": the dock edge. Persisted as <c>railSide</c> ("left" | "right" | "top"), the same strings the Mac companion writes.</summary>
public enum RailDock { Left, Right, Top }

/// <summary>Settings › Rail "Collapsed shape": what a collapsed rail looks like. Persisted as <c>railCollapsedShape</c> ("sliver" | "dot").</summary>
public enum RailCollapsedShape { Sliver, Dot }

public static class RailDockText
{
    /// <summary>Anything unknown (case-sensitive, empty, missing) is the default dock <see cref="RailDock.Right"/>.</summary>
    public static RailDock FromRaw(string? raw) => raw switch { "left" => RailDock.Left, "top" => RailDock.Top, _ => RailDock.Right };

    public static string Raw(this RailDock d) => d switch { RailDock.Left => "left", RailDock.Top => "top", _ => "right" };

    public static string Title(this RailDock d) => d switch { RailDock.Left => "Left", RailDock.Top => "Top", _ => "Right" };

    /// <summary><c>Top</c> lays the capsule out horizontally (same item order).</summary>
    public static bool IsHorizontal(this RailDock d) => d == RailDock.Top;
}

public static class RailShapeText
{
    /// <summary>Unknown or missing is a sliver (today's collapsed look).</summary>
    public static RailCollapsedShape FromRaw(string? raw) => raw == "dot" ? RailCollapsedShape.Dot : RailCollapsedShape.Sliver;

    public static string Raw(this RailCollapsedShape s) => s == RailCollapsedShape.Dot ? "dot" : "sliver";

    public static string Title(this RailCollapsedShape s) => s == RailCollapsedShape.Dot ? "Dot" : "Sliver";
}

public readonly record struct RailSize(double Width, double Height);

public readonly record struct RailPoint(double X, double Y);

/// <summary>A rectangle in screen coordinates, origin top-left, y down (Windows).</summary>
public readonly record struct RailRect(double X, double Y, double Width, double Height)
{
    public double Right => X + Width;
    public double Bottom => Y + Height;
    public double CenterX => X + Width / 2;
    public double CenterY => Y + Height / 2;
}

/// <summary>
/// Pure rail geometry (port of the Mac's <c>RailGeometry.swift</c>), in Windows screen coordinates (origin top-left, y down).
/// The WinUI windows place themselves with these and nothing else. Sizes are effective px; the caller scales by DPI.
/// </summary>
public static class RailGeometry
{
    /// <summary>Collapsed sliver: 4 epx thick, 120 epx long.</summary>
    public const double SliverThickness = RailCollapse.SliverWidth;
    public const double SliverLength = 120;

    /// <summary>Collapsed dot: a 12 epx circle inside a window at least <see cref="DotHoverSize"/> square (the hover region).</summary>
    public const double DotDiameter = 12;
    public const double DotHoverSize = 24;

    /// <summary>Gap between a top edge (or a top taskbar: the work area already excludes it) and the capsule: the window's own margin.</summary>
    public const double TopGap = RailPillsModel.Margin;

    /// <summary>Gap between the rail and a panel that belongs to it (agents list, inbox).</summary>
    public const double PanelGap = 8;

    /// <summary>Top and Dot need Separate pills: the one-strip escape hatch is vertical and a sliver only.</summary>
    public static IReadOnlyList<RailDock> AvailableDocks(bool separatePills) =>
        separatePills ? new[] { RailDock.Right, RailDock.Left, RailDock.Top } : new[] { RailDock.Right, RailDock.Left };

    public static IReadOnlyList<RailCollapsedShape> AvailableShapes(bool separatePills) =>
        separatePills ? new[] { RailCollapsedShape.Sliver, RailCollapsedShape.Dot } : new[] { RailCollapsedShape.Sliver };

    /// <summary>The dock actually used: the stored one when available, else Right. Never rewrites the stored value.</summary>
    public static RailDock EffectiveDock(RailDock stored, bool separatePills) =>
        AvailableDocks(separatePills).Contains(stored) ? stored : RailDock.Right;

    public static RailCollapsedShape EffectiveShape(RailCollapsedShape stored, bool separatePills) =>
        AvailableShapes(separatePills).Contains(stored) ? stored : RailCollapsedShape.Sliver;

    /// <summary>The drawn collapsed shape.</summary>
    public static RailSize CollapsedVisualSize(RailCollapsedShape shape, RailDock dock) => shape switch
    {
        RailCollapsedShape.Dot => new RailSize(DotDiameter, DotDiameter),
        _ => dock.IsHorizontal() ? new RailSize(SliverLength, SliverThickness) : new RailSize(SliverThickness, SliverLength),
    };

    /// <summary>The collapsed window, which is also the pointer's hover region: a sliver fills it; a dot sits centred in a larger target.</summary>
    public static RailSize CollapsedWindowSize(RailCollapsedShape shape, RailDock dock)
    {
        var v = CollapsedVisualSize(shape, dock);
        return shape == RailCollapsedShape.Dot ? new RailSize(Math.Max(v.Width, DotHoverSize), Math.Max(v.Height, DotHoverSize)) : v;
    }

    /// <summary>The collapsed dot's circle inside its window (window coordinates, origin top-left).</summary>
    public static RailRect DotRect(RailSize window) =>
        new((window.Width - DotDiameter) / 2, (window.Height - DotDiameter) / 2, DotDiameter, DotDiameter);

    /// <summary>The visible and clickable shape of the collapsed window, in window coordinates (<c>SetWindowRgn</c>): a sliver fills its window;
    /// a dot is only its circle, so the rest of the 24 epx hover square is not a window at all (the Mac's dot floats on nothing).</summary>
    public static RailRect CollapsedRegion(RailCollapsedShape shape, RailDock dock)
    {
        var win = CollapsedWindowSize(shape, dock);
        return shape == RailCollapsedShape.Dot ? DotRect(win) : new RailRect(0, 0, win.Width, win.Height);
    }

    /// <summary>The one neutral fill of the collapsed rail (theme token): sliver and dot ask here and get the same value.</summary>
    public static string CollapsedFill(RailCollapsedShape shape) => NativeLook.TextTertiary;

    /// <summary>
    /// The rail window's frame in a work area (which already excludes the taskbar). Left/right: flush to the edge, vertically centred.
    /// Top: horizontally centred, flush to the work area's top (the window's own margin is the <see cref="TopGap"/> above the capsule).
    /// </summary>
    public static RailRect WindowFrame(RailRect workArea, RailDock dock, RailSize size) => dock switch
    {
        RailDock.Left => new RailRect(workArea.X, workArea.CenterY - size.Height / 2, size.Width, size.Height),
        RailDock.Top => new RailRect(workArea.CenterX - size.Width / 2, workArea.Y, size.Width, size.Height),
        _ => new RailRect(workArea.Right - size.Width, workArea.CenterY - size.Height / 2, size.Width, size.Height),
    };

    /// <summary>
    /// Where a panel that belongs to the rail opens (before clamping to the work area): beside a left/right rail, vertically
    /// centred on <paramref name="anchor"/>; below a top rail, horizontally centred on it. Top-left corner of the panel.
    /// </summary>
    public static RailPoint AttachedPanelOrigin(RailDock dock, RailRect anchor, RailSize size, double gap) => dock switch
    {
        RailDock.Left => new RailPoint(anchor.Right + gap, anchor.CenterY - size.Height / 2),
        RailDock.Top => new RailPoint(anchor.CenterX - size.Width / 2, anchor.Bottom + gap),
        _ => new RailPoint(anchor.X - gap - size.Width, anchor.CenterY - size.Height / 2),
    };

    /// <summary>Where the ··· menu's top-left corner goes: beside a left/right rail at the pill's top, below a top rail at its left.</summary>
    public static RailPoint MenuAnchor(RailDock dock, RailRect pill) => dock switch
    {
        RailDock.Left => new RailPoint(pill.Right, pill.Y),
        RailDock.Top => new RailPoint(pill.X, pill.Bottom),
        _ => new RailPoint(pill.X, pill.Y),
    };
}

/// <summary>The captions under Settings › Rail's Side and Collapsed shape (the Mac's wording; platform nouns and px for pt).</summary>
public static class RailCaptions
{
    public const string SeparatePills = "Top and Dot need Separate pills.";

    public const string Top = "Top: centred under the top edge of the work area (below a top taskbar); popovers open downward.";

    public static string ShapeSize(RailCollapsedShape effective) => effective == RailCollapsedShape.Dot ? "12 px dot" : "4 px sliver";

    public static string Presence(RailPresence presence, RailCollapsedShape effective)
    {
        var shape = ShapeSize(effective);
        return presence == RailPresence.AlwaysSliver
            ? $"The rail stays a {shape}; the tray icon's count is the indicator. Hover the {effective.Title().ToLowerInvariant()} to see it."
            : $"Sliver when quiet: a {shape} after 8 s with nothing needing you and nothing working; hover reveals it.";
    }
}

/// <summary>The badge on a rail item: the count, capped at "99+"; nothing at 0.</summary>
public static class RailItemBadge
{
    public const int Cap = 99;

    public static string? Text(int count) =>
        count <= 0 ? null : count > Cap ? $"{Cap}+" : count.ToString(CultureInfo.InvariantCulture);
}

/// <summary>What one rail item draws (Mac <c>RailPills.Item</c>: badge · running dot · hover highlight).</summary>
public readonly record struct RailItemState(string? BadgeText, bool RunningDot, bool Highlighted);

public static class RailItems
{
    /// <summary>The running dot's diameter (the Mac draws 6 pt).</summary>
    public const double RunningDotSize = 6;

    /// <summary>The highlight is the foreground ink at 11 % over the pill (the Mac's <c>primary.opacity(0.11)</c>).</summary>
    public const double HighlightAlpha = 0.11;

    /// <summary>Badge on the inbox; a running dot on the agents pill while any agent works; highlighted while hovered or its panel is open.</summary>
    public static RailItemState State(RailPillKind kind, RailPills p, RailPillKind? hovered, RailPillKind? active) => new(
        kind == RailPillKind.Inbox ? RailItemBadge.Text(p.InboxCount) : null,
        kind == RailPillKind.Agents && (p.AnyWorking || p.Dots.Any(d => d.Spins)),
        hovered == kind || active == kind);

    /// <summary>The pill whose panel is open (the Mac's <c>activeItem</c>): the inbox or agents panel counts only when it was opened from the rail
    /// (a panel opened from the tray or a key highlights nothing). One at a time: the inbox wins.</summary>
    public static RailPillKind? ActivePill(bool inboxFromRail, bool agentsFromRail) =>
        inboxFromRail ? RailPillKind.Inbox : agentsFromRail ? RailPillKind.Agents : null;

    /// <summary><paramref name="ink"/> at <see cref="HighlightAlpha"/> over <paramref name="pill"/>, per channel, rounded.</summary>
    public static (byte R, byte G, byte B) HighlightFill((byte R, byte G, byte B) pill, (byte R, byte G, byte B) ink)
    {
        byte Mix(byte b, byte i) => (byte)Math.Round(b * (1 - HighlightAlpha) + i * HighlightAlpha);
        return (Mix(pill.R, ink.R), Mix(pill.G, ink.G), Mix(pill.B, ink.B));
    }
}
