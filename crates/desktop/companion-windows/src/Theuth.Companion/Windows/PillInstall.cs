using Microsoft.UI.Dispatching;
using Theuth.Companion.AskBar;
using Theuth.Companion.Core;

namespace Theuth.Companion.Ui;

/// <summary>a2b8 stage 3: with the rail flag on, the pill is the Ask bar's surface (the Mac replaced the Ask panel with it): Show/Hide drive the pill, the microphone and links stay the Ask bar window's.</summary>
internal sealed class PillAskSurface(IAskBarSurface inner, PillWindow pill) : IAskBarSurface
{
    /// <summary>The model's IsOpen change reaches the pill through <see cref="PillInstall.Bind"/>; showing is its decision (hidden / passive / typing).</summary>
    public void Show(bool activate) { }

    public void Hide(bool returnFocus) => pill.HideNow(returnFocus);

    public Task<string?> StartMicrophoneAsync() => inner.StartMicrophoneAsync();

    public void StopMicrophone() => inner.StopMicrophone();

    public void CancelMicrophone() => inner.CancelMicrophone();

    public void OpenUrl(Uri url) => inner.OpenUrl(url);
}

internal static class PillInstall
{
    public static PillWindow? TryCreate() => RailCapsuleInstall.Enabled ? new PillWindow() : null;

    public static void Bind(PillWindow pill, AskBarModel model, DispatcherQueue dispatcher)
    {
        void Sync() => pill.Apply(new PillSnapshot(model.IsOpen, model.Live, model.VoiceState.Kind, model.Recording, model.Text, model.Partial, model.Status), model.Level);
        model.PropertyChanged += (_, _) => Sync();
        pill.Submitted += text =>
        {
            model.FieldEdited(text);
            model.Submit();
        };
        pill.TypingChanged += text => model.FieldEdited(text);
        pill.Cancelled += () => model.Close(returnFocus: true);
        pill.Dismissed += () =>
        {
            if (model.IsOpen && model.VoiceState.Kind == AskVoiceMachine.StateKind.Idle) model.Close(returnFocus: false);
        };
        Log.Write("pill: bound to the Ask bar model (--rail-capsule)");
        RunProbe(pill, dispatcher);
    }

    /// <summary>
    /// Shot hook, no effect unless passed: <c>--pill=idle|listening|typing|done|error</c> shows the pill in that state 3 s after start and keeps the Ask bar
    /// model out of it. The states and the moving waveform of <c>listening</c> are SYNTHETIC (a sine-driven level), not a microphone.
    /// </summary>
    private static void RunProbe(PillWindow pill, DispatcherQueue dispatcher)
    {
        var mode = Environment.GetCommandLineArgs().FirstOrDefault(a => a.StartsWith("--pill=", StringComparison.Ordinal))?["--pill=".Length..];
        if (mode is null) return;
        pill.Probe = true;
        var start = dispatcher.CreateTimer();
        start.Interval = TimeSpan.FromSeconds(3);
        start.IsRepeating = false;
        start.Tick += (_, _) =>
        {
            start.Stop();
            const string said = "Draft a reply to Anna";
            switch (mode)
            {
                case "listening":
                    pill.ShowContent(new PillContent(PillMode.Agent, PillMetrics.Label, said, "about the invoice", "listening\u2026", null, true));
                    var t0 = DateTime.UtcNow;
                    var levels = dispatcher.CreateTimer();
                    levels.Interval = TimeSpan.FromMilliseconds(50);
                    levels.IsRepeating = true;
                    levels.Tick += (_, _) =>
                    {
                        var t = (DateTime.UtcNow - t0).TotalSeconds;
                        pill.Feed((float)(0.15 + 0.75 * Math.Abs(Math.Sin(t * 3.1)) * Math.Abs(Math.Sin(t * 1.3 + 0.4))));
                    };
                    levels.Start();
                    break;
                case "typing":
                    pill.ShowContent(new PillContent(PillMode.Agent, PillMetrics.Label, Recording: false), typing: true, typed: "Summarise yesterday's sessions");
                    break;
                case "done":
                    pill.ShowContent(new PillContent(PillMode.Agent, PillMetrics.Label, said + " about the invoice", "", PillMetrics.Sending, null, false));
                    break;
                case "error":
                    pill.ShowContent(new PillContent(PillMode.Agent, PillMetrics.Label, Error: "mic lost \u2014 the microphone was unplugged", Recording: false));
                    break;
                default:
                    pill.ShowContent(new PillContent(PillMode.Agent, PillMetrics.Label, Recording: false));
                    break;
            }
            Log.Write($"pill probe: --pill={mode} shown (synthetic state, not the microphone)");
        };
        start.Start();
    }
}
