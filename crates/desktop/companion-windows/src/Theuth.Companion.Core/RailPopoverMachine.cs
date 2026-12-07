namespace Theuth.Companion.Core;

public enum RailPopoverMode { Hidden, Tooltip, Popover }

public enum RailPopoverAction { None, ShowTooltip, ShowPopover, Hide }

/// <summary>What the window does next: <see cref="RefreshData"/> = re-read <c>list_sessions</c> + <c>list_project_styles</c> (a popover opened for a new owner).</summary>
public readonly record struct RailPopoverStep(RailPopoverAction Action, bool RefreshData = false);

/// <summary>
/// The Mac <c>RailPopoverController</c>'s hover logic, pure and driven by an injected monotonic clock: hovering an item shows its tooltip
/// (Broadcast, Inbox, New chat, Agents, Settings) or its popover (Active, Pinned, Projects); leaving the item or the popover starts a
/// 0.15 s close; coming back cancels it; when it fires while the pointer is still over the capsule or the bridge to the popover it only
/// drops the timer. The item that owns the popover is <see cref="OwnerId"/>.
/// </summary>
public sealed class RailPopoverMachine
{
    public const double CloseDelaySeconds = 0.15;
    public static readonly TimeSpan CloseDelay = TimeSpan.FromSeconds(CloseDelaySeconds);

    private TimeSpan? closeAt;

    public RailPopoverMode Mode { get; private set; }

    /// <summary>The item the tooltip or popover belongs to; null when hidden.</summary>
    public string? OwnerId { get; private set; }

    public bool ClosePending => closeAt is not null;

    /// <summary>An interactive popover is open (the window takes mouse input).</summary>
    public bool IsPopoverOpen => Mode == RailPopoverMode.Popover;

    /// <summary>The pointer is over item <paramref name="id"/> (null: over no item).</summary>
    public RailPopoverStep HoverItem(string? id, bool hasPopover, TimeSpan now)
    {
        if (id is null) return ScheduleClose(now);
        closeAt = null;
        bool same = Mode == RailPopoverMode.Popover && OwnerId == id;
        OwnerId = id;
        Mode = hasPopover ? RailPopoverMode.Popover : RailPopoverMode.Tooltip;
        return new(hasPopover ? RailPopoverAction.ShowPopover : RailPopoverAction.ShowTooltip, hasPopover && !same);
    }

    /// <summary>A click on a section item opens (or keeps) its popover at once, refreshing the data.</summary>
    public RailPopoverStep ClickItem(string id, bool hasPopover, TimeSpan now)
    {
        if (!hasPopover) return HoverItem(id, false, now);
        closeAt = null;
        OwnerId = id;
        Mode = RailPopoverMode.Popover;
        return new(RailPopoverAction.ShowPopover, true);
    }

    /// <summary>The pointer entered (true) or left (false) the popover window.</summary>
    public RailPopoverStep HoverPopover(bool inside, TimeSpan now)
    {
        if (Mode != RailPopoverMode.Popover) return default;
        if (inside)
        {
            closeAt = null;
            return default;
        }
        return ScheduleClose(now);
    }

    /// <summary>The window's poll. <paramref name="pointerHolds"/>: the pointer is over the capsule or the strip between it and the popover.</summary>
    public RailPopoverStep Tick(TimeSpan now, bool pointerHolds)
    {
        if (closeAt is not { } at || now < at) return default;
        closeAt = null;
        return pointerHolds ? default : Close();
    }

    /// <summary>Closes now (a row was chosen, Esc, the capsule collapsed).</summary>
    public RailPopoverStep Close()
    {
        closeAt = null;
        if (Mode == RailPopoverMode.Hidden) return default;
        Mode = RailPopoverMode.Hidden;
        OwnerId = null;
        return new(RailPopoverAction.Hide);
    }

    /// <summary>The model changed under an open tooltip or popover: redraw it, or close it when its owner vanished (an emptied Pinned).</summary>
    public RailPopoverStep ModelChanged(bool ownerExists, bool ownerHasPopover)
    {
        if (Mode == RailPopoverMode.Hidden) return default;
        if (!ownerExists) return Close();
        if (Mode == RailPopoverMode.Popover && !ownerHasPopover) return Close();
        return new(Mode == RailPopoverMode.Popover ? RailPopoverAction.ShowPopover : RailPopoverAction.ShowTooltip);
    }

    private RailPopoverStep ScheduleClose(TimeSpan now)
    {
        if (Mode == RailPopoverMode.Hidden) return default;
        closeAt = now + CloseDelay;
        return default;
    }
}

/// <summary>The window the capsule and its popover share with <c>ToolWindow</c>: the steps of a passive show.</summary>
public interface IRailShowHost
{
    /// <summary>Capture exclusion (<c>WDA_EXCLUDEFROMCAPTURE</c>) — before the first show, never after (the white-ghost rule); a no-op under <c>--shareable</c>.</summary>
    void ExcludeFromCapture();

    void Place();

    /// <summary><c>ToolWindow.ShowPassive</c>: on screen without taking the foreground.</summary>
    void ShowPassive();
}

/// <summary>Every show of the capsule or its popover goes through here: exclude before the first show, place, show passively — never activate.</summary>
public sealed class RailShowGate
{
    private bool shownOnce;

    public bool ShownOnce => shownOnce;

    public void Show(IRailShowHost host)
    {
        if (!shownOnce) host.ExcludeFromCapture();
        host.Place();
        host.ShowPassive();
        shownOnce = true;
    }
}
