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
/// The island's show/affinity ordering, pure (01a24f13-a183): the eye (<see cref="SetExcluded"/>) and every show (<see cref="BeforeShow"/>
/// / <see cref="AfterShow"/>, run by the window's show hooks, or <see cref="Show"/> for a target that is shown through this class)
/// ask the <see cref="CaptureAffinityGate"/> and call the target in the order its rule gives: a pending EXCLUDE before the show, a
/// never-shown window's change and a pending NONE after it.
/// </summary>
public sealed class IslandShowSequence
{
    private readonly CaptureAffinityGate gate;
    private readonly IAffinityTarget target;

    public IslandShowSequence(CaptureAffinityGate gate, IAffinityTarget target)
    {
        this.gate = gate;
        this.target = target;
    }

    public CaptureAffinityGate Gate => gate;

    /// <summary>The eye changed. True when the affinity was applied now, false when it is deferred (see <see cref="CaptureAffinityGate.Pending"/>).</summary>
    public bool SetExcluded(bool exclude, bool isShown)
    {
        if (!gate.Request(exclude, isShown)) return false;
        target.ApplyAffinity(exclude);
        return true;
    }

    public void BeforeShow()
    {
        if (gate.BeforeShow() is bool exclude) target.ApplyAffinity(exclude);
    }

    public void AfterShow()
    {
        if (gate.Shown() is bool exclude) target.ApplyAffinity(exclude);
    }

    /// <summary>Before hook, <see cref="IAffinityTarget.Show"/>, after hook.</summary>
    public void Show() => ShowHooks.Run(BeforeShow, target.Show, AfterShow);
}
