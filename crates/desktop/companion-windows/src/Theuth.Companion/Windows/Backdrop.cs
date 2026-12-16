using Microsoft.UI.Composition;
using Microsoft.UI.Composition.SystemBackdrops;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Media;
using WinRT;

namespace Theuth.Companion.Ui;

/// <summary>
/// 149 NATIVE: the framework-managed system backdrop for a window that IS activated (the panels, the legend): <c>Window.SystemBackdrop</c>
/// with <see cref="MicaBackdrop"/> (Acrylic where Mica is unsupported). The framework reads the content's <c>ActualTheme</c> for the material
/// and handles "Transparency effects" off itself; the manual controller below stays for the never-activated rail (A7).
/// </summary>
internal static class FrameworkBackdrop
{
    private const uint DwmwaUseImmersiveDarkMode = 20;

    /// <summary>Sets <c>Window.SystemBackdrop</c>; returns the material name ("mica-base", "acrylic-base", "none").</summary>
    public static string Apply(Window window, string who)
    {
        try
        {
            if (Supported(MicaController.IsSupported)) { window.SystemBackdrop = new MicaBackdrop { Kind = MicaKind.Base }; Log.Write($"{who}: framework backdrop mica-base"); return "mica-base"; }
            if (Supported(DesktopAcrylicController.IsSupported)) { window.SystemBackdrop = new DesktopAcrylicBackdrop(); Log.Write($"{who}: framework backdrop acrylic-base"); return "acrylic-base"; }
        }
        catch (Exception e)
        {
            Log.Write($"{who}: framework backdrop FAILED hr=0x{e.HResult:X8} {e.GetType().Name}: {e.Message} — solid surface");
        }
        return "none";
    }

    /// <summary>DWM's own dark-mode flag for the HWND (title bar / the material's tint on Win32 surfaces) — set from the element theme.</summary>
    public static void ImmersiveDark(Windows.Win32.Foundation.HWND hwnd, ElementTheme theme)
    {
        nint h;
        unsafe { h = (nint)hwnd.Value; }
        ImmersiveDark(h, theme);
    }

    /// <summary>DWM's own dark-mode flag for a raw HWND handle (e.g. <see cref="Settings.SettingsWindow"/>).</summary>
    public static void ImmersiveDark(nint hwnd, ElementTheme theme)
    {
        int dark = Theme.Resolve(theme) == ElementTheme.Dark ? 1 : 0;
        _ = DwmSetWindowAttribute(hwnd, DwmwaUseImmersiveDarkMode, ref dark, sizeof(int));
    }

    private static bool Supported(Func<bool> probe)
    {
        try { return probe(); }
        catch (Exception) { return false; }
    }

    [System.Runtime.InteropServices.DllImport("dwmapi.dll")]
    private static extern int DwmSetWindowAttribute(nint hwnd, uint attribute, ref int value, uint size);
}

/// <summary>Which material a <see cref="Backdrop"/> wants (design 134 A7, §4.1–4.2).</summary>
internal enum BackdropKind
{
    /// <summary>The rail: <c>DesktopAcrylicController</c>, <c>DesktopAcrylicKind.Thin</c>.</summary>
    AcrylicThin,
    /// <summary>The panel: <c>MicaController</c> Base, falling back to <c>DesktopAcrylicController</c> Base where Mica is unsupported.</summary>
    MicaBase,
}

/// <summary>
/// A system backdrop on a <see cref="Window"/> through the controller API (A7), not <c>Window.SystemBackdrop</c>: the
/// <see cref="SystemBackdropConfiguration"/> is ours, so <c>IsInputActive = true</c> is held constant — a never-activated
/// window (the rail) keeps its material instead of the framework's "inactive" fallback — and <c>FallbackColor</c> (the
/// surface colour) covers unsupported systems and "Transparency effects" off. <see cref="Attach"/> returns null when no
/// controller is supported (the caller paints the opaque surface); <see cref="Dispose"/> removes the target again (the
/// caller paints opaque — used when the transparency switch goes off live, C13).
/// </summary>
internal sealed class Backdrop : IDisposable
{
    private readonly ISystemBackdropControllerWithTargets controller;
    private readonly SystemBackdropConfiguration configuration;
    private bool disposed;

    private Backdrop(ISystemBackdropControllerWithTargets controller, SystemBackdropConfiguration configuration, string material)
    {
        this.controller = controller;
        this.configuration = configuration;
        Material = material;
    }

    /// <summary>"acrylic-thin" · "mica-base" · "acrylic-base" (the Mica fallback).</summary>
    public string Material { get; }

    /// <summary>What <see cref="Attach"/> would pick right now, without attaching ("none" when nothing is supported).</summary>
    public static string Pick(BackdropKind kind)
    {
        bool acrylic = Supported(DesktopAcrylicController.IsSupported), mica = Supported(MicaController.IsSupported);
        return kind switch
        {
            BackdropKind.AcrylicThin when acrylic => "acrylic-thin",
            BackdropKind.MicaBase when mica => "mica-base",
            BackdropKind.MicaBase when acrylic => "acrylic-base",
            _ => "none",
        };
    }

    /// <summary>
    /// Attaches the material to <paramref name="window"/>; <paramref name="fallback"/> and <paramref name="tint"/> are the
    /// surface colour for the element theme. Null = unsupported (log says why); exceptions are logged, never thrown.
    /// </summary>
    public static Backdrop? Attach(Window window, BackdropKind kind, global::Windows.UI.Color fallback, ElementTheme theme, string who)
    {
        _ = fallback; // 149 NATIVE: the fallback is always the theme's SolidBackgroundFillColorBase, never a caller's colour
        fallback = Theme.ColorOf(Theuth.Companion.Core.NativeLook.SolidBackgroundBase, theme);
        string pick = Pick(kind);
        if (pick == "none")
        {
            Log.Write($"{who}: backdrop none — DesktopAcrylicController.IsSupported={Supported(DesktopAcrylicController.IsSupported)} MicaController.IsSupported={Supported(MicaController.IsSupported)}");
            return null;
        }
        try
        {
            var configuration = new SystemBackdropConfiguration
            {
                IsInputActive = true, // A7: the app decides; held constant so the rail never falls back for want of focus
                IsHighContrast = false,
                Theme = Theme.Resolve(theme) == ElementTheme.Light ? SystemBackdropTheme.Light : SystemBackdropTheme.Dark,
            };
            ISystemBackdropControllerWithTargets controller = pick switch
            {
                "mica-base" => new MicaController { Kind = MicaKind.Base, FallbackColor = fallback },
                "acrylic-base" => new DesktopAcrylicController { Kind = DesktopAcrylicKind.Base, FallbackColor = fallback },
                // 149 NATIVE: the system's own Thin acrylic — no custom tint toward a palette surface (the controller's defaults).
                _ => new DesktopAcrylicController { Kind = DesktopAcrylicKind.Thin, FallbackColor = fallback },
            };
            var target = window.As<ICompositionSupportsSystemBackdrop>();
            controller.AddSystemBackdropTarget(target);
            controller.SetSystemBackdropConfiguration(configuration);
            Log.Write($"{who}: backdrop {pick} attached (IsInputActive held true, fallback #{fallback.R:X2}{fallback.G:X2}{fallback.B:X2}, theme {configuration.Theme})");
            return new Backdrop(controller, configuration, pick);
        }
        catch (Exception e)
        {
            Log.Write($"{who}: backdrop {pick} FAILED hr=0x{e.HResult:X8} {e.GetType().Name}: {e.Message} — opaque surface");
            return null;
        }
    }

    /// <summary>
    /// Keep the material's theme in step with the palette the content was just rendered with — called from every Render,
    /// not only from <c>ActualThemeChanged</c>: on build-B (round 2, 04:55) the Mica came up light under dark-palette text.
    /// </summary>
    public void SetTheme(ElementTheme theme)
    {
        if (disposed) return;
        var want = Theme.Resolve(theme) == ElementTheme.Light ? SystemBackdropTheme.Light : SystemBackdropTheme.Dark;
        if (configuration.Theme == want) return;
        Log.Write($"backdrop {Material}: theme {configuration.Theme} → {want}");
        configuration.Theme = want;
    }

    private static bool Supported(Func<bool> probe)
    {
        try { return probe(); }
        catch (Exception) { return false; }
    }

    public void Dispose()
    {
        if (disposed) return;
        disposed = true;
        try
        {
            controller.RemoveAllSystemBackdropTargets();
            controller.Dispose();
        }
        catch (Exception e)
        {
            Log.Write($"backdrop {Material}: dispose failed: {e.Message}");
        }
    }
}