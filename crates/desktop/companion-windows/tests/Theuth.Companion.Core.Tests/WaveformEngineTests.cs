using Theuth.Companion.Core;

namespace Theuth.Companion.Core.Tests;

/// <summary>01a24f13-a2b8 stage 3: AudioFeatures and the pill's WaveformEngine (the Mac CompanionCore twins).</summary>
public sealed class WaveformEngineTests
{
    private static double MaxAbs(double[] d) => d.Select(Math.Abs).Max();

    private static WaveformEngine Run(AudioFeatures f, bool recording, int frames)
    {
        var e = new WaveformEngine();
        for (var i = 0; i < frames; i++) e.Step(f, recording, 1.0 / 60.0);
        return e;
    }

    [Fact]
    public void Features_FromLevelIsTheMacsScalarFallback()
    {
        Assert.Equal(AudioFeatures.Zero, AudioFeatures.FromLevel(0));
        Assert.Equal(AudioFeatures.Zero, AudioFeatures.FromLevel(-1));
        Assert.Equal(1, AudioFeatures.FromLevel(5).Level);
        var f = AudioFeatures.FromLevel(0.5);
        Assert.Equal(0.5, f.Level, 6);
        Assert.Equal(0.2, f.Low, 6);
        Assert.Equal(0.3, f.Mid, 6);
        Assert.Equal(0.15, f.High, 6);
        Assert.Equal(0.3, f.Brightness, 6);
    }

    [Fact]
    public void Features_TrackerTakesThePeakAndMarksARiseAsTransient()
    {
        var t = new AudioFeatureTracker();
        var first = t.Push(new[] { 0.1f, 0.5f, 0.2f });
        Assert.Equal(0.5, first.Level, 6);
        Assert.Equal(1, first.Transient, 6);
        Assert.Equal(0, t.Push(new[] { 0.5f }).Transient, 6);
        Assert.Equal(AudioFeatures.Zero, t.Push(Array.Empty<float>()));
    }

    [Fact]
    public void Engine_ReturnsFiftySixBoundedFinitePoints()
    {
        var e = Run(AudioFeatures.FromLevel(0.9), true, 90);
        var d = e.Displacements(WaveConst.PointCount, 11);
        Assert.Equal(56, d.Length);
        Assert.All(d, v => Assert.True(double.IsFinite(v) && Math.Abs(v) <= 11 + 1e-9));
        Assert.Empty(e.Displacements(1, 11).Where(v => v != 0).Skip(1));
        Assert.All(e.Displacements(10, 0), v => Assert.Equal(0, v));
    }

    [Fact]
    public void Engine_IdleSwellIsSmallButAlive()
    {
        var d = Run(AudioFeatures.Zero, false, 60).Displacements(WaveConst.PointCount, 11);
        Assert.InRange(MaxAbs(d), 0.05, 0.30 * 11);
    }

    [Fact]
    public void Engine_SpeechEmitsPacketsAndSwingsWiderThanIdle()
    {
        var idle = MaxAbs(Run(AudioFeatures.Zero, true, 120).Displacements(WaveConst.PointCount, 11));
        var loud = Run(AudioFeatures.FromLevel(0.9), true, 120);
        Assert.True(loud.ActivePacketCount > 0);
        Assert.True(MaxAbs(loud.Displacements(WaveConst.PointCount, 11)) > idle * 1.5);
    }

    [Fact]
    public void Engine_SilenceEmitsNoPackets() => Assert.Equal(0, Run(AudioFeatures.Zero, true, 120).ActivePacketCount);

    [Fact]
    public void Engine_StoppingRecordingClearsPacketsAndResetClearsEverything()
    {
        var e = Run(AudioFeatures.FromLevel(0.9), true, 120);
        Assert.True(e.ActivePacketCount > 0);
        e.Step(AudioFeatures.FromLevel(0.9), false);
        Assert.Equal(0, e.ActivePacketCount);
        var f = Run(AudioFeatures.FromLevel(0.9), true, 120);
        f.Reset();
        Assert.Equal(0, f.ActivePacketCount);
        Assert.Equal(new WaveformEngine().Displacements(56, 11), f.Displacements(56, 11));
    }

    [Fact]
    public void Engine_IsDeterministicAndClampsALongFrame()
    {
        var a = Run(AudioFeatures.FromLevel(0.7), true, 40);
        var b = Run(AudioFeatures.FromLevel(0.7), true, 40);
        Assert.Equal(a.Displacements(56, 11), b.Displacements(56, 11));
        var slow = new WaveformEngine();
        var capped = new WaveformEngine();
        slow.Step(AudioFeatures.FromLevel(0.7), true, 10);
        capped.Step(AudioFeatures.FromLevel(0.7), true, 0.05);
        Assert.Equal(capped.Displacements(56, 11), slow.Displacements(56, 11));
    }

    [Fact]
    public void Engine_UpdateAtSetsTheClockOnTheFirstCall()
    {
        var a = new WaveformEngine();
        a.UpdateAt(AudioFeatures.Zero, false, 1000);
        var b = new WaveformEngine();
        Assert.Equal(b.Displacements(56, 11), a.Displacements(56, 11));
        a.UpdateAt(AudioFeatures.Zero, false, 1000.02);
        Assert.NotEqual(b.Displacements(56, 11), a.Displacements(56, 11));
    }
}
