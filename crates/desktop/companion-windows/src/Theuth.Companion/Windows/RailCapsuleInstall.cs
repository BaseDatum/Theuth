using Microsoft.UI.Windowing;
using Theuth.Companion.Breakpoints;
using Theuth.Companion.Core;
using Theuth.Companion.Interop;
using Windows.Graphics;

namespace Theuth.Companion.Ui;

/// <summary>
/// Lane 1: helper for resolving the active rail monitor work area (honoring <c>settings.RailDisplay</c>) and
/// creating the default single-capsule rail (<see cref="RailCapsuleWindow"/>).
/// <para><see cref="Enabled"/> stays true only when <c>--rail-capsule</c> or <c>THEUTH_RAIL_CAPSULE=1</c> is passed
/// explicitly (so sibling installs like <c>PillInstall</c> keep their flag gating), while <see cref="CliOverride"/>
/// maps <c>--rail-capsule</c> / <c>--rail-pills</c> / <c>--rail-strip</c> over the persisted <see cref="RailStyle"/>.</para>
/// </summary>
internal static class RailCapsuleInstall
{
    public static bool Enabled { get; } =
        Environment.GetCommandLineArgs().Contains("--rail-capsule") || Environment.GetEnvironmentVariable("THEUTH_RAIL_CAPSULE") == "1";

    public static RailStyle? CliOverride
    {
        get
        {
            var args = Environment.GetCommandLineArgs();
            if (Enabled) return RailStyle.Capsule;
            if (args.Contains("--rail-pills")) return RailStyle.Pills;
            if (args.Contains("--rail-strip")) return RailStyle.Strip;
            return null;
        }
    }

    public sealed record Actions(
        Action<PanelAnchor> OpenInbox,
        Action<PanelAnchor> OpenAgents,
        Action AskBar,
        Action Settings,
        Action OpenBroadcast,
        Action OpenNewChat);

    public static RailCapsuleWindow Create(
        Store store,
        RailPresence presence,
        string side,
        RailCollapsedShape shape,
        string display,
        bool visible,
        Actions a)
    {
        var w = new RailCapsuleWindow(store, presence, side, shape, display, visible);
        w.ItemClicked += (id, rect) =>
        {
            switch (id)
            {
                case "inbox": a.OpenInbox(w.AnchorFor(rect)); break;
                case "agents": a.OpenAgents(w.AnchorFor(rect)); break;
                case "broadcast": a.OpenBroadcast(); break;
                case "newChat": a.OpenNewChat(); break;
                case "settings": a.Settings(); break;
            }
        };
        return w;
    }
}

/// <summary>Display work-area lookup shared by all rail variants and popovers (honoring <c>settings.RailDisplay</c> and multi-monitor placement).</summary>
internal static class RailDisplays
{
    /// <summary>Work area for the configured <paramref name="railDisplay"/> (<c>\\.\DISPLAYn</c> or <c>display-n</c>); falls back to primary.</summary>
    public static RectInt32 WorkAreaFor(string? railDisplay)
    {
        if (string.IsNullOrWhiteSpace(railDisplay)) return DisplayArea.Primary.WorkArea;
        try
        {
            // Indexed, not foreach: CsWinRT cannot QI this WinRT vector for IIterable.
            var all = DisplayArea.FindAll();
            for (int n = 1; n <= all.Count; n++)
            {
                var area = all[n - 1];
                if (string.Equals(railDisplay, $"display-{n}", StringComparison.OrdinalIgnoreCase)) return area.WorkArea;
                try
                {
                    nint hmon = Microsoft.UI.Win32Interop.GetMonitorFromDisplayId(area.DisplayId);
                    var info = new W3Native.MONITORINFOEXW { cbSize = (uint)System.Runtime.InteropServices.Marshal.SizeOf<W3Native.MONITORINFOEXW>() };
                    if (W3Native.GetMonitorInfoW(hmon, ref info) && string.Equals(info.szDevice, railDisplay, StringComparison.OrdinalIgnoreCase))
                        return area.WorkArea;
                }
                catch (Exception) { }
            }
        }
        catch (Exception) { }
        return DisplayArea.Primary.WorkArea;
    }

    /// <summary>Work area of the monitor containing the physical screen point (<paramref name="x"/>, <paramref name="y"/>); falls back to primary.</summary>
    public static RectInt32 WorkAreaAt(int x, int y)
    {
        try
        {
            return DisplayArea.GetFromPoint(new PointInt32(x, y), DisplayAreaFallback.Primary).WorkArea;
        }
        catch (Exception)
        {
            return DisplayArea.Primary.WorkArea;
        }
    }
}
