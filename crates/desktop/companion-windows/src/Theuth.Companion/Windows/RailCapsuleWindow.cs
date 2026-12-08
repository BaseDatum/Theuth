using System.ComponentModel;
using System.Diagnostics;
using Microsoft.UI.Dispatching;
using Microsoft.UI.Windowing;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media;
using Theuth.Companion.Core;
using Theuth.Companion.Interop;
using Theuth.Companion.Rpc;
using Windows.Graphics;
using Windows.Win32;
using Windows.Win32.Foundation;
using Windows.Win32.UI.WindowsAndMessaging;

namespace Theuth.Companion.Ui;

/// <summary>
/// 01a24f13-a2b8 stage 1 — the Mac's single-capsule rail (<c>RailPills</c>/<c>RailController</c>) behind <see cref="RailCapsuleInstall.Enabled"/>:
/// one 46 epx capsule holding Broadcast · Inbox · New chat · Agents | Active · Pinned · ≤ 3 Projects | Settings (32 epx cells, a "99+" badge on
/// Inbox, a 6 epx green dot while something runs). Every decision — items, order, badge, dots, hover state machine, popover placement — is
/// CompanionCore (<see cref="RailItemsModel"/>, <see cref="RailPopoverMachine"/>, <see cref="RailPopoverGeometry"/>); this window draws it and
/// feeds it the cursor from a 40 ms poll (the window is <c>WS_EX_NOACTIVATE</c>: it never takes the foreground to be hovered). Hovering Active /
/// Pinned / a project opens <see cref="RailPopoverWindow"/>; the other cells get a tooltip. The old four pills stay the default.
/// UIA: <c>rail-capsule</c>, <c>rail-item-&lt;id&gt;</c>, <c>rail-badge</c>.
/// </summary>
internal sealed class RailCapsuleWindow : ToolWindow, IRailShowHost
{
    private const double Radius = RailItemsModel.Width / 2;
    private const string IconFont = "Segoe Fluent Icons, Segoe MDL2 Assets";

    private readonly Store store;
    private readonly Grid root;
    private readonly DispatcherQueueTimer poll;
    private readonly Stopwatch clock = Stopwatch.StartNew();
    private readonly RailPopoverMachine machine = new();
    private readonly RailShowGate gate = new();
    private readonly Dictionary<string, (Button Cell, Border Fill)> cells = new();
    private RailCapsuleModel model = RailCapsuleModel.Empty;
    private IReadOnlyList<ProjectStyle> styles = Array.Empty<ProjectStyle>();
    private RailPopoverWindow? popover;
    private string? hoveredId;
    private bool overPopover;
    private HWND lastSeen;
    private string? lastClickId;
    private long lastClickMs = long.MinValue / 2;
    private DispatcherQueueTimer? deferredBack;

    public RailCapsuleWindow(Store store, string side)
        : base("theuth rail capsule", WINDOW_EX_STYLE.WS_EX_NOACTIVATE | WINDOW_EX_STYLE.WS_EX_LAYERED, excludeFromCapture: !Flags.Shareable)
    {
        this.store = store;
        Side = CompanionSettings.EffectiveRailSide(side);
        root = new Grid { HorizontalAlignment = HorizontalAlignment.Stretch, VerticalAlignment = VerticalAlignment.Stretch, Background = Theme.Transparent };
        AutomationProperties.SetAutomationId(root, "rail-capsule");
        AutomationProperties.SetName(root, "theuth rail");
        FlatButtons.Apply(root.Resources);
        Content = root;
        SystemEffects.ApplyTransitions(Hwnd, SystemEffects.AnimationsOn);
        Theme.Follow(root, Refresh);
        store.PropertyChanged += OnStoreChanged;
        poll = DispatcherQueue.CreateTimer();
        poll.Interval = TimeSpan.FromMilliseconds(40);
        poll.IsRepeating = true;
        poll.Tick += (_, _) => Tick();
        Render();
        gate.Show(this);
        poll.Start();
        DispatcherQueue.TryEnqueue(DispatcherQueuePriority.Low, Layout);
        Log.Write($"rail capsule shown: rect={Win32.Text(ScreenRect)} affinity=0x{Win32.DisplayAffinity(Hwnd):X} side={Side} items={model.Items.Count}");
        _ = RefreshAsync();
    }

    public string Side { get; private set; }

    /// <summary>a2b8 stage 2 (fix 1): the Settings side changed — the capsule follows it.</summary>
    public void ApplySide(string side)
    {
        if (!RailVisibility.CapsuleMustMove(Side, side)) return;
        Side = CompanionSettings.EffectiveRailSide(side);
        Refresh(); // fix 5: re-orient the StackPanel for the new side
        Layout();
    }

    public IReadOnlyList<ProjectStyle> Styles => styles;

    /// <summary>A popover row was chosen: the panel opens that chat (Mac <c>rail.onSelectSession</c>).</summary>
    public event Action<string>? SessionOpenRequested;

    /// <summary>A project's "+": the panel opens new chat for it (Mac <c>rail.onNewChatInProject</c>).</summary>
    public event Action<string>? ProjectChatRequested;

    private RailDock Dock => RailDockText.FromRaw(Side);

    public RailCapsuleModel Model => model;

    /// <summary>An item that opens a panel or a window was pressed: its id (<c>broadcast</c>, <c>inbox</c>, <c>newChat</c>, <c>agents</c>, <c>settings</c>) and its rectangle (physical px).</summary>
    public event Action<string, RECT>? ItemClicked;

    /// <summary>The anchor a panel opens from, for an item rectangle (physical px).</summary>
    public PanelAnchor AnchorFor(RECT item) => new(PanelAnchorKind.Rail, item, Side == "left", Side == "top");

    // ---- IRailShowHost: every show goes through RailShowGate (exclude, place, show passively — never Activate) ----

    void IRailShowHost.ExcludeFromCapture() =>
        Log.Write($"rail capsule: capture exclusion {(ExcludedFromCapture ? "applied by ToolWindow before this first show" : "off (--shareable)")}");

    public void Place() => Layout();

    // ---- model and drawing ----

    private void OnStoreChanged(object? sender, PropertyChangedEventArgs e)
    {
        if (e.PropertyName is nameof(StoreModel.Rail) or nameof(StoreModel.Items) or nameof(StoreModel.Sessions) or nameof(StoreModel.Activity) or null) Refresh();
    }

    public void Refresh()
    {
        Render();
        Layout();
        Apply(machine.ModelChanged(machine.OwnerId is { } id && model.Item(id) is not null, machine.OwnerId is { } o && model.Item(o)?.HasPopover == true));
    }

    private async Task RefreshAsync()
    {
        if (RailCapsuleFixture.Enabled)
        {
            Refresh();
            return;
        }
        try
        {
            var sessions = store.Refetch149Async();
            try { styles = await store.Client.ListProjectStylesAsync(); }
            catch (Exception e) { Log.Write($"list_project_styles failed: {e.GetType().Name}: {e.Message}"); }
            await sessions;
        }
        catch (Exception e)
        {
            Log.Write($"rail capsule refresh failed: {e.GetType().Name}: {e.Message}");
        }
        Refresh();
    }

    private void Render()
    {
        var theme = root.ActualTheme;
        root.Children.Clear();
        cells.Clear();
        var rail = store.FixtureRail ?? store.Rail;
        int working = rail.Agents.Count(m => m.State.Kind == MarkStateKind.Working);
        var now = DateTimeOffset.Now;
        bool fx = RailCapsuleFixture.Enabled; // --rail-capsule-fixture: fake chats for the shots
        model = RailItemsModel.Derive(rail.NeedsYouCount, working, RailItemsModel.Facts(store.Items), fx ? RailCapsuleFixture.Sessions(now) : store.Sessions, fx ? RailCapsuleFixture.Activity(now) : store.Activity, fx ? RailCapsuleFixture.Styles : styles, now);
        bool h = Dock.IsHorizontal();
        var stack = new StackPanel { Orientation = h ? Orientation.Horizontal : Orientation.Vertical, HorizontalAlignment = HorizontalAlignment.Center, VerticalAlignment = VerticalAlignment.Center };
        RailGroup? prev = null;
        for (int i = 0; i < model.Items.Count; i++)
        {
            var item = model.Items[i];
            if (prev is { } p && p != item.Group)
                stack.Children.Add(new Border { Width = h ? 1 : 20, Height = h ? 20 : 1, Margin = h ? new Thickness(4, 0, 4, 0) : new Thickness(0, 4, 0, 4), Background = Theme.Brush(NativeLook.Divider, theme) });
            prev = item.Group;
            var cell = Cell(item, theme);
            bool last = i == model.Items.Count - 1;
            cell.Margin = last ? new Thickness(0) : h ? new Thickness(0, 0, RailItemsModel.CellGap, 0) : new Thickness(0, 0, 0, RailItemsModel.CellGap);
            stack.Children.Add(cell);
        }
        var capsule = new Border
        {
            CornerRadius = new CornerRadius(Radius),
            Background = Theme.Brush(NativeLook.SolidBackgroundBase, theme),
            BorderBrush = Theme.Brush(NativeLook.CardStroke, theme),
            BorderThickness = new Thickness(1),
            Child = stack,
            HorizontalAlignment = HorizontalAlignment.Stretch,
            VerticalAlignment = VerticalAlignment.Stretch,
        };
        root.Children.Add(capsule);
        ApplyHighlights();
    }

    private static string Glyph(RailCapsuleItem it) => it.Kind switch
    {
        RailItemKind.Broadcast => "\uE789",
        RailItemKind.Inbox => "\uE715",
        RailItemKind.NewChat => "\uE8F2",
        RailItemKind.Agents => "\uE716",
        RailItemKind.Active => "\uE945",
        RailItemKind.Pinned => "\uE718",
        RailItemKind.Project => "\uE8B7",
        _ => "\uE713",
    };

    private Button Cell(RailCapsuleItem it, ElementTheme theme)
    {
        var g = new Grid { Width = RailItemsModel.CellSize, Height = RailItemsModel.CellSize };
        var fill = new Border { CornerRadius = new CornerRadius(8), Background = Theme.Transparent };
        g.Children.Add(fill);
        g.Children.Add(new TextBlock
        {
            Text = Glyph(it), FontFamily = new FontFamily(IconFont), FontSize = 15, HorizontalAlignment = HorizontalAlignment.Center, VerticalAlignment = VerticalAlignment.Center,
            Foreground = Theme.Brush(it.Kind is RailItemKind.Broadcast or RailItemKind.Inbox or RailItemKind.NewChat or RailItemKind.Agents or RailItemKind.Settings ? NativeLook.TextPrimary : NativeLook.TextSecondary, theme),
        });
        if (it.BadgeText is { } badgeText)
        {
            var badge = new Border
            {
                MinWidth = 14, Height = 14, CornerRadius = new CornerRadius(7), Padding = new Thickness(3, 0, 3, 0),
                Background = Theme.Brush(NativeLook.Accent, theme), HorizontalAlignment = HorizontalAlignment.Right, VerticalAlignment = VerticalAlignment.Top, Margin = new Thickness(0, -1, -3, 0),
                Child = new TextBlock { Text = badgeText, FontSize = 9, FontWeight = Microsoft.UI.Text.FontWeights.Bold, Foreground = new SolidColorBrush(global::Windows.UI.Color.FromArgb(255, 255, 255, 255)), HorizontalAlignment = HorizontalAlignment.Center, VerticalAlignment = VerticalAlignment.Center },
            };
            AutomationProperties.SetAutomationId(badge, "rail-badge");
            AutomationProperties.SetName(badge, $"{it.Badge} need you");
            g.Children.Add(badge);
        }
        if (it.RunningDot)
            g.Children.Add(new Microsoft.UI.Xaml.Shapes.Ellipse { Width = RailItems.RunningDotSize, Height = RailItems.RunningDotSize, Fill = Theme.Brush(NativeLook.Success, theme), HorizontalAlignment = HorizontalAlignment.Right, VerticalAlignment = VerticalAlignment.Top, Margin = new Thickness(0, 3, 3, 0) });
        var b = new Button { Content = g, Width = RailItemsModel.CellSize, Height = RailItemsModel.CellSize, Padding = new Thickness(0), Tag = it.Id, Background = Theme.Transparent, BorderThickness = new Thickness(0), CornerRadius = new CornerRadius(8) };
        AutomationProperties.SetAutomationId(b, "rail-item-" + it.Id);
        AutomationProperties.SetName(b, it.Tooltip);
        b.Click += (_, _) => OnCellClick(it.Id);
        cells[it.Id] = (b, fill);
        return b;
    }

    /// <summary>The hovered cell (or the one whose popover is open) is the ink at 11 % over the capsule colour, like a24c's pill highlight.</summary>
    private void ApplyHighlights()
    {
        var theme = root.ActualTheme;
        var baseColor = Theme.ColorOf(NativeLook.SolidBackgroundBase, theme);
        var ink = Theme.ColorOf(NativeLook.TextPrimary, theme);
        var (r, g, b) = RailItems.HighlightFill((baseColor.R, baseColor.G, baseColor.B), (ink.R, ink.G, ink.B));
        foreach (var (id, c) in cells)
        {
            bool on = id == hoveredId || id == machine.OwnerId;
            c.Fill.Background = on ? new SolidColorBrush(global::Windows.UI.Color.FromArgb(255, r, g, b)) : Theme.Transparent;
        }
    }

    public void Layout()
    {
        double scale = Scale;
        bool h = Dock.IsHorizontal();
        double len = model.CapsuleHeight, thick = RailItemsModel.Width;
        var wa = DisplayArea.Primary.WorkArea;
        int w = Math.Min(wa.Width, Math.Max(1, (int)Math.Round((h ? len : thick) * scale)));
        int ht = Math.Min(wa.Height, Math.Max(1, (int)Math.Round((h ? thick : len) * scale)));
        var frame = RailGeometry.WindowFrame(new RailRect(wa.X, wa.Y, wa.Width, wa.Height), Dock, new RailSize(w, ht));
        Place(new RectInt32((int)Math.Floor(frame.X), (int)Math.Floor(frame.Y), w, ht));
        if (!Shape.Set(Hwnd, new List<Shape.Blob> { new(0, 0, w - 1, ht - 1, (int)Math.Round(Radius * scale)) })) Log.Write($"rail capsule: SetWindowRgn failed {Win32.LastError()}");
    }

    // ---- hover, clicks, hand-back ----

    private RECT? RectOf(FrameworkElement e)
    {
        if (e.ActualHeight <= 0 || e.ActualWidth <= 0) return null;
        try
        {
            var p = e.TransformToVisual(root).TransformPoint(new global::Windows.Foundation.Point(0, 0));
            double s = Scale;
            var wr = ScreenRect;
            return new RECT
            {
                left = wr.left + (int)Math.Floor(p.X * s), right = wr.left + (int)Math.Ceiling((p.X + e.ActualWidth) * s),
                top = wr.top + (int)Math.Floor(p.Y * s), bottom = wr.top + (int)Math.Ceiling((p.Y + e.ActualHeight) * s),
            };
        }
        catch (Exception)
        {
            return null;
        }
    }

    private string? ItemAt(System.Drawing.Point c)
    {
        foreach (var (id, cell) in cells)
            if (RectOf(cell.Cell) is { } r && Win32.Contains(r, c)) return id;
        return null;
    }

    private static RailRect Rr(RECT r) => new(r.left, r.top, r.right - r.left, r.bottom - r.top);

    private void Tick()
    {
        var fg = PInvoke.GetForegroundWindow();
        if (fg != lastSeen)
        {
            lastSeen = fg;
            if (!fg.IsNull && !Win32.IsOurs(fg)) LastForeign = fg;
        }
        var c = Win32.Cursor();
        var now = clock.Elapsed;
        var id = Win32.Contains(ScreenRect, c) ? ItemAt(c) : null;
        if (id != hoveredId)
        {
            hoveredId = id;
            Apply(machine.HoverItem(id, id is not null && model.Item(id)?.HasPopover == true, now));
        }
        bool inPopover = popover is { IsShown: true } p && Win32.Contains(p.ScreenRect, c);
        if (inPopover != overPopover)
        {
            overPopover = inPopover;
            Apply(machine.HoverPopover(inPopover, now));
        }
        bool holds = Win32.Contains(Win32.Inflate(ScreenRect, 4), c);
        if (!holds && popover is { IsShown: true } q && machine.IsPopoverOpen)
            holds = RailPopoverGeometry.Contains(RailPopoverGeometry.HoldBridge(Dock, Rr(ScreenRect), Rr(q.ScreenRect)), c.X, c.Y);
        Apply(machine.Tick(now, holds));
    }

    private void Apply(RailPopoverStep step)
    {
        switch (step.Action)
        {
            case RailPopoverAction.ShowTooltip:
                Present(tooltip: true);
                break;
            case RailPopoverAction.ShowPopover:
                Present(tooltip: false);
                if (step.RefreshData) _ = RefreshAsync();
                break;
            case RailPopoverAction.Hide:
                popover?.HideWindow();
                break;
        }
        ApplyHighlights();
    }

    private void Present(bool tooltip)
    {
        if (machine.OwnerId is not { } id || model.Item(id) is not { } item || !cells.TryGetValue(id, out var cell) || RectOf(cell.Cell) is not { } rect) return;
        // Created on first use and shown in the same turn (ToolWindow excludes it from capture before that first show).
        popover ??= CreatePopover();
        if (tooltip) popover.ShowTooltip(item.Tooltip, Dock, Rr(ScreenRect), Rr(rect), Scale);
        else if (item.Popover is { } section) popover.ShowSection(section, Dock, Rr(ScreenRect), Rr(rect), Scale);
    }

    private RailPopoverWindow CreatePopover()
    {
        var p = new RailPopoverWindow();
        p.SessionChosen += id => { Apply(machine.Close()); if (SessionOpenRequested is { } h) h(id); else _ = Links.Open(DeepLink.Session(id)); };
        p.NewChatRequested += project => { Apply(machine.Close()); if (ProjectChatRequested is { } h) h(project); else _ = Links.Open(DeepLink.New); };
        p.ShowAllRequested += url => { Apply(machine.Close()); _ = Links.Open(url); };
        return p;
    }

    private void OnCellClick(string id)
    {
        lastClickId = id;
        lastClickMs = clock.ElapsedMilliseconds;
        var item = model.Item(id);
        if (item is null) return;
        if (item.HasPopover)
        {
            Apply(machine.ClickItem(id, true, clock.Elapsed));
            return;
        }
        if (cells.TryGetValue(id, out var c) && RectOf(c.Cell) is { } r) ItemClicked?.Invoke(id, r);
    }

    /// <summary>The last foreground window that is not the companion's (the hand-back target).</summary>
    public HWND LastForeign { get; private set; }

    /// <summary>A press that opens a panel keeps the activation; any other activation hands the foreground straight back (as the pills do).</summary>
    protected override void OnActivate(bool active, HWND other)
    {
        if (!active) return;
        deferredBack?.Stop();
        var t = DispatcherQueue.CreateTimer();
        t.Interval = TimeSpan.FromMilliseconds(150);
        t.IsRepeating = false;
        t.Tick += (_, _) =>
        {
            t.Stop();
            if (deferredBack != t) return;
            deferredBack = null;
            bool opensPanel = clock.ElapsedMilliseconds - lastClickMs < 1000 && lastClickId is "inbox" or "agents" or "broadcast" or "newChat" or "settings";
            if (!IsForeground || opensPanel || LastForeign.IsNull) return;
            Win32.Foreground(LastForeign);
        };
        deferredBack = t;
        t.Start();
    }

    protected override void OnCloseRequested() { }

    public void Stop()
    {
        poll.Stop();
        deferredBack?.Stop();
        store.PropertyChanged -= OnStoreChanged;
        popover?.CloseForGood();
        popover = null;
    }
}
