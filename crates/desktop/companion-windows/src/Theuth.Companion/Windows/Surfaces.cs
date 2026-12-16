using System.ComponentModel;
using Microsoft.UI.Dispatching;
using Microsoft.UI.Xaml.Input;
using Microsoft.Windows.AppLifecycle;
using Theuth.Companion.Core;
using Theuth.Companion.Interop;
using Windows.Win32;
using Windows.Win32.Foundation;

namespace Theuth.Companion.Ui;

/// <summary>
/// W2's composition root (design 134 §4.1–4.5, §5.4–5.5): the hidden host window (class <c>TheuthCompanionRail</c>, the
/// shell's WM_CLOSE target), the tray icon and its menu, the global hotkeys, the pills rail (149 WW2; the W2 strip and peek card are gone), the agents panel, the Attention panel
/// and the legend — all on the UI thread, all bound to the one <see cref="Store"/>. Started at the W2 line of
/// <c>App.OnLaunched</c>, before <c>Store.Start()</c> so the first refetch is seen; disposed by <c>App.Quit</c>.
/// <para>Hooks for the sibling waves: <see cref="PauseRequested"/>, <see cref="LaunchAtLoginToggled"/> /
/// <see cref="LaunchAtLoginState"/> and <see cref="ApplySettings"/> (W3), <see cref="AskBarAvailable"/> and
/// <see cref="Hotkeys"/>.<c>Released</c> (W4), <see cref="Redirected"/> (toast activations, W3). Store events W2 handles:
/// <c>CloseRequested</c>, <c>OpenUrlRequested</c>, <c>LegendRequested</c>; <c>SettingsRequested</c> and
/// <c>AskBarRequested</c> are W3's and W4's.</para>
/// </summary>
internal sealed class Surfaces : IDisposable
{
    private readonly Store store;
    private readonly DispatcherQueue dispatcher;
    private readonly Action<int> quit;
    private readonly bool probe;
    private readonly HostWindow host;
    private readonly Tray tray;
    private readonly RailPillsWindow rail; // non-default option: the rail as 4 separate pills
    private readonly RailCapsuleWindow capsule; // default rail: single 46 epx capsule (Mac parity)
    private readonly RailWindow strip; // non-default option: the pre-149 single 26 epx strip
    private readonly AttentionPanelWindow panel;
    private readonly AgentsPanelWindow agents; // 149 WW2 §3.2
    private PanelModeWindow? modePanel; // fix 2: created lazily by ModePanel when a panel mode opens (capsule flag or probe hook); disposed in Dispose(); // a2b8 stage 2: the chat / new chat / broadcast panel
    private readonly LegendWindow legend;
    private readonly TrayMenu menu;
    private readonly List<DispatcherQueueTimer> timers = new();
    private bool disposed;

    private Surfaces(Store store, DispatcherQueue dispatcher, Action<int> quit)
    {
        this.store = store;
        this.dispatcher = dispatcher;
        this.quit = quit;
        probe = Flags.Probe is not null;
        var settings = LoadSettings();
        store.Keys = settings.Keys;
        store.UndoDelay = settings.UndoDelay;

        host = new HostWindow();
        host.CloseRequested += () => quit(0);
        host.CaptureHiddenRequested += hidden => CaptureHiddenRequested?.Invoke(hidden);
        host.SystemChanged += msg =>
        {
            if (msg == PInvoke.WM_DISPLAYCHANGE || msg == PInvoke.WM_SETTINGCHANGE)
            {
                if (capsule is { Suspended: false }) capsule.Layout();
                if (rail is { Suspended: false }) rail.Layout();
                if (strip is { Suspended: false }) strip.Layout();
            }
        };
        // W6 item 3 (C13): the transparency / animation switches, live — the rail and the panel subscribe in their constructors.
        var effects = SystemEffects.Start(dispatcher, host);

        tray = new Tray(host);
        tray.Activated += OnTrayClick;
        tray.MenuRequested += OnTrayMenu;
        tray.Update(0);

        Hotkeys = new Hotkeys(host, dispatcher);
        Hotkeys.Apply(store.Keys);
        store.HotkeyNotice = Hotkeys.Notice;
        Hotkeys.NoticeChanged += () => store.HotkeyNotice = Hotkeys.Notice; // 149 recheck D1: the startup retry registered a row (or gave up)
        Hotkeys.Pressed += OnHotkey;
        store.InstallHotkeys(Hotkeys); // 149 WW1: raw global keys → Store.GlobalKeyPressed/Released (Store.WW1.cs)

        // 149 WW2 (§3.1–3.3, D23) + Lane 1 capsule cutover: single capsule is default; pills and strip remain non-default options.
        store.InstallWw2();
        var initialVis = RailVisibility.Decide(settings.EffectiveRailStyle, RailCapsuleInstall.CliOverride);
        rail = new RailPillsWindow(store, settings.RailPresence, settings.RailSide, visible: initialVis.Pills, shape: settings.CollapsedShape, display: settings.RailDisplay);
        strip = new RailWindow(store, settings.RailPresence, settings.RailSide, visible: initialVis.Strip, display: settings.RailDisplay);
        strip.MarkClicked += OnStripMark;
        panel = new AttentionPanelWindow(store) { ProbeMode = probe };
        agents = new AgentsPanelWindow(store, dispatcher) { ProbeMode = probe };
        rail.InboxClicked += pillRect => OpenInbox(rail.AnchorFor(pillRect));
        rail.DotClicked += (dot, pillRect) => OpenAgents(rail.AnchorFor(pillRect), dot.Session);
        rail.AgentsClicked += pillRect => OpenAgents(rail.AnchorFor(pillRect), null);
        rail.Polled += () => rail.SetActivePill(RailItems.ActivePill(panel.OpenFromRail, agents.OpenFromRail)); // the open panel's pill stays highlighted
        rail.AskClicked += _ => { if (!probe) store.Perform(Intent.AskBar); };
        rail.PointClicked += () => { Log.Write("rail: point pressed"); PointRequested?.Invoke(null); };
        rail.DotHovered += session => store.HoveredSession = session;
        agents.LegendRequested += () => ShowLegend(fromPanel: false);
        panel.PointRequested += card => { Log.Write($"panel: point pressed on {card.Item.Id}"); panel.Close(returnFocus: false); PointRequested?.Invoke(card); };
        legend = new LegendWindow(store);
        menu = new TrayMenu(host);
        rail.MoreClicked += at => { if (!probe) menu.Show(BuildMenu(), at); };
        capsule = RailCapsuleInstall.Create(
            store,
            settings.RailPresence,
            settings.RailSide,
            settings.CollapsedShape,
            settings.RailDisplay,
            visible: initialVis.Capsule,
            new RailCapsuleInstall.Actions(
                a => OpenInbox(a),
                a => OpenAgents(a, null),
                () => { if (!probe) store.Perform(Intent.AskBar); },
                () => store.Perform(Intent.Settings),
                () => OpenPanelMode(PanelMode.Broadcast),
                () => OpenPanelMode(PanelMode.NewChat(null))));
        capsule.SessionOpenRequested += id => OpenPanelMode(PanelMode.Chat(id));
        capsule.ProjectChatRequested += project => OpenPanelMode(PanelMode.NewChat(project));
        capsule.SettingsMenuRequested += at => { if (!probe) menu.Show(BuildMenu(), at); };
        capsule.Polled += () => capsule.SetActiveItem(
            panel.OpenFromRail ? "inbox"
            : agents.OpenFromRail ? "agents"
            : modePanel is { IsOpen: true, CurrentModeKind: PanelModeKind.Broadcast } ? "broadcast"
            : modePanel is { IsOpen: true, CurrentModeKind: PanelModeKind.NewChat } ? "newChat"
            : null);
        SystemEffects.ApplyTransitions(legend.Hwnd, effects.AnimationsEnabled);
        effects.Changed += () => SystemEffects.ApplyTransitions(legend.Hwnd, effects.AnimationsEnabled);

        store.PropertyChanged += OnStoreChanged;
        store.CloseRequested += () => panel.Close(returnFocus: true);
        store.OpenUrlRequested += url =>
        {
            panel.Close(returnFocus: false);
            _ = Links.Open(url);
        };
        store.LegendRequested += () => ShowLegend(fromPanel: true);
        store.SettingsRequested += () => Log.Write("settings requested (Settings is W3's window)");
        store.AskBarRequested += () => Log.Write($"Ask bar requested (W4's window){(AskBarAvailable is null ? " — not installed in this build" : "")}");

        try
        {
            AppInstance.GetCurrent().Activated += (_, e) => dispatcher.TryEnqueue(() => OnRedirected(e));
        }
        catch (Exception e)
        {
            Log.Write($"single instance: AppInstance.Activated unavailable: {e.Message}");
        }

        Log.Write($"surfaces up: tray={(tray.Added ? "added" : "FAILED")} hotkeys=[{string.Join(", ", Hotkeys.Registered.Select(kv => $"{kv.Key.RawValue()}={kv.Value.Symbol}"))}] rail={Win32.Text(rail.ScreenRect)} shareable={(Flags.Shareable ? "true" : "false")} probe={(probe ? "true" : "false")}");
        if (probe) StartProbe();
        if (Environment.GetCommandLineArgs().Contains("--probe-legend")) StartLegendProbe();
        StartA2b8Probes();
    }

    /// <summary>
    /// a2b8 stage 2 shot hooks (no effect unless passed): <c>--panel-mode=newchat|newchat:&lt;project&gt;|broadcast|chat:&lt;session&gt;</c> opens the panel in that mode 3 s after start;
    /// <c>--apply-settings-probe</c> re-reads settings.json and runs <see cref="ApplySettings"/> 9 s after start (what saving Settings does), so the flag-on seam can be shown.
    /// </summary>
    private void StartA2b8Probes()
    {
        var args = Environment.GetCommandLineArgs();
        var mode = args.FirstOrDefault(a => a.StartsWith("--panel-mode=", StringComparison.Ordinal))?["--panel-mode=".Length..];
        if (mode is not null)
        {
            After(3, () =>
            {
                var (kind, arg) = mode.Contains(':') ? (mode[..mode.IndexOf(':')], mode[(mode.IndexOf(':') + 1)..]) : (mode, "");
                OpenPanelMode(kind switch
                {
                    "broadcast" => PanelMode.Broadcast,
                    "chat" => PanelMode.Chat(arg),
                    _ => PanelMode.NewChat(arg.Length == 0 ? null : arg),
                });
            });
        }
        if (args.Contains("--apply-settings-probe"))
            After(9, () => { Log.Write("a2b8 probe: ApplySettings(settings.json)"); ApplySettings(LoadSettings()); });
    }

    public static Surfaces? Current { get; private set; }

    /// <summary>The global hotkeys (W4: <c>Released</c> for hold-to-talk).</summary>
    public Hotkeys Hotkeys { get; }

    /// <summary>149 WW2 → WW3 seam: P on a card (the card, so the reply gets the <c>files</c>) or the rail's point glyph (null) — point-and-say runs <c>screen_context</c>.</summary>
    public event Action<Card?>? PointRequested;

    /// <summary>Desktop Settings › Meetings › Live › "Hidden from capture" synced over <see cref="HostWindow.CaptureHiddenMessage"/>.</summary>
    public event Action<bool>? CaptureHiddenRequested;

    /// <summary>149 §3.2: the agents panel, toggled by Ctrl+Shift+A, the agents pill or a dot (scrolled to <paramref name="session"/>).</summary>
    public void OpenAgents(PanelAnchor at, string? session)
    {
        if (probe) return;
        if (agents.IsOpen && session is null)
        {
            agents.Close(returnFocus: true);
            return;
        }
        var prev = agents.IsOpen ? default : PreviousFor(PInvoke.GetForegroundWindow());
        legend.CloseLegend(returnFocus: false);
        panel.Close(returnFocus: false);
        modePanel?.Close(returnFocus: false);
        agents.Open(at, prev.IsNull ? LiveRail.LastForeign : prev, session);
    }

    /// <summary>a2b8 stage 2 (Mac <c>openChat</c> / <c>openNewChat</c> / <c>openBroadcast</c>): the panel in chat, new chat or broadcast mode; the same mode again closes it.</summary>
    private PanelModeWindow ModePanel => modePanel ??= new PanelModeWindow(
        store,
        () => RailCapsuleFixture.Enabled ? RailCapsuleFixture.Styles : capsule.Styles,
        () => RailCapsuleFixture.Enabled ? RailCapsuleFixture.Sessions(DateTimeOffset.Now) : store.Sessions,
        () => RailCapsuleFixture.Enabled ? RailCapsuleFixture.Activity(DateTimeOffset.Now) : store.Activity,
        card => { Log.Write("panel mode: point pressed"); PointRequested?.Invoke(card); });

    public void OpenPanelMode(PanelMode mode)
    {
        if (probe) return;
        var prev = modePanel?.IsOpen == true ? default : PreviousFor(PInvoke.GetForegroundWindow());
        legend.CloseLegend(returnFocus: false);
        agents.Close(returnFocus: false);
        panel.Close(returnFocus: false);
        ModePanel.Toggle(mode, prev.IsNull ? LiveRail.LastForeign : prev);
    }

    private void OpenInbox(PanelAnchor at)
    {
        if (probe) return;
        modePanel?.Close(returnFocus: false);
        if (panel.IsOpen)
        {
            panel.Close(returnFocus: true);
            return;
        }
        legend.CloseLegend(returnFocus: false);
        agents.Close(returnFocus: false);
        store.FocusOldest(); // Mac W1Install: the inbox tap focuses the OLDEST needs-you item (Core InboxFocus) before the panel opens
        panel.Open(at, LiveRail.LastForeign);
    }

    /// <summary>W3: Pause notifications ▸ "1h" · "tomorrow" · "off". The menu rows are disabled until something listens.</summary>
    public event Action<string>? PauseRequested;

    /// <summary>W6 item 9: when notifications are paused until (null = not paused) — the submenu's check marks and the row's "(until HH:mm)".</summary>
    public Func<DateTimeOffset?>? PausedUntil { get; set; }

    /// <summary>W3: the Launch at login row was toggled to this value (the Run key + companion.json are W3's).</summary>
    public event Action<bool>? LaunchAtLoginToggled;

    /// <summary>W3: the row's check mark.</summary>
    public Func<bool>? LaunchAtLoginState { get; set; }

    /// <summary>W4: true when an Ask bar answers <c>Store.AskBarRequested</c> (the Ask-bar key routes there; the panel key never does — ruling 2).</summary>
    public Func<bool>? AskBarAvailable { get; set; }

    /// <summary>A second launch's (or a toast's) redirected activation, after W2 handled a plain launch (W3: toast arguments).</summary>
    public event Action<AppActivationArguments>? Redirected;

    public static Surfaces Start(Store store, DispatcherQueue dispatcher, Action<int> quit)
    {
        Current = new Surfaces(store, dispatcher, quit);
        return Current;
    }

    private static CompanionSettings LoadSettings()
    {
        try
        {
            var s = CompanionSettings.Load(SettingsStore.Load(SettingsStore.DefaultPath));
            Log.Write($"settings {SettingsStore.DefaultPath}: rail {s.RailPresence.RawValue()} {s.RailSide}, undo {s.UndoDelay} s, {s.Keys.Overrides.Count} key overrides");
            return s;
        }
        catch (Exception e)
        {
            Log.Write($"settings unreadable ({e.Message}) — defaults");
            return new CompanionSettings();
        }
    }

    /// <summary>W3: Settings changed — keys (hotkeys + grammar), undo delay, rail style/presence/side/display, applied live.</summary>
    public void ApplySettings(CompanionSettings s)
    {
        store.Keys = s.Keys;
        store.UndoDelay = s.UndoDelay;
        capsule.Apply(s.RailPresence, s.RailSide, s.CollapsedShape, s.RailDisplay);
        rail.Apply(s.RailPresence, s.RailSide, s.CollapsedShape, s.RailDisplay);
        strip.Apply(s.RailPresence, s.RailSide, s.RailDisplay);
        var vis = RailVisibility.Decide(s.EffectiveRailStyle, RailCapsuleInstall.CliOverride);
        if (vis.Capsule) capsule.Resume(); else capsule.Suspend();
        if (vis.Pills) rail.Resume(); else rail.Suspend();
        if (vis.Strip) strip.Resume(); else strip.Suspend();
    }

    /// <summary>A mark on the strip rail (escape hatch): needs-you / finished marks open the Attention panel on their item; agent marks open the agents panel on their session.</summary>
    private void OnStripMark(Mark m, RECT row)
    {
        if (probe) return;
        var anchor = new PanelAnchor(PanelAnchorKind.Rail, row, strip.Side == "left");
        if (RailWindow.OpensPanel(m))
        {
            legend.CloseLegend(returnFocus: false);
            agents.Close(returnFocus: false);
            store.FocusOn(m.ItemId!);
            if (panel.IsOpen)
            {
                panel.ShowActive();
                return;
            }
            panel.Open(anchor, strip.LastForeign);
            return;
        }
        OpenAgents(anchor, m.Session);
    }

    /// <summary>
    /// W3 (integration): a toast body or its Open button — the panel on <paramref name="itemId"/> (null: the oldest needs-you
    /// item, e.g. a batch or flood summary), anchored at the mouse; the click on the toast granted us the foreground.
    /// </summary>
    public void OpenPanelOn(string? itemId)
    {
        if (probe) return;
        legend.CloseLegend(returnFocus: false);
        agents.Close(returnFocus: false);
        if (itemId is not null) store.FocusOn(itemId); else store.FocusOldest();
        if (panel.IsOpen)
        {
            panel.ShowActive();
            return;
        }
        panel.Open(PanelAnchor.Mouse, PreviousFor(PInvoke.GetForegroundWindow()));
    }

    /// <summary>W3 (integration): double-tap Alt — the same as the Open-the-panel hotkey (130 §4.2, D6).</summary>
    public void TogglePanel() => OnHotkey(KeyAction.OpenPanel);

    private void OnStoreChanged(object? sender, PropertyChangedEventArgs e)
    {
        switch (e.PropertyName)
        {
            case nameof(Store.Rail):
                tray.Update(store.Rail.NeedsYouCount);
                break;
            case nameof(Store.Keys):
                Hotkeys.Apply(store.Keys);
                store.HotkeyNotice = Hotkeys.Notice;
                break;
        }
    }

    /// <summary>The window to give the foreground back to: <paramref name="fg"/> unless it is one of ours or the taskbar.</summary>
    private HWND PreviousFor(HWND fg) => fg.IsNull || Win32.IsOurs(fg) || Win32.IsShellChrome(fg) ? LiveRail.LastUserApp : fg;

    /// <summary>The rail window that is shown now (capsule by default, or pills/strip when selected): its foreground bookkeeping is the live one.</summary>
    private (HWND LastUserApp, HWND LastForeign) LiveRail => (RailForegroundPick.Choose(!capsule.Suspended, strip.Suspended, capsule.LastUserApp, rail.LastUserApp, strip.LastUserApp),
        RailForegroundPick.Choose(!capsule.Suspended, strip.Suspended, capsule.LastForeign, rail.LastForeign, strip.LastForeign)); // fix 1: the live capsule's own LastForeign

    private void OnHotkey(KeyAction action)
    {
        if (probe)
        {
            Log.Write("hotkey ignored (probe)");
            return;
        }
        // Ruling 2 (Sky 2026-10-09 16:02): the panel key ALWAYS opens the Attention panel (empty state included), the Ask-bar key only the
        // Ask bar — the 130-W3 "panel when something needs you, else the Ask bar" fallback is gone (Core KeyRouting decides).
        switch (KeyRouting.Route(action, store.Rail.NeedsYouCount, AskBarAvailable?.Invoke() == true))
        {
            case KeySurface.Panel:
                if (panel.IsOpen)
                {
                    panel.Close(returnFocus: true);
                    return;
                }
                var prev = PreviousFor(PInvoke.GetForegroundWindow());
                legend.CloseLegend(returnFocus: false);
                agents.Close(returnFocus: false);
                store.FocusOldest();
                panel.Open(PanelAnchor.Mouse, prev);
                Log.Write($"hotkey {action.RawValue()}: Attention panel ({(store.Rail.NeedsYouCount == 0 ? "empty state" : $"{store.Rail.NeedsYouCount} need you")})");
                break;
            case KeySurface.AskBar:
                store.Perform(Intent.AskBar);
                break;
            case KeySurface.Agents: // 149 WW2 (§8 ★): toggles; opens scrolled to the first working row
                OpenAgents(PanelAnchor.Mouse, null);
                break;
            case KeySurface.None:
                if (action == KeyAction.OpenAskBar) Log.Write("hotkey openAskBar: the Ask bar is not installed in this build");
                break;
        }
    }

    private void OnTrayClick(System.Drawing.Point at)
    {
        if (probe) return;
        // The click on the icon deactivated an open panel a moment ago: that was the toggle closing it.
        if (Environment.TickCount64 - panel.ClosedByFocusLossAt < 500) return;
        if (panel.IsOpen)
        {
            panel.Close(returnFocus: true);
            return;
        }
        agents.Close(returnFocus: false);
        var anchor = tray.IconRect() is { } r ? new PanelAnchor(PanelAnchorKind.Tray, r) : PanelAnchor.Mouse;
        panel.Open(anchor, LiveRail.LastUserApp);
    }

    private void OnTrayMenu(System.Drawing.Point at)
    {
        if (probe) return;
        panel.Close(returnFocus: false);
        legend.CloseLegend(returnFocus: false);
        agents.Close(returnFocus: false);
        menu.Show(BuildMenu(), at);
    }

    /// <summary>§4.5: Open theuth · Ask theuth… · Agents… · Pause notifications ▸ · Launch at login ✓ · Keyboard shortcuts… Ctrl+/ · Settings… Ctrl+, · Quit theuth Ctrl+Q
    /// · Quit theuth Companion (Swift W7: Quit theuth is the whole app, the second item only the companion).</summary>
    private List<TrayMenu.Item> BuildMenu()
    {
        var now = DateTimeOffset.Now;
        var state = new TrayMenuState(LaunchAtLoginState?.Invoke() ?? false, LaunchAtLoginToggled is not null, PauseRequested is not null,
            PausedUntil?.Invoke(), now, new DateTimeOffset(DateTime.Today.AddDays(1)));
        return TrayMenuModel.Build(state).Select(ToItem).ToList();
    }

    /// <summary>One <see cref="TrayEntry"/> as a native menu row: its shortcut text and its action (the pure rows live in Core, <c>TrayMenuModel</c>).</summary>
    private TrayMenu.Item ToItem(TrayEntry e)
    {
        if (e.IsSeparator) return TrayMenu.Item.Separator;
        return new TrayMenu.Item(e.Label, e.Command is { } c ? () => Run(c) : null, e.Enabled, e.Checked,
            e.Sub?.Select(ToItem).ToList(), e.Accel?.Vk ?? 0);
    }

    private void Run(TrayCommand c)
    {
        switch (c)
        {
            case TrayCommand.OpenTheuth: Links.OpenTheuth(); break;
            case TrayCommand.Ask: store.Perform(Intent.AskBar); break;
            case TrayCommand.Agents: OpenAgents(PanelAnchor.Mouse, null); break; // Mac: AgentsPanelController.open(anchor: .mouse, scrollTo: nil)
            case TrayCommand.PauseHour: PauseRequested?.Invoke("1h"); break;
            case TrayCommand.PauseTomorrow: PauseRequested?.Invoke("tomorrow"); break;
            case TrayCommand.PauseOff: PauseRequested?.Invoke("off"); break;
            case TrayCommand.LaunchAtLogin: LaunchAtLoginToggled?.Invoke(!(LaunchAtLoginState?.Invoke() ?? false)); break;
            case TrayCommand.Shortcuts: ShowLegend(fromPanel: false); break;
            case TrayCommand.Settings: store.Perform(Intent.Settings); break;
            case TrayCommand.QuitTheuth: QuitTheuth(); break;
            case TrayCommand.QuitCompanion: quit(0); break;
        }
    }

    /// <summary>
    /// Quit theuth = the whole app (Swift W7): the shell's quit handshake (<c>theuth://quit</c>) stops the engine and then
    /// closes this companion. With no shell, or if the handshake has not closed the companion within 10 s, it quits itself.
    /// </summary>
    private void QuitTheuth()
    {
        if (!Links.QuitTheuth())
        {
            quit(0);
            return;
        }
        _ = Task.Delay(TimeSpan.FromSeconds(10)).ContinueWith(_ => dispatcher.TryEnqueue(() => quit(0)));
    }

    /// <summary>The legend under the tray icon; from the panel (Ctrl+/ · ?) it replaces the panel and returns to the panel's window.</summary>
    private void ShowLegend(bool fromPanel)
    {
        if (probe) return;
        var prev = fromPanel && panel.IsOpen ? panel.Previous : LiveRail.LastUserApp;
        panel.Close(returnFocus: false);
        legend.Toggle(tray.IconRect(), prev);
    }

    private void OnRedirected(AppActivationArguments e)
    {
        Log.Write($"activation redirected from another launch (kind={e.Kind})");
        Redirected?.Invoke(e);
        if (probe || e.Kind != ExtendedActivationKind.Launch) return;
        // A second launch brings the first forward: the panel, activated (that launch granted us the foreground).
        if (panel.IsOpen)
        {
            panel.ShowActive();
            return;
        }
        var prev = PreviousFor(PInvoke.GetForegroundWindow());
        store.FocusOldest();
        panel.Open(PanelAnchor.Mouse, prev);
    }

    private void After(double seconds, Action act)
    {
        var t = dispatcher.CreateTimer();
        t.Interval = TimeSpan.FromSeconds(seconds);
        t.IsRepeating = false;
        t.Tick += (_, _) =>
        {
            t.Stop();
            timers.Remove(t);
            if (!disposed) act();
        };
        timers.Add(t);
        t.Start();
    }

    /// <summary>
    /// <c>--probe N</c> (Swift <c>runProbe</c>): the surfaces up for N s, never activated, never answering — after 1.5 s the
    /// panel shown without activation; the rail/panel line then, the window list and the surfaces line just before the
    /// EngineProbe's done line (its counts and exit lines are unchanged).
    /// </summary>
    private void StartProbe()
    {
        double seconds = Flags.Probe ?? 15;
        After(1.5, () =>
        {
            panel.Open(PanelAnchor.Mouse, default);
            Log.Write($"probe rail rect={Win32.Text(rail.ScreenRect)} visible={B(rail.IsShown)} exstyle={Win32.ExStyleText(Win32.ExStyle(rail.Hwnd))} affinity=0x{Win32.DisplayAffinity(rail.Hwnd):X} collapsed={B(rail.Collapsed)} dots={rail.DotCount}; " +
                      $"panel rect={Win32.Text(panel.ScreenRect)} visible={B(panel.IsShown)} affinity=0x{Win32.DisplayAffinity(panel.Hwnd):X} foreground={Win32.Describe(PInvoke.GetForegroundWindow())}");
        });
        After(Math.Max(0.5, seconds - 0.25), () =>
        {
            var wins = Win32.OurWindows().Where(h => PInvoke.IsWindowVisible(h))
                .Select(h => $"{Win32.ClassOf(h)} \"{Win32.TitleOf(h)}\" {Win32.Text(Win32.Rect(h))} {Win32.ExStyleText(Win32.ExStyle(h))}");
            Log.Write($"probe windows: [{string.Join("; ", wins)}]");
            var fg = PInvoke.GetForegroundWindow();
            Log.Write($"probe surfaces: tray={(tray.Added ? "added" : "missing")} \"{tray.Tooltip}\" hotkeys=[{string.Join(", ", Hotkeys.Registered.Select(kv => $"{kv.Key.RawValue()}={kv.Value.Symbol}"))}] " +
                      $"rail dots={rail.DotCount} panel visible={B(panel.IsShown)} agents visible={B(agents.IsShown)} foreground={Win32.Describe(fg)} ours={B(Win32.IsOurs(fg))}");
        });
    }

    /// <summary><c>--probe-legend</c> (Swift W6): the legend for 3 s without activation, logged, then quit 0.</summary>
    private void StartLegendProbe()
    {
        Log.Write($"probe-legend start rows={store.Keys.Bindings.Count} unique={B(store.Keys.IsUniquePerScope)} shareable={B(Flags.Shareable)}");
        After(1, () =>
        {
            legend.Open(tray.IconRect(), default, activate: false);
            Log.Write($"probe-legend shown rect={Win32.Text(legend.ScreenRect)} visible={B(legend.IsShown)} foreground={Win32.Describe(PInvoke.GetForegroundWindow())}");
        });
        After(4, () =>
        {
            Log.Write("probe-legend done — quitting 0");
            quit(0);
        });
    }

    private static string B(bool v) => v ? "true" : "false";

    public void Dispose()
    {
        if (disposed) return;
        disposed = true;
        foreach (var t in timers) t.Stop();
        store.PropertyChanged -= OnStoreChanged;
        rail.Stop();
        capsule?.Stop();
        strip.Stop();
        panel.Stop();
        agents.Stop();
        Hotkeys.Dispose();
        tray.Dispose();
        SystemEffects.Current?.Dispose();
        foreach (var w in new ToolWindow?[] { legend, agents, panel, capsule, rail, strip })
        {
            try { w?.CloseForGood(); }
            catch (Exception) { }
        }
        try { modePanel?.CloseForGood(); }
        catch (Exception) { }
        host.Dispose();
        Log.Write("surfaces down: tray removed, hotkeys released");
    }
}
