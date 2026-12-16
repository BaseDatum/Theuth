using System.ComponentModel;
using System.Diagnostics;
using Microsoft.UI.Dispatching;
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
/// Lane 1 — the default single-capsule rail (macOS <c>RailPills</c>/<c>RailController</c> parity):
/// one 46 epx chromeless (<see cref="RailWindowChrome.Rail"/>) capsule holding Broadcast · Inbox · New chat · Agents | Active · Pinned · ≤ 3 Projects | Settings
/// (32 epx cells, 14 epx accent "99+" badge on Inbox, 6 epx green dot with 1.5 epx cutout stroke while running, single 5 epx critical dot under Settings + 0.62 dim when disconnected).
/// Supports all three <see cref="RailPresence"/> modes, sliver/dot collapse (with <see cref="RailDotWindow"/> anti-aliased dot), 40 ms cursor poll + pass-through,
/// Settings right-click <see cref="TrayMenu"/>, <see cref="RailDisplay"/> multi-monitor placement, and live <see cref="OnDpiChanged"/> relayout.
/// UIA: <c>rail-capsule</c>, <c>rail-item-&lt;id&gt;</c>, <c>rail-badge</c>, <c>rail-sliver</c>, <c>rail-dot</c>.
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
    private readonly Action unfollowTheme;
    private readonly Action? onEffectsChanged;
    private RailCapsuleModel model = RailCapsuleModel.Empty;
    private IReadOnlyList<ProjectStyle> styles = Array.Empty<ProjectStyle>();
    private RailPopoverWindow? popover;
    private RailDotWindow? dotWindow;
    private DispatcherQueueTimer? quietTimer;
    private DispatcherQueueTimer? deferredBack;
    private string? hoveredId;
    private string? activeItemId;
    private bool overPopover;
    private bool collapsed;
    private bool hovering;
    private bool transparentNow = true;
    private bool suspended;
    private HWND lastSeen;
    private string? lastClickId;
    private long lastClickMs = long.MinValue / 2;

    public RailCapsuleWindow(
        Store store,
        RailPresence presence = RailPresence.Expanded,
        string side = "right",
        RailCollapsedShape shape = RailCollapsedShape.Sliver,
        string display = "",
        bool visible = true)
        : base("theuth rail", WINDOW_EX_STYLE.WS_EX_NOACTIVATE | WINDOW_EX_STYLE.WS_EX_LAYERED | WINDOW_EX_STYLE.WS_EX_TRANSPARENT, excludeFromCapture: !Flags.Shareable)
    {
        UseChrome(RailWindowChrome.Rail);
        this.store = store;
        suspended = !visible;
        Presence = presence;
        Side = CompanionSettings.EffectiveRailSide(side);
        CollapsedShape = RailGeometry.EffectiveShape(shape, separatePills: true);
        Display = display ?? "";
        root = new Grid { HorizontalAlignment = HorizontalAlignment.Stretch, VerticalAlignment = VerticalAlignment.Stretch, Background = Theme.Transparent };
        AutomationProperties.SetAutomationId(root, "rail-capsule");
        AutomationProperties.SetName(root, "theuth rail");
        FlatButtons.Apply(root.Resources);
        Content = root;
        SystemEffects.ApplyTransitions(Hwnd, SystemEffects.AnimationsOn);
        unfollowTheme = Theme.Follow(root, Refresh);
        if (SystemEffects.Current is { } fx)
        {
            onEffectsChanged = () =>
            {
                SystemEffects.ApplyTransitions(Hwnd, SystemEffects.AnimationsOn);
                Refresh();
            };
            fx.Changed += onEffectsChanged;
        }
        store.PropertyChanged += OnStoreChanged;
        poll = DispatcherQueue.CreateTimer();
        poll.Interval = TimeSpan.FromMilliseconds(40);
        poll.IsRepeating = true;
        poll.Tick += (_, _) => Tick();
        Render();
        Layout();
        ScheduleCollapse(afterHover: false);
        if (suspended)
        {
            Log.Write("rail capsule built (suspended: another rail style is selected)");
            return;
        }
        gate.Show(this);
        poll.Start();
        DispatcherQueue.TryEnqueue(DispatcherQueuePriority.Low, Layout);
        Log.Write($"rail capsule shown: rect={Win32.Text(ScreenRect)} affinity=0x{Win32.DisplayAffinity(Hwnd):X} presence={Presence.RawValue()} side={Side} shape={CollapsedShape.Raw()} items={model.Items.Count}");
        _ = RefreshAsync();
    }

    public RailPresence Presence { get; private set; }

    public string Side { get; private set; }

    public RailCollapsedShape CollapsedShape { get; private set; }

    public string Display { get; private set; }

    public bool Suspended => suspended;

    public bool Collapsed => collapsed;

    /// <summary>Settings › Rail changed: apply presence, side, collapsed shape, and display live.</summary>
    public void Apply(RailPresence presence, string side, RailCollapsedShape shape, string display)
    {
        Presence = presence;
        Side = CompanionSettings.EffectiveRailSide(side);
        CollapsedShape = RailGeometry.EffectiveShape(shape, separatePills: true);
        Display = display ?? "";
        quietTimer?.Stop();
        quietTimer = null;
        if (collapsed && (presence == RailPresence.Expanded || (presence == RailPresence.SliverWhenQuiet && !IsQuiet))) SetCollapsed(false);
        ScheduleCollapse(afterHover: false);
        if (!suspended) Refresh();
    }

    /// <summary>a2b8 stage 2 (fix 1): the Settings side changed — the capsule follows it.</summary>
    public void ApplySide(string side)
    {
        if (!RailVisibility.CapsuleMustMove(Side, side)) return;
        Side = CompanionSettings.EffectiveRailSide(side);
        Refresh(); // fix 5: re-orient the StackPanel for the new side
        Layout();
    }

    public IReadOnlyList<ProjectStyle> Styles => styles;

    /// <summary>Another rail style is active: hide the capsule, its dot, and any popover, and stop polling.</summary>
    public void Suspend()
    {
        if (suspended) return;
        suspended = true;
        poll.Stop();
        quietTimer?.Stop();
        quietTimer = null;
        Apply(machine.Close());
        popover?.HideAll();
        dotWindow?.Hide();
        HideWindow();
        Log.Write("rail capsule suspended");
    }

    /// <summary>Capsule style became active again.</summary>
    public void Resume()
    {
        if (!suspended) return;
        suspended = false;
        Refresh();
        ScheduleCollapse(afterHover: false);
        gate.Show(this);
        poll.Start();
        DispatcherQueue.TryEnqueue(DispatcherQueuePriority.Low, Layout);
        Log.Write($"rail capsule shown: rect={Win32.Text(ScreenRect)} presence={Presence.RawValue()} side={Side} shape={CollapsedShape.Raw()} items={model.Items.Count}");
        _ = RefreshAsync();
    }

    /// <summary>Highlights the cell whose panel is open (Mac <c>activeItem</c>); null = none.</summary>
    public void SetActiveItem(string? id)
    {
        if (activeItemId == id) return;
        activeItemId = id;
        ApplyHighlights();
    }

    /// <summary>A popover row was chosen: the panel opens that chat (Mac <c>rail.onSelectSession</c>).</summary>
    public event Action<string>? SessionOpenRequested;

    /// <summary>A project's "+": the panel opens new chat for it (Mac <c>rail.onNewChatInProject</c>).</summary>
    public event Action<string>? ProjectChatRequested;

    /// <summary>Right-click on the Settings item: open the companion <see cref="TrayMenu"/> at the anchored screen point.</summary>
    public event Action<System.Drawing.Point>? SettingsMenuRequested;

    /// <summary>Every poll (40 ms), after bookkeeping.</summary>
    public event Action? Polled;

    private RailDock Dock => RailDockText.FromRaw(Side);

    private bool IsQuiet => (store.FixtureRail ?? store.Rail).Quiet;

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
        if (e.PropertyName is not (nameof(StoreModel.Rail) or nameof(StoreModel.Items) or nameof(StoreModel.Sessions) or nameof(StoreModel.Activity) or nameof(Store.Connection) or null)) return;
        if (!IsQuiet && collapsed && RailCollapse.ExpandsOnActivity(Presence)) SetCollapsed(false);
        ScheduleCollapse(afterHover: false);
        if (!suspended) Refresh();
    }

    public void Refresh()
    {
        Render();
        Layout();
        if (collapsed)
        {
            Apply(machine.Close());
            return;
        }
        Apply(machine.ModelChanged(machine.OwnerId is { } id && model.Item(id) is not null, machine.OwnerId is { } o && model.Item(o)?.HasPopover == true));
    }

    private async Task RefreshAsync()
    {
        if (RailCapsuleFixture.Enabled) return;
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
        if (!suspended) Refresh();
    }

    private void Render()
    {
        var theme = root.ActualTheme;
        root.Children.Clear();
        cells.Clear();
        var rail = store.FixtureRail ?? store.Rail;
        int working = rail.Agents.Count(m => m.State.Kind == MarkStateKind.Working);
        var now = DateTimeOffset.Now;
        bool fx = RailCapsuleFixture.Enabled;
        model = RailItemsModel.Derive(rail.NeedsYouCount, working, RailItemsModel.Facts(store.Items), fx ? RailCapsuleFixture.Sessions(now) : store.Sessions, fx ? RailCapsuleFixture.Activity(now) : store.Activity, fx ? RailCapsuleFixture.Styles : styles, now);

        if (collapsed)
        {
            var vis = RailGeometry.CollapsedVisualSize(CollapsedShape, Dock);
            var win = RailGeometry.CollapsedWindowSize(CollapsedShape, Dock);
            var fill = Theme.Brush(RailGeometry.CollapsedFill(CollapsedShape), theme);
            double scale = Scale;
            var dotPx = RailSurface.DotPx(scale);
            double bleed = RailSurface.BleedAt(scale);
            var gridSize = CollapsedShape == RailCollapsedShape.Dot ? new RailSize(dotPx.Window / scale, dotPx.Window / scale) : win;
            FrameworkElement neutral = CollapsedShape == RailCollapsedShape.Dot
                ? new Microsoft.UI.Xaml.Shapes.Ellipse
                {
                    Width = dotPx.Diameter / scale + 2 * bleed,
                    Height = dotPx.Diameter / scale + 2 * bleed,
                    Fill = fill,
                    HorizontalAlignment = HorizontalAlignment.Left,
                    VerticalAlignment = VerticalAlignment.Top,
                    Margin = new Thickness(dotPx.Left / scale - bleed, dotPx.Top / scale - bleed, 0, 0),
                }
                : new Border
                {
                    Width = vis.Width,
                    Height = vis.Height,
                    CornerRadius = new CornerRadius(0),
                    Background = fill,
                    HorizontalAlignment = HorizontalAlignment.Center,
                    VerticalAlignment = VerticalAlignment.Center,
                };
            var sliver = new Grid { Width = gridSize.Width, Height = gridSize.Height, Background = Theme.Transparent };
            sliver.Children.Add(neutral);
            AutomationProperties.SetAutomationId(sliver, CollapsedShape == RailCollapsedShape.Dot ? "rail-dot" : "rail-sliver");
            AutomationProperties.SetName(sliver, "theuth rail, quiet");
            root.Children.Add(sliver);
            return;
        }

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

        double capBleed = RailSurface.BleedAt(Scale);
        var capsule = new Border
        {
            CornerRadius = new CornerRadius(Radius + capBleed),
            Margin = new Thickness(-capBleed),
            Background = Theme.Brush(NativeLook.SolidBackgroundBase, theme),
            BorderBrush = Theme.Brush(NativeLook.CardStroke, theme),
            BorderThickness = new Thickness(1 + capBleed),
            BackgroundSizing = BackgroundSizing.OuterBorderEdge,
            Opacity = RailStatus.RailOpacity(store.Connection),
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
        RailItemKind.Project => RailProjectPalette.GlyphFor(it.IconName),
        _ => "\uE713",
    };

    private static Brush IconForeground(RailCapsuleItem it, ElementTheme theme)
    {
        if (it.Kind == RailItemKind.Project && RailProjectPalette.RgbFor(it.ColorKey, dark: Theme.Resolve(theme) == ElementTheme.Dark) is { } rgb)
            return new SolidColorBrush(global::Windows.UI.Color.FromArgb(255, rgb.R, rgb.G, rgb.B));
        return Theme.Brush(it.Kind is RailItemKind.Broadcast or RailItemKind.Inbox or RailItemKind.NewChat or RailItemKind.Agents or RailItemKind.Settings ? NativeLook.TextPrimary : NativeLook.TextSecondary, theme);
    }

    private Button Cell(RailCapsuleItem it, ElementTheme theme)
    {
        var g = new Grid { Width = RailItemsModel.CellSize, Height = RailItemsModel.CellSize };
        var fill = new Border { CornerRadius = new CornerRadius(8), Background = Theme.Transparent };
        g.Children.Add(fill);
        g.Children.Add(new TextBlock
        {
            Text = Glyph(it),
            FontFamily = new FontFamily(IconFont),
            FontSize = 15,
            HorizontalAlignment = HorizontalAlignment.Center,
            VerticalAlignment = VerticalAlignment.Center,
            Foreground = IconForeground(it, theme),
        });
        if (it.BadgeText is { } badgeText)
        {
            var badge = new Border
            {
                MinWidth = 14,
                Height = 14,
                CornerRadius = new CornerRadius(7),
                Padding = new Thickness(3, 0, 3, 0),
                Background = Theme.Brush(NativeLook.Accent, theme),
                HorizontalAlignment = HorizontalAlignment.Right,
                VerticalAlignment = VerticalAlignment.Top,
                Margin = new Thickness(0, -1, -3, 0),
                Child = new TextBlock
                {
                    Text = badgeText,
                    FontSize = 9,
                    FontWeight = Microsoft.UI.Text.FontWeights.Bold,
                    Foreground = new SolidColorBrush(global::Windows.UI.Color.FromArgb(255, 255, 255, 255)),
                    HorizontalAlignment = HorizontalAlignment.Center,
                    VerticalAlignment = VerticalAlignment.Center,
                },
            };
            AutomationProperties.SetAutomationId(badge, "rail-badge");
            AutomationProperties.SetName(badge, $"{it.Badge} need you");
            g.Children.Add(badge);
        }
        if (it.RunningDot)
        {
            // 6x6 green running dot with a 1.5 epx surface-colored cutout ring (Mac RailPills.swift:128-135).
            g.Children.Add(new Microsoft.UI.Xaml.Shapes.Ellipse
            {
                Width = RailItems.RunningDotSize + 3,
                Height = RailItems.RunningDotSize + 3,
                Fill = Theme.Brush(NativeLook.Success, theme),
                Stroke = Theme.Brush(NativeLook.SolidBackgroundBase, theme),
                StrokeThickness = 1.5,
                HorizontalAlignment = HorizontalAlignment.Right,
                VerticalAlignment = VerticalAlignment.Top,
                Margin = new Thickness(0, 1.5, 1.5, 0),
            });
        }
        if (it.Kind == RailItemKind.Settings && RailStatus.SettingsDotVisible(store.Connection))
        {
            var dot = new Microsoft.UI.Xaml.Shapes.Ellipse
            {
                Width = RailStatus.DisconnectedDotSize,
                Height = RailStatus.DisconnectedDotSize,
                Fill = Theme.Brush(NativeLook.Critical, theme),
                HorizontalAlignment = HorizontalAlignment.Center,
                VerticalAlignment = VerticalAlignment.Bottom,
                Margin = new Thickness(0, 0, 0, 1),
            };
            var state = store.Connection.ToString().ToLowerInvariant();
            AutomationProperties.SetAutomationId(dot, "rail-disconnected-dot");
            AutomationProperties.SetName(dot, $"engine: {state}");
            g.Children.Add(dot);
        }
        var b = new Button
        {
            Content = g,
            Width = RailItemsModel.CellSize,
            Height = RailItemsModel.CellSize,
            Padding = new Thickness(0),
            Tag = it.Id,
            Background = Theme.Transparent,
            BorderThickness = new Thickness(0),
            CornerRadius = new CornerRadius(8),
            UseSystemFocusVisuals = false,
            IsTabStop = false,
        };
        AutomationProperties.SetAutomationId(b, "rail-item-" + it.Id);
        AutomationProperties.SetName(b, it.Tooltip);
        b.Click += (_, _) => OnCellClick(it.Id);
        if (it.Kind == RailItemKind.Settings)
        {
            b.RightTapped += (_, e) =>
            {
                e.Handled = true;
                Apply(machine.Close());
                var r = RectOf(b) ?? ScreenRect;
                var at = RailGeometry.MenuAnchor(Dock, Rr(r));
                SettingsMenuRequested?.Invoke(new System.Drawing.Point((int)Math.Round(at.X), (int)Math.Round(at.Y)));
            };
        }
        cells[it.Id] = (b, fill);
        return b;
    }

    /// <summary>The hovered cell (or the one whose popover/panel is open) is the ink at 11 % over the capsule colour.</summary>
    private void ApplyHighlights()
    {
        var theme = root.ActualTheme;
        var baseColor = Theme.ColorOf(NativeLook.SolidBackgroundBase, theme);
        var ink = Theme.ColorOf(NativeLook.TextPrimary, theme);
        var (r, g, b) = RailItems.HighlightFill((baseColor.R, baseColor.G, baseColor.B), (ink.R, ink.G, ink.B));
        foreach (var (id, c) in cells)
        {
            bool on = id == hoveredId || id == machine.OwnerId || id == activeItemId;
            c.Fill.Background = on ? new SolidColorBrush(global::Windows.UI.Color.FromArgb(255, r, g, b)) : Theme.Transparent;
        }
    }

    public void Layout()
    {
        double scale = Scale;
        bool h = Dock.IsHorizontal();
        double wEpx, hEpx;
        if (collapsed)
        {
            var win = RailGeometry.CollapsedWindowSize(CollapsedShape, Dock);
            wEpx = win.Width;
            hEpx = win.Height;
        }
        else
        {
            double len = model.CapsuleHeight, thick = RailItemsModel.Width;
            wEpx = h ? len : thick;
            hEpx = h ? thick : len;
        }
        var wa = RailDisplays.WorkAreaFor(Display);
        int w = Math.Min(wa.Width, Math.Max(1, (int)Math.Round(wEpx * scale)));
        int ht = Math.Min(wa.Height, Math.Max(1, (int)Math.Round(hEpx * scale)));
        if (collapsed && CollapsedShape == RailCollapsedShape.Dot) w = ht = RailSurface.DotPx(scale).Window;
        var frame = RailGeometry.WindowFrame(new RailRect(wa.X, wa.Y, wa.Width, wa.Height), Dock, new RailSize(w, ht));
        int x = (int)Math.Floor(frame.X), y = (int)Math.Floor(frame.Y);
        Place(new RectInt32(x, y, w, ht));
        bool dotDrawn = UpdateDot(x, y, scale);
        ApplyShape(w, ht, scale, dotDrawn);
    }

    private bool UpdateDot(int x, int y, double scale)
    {
        if (!collapsed || CollapsedShape != RailCollapsedShape.Dot || suspended)
        {
            dotWindow?.Hide();
            return false;
        }
        dotWindow ??= new RailDotWindow(ExcludedFromCapture);
        var c = Theme.ColorOf(RailGeometry.CollapsedFill(CollapsedShape), root.ActualTheme);
        bool ok = dotWindow.Show(x, y, RailSurface.DotPx(scale), 255, (byte)(c.R * c.A / 255), (byte)(c.G * c.A / 255), (byte)(c.B * c.A / 255));
        if (!ok) Log.Write("rail capsule: the dot window could not be drawn; the regioned circle stays");
        return ok;
    }

    private void ApplyShape(int w, int ht, double scale, bool dotDrawn)
    {
        if (dotDrawn)
        {
            if (!Shape.Empty(Hwnd)) Log.Write($"rail capsule: SetWindowRgn (empty) failed {Win32.LastError()}");
            return;
        }
        var blobs = new List<Shape.Blob>();
        if (collapsed)
        {
            if (CollapsedShape == RailCollapsedShape.Dot)
            {
                var d = RailSurface.DotPx(scale);
                blobs.Add(new Shape.Blob(d.Left, d.Top, d.Left + d.Diameter - 1, d.Top + d.Diameter - 1, 0, Ellipse: true));
            }
            else
            {
                blobs.Add(new Shape.Blob(0, 0, w, ht, (int)Math.Round(Math.Min(w, ht) / 2.0)));
            }
        }
        else
        {
            blobs.Add(new Shape.Blob(0, 0, Math.Max(0, w - 1), Math.Max(0, ht - 1), (int)Math.Round(Radius * scale)));
        }
        if (!Shape.Set(Hwnd, blobs)) Log.Write($"rail capsule: SetWindowRgn failed {Win32.LastError()}");
    }

    private void SetCollapsed(bool c)
    {
        quietTimer?.Stop();
        quietTimer = null;
        if (collapsed == c) return;
        collapsed = c;
        if (collapsed)
        {
            hoveredId = null;
            overPopover = false;
            Apply(machine.Close());
            popover?.HideAll();
        }
        Refresh();
    }

    private void ScheduleCollapse(bool afterHover)
    {
        if (collapsed || machine.IsPopoverOpen) return;
        var delay = RailCollapse.CollapseDelay(Presence, IsQuiet, hovering, afterHover);
        if (delay is not { } d)
        {
            quietTimer?.Stop();
            quietTimer = null;
            return;
        }
        if (quietTimer is not null && !afterHover) return;
        quietTimer?.Stop();
        quietTimer = null;
        if (d <= 0)
        {
            SetCollapsed(true);
            return;
        }
        var t = DispatcherQueue.CreateTimer();
        t.Interval = TimeSpan.FromSeconds(d);
        t.IsRepeating = false;
        t.Tick += (_, _) =>
        {
            if (quietTimer == t && !machine.IsPopoverOpen && !hovering) SetCollapsed(true);
        };
        quietTimer = t;
        t.Start();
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
                left = wr.left + (int)Math.Floor(p.X * s),
                right = wr.left + (int)Math.Ceiling((p.X + e.ActualWidth) * s),
                top = wr.top + (int)Math.Floor(p.Y * s),
                bottom = wr.top + (int)Math.Ceiling((p.Y + e.ActualHeight) * s),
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
            if (!fg.IsNull && !Win32.IsOurs(fg))
            {
                LastForeign = fg;
                if (!Win32.IsShellChrome(fg)) LastUserApp = fg;
            }
        }
        var c = Win32.Cursor();
        var wr = ScreenRect;
        var now = clock.Elapsed;
        bool inside = Win32.Contains(Win32.Inflate(wr, 2), c);
        bool inPopover = !collapsed && popover is { IsShown: true } p && Win32.Contains(p.ScreenRect, c);
        bool holds = Win32.Contains(Win32.Inflate(wr, 4), c);
        if (!holds && !collapsed && popover is { IsShown: true } q && machine.IsPopoverOpen)
            holds = RailPopoverGeometry.Contains(RailPopoverGeometry.HoldBridge(Dock, Rr(wr), Rr(q.ScreenRect)), c.X, c.Y);

        bool activeHover = inside || inPopover || holds;
        if (activeHover != hovering)
        {
            hovering = activeHover;
            if (hovering)
            {
                quietTimer?.Stop();
                quietTimer = null;
                if (collapsed) SetCollapsed(false);
            }
            else
            {
                ScheduleCollapse(afterHover: true);
            }
        }

        // Toggle WS_EX_TRANSPARENT off only while cursor is over the capsule (or collapsed sliver/dot).
        bool wantTransparent = !inside;
        if (wantTransparent != transparentNow)
        {
            var ex = Win32.ExStyle(Hwnd);
            ex = wantTransparent ? ex | WINDOW_EX_STYLE.WS_EX_TRANSPARENT : ex & ~WINDOW_EX_STYLE.WS_EX_TRANSPARENT;
            Win32.SetExStyle(Hwnd, ex);
            transparentNow = wantTransparent;
        }

        if (!collapsed)
        {
            var id = Win32.Contains(wr, c) ? ItemAt(c) : null;
            if (id != hoveredId)
            {
                hoveredId = id;
                Apply(machine.HoverItem(id, id is not null && model.Item(id)?.HasPopover == true, now));
            }
            if (inPopover != overPopover)
            {
                overPopover = inPopover;
                Apply(machine.HoverPopover(inPopover, now));
            }
            Apply(machine.Tick(now, holds));
        }

        Polled?.Invoke();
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
                popover?.HideAll();
                if (!hovering) ScheduleCollapse(afterHover: true);
                break;
        }
        ApplyHighlights();
    }

    private void Present(bool tooltip)
    {
        if (collapsed || suspended) return;
        if (machine.OwnerId is not { } id || model.Item(id) is not { } item || !cells.TryGetValue(id, out var cell) || RectOf(cell.Cell) is not { } rect) return;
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
        Apply(machine.Close());
        if (cells.TryGetValue(id, out var c) && RectOf(c.Cell) is { } r) ItemClicked?.Invoke(id, r);
    }

    /// <summary>The last foreground window that is not the companion's (the hand-back target).</summary>
    public HWND LastForeign { get; private set; }

    /// <summary><see cref="LastForeign"/> without the taskbar and shell popups.</summary>
    public HWND LastUserApp { get; private set; }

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

    protected override void OnDpiChanged() => RailDpi.Relayout(Render, Layout);

    protected override void OnCloseRequested() { }

    protected override void OnClosingForGood()
    {
        dotWindow?.Dispose();
        dotWindow = null;
        popover?.CloseForGood();
        popover = null;
    }

    public void Stop()
    {
        poll.Stop();
        quietTimer?.Stop();
        quietTimer = null;
        deferredBack?.Stop();
        deferredBack = null;
        unfollowTheme();
        if (SystemEffects.Current is { } fx && onEffectsChanged is not null) fx.Changed -= onEffectsChanged;
        store.PropertyChanged -= OnStoreChanged;
        dotWindow?.Dispose();
        dotWindow = null;
        popover?.CloseForGood();
        popover = null;
    }
}
