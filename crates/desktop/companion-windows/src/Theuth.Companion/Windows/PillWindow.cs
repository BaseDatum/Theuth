using Microsoft.UI.Dispatching;
using Microsoft.UI.Windowing;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml;
using System.ComponentModel;
using Theuth.Companion.Core;
using Theuth.Companion.Interop;
using Theuth.Companion.Rpc;
using Windows.Graphics;
using Windows.Win32.Foundation;
using Windows.Win32.UI.Shell;
using Windows.Win32.UI.WindowsAndMessaging;
using Windows.Win32;

namespace Theuth.Companion.Ui;

/// <summary>
/// 01a24f13-a2b8 stage 3 — the Mac's bottom-centre dictation/agent pill (PillPanel / PillView) behind <see cref="RailCapsuleInstall.Enabled"/>.
/// Every decision is Core (<see cref="PillStateMachine"/>, <see cref="PillPresenter"/>, <see cref="PillPlacement"/>, <see cref="WaveformEngine"/>); this window
/// draws it: a 180x28 capsule with the 56-point waveform, the label, the transcript, the status and the typed-input field. It is a
/// <c>WS_EX_NOACTIVATE</c> topmost tool window that never takes the foreground, except while the typed-input view is up (the style is cleared then
/// and the previous foreground is handed back on close — the Mac's <c>allowsKey</c>). The audio level comes from the engine's DictationLevel
/// through the Ask bar model; this window captures nothing. UIA: <c>pill</c>, <c>pill-wave</c>, <c>pill-input</c>, <c>pill-transcript</c>, <c>pill-status</c>, <c>pill-error</c>.
/// </summary>
internal sealed class PillWindow : ToolWindow
{
    private readonly PillStateMachine machine = new();
    private readonly WaveformEngine engine = new();
    private readonly AudioFeatureTracker tracker = new();
    private readonly System.Diagnostics.Stopwatch clock = System.Diagnostics.Stopwatch.StartNew();
    private readonly DispatcherQueueTimer frame;
    private readonly Border root = new() { CornerRadius = new CornerRadius(16), Padding = new Thickness(12) };
    private readonly StackPanel column = new() { Spacing = 8, HorizontalAlignment = HorizontalAlignment.Center };
    private readonly Border capsule = new() { Width = PillMetrics.CapsuleWidth, Height = PillMetrics.CapsuleHeight, CornerRadius = new CornerRadius(PillMetrics.CapsuleHeight / 2.0) };
    private readonly Microsoft.UI.Xaml.Shapes.Polyline glow = new() { StrokeThickness = 2.8, StrokeStartLineCap = PenLineCap.Round, StrokeEndLineCap = PenLineCap.Round, StrokeLineJoin = PenLineJoin.Round };
    private readonly Microsoft.UI.Xaml.Shapes.Polyline line = new() { StrokeThickness = 1.9, StrokeStartLineCap = PenLineCap.Round, StrokeEndLineCap = PenLineCap.Round, StrokeLineJoin = PenLineJoin.Round };
    private readonly Border errorRow = new() { CornerRadius = new CornerRadius(10), Padding = new Thickness(14, 8, 14, 8), MaxWidth = 320, Visibility = Visibility.Collapsed };
    private readonly TextBlock errorText = new() { FontSize = 12, TextWrapping = TextWrapping.Wrap };
    private readonly TextBlock label = new() { FontSize = 11, HorizontalAlignment = HorizontalAlignment.Center, Opacity = 0.7 };
    private readonly TextBlock transcript = new() { FontSize = 13, MaxWidth = PillMetrics.MaxTranscriptWidth, TextWrapping = TextWrapping.Wrap, MaxLines = 6, TextAlignment = TextAlignment.Center };
    private readonly TextBlock status = new() { FontSize = 11.5, HorizontalAlignment = HorizontalAlignment.Center, Opacity = 0.7 };
    private readonly TextBox input = new() { Width = PillMetrics.TypingWidth, FontSize = 13, Visibility = Visibility.Collapsed };
    private AudioFeatures features = AudioFeatures.Zero;
    private double lastFeedAt = double.NegativeInfinity;
    private bool settingText;
    private bool dark;
    private HWND previous;
    private readonly SUBCLASSPROC chrome; // referenced for the window's lifetime
    private PillView shownView = PillView.Hidden;
    private int stripLogs;
    private int stripAgain;

    [System.Runtime.InteropServices.DllImport("user32.dll", EntryPoint = "GetWindowLongPtrW")] private static extern nint GetWindowLongPtr(nint hWnd, int index);
    [System.Runtime.InteropServices.DllImport("user32.dll", EntryPoint = "SetWindowLongPtrW")] private static extern nint SetWindowLongPtr(nint hWnd, int index, nint value);
    [System.Runtime.InteropServices.DllImport("dwmapi.dll")] private static extern int DwmSetWindowAttribute(nint hWnd, int attribute, ref int value, int size);

    /// <summary>The borderless overlapped window keeps WS_DLGFRAME: a white 3-px frame that also eats the client area. The pill takes no frame: caption, dialog frame, border, sizing frame and system-menu bits off, the DWM border colour none, rounded corners.</summary>
    private void StripFrame()
    {
        const int GwlStyle = -16;
        nint h = WinRT.Interop.WindowNative.GetWindowHandle(this);
        var style = (long)GetWindowLongPtr(h, GwlStyle); // WS_DLGFRAME stays set (the presenter keeps it): only the WM_NCCALCSIZE answer removes the frame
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
        errorRow.Child = errorText;
        capsule.Child = new Grid { Padding = new Thickness(4, 0, 4, 0), Children = { glow, line } };
        column.Children.Add(errorRow);
        column.Children.Add(capsule);
        column.Children.Add(label);
        column.Children.Add(transcript);
        column.Children.Add(status);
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
        Retheme();
        StripFrame();
    }

    /// <summary>WM_NCCALCSIZE answered with 0 makes the client area the whole window: no 3-px WS_DLGFRAME frame, nothing clipped.</summary>
    private LRESULT ChromeProc(HWND h, uint msg, WPARAM w, LPARAM l, nuint id, nuint data) =>
        msg == 0x0083 && w.Value != 0 ? default : PInvoke.DefSubclassProc(h, msg, w, l);

    /// <summary>Return in the typed field: the trimmed text to send.</summary>
    public event Action<string>? Submitted;

    /// <summary>The field text changed by the user.</summary>
    public event Action<string>? TypingChanged;

    /// <summary>Esc while typing.</summary>
    public event Action? Cancelled;

    /// <summary>A pending dismiss fired and the pill is gone (the Ask bar closes with it).</summary>
    public event Action? Dismissed;

    /// <summary>A shot hook drives the pill: the Ask bar model does not.</summary>
    public bool Probe { get; set; }

    public PillStateMachine Machine => machine;

    protected override void OnCloseRequested() => HideNow(returnFocus: false);

    /// <summary>The Ask bar model changed: follow it.</summary>
    public void Apply(PillSnapshot snapshot, float level)
    {
        if (Probe) return;
        Feed(level);
        var presentation = PillPresenter.Decide(snapshot);
        if (machine.DismissAt is not null && machine.View == PillView.Passive && presentation.View == PillView.Typing) return; // "sending…" runs its course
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

    /// <summary>A scalar 0..1 level (the engine's DictationLevel peak): the waveform's input.</summary>
    public void Feed(float level)
    {
        features = tracker.Push(new[] { level });
        lastFeedAt = clock.Elapsed.TotalSeconds;
    }

    /// <summary>Probe hook: set the content directly (no Ask bar model).</summary>
    public void ShowContent(PillContent content, bool typing = false, string typed = "")
    {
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

    private void Retheme()
    {
        dark = Theme.Resolve(ElementTheme.Default) == ElementTheme.Dark;
        global::Windows.UI.Color C(byte r, byte g, byte b, byte a = 255) => global::Windows.UI.Color.FromArgb(a, r, g, b);
        var ink = dark ? C(0xe8, 0xdc, 0xc8) : C(0x1a, 0x16, 0x12);
        root.Background = new SolidColorBrush(dark ? C(0x1c, 0x19, 0x15) : C(0xf3, 0xea, 0xdf));
        root.BorderBrush = new SolidColorBrush(dark ? C(0x3a, 0x34, 0x2c) : C(0xd8, 0xcc, 0xb8));
        root.BorderThickness = new Thickness(1);
        capsule.Background = new SolidColorBrush(dark ? C(0x2a, 0x26, 0x20) : C(0xe8, 0xdc, 0xc8));
        glow.Stroke = new SolidColorBrush(dark ? C(0x52, 0xa2, 0xcc, 0xb0) : C(0x1d, 0x5f, 0x82, 0xa0));
        line.Stroke = new SolidColorBrush(ink);
        errorRow.Background = new SolidColorBrush(C(0xe0, 0x8a, 0x2c, 0x24));
        errorRow.BorderBrush = new SolidColorBrush(C(0xe0, 0x8a, 0x2c, 0x60));
        errorRow.BorderThickness = new Thickness(1);
        foreach (var t in new[] { errorText, label, transcript, status }) t.Foreground = new SolidColorBrush(ink);
        input.Foreground = new SolidColorBrush(ink);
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
        var f = now - lastFeedAt > 0.25 ? AudioFeatures.Zero : features;
        engine.UpdateAt(f, machine.Content.Recording, now);
        var max = PillMetrics.CapsuleHeight / 2.0 - 3;
        var d = engine.Displacements(WaveConst.PointCount, max);
        var w = PillMetrics.CapsuleWidth - 8.0;
        var pts = new PointCollection();
        for (var i = 0; i < d.Length; i++) pts.Add(new global::Windows.Foundation.Point(w * i / (d.Length - 1), PillMetrics.CapsuleHeight / 2.0 + d[i]));
        glow.Points = pts;
        var pts2 = new PointCollection();
        foreach (var p in pts) pts2.Add(p);
        line.Points = pts2;
    }

    private void Render()
    {
        var c = machine.Content;
        var view = machine.View;
        if (view == PillView.Hidden)
        {
            frame.Stop();
            if (shownView != PillView.Hidden) HideWindow();
            shownView = PillView.Hidden;
            engine.Reset();
            tracker.Reset();
            features = AudioFeatures.Zero;
            return;
        }
        var error = !string.IsNullOrEmpty(c.Error);
        errorRow.Visibility = error ? Visibility.Visible : Visibility.Collapsed;
        errorText.Text = "\u26A0  " + c.Error;
        capsule.Visibility = error ? Visibility.Collapsed : Visibility.Visible;
        label.Visibility = !error && c.Label.Length > 0 ? Visibility.Visible : Visibility.Collapsed;
        label.Text = c.Label;
        var text = PillText.Join(c.Finals, c.Partial);
        transcript.Visibility = !error && text.Length > 0 && view != PillView.Typing ? Visibility.Visible : Visibility.Collapsed;
        transcript.Text = text;
        status.Visibility = !error && !string.IsNullOrEmpty(c.Status) ? Visibility.Visible : Visibility.Collapsed;
        status.Text = c.Status ?? "";
        input.Visibility = view == PillView.Typing ? Visibility.Visible : Visibility.Collapsed;
        input.PlaceholderText = machine.Placeholder;
        AutomationProperties.SetName(root, $"theuth pill: {(error ? c.Error : text.Length > 0 ? text : c.Status ?? (c.Recording ? "listening" : "idle"))}");
        if (shownView == PillView.Hidden) StripFrame();
        Place();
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
        stripAgain = 12; // and again ~200 ms later: WinUI re-applies its presenter style after a show
        frame.Start();
    }

    private void Place()
    {
        root.Measure(new global::Windows.Foundation.Size(double.PositiveInfinity, double.PositiveInfinity));
        var scale = Scale;
        var size = root.DesiredSize;
        var area = DisplayArea.Primary.WorkArea;
        var f = PillPlacement.Frame((int)Math.Ceiling(size.Width * scale), (int)Math.Ceiling(size.Height * scale), new PillWorkArea(area.X, area.Y, area.X + area.Width, area.Y + area.Height), scale);
        Place(new global::Windows.Graphics.RectInt32(f.X, f.Y, f.Width, f.Height));
    }
}
