namespace Theuth.Companion.Core;

/// <summary>What a tray / rail-menu row does (the composition root maps each to its action).</summary>
public enum TrayCommand { OpenTheuth, Ask, Agents, Pause, PauseHour, PauseTomorrow, PauseOff, LaunchAtLogin, Shortcuts, Settings, QuitTheuth, QuitCompanion }

/// <summary>A Ctrl chord shown as shortcut text on a row and honoured while the menu is open (Mac ⌘ → Windows Ctrl).</summary>
public sealed record TrayAccel(string Key, ushort Vk)
{
    public string Text => "Ctrl+" + Key;
}

/// <summary>One row of the status menu: pure data — the composition root supplies the actions.</summary>
public sealed record TrayEntry(TrayCommand? Command, string Title, bool Enabled = true, bool Checked = false, TrayAccel? Accel = null, IReadOnlyList<TrayEntry>? Sub = null)
{
    public static TrayEntry Separator { get; } = new(null, "-");
    public bool IsSeparator => Command is null && Title == "-";

    /// <summary>The menu text: the title, then the chord after a tab (Win32 right-aligns it as the accelerator).</summary>
    public string Label => Accel is null ? Title : Title + "\t" + Accel.Text;
}

public readonly record struct TrayMenuState(bool LaunchAtLogin, bool CanToggleLogin, bool CanPause, DateTimeOffset? PausedUntil, DateTimeOffset Now, DateTimeOffset Tomorrow);

/// <summary>
/// The status menu (Swift <c>AppDelegate.statusMenu()</c> + <c>NotificationsInstaller.appendMenu</c> + <c>AgentsPanelController.addMenuItem</c>):
/// Open theuth · Ask theuth… · Agents… · Pause notifications ▸ · Launch at login ✓ · Keyboard shortcuts… Ctrl+/ · Settings… Ctrl+, ·
/// Quit theuth Ctrl+Q · Quit theuth Companion. Windows keeps design 134 §4.5's order; "Agents…" sits at index 2 as on the Mac.
/// </summary>
public static class TrayMenuModel
{
    public static IReadOnlyList<TrayEntry> Build(TrayMenuState s)
    {
        var pause = PauseMenu.State(s.PausedUntil, s.Now, s.Tomorrow);
        return new List<TrayEntry>
        {
            new(TrayCommand.OpenTheuth, "Open theuth"),
            new(TrayCommand.Ask, "Ask theuth…"),
            new(TrayCommand.Agents, "Agents…"),
            new(TrayCommand.Pause, PauseMenu.Title(s.PausedUntil, s.Now), s.CanPause, Sub: new List<TrayEntry>
            {
                new(TrayCommand.PauseHour, "For 1 hour", Checked: pause == PauseMenuState.Hour),
                new(TrayCommand.PauseTomorrow, "Until tomorrow", Checked: pause == PauseMenuState.Tomorrow),
                new(TrayCommand.PauseOff, "Off", Checked: pause == PauseMenuState.Off),
            }),
            new(TrayCommand.LaunchAtLogin, "Launch at login", s.CanToggleLogin, s.LaunchAtLogin),
            TrayEntry.Separator,
            new(TrayCommand.Shortcuts, "Keyboard shortcuts…", Accel: new("/", VirtualKeys.Oem2Slash)), // ⌘/
            new(TrayCommand.Settings, "Settings…", Accel: new(",", VirtualKeys.OemComma)), // ⌘,
            TrayEntry.Separator,
            new(TrayCommand.QuitTheuth, "Quit theuth", Accel: new("Q", 'Q')), // ⌘Q
            new(TrayCommand.QuitCompanion, "Quit theuth Companion"),
        };
    }

    /// <summary>The enabled row whose Ctrl chord is <paramref name="vk"/> (submenus included); null without Ctrl.</summary>
    public static TrayCommand? FindAccelerator(IReadOnlyList<TrayEntry> entries, ushort vk, bool ctrl)
    {
        if (!ctrl) return null;
        foreach (var e in entries)
        {
            if (e.Sub is { } sub && e.Enabled && FindAccelerator(sub, vk, ctrl) is { } inner) return inner;
            if (e.Enabled && e.Command is { } c && e.Accel is { } a && a.Vk == vk) return c;
        }
        return null;
    }
}
