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

    [Fact]
    public void Features_PcmExtractorSeparatesLowMidHighAndSilence()
    {
        static float[] Sine(double hz, int count = 1024, double amp = 0.5, double sr = 16_000)
        {
            var buf = new float[count];
            for (int i = 0; i < count; i++) buf[i] = (float)(amp * Math.Sin(2.0 * Math.PI * hz * i / sr));
            return buf;
        }

        var ex = new AudioFeatureExtractor(16_000);
        Assert.Equal(AudioFeatures.Zero, ex.Extract(ReadOnlySpan<float>.Empty));

        var low = ex.Extract(Sine(150));
        Assert.True(low.Level > 0.3);
        Assert.True(low.Low > low.Mid && low.Low > low.High);

        ex.Reset();
        var mid = ex.Extract(Sine(800));
        Assert.True(mid.Mid > mid.Low && mid.Mid > mid.High);

        ex.Reset();
        var high = ex.Extract(Sine(3200));
        Assert.True(high.High > high.Low && high.Brightness > low.Brightness);

        // Int16 PCM overload matches Float32 path
        ex.Reset();
        var pcm16 = Sine(800).Select(v => (short)Math.Clamp(v * 32767f, short.MinValue, short.MaxValue)).ToArray();
        var fromShort = ex.Extract((ReadOnlySpan<short>)pcm16);
        Assert.True(fromShort.Level > 0.3 && fromShort.Mid > fromShort.Low);
    }
}
