using Theuth.Companion.Core;
using Windows.Win32.Foundation;

namespace Theuth.Companion.Ui;

/// <summary>
/// 01a24f13-a2b8 stage 1: the flag-gated single-capsule rail. Off by default — the four pills stay the rail; on with <c>--rail-capsule</c> or
/// <c>THEUTH_RAIL_CAPSULE=1</c> (a Settings switch is the later cut-over decision, kept out of SettingsWindow on purpose). When on, the pills are
/// suspended and the capsule takes the same side and the same panels: Inbox and Agents open the existing panels beside it, New chat and a popover row
/// open the main app (<c>theuth://new</c>, <c>theuth://c/&lt;id&gt;</c>) until stage 2 brings the panel chat, Broadcast opens the Ask bar until
/// stage 2's broadcast panel, Settings opens Settings.
/// </summary>
internal static class RailCapsuleInstall
{
    public static bool Enabled { get; } =
        Environment.GetCommandLineArgs().Contains("--rail-capsule") || Environment.GetEnvironmentVariable("THEUTH_RAIL_CAPSULE") == "1";

    public sealed record Actions(Action<PanelAnchor> OpenInbox, Action<PanelAnchor> OpenAgents, Action AskBar, Action Settings, Action OpenBroadcast, Action OpenNewChat);

    public static RailCapsuleWindow? TryCreate(Store store, string side, RailPillsWindow pills, RailWindow strip, Actions a)
    {
        if (!Enabled) return null;
        pills.Suspend();
        strip.HideWindow();
        var w = new RailCapsuleWindow(store, side);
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
        Log.Write("rail capsule on (--rail-capsule): the four pills are suspended");
        return w;
    }
}
