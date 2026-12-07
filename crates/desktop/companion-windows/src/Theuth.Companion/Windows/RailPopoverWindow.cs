using Microsoft.UI.Dispatching;
using Microsoft.UI.Windowing;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media;
using Theuth.Companion.Core;
using Theuth.Companion.Interop;
using Windows.Graphics;
using Windows.Win32.UI.WindowsAndMessaging;

namespace Theuth.Companion.Ui;

/// <summary>
/// 01a24f13-a2b8 stage 1 — the Mac's <c>RailPopoverPanel</c>: a tooltip (one line) or a section popover (280 × ≤ 420 epx: header, ≤ 8 rows with a status
/// dot · title · "N subagents" chip · age, a "+" for a project's new chat, "Show all N in theuth →"). A separate topmost
/// <c>WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW</c> <see cref="ToolWindow"/>, never a XAML Flyout (a Flyout needs an activated host and steals focus), shown only
/// through <see cref="RailShowGate"/> (passive; never <c>Activate</c>). Placement and the hold bridge are <see cref="RailPopoverGeometry"/>; when it closes is
/// <see cref="RailPopoverMachine"/>'s. Solid card with a hairline: a regioned window cannot host Mica/Acrylic (the Mac's glass is a deviation).
/// UIA: <c>rail-popover</c>, <c>rail-popover-row-&lt;session&gt;</c>, <c>rail-popover-new-chat</c>, <c>rail-popover-show-all</c>.
/// </summary>
internal sealed class RailPopoverWindow : ToolWindow, IRailShowHost
{
    private const string IconFont = "Segoe Fluent Icons, Segoe MDL2 Assets";

    private readonly Grid root;
    private readonly RailShowGate gate = new();
    private readonly HashSet<string> expanded = new();
    private RectInt32 pending;
    private int pendingRadius;
    private Action? redraw;

    public RailPopoverWindow()
        : base("theuth rail popover", WINDOW_EX_STYLE.WS_EX_NOACTIVATE | WINDOW_EX_STYLE.WS_EX_LAYERED, excludeFromCapture: !Flags.Shareable)
    {
        root = new Grid { Background = Theme.Transparent };
        AutomationProperties.SetAutomationId(root, "rail-popover");
        AutomationProperties.SetName(root, "theuth rail popover");
        FlatButtons.Apply(root.Resources);
        Content = root;
        SystemEffects.ApplyTransitions(Hwnd, SystemEffects.AnimationsOn);
    }

    /// <summary>A row was chosen (a chat or a running subagent): its session id.</summary>
    public event Action<string>? SessionChosen;

    /// <summary>The header "+" of a project: the project's name.</summary>
    public event Action<string>? NewChatRequested;

    /// <summary>"Show all N in theuth": <see cref="RailPopoverSection.ShowAllUrl"/>.</summary>
    public event Action<Uri>? ShowAllRequested;

    void IRailShowHost.ExcludeFromCapture() { }

    public void Place()
    {
        Place(pending);
        if (!Shape.Set(Hwnd, new List<Shape.Blob> { new(0, 0, pending.Width - 1, pending.Height - 1, pendingRadius) })) Log.Write($"rail popover: SetWindowRgn failed {Win32.LastError()}");
    }

    public void ShowTooltip(string text, RailDock dock, RailRect rail, RailRect anchor, double scale)
    {
        redraw = () => Present(Tooltip(text), tooltip: true, dock, rail, anchor, scale);
        redraw();
    }

    public void ShowSection(RailPopoverSection section, RailDock dock, RailRect rail, RailRect anchor, double scale)
    {
        redraw = () => Present(Section(section), tooltip: false, dock, rail, anchor, scale);
        redraw();
    }

    private FrameworkElement? fitCard;
    private RectInt32 lastPlaced;

    private void Present(FrameworkElement card, bool tooltip, RailDock dock, RailRect rail, RailRect anchor, double scale)
    {
        // In the tree BEFORE the first Measure: buttons only get their template (their padding) once they are live, and a measure
        // taken before that is too short (the footer was cut off in the first shots).
        root.Children.Clear();
        root.Children.Add(card);
        fitCard = card;
        Fit(card, tooltip, dock, rail, anchor, scale);
        DispatcherQueue.TryEnqueue(DispatcherQueuePriority.Low, () => { if (fitCard == card) Fit(card, tooltip, dock, rail, anchor, scale); });
    }

    private void Fit(FrameworkElement card, bool tooltip, RailDock dock, RailRect rail, RailRect anchor, double scale)
    {
        card.Width = double.NaN;
        card.Height = double.NaN;
        card.Measure(new global::Windows.Foundation.Size(tooltip ? 260 : RailPopoverGeometry.Width, double.PositiveInfinity));
        var d = card.DesiredSize;
        double wEpx = tooltip ? Math.Min(260, Math.Max(44, Math.Ceiling(d.Width))) : RailPopoverGeometry.Width;
        double hEpx = tooltip ? Math.Max(24, Math.Ceiling(d.Height)) : Math.Min(RailPopoverGeometry.MaxHeight, Math.Max(64, Math.Ceiling(d.Height)));
        card.Width = wEpx;
        card.Height = hEpx;
        var wa = DisplayArea.Primary.WorkArea;
        var size = new RailSize((int)Math.Ceiling(wEpx * scale), (int)Math.Ceiling(hEpx * scale));
        var f = RailPopoverGeometry.Frame(dock, rail, anchor, size, tooltip, new RailRect(wa.X, wa.Y, wa.Width, wa.Height));
        pending = new RectInt32((int)Math.Round(f.X), (int)Math.Round(f.Y), (int)size.Width, (int)size.Height);
        pendingRadius = (int)Math.Round((tooltip ? 7 : 12) * scale);
        if (IsShown && pending.Equals(lastPlaced)) return;
        lastPlaced = pending;
        gate.Show(this);
    }

    // ---- content ----

    private static FontFamily Icons => new(IconFont);

    private FrameworkElement Card(UIElement child, bool tooltip)
    {
        var theme = root.ActualTheme;
        return new Border
        {
            CornerRadius = new CornerRadius(tooltip ? 7 : 12),
            Background = Theme.Brush(NativeLook.SolidBackgroundBase, theme),
            BorderBrush = Theme.Brush(NativeLook.CardStroke, theme),
            BorderThickness = new Thickness(1),
            Child = child,
        };
    }

    private FrameworkElement Tooltip(string text) => Card(new TextBlock
    {
        Text = text, FontSize = 11.5, FontWeight = Microsoft.UI.Text.FontWeights.Medium, TextWrapping = TextWrapping.NoWrap, TextTrimming = TextTrimming.CharacterEllipsis,
        Margin = new Thickness(9, 5, 9, 5), Foreground = Theme.Brush(NativeLook.TextPrimary, root.ActualTheme),
    }, tooltip: true);

    private TextBlock T(string text, double size, string brush, bool semibold = false) => new()
    {
        Text = text, FontSize = size, Foreground = Theme.Brush(brush, root.ActualTheme), VerticalAlignment = VerticalAlignment.Center,
        FontWeight = semibold ? Microsoft.UI.Text.FontWeights.SemiBold : Microsoft.UI.Text.FontWeights.Normal,
        TextTrimming = TextTrimming.CharacterEllipsis, TextWrapping = TextWrapping.NoWrap,
    };

    private FrameworkElement Section(RailPopoverSection s)
    {
        var theme = root.ActualTheme;
        var col = new StackPanel { Orientation = Orientation.Vertical };
        var head = new Grid { Margin = new Thickness(12, 8, 8, 8) };
        head.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
        head.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
        head.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
        var title = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 7 };
        title.Children.Add(new TextBlock { Text = s.Kind switch { RailItemKind.Active => "\uE945", RailItemKind.Pinned => "\uE718", _ => "\uE8B7" }, FontFamily = Icons, FontSize = 14, Foreground = Theme.Brush(NativeLook.TextSecondary, theme), VerticalAlignment = VerticalAlignment.Center });
        title.Children.Add(T(s.Title, 13, NativeLook.TextPrimary, semibold: true));
        title.Children.Add(T(s.TotalCount.ToString(System.Globalization.CultureInfo.InvariantCulture), 11.5, NativeLook.TextTertiary));
        head.Children.Add(title);
        if (s.Project is { } project)
        {
            var plus = new Button { Content = new TextBlock { Text = "\uE710", FontFamily = Icons, FontSize = 13, Foreground = Theme.Brush(NativeLook.TextSecondary, theme) }, Width = 26, Height = 26, Padding = new Thickness(0), Background = Theme.Transparent };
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
            var b = new Button { Content = T(footer, 11.5, NativeLook.TextSecondary), HorizontalAlignment = HorizontalAlignment.Stretch, HorizontalContentAlignment = HorizontalAlignment.Left, Padding = new Thickness(11, 7, 11, 7), Background = Theme.Transparent };
            AutomationProperties.SetAutomationId(b, "rail-popover-show-all");
            AutomationProperties.SetName(b, footer);
            b.Click += (_, _) => ShowAllRequested?.Invoke(s.ShowAllUrl);
            col.Children.Add(b);
        }
        return Card(col, tooltip: false);
    }

    private static global::Windows.UI.Color NeedsYouDotColor(ElementTheme theme)
    {
        var a = Theme.Accent();
        var (r, g, b) = NeedsYouDot.Color((a.R, a.G, a.B), dark: Theme.Resolve(theme) == ElementTheme.Dark);
        return global::Windows.UI.Color.FromArgb(255, r, g, b);
    }

    private FrameworkElement Dot(RailRowStatus status, ElementTheme theme) => status switch
    {
        RailRowStatus.Running => new Microsoft.UI.Xaml.Shapes.Ellipse { Width = 7, Height = 7, Fill = Theme.Brush(NativeLook.Success, theme) },
        RailRowStatus.NeedsYou => new Microsoft.UI.Xaml.Shapes.Ellipse { Width = 7, Height = 7, Fill = new Microsoft.UI.Xaml.Media.SolidColorBrush(NeedsYouDotColor(theme)) }, // a2b8 s2 fix 4: the Mac's accent is as dark here (#2C06AB) — lightened on dark until it reads (Core NeedsYouDot)
        RailRowStatus.Idle => new Microsoft.UI.Xaml.Shapes.Ellipse { Width = 7, Height = 7, Stroke = Theme.Brush(NativeLook.TextSecondary, theme), StrokeThickness = 1.5 },
        _ => new Microsoft.UI.Xaml.Shapes.Ellipse { Width = 7, Height = 7, Fill = Theme.Brush(NativeLook.TextTertiary, theme) },
    };

    private FrameworkElement Row(RailChatRow r)
    {
        var theme = root.ActualTheme;
        var host = new StackPanel { Orientation = Orientation.Vertical, Spacing = 2 };
        var line = new Grid { Padding = new Thickness(7, 5, 7, 5), CornerRadius = new CornerRadius(6), Background = Theme.Transparent };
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
            chipRow.Children.Add(T(r.RunningSubagentCount.ToString(System.Globalization.CultureInfo.InvariantCulture), 10.5, NativeLook.Success));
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
            foreach (var sub in r.RunningSubagents)
            {
                var sb = new Button { HorizontalAlignment = HorizontalAlignment.Stretch, HorizontalContentAlignment = HorizontalAlignment.Left, Padding = new Thickness(22, 4, 8, 4), Background = Theme.Transparent };
                var sp = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 6 };
                sp.Children.Add(Dot(RailRowStatus.Running, theme));
                sp.Children.Add(T(sub.Name, 11.5, NativeLook.TextSecondary));
                sb.Content = sp;
                sb.Click += (_, _) => SessionChosen?.Invoke(sub.Id);
                host.Children.Add(sb);
            }
        return host;
    }

    protected override void OnCloseRequested() { }
}