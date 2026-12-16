using System.ComponentModel;
using System.Text;
using Microsoft.UI.Dispatching;
using Microsoft.UI.Windowing;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml.Media.Animation;
using Theuth.Companion.Core;
using Theuth.Companion.Interop;
using Theuth.Companion.Rpc;
using Theuth.Companion.Voice;
using Windows.Graphics;
using Windows.Win32;
using Windows.Win32.Foundation;

namespace Theuth.Companion.Ui;

/// <summary>
/// Lane 1 — full Mac <c>PanelChatView</c> parity in Windows Fluent style:
/// Chat / New chat / Broadcast modes inside a 440 × ≤ 560 epx DWM-rounded Mica panel.
/// <list type="bullet">
///   <item>Rich transcript powered by <see cref="TranscriptFilter"/> (last 12 rows): streaming <see cref="MarkdownView"/> +
///   <see cref="PictureCache"/> picture fences, user bubbles with skill/attachment/channel chips and captions, compact tool
///   summaries, 28 structured card kinds with Segoe Fluent icons, info notices, and error banners.</item>
///   <item>Clickable running subagent chips that switch directly to the subagent's live chat.</item>
///   <item>Composer with <c>Point P</c> screen attachment (via <c>PointController</c>), <c>Mic V</c> hold/toggle dictation
///   (via <see cref="RowTalk"/> + spoken "send it"), and <c>Send</c>.</item>
///   <item><see cref="EventFocus"/> (<c>set_event_focus</c>) claim for the viewed chat session, <see cref="RailProjectPalette"/>
///   mineral project tint in header, and live <see cref="OnDpiChanged"/> relayout.</item>
/// </list>
/// UIA: <c>panel-mode</c>, <c>mode-composer</c>, <c>mode-send</c>, <c>mode-point</c>, <c>mode-mic</c>, <c>mode-project</c>,
/// <c>mode-target</c>, <c>mode-close</c>, <c>mode-open</c>, <c>mode-subagents</c>, <c>mode-attachments</c>.
/// </summary>
internal sealed class PanelModeWindow : ToolWindow
{
    public const double PanelWidth = 440;
    public const double MaxHeight = 560;
    private const int MaxShownRows = 12;
    private const string NewChatAttachKey = "__panel_new_chat__";
    private const string IconFont = "Segoe Fluent Icons, Segoe MDL2 Assets";

    private readonly Store store;
    private readonly Func<IReadOnlyList<ProjectStyle>> styles;
    private readonly Func<IReadOnlyList<SessionSummary>> sessions;
    private readonly Func<IReadOnlyList<AgentInfo>> activity;
    private readonly Action<Card?>? onPointRequested;
    private readonly PanelModeState state = new();
    private readonly RowTalk talk;
    private readonly UserControl host;
    private readonly StackPanel root = new();
    private readonly TextBlock icon = new() { FontSize = 14, VerticalAlignment = VerticalAlignment.Center, FontFamily = new FontFamily(IconFont) };
    private readonly Microsoft.UI.Xaml.Shapes.Ellipse statusDot = new() { Width = 7, Height = 7, VerticalAlignment = VerticalAlignment.Center, Margin = new Thickness(0, 0, 6, 0), Visibility = Visibility.Collapsed };
    private readonly TextBlock titleText = new() { FontSize = 13, FontWeight = Microsoft.UI.Text.FontWeights.SemiBold, TextTrimming = TextTrimming.CharacterEllipsis, MaxLines = 1 };
    private readonly TextBlock metaText = new() { FontSize = 11, TextTrimming = TextTrimming.CharacterEllipsis, MaxLines = 1 };
    private readonly ComboBox projectBox = new() { FontSize = 11.5, MinWidth = 120, Margin = new Thickness(6, 0, 0, 0) };
    private readonly ComboBox targetBox = new() { FontSize = 11.5, MinWidth = 150, Margin = new Thickness(6, 0, 0, 0) };
    private readonly Button openBtn = new() { Content = "Open in theuth  Ctrl+O", FontSize = 11, Margin = new Thickness(6, 0, 0, 0), Padding = new Thickness(9, 4, 9, 4) };
    private readonly Button closeBtn = new() { Content = "\uE711", FontFamily = new FontFamily(IconFont), FontSize = 12, Margin = new Thickness(6, 0, 0, 0), Width = 28, Height = 28, Padding = new Thickness(0) };
    private readonly StackPanel transcript = new() { Spacing = 8, Padding = new Thickness(12, 10, 12, 10) };
    private readonly ScrollViewer transcriptScroll;
    private readonly StackPanel subagentStrip = new() { Orientation = Orientation.Horizontal, Spacing = 6, Margin = new Thickness(12, 0, 12, 6), Visibility = Visibility.Collapsed };
    private readonly ScrollViewer subagentScroll;
    private readonly StackPanel attachmentBar = new() { Orientation = Orientation.Horizontal, Spacing = 6, Margin = new Thickness(12, 0, 12, 4), Visibility = Visibility.Collapsed };
    private readonly TextBlock receiptText = new() { FontSize = 13, Margin = new Thickness(14, 16, 14, 16), Visibility = Visibility.Collapsed };
    private readonly Button pointBtn = new() { Height = 32, Padding = new Thickness(8, 0, 7, 0), Margin = new Thickness(0, 0, 6, 0), BorderThickness = new Thickness(1), IsTabStop = false, UseSystemFocusVisuals = false };
    private readonly TextBox input = new() { FontSize = 13, AcceptsReturn = false, VerticalAlignment = VerticalAlignment.Center };
    private readonly Button micBtn = new() { Height = 32, Padding = new Thickness(8, 0, 7, 0), Margin = new Thickness(6, 0, 0, 0), BorderThickness = new Thickness(1), IsTabStop = false, UseSystemFocusVisuals = false };
    private readonly Button sendBtn = new() { Content = "Send", FontSize = 12, Margin = new Thickness(6, 0, 0, 0), Padding = new Thickness(12, 5, 12, 5), Height = 32 };
    private readonly TextBlock errorText = new() { FontSize = 11.5, Margin = new Thickness(12, 0, 12, 4), TextWrapping = TextWrapping.Wrap, Visibility = Visibility.Collapsed };
    private readonly Grid composer = new() { Margin = new Thickness(12, 8, 12, 8) };
    private readonly TextBlock footer = new() { FontSize = 10.5, Margin = new Thickness(12, 0, 12, 8) };
    private readonly Border headerBorder = new() { Padding = new Thickness(12, 9, 12, 9) };
    private readonly DispatcherQueueTimer timer;
    private readonly List<MarkdownView> activeMarkdownViews = new();
    private readonly Action? onEffectsChanged;
    private Storyboard? statusPulse;
    private Action? unfollowTheme; // fix 2
    private HWND previous;
    private bool sending;
    private bool loading;
    private bool chatRunning;
    private bool talkBusy;
    private bool vHeld;
    private int idleTicks;
    private DateTimeOffset recentSendUntil = DateTimeOffset.MinValue;
    private string? error;
    private string? receipt;
    private string? claimedSession;
    private IReadOnlyList<TranscriptEntry> entries = Array.Empty<TranscriptEntry>();
    private bool suppressBoxEvents;

    public PanelModeWindow(
        Store store,
        Func<IReadOnlyList<ProjectStyle>> styles,
        Func<IReadOnlyList<SessionSummary>> sessions,
        Func<IReadOnlyList<AgentInfo>> activity,
        Action<Card?>? onPointRequested = null)
        : base("theuth — Panel", default, excludeFromCapture: !Flags.Shareable)
    {
        this.store = store;
        this.styles = styles;
        this.sessions = sessions;
        this.activity = activity;
        this.onPointRequested = onPointRequested;

        talk = new RowTalk(store, DispatcherQueue);
        talk.LiveText += text =>
        {
            if (!state.IsOpen) return;
            input.Text = text;
            input.SelectionStart = text.Length;
        };
        talk.Finished += OnTalkFinished;

        var titles = new StackPanel { VerticalAlignment = VerticalAlignment.Center };
        var titleRow = new StackPanel { Orientation = Orientation.Horizontal, VerticalAlignment = VerticalAlignment.Center };
        titleRow.Children.Add(statusDot);
        titleRow.Children.Add(titleText);
        titles.Children.Add(titleRow);
        titles.Children.Add(metaText);

        var head = new Grid();
        for (int i = 0; i < 6; i++) head.ColumnDefinitions.Add(new ColumnDefinition { Width = i == 1 ? new GridLength(1, GridUnitType.Star) : GridLength.Auto });
        icon.Margin = new Thickness(0, 0, 8, 0);
        Grid.SetColumn(titles, 1); Grid.SetColumn(projectBox, 2); Grid.SetColumn(targetBox, 3); Grid.SetColumn(openBtn, 4); Grid.SetColumn(closeBtn, 5);
        head.Children.Add(icon); head.Children.Add(titles); head.Children.Add(projectBox); head.Children.Add(targetBox); head.Children.Add(openBtn); head.Children.Add(closeBtn);
        headerBorder.Child = head;

        transcriptScroll = new ScrollViewer { Content = transcript, MaxHeight = 290, VerticalScrollBarVisibility = ScrollBarVisibility.Auto, HorizontalScrollMode = ScrollMode.Disabled };
        subagentScroll = new ScrollViewer
        {
            Content = subagentStrip,
            HorizontalScrollBarVisibility = ScrollBarVisibility.Hidden,
            HorizontalScrollMode = ScrollMode.Auto,
            VerticalScrollBarVisibility = ScrollBarVisibility.Disabled,
            VerticalScrollMode = ScrollMode.Disabled,
            Visibility = Visibility.Collapsed,
        };

        composer.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
        composer.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
        composer.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
        composer.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
        Grid.SetColumn(pointBtn, 0);
        Grid.SetColumn(input, 1);
        Grid.SetColumn(micBtn, 2);
        Grid.SetColumn(sendBtn, 3);
        composer.Children.Add(pointBtn);
        composer.Children.Add(input);
        composer.Children.Add(micBtn);
        composer.Children.Add(sendBtn);

        root.Children.Add(headerBorder);
        root.Children.Add(transcriptScroll);
        root.Children.Add(subagentScroll);
        root.Children.Add(attachmentBar);
        root.Children.Add(receiptText);
        root.Children.Add(composer);
        root.Children.Add(errorText);
        root.Children.Add(footer);

        host = new UserControl { Content = root, IsTabStop = true, UseSystemFocusVisuals = false };
        AutomationProperties.SetAutomationId(host, "panel-mode");
        AutomationProperties.SetName(host, "Panel");
        AutomationProperties.SetAutomationId(input, "mode-composer");
        AutomationProperties.SetAutomationId(sendBtn, "mode-send");
        AutomationProperties.SetName(sendBtn, "Send");
        AutomationProperties.SetAutomationId(pointBtn, "mode-point");
        AutomationProperties.SetName(pointBtn, "Point — attach the screen, key P");
        ToolTipService.SetToolTip(pointBtn, "Point — attach the screen · P");
        AutomationProperties.SetAutomationId(micBtn, "mode-mic");
        AutomationProperties.SetName(micBtn, "Voice dictation, key V");
        ToolTipService.SetToolTip(micBtn, "Talk · V");
        AutomationProperties.SetAutomationId(projectBox, "mode-project");
        AutomationProperties.SetName(projectBox, "Project");
        AutomationProperties.SetAutomationId(targetBox, "mode-target");
        AutomationProperties.SetName(targetBox, "Recipients");
        AutomationProperties.SetAutomationId(closeBtn, "mode-close");
        AutomationProperties.SetName(closeBtn, "Close");
        AutomationProperties.SetAutomationId(openBtn, "mode-open");
        AutomationProperties.SetName(openBtn, "Open in theuth");
        AutomationProperties.SetAutomationId(subagentStrip, "mode-subagents");
        AutomationProperties.SetAutomationId(attachmentBar, "mode-attachments");

        targetBox.Items.Add(BroadcastRules.TargetLabel(BroadcastTarget.Running));
        targetBox.Items.Add(BroadcastRules.TargetLabel(BroadcastTarget.Roots));
        targetBox.SelectedIndex = 0;
        targetBox.SelectionChanged += (_, _) => { if (!suppressBoxEvents) Render(); };
        projectBox.SelectionChanged += (_, _) => { if (!suppressBoxEvents) Render(); }; // fix 3: the placeholder follows the project at once
        input.TextChanged += (_, _) => UpdateSendEnabled();
        input.KeyDown += (_, e) =>
        {
            if (e.Key != global::Windows.System.VirtualKey.Enter) return;
            e.Handled = true;
            Submit();
        };
        pointBtn.Click += (_, _) => RequestPoint();
        micBtn.Click += (_, _) => ToggleTalk();
        sendBtn.Click += (_, _) => Submit();
        closeBtn.Click += (_, _) => Dismiss(returnFocus: true);
        openBtn.Click += (_, _) => OpenChatInTheuth();
        host.PreviewKeyDown += OnPreviewKeyDown;
        host.PreviewKeyUp += OnPreviewKeyUp;

        unfollowTheme = Theme.Follow(host, () =>
        {
            FrameworkBackdrop.ImmersiveDark(Hwnd, host.ActualTheme);
            if (state.IsOpen) Render();
        });
        FrameworkBackdrop.ImmersiveDark(Hwnd, host.ActualTheme);
        Content = host;
        if (!Shape.RoundCorners(Hwnd)) Log.Write("panel mode: DWM rounded corners unavailable (rectangular)");
        if (!Environment.GetCommandLineArgs().Contains("--panel-opaque")) FrameworkBackdrop.Apply(this, "panel");
        SystemEffects.ApplyTransitions(Hwnd, SystemEffects.AnimationsOn);
        if (SystemEffects.Current is { } fx)
        {
            onEffectsChanged = () =>
            {
                SystemEffects.ApplyTransitions(Hwnd, SystemEffects.AnimationsOn);
                if (state.IsOpen) Render();
            };
            fx.Changed += onEffectsChanged;
        }
        store.PropertyChanged += OnStoreChanged;

        Activated += (_, e) =>
        {
            if (e.WindowActivationState == WindowActivationState.Deactivated || !state.IsOpen) return;
            input.Focus(FocusState.Programmatic);
        };
        timer = DispatcherQueue.CreateTimer();
        timer.Interval = TimeSpan.FromSeconds(2);
        timer.IsRepeating = true;
        timer.Tick += (_, _) => _ = TickAsync();
    }

    public bool IsOpen => state.IsOpen;
    public PanelMode Mode => state.Mode;
    public PanelModeKind CurrentModeKind => state.Mode.Kind;
    public HWND Previous => previous;

    private string AttachmentKey => state.Mode.Kind == PanelModeKind.Chat && state.Mode.SessionId is { Length: > 0 } id ? id : NewChatAttachKey;

    /// <summary>Open <paramref name="mode"/> (the same mode again while open closes it, like the Mac's rail items); <paramref name="prev"/> is who gets the foreground back.</summary>
    public void Toggle(PanelMode mode, HWND prev)
    {
        bool wasOpen = state.IsOpen;
        bool opened = mode.Kind switch
        {
            PanelModeKind.Chat => state.OpenChat(mode.SessionId ?? ""),
            PanelModeKind.NewChat => state.OpenNewChat(mode.Project),
            _ => state.OpenBroadcast(),
        };
        if (!opened) { Dismiss(returnFocus: true); return; }
        if (!wasOpen) previous = prev;
        ResetFields();
        ShowNow();
    }

    private void SwitchToChat(string sessionId)
    {
        if (string.IsNullOrEmpty(sessionId)) return;
        state.OpenChat(sessionId);
        ResetFields();
        Render();
        SyncFocus();
        _ = ReloadAsync();
    }

    private void ResetFields()
    {
        if (talk.Busy) talk.Cancel();
        talkBusy = false;
        vHeld = false;
        input.Text = "";
        targetBox.SelectedIndex = 0; // fix 3
        error = null;
        receipt = null;
        entries = Array.Empty<TranscriptEntry>();
        chatRunning = false;
        loading = state.Mode.Kind == PanelModeKind.Chat;
        sending = false;
        idleTicks = 0;
        PopulateProjects();
    }

    private void PopulateProjects()
    {
        suppressBoxEvents = true;
        projectBox.Items.Clear();
        projectBox.Items.Add("No project");
        var known = PanelProjects.Known(sessions(), styles());
        foreach (var p in known) projectBox.Items.Add(p);
        var want = state.Mode.Project;
        int idx = want is null ? 0 : known.ToList().FindIndex(p => string.Equals(p, want, StringComparison.OrdinalIgnoreCase)) + 1;
        if (want is not null && idx == 0) { projectBox.Items.Add(want); idx = projectBox.Items.Count - 1; }
        projectBox.SelectedIndex = Math.Max(0, idx);
        suppressBoxEvents = false;
    }

    private void ShowNow()
    {
        talk.Prewarm();
        Render();
        SyncFocus();
        Relayout();
        bool active = ShowActive();
        host.Focus(FocusState.Programmatic);
        input.Focus(FocusState.Programmatic);
        timer.Start();
        if (state.Mode.Kind == PanelModeKind.Chat) _ = ReloadAsync();
        DispatcherQueue.TryEnqueue(DispatcherQueuePriority.Low, () => { Relayout(); if (state.IsOpen) input.Focus(FocusState.Programmatic); });
        Log.Write($"panel mode open ({state.Mode.Kind}{(state.Mode.Project is { } p ? " project=" + p : "")}) prev={Win32.Describe(previous)} active={(active ? "true" : "false")} foreground={Win32.Describe(PInvoke.GetForegroundWindow())}");
    }

    /// <summary>Hide; with <paramref name="returnFocus"/> the foreground goes back to <see cref="Previous"/> (Esc, close button, a sent broadcast).</summary>
    public void Dismiss(bool returnFocus)
    {
        timer.Stop();
        StopStatusPulse();
        if (talk.Busy) talk.Cancel();
        talkBusy = false;
        vHeld = false;
        ReleaseFocus();
        ClearMarkdownViews();
        bool wasShown = IsShown;
        state.Close();
        if (!wasShown) { previous = default; return; }
        bool wasForeground = IsForeground;
        HideWindow();
        if (returnFocus && wasForeground)
        {
            bool ok = Win32.Foreground(previous);
            Log.Write($"panel mode closed — foreground back to {Win32.Describe(previous)} -> {(ok ? "true" : "false")}; now {Win32.Describe(PInvoke.GetForegroundWindow())}");
        }
        else Log.Write($"panel mode closed (returnFocus={(returnFocus ? "true" : "false")}, wasForeground={(wasForeground ? "true" : "false")})");
        previous = default;
    }

    public void Close(bool returnFocus) { if (state.IsOpen || IsShown) Dismiss(returnFocus); }

    private void SyncFocus()
    {
        if (!state.IsOpen || RailCapsuleFixture.Enabled || state.Mode.Kind != PanelModeKind.Chat || string.IsNullOrEmpty(state.Mode.SessionId))
        {
            ReleaseFocus();
            return;
        }
        var sid = state.Mode.SessionId!;
        if (sid == claimedSession) return;
        claimedSession = sid;
        _ = store.Focus.ClaimAsync("panel-mode", new[] { sid }, "panel-mode");
    }

    private void ReleaseFocus()
    {
        if (claimedSession is null) return;
        claimedSession = null;
        store.Focus.Release("panel-mode");
    }

    protected override void OnActivate(bool active, HWND other)
    {
        if (active || !state.IsOpen) return;
        Dismiss(returnFocus: false); // the user chose another window (Mac didResignKey)
    }

    protected override void OnCloseRequested() => Dismiss(returnFocus: true);

    protected override void OnDpiChanged() => Relayout();

    protected override void OnClosingForGood()
    {
        timer.Stop(); // fix 2
        StopStatusPulse();
        if (talk.Busy) talk.Cancel();
        ReleaseFocus();
        ClearMarkdownViews();
        store.PropertyChanged -= OnStoreChanged;
        if (SystemEffects.Current is { } fx && onEffectsChanged is not null) fx.Changed -= onEffectsChanged;
        unfollowTheme?.Invoke();
        unfollowTheme = null;
        try { SystemBackdrop = null; } catch (Exception) { }
    }

    private void OnStoreChanged(object? sender, PropertyChangedEventArgs e)
    {
        if (!state.IsOpen) return;
        if (e.PropertyName is "ReplyAttachments" or nameof(Store.Sessions) or nameof(Store.Activity) or nameof(Store.Items))
            Render();
    }

    private static bool CtrlDown() =>
        Microsoft.UI.Input.InputKeyboardSource.GetKeyStateForCurrentThread(global::Windows.System.VirtualKey.Control).HasFlag(global::Windows.UI.Core.CoreVirtualKeyStates.Down);

    private bool InputHasFocus => host.XamlRoot is { } xr && FocusManager.GetFocusedElement(xr) is TextBox;

    private void OnPreviewKeyDown(object sender, KeyRoutedEventArgs e)
    {
        if (e.Key == global::Windows.System.VirtualKey.Escape)
        {
            if (talk.Busy)
            {
                e.Handled = true;
                talk.Cancel();
                talkBusy = false;
                vHeld = false;
                Render();
                return;
            }
            var r = state.Esc();
            if (r.Action != PanelKeyAction.Close) return;
            e.Handled = true;
            Dismiss(r.ReturnFocus);
        }
        else if (e.Key == global::Windows.System.VirtualKey.O && CtrlDown())
        {
            var r = state.CtrlO();
            if (r.Action != PanelKeyAction.OpenSession || r.SessionId is not { } id) return;
            e.Handled = true;
            Dismiss(returnFocus: false);
            _ = Links.Open(DeepLink.Session(id));
        }
        else if (!InputHasFocus && !CtrlDown() && e.Key == global::Windows.System.VirtualKey.P && state.Mode.Kind != PanelModeKind.Broadcast)
        {
            e.Handled = true;
            RequestPoint();
        }
        else if (!InputHasFocus && !CtrlDown() && e.Key == global::Windows.System.VirtualKey.V && !e.KeyStatus.WasKeyDown)
        {
            e.Handled = true;
            vHeld = true;
            BeginTalk();
        }
    }

    private void OnPreviewKeyUp(object sender, KeyRoutedEventArgs e)
    {
        if (vHeld && e.Key == global::Windows.System.VirtualKey.V)
        {
            vHeld = false;
            if (talk.Busy) talk.End();
        }
    }

    private void RequestPoint()
    {
        if (onPointRequested is null || state.Mode.Kind == PanelModeKind.Broadcast) return;
        var key = AttachmentKey;
        var synthetic = Card.Make(new AttentionItem { Id = "panel-mode-point", Kind = AttentionKind.FromRaw("show"), Session = key, Title = titleText.Text }, null);
        onPointRequested(synthetic);
    }

    private void ToggleTalk()
    {
        if (talk.Busy) talk.End();
        else BeginTalk();
    }

    private void BeginTalk()
    {
        if (talk.Busy || sending) return;
        talkBusy = true;
        error = null;
        talk.Begin(AttachmentKey);
        Render();
    }

    private void OnTalkFinished(string text, string? err)
    {
        talkBusy = false;
        vHeld = false;
        if (err is not null)
        {
            error = err;
        }
        else if (text.Length > 0)
        {
            input.Text = text;
            input.SelectionStart = text.Length;
            input.Focus(FocusState.Programmatic);
            if (talk.SendIt)
            {
                Render();
                Submit();
                return;
            }
        }
        if (state.IsOpen) Render();
    }

    private void OpenChatInTheuth()
    {
        if (state.Mode.Kind != PanelModeKind.Chat || state.Mode.SessionId is not { } id) return;
        Dismiss(returnFocus: false);
        _ = Links.Open(DeepLink.Session(id));
    }

    private SessionSummary? Session => state.Mode.SessionId is { } id ? sessions().FirstOrDefault(s => s.Id == id) : null;

    private int Estimated => BroadcastRules.EstimateRecipients(sessions(), activity(), TargetNow);

    private BroadcastTarget TargetNow => targetBox.SelectedIndex == 1 ? BroadcastTarget.Roots : BroadcastTarget.Running;

    private IReadOnlyList<(string Id, string Name)> RunningSubagentsForCurrentChat()
    {
        if (state.Mode.Kind != PanelModeKind.Chat || state.Mode.SessionId is not { Length: > 0 } sid) return Array.Empty<(string, string)>();
        var result = new List<(string Id, string Name)>();
        var seen = new HashSet<string>(StringComparer.Ordinal);
        foreach (var s in sessions())
        {
            if (s.Archived || s.Parent != sid || !s.Running) continue;
            if (!seen.Add(s.Id)) continue;
            var name = !string.IsNullOrWhiteSpace(s.Name) ? s.Name! : !string.IsNullOrWhiteSpace(s.Title) ? s.Title : s.Id[..Math.Min(8, s.Id.Length)];
            result.Add((s.Id, name));
        }
        return result;
    }

    private void UpdateSendEnabled()
    {
        var mode = state.Mode.Kind;
        bool hasText = !string.IsNullOrWhiteSpace(input.Text);
        bool hasAttachments = mode != PanelModeKind.Broadcast && store.ReplyAttachmentsFor(AttachmentKey).Count > 0;
        sendBtn.IsEnabled = mode == PanelModeKind.Broadcast ? BroadcastRules.CanSend(input.Text, Estimated, sending) : (hasText || hasAttachments) && !sending;
    }

    private Brush B(string key) => Theme.Brush(key, host.ActualTheme);

    private void ClearMarkdownViews()
    {
        foreach (var mv in activeMarkdownViews) mv.Reset();
        activeMarkdownViews.Clear();
    }

    private void StopStatusPulse()
    {
        if (statusPulse is null) return;
        try { statusPulse.Stop(); } catch (Exception) { }
        statusPulse = null;
        statusDot.Opacity = 1.0;
    }

    private void UpdateStatusDot(bool show, bool running, bool needsYou, ElementTheme theme)
    {
        StopStatusPulse();
        if (!show)
        {
            statusDot.Visibility = Visibility.Collapsed;
            return;
        }
        statusDot.Visibility = Visibility.Visible;
        if (needsYou)
        {
            var a = Theme.Accent();
            var (r, g, b) = NeedsYouDot.Color((a.R, a.G, a.B), dark: Theme.Resolve(theme) == ElementTheme.Dark);
            statusDot.Fill = new SolidColorBrush(global::Windows.UI.Color.FromArgb(255, r, g, b));
            statusDot.Stroke = null;
            statusDot.StrokeThickness = 0;
        }
        else if (running)
        {
            statusDot.Fill = Theme.Brush(NativeLook.Success, theme);
            statusDot.Stroke = null;
            statusDot.StrokeThickness = 0;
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
                Storyboard.SetTarget(anim, statusDot);
                Storyboard.SetTargetProperty(anim, "Opacity");
                sb.Children.Add(anim);
                statusPulse = sb;
                try { sb.Begin(); } catch (Exception) { }
            }
        }
        else
        {
            statusDot.Fill = Theme.Transparent;
            statusDot.Stroke = Theme.Brush(NativeLook.TextTertiary, theme);
            statusDot.StrokeThickness = 1.5;
        }
    }

    private void StyleComposerButtons(ElementTheme theme, bool showPoint)
    {
        pointBtn.Visibility = showPoint ? Visibility.Visible : Visibility.Collapsed;
        pointBtn.IsEnabled = showPoint && onPointRequested is not null && !sending;
        pointBtn.CornerRadius = CardChrome.ControlRadius;
        pointBtn.Background = Theme.Brush(NativeLook.ControlFill, theme);
        pointBtn.BorderBrush = Theme.Brush(NativeLook.ControlStroke, theme);
        var pRow = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 5, VerticalAlignment = VerticalAlignment.Center };
        pRow.Children.Add(Theme.Icon(NativeLook.Glyph.Camera, theme, pointBtn.IsEnabled ? NativeLook.TextSecondary : NativeLook.TextDisabled, 13));
        pRow.Children.Add(CardChrome.KeyCap(theme, "P"));
        pointBtn.Content = pRow;

        micBtn.IsEnabled = !sending;
        micBtn.CornerRadius = CardChrome.ControlRadius;
        micBtn.Background = Theme.Brush(talkBusy ? NativeLook.Critical : NativeLook.ControlFill, theme);
        micBtn.BorderBrush = Theme.Brush(talkBusy ? NativeLook.Critical : NativeLook.ControlStroke, theme);
        var mRow = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 5, VerticalAlignment = VerticalAlignment.Center };
        mRow.Children.Add(Theme.Icon(NativeLook.Glyph.Microphone, theme, talkBusy ? NativeLook.OnAccent : NativeLook.TextSecondary, 13));
        mRow.Children.Add(talkBusy
            ? new TextBlock { Text = "Listening", FontSize = 11, Foreground = Theme.Brush(NativeLook.OnAccent, theme), VerticalAlignment = VerticalAlignment.Center }
            : CardChrome.KeyCap(theme, "V"));
        micBtn.Content = mRow;

        sendBtn.Content = sending
            ? new ProgressRing { IsActive = true, Width = 14, Height = 14 }
            : (object)"Send";
    }

    private void RenderSubagentChips(ElementTheme theme)
    {
        subagentStrip.Children.Clear();
        var subs = RunningSubagentsForCurrentChat();
        bool show = subs.Count > 0;
        subagentStrip.Visibility = show ? Visibility.Visible : Visibility.Collapsed;
        subagentScroll.Visibility = show ? Visibility.Visible : Visibility.Collapsed;
        if (!show) return;
        foreach (var sub in subs)
        {
            var inner = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 5, VerticalAlignment = VerticalAlignment.Center };
            inner.Children.Add(new TextBlock { Text = "\uE7C5", FontFamily = new FontFamily(IconFont), FontSize = 11, Foreground = Theme.Brush(NativeLook.Success, theme), VerticalAlignment = VerticalAlignment.Center });
            inner.Children.Add(new TextBlock { Text = sub.Name, FontSize = 11.5, Foreground = Theme.Brush(NativeLook.TextPrimary, theme), VerticalAlignment = VerticalAlignment.Center, MaxWidth = 140, TextTrimming = TextTrimming.CharacterEllipsis });
            var chip = new Button
            {
                Content = inner,
                Padding = new Thickness(8, 3, 8, 3),
                CornerRadius = new CornerRadius(10),
                Background = Theme.Brush(NativeLook.SubtleFillSecondary, theme),
                BorderBrush = Theme.Brush(NativeLook.ControlStroke, theme),
                BorderThickness = new Thickness(1),
                IsTabStop = false,
                UseSystemFocusVisuals = false,
            };
            AutomationProperties.SetAutomationId(chip, "mode-subagent-" + sub.Id);
            AutomationProperties.SetName(chip, $"Open subagent {sub.Name}");
            var subId = sub.Id;
            chip.Click += (_, _) => SwitchToChat(subId);
            subagentStrip.Children.Add(chip);
        }
    }

    private void RenderAttachments(ElementTheme theme, bool showPoint)
    {
        attachmentBar.Children.Clear();
        if (!showPoint)
        {
            attachmentBar.Visibility = Visibility.Collapsed;
            return;
        }
        var count = store.ReplyAttachmentsFor(AttachmentKey).Count;
        if (StoreModel.AttachedText(count) is not { } text)
        {
            attachmentBar.Visibility = Visibility.Collapsed;
            return;
        }
        attachmentBar.Visibility = Visibility.Visible;
        var row = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 6, VerticalAlignment = VerticalAlignment.Center };
        row.Children.Add(Theme.Icon(NativeLook.Glyph.Camera, theme, NativeLook.AccentText, 12));
        row.Children.Add(new TextBlock { Text = text, FontSize = 11.5, Foreground = Theme.Brush(NativeLook.TextPrimary, theme), VerticalAlignment = VerticalAlignment.Center });
        var clear = new Button
        {
            Content = new TextBlock { Text = "\uE711", FontFamily = new FontFamily(IconFont), FontSize = 9, Foreground = Theme.Brush(NativeLook.TextSecondary, theme) },
            Width = 18,
            Height = 18,
            Padding = new Thickness(0),
            Background = Theme.Transparent,
            BorderThickness = new Thickness(0),
            IsTabStop = false,
            UseSystemFocusVisuals = false,
        };
        AutomationProperties.SetName(clear, "Remove attached screenshot");
        clear.Click += (_, _) => store.ClearReplyAttachments(AttachmentKey);
        row.Children.Add(clear);
        attachmentBar.Children.Add(new Border
        {
            CornerRadius = new CornerRadius(8),
            Padding = new Thickness(8, 3, 6, 3),
            Background = Theme.Brush(NativeLook.SubtleFillSecondary, theme),
            BorderBrush = Theme.Brush(NativeLook.ControlStroke, theme),
            BorderThickness = new Thickness(1),
            Child = row,
        });
    }

    private void Render()
    {
        var mode = state.Mode;
        var theme = host.ActualTheme;
        bool dark = Theme.Resolve(theme) == ElementTheme.Dark;
        bool chat = mode.Kind == PanelModeKind.Chat, nc = mode.Kind == PanelModeKind.NewChat, bc = mode.Kind == PanelModeKind.Broadcast;
        projectBox.Visibility = nc ? Visibility.Visible : Visibility.Collapsed;
        targetBox.Visibility = bc ? Visibility.Visible : Visibility.Collapsed;
        openBtn.Visibility = chat ? Visibility.Visible : Visibility.Collapsed;
        transcriptScroll.Visibility = chat ? Visibility.Visible : Visibility.Collapsed;

        string? projectName = chat ? Session?.Project : nc && projectBox.SelectedIndex > 0 ? projectBox.SelectedItem as string : null;
        ProjectStyle? projStyle = projectName is { Length: > 0 }
            ? styles().FirstOrDefault(ps => string.Equals(ps.Name, projectName, StringComparison.OrdinalIgnoreCase))
            : null;

        if (bc)
        {
            icon.Text = "\uE789";
            icon.Foreground = B(NativeLook.TextSecondary);
        }
        else if (projStyle is not null)
        {
            icon.Text = RailProjectPalette.GlyphFor(projStyle.Icon);
            icon.Foreground = RailProjectPalette.RgbFor(projStyle.Color, dark) is { } rgb
                ? new SolidColorBrush(global::Windows.UI.Color.FromArgb(255, rgb.R, rgb.G, rgb.B))
                : B(NativeLook.TextSecondary);
        }
        else
        {
            icon.Text = nc ? "\uE70F" : "\uE8BD";
            icon.Foreground = B(NativeLook.TextSecondary);
        }

        titleText.Foreground = B(NativeLook.TextPrimary);
        metaText.Foreground = B(NativeLook.TextTertiary);
        footer.Foreground = B(NativeLook.TextTertiary);
        errorText.Foreground = B(NativeLook.Critical);
        receiptText.Foreground = B(NativeLook.TextPrimary);
        headerBorder.BorderBrush = B(NativeLook.Divider);
        headerBorder.BorderThickness = new Thickness(0, 0, 0, 1);

        if (chat)
        {
            var s = Session;
            var t = s?.Title.Trim() ?? "";
            titleText.Text = t.Length > 0 ? t : !string.IsNullOrEmpty(s?.Name) ? s!.Name! : "Chat " + (mode.SessionId is { Length: > 8 } id ? id[..8] : mode.SessionId);
            bool needs = store.Items.Any(i => i.Kind.NeedsYou && i.Session == mode.SessionId);
            bool running = chatRunning || s?.Running == true;
            UpdateStatusDot(show: true, running: running, needsYou: needs, theme: theme);
            var word = needs ? "needs you" : running ? "running" : s?.FinishedAt is not null ? "finished" : "idle";
            var age = RailItemsModel.CompactAge(s?.UpdatedAt ?? s?.FinishedAt, DateTimeOffset.Now);
            metaText.Text = string.Join(" \u00b7 ", new[] { word, age, s?.Project ?? "" }.Where(x => x.Length > 0));
            metaText.Visibility = Visibility.Visible;
            input.PlaceholderText = $"Reply to {titleText.Text}\u2026";
            footer.Text = "";
            footer.Visibility = Visibility.Collapsed;
            RenderTranscript();
            RenderSubagentChips(theme);
        }
        else if (nc)
        {
            UpdateStatusDot(show: false, running: false, needsYou: false, theme: theme);
            titleText.Text = "New chat";
            metaText.Visibility = Visibility.Collapsed;
            var proj = projectBox.SelectedIndex > 0 ? projectBox.SelectedItem as string : null;
            input.PlaceholderText = proj is null ? "Ask anything\u2026" : $"New chat in {proj}\u2026";
            footer.Text = "Once sent this switches to the live chat view \u00b7 Esc close";
            footer.Visibility = Visibility.Visible;
            subagentStrip.Visibility = Visibility.Collapsed;
            subagentScroll.Visibility = Visibility.Collapsed;
        }
        else
        {
            UpdateStatusDot(show: false, running: false, needsYou: false, theme: theme);
            titleText.Text = "Broadcast";
            metaText.Visibility = Visibility.Collapsed;
            input.PlaceholderText = $"Message {BroadcastRules.TargetLabel(TargetNow).ToLowerInvariant()}\u2026";
            footer.Text = BroadcastRules.Footer(Estimated);
            footer.Visibility = Visibility.Visible;
            subagentStrip.Visibility = Visibility.Collapsed;
            subagentScroll.Visibility = Visibility.Collapsed;
        }

        bool showReceipt = receipt is not null;
        bool showPoint = !bc && !showReceipt;
        StyleComposerButtons(theme, showPoint);
        RenderAttachments(theme, showPoint);
        receiptText.Visibility = showReceipt ? Visibility.Visible : Visibility.Collapsed;
        receiptText.Text = receipt ?? "";
        composer.Visibility = showReceipt ? Visibility.Collapsed : Visibility.Visible;
        if (showReceipt) footer.Visibility = Visibility.Collapsed;
        errorText.Text = error ?? "";
        errorText.Visibility = string.IsNullOrEmpty(error) ? Visibility.Collapsed : Visibility.Visible;
        AutomationProperties.SetName(host, mode.Kind switch { PanelModeKind.Chat => "Chat panel", PanelModeKind.NewChat => "New chat panel", _ => "Broadcast panel" });
        UpdateSendEnabled();
        if (state.IsOpen) DispatcherQueue.TryEnqueue(DispatcherQueuePriority.Low, Relayout);
    }

    private void RenderTranscript()
    {
        ClearMarkdownViews();
        transcript.Children.Clear();
        var theme = host.ActualTheme;
        var allRows = TranscriptFilter.Rows(entries, showNudges: false);
        var rows = allRows.Count > MaxShownRows ? allRows.Skip(allRows.Count - MaxShownRows).ToList() : allRows.ToList();
        if (loading && rows.Count == 0)
        {
            transcript.Children.Add(new TextBlock { Text = "Loading messages\u2026", FontSize = 12, Foreground = B(NativeLook.TextSecondary) });
            return;
        }
        if (rows.Count == 0)
        {
            transcript.Children.Add(new TextBlock { Text = "No messages yet.", FontSize = 12, Foreground = B(NativeLook.TextTertiary) });
            return;
        }
        for (int i = 0; i < rows.Count; i++)
        {
            bool isLast = i == rows.Count - 1;
            switch (rows[i])
            {
                case TranscriptRow.User u:
                    transcript.Children.Add(RenderUserRow(u, theme));
                    break;
                case TranscriptRow.Assistant a:
                    transcript.Children.Add(RenderAssistantRow(a, streaming: isLast && chatRunning));
                    break;
                case TranscriptRow.Tool t:
                    transcript.Children.Add(new TextBlock
                    {
                        Text = t.Summary,
                        FontSize = 11,
                        FontFamily = new FontFamily("Cascadia Mono, Consolas"),
                        TextTrimming = TextTrimming.CharacterEllipsis,
                        MaxLines = 1,
                        Foreground = B(t.IsError == true ? NativeLook.Critical : NativeLook.TextSecondary),
                    });
                    break;
                case TranscriptRow.Card c:
                    transcript.Children.Add(RenderCardRow(c, theme));
                    break;
                case TranscriptRow.Info info:
                    transcript.Children.Add(RenderInfoRow(info, theme));
                    break;
                case TranscriptRow.Error err:
                    transcript.Children.Add(RenderErrorRow(err, theme));
                    break;
            }
        }
        DispatcherQueue.TryEnqueue(DispatcherQueuePriority.Low, () => transcriptScroll.ChangeView(null, transcriptScroll.ScrollableHeight, null, true));
    }

    private FrameworkElement RenderUserRow(TranscriptRow.User u, ElementTheme theme)
    {
        var stack = new StackPanel { Spacing = 4, HorizontalAlignment = HorizontalAlignment.Right, Margin = new Thickness(40, 0, 0, 0) };
        if (u.Chips.Count > 0)
        {
            var chips = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 4, HorizontalAlignment = HorizontalAlignment.Right };
            foreach (var ch in u.Chips.Take(4))
            {
                var chipRow = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 4, VerticalAlignment = VerticalAlignment.Center };
                chipRow.Children.Add(new TextBlock { Text = ChipGlyph(ch.Kind), FontFamily = new FontFamily(IconFont), FontSize = 10, Foreground = Theme.Brush(NativeLook.TextSecondary, theme), VerticalAlignment = VerticalAlignment.Center });
                chipRow.Children.Add(new TextBlock { Text = ch.Label, FontSize = 10.5, Foreground = Theme.Brush(NativeLook.TextSecondary, theme), MaxWidth = 120, TextTrimming = TextTrimming.CharacterEllipsis });
                chips.Children.Add(new Border
                {
                    CornerRadius = new CornerRadius(6),
                    Padding = new Thickness(6, 2, 6, 2),
                    Background = Theme.Brush(NativeLook.ControlFill, theme),
                    BorderBrush = Theme.Brush(NativeLook.ControlStroke, theme),
                    BorderThickness = new Thickness(1),
                    Child = chipRow,
                });
            }
            stack.Children.Add(chips);
        }
        if (u.Text.Length > 0)
        {
            stack.Children.Add(new Border
            {
                Child = new TextBlock { Text = u.Text, FontSize = 12.5, TextWrapping = TextWrapping.Wrap, IsTextSelectionEnabled = true, Foreground = Theme.Brush(NativeLook.TextPrimary, theme) },
                Background = Theme.Brush(NativeLook.SubtleFillSecondary, theme),
                CornerRadius = new CornerRadius(10),
                Padding = new Thickness(10, 6, 10, 6),
                HorizontalAlignment = HorizontalAlignment.Right,
            });
        }
        if (u.Caption is { Length: > 0 } cap)
        {
            stack.Children.Add(new TextBlock
            {
                Text = cap,
                FontSize = 10.5,
                Foreground = Theme.Brush(NativeLook.TextTertiary, theme),
                HorizontalAlignment = HorizontalAlignment.Right,
                TextWrapping = TextWrapping.Wrap,
            });
        }
        return stack;
    }

    private FrameworkElement RenderAssistantRow(TranscriptRow.Assistant a, bool streaming)
    {
        var mv = new MarkdownView(() => host.ActualTheme, size: 12.5)
        {
            Pictures = store.Pictures,
            PictureWidth = () => PanelWidth - 28,
            RasterScale = () => Scale > 0 ? Scale : 1,
        };
        mv.OpenRequested += OpenChatInTheuth;
        mv.PictureChanged += () => { if (state.IsOpen) Relayout(); };
        mv.Set(a.Text, streaming);
        activeMarkdownViews.Add(mv);
        return mv;
    }

    private FrameworkElement RenderCardRow(TranscriptRow.Card c, ElementTheme theme)
    {
        bool anomaly = c.Kind == TranscriptCardKind.Anomaly;
        var col = new StackPanel { Spacing = 3 };
        var head = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 6, VerticalAlignment = VerticalAlignment.Center };
        head.Children.Add(new TextBlock
        {
            Text = CardGlyph(c.Kind),
            FontFamily = new FontFamily(IconFont),
            FontSize = 12,
            Foreground = Theme.Brush(anomaly ? NativeLook.Critical : NativeLook.TextSecondary, theme),
            VerticalAlignment = VerticalAlignment.Center,
        });
        head.Children.Add(new TextBlock
        {
            Text = c.Title,
            FontSize = 12,
            FontWeight = Microsoft.UI.Text.FontWeights.SemiBold,
            Foreground = Theme.Brush(anomaly ? NativeLook.Critical : NativeLook.TextPrimary, theme),
            TextTrimming = TextTrimming.CharacterEllipsis,
            MaxLines = 1,
        });
        if (c.Subtitle is { Length: > 0 } sub)
        {
            head.Children.Add(new TextBlock
            {
                Text = sub,
                FontSize = 11,
                Foreground = Theme.Brush(NativeLook.TextTertiary, theme),
                TextTrimming = TextTrimming.CharacterEllipsis,
                MaxLines = 1,
                VerticalAlignment = VerticalAlignment.Center,
            });
        }
        col.Children.Add(head);
        if (c.Body is { Length: > 0 } body)
        {
            col.Children.Add(new TextBlock
            {
                Text = body,
                FontSize = 11.5,
                Foreground = Theme.Brush(NativeLook.TextSecondary, theme),
                TextWrapping = TextWrapping.Wrap,
                MaxLines = 4,
                TextTrimming = TextTrimming.CharacterEllipsis,
            });
        }
        return new Border
        {
            CornerRadius = new CornerRadius(8),
            Padding = new Thickness(9, 6, 9, 6),
            Background = Theme.Brush(NativeLook.CardBackgroundSecondary, theme),
            BorderBrush = Theme.Brush(anomaly ? NativeLook.Critical : NativeLook.CardStroke, theme),
            BorderThickness = new Thickness(1),
            Child = col,
        };
    }

    private static FrameworkElement RenderInfoRow(TranscriptRow.Info info, ElementTheme theme)
    {
        var text = string.IsNullOrEmpty(info.Detail) ? info.Title : $"{info.Title} \u00b7 {info.Detail}";
        return new TextBlock
        {
            Text = text,
            FontSize = 11,
            Foreground = Theme.Brush(NativeLook.TextTertiary, theme),
            TextWrapping = TextWrapping.Wrap,
            HorizontalAlignment = HorizontalAlignment.Center,
        };
    }

    private static FrameworkElement RenderErrorRow(TranscriptRow.Error err, ElementTheme theme)
    {
        var row = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 6, VerticalAlignment = VerticalAlignment.Center };
        row.Children.Add(new TextBlock { Text = "\uE7BA", FontFamily = new FontFamily(IconFont), FontSize = 12, Foreground = Theme.Brush(NativeLook.Critical, theme), VerticalAlignment = VerticalAlignment.Center });
        row.Children.Add(new TextBlock { Text = err.Text, FontSize = 12, Foreground = Theme.Brush(NativeLook.Critical, theme), TextWrapping = TextWrapping.Wrap, MaxWidth = PanelWidth - 64 });
        return new Border
        {
            CornerRadius = new CornerRadius(8),
            Padding = new Thickness(9, 6, 9, 6),
            Background = Theme.Brush(NativeLook.CardBackgroundSecondary, theme),
            BorderBrush = Theme.Brush(NativeLook.Critical, theme),
            BorderThickness = new Thickness(1),
            Child = row,
        };
    }

    private static string ChipGlyph(TranscriptChipKind kind) => kind switch
    {
        TranscriptChipKind.Skill => "\uE945",
        TranscriptChipKind.Screen => "\uE7F4",
        TranscriptChipKind.Image => "\uE91B",
        TranscriptChipKind.Document => "\uE8A5",
        TranscriptChipKind.Channel => "\uE8BD",
        _ => "\uE723",
    };

    private static string CardGlyph(TranscriptCardKind kind) => kind switch
    {
        TranscriptCardKind.Peer => "\uE8BD",
        TranscriptCardKind.Subagent => "\uE7C5",
        TranscriptCardKind.Job or TranscriptCardKind.JobIdle => "\uE756",
        TranscriptCardKind.Schedule => "\uE787",
        TranscriptCardKind.Reminder => "\uEA8F",
        TranscriptCardKind.Desk => "\uE7F4",
        TranscriptCardKind.Wake => "\uE945",
        TranscriptCardKind.Anomaly => "\uE7BA",
        TranscriptCardKind.Advisory => "\uE946",
        TranscriptCardKind.EngineNotice => "\uE946",
        TranscriptCardKind.Resume => "\uE768",
        TranscriptCardKind.ChildLost or TranscriptCardKind.ChildState => "\uE7C5",
        TranscriptCardKind.Autoresearch => "\uE95E",
        TranscriptCardKind.CellResult => "\uE943",
        TranscriptCardKind.Moved => "\uE8AD",
        TranscriptCardKind.EngineRestart => "\uE72C",
        TranscriptCardKind.ContactInbox or TranscriptCardKind.ContactMessage => "\uE715",
        TranscriptCardKind.File => "\uE8A5",
        TranscriptCardKind.Vision => "\uE91B",
        TranscriptCardKind.ParentView => "\uE8A7",
        TranscriptCardKind.Meeting => "\uE720",
        TranscriptCardKind.Broadcast => "\uE789",
        TranscriptCardKind.AppInput => "\uE765",
        TranscriptCardKind.BoardAsk => "\uE70F",
        TranscriptCardKind.SharedMessage => "\uE72D",
        _ => "\uE946",
    };

    private async Task ReloadAsync()
    {
        if (state.Mode.Kind != PanelModeKind.Chat || state.Mode.SessionId is not { } id) return;
        if (RailCapsuleFixture.Enabled)
        {
            entries = new[]
            {
                new TranscriptEntry { Role = "user", Text = "The login page loops back to /login after the redirect." },
                new TranscriptEntry { Role = "tool", Name = "shell", Args = TheuthJson.Deserialize<JsonValue>(Encoding.UTF8.GetBytes("{\"command\":\"cargo test auth::callback\"}")) },
                new TranscriptEntry
                {
                    Role = "assistant",
                    Text = "Found it: the callback drops the session cookie when the host differs.\n\n- Kept the original host in `RedirectTarget`\n- Added a regression test in `auth/callback_tests.rs`\n\n```mermaid\ngraph LR\n  A[Callback] --> B[Verify Host]\n  B --> C[Set Cookie]\n```",
                },
                new TranscriptEntry { Role = "user", Text = "<subagent_result name=\"test-runner\" status=\"done\">42 passed, 0 failed.</subagent_result>" },
                new TranscriptEntry { Role = "user", Text = "Run the whole suite and tell me when it is green." },
            };
            chatRunning = true;
            loading = false;
            if (state.IsOpen) Render();
            return;
        }
        try
        {
            var tail = await store.Client.LoadSessionAsync(id, 60);
            if (!state.IsOpen || state.Mode.SessionId != id) return;
            entries = tail.History.ToList();
            chatRunning = tail.Running;
        }
        catch (Exception e) { Log.Write($"panel mode: load_session({id}) failed: {e.GetType().Name}: {e.Message}"); }
        loading = false;
        if (state.IsOpen) Render();
    }

    /// <summary>The Mac's poll: 2 s while running or just after a send, 10 s while idle.</summary>
    private async Task TickAsync()
    {
        if (!state.IsOpen || state.Mode.Kind != PanelModeKind.Chat) { if (state.IsOpen) Render(); return; }
        bool fast = sending || chatRunning || Session?.Running == true || DateTimeOffset.UtcNow < recentSendUntil;
        if (fast) idleTicks = 0;
        else if (++idleTicks < 5) { Render(); return; }
        else idleTicks = 0;
        await ReloadAsync();
    }

    private async void Submit()
    {
        var text = input.Text.Trim();
        var kind = state.Mode.Kind;
        var hasAttachments = kind != PanelModeKind.Broadcast && store.ReplyAttachmentsFor(AttachmentKey).Count > 0;
        if (kind == PanelModeKind.Broadcast ? !BroadcastRules.CanSend(text, Estimated, sending) : (text.Length == 0 && !hasAttachments) || sending) return;
        sending = true;
        error = null;
        input.Text = "";
        Render();
        try
        {
            switch (kind)
            {
                case PanelModeKind.Chat:
                {
                    var id = state.Mode.SessionId!;
                    var files = store.TakeReplyAttachments(id);
                    await store.Client.SendInputAsync(id, text, files);
                    recentSendUntil = DateTimeOffset.UtcNow.AddSeconds(15);
                    sending = false;
                    await ReloadAsync();
                    break;
                }
                case PanelModeKind.NewChat:
                {
                    var project = projectBox.SelectedIndex > 0 ? projectBox.SelectedItem as string : null;
                    string sid;
                    try { sid = (await store.Client.CreateSessionAsync(project)).Session; }
                    catch (Exception)
                    {
                        sid = await store.Client.NewSessionAsync();
                        if (!string.IsNullOrEmpty(project)) { try { await store.Client.SetSessionProjectAsync(sid, project); } catch (Exception) { } }
                    }
                    var files = store.TakeReplyAttachments(NewChatAttachKey);
                    await store.Client.SendInputAsync(sid, text, files);
                    recentSendUntil = DateTimeOffset.UtcNow.AddSeconds(15);
                    sending = false;
                    state.NewChatSent(sid);
                    SyncFocus();
                    entries = Array.Empty<TranscriptEntry>();
                    loading = true;
                    Render();
                    await ReloadAsync();
                    break;
                }
                default:
                {
                    var rec = await store.Client.BroadcastAsync(TargetNow == BroadcastTarget.Running ? "running" : "roots", null, text);
                    sending = false;
                    receipt = BroadcastRules.ReceiptText(rec.SentCount);
                    Render();
                    await Task.Delay(1100);
                    if (state.IsOpen && state.Mode.Kind == PanelModeKind.Broadcast) Dismiss(returnFocus: true);
                    break;
                }
            }
        }
        catch (Exception e)
        {
            sending = false;
            error = e.Message;
            input.Text = text;
            Log.Write($"panel mode send ({kind}) failed: {e.GetType().Name}: {e.Message}");
        }
        if (state.IsOpen) { Render(); input.Focus(FocusState.Programmatic); }
    }

    /// <summary>Size to the content (80–560 epx) and put it top-centre of the display under the mouse, ≈ 20 % down (the Mac's <c>.mouse</c> anchor).</summary>
    private void Relayout()
    {
        if (!state.IsOpen) return;
        double s = Scale;
        root.Measure(new global::Windows.Foundation.Size(PanelWidth, double.PositiveInfinity));
        double hEpx = Math.Clamp(root.DesiredSize.Height <= 0 ? 160 : root.DesiredSize.Height, 80, MaxHeight);
        int w = (int)Math.Round(PanelWidth * s), h = (int)Math.Round(hEpx * s);
        int gap = (int)Math.Round(8 * s);
        var c = Win32.Cursor();
        var probe = new PointInt32(c.X, c.Y);
        var wa = DisplayArea.GetFromPoint(probe, DisplayAreaFallback.Primary).WorkArea;
        int x = wa.X + (wa.Width - w) / 2;
        int y = wa.Y + (int)Math.Round(wa.Height * 0.2);
        x = Math.Clamp(x, wa.X + gap, Math.Max(wa.X + gap, wa.X + wa.Width - w - gap));
        y = Math.Clamp(y, wa.Y + gap, Math.Max(wa.Y + gap, wa.Y + wa.Height - h - gap));
        var r = ScreenRect;
        if (r.left != x || r.top != y || r.right - r.left != w || r.bottom - r.top != h) Place(new RectInt32(x, y, w, h));
    }
}
