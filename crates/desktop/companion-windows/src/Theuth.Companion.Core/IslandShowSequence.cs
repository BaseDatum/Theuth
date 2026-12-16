namespace Theuth.Companion.Core;

/// <summary>What the show/affinity ordering drives: the real island window, or a recording fake in tests.</summary>
public interface IAffinityTarget
{
    /// <summary>Sets the capture affinity (true: <c>WDA_EXCLUDEFROMCAPTURE</c>, false: <c>WDA_NONE</c>).</summary>
    void ApplyAffinity(bool exclude);

    /// <summary>Puts the window on screen (the raw show, without the hooks).</summary>
    void Show();
}

/// <summary>The order of a show: before hook, the show itself, after hook. Every show of a <c>ToolWindow</c> goes through this.</summary>
public static class ShowHooks
{
    public static void Run(Action before, Action show, Action after)
    {
        before();
        show();
        after();
    }
}

/// <summary>
/// The island's eye-toggle plus show/hide orchestration, pure (01a24f13-a183, 01a24f30): owns <see cref="CaptureAffinityGate"/>
/// and the island's visible state; takes an <see cref="IAffinityTarget"/> plus the window's show callback (e.g. <c>ShowPassive</c>),
/// so <c>IslandWindow</c> only forwards <see cref="SetExcluded(bool)"/>, <see cref="ToggleExcluded"/>, <see cref="Show"/>,
/// <see cref="Hide"/>, and <see cref="AfterShow"/>. Once shown at least once, an EXCLUDE is always applied strictly before the
/// next show and never re-applied after it.
/// </summary>
public sealed class IslandShowSequence
{
    private readonly CaptureAffinityGate gate;
    private readonly IAffinityTarget target;
    private readonly Action show;

    public IslandShowSequence(CaptureAffinityGate gate, IAffinityTarget target, Action? show = null)
    {
        this.gate = gate;
        this.target = target;
        this.show = show ?? target.Show;
    }

    public CaptureAffinityGate Gate => gate;

    /// <summary>Whether the eye currently wants the island hidden from screen capture.</summary>
    public bool HiddenFromCapture => gate.Wanted;

    /// <summary>Whether the island is currently on screen.</summary>
    public bool IsShown { get; private set; }

    /// <summary>The eye changed (using tracked <see cref="IsShown"/>). True when affinity was applied now, false when deferred.</summary>
    public bool SetExcluded(bool exclude) => SetExcluded(exclude, IsShown);

    /// <summary>The eye changed. True when the affinity was applied now, false when it is deferred (see <see cref="CaptureAffinityGate.Pending"/>).</summary>
    public bool SetExcluded(bool exclude, bool isShown)
    {
        IsShown = isShown;
        if (!gate.Request(exclude, isShown)) return false;
        target.ApplyAffinity(exclude);
        return true;
    }

    /// <summary>Flips the eye state (<see cref="HiddenFromCapture"/>).</summary>
    public bool ToggleExcluded() => SetExcluded(!HiddenFromCapture);

    /// <summary>Runs the show callback when hidden, then applies any deferred affinity (only first-show or pending NONE — never a post-show EXCLUDE after the first show).</summary>
    public void Show()
    {
        if (IsShown) return;
        show();
        AfterShow();
    }

    /// <summary>Marks the island hidden after the window hides.</summary>
    public void Hide()
    {
        IsShown = false;
    }

    /// <summary>Called by the window's post-show hook (and <see cref="Show"/>); idempotent because <see cref="CaptureAffinityGate.Shown"/> clears pending state.</summary>
    public void AfterShow()
    {
        IsShown = true;
        if (gate.Shown() is bool exclude) target.ApplyAffinity(exclude);
    }
}
