namespace Theuth.Companion.Core;

/// <summary>a2b8 stage 3: the Mac's six-channel <c>AudioFeatures</c> (CompanionCore/AudioFeatures.swift), all 0..1; the pill's waveform input.</summary>
public readonly record struct AudioFeatures(double Level = 0, double Low = 0, double Mid = 0, double High = 0, double Transient = 0, double Brightness = 0)
{
    public static AudioFeatures Zero => new();

    /// <summary>The Mac's scalar fallback (<c>AudioFeatures.fromLevel</c>): the engine's <c>DictationLevel</c> is a level, not a spectrum.</summary>
    public static AudioFeatures FromLevel(double raw)
    {
        var level = Math.Clamp(raw, 0, 1);
        if (!(level > 0)) return Zero;
        return new AudioFeatures(level, level * 0.4, level * 0.6, level * 0.3, 0, 0.3);
    }
}

/// <summary>Turns each <c>DictationLevel.levels</c> packet into features: the packet's peak as the level, a rise over the previous peak as the transient.</summary>
public sealed class AudioFeatureTracker
{
    private double previous;

    public AudioFeatures Push(IEnumerable<float> levels)
    {
        double peak = 0;
        foreach (var l in levels) if (l > peak) peak = l;
        peak = Math.Clamp(peak, 0, 1);
        var features = AudioFeatures.FromLevel(peak);
        var rise = Math.Max(0, peak - previous);
        previous = peak;
        return features with { Transient = Math.Clamp(rise * 3, 0, 1) };
    }

    public void Reset() => previous = 0;
}