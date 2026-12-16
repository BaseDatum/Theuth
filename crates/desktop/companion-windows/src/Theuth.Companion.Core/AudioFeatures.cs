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

/// <summary>
/// Extracts 6-channel spectral <see cref="AudioFeatures"/> from mono PCM windows (Float32 or Int16) using a Hann-windowed
/// radix-2 FFT — pure C# port of the Mac's <c>AudioFeatureExtractor</c> (CompanionCore/AudioFeatures.swift):
/// Low 70–260 Hz, Mid 260–1800 Hz, High 1800–6000 Hz, spectral centroid brightness, frame-to-frame transient, and attack/release
/// envelope following. Not internally synchronized — own per serial queue or protect with a lock.
/// </summary>
public sealed class AudioFeatureExtractor
{
    public const int PreferredWindowSize = 1024;

    private readonly double defaultSampleRate;
    private int fftN;
    private double[] window = Array.Empty<double>();
    private double[] re = Array.Empty<double>();
    private double[] im = Array.Empty<double>();
    private double[] power = Array.Empty<double>();
    private double[] freqBins = Array.Empty<double>();
    private double cachedSampleRate;
    private AudioFeatures previous = AudioFeatures.Zero;
    private double prevLevelRaw;
    private double prevMidRaw;
    private double prevHighRaw;

    public AudioFeatureExtractor(double sampleRate = 16_000) => defaultSampleRate = sampleRate;

    /// <summary>Extract features from mono 16-bit PCM samples.</summary>
    public AudioFeatures Extract(ReadOnlySpan<short> pcm16, double? sampleRate = null)
    {
        if (pcm16.IsEmpty) return AudioFeatures.Zero;
        var floats = new float[pcm16.Length];
        for (int i = 0; i < pcm16.Length; i++) floats[i] = pcm16[i] / 32768f;
        return Extract((ReadOnlySpan<float>)floats, sampleRate);
    }

    /// <summary>Extract features from mono Float32 PCM samples (-1..1) at <paramref name="sampleRate"/>.</summary>
    public AudioFeatures Extract(ReadOnlySpan<float> samples, double? sampleRate = null)
    {
        int count = samples.Length;
        double sr = sampleRate ?? defaultSampleRate;
        if (count == 0 || sr <= 0) return AudioFeatures.Zero;

        double sumSq = 0, peak = 0;
        for (int i = 0; i < count; i++)
        {
            double v = samples[i];
            sumSq += v * v;
            double a = Math.Abs(v);
            if (a > peak) peak = a;
        }
        double rms = Math.Sqrt(sumSq / count);
        double rawLevel = Math.Min(Math.Max(rms * 4.0, peak * 1.75), 1.0);

        int n = FftSize(count);
        EnsureBuffers(n, sr);
        int halfN = fftN / 2 + 1;
        double binWidth = sr / fftN;

        ComputePowerSpectrum(samples, count);

        double lowRaw = BandValue(binWidth, halfN, 70, 260, 18.0);
        double midRaw = BandValue(binWidth, halfN, 260, 1800, 20.0);
        double highRaw = BandValue(binWidth, halfN, 1800, 6000, 26.0);

        double totalPower = 0, weightedSum = 0;
        for (int i = 0; i < halfN; i++)
        {
            totalPower += power[i];
            weightedSum += freqBins[i] * power[i];
        }
        double centroid = totalPower > 0 ? weightedSum / totalPower : 0;
        double brightnessRaw = Math.Clamp((centroid - 400.0) / 3200.0, 0, 1);

        double transientRaw = Math.Clamp(
            Math.Max(0, rawLevel - prevLevelRaw) * 4.0 +
            Math.Max(0, midRaw - prevMidRaw) * 2.6 +
            Math.Max(0, highRaw - prevHighRaw) * 1.8, 0, 1);

        prevLevelRaw = rawLevel;
        prevMidRaw = midRaw;
        prevHighRaw = highRaw;

        double levelTarget = Math.Max(rawLevel, 0.45 * midRaw + 0.28 * lowRaw + 0.18 * highRaw);
        var features = new AudioFeatures(
            Follow(previous.Level, levelTarget, 0.45, 0.14),
            Follow(previous.Low, lowRaw, 0.34, 0.12),
            Follow(previous.Mid, midRaw, 0.45, 0.15),
            Follow(previous.High, highRaw, 0.52, 0.18),
            Follow(previous.Transient, transientRaw, 0.82, 0.16),
            Follow(previous.Brightness, brightnessRaw, 0.35, 0.20));
        previous = features;
        return features;
    }

    public void Reset()
    {
        previous = AudioFeatures.Zero;
        prevLevelRaw = 0;
        prevMidRaw = 0;
        prevHighRaw = 0;
    }

    private static int FftSize(int sampleCount)
    {
        if (sampleCount >= PreferredWindowSize) return PreferredWindowSize;
        if (sampleCount < 64) return 64;
        int p = 64;
        while (p * 2 <= sampleCount) p *= 2;
        return p;
    }

    private void EnsureBuffers(int n, double sr)
    {
        if (n != fftN)
        {
            fftN = n;
            window = new double[n];
            // Normalized Hann window (RMS-consistent with vDSP_HANN_NORM)
            for (int i = 0; i < n; i++) window[i] = 0.5 * (1.0 - Math.Cos(2.0 * Math.PI * i / n));
            re = new double[n];
            im = new double[n];
            power = new double[n / 2 + 1];
            cachedSampleRate = 0;
        }
        if (cachedSampleRate != sr)
        {
            cachedSampleRate = sr;
            int halfN = fftN / 2 + 1;
            double binWidth = sr / fftN;
            freqBins = new double[halfN];
            for (int i = 0; i < halfN; i++) freqBins[i] = i * binWidth;
        }
    }

    private void ComputePowerSpectrum(ReadOnlySpan<float> samples, int count)
    {
        int n = fftN;
        int start = Math.Max(0, count - n);
        int copy = Math.Min(count, n);
        for (int i = 0; i < copy; i++)
        {
            re[i] = samples[start + i] * window[i];
            im[i] = 0;
        }
        for (int i = copy; i < n; i++)
        {
            re[i] = 0;
            im[i] = 0;
        }

        // In-place iterative Cooley-Tukey radix-2 FFT
        for (int i = 1, j = 0; i < n; i++)
        {
            int bit = n >> 1;
            for (; (j & bit) != 0; bit >>= 1) j ^= bit;
            j ^= bit;
            if (i < j)
            {
                (re[i], re[j]) = (re[j], re[i]);
                (im[i], im[j]) = (im[j], im[i]);
            }
        }
        for (int len = 2; len <= n; len <<= 1)
        {
            double ang = -2.0 * Math.PI / len;
            double wlenRe = Math.Cos(ang), wlenIm = Math.Sin(ang);
            for (int i = 0; i < n; i += len)
            {
                double wRe = 1.0, wIm = 0.0;
                int half = len >> 1;
                for (int j = 0; j < half; j++)
                {
                    int u = i + j, v = u + half;
                    double tRe = re[v] * wRe - im[v] * wIm;
                    double tIm = re[v] * wIm + im[v] * wRe;
                    re[v] = re[u] - tRe;
                    im[v] = im[u] - tIm;
                    re[u] += tRe;
                    im[u] += tIm;
                    double nextRe = wRe * wlenRe - wIm * wlenIm;
                    wIm = wRe * wlenIm + wIm * wlenRe;
                    wRe = nextRe;
                }
            }
        }

        int halfN = n / 2;
        for (int i = 0; i <= halfN; i++) power[i] = re[i] * re[i] + im[i] * im[i];
    }

    private double BandValue(double binWidth, int halfN, double lowHz, double highHz, double gain)
    {
        int lowBin = Math.Max(0, (int)(lowHz / binWidth));
        int highBin = Math.Min(halfN, Math.Max(lowBin + 1, (int)(highHz / binWidth)));
        if (lowBin >= halfN || highBin <= lowBin) return 0;
        double sum = 0;
        for (int i = lowBin; i < highBin; i++) sum += power[i];
        double bandRms = Math.Sqrt(sum / (highBin - lowBin));
        double normalized = bandRms / Math.Max(1.0, (fftN / 2.0) * 0.5);
        return Math.Clamp(normalized * gain, 0, 1);
    }

    private static double Follow(double current, double target, double attack, double release) =>
        Math.Clamp(current + (target - current) * (target > current ? attack : release), 0, 1);
}