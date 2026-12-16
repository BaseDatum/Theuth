using Microsoft.UI.Windowing;
using Microsoft.UI.Xaml;
using Theuth.Companion.Core;
using Theuth.Companion.Interop;
using Windows.Graphics;
using Windows.Win32;
using Windows.Win32.Foundation;
using Windows.Win32.UI.Shell;
using Windows.Win32.UI.WindowsAndMessaging;

namespace Theuth.Companion.Ui;

/// <summary>
/// A borderless, topmost, no-taskbar WinUI window — the rail, the Attention panel, the legend, the peek card and the
/// tray menu's host (design 134 §4.1–4.2, spike S1): an <see cref="OverlappedPresenter"/> without border and title bar,
/// <c>IsShownInSwitchers = false</c>, <c>WS_EX_TOOLWINDOW | WS_EX_TOPMOST</c> (+ the caller's ex-styles) set before the first
/// show, a <c>SetWindowSubclass</c> on the top-level HWND installed before <c>SetPresenter</c>/<c>MoveAndResize</c> that answers
/// <c>WM_GETMINMAXINFO</c> with the requested size (else Windows clamps a frameless top-level to 136 px, A6) and reports
/// <c>WM_ACTIVATE</c>; <c>WDA_EXCLUDEFROMCAPTURE</c> unless <c>--shareable</c> (C11). Closing hides it (Alt+F4 must not
/// destroy a window the companion reuses) until the app quits.
/// </summary>
internal abstract partial class ToolWindow : Window
{
    private const nuint SubclassId = 0x134;
    private readonly SUBCLASSPROC subclass; // referenced for the window's lifetime
    private readonly OverlappedPresenter presenter;
    private int minWidth = 1;
    private int minHeight = 1;
    private bool minimumLogged;
    private bool noNonClient;
    private WindowChrome frameChrome = new(WindowBorder.SystemDefault, WindowCorners.SystemDefault, NonClientInset: 3);
    private double lastScale = 1;
    private readonly CaptureAffinityGate captureGate;

    [System.Runtime.InteropServices.StructLayout(System.Runtime.InteropServices.LayoutKind.Sequential)]
    private struct StyleStruct
    {
        public uint StyleOld;
        public uint StyleNew;
    }

    /// <summary>01a24f60-3bfd: a window shaped by <c>SetWindowRgn</c> that floats on nothing (the rail): no non-client frame (its style bits are cleared and
    /// <c>WM_NCCALCSIZE</c> keeps the client area equal to the window, so XAML content and the region share one origin), and the DWM border colour and
    /// corner preference from <paramref name="chrome"/>. Call from the derived constructor, before the first show.</summary>
    protected void UseChrome(WindowChrome chrome)
    {
        frameChrome = chrome;
        noNonClient = chrome.NonClientInset == 0;
        Win32.SetStyle(Hwnd, frameChrome.FrameStyle(Win32.Style(Hwnd)));
        Shape.ApplyChrome(Hwnd, chrome, Title);
        Win32.FrameChanged(Hwnd);
    }

    /// <summary>01a24f80-0578: the OverlappedPresenter puts <c>WS_DLGFRAME | WS_SYSMENU</c> back when it applies itself on a show (the 3bfd diag still read
    /// <c>style=0x14480000</c> with only <c>WM_NCCALCSIZE</c> hiding the frame). Every style change of a chrome-less window now goes through
    /// <c>WM_STYLECHANGING</c> (see <see cref="SubclassProc"/>), and this re-checks the live style after a show or a move and logs the one case that slips past.</summary>
    private void KeepFrameStyleCleared()
    {
        if (!noNonClient) return;
        uint now = Win32.Style(Hwnd);
        uint want = frameChrome.FrameStyle(now);
        if (want == now) return;
        Win32.SetStyle(Hwnd, want);
        Win32.FrameChanged(Hwnd);
        Log.Write($"{Title}: frame style 0x{now:X8} -> 0x{want:X8} (re-cleared after the presenter)");
    }

    protected ToolWindow(string title, WINDOW_EX_STYLE extra, bool excludeFromCapture)
    {
        Title = title;
        Hwnd = Win32.Hwnd(this);
        subclass = SubclassProc;
        if (!PInvoke.SetWindowSubclass(Hwnd, subclass, SubclassId, 0)) Log.Write($"{title}: SetWindowSubclass failed {Win32.LastError()}");
        lastScale = Win32.Scale(Hwnd);
        presenter = OverlappedPresenter.Create();
        presenter.SetBorderAndTitleBar(false, false);
        presenter.IsResizable = false;
        presenter.IsMaximizable = false;
        presenter.IsMinimizable = false;
        presenter.IsAlwaysOnTop = true;
        AppWindow.SetPresenter(presenter);
        AppWindow.IsShownInSwitchers = false;
        Win32.SetExStyle(Hwnd, Win32.ExStyle(Hwnd) | WINDOW_EX_STYLE.WS_EX_TOOLWINDOW | WINDOW_EX_STYLE.WS_EX_TOPMOST | extra);
        if (extra.HasFlag(WINDOW_EX_STYLE.WS_EX_LAYERED))
        {
            PInvoke.SetLayeredWindowAttributes(Hwnd, default, 255, LAYERED_WINDOW_ATTRIBUTES_FLAGS.LWA_ALPHA);
        }
        Win32.FrameChanged(Hwnd);
        ExcludedFromCapture = excludeFromCapture;
        captureGate = new CaptureAffinityGate(excludeFromCapture);
        if (excludeFromCapture && !PInvoke.SetWindowDisplayAffinity(Hwnd, WINDOW_DISPLAY_AFFINITY.WDA_EXCLUDEFROMCAPTURE))
        {
            Log.Write($"{title}: SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE) failed {Win32.LastError()}");
        }
        // If the Island Eye already toggled capture visibility before this surface was constructed, defer syncing until first show (no DWM ghost).
        if (!Flags.Shareable && excludeFromCapture && !EyeHidden)
        {
            captureGate.Request(hidden: false, shown: false);
        }
        AppWindow.Closing += (_, e) =>
        {
            if (AllowClose) return;
            e.Cancel = true;
            OnCloseRequested();
        };
        lock (Live) Live.Add(this);
        Closed += (_, _) => { lock (Live) Live.Remove(this); };
    }

    /// <summary>Every tool window not closed yet (153 W153D-R3: windows created after the surfaces — the answer card, the suggestion card,
    /// the Ask bar — were never closed for good at quit, their Closing cancelled Application.Exit and the process stayed alive).</summary>
    private static readonly List<ToolWindow> Live = new();

    /// <summary>Non-ToolWindow companion surfaces (e.g. <see cref="Settings.SettingsWindow"/>) that follow the Island Eye toggle.</summary>
    private static readonly List<Action<bool>> CaptureTargets = new();

    /// <summary>Current companion-wide capture exclusion state driven by the Island Eye (always false under <c>--shareable</c>).</summary>
    public static bool EyeHidden { get; private set; } = !Flags.Shareable;

    /// <summary>Registers a non-<see cref="ToolWindow"/> companion surface to follow the Island Eye toggle; returns an unregister callback.</summary>
    public static Action RegisterCaptureTarget(Action<bool> onEyeChanged)
    {
        lock (CaptureTargets) CaptureTargets.Add(onEyeChanged);
        return () => { lock (CaptureTargets) CaptureTargets.Remove(onEyeChanged); };
    }

    /// <summary>
    /// Updates <c>WDA_EXCLUDEFROMCAPTURE</c> across all live <see cref="ToolWindow"/>s (except an optional caller-managed HWND such as the
    /// Island itself) and every registered external surface (e.g. SettingsWindow), matching macOS's <c>IslandPanel.setEye</c>.
    /// Uses each window's <see cref="CaptureAffinityGate"/> so never-shown windows defer the change until first show (no DWM white ghost).
    /// </summary>
    public static void SetAllHiddenFromCapture(bool hidden, HWND except = default)
    {
        bool effective = hidden && !Flags.Shareable;
        EyeHidden = effective;
        ToolWindow[] open;
        lock (Live) open = Live.ToArray();
        int count = 0;
        foreach (var w in open)
        {
            if (!except.IsNull && w.Hwnd == except) continue;
            w.SetCaptureExcluded(effective);
            count++;
        }
        Action<bool>[] targets;
        lock (CaptureTargets) targets = CaptureTargets.ToArray();
        foreach (var t in targets)
        {
            try { t(effective); count++; }
            catch (Exception e) { Log.Write($"eye: capture target failed: {e.GetType().Name}: {e.Message}"); }
        }
        Log.Write($"eye: capture affinity → {(effective ? "exclude" : "none")} across {count} companion window(s)");
    }

    /// <summary>Sets this window's capture exclusion through <see cref="CaptureAffinityGate"/> (ghost-safe).</summary>
    public void SetCaptureExcluded(bool hidden)
    {
        bool effective = hidden && !Flags.Shareable;
        if (captureGate.Request(effective, IsShown)) ApplyCaptureAffinity(effective);
    }

    private void ApplyCaptureAffinity(bool exclude)
    {
        if (!PInvoke.SetWindowDisplayAffinity(Hwnd, exclude ? WINDOW_DISPLAY_AFFINITY.WDA_EXCLUDEFROMCAPTURE : WINDOW_DISPLAY_AFFINITY.WDA_NONE))
        {
            Log.Write($"{Title}: SetWindowDisplayAffinity({(exclude ? "exclude" : "none")}) failed {Win32.LastError()}");
        }
    }

    /// <summary>The app quits: every tool window still open is closed for good (idempotent; a failure is logged and the rest go on).</summary>
    public static void CloseAllForGood()
    {
        ToolWindow[] open;
        lock (Live) open = Live.ToArray();
        foreach (var w in open)
        {
            try { w.CloseForGood(); }
            catch (Exception e) { Log.Write($"{w.Title}: CloseForGood at quit failed: {e.GetType().Name}: {e.Message}"); }
        }
        if (open.Length > 0) Log.Write($"quit: {open.Length} tool window(s) closed for good");
    }

    public HWND Hwnd { get; }

    public bool ExcludedFromCapture { get; }

    /// <summary>Set when the app quits: closing then really closes.</summary>
    public bool AllowClose { get; set; }

    private bool closedForGood;

    public bool IsShown => AppWindow.IsVisible;

    public double Scale => Win32.Scale(Hwnd);

    public RECT ScreenRect => Win32.Rect(Hwnd);

    /// <summary>Alt+F4 or a close request: hide by default.</summary>
    protected virtual void OnCloseRequested() => AppWindow.Hide();

    /// <summary><c>WM_ACTIVATE</c>, after the default handling. <paramref name="other"/>: the window losing or gaining activation.</summary>
    protected virtual void OnActivate(bool active, HWND other) { }

    /// <summary>Moves and sizes in physical pixels (<c>MoveAndResize</c> is physical, A6), lowering the minimum track size first.</summary>
    public void Place(RectInt32 r)
    {
        minWidth = Math.Max(1, r.Width);
        minHeight = Math.Max(1, r.Height);
        try
        {
            presenter.PreferredMinimumWidth = minWidth;
            presenter.PreferredMinimumHeight = minHeight;
        }
        catch (Exception e) when (!minimumLogged)
        {
            minimumLogged = true;
            Log.Write($"{Title}: PreferredMinimumWidth/Height failed hr=0x{e.HResult:X8} {e.Message}");
        }
        AppWindow.MoveAndResize(r);
        KeepFrameStyleCleared();
    }

    /// <summary><c>WM_DPICHANGED</c> with a real scale change (the window moved to a monitor of another scale, or the scale was changed in Settings), after the
    /// default handling: a window whose geometry is computed in epx × scale lays itself out again (the island does the same in <c>DisplayChanged</c>).</summary>
    protected virtual void OnDpiChanged() { }

    /// <summary>Runs just before every show (<see cref="ShowPassive"/> and <see cref="ShowActive"/>). Applies any pending capture-affinity EXCLUDE; the island overrides with its own gate.</summary>
    protected virtual void OnBeforeShow()
    {
        if (captureGate.BeforeShow() is { } before) ApplyCaptureAffinity(before);
    }

    /// <summary>Runs just after every show. Applies any pending capture-affinity change and marks the window shown; the island overrides with its own gate.</summary>
    protected virtual void OnAfterShow()
    {
        if (captureGate.Shown() is { } after) ApplyCaptureAffinity(after);
    }

    // ShowPassive/ShowActive stay public for other windows; every show runs the hooks above (Core.ShowHooks fixes the order), so the
    // island's affinity is applied by the hooks and no caller can show it around the capture-affinity gate (01a24f13-a183).

    /// <summary>On screen without taking the foreground (<c>AppWindow.Show(false)</c>, never <c>Activate()</c>).</summary>
    public void ShowPassive()
    {
        ShowHooks.Run(OnBeforeShow, () => AppWindow.Show(false), OnAfterShow);
        KeepFrameStyleCleared();
    }

    /// <summary>Shown and activated (<c>AppWindow.Show(true)</c> + <c>SetForegroundWindow</c>, spike S3). False when Windows refused the foreground.</summary>
    public bool ShowActive()
    {
        ShowHooks.Run(OnBeforeShow, () => AppWindow.Show(true), OnAfterShow);
        KeepFrameStyleCleared();
        bool ok = PInvoke.SetForegroundWindow(Hwnd);
        return ok || PInvoke.GetForegroundWindow() == Hwnd;
    }

    public void HideWindow() => AppWindow.Hide();

    public bool IsForeground => PInvoke.GetForegroundWindow() == Hwnd;

    private LRESULT SubclassProc(HWND h, uint msg, WPARAM w, LPARAM l, nuint id, nuint data)
    {
        if (msg == PInvoke.WM_GETMINMAXINFO)
        {
            var r = PInvoke.DefSubclassProc(h, msg, w, l);
            unsafe
            {
                var mmi = (MINMAXINFO*)l.Value;
                mmi->ptMinTrackSize = new System.Drawing.Point(minWidth, minHeight);
            }
            return r;
        }
        if (msg == 0x0083 /* WM_NCCALCSIZE */ && noNonClient) return default; // client == window: no frame area, wParam TRUE or FALSE
        if (msg == 0x007C /* WM_STYLECHANGING */ && noNonClient && unchecked((nint)w.Value) == -16 /* GWL_STYLE */)
        {
            unsafe
            {
                var ss = (StyleStruct*)l.Value;
                ss->StyleNew = frameChrome.FrameStyle(ss->StyleNew); // whoever sets the style (the presenter included), the frame bits stay off
            }
            return default;
        }
        if (msg == 0x02E0 /* WM_DPICHANGED */)
        {
            var r = PInvoke.DefSubclassProc(h, msg, w, l);
            try
            {
                double s = RailDpi.ScaleOf((uint)(w.Value & 0xFFFF)); // the new DPI is in the low word of wParam
                if (RailDpi.NeedsRelayout(lastScale, s))
                {
                    Log.Write($"{Title}: scale {lastScale:0.##} -> {s:0.##} (WM_DPICHANGED)");
                    lastScale = s;
                    OnDpiChanged();
                }
            }
            catch (Exception e)
            {
                Log.Write($"{Title}: WM_DPICHANGED handler failed: {e.GetType().Name}: {e.Message}");
            }
            return r;
        }
        if (msg == PInvoke.WM_ACTIVATE)
        {
            var r = PInvoke.DefSubclassProc(h, msg, w, l);
            try
            {
                OnActivate((w.Value & 0xFFFF) != PInvoke.WA_INACTIVE, (HWND)l.Value);
            }
            catch (Exception e)
            {
                Log.Write($"{Title}: WM_ACTIVATE handler failed: {e.GetType().Name}: {e.Message}");
            }
            return r;
        }
        return PInvoke.DefSubclassProc(h, msg, w, l);
    }

    /// <summary>Before the window is destroyed at quit: detach what must not outlive it (W6: the system backdrop controller).</summary>
    protected virtual void OnClosingForGood() { }

    /// <summary>The app quits: really close (removes the subclass first).</summary>
    public void CloseForGood()
    {
        if (closedForGood) return;
        closedForGood = true;
        AllowClose = true;
        try { OnClosingForGood(); }
        catch (Exception e) { Log.Write($"{Title}: OnClosingForGood failed: {e.GetType().Name}: {e.Message}"); }
        PInvoke.RemoveWindowSubclass(Hwnd, subclass, SubclassId);
        Close();
    }
}