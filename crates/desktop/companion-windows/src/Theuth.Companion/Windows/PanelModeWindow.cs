using Microsoft.UI.Dispatching;
using Microsoft.UI.Windowing;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;
using Microsoft.UI.Xaml.Media;
using Theuth.Companion.Core;
using Theuth.Companion.Interop;
using Theuth.Companion.Rpc;
using Windows.Graphics;
using Windows.Win32;
using Windows.Win32.Foundation;

namespace Theuth.Companion.Ui;

/// <summary>
/// 01a24f13-a2b8 stage 2 — the Mac panel's chat / new chat / broadcast modes (AttentionPanel.swift, PanelChatView.swift) as one window beside the
/// Attention panel: 440 × ≤ 560 epx, top-centre of the display under the mouse (the Mac opens every non-inbox mode at <c>.mouse</c>), summoned =
/// activated (typing needs focus), Esc closes and hands the foreground back to the window it took it from, Ctrl+O (chat) opens the chat in theuth.
/// Every rule — mode transitions, keys, broadcast count and send-enable, project list — is Core (<see cref="PanelModeState"/>,
/// <see cref="BroadcastRules"/>, <see cref="PanelProjects"/>); this file draws and calls the Rpc client.
/// UIA: <c>panel-mode</c>, <c>mode-composer</c>, <c>mode-send</c>, <c>mode-project</c>, <c>mode-target</c>, <c>mode-close</c>, <c>mode-open</c>.
/// </summary>
internal sealed class PanelModeWindow : ToolWindow
{
    public const double PanelWidth = 440;
    public const double MaxHeight = 560;
    private const int MaxShownRows = 12;

    private readonly Store store;
    private readonly Func<IReadOnlyList<ProjectStyle>> styles;
    private readonly Func<IReadOnlyList<SessionSummary>> sessions; // the store's, or --rail-capsule-fixture's
    private readonly Func<IReadOnlyList<AgentInfo>> activity;
    private readonly PanelModeState state = new();
    private readonly UserControl host;
    private readonly StackPanel root = new();
    private readonly TextBlock icon = new() { FontSize = 14, VerticalAlignment = VerticalAlignment.Center, FontFamily = new FontFamily("Segoe Fluent Icons") };
    private readonly TextBlock titleText = new() { FontSize = 13, FontWeight = Microsoft.UI.Text.FontWeights.SemiBold, TextTrimming = TextTrimming.CharacterEllipsis, MaxLines = 1 };
    private readonly TextBlock metaText = new() { FontSize = 11, TextTrimming = TextTrimming.CharacterEllipsis, MaxLines = 1 };
    private readonly ComboBox projectBox = new() { FontSize = 11.5, MinWidth = 120, Margin = new Thickness(6, 0, 0, 0) };
    private readonly ComboBox targetBox = new() { FontSize = 11.5, MinWidth = 150, Margin = new Thickness(6, 0, 0, 0) };
    private readonly Button openBtn = new() { Content = "Open in theuth  Ctrl+O", FontSize = 11, Margin = new Thickness(6, 0, 0, 0), Padding = new Thickness(9, 4, 9, 4) };
    private readonly Button closeBtn = new() { Content = "\uE711", FontFamily = new FontFamily("Segoe Fluent Icons"), FontSize = 12, Margin = new Thickness(6, 0, 0, 0), Width = 28, Height = 28, Padding = new Thickness(0) };
    private readonly StackPanel transcript = new() { Spacing = 8, Padding = new Thickness(12, 10, 12, 10) };
    private readonly ScrollViewer transcriptScroll;
    private readonly TextBlock receiptText = new() { FontSize = 13, Margin = new Thickness(14, 16, 14, 16), Visibility = Visibility.Collapsed };
    private readonly TextBox input = new() { FontSize = 13, AcceptsReturn = false, VerticalAlignment = VerticalAlignment.Center };
    private readonly Button sendBtn = new() { Content = "Send", FontSize = 12, Margin = new Thickness(8, 0, 0, 0), Padding = new Thickness(12, 5, 12, 5) };
    private readonly TextBlock errorText = new() { FontSize = 11.5, Margin = new Thickness(12, 0, 12, 4), TextWrapping = TextWrapping.Wrap, Visibility = Visibility.Collapsed };
    private readonly Grid composer = new() { Margin = new Thickness(12, 9, 12, 9) };
    private readonly TextBlock footer = new() { FontSize = 10.5, Margin = new Thickness(12, 0, 12, 8) };
    private readonly Border headerBorder = new() { Padding = new Thickness(12, 9, 12, 9) };
    private readonly DispatcherQueueTimer timer;
    private Action? unfollowTheme; // fix 2
    private HWND previous;
    private bool sending;
    private bool loading;
    private bool chatRunning;
    private int idleTicks;
    private DateTimeOffset recentSendUntil = DateTimeOffset.MinValue;
    private string? error;
    private string? receipt;
    private IReadOnlyList<TranscriptEntry> entries = Array.Empty<TranscriptEntry>();
    private bool suppressBoxEvents;

    public PanelModeWindow(Store store, Func<IReadOnlyList<ProjectStyle>> styles, Func<IReadOnlyList<SessionSummary>> sessions, Func<IReadOnlyList<AgentInfo>> activity)
        : base("theuth — Panel", default, excludeFromCapture: !Flags.Shareable)
    {
        this.store = store;
        this.styles = styles;
        this.sessions = sessions;
        this.activity = activity;

        var titles = new StackPanel { VerticalAlignment = VerticalAlignment.Center };
        titles.Children.Add(titleText);
        titles.Children.Add(metaText);
        var head = new Grid();
        for (int i = 0; i < 6; i++) head.ColumnDefinitions.Add(new ColumnDefinition { Width = i == 1 ? new GridLength(1, GridUnitType.Star) : GridLength.Auto });
        icon.Margin = new Thickness(0, 0, 8, 0);
        Grid.SetColumn(titles, 1); Grid.SetColumn(projectBox, 2); Grid.SetColumn(targetBox, 3); Grid.SetColumn(openBtn, 4); Grid.SetColumn(closeBtn, 5);
        head.Children.Add(icon); head.Children.Add(titles); head.Children.Add(projectBox); head.Children.Add(targetBox); head.Children.Add(openBtn); head.Children.Add(closeBtn);
        headerBorder.Child = head;

        transcriptScroll = new ScrollViewer { Content = transcript, MaxHeight = 280, VerticalScrollBarVisibility = ScrollBarVisibility.Auto, HorizontalScrollMode = ScrollMode.Disabled };
        composer.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
        composer.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
        Grid.SetColumn(sendBtn, 1);
        composer.Children.Add(input);
        composer.Children.Add(sendBtn);

        root.Children.Add(headerBorder);
        root.Children.Add(transcriptScroll);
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
        AutomationProperties.SetAutomationId(projectBox, "mode-project");
        AutomationProperties.SetName(projectBox, "Project");
        AutomationProperties.SetAutomationId(targetBox, "mode-target");
        AutomationProperties.SetName(targetBox, "Recipients");
        AutomationProperties.SetAutomationId(closeBtn, "mode-close");
        AutomationProperties.SetName(closeBtn, "Close");
        AutomationProperties.SetAutomationId(openBtn, "mode-open");
        AutomationProperties.SetName(openBtn, "Open in theuth");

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
        sendBtn.Click += (_, _) => Submit();
        closeBtn.Click += (_, _) => Dismiss(returnFocus: true);
        openBtn.Click += (_, _) => OpenChatInTheuth();
        host.PreviewKeyDown += OnPreviewKeyDown;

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
    public HWND Previous => previous;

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

    private void ResetFields()
    {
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
        Render();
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

    protected override void OnActivate(bool active, HWND other)
    {
        if (active || !state.IsOpen) return;
        Dismiss(returnFocus: false); // the user chose another window (Mac didResignKey)
    }

    protected override void OnCloseRequested() => Dismiss(returnFocus: true);

    protected override void OnClosingForGood()
    {
        timer.Stop(); // fix 2
        unfollowTheme?.Invoke();
        unfollowTheme = null;
        try { SystemBackdrop = null; } catch (Exception) { }
    }

    private static bool CtrlDown() =>
        Microsoft.UI.Input.InputKeyboardSource.GetKeyStateForCurrentThread(global::Windows.System.VirtualKey.Control).HasFlag(global::Windows.UI.Core.CoreVirtualKeyStates.Down);

    private void OnPreviewKeyDown(object sender, KeyRoutedEventArgs e)
    {
        if (e.Key == global::Windows.System.VirtualKey.Escape)
        {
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

    private void UpdateSendEnabled()
    {
        var mode = state.Mode.Kind;
        bool hasText = !string.IsNullOrWhiteSpace(input.Text);
        sendBtn.IsEnabled = mode == PanelModeKind.Broadcast ? BroadcastRules.CanSend(input.Text, Estimated, sending) : hasText && !sending;
    }

    private Brush B(string key) => Theme.Brush(key, host.ActualTheme);

    private void Render()
    {
        var mode = state.Mode;
        var theme = host.ActualTheme;
        bool chat = mode.Kind == PanelModeKind.Chat, nc = mode.Kind == PanelModeKind.NewChat, bc = mode.Kind == PanelModeKind.Broadcast;
        projectBox.Visibility = nc ? Visibility.Visible : Visibility.Collapsed;
        targetBox.Visibility = bc ? Visibility.Visible : Visibility.Collapsed;
        openBtn.Visibility = chat ? Visibility.Visible : Visibility.Collapsed;
        transcriptScroll.Visibility = chat ? Visibility.Visible : Visibility.Collapsed;
        icon.Text = bc ? "\uE789" : nc ? "\uE70F" : "\uE8BD";
        icon.Foreground = B("TextFillColorSecondaryBrush");
        titleText.Foreground = B("TextFillColorPrimaryBrush");
        metaText.Foreground = B(NativeLook.TextTertiary);
        footer.Foreground = B(NativeLook.TextTertiary);
        errorText.Foreground = B("SystemFillColorCriticalBrush");
        receiptText.Foreground = B("TextFillColorPrimaryBrush");
        headerBorder.BorderBrush = B("DividerStrokeColorDefaultBrush");
        headerBorder.BorderThickness = new Thickness(0, 0, 0, 1);
        if (chat)
        {
            var s = Session;
            var t = s?.Title.Trim() ?? "";
            titleText.Text = t.Length > 0 ? t : !string.IsNullOrEmpty(s?.Name) ? s!.Name! : "Chat " + (mode.SessionId is { Length: > 8 } id ? id[..8] : mode.SessionId);
            bool needs = store.Items.Any(i => i.Kind.NeedsYou && i.Session == mode.SessionId);
            var word = needs ? "needs you" : chatRunning || s?.Running == true ? "running" : s?.FinishedAt is not null ? "finished" : "idle";
            var age = RailItemsModel.CompactAge(s?.UpdatedAt ?? s?.FinishedAt, DateTimeOffset.Now);
            metaText.Text = string.Join(" \u00b7 ", new[] { word, age, s?.Project ?? "" }.Where(x => x.Length > 0));
            metaText.Visibility = Visibility.Visible;
            input.PlaceholderText = $"Reply to {titleText.Text}\u2026";
            footer.Text = "";
            footer.Visibility = Visibility.Collapsed;
            RenderTranscript();
        }
        else if (nc)
        {
            titleText.Text = "New chat";
            metaText.Visibility = Visibility.Collapsed;
            var proj = projectBox.SelectedIndex > 0 ? projectBox.SelectedItem as string : null;
            input.PlaceholderText = proj is null ? "Ask anything\u2026" : $"New chat in {proj}\u2026";
            footer.Text = "Once sent this switches to the live chat view \u00b7 Esc close";
            footer.Visibility = Visibility.Visible;
        }
        else
        {
            titleText.Text = "Broadcast";
            metaText.Visibility = Visibility.Collapsed;
            input.PlaceholderText = $"Message {BroadcastRules.TargetLabel(TargetNow).ToLowerInvariant()}\u2026";
            footer.Text = BroadcastRules.Footer(Estimated);
            footer.Visibility = Visibility.Visible;
        }
        bool showReceipt = receipt is not null;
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
        transcript.Children.Clear();
        var rows = entries.Where(e => e.Role is "user" or "assistant" or "tool").Where(e => e.Role == "tool" || !string.IsNullOrWhiteSpace(e.Text)).ToList();
        if (rows.Count > MaxShownRows) rows = rows.GetRange(rows.Count - MaxShownRows, MaxShownRows);
        if (loading && rows.Count == 0) { transcript.Children.Add(new TextBlock { Text = "Loading messages\u2026", FontSize = 12, Foreground = B("TextFillColorSecondaryBrush") }); return; }
        if (rows.Count == 0) { transcript.Children.Add(new TextBlock { Text = "No messages yet.", FontSize = 12, Foreground = B(NativeLook.TextTertiary) }); return; }
        foreach (var r in rows)
        {
            if (r.Role == "user")
            {
                var bubble = new Border
                {
                    Child = new TextBlock { Text = r.Text, FontSize = 12.5, TextWrapping = TextWrapping.Wrap, IsTextSelectionEnabled = true, Foreground = B("TextFillColorPrimaryBrush") },
                    Background = B("SubtleFillColorSecondaryBrush"), CornerRadius = new CornerRadius(10), Padding = new Thickness(10, 6, 10, 6),
                    HorizontalAlignment = HorizontalAlignment.Right, Margin = new Thickness(48, 0, 0, 0),
                };
                transcript.Children.Add(bubble);
            }
            else if (r.Role == "assistant")
                transcript.Children.Add(new TextBlock { Text = r.Text, FontSize = 12.5, TextWrapping = TextWrapping.Wrap, IsTextSelectionEnabled = true, Foreground = B("TextFillColorPrimaryBrush") });
            else
                transcript.Children.Add(new TextBlock { Text = "\u00b7 tool call", FontSize = 11, FontFamily = new FontFamily("Cascadia Mono"), Foreground = B("TextFillColorSecondaryBrush") });
        }
        DispatcherQueue.TryEnqueue(DispatcherQueuePriority.Low, () => transcriptScroll.ChangeView(null, transcriptScroll.ScrollableHeight, null, true));
    }

    private async Task ReloadAsync()
    {
        if (state.Mode.Kind != PanelModeKind.Chat || state.Mode.SessionId is not { } id) return;
        if (RailCapsuleFixture.Enabled)
        {
            // --rail-capsule-fixture: a canned transcript so the chat mode can be shown without an engine.
            entries = new[]
            {
                new TranscriptEntry { Role = "user", Text = "The login page loops back to /login after the redirect." },
                new TranscriptEntry { Role = "tool" },
                new TranscriptEntry { Role = "assistant", Text = "Found it: the callback drops the session cookie when the host differs. I changed the redirect to keep the host and added a test." },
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
        if (kind == PanelModeKind.Broadcast ? !BroadcastRules.CanSend(text, Estimated, sending) : text.Length == 0 || sending) return;
        sending = true;
        error = null;
        input.Text = "";
        UpdateSendEnabled();
        try
        {
            switch (kind)
            {
                case PanelModeKind.Chat:
                {
                    var id = state.Mode.SessionId!;
                    await store.Client.SendInputAsync(id, text, Array.Empty<string>());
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
                        // Older engines have no create_session (the Mac falls back the same way).
                        sid = await store.Client.NewSessionAsync();
                        if (!string.IsNullOrEmpty(project)) { try { await store.Client.SetSessionProjectAsync(sid, project); } catch (Exception) { } }
                    }
                    await store.Client.SendInputAsync(sid, text, Array.Empty<string>());
                    recentSendUntil = DateTimeOffset.UtcNow.AddSeconds(15);
                    sending = false;
                    state.NewChatSent(sid);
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