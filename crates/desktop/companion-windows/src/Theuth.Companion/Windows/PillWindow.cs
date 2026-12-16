using Microsoft.UI.Dispatching;
using Microsoft.UI.Text;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Documents;
using Microsoft.UI.Xaml.Media;
using Theuth.Companion.Core;
using Theuth.Companion.Interop;
using Theuth.Companion.PointAndSay;
using Windows.Foundation;
using Windows.Graphics;
using Windows.Win32;
using Windows.Win32.Foundation;
using Windows.Win32.UI.Input.KeyboardAndMouse;
using Windows.Win32.UI.Shell;
using Windows.Win32.UI.WindowsAndMessaging;

namespace Theuth.Companion.Ui;

/// <summary>
/// Unified bottom-centre voice pill across Dictation (<c>AnyAppController</c>), Agent (<c>AskBarModel</c>), and Point/Command
/// (<c>PointController</c>) — the Windows Fluent twin of macOS <c>PillPanel</c>/<c>PillView</c>.
/// Draws the 180×28 waveform capsule with a smooth quadratic Bezier <c>Path</c> driven by 6-channel PCM
/// <see cref="AudioFeatureExtractor"/> features through <see cref="WaveformEngine"/>, a Fluent mode badge, a two-tone
/// transcript bubble (primary finals + tertiary open partial), status capsule (<c>listening…</c> / <c>polishing…</c> /
/// <c>sending…</c> / done), a <see cref="NativeLook.Glyph.Warning"/> error row, and typed Agent input. Placed on the
/// <see cref="ScreenMonitor"/> under the mouse; passive HUD never takes focus, supports passive <c>Esc</c> cancel during Agent
/// voice holds, and hands back previous foreground on typing close.
/// UIA: <c>pill</c>, <c>pill-wave</c>, <c>pill-input</c>, <c>pill-transcript</c>, <c>pill-status</c>, <c>pill-error</c>.
/// </summary>
internal sealed class PillWindow : ToolWindow
{
    private const int PassiveEscHotkeyId = 0x02B8;
    private const uint VkEscape = 0x1B;
    private const uint WmHotkey = 0x0312;

    private readonly PillStateMachine machine = new();
    private readonly WaveformEngine engine = new();
    private readonly AudioFeatureTracker scalarTracker = new();
    private readonly AudioFeatureExtractor pcmExtractor = new(AskAudio.SampleRate);
    private readonly object audioLock = new();
    private readonly System.Diagnostics.Stopwatch clock = System.Diagnostics.Stopwatch.StartNew();
    private readonly DispatcherQueueTimer frame;

    private readonly Border root = new() { CornerRadius = new CornerRadius(8), Padding = new Thickness(12) };
    private readonly StackPanel column = new() { Spacing = 8, HorizontalAlignment = HorizontalAlignment.Center };
    private readonly Border capsule = new() { Width = PillMetrics.CapsuleWidth, Height = PillMetrics.CapsuleHeight, CornerRadius = new CornerRadius(PillMetrics.CapsuleHeight / 2.0) };
    private readonly Microsoft.UI.Xaml.Shapes.Path glow = new() { StrokeThickness = 2.8, StrokeStartLineCap = PenLineCap.Round, StrokeEndLineCap = PenLineCap.Round, StrokeLineJoin = PenLineJoin.Round };
    private readonly Microsoft.UI.Xaml.Shapes.Path line = new() { StrokeThickness = 1.9, StrokeStartLineCap = PenLineCap.Round, StrokeEndLineCap = PenLineCap.Round, StrokeLineJoin = PenLineJoin.Round };
    private readonly Border errorRow = new() { CornerRadius = new CornerRadius(10), Padding = new Thickness(12, 8, 12, 8), MaxWidth = 320, Visibility = Visibility.Collapsed };
    private readonly FontIcon errorIcon = new() { Glyph = NativeLook.Glyph.Warning, FontSize = 14, VerticalAlignment = VerticalAlignment.Center };
    private readonly TextBlock errorText = new() { FontSize = 12, TextWrapping = TextWrapping.Wrap, VerticalAlignment = VerticalAlignment.Center, MaxWidth = 276 };
    private readonly Border labelBadge = new() { CornerRadius = new CornerRadius(10), Padding = new Thickness(10, 3, 10, 3), HorizontalAlignment = HorizontalAlignment.Center, Visibility = Visibility.Collapsed };
    private readonly FontIcon modeIcon = new() { Glyph = NativeLook.Glyph.Microphone, FontSize = 11, VerticalAlignment = VerticalAlignment.Center };
    private readonly TextBlock label = new() { FontSize = 11, FontWeight = FontWeights.Medium, VerticalAlignment = VerticalAlignment.Center };
    private readonly Border transcriptBubble = new() { CornerRadius = new CornerRadius(10), Padding = new Thickness(12, 7, 12, 7), MaxWidth = PillMetrics.MaxTranscriptWidth, Visibility = Visibility.Collapsed };
    private readonly TextBlock transcript = new() { FontSize = 13, TextWrapping = TextWrapping.Wrap, MaxLines = 6, TextAlignment = TextAlignment.Center };
    private readonly Border statusBadge = new() { CornerRadius = new CornerRadius(10), Padding = new Thickness(10, 3, 10, 3), HorizontalAlignment = HorizontalAlignment.Center, Visibility = Visibility.Collapsed };
    private readonly TextBlock status = new() { FontSize = 11.5, TextAlignment = TextAlignment.Center, TextWrapping = TextWrapping.Wrap, MaxLines = 2 };
    private readonly TextBox input = new() { Width = PillMetrics.TypingWidth, FontSize = 13, Visibility = Visibility.Collapsed };

    private AudioFeatures features = AudioFeatures.Zero;
    private double lastFeedAt = double.NegativeInfinity;
    private ScreenMonitor? targetMonitor;
    private bool settingText;
    private bool dark;
    private bool passiveEscRegistered;
    private HWND previous;
    private readonly SUBCLASSPROC chrome; // referenced for the window's lifetime
    private PillView shownView = PillView.Hidden;
    private int stripLogs;
    private int stripAgain;

    [System.Runtime.InteropServices.DllImport("user32.dll", EntryPoint = "GetWindowLongPtrW")] private static extern nint GetWindowLongPtr(nint hWnd, int index);
    [System.Runtime.InteropServices.DllImport("dwmapi.dll")] private static extern int DwmSetWindowAttribute(nint hWnd, int attribute, ref int value, int size);

    /// <summary>Remove the 3-px WS_DLGFRAME non-client edge and ask DWM for rounded corners with no accent border.</summary>
    private void StripFrame()
    {
        const int GwlStyle = -16;
        nint h = WinRT.Interop.WindowNative.GetWindowHandle(this);
        var style = (long)GetWindowLongPtr(h, GwlStyle);
        var none = unchecked((int)0xFFFFFFFE); // DWMWA_COLOR_NONE
        var hr1 = DwmSetWindowAttribute(h, 34, ref none, sizeof(int)); // DWMWA_BORDER_COLOR
        var round = 2; // DWMWCP_ROUND
        var hr2 = DwmSetWindowAttribute(h, 33, ref round, sizeof(int)); // DWMWA_WINDOW_CORNER_PREFERENCE
        Win32.FrameChanged(Hwnd);
        var after = (long)GetWindowLongPtr(h, GwlStyle);
        if (stripLogs++ < 6) Log.Write($"pill: frame strip style 0x{style:X} -> 0x{after:X} dwm border hr=0x{hr1:X8} corner hr=0x{hr2:X8}");
    }

    public PillWindow()
        : base("theuth pill", WINDOW_EX_STYLE.WS_EX_NOACTIVATE, excludeFromCapture: !Flags.Shareable)
    {
        var iconFont = new FontFamily($"{NativeLook.IconFont}, {NativeLook.IconFontFallback}");
        errorIcon.FontFamily = iconFont;
        modeIcon.FontFamily = iconFont;

        var errStack = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 8, VerticalAlignment = VerticalAlignment.Center };
        errStack.Children.Add(errorIcon);
        errStack.Children.Add(errorText);
        errorRow.Child = errStack;

        var labelStack = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 5, VerticalAlignment = VerticalAlignment.Center };
        labelStack.Children.Add(modeIcon);
        labelStack.Children.Add(label);
        labelBadge.Child = labelStack;

        transcriptBubble.Child = transcript;
        statusBadge.Child = status;

        capsule.Child = new Grid { Padding = new Thickness(4, 0, 4, 0), Children = { glow, line } };
        column.Children.Add(errorRow);
        column.Children.Add(capsule);
        column.Children.Add(labelBadge);
        column.Children.Add(transcriptBubble);
        column.Children.Add(statusBadge);
        column.Children.Add(input);
        root.Child = column;

        AutomationProperties.SetAutomationId(root, "pill");
        AutomationProperties.SetName(root, "theuth pill");
        AutomationProperties.SetAutomationId(capsule, "pill-wave");
        AutomationProperties.SetAutomationId(input, "pill-input");
        AutomationProperties.SetName(input, "Ask theuth");
        AutomationProperties.SetAutomationId(transcript, "pill-transcript");
        AutomationProperties.SetAutomationId(status, "pill-status");
        AutomationProperties.SetAutomationId(errorRow, "pill-error");
        Content = root;

        input.TextChanged += (_, _) =>
        {
            if (settingText) return;
            machine.TypingEdited(input.Text);
            TypingChanged?.Invoke(input.Text);
        };
        input.KeyDown += (_, e) =>
        {
            if (e.Key == global::Windows.System.VirtualKey.Enter)
            {
                e.Handled = true;
                if (machine.CommitTyping() is { } text)
                {
                    Render();
                    machine.Dismiss(PillMetrics.SendingStays, DateTimeOffset.Now);
                    Submitted?.Invoke(text);
                }
            }
            else if (e.Key == global::Windows.System.VirtualKey.Escape)
            {
                e.Handled = true;
                if (machine.HandleEscape()) { Render(); Cancelled?.Invoke(); }
            }
        };

        frame = DispatcherQueue.CreateTimer();
        frame.Interval = TimeSpan.FromMilliseconds(16);
        frame.IsRepeating = true;
        frame.Tick += (_, _) => Tick();

        chrome = ChromeProc;
        if (!PInvoke.SetWindowSubclass(Hwnd, chrome, 0x3A5, 0)) Log.Write("pill: SetWindowSubclass failed");
        Theme.Follow(root, Retheme);
        Retheme();
        StripFrame();
    }

    /// <summary>WM_NCCALCSIZE=0 removes the 3-px WS_DLGFRAME frame; WM_HOTKEY delivers passive Esc cancel.</summary>
    private LRESULT ChromeProc(HWND h, uint msg, WPARAM w, LPARAM l, nuint id, nuint data)
    {
        if (msg == 0x0083 && w.Value != 0) return default;
        if (msg == WmHotkey && (int)w.Value == PassiveEscHotkeyId)
        {
            DispatcherQueue.TryEnqueue(HandlePassiveEscape);
            return default;
        }
        return PInvoke.DefSubclassProc(h, msg, w, l);
    }

    private void HandlePassiveEscape()
    {
        var mode = machine.Content.Mode;
        if (machine.CancelPassive())
        {
            Render();
            PassiveCancelled?.Invoke(mode);
            if (mode == PillMode.Agent) Cancelled?.Invoke();
        }
    }

    /// <summary>Return in the typed field: the trimmed text to send.</summary>
    public event Action<string>? Submitted;

    /// <summary>The field text changed by the user.</summary>
    public event Action<string>? TypingChanged;

    /// <summary>Esc while typing or during passive Agent voice hold.</summary>
    public event Action? Cancelled;

    /// <summary>Esc while passive: notifies the owning mode.</summary>
    public event Action<PillMode>? PassiveCancelled;

    /// <summary>A pending dismiss fired and the pill is gone.</summary>
    public event Action? Dismissed;

    /// <summary>A shot hook drives the pill: live controllers do not.</summary>
    public bool Probe { get; set; }

    public PillStateMachine Machine => machine;

    /// <summary>Screen rect of the pill when visible, else its bottom-centre resting anchor on the mouse monitor (for SuggestionCardWindow).</summary>
    public RECT AnchorRect
    {
        get
        {
            if (IsShown) return ScreenRect;
            var mon = MouseMonitor();
            double s = Math.Max(0.5, mon.Scale);
            var f = PillPlacement.Frame((int)Math.Ceiling(PillMetrics.MinWidth * s), (int)Math.Ceiling(PillMetrics.MinHeight * s),
                new PillWorkArea(mon.WorkArea.X, mon.WorkArea.Y, mon.WorkArea.X + mon.WorkArea.Width, mon.WorkArea.Y + mon.WorkArea.Height), s);
            return new RECT { left = f.X, top = f.Y, right = f.X + f.Width, bottom = f.Y + f.Height };
        }
    }

    protected override void OnCloseRequested() => HideNow(returnFocus: false);

    protected override void OnClosingForGood()
    {
        SetPassiveEsc(false);
        frame.Stop();
        PInvoke.RemoveWindowSubclass(Hwnd, chrome, 0x3A5);
    }

    /// <summary>Agent mode (<c>AskBarModel</c>) changed: follow it without clobbering an active Dictation or Point pill.</summary>
    public void Apply(PillSnapshot snapshot, float level)
    {
        if (Probe) return;
        if (!snapshot.IsOpen && machine.View != PillView.Hidden && machine.Content.Mode != PillMode.Agent) return;
        if (level > 0) Feed(level);
        var presentation = PillPresenter.Decide(snapshot);
        if (machine.DismissAt is not null && machine.View == PillView.Passive && machine.Content.Mode == PillMode.Agent && presentation.View == PillView.Typing)
            return; // "sending…" runs its course until AnswerCard opens or dismiss timer fires
        if (machine.View == PillView.Hidden && presentation.View != PillView.Hidden) targetMonitor = MouseMonitor();
        machine.Apply(presentation);
        if (machine.View == PillView.Typing && input.Text != snapshot.Text)
        {
            settingText = true;
            input.Text = snapshot.Text;
            input.SelectionStart = snapshot.Text.Length;
            settingText = false;
            machine.TypingEdited(snapshot.Text);
        }
        Render();
    }

    /// <summary>Dictation or Point controller drives the unified pill with a presenter decision (last caller wins).</summary>
    public void Present(PillPresentation presentation, TimeSpan? autoDismiss = null)
    {
        if (Probe) return;
        if (presentation.View == PillView.Hidden)
        {
            HideMode(presentation.Content.Mode);
            return;
        }
        bool fresh = machine.View == PillView.Hidden || machine.Content.Mode != presentation.Content.Mode || machine.View == PillView.Typing;
        if (fresh)
        {
            targetMonitor = MouseMonitor();
            machine.Show(presentation.Content);
        }
        else
        {
            machine.Show(presentation.Content);
        }
        if (autoDismiss is { } delay) machine.Dismiss(delay, DateTimeOffset.Now);
        Render();
    }

    /// <summary>Hide the pill only if <paramref name="mode"/> currently owns it (prevents stale timers from hiding a newer mode).</summary>
    public void HideMode(PillMode mode)
    {
        if (Probe) return;
        if (machine.View != PillView.Hidden && machine.Content.Mode != mode) return;
        HideNow(returnFocus: false);
    }

    /// <summary>Schedule a dismiss only if <paramref name="mode"/> currently owns the pill.</summary>
    public void DismissMode(PillMode mode, TimeSpan after)
    {
        if (Probe) return;
        if (machine.View == PillView.Hidden || machine.Content.Mode != mode) return;
        machine.Dismiss(after, DateTimeOffset.Now);
        if (after <= TimeSpan.Zero) Render();
    }

    /// <summary>Thread-safe raw mono Float32 PCM from <c>VoiceRecorder</c>: extracts 6-channel <see cref="AudioFeatures"/> for the 60 fps waveform.</summary>
    public void FeedPcm(ReadOnlySpan<float> samples, int sampleRate = AskAudio.SampleRate)
    {
        if (samples.IsEmpty || sampleRate <= 0) return;
        lock (audioLock)
        {
            features = pcmExtractor.Extract(samples, sampleRate);
            lastFeedAt = clock.Elapsed.TotalSeconds;
        }
    }

    /// <summary>Scalar 0..1 fallback (engine <c>DictationLevel</c> or synthetic probes).</summary>
    public void Feed(float level)
    {
        lock (audioLock)
        {
            features = scalarTracker.Push(new[] { level });
            lastFeedAt = clock.Elapsed.TotalSeconds;
        }
    }

    /// <summary>Probe hook: set the content directly (no live controller).</summary>
    public void ShowContent(PillContent content, bool typing = false, string typed = "")
    {
        targetMonitor = MouseMonitor();
        machine.Show(content);
        if (typing)
        {
            machine.BeginTyping("", typed);
            settingText = true;
            input.Text = typed;
            input.SelectionStart = typed.Length;
            settingText = false;
        }
        Render();
    }

    public void HideNow(bool returnFocus)
    {
        machine.Hide();
        Render();
        if (returnFocus && !previous.IsNull) Win32.Foreground(previous);
        previous = default;
    }

    /// <summary>Render the pill's XAML tree to a PNG file (evidence / visual verification).</summary>
    public async Task<bool> CapturePng(string path)
    {
        if (machine.View == PillView.Hidden) return false;
        try
        {
            await Task.Delay(60);
            await XamlPng.Write(root, path);
            return true;
        }
        catch (Exception e)
        {
            Log.Write($"pill: capture {path} failed: {e.GetType().Name}: {e.Message}");
            return false;
        }
    }

    private void Retheme()
    {
        var theme = root.ActualTheme;
        dark = Theme.Resolve(theme) == ElementTheme.Dark;
        FrameworkBackdrop.ImmersiveDark(Hwnd, theme);
        static global::Windows.UI.Color C(byte r, byte g, byte b, byte a = 255) => global::Windows.UI.Color.FromArgb(a, r, g, b);

        // Outer shell follows Windows Fluent system theme; the 180x28 waveform capsule keeps theuth's signature bone/soot + Egyptian blue glow.
        root.Background = Theme.Brush(NativeLook.SolidBackgroundBase, theme);
        root.BorderBrush = Theme.Brush(NativeLook.CardStroke, theme);
        root.BorderThickness = new Thickness(1);

        capsule.Background = new SolidColorBrush(dark ? C(0x1c, 0x19, 0x15) : C(0xf3, 0xea, 0xdf));
        capsule.BorderBrush = new SolidColorBrush(dark ? C(0x3a, 0x34, 0x2c) : C(0xd8, 0xcc, 0xb8));
        capsule.BorderThickness = new Thickness(0.75);
        glow.Stroke = new SolidColorBrush(dark ? C(0x52, 0xa2, 0xcc, 0xb0) : C(0x1d, 0x5f, 0x82, 0x90));
        glow.StrokeThickness = dark ? 2.8 : 2.0;
        line.Stroke = new SolidColorBrush(dark ? C(0xe8, 0xdc, 0xc8) : C(0x1a, 0x16, 0x12));
        line.StrokeThickness = dark ? 1.9 : 1.5;

        labelBadge.Background = Theme.Brush(NativeLook.ControlFill, theme);
        labelBadge.BorderBrush = Theme.Brush(NativeLook.ControlStroke, theme);
        labelBadge.BorderThickness = new Thickness(0.5);
        modeIcon.Foreground = Theme.Brush(NativeLook.TextSecondary, theme);
        label.Foreground = Theme.Brush(NativeLook.TextSecondary, theme);

        transcriptBubble.Background = Theme.Brush(NativeLook.ControlFill, theme);
        transcriptBubble.BorderBrush = Theme.Brush(NativeLook.ControlStroke, theme);
        transcriptBubble.BorderThickness = new Thickness(0.5);

        statusBadge.Background = Theme.Brush(NativeLook.ControlFill, theme);
        status.Foreground = Theme.Brush(NativeLook.TextSecondary, theme);

        errorRow.Background = new SolidColorBrush(dark ? C(0xe0, 0x8a, 0x2c, 0x28) : C(0xe0, 0x8a, 0x2c, 0x1c));
        errorRow.BorderBrush = Theme.Brush(NativeLook.Caution, theme);
        errorRow.BorderThickness = new Thickness(1);
        errorIcon.Foreground = Theme.Brush(NativeLook.Caution, theme);
        errorText.Foreground = Theme.Brush(NativeLook.TextPrimary, theme);

        input.Foreground = Theme.Brush(NativeLook.TextPrimary, theme);
        if (machine.View != PillView.Hidden) RenderTranscript(machine.Content, theme);
    }

    private void Tick()
    {
        var now = clock.Elapsed.TotalSeconds;
        if (stripAgain > 0 && --stripAgain == 0) StripFrame();
        if (machine.Tick(DateTimeOffset.Now))
        {
            Render();
            Dismissed?.Invoke();
            return;
        }
        if (machine.View == PillView.Hidden) return;
        AudioFeatures current;
        double age;
        lock (audioLock)
        {
            current = features;
            age = now - lastFeedAt;
        }
        var f = age > 0.25 ? AudioFeatures.Zero : current;
        engine.UpdateAt(f, machine.Content.Recording, now);
        var max = PillMetrics.CapsuleHeight / 2.0 - 3;
        var d = engine.Displacements(WaveConst.PointCount, max);
        var w = PillMetrics.CapsuleWidth - 8.0;
        var midY = PillMetrics.CapsuleHeight / 2.0;
        glow.Data = BuildBezierGeometry(d, w, midY);
        line.Data = BuildBezierGeometry(d, w, midY);
    }

    /// <summary>Smooth quadratic Bezier curve matching macOS <c>WaveformLineLayer</c> (midpoint control smoothing).</summary>
    private static PathGeometry BuildBezierGeometry(double[] displacements, double width, double centerY)
    {
        var geom = new PathGeometry();
        int n = displacements.Length;
        if (n < 3) return geom;
        var pts = new Point[n];
        for (int i = 0; i < n; i++) pts[i] = new Point(width * i / (n - 1), centerY + displacements[i]);
        var fig = new PathFigure { StartPoint = pts[0], IsClosed = false, IsFilled = false };
        for (int i = 1; i < n - 1; i++)
        {
            var mid = new Point((pts[i].X + pts[i + 1].X) * 0.5, (pts[i].Y + pts[i + 1].Y) * 0.5);
            fig.Segments.Add(new QuadraticBezierSegment { Point1 = pts[i], Point2 = mid });
        }
        fig.Segments.Add(new LineSegment { Point = pts[n - 1] });
        geom.Figures.Add(fig);
        return geom;
    }

    private void Render()
    {
        var c = machine.Content;
        var view = machine.View;
        if (view == PillView.Hidden)
        {
            SetPassiveEsc(false);
            frame.Stop();
            if (shownView != PillView.Hidden) HideWindow();
            shownView = PillView.Hidden;
            targetMonitor = null;
            engine.Reset();
            lock (audioLock)
            {
                scalarTracker.Reset();
                pcmExtractor.Reset();
                features = AudioFeatures.Zero;
            }
            return;
        }
        var theme = root.ActualTheme;
        var error = !string.IsNullOrEmpty(c.Error);
        errorRow.Visibility = error ? Visibility.Visible : Visibility.Collapsed;
        errorText.Text = c.Error ?? "";
        capsule.Visibility = error ? Visibility.Collapsed : Visibility.Visible;

        bool showLabel = !error && c.Label.Length > 0;
        labelBadge.Visibility = showLabel ? Visibility.Visible : Visibility.Collapsed;
        if (showLabel)
        {
            modeIcon.Glyph = c.Mode switch
            {
                PillMode.Dictation => NativeLook.Glyph.Microphone,
                PillMode.Point => NativeLook.Glyph.Camera,
                _ => "\uE8BD", // Message (chat bubble in Segoe Fluent Icons / MDL2)
            };
            label.Text = c.Label;
        }

        var joined = PillText.Join(c.Finals, c.Partial);
        bool showTranscript = !error && joined.Length > 0 && view != PillView.Typing;
        transcriptBubble.Visibility = showTranscript ? Visibility.Visible : Visibility.Collapsed;
        if (showTranscript) RenderTranscript(c, theme);

        bool showStatus = !error && !string.IsNullOrEmpty(c.Status);
        statusBadge.Visibility = showStatus ? Visibility.Visible : Visibility.Collapsed;
        status.Text = c.Status ?? "";

        input.Visibility = view == PillView.Typing ? Visibility.Visible : Visibility.Collapsed;
        input.PlaceholderText = machine.Placeholder;

        AutomationProperties.SetName(root, $"theuth pill: {(error ? c.Error : joined.Length > 0 ? joined : c.Status ?? (c.Recording ? "listening" : "idle"))}");
        if (shownView == PillView.Hidden) StripFrame();
        Place();

        // Register passive Esc only during passive Agent voice holds (PointController owns Esc during Point/Command/Dictate).
        SetPassiveEsc(!Probe && view == PillView.Passive && c.Mode == PillMode.Agent && c.Recording);

        if (view == PillView.Typing && shownView != PillView.Typing)
        {
            var fg = PInvoke.GetForegroundWindow();
            if (!fg.IsNull && !Win32.IsOurs(fg)) previous = fg;
            Win32.SetExStyle(Hwnd, Win32.ExStyle(Hwnd) & ~WINDOW_EX_STYLE.WS_EX_NOACTIVATE);
            ShowActive();
            input.Focus(FocusState.Programmatic);
        }
        else if (view != PillView.Typing && shownView != view)
        {
            Win32.SetExStyle(Hwnd, Win32.ExStyle(Hwnd) | WINDOW_EX_STYLE.WS_EX_NOACTIVATE);
            ShowPassive();
        }
        else if (shownView == PillView.Hidden) ShowPassive();

        shownView = view;
        StripFrame();
        stripAgain = 12; // re-strip ~200 ms later: WinUI re-applies presenter style after a show
        frame.Start();
    }

    private void RenderTranscript(PillContent c, ElementTheme theme)
    {
        transcript.Inlines.Clear();
        if (c.Finals.Length > 0)
            transcript.Inlines.Add(new Run { Text = c.Finals, Foreground = Theme.Brush(NativeLook.TextPrimary, theme) });
        var sep = PillText.Separator(c.Finals, c.Partial);
        if (sep.Length > 0)
            transcript.Inlines.Add(new Run { Text = sep, Foreground = Theme.Brush(NativeLook.TextPrimary, theme) });
        if (c.Partial.Length > 0)
            transcript.Inlines.Add(new Run { Text = c.Partial, Foreground = Theme.Brush(NativeLook.TextTertiary, theme) });
    }

    private void SetPassiveEsc(bool want)
    {
        if (want == passiveEscRegistered) return;
        if (want)
        {
            passiveEscRegistered = PInvoke.RegisterHotKey(Hwnd, PassiveEscHotkeyId, HOT_KEY_MODIFIERS.MOD_NOREPEAT, VkEscape);
            if (!passiveEscRegistered) Log.Write("pill: passive Esc RegisterHotKey failed (another surface may hold it)");
        }
        else
        {
            PInvoke.UnregisterHotKey(Hwnd, PassiveEscHotkeyId);
            passiveEscRegistered = false;
        }
    }

    private static ScreenMonitor MouseMonitor()
    {
        var all = ScreenMonitor.All();
        return PInvoke.GetCursorPos(out var pt) ? ScreenMonitor.At(all, pt.X, pt.Y) : ScreenMonitor.At(all, 0, 0);
    }

    private void Place()
    {
        root.Measure(new Size(double.PositiveInfinity, double.PositiveInfinity));
        var mon = targetMonitor ?? MouseMonitor();
        double scale = Math.Max(0.5, mon.Scale);
        var size = root.DesiredSize;
        var f = PillPlacement.Frame((int)Math.Ceiling(size.Width * scale), (int)Math.Ceiling(size.Height * scale),
            new PillWorkArea(mon.WorkArea.X, mon.WorkArea.Y, mon.WorkArea.X + mon.WorkArea.Width, mon.WorkArea.Y + mon.WorkArea.Height), scale);
        Place(new RectInt32(f.X, f.Y, f.Width, f.Height));
    }
}
