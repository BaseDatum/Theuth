using System.Globalization;
using Microsoft.UI.Dispatching;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml.Media.Animation;
using Theuth.Companion.Core;
using Theuth.Companion.Interop;
using Windows.Graphics;
using Windows.Win32.UI.WindowsAndMessaging;

namespace Theuth.Companion.Ui;

/// <summary>
/// Lane 1 — Fluent parity for the Mac's <c>RailPopoverPanel</c>:
/// <list type="bullet">
///   <item>Interactive section popovers (Active · Pinned · Projects): DWM-rounded (<see cref="Shape.RoundCorners"/>)
///   <c>WS_EX_NOACTIVATE</c> window with <see cref="BackdropKind.MicaBase"/> (Mica/DesktopAcrylic, <c>IsInputActive=true</c>),
///   <see cref="Theme.Follow"/>, <see cref="RailProjectPalette"/> mineral project tints + per-icon Segoe Fluent glyphs,
///   <see cref="NativeLook.SubtleFillSecondary"/> row hover, expandable running subagents, and a pulsing running dot
///   respecting <see cref="SystemEffects.AnimationsOn"/>.</item>
///   <item>Click-through tooltips: hosted on a dedicated <c>WS_EX_NOACTIVATE | WS_EX_LAYERED | WS_EX_TRANSPARENT</c>
///   <see cref="RailTooltipWindow"/> so mouse events always pass straight through to windows underneath.</item>
/// </list>
/// UIA: <c>rail-popover</c>, <c>rail-popover-row-&lt;session&gt;</c>, <c>rail-popover-new-chat</c>, <c>rail-popover-show-all</c>.
/// </summary>
internal sealed class RailPopoverWindow : ToolWindow, IRailShowHost
{
    private const string IconFont = "Segoe Fluent Icons, Segoe MDL2 Assets";

    private readonly Grid root;
    private readonly RailShowGate gate = new();
    private readonly HashSet<string> expanded = new();
    private readonly List<Storyboard> pulses = new();
    private readonly Action unfollowTheme;
    private readonly Action? onEffectsChanged;
    private string? material;
    private RailTooltipWindow? tooltipWindow;
    private RectInt32 pending;
    private Action? redraw;
    private FrameworkElement? fitCard;
    private RectInt32 lastPlaced;
    private bool showingSection;

    public RailPopoverWindow()
        : base("theuth rail popover", WINDOW_EX_STYLE.WS_EX_NOACTIVATE, excludeFromCapture: !Flags.Shareable)
    {
        root = new Grid { Background = Theme.Transparent };
        AutomationProperties.SetAutomationId(root, "rail-popover");
        AutomationProperties.SetName(root, "theuth rail popover");
        FlatButtons.Apply(root.Resources);
        Content = root;
        Shape.RoundCorners(Hwnd);
        ApplyEffects(initial: true);
        unfollowTheme = Theme.Follow(root, OnThemeChanged);
        if (SystemEffects.Current is { } fx)
        {
            onEffectsChanged = () => ApplyEffects(initial: false);
            fx.Changed += onEffectsChanged;
        }
    }

    /// <summary>A row was chosen (a chat or a running subagent): its session id.</summary>
    public event Action<string>? SessionChosen;

    /// <summary>The header "+" of a project: the project's name.</summary>
    public event Action<string>? NewChatRequested;

    /// <summary>"Show all N in theuth": <see cref="RailPopoverSection.ShowAllUrl"/>.</summary>
    public event Action<Uri>? ShowAllRequested;

    void IRailShowHost.ExcludeFromCapture() { }

    public void Place() => Place(pending);

    public void ShowTooltip(string text, RailDock dock, RailRect rail, RailRect anchor, double scale)
    {
        StopPulses();
        showingSection = false;
        redraw = null;
        base.HideWindow();
        tooltipWindow ??= new RailTooltipWindow(ExcludedFromCapture);
        tooltipWindow.ShowTooltip(text, dock, rail, anchor, scale);
    }

    public void ShowSection(RailPopoverSection section, RailDock dock, RailRect rail, RailRect anchor, double scale)
    {
        tooltipWindow?.HideWindow();
        showingSection = true;
        redraw = () => Present(Section(section), dock, rail, anchor, scale);
        redraw();
    }

    public void HideAll()
    {
        StopPulses();
        showingSection = false;
        redraw = null;
        fitCard = null;
        tooltipWindow?.HideWindow();
        base.HideWindow();
    }

    private void OnThemeChanged()
    {
        var theme = root.ActualTheme;
        FrameworkBackdrop.ImmersiveDark(Hwnd, theme);
        if (showingSection) redraw?.Invoke();
    }

    private void ApplyEffects(bool initial)
    {
        bool animations = SystemEffects.AnimationsOn;
        var theme = root.ActualTheme;
        FrameworkBackdrop.ImmersiveDark(Hwnd, theme);
        if (material is null && !Environment.GetCommandLineArgs().Contains("--panel-opaque"))
            material = FrameworkBackdrop.Apply(this, "rail-popover");
        SystemEffects.ApplyTransitions(Hwnd, animations);
        if (!initial && showingSection) redraw?.Invoke();
    }

    protected override void OnDpiChanged()
    {
        if (showingSection) redraw?.Invoke();
    }

    private void StopPulses()
    {
        foreach (var sb in pulses)
        {
            try { sb.Stop(); }
            catch (Exception) { }
        }
        pulses.Clear();
    }

    private void Present(FrameworkElement card, RailDock dock, RailRect rail, RailRect anchor, double scale)
    {
        // In the tree BEFORE the first Measure: buttons only get their template (their padding) once they are live, and a measure
        // taken before that is too short (the footer was cut off in the first shots).
        root.Children.Clear();
        root.Children.Add(card);
        fitCard = card;
        Fit(card, dock, rail, anchor, scale);
        DispatcherQueue.TryEnqueue(DispatcherQueuePriority.Low, () => { if (fitCard == card && showingSection) Fit(card, dock, rail, anchor, scale); });
    }

    private void Fit(FrameworkElement card, RailDock dock, RailRect rail, RailRect anchor, double scale)
    {
        double s = Scale > 0 ? Scale : scale;
        card.Width = double.NaN;
        card.Height = double.NaN;
        card.Measure(new global::Windows.Foundation.Size(RailPopoverGeometry.Width, double.PositiveInfinity));
        var d = card.DesiredSize;
        double wEpx = RailPopoverGeometry.Width;
        double hEpx = Math.Min(RailPopoverGeometry.MaxHeight, Math.Max(64, Math.Ceiling(d.Height)));
        card.Width = wEpx;
        card.Height = hEpx;
        var wa = RailDisplays.WorkAreaAt((int)Math.Round(anchor.X + anchor.Width / 2), (int)Math.Round(anchor.Y + anchor.Height / 2));
        var size = new RailSize((int)Math.Ceiling(wEpx * s), (int)Math.Ceiling(hEpx * s));
        var f = RailPopoverGeometry.Frame(dock, rail, anchor, size, false, new RailRect(wa.X, wa.Y, wa.Width, wa.Height));
        pending = new RectInt32((int)Math.Round(f.X), (int)Math.Round(f.Y), (int)size.Width, (int)size.Height);
        if (IsShown && pending.Equals(lastPlaced)) return;
        lastPlaced = pending;
        gate.Show(this);
    }

    // ---- content ----

    private static FontFamily Icons => new(IconFont);

    private FrameworkElement Card(UIElement child)
    {
        var theme = root.ActualTheme;
        FrameworkBackdrop.ImmersiveDark(Hwnd, theme);
        return new Border
        {
            Background = SystemBackdrop is null ? Theme.Brush(NativeLook.SolidBackgroundBase, theme) : Theme.Transparent,
            Child = child,
        };
    }

    private TextBlock T(string text, double size, string brush, bool semibold = false) => new()
    {
        Text = text,
        FontSize = size,
        Foreground = Theme.Brush(brush, root.ActualTheme),
        VerticalAlignment = VerticalAlignment.Center,
        FontWeight = semibold ? Microsoft.UI.Text.FontWeights.SemiBold : Microsoft.UI.Text.FontWeights.Normal,
        TextTrimming = TextTrimming.CharacterEllipsis,
        TextWrapping = TextWrapping.NoWrap,
    };

    private static Brush HeaderIconBrush(RailPopoverSection s, ElementTheme theme)
    {
        if (s.Kind == RailItemKind.Project && RailProjectPalette.RgbFor(s.ColorKey, dark: Theme.Resolve(theme) == ElementTheme.Dark) is { } rgb)
            return new SolidColorBrush(global::Windows.UI.Color.FromArgb(255, rgb.R, rgb.G, rgb.B));
        return Theme.Brush(NativeLook.TextSecondary, theme);
    }

    private static string HeaderGlyph(RailPopoverSection s) => s.Kind switch
    {
        RailItemKind.Active => "\uE945",
        RailItemKind.Pinned => "\uE718",
        RailItemKind.Project => RailProjectPalette.GlyphFor(s.IconName),
        _ => "\uE8B7",
    };

    private FrameworkElement Section(RailPopoverSection s)
    {
        StopPulses();
        var theme = root.ActualTheme;
        var col = new StackPanel { Orientation = Orientation.Vertical };
        var head = new Grid { Margin = new Thickness(12, 8, 8, 8) };
        head.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
        head.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
        head.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
        var title = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 7 };
        title.Children.Add(new TextBlock
        {
            Text = HeaderGlyph(s),
            FontFamily = Icons,
            FontSize = 14,
            Foreground = HeaderIconBrush(s, theme),
            VerticalAlignment = VerticalAlignment.Center,
        });
        title.Children.Add(T(s.Title, 13, NativeLook.TextPrimary, semibold: true));
        title.Children.Add(T(s.TotalCount.ToString(CultureInfo.InvariantCulture), 11.5, NativeLook.TextTertiary));
        head.Children.Add(title);
        if (s.Project is { } project)
        {
            var plus = new Button
            {
                Content = new TextBlock { Text = "\uE710", FontFamily = Icons, FontSize = 13, Foreground = Theme.Brush(NativeLook.TextSecondary, theme) },
                Width = 26,
                Height = 26,
                Padding = new Thickness(0),
                Background = Theme.Transparent,
                CornerRadius = new CornerRadius(6),
            };
            AutomationProperties.SetAutomationId(plus, "rail-popover-new-chat");
            AutomationProperties.SetName(plus, $"New chat in {project}");
            plus.Click += (_, _) => NewChatRequested?.Invoke(project);
            Grid.SetColumn(plus, 2);
            head.Children.Add(plus);
        }
        col.Children.Add(head);
        col.Children.Add(new Border { Height = 1, Background = Theme.Brush(NativeLook.Divider, theme) });
        if (s.Rows.Count == 0)
        {
            var empty = T(s.EmptyText, 12, NativeLook.TextTertiary);
            empty.Margin = new Thickness(12);
            col.Children.Add(empty);
        }
        else
        {
            var rows = new StackPanel { Orientation = Orientation.Vertical, Spacing = 1, Margin = new Thickness(5) };
            foreach (var r in s.Rows) rows.Children.Add(Row(r));
            col.Children.Add(new ScrollViewer { Content = rows, MaxHeight = 310, VerticalScrollBarVisibility = ScrollBarVisibility.Hidden, HorizontalScrollMode = ScrollMode.Disabled });
        }
        if (s.FooterText is { } footer)
        {
            col.Children.Add(new Border { Height = 1, Background = Theme.Brush(NativeLook.Divider, theme) });
            var b = new Button
            {
                Content = T(footer, 11.5, NativeLook.TextSecondary),
                HorizontalAlignment = HorizontalAlignment.Stretch,
                HorizontalContentAlignment = HorizontalAlignment.Left,
                Padding = new Thickness(11, 7, 11, 7),
                Background = Theme.Transparent,
                CornerRadius = new CornerRadius(0, 0, 11, 11),
            };
            AutomationProperties.SetAutomationId(b, "rail-popover-show-all");
            AutomationProperties.SetName(b, footer);
            b.Click += (_, _) => ShowAllRequested?.Invoke(s.ShowAllUrl);
            col.Children.Add(b);
        }
        return Card(col);
    }

    private static global::Windows.UI.Color NeedsYouDotColor(ElementTheme theme)
    {
        var a = Theme.Accent();
        var (r, g, b) = NeedsYouDot.Color((a.R, a.G, a.B), dark: Theme.Resolve(theme) == ElementTheme.Dark);
        return global::Windows.UI.Color.FromArgb(255, r, g, b);
    }

    private FrameworkElement Dot(RailRowStatus status, ElementTheme theme)
    {
        if (status == RailRowStatus.Running)
        {
            var dot = new Microsoft.UI.Xaml.Shapes.Ellipse { Width = 7, Height = 7, Fill = Theme.Brush(NativeLook.Success, theme) };
            if (SystemEffects.AnimationsOn)
            {
                var anim = new DoubleAnimation
                {
                    From = 1.0,
                    To = 0.35,
                    Duration = new Duration(TimeSpan.FromMilliseconds(900)),
                    AutoReverse = true,
                    RepeatBehavior = RepeatBehavior.Forever,
                    EasingFunction = new SineEase { EasingMode = EasingMode.EaseInOut },
                };
                var sb = new Storyboard();
                Storyboard.SetTarget(anim, dot);
                Storyboard.SetTargetProperty(anim, "Opacity");
                sb.Children.Add(anim);
                pulses.Add(sb);
                dot.Loaded += (_, _) => { try { sb.Begin(); } catch (Exception) { } };
            }
            return dot;
        }
        return status switch
        {
            RailRowStatus.NeedsYou => new Microsoft.UI.Xaml.Shapes.Ellipse { Width = 7, Height = 7, Fill = new SolidColorBrush(NeedsYouDotColor(theme)) },
            RailRowStatus.Idle => new Microsoft.UI.Xaml.Shapes.Ellipse { Width = 7, Height = 7, Stroke = Theme.Brush(NativeLook.TextSecondary, theme), StrokeThickness = 1.5 },
            _ => new Microsoft.UI.Xaml.Shapes.Ellipse { Width = 7, Height = 7, Fill = Theme.Brush(NativeLook.TextTertiary, theme) },
        };
    }

    private FrameworkElement Row(RailChatRow r)
    {
        var theme = root.ActualTheme;
        var host = new StackPanel { Orientation = Orientation.Vertical, Spacing = 2 };
        var line = new Grid { Padding = new Thickness(7, 5, 7, 5), CornerRadius = new CornerRadius(6), Background = Theme.Transparent };
        line.PointerEntered += (_, _) => line.Background = Theme.Brush(NativeLook.SubtleFillSecondary, root.ActualTheme);
        line.PointerExited += (_, _) => line.Background = Theme.Transparent;
        line.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
        line.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
        line.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
        var main = new Button { HorizontalAlignment = HorizontalAlignment.Stretch, HorizontalContentAlignment = HorizontalAlignment.Left, Padding = new Thickness(0), Background = Theme.Transparent };
        var inner = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 6 };
        if (r.Pinned) inner.Children.Add(new TextBlock { Text = "\uE718", FontFamily = Icons, FontSize = 11, Foreground = Theme.Brush(NativeLook.TextTertiary, theme), VerticalAlignment = VerticalAlignment.Center });
        var dot = Dot(r.Status, theme);
        dot.VerticalAlignment = VerticalAlignment.Center;
        inner.Children.Add(dot);
        var title = T(r.Title, 12.5, NativeLook.TextPrimary);
        title.MaxWidth = 150;
        inner.Children.Add(title);
        main.Content = inner;
        AutomationProperties.SetAutomationId(main, "rail-popover-row-" + r.Id);
        AutomationProperties.SetName(main, r.Title);
        main.Click += (_, _) => SessionChosen?.Invoke(r.Id);
        line.Children.Add(main);
        if (r.RunningSubagentCount > 0)
        {
            bool open = expanded.Contains(r.Id);
            var chipRow = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 2 };
            chipRow.Children.Add(new TextBlock { Text = "\uE7C5", FontFamily = Icons, FontSize = 11, Foreground = Theme.Brush(NativeLook.Success, theme) });
            chipRow.Children.Add(T(r.RunningSubagentCount.ToString(CultureInfo.InvariantCulture), 10.5, NativeLook.Success));
            if (r.RunningSubagents.Count > 0) chipRow.Children.Add(new TextBlock { Text = open ? "\uE70D" : "\uE76C", FontFamily = Icons, FontSize = 9, Foreground = Theme.Brush(NativeLook.Success, theme), VerticalAlignment = VerticalAlignment.Center });
            var chip = new Button { Content = chipRow, Padding = new Thickness(4, 2, 4, 2), Margin = new Thickness(4, 0, 4, 0), CornerRadius = new CornerRadius(4), Background = Theme.Brush(NativeLook.SubtleFillSecondary, theme) };
            AutomationProperties.SetName(chip, $"{r.RunningSubagentCount} running subagent{(r.RunningSubagentCount == 1 ? "" : "s")}");
            chip.Click += (_, _) =>
            {
                if (!expanded.Remove(r.Id)) expanded.Add(r.Id);
                redraw?.Invoke();
            };
            Grid.SetColumn(chip, 1);
            line.Children.Add(chip);
        }
        if (r.Age.Length > 0)
        {
            var age = T(r.Age, 10.5, NativeLook.TextTertiary);
            Grid.SetColumn(age, 2);
            line.Children.Add(age);
        }
        host.Children.Add(line);
        if (expanded.Contains(r.Id))
        {
            foreach (var sub in r.RunningSubagents)
            {
                var sb = new Button
                {
                    HorizontalAlignment = HorizontalAlignment.Stretch,
                    HorizontalContentAlignment = HorizontalAlignment.Left,
                    Padding = new Thickness(22, 4, 8, 4),
                    CornerRadius = new CornerRadius(6),
                    Background = Theme.Transparent,
                };
                sb.PointerEntered += (_, _) => sb.Background = Theme.Brush(NativeLook.SubtleFillSecondary, root.ActualTheme);
                sb.PointerExited += (_, _) => sb.Background = Theme.Transparent;
                var sp = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 6 };
                sp.Children.Add(Dot(RailRowStatus.Running, theme));
                sp.Children.Add(T(sub.Name, 11.5, NativeLook.TextSecondary));
                sb.Content = sp;
                sb.Click += (_, _) => SessionChosen?.Invoke(sub.Id);
                host.Children.Add(sb);
            }
        }
        return host;
    }

    protected override void OnCloseRequested() { }

    protected override void OnClosingForGood()
    {
        StopPulses();
        unfollowTheme();
        if (SystemEffects.Current is { } fx && onEffectsChanged is not null) fx.Changed -= onEffectsChanged;
        try { SystemBackdrop = null; } catch (Exception) { }
        material = null;
        tooltipWindow?.CloseForGood();
        tooltipWindow = null;
    }

    /// <summary>Dedicated click-through (<c>WS_EX_LAYERED | WS_EX_TRANSPARENT</c>) tooltip surface so the interactive section popover stays DWM-rounded with Mica/Acrylic.</summary>
    private sealed class RailTooltipWindow : ToolWindow, IRailShowHost
    {
        private readonly Grid root;
        private readonly RailShowGate gate = new();
        private readonly Action unfollowTheme;
        private RectInt32 pending;
        private int pendingRadius;
        private RectInt32 lastPlaced;
        private string? lastText;
        private RailDock lastDock;
        private RailRect lastRail;
        private RailRect lastAnchor;
        private double lastScale;

        public RailTooltipWindow(bool excludeFromCapture)
            : base("theuth rail tooltip", WINDOW_EX_STYLE.WS_EX_NOACTIVATE | WINDOW_EX_STYLE.WS_EX_LAYERED | WINDOW_EX_STYLE.WS_EX_TRANSPARENT, excludeFromCapture)
        {
            UseChrome(RailWindowChrome.Rail);
            root = new Grid { Background = Theme.Transparent };
            AutomationProperties.SetAutomationId(root, "rail-tooltip");
            AutomationProperties.SetName(root, "theuth rail tooltip");
            Content = root;
            SystemEffects.ApplyTransitions(Hwnd, SystemEffects.AnimationsOn);
            unfollowTheme = Theme.Follow(root, () => { if (IsShown && lastText is not null) ShowTooltip(lastText, lastDock, lastRail, lastAnchor, lastScale); });
        }

        void IRailShowHost.ExcludeFromCapture() { }

        public void Place()
        {
            Place(pending);
            if (!Shape.Set(Hwnd, new List<Shape.Blob> { new(0, 0, Math.Max(0, pending.Width - 1), Math.Max(0, pending.Height - 1), pendingRadius) }))
                Log.Write($"rail tooltip: SetWindowRgn failed {Win32.LastError()}");
        }

        public void ShowTooltip(string text, RailDock dock, RailRect rail, RailRect anchor, double scale)
        {
            lastText = text;
            lastDock = dock;
            lastRail = rail;
            lastAnchor = anchor;
            lastScale = scale;
            double s = Scale > 0 ? Scale : scale;
            double bleed = RailSurface.BleedAt(s);
            var theme = root.ActualTheme;
            var label = new TextBlock
            {
                Text = text,
                FontSize = 11.5,
                FontWeight = Microsoft.UI.Text.FontWeights.Medium,
                TextWrapping = TextWrapping.NoWrap,
                TextTrimming = TextTrimming.CharacterEllipsis,
                Margin = new Thickness(9, 5, 9, 5),
                Foreground = Theme.Brush(NativeLook.TextPrimary, theme),
            };
            var card = new Border
            {
                CornerRadius = new CornerRadius(7 + bleed),
                Margin = new Thickness(-bleed),
                Background = Theme.Brush(NativeLook.SolidBackgroundBase, theme),
                BorderBrush = Theme.Brush(NativeLook.CardStroke, theme),
                BorderThickness = new Thickness(1 + bleed),
                BackgroundSizing = BackgroundSizing.OuterBorderEdge,
                Child = label,
            };
            root.Children.Clear();
            root.Children.Add(card);
            label.Measure(new global::Windows.Foundation.Size(260, double.PositiveInfinity));
            double wEpx = Math.Min(260, Math.Max(44, Math.Ceiling(label.DesiredSize.Width + 2)));
            double hEpx = Math.Max(24, Math.Ceiling(label.DesiredSize.Height + 2));
            card.Width = wEpx + 2 * bleed;
            card.Height = hEpx + 2 * bleed;
            var wa = RailDisplays.WorkAreaAt((int)Math.Round(anchor.X + anchor.Width / 2), (int)Math.Round(anchor.Y + anchor.Height / 2));
            var size = new RailSize((int)Math.Ceiling(wEpx * s), (int)Math.Ceiling(hEpx * s));
            var f = RailPopoverGeometry.Frame(dock, rail, anchor, size, true, new RailRect(wa.X, wa.Y, wa.Width, wa.Height));
            pending = new RectInt32((int)Math.Round(f.X), (int)Math.Round(f.Y), (int)size.Width, (int)size.Height);
            pendingRadius = (int)Math.Round(7 * s);
            if (IsShown && pending.Equals(lastPlaced)) return;
            lastPlaced = pending;
            gate.Show(this);
        }

        protected override void OnDpiChanged()
        {
            if (IsShown && lastText is not null) ShowTooltip(lastText, lastDock, lastRail, lastAnchor, Scale);
        }

        protected override void OnCloseRequested() { }

        protected override void OnClosingForGood() => unfollowTheme();
    }
}
