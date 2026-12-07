namespace Theuth.Companion.Core;

/// <summary>Where the tooltip / popover window sits and which strip of screen keeps it open (Mac <c>RailGeometry.popoverFrame</c> / <c>holdBridge</c>); physical px.</summary>
public static class RailPopoverGeometry
{
    public const double Width = 280;
    public const double MaxHeight = 420;
    public const double Gap = 8;
    public const double TooltipGap = 6;
    public const double HoldSlack = 6;

    /// <summary>Opens away from the docked edge (left of a right rail, right of a left rail, below a top rail), clamped to <paramref name="visible"/>.</summary>
    public static RailRect Frame(RailDock dock, RailRect rail, RailRect anchor, RailSize size, bool isTooltip, RailRect visible)
    {
        double gap = isTooltip ? TooltipGap : Gap;
        double x, y;
        switch (dock)
        {
            case RailDock.Left:
                x = rail.Right + gap;
                y = isTooltip ? anchor.CenterY - size.Height / 2 : anchor.Y;
                break;
            case RailDock.Top:
                x = anchor.CenterX - size.Width / 2;
                y = rail.Bottom + gap;
                break;
            default:
                x = rail.X - gap - size.Width;
                y = isTooltip ? anchor.CenterY - size.Height / 2 : anchor.Y;
                break;
        }
        x = Math.Max(visible.X, Math.Min(x, visible.Right - size.Width));
        y = Math.Max(visible.Y, Math.Min(y, visible.Bottom - size.Height));
        return new RailRect(x, y, size.Width, size.Height);
    }

    /// <summary>The strip between the rail and the popover over the popover's range, widened by <see cref="HoldSlack"/>: the pointer crossing the gap does not close it.</summary>
    public static RailRect HoldBridge(RailDock dock, RailRect rail, RailRect popover)
    {
        RailRect r = dock switch
        {
            RailDock.Left => new RailRect(rail.Right, popover.Y, Math.Max(0, popover.X - rail.Right), popover.Height),
            RailDock.Top => new RailRect(popover.X, rail.Bottom, popover.Width, Math.Max(0, popover.Y - rail.Bottom)),
            _ => new RailRect(popover.Right, popover.Y, Math.Max(0, rail.X - popover.Right), popover.Height),
        };
        return new RailRect(r.X - HoldSlack, r.Y - HoldSlack, r.Width + 2 * HoldSlack, r.Height + 2 * HoldSlack);
    }

    public static bool Contains(RailRect r, double x, double y) => x >= r.X && x < r.Right && y >= r.Y && y < r.Bottom;
}
