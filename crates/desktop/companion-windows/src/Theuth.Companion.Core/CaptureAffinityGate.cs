namespace Theuth.Companion.Core;

/// <summary>
/// When a window's capture affinity (<c>SetWindowDisplayAffinity</c>) may change. Two opposed hazards (tasks 01a24e17, 01a24f13-a183):
/// <list type="bullet">
/// <item><b>Ghost.</b> Changing it on a hidden window that has NEVER been shown makes DWM compose the window's never-painted
/// redirection surface: a white rectangle at the creation rect that does not hit-test, move or close, and stays until the process
/// exits. The island did that at every launch (its controller mirrors the saved "eye" state while the island is still hidden).</item>
/// <item><b>Leak.</b> If an EXCLUDE is only applied after the window is shown, a frame or two can be captured un-excluded.</item>
/// </list>
/// The rule: a window that has never been shown defers every change until right after its first show (no ghost). Once it has been
/// shown at least once (<see cref="EverShown"/>) it no longer ghosts, so an EXCLUDE is applied IMMEDIATELY on request, even while
/// the window is hidden; only a pending NONE (un-exclude) may wait until after the show (<see cref="Shown"/>) — staying excluded
/// a little longer is the safe direction.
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

    /// <summary>A change was asked for and is not applied yet.</summary>
    public bool Pending => Wanted != Applied;

    /// <summary>The window has been shown at least once (so a change no longer makes DWM ghost it).</summary>
    public bool EverShown { get; private set; }

    /// <summary>
    /// Asks for <paramref name="hidden"/> (true: exclude); true when the caller must apply it now. <paramref name="shown"/> is whether
    /// the window is visible right now.
    /// </summary>
    public bool Request(bool hidden, bool shown)
    {
        Wanted = hidden;
        if (shown) EverShown = true;
        if (Applied == hidden) return false;
        if (!EverShown) return false; // never shown: ghost rule, wait for the first show
        if (!hidden && !shown) return false; // un-exclude of a hidden window: wait until after the next show
        Applied = hidden;
        return true;
    }

    /// <summary>The window was just shown (for the first time or again): the affinity still pending to apply now, or null.</summary>
    public bool? Shown()
    {
        EverShown = true;
        if (!Pending) return null;
        Applied = Wanted;
        return Wanted;
    }
}

/// <summary>
/// Win32 message contract between the Tauri desktop shell (<c>crates/desktop/src/companion/windows.rs</c>)
/// and the companion's hidden <c>HostWindow</c> (<c>TheuthCompanionRail</c>) for Settings › Meetings › Live ›
/// "Hidden from capture" (<c>WM_APP + 2</c>, after <c>HostWindow.TrayMessage = WM_APP + 1</c>).
/// </summary>
public static class CaptureHiddenWire
{
    public const uint MessageId = 0x8002; // WM_APP (0x8000) + 2

    public static nuint Encode(bool hidden) => hidden ? (nuint)1 : 0;

    public static bool Decode(nuint wParam) => wParam != 0;
}
