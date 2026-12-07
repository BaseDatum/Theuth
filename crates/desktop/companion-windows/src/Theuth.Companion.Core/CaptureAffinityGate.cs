namespace Theuth.Companion.Core;

/// <summary>
/// White-ghost fix (task 01a24e17): when a window's capture affinity (<c>SetWindowDisplayAffinity</c>) may change. Changing it on a
/// hidden window that has never been shown makes DWM compose the window's never-painted redirection surface: a white rectangle at
/// the window's creation rect that does not hit-test, move or close, and stays until the process exits. The island did exactly that
/// at every launch (its controller mirrors the saved "eye" state with <c>WDA_NONE</c> while the island is still hidden). So a change
/// asked for while the window is hidden is only remembered, and applied right after the window is next shown.
/// </summary>
public sealed class CaptureAffinityGate
{
    public CaptureAffinityGate(bool applied)
    {
        Applied = applied;
        Wanted = applied;
    }

    /// <summary>The affinity the window has now (true: excluded from capture).</summary>
    public bool Applied { get; private set; }

    /// <summary>The affinity last asked for.</summary>
    public bool Wanted { get; private set; }

    /// <summary>A change was asked for while hidden and is not applied yet.</summary>
    public bool Pending => Wanted != Applied;

    /// <summary>Asks for <paramref name="hidden"/>; true when the caller must apply it now (the window is shown and it differs).</summary>
    public bool Request(bool hidden, bool shown)
    {
        Wanted = hidden;
        if (!shown || Applied == hidden) return false;
        Applied = hidden;
        return true;
    }

    /// <summary>The window was just shown: the affinity to apply now, or null when nothing is pending.</summary>
    public bool? Shown()
    {
        if (!Pending) return null;
        Applied = Wanted;
        return Wanted;
    }
}
