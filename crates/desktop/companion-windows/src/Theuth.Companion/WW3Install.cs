using Microsoft.UI.Dispatching;
using Theuth.Companion.Core;
using Theuth.Companion.Island;
using Theuth.Companion.PointAndSay;

namespace Theuth.Companion;

/// <summary>
/// 149 WW3's start (the marked line in <c>App.OnLaunched</c>, after W4's Ask bar, before <c>Store.Start()</c>): the island
/// controller + window over the Store (WW1's meeting plumbing and raw stream hook), then point-and-say over the island's
/// voice mode and W2's <c>Hotkeys</c>. <c>--island-always</c> keeps the closed pill (Settings › Island "Always show" for the
/// probe); <c>--point-probe</c> drives one simulated hold through the machine 3 s after start (build-B has no one to
/// speak; the overlay, the screen_context call and the send path are exercised, the text is empty → "Nothing recognized").
/// </summary>
internal sealed class WW3Install : IDisposable
{
    private static readonly List<DispatcherQueueTimer> probeTimers = new();

    /// <summary>The running install (the Settings pages edit through it); null in builds without W2's surfaces.</summary>
    public static WW3Install? Current { get; private set; }

    public IslandController Island { get; }

    public PointController Point { get; }

    private WW3Install(IslandController island, PointController point)
    {
        Island = island;
        Point = point;
    }

    public static WW3Install? Install(Store store, DispatcherQueue dispatcher)
    {
        if (Ui.Surfaces.Current is not { } surfaces)
        {
            Log.Write("149 WW3: not installed (no W2 surfaces)");
            return null;
        }
        // The ONE settings store (SettingsModel.Shared's): a second instance's Flush would drop the other's keys.
        var settings = Settings.SettingsModel.Shared.Store;
        var island = new IslandController(store, dispatcher, settings);
        var point = new PointController(store, dispatcher, island, surfaces.Hotkeys, () => island.PointSettings, store.Speaker); // the ONE shared speaker (spoken replies)
        island.EyeChanged += hidden => { point.SetHiddenFromCapture(hidden); Ui.ToolWindow.SetAllHiddenFromCapture(hidden, island.Window.Hwnd); };
        // 149 R2: WW2's seam — P on a card (attach the screen to its reply) and the rail's point glyph (a locked gesture).
        store.InstallWw3();
        surfaces.PointRequested += card => point.OnPointRequested(card?.Item.Session);
        var install = new WW3Install(island, point);
        Current = install;
        if (Environment.GetCommandLineArgs().Contains("--point-probe")) PointProbe.Run(dispatcher, point, island);
        if (Environment.GetCommandLineArgs().Contains("--point-replay")) PointProbe.Replay(dispatcher, point);
        // 149 R3: --speech-probe → 4 s after start, speak a line through the desk and log decode + device (--speech-dump keeps the packets).
        // Dispatcher timers are not kept alive by the queue (PointProbe's finding): `probeTimers` holds these until they fire.
        if (Environment.GetCommandLineArgs().Contains("--speech-probe"))
        {
            var t = dispatcher.CreateTimer(); t.Interval = TimeSpan.FromSeconds(4); t.IsRepeating = false;
            t.Tick += (_, _) => _ = point.ProbeSpeakAsync("Testing the Windows speaker. One, two, three. The island is listening.");
            probeTimers.Add(t); t.Start();
        }
        // 149 R3: --capture-probe → the trail-pixel assertion (overlays up vs the Stop sequence), see PointController.CaptureProbeAsync.
        if (Environment.GetCommandLineArgs().Contains("--capture-probe"))
        {
            var t = dispatcher.CreateTimer(); t.Interval = TimeSpan.FromSeconds(4); t.IsRepeating = false;
            t.Tick += (_, _) => _ = point.CaptureProbeAsync();
            probeTimers.Add(t); t.Start();
        }
        return install;
    }

    public void Dispose()
    {
        if (Current == this) Current = null;
        Point.Dispose();
        Island.Dispose();
    }
}