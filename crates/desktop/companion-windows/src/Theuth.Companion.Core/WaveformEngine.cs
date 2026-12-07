namespace Theuth.Companion.Core;

/// <summary>Constants of the Mac <c>WaveConst</c> (Dialogue WAVEFORM_TUNING.md).</summary>
public static class WaveConst
{
    public const double IdlePrimarySpeed = 1.375, IdleSecondarySpeed = 1.78125, IdleAmplitudeScale = 0.26, IdlePrimaryFreq = 0.78, IdleSecondaryFreq = 1.34,
        IdleSecondaryAmp = 0.18, EdgeFalloffExponent = 1.16;
    public const double VoiceWavelength = 0.20, VoiceTravelSpeed = 0.30, VoiceSpeedDrivePush = 0.055, VoiceSpeedPulsePush = 0.028;
    public const double VoiceInjectionCadence = 0.145, VoiceMinCadence = 0.060, VoiceMaxCadence = 0.220, VoicePacketSpawnPos = 1.10, VoicePacketSpread = 0.070,
        VoicePacketMinSpread = 0.040, VoicePacketMaxSpread = 0.132, VoicePacketSpreadGrowth = 0.010, VoicePacketMaxSpreadGrowth = 0.032;
    public const double VoicePhaseBend = 0.34, VoicePhaseSpreadMult = 1.75, VoiceDensityMin = 0.88, VoiceDensityMax = 1.22, VoiceDensityLevelPush = 0.24, VoiceDensityDrivePush = 0.10;
    public const double LeftPressureZone = 0.24, LeftPressureAbsorb = 1.10, LeftPressurePinFloor = 0.18;
    public const int PointCount = 56;
}

public sealed record VoicePacket(double Pos, double Speed, double Density, double Strength, double Spread, double SpreadGrowth, double Decay, double Accent);

/// <summary>
/// The Mac <c>WaveformEngine</c> (CompanionCore/WaveformEngine.swift) as pure C#: deterministic given (features, recording, time). Feature smoothing,
/// speech-drive/pulse/onset envelopes, the idle ocean motion, packet cadence, strength and decay and the 0.18/0.64/0.18 spatial smoothing are the Mac's;
/// the voice displacement shape (packet carrier and left pressure sink) is a simplified port.
/// </summary>
public sealed class WaveformEngine
{
    private AudioFeatures render = AudioFeatures.Zero, target = AudioFeatures.Zero;
    private double speechDrive, speechPulse, edgeOnset, leftPressure, timeOffset, elapsed, voicePhase, lastPacketAt = -1;
    private double packetGap = WaveConst.VoiceInjectionCadence;
    private double? lastTime;
    private bool recording;
    private List<VoicePacket> packets = new();

    public int ActivePacketCount => packets.Count;

    /// <summary>Advance to an injected timestamp (seconds); the first call after construction or <see cref="Reset"/> sets the clock (dt = 0).</summary>
    public void UpdateAt(AudioFeatures features, bool isRecording, double time)
    {
        var dt = lastTime is { } p ? Math.Max(0, time - p) : 0;
        lastTime = time;
        Step(features, isRecording, dt);
    }

    /// <summary>Advance by <paramref name="deltaSeconds"/> (clamped to 0..0.05 like the Mac's frame cap).</summary>
    public void Step(AudioFeatures features, bool isRecording, double deltaSeconds = 1.0 / 60.0)
    {
        recording = isRecording;
        target = isRecording ? features : AudioFeatures.Zero;
        var dt = Math.Clamp(deltaSeconds, 0, 0.05);
        elapsed += dt;
        timeOffset += dt;
        SmoothFeatures(dt);
        AdvanceEnvelopes(dt);
        voicePhase += Math.PI * 2 * WaveConst.VoiceTravelSpeed * dt / Math.Max(0.12, WaveConst.VoiceWavelength);
        AdvancePackets(dt);
    }

    public void Reset()
    {
        render = target = AudioFeatures.Zero;
        speechDrive = speechPulse = edgeOnset = leftPressure = timeOffset = elapsed = voicePhase = 0;
        lastPacketAt = -1;
        packetGap = WaveConst.VoiceInjectionCadence;
        lastTime = null;
        recording = false;
        packets.Clear();
    }

    private static double Smooth(double cur, double tgt, double dt, double rise, double fall) => cur + (tgt - cur) * (1.0 - Math.Exp(-(tgt > cur ? rise : fall) * dt));

    private void SmoothFeatures(double dt)
    {
        if (dt <= 0) return;
        var t = target;
        var r = render;
        render = new AudioFeatures(Smooth(r.Level, t.Level, dt, 12, 4.2), Smooth(r.Low, t.Low, dt, 8.2, 3.6), Smooth(r.Mid, t.Mid, dt, 9.2, 4.1),
            Smooth(r.High, t.High, dt, 10.2, 4.4), Smooth(r.Transient, t.Transient, dt, 15, 6), Smooth(r.Brightness, t.Brightness, dt, 6.8, 3.6));
    }

    private void AdvanceEnvelopes(double dt)
    {
        var t = target;
        var r = render;
        var driveTarget = Math.Min(1, t.Level * 0.96 + t.Mid * 0.26 + t.Transient * 0.38);
        var pulseTarget = Math.Min(1, t.Transient * 1.05 + Math.Max(0, t.Level - r.Level * 0.58) * 0.85 + Math.Max(0, t.Mid - r.Mid * 0.70) * 0.35);
        speechDrive = Smooth(speechDrive, driveTarget, dt, 10, 3.4);
        speechPulse = Smooth(speechPulse, pulseTarget, dt, 18, 7.2);
        var onsetTarget = Math.Min(1, t.Transient * 1.12 + Math.Max(0, t.Level - r.Level) * 1.10 + Math.Max(0, t.Mid - r.Mid) * 0.40);
        edgeOnset = Smooth(edgeOnset, onsetTarget, dt, 22, 8.2);
    }

    private void AdvancePackets(double dt)
    {
        if (!recording)
        {
            speechDrive = speechPulse = edgeOnset = leftPressure = 0;
            packetGap = WaveConst.VoiceInjectionCadence;
            packets.Clear();
            lastPacketAt = -1;
            return;
        }
        var drive = Math.Min(1, speechDrive * 0.94 + render.Mid * 0.20 + render.Level * 0.08);
        var pulse = Math.Min(1, speechPulse * 0.92 + render.Transient * 0.22);
        var onset = Math.Min(1, edgeOnset * 0.88 + pulse * 0.24);
        var age = lastPacketAt < 0 ? double.PositiveInfinity : elapsed - lastPacketAt;
        var speaking = drive > 0.05 || pulse > 0.10;
        if (speaking && (lastPacketAt < 0 || age >= packetGap || (onset > 0.58 && age >= WaveConst.VoiceMinCadence)))
        {
            var speed = WaveConst.VoiceTravelSpeed + drive * WaveConst.VoiceSpeedDrivePush + pulse * WaveConst.VoiceSpeedPulsePush;
            var density = Math.Clamp(1 + render.Level * WaveConst.VoiceDensityLevelPush + drive * WaveConst.VoiceDensityDrivePush - 0.12, WaveConst.VoiceDensityMin, WaveConst.VoiceDensityMax);
            var spread = Math.Clamp(WaveConst.VoicePacketSpread + render.Low * 0.028 + Math.Max(0, drive - pulse) * 0.024 - pulse * 0.030 - render.Brightness * 0.014,
                WaveConst.VoicePacketMinSpread, WaveConst.VoicePacketMaxSpread);
            var growth = Math.Clamp(WaveConst.VoicePacketSpreadGrowth + pulse * 0.020 + render.Brightness * 0.008, WaveConst.VoicePacketSpreadGrowth, WaveConst.VoicePacketMaxSpreadGrowth);
            var strength = Math.Min(0.98, 0.08 + drive * 0.42 + pulse * 0.28 + render.Level * 0.14);
            var decay = Math.Max(0.16, 0.34 - render.Level * 0.07 - render.Low * 0.04 + Math.Max(0, 0.24 - pulse) * 0.12);
            packets.Add(new VoicePacket(WaveConst.VoicePacketSpawnPos, speed, density, strength, spread, growth, decay, 0.84 + pulse * 0.34));
            lastPacketAt = elapsed;
            var next = WaveConst.VoiceInjectionCadence + Math.Max(0, 0.24 - render.Level) * 0.18 + Math.Max(0, 0.38 - onset) * 0.12 - onset * 0.065;
            if (onset > 0.72) next -= 0.050;
            else if (onset < 0.16 && drive < 0.20) next += 0.035;
            packetGap = Math.Clamp(next, WaveConst.VoiceMinCadence, WaveConst.VoiceMaxCadence);
        }
        double pressureTarget = 0;
        var kept = new List<VoicePacket>(packets.Count);
        foreach (var packet in packets)
        {
            var p = packet with { Pos = packet.Pos - packet.Speed * dt, Strength = packet.Strength * Math.Exp(-dt * packet.Decay) };
            var leftZone = Math.Clamp((WaveConst.LeftPressureZone - p.Pos) / WaveConst.LeftPressureZone, 0, 1);
            if (leftZone > 0)
            {
                pressureTarget += p.Strength * leftZone * (0.80 + p.Speed / WaveConst.VoiceTravelSpeed * 0.20);
                p = p with { Strength = p.Strength * Math.Exp(-dt * WaveConst.LeftPressureAbsorb * leftZone) };
            }
            p = p with { Spread = Math.Min(0.20, p.Spread + dt * p.SpreadGrowth) };
            if (p.Pos > -0.30 && p.Strength > 0.02) kept.Add(p);
        }
        packets = kept;
        leftPressure = Smooth(leftPressure, Math.Clamp(pressureTarget * 0.74, 0, 1), dt, 10, 1.5);
    }

    private double Rest(double pos, double max)
    {
        var edge = Math.Pow(Math.Max(0, Math.Sin(pos * Math.PI)), WaveConst.EdgeFalloffExponent);
        var primary = Math.Sin(pos * Math.PI * 2 * WaveConst.IdlePrimaryFreq + timeOffset * WaveConst.IdlePrimarySpeed);
        var secondary = Math.Sin(pos * Math.PI * 2 * WaveConst.IdleSecondaryFreq + timeOffset * WaveConst.IdleSecondarySpeed + 0.55) * WaveConst.IdleSecondaryAmp;
        return (primary * 0.88 + secondary) * max * WaveConst.IdleAmplitudeScale * edge;
    }

    private double Voice(double pos, double max)
    {
        if (packets.Count == 0) return 0;
        double env = 0, accent = 0, bend = 0, dens = 0;
        foreach (var p in packets)
        {
            var d = pos - p.Pos;
            var g = Math.Exp(-(d * d) / (2.0 * p.Spread * p.Spread));
            env += p.Strength * g;
            accent = Math.Max(accent, p.Accent * g);
            dens += p.Density * p.Strength * g;
            var ps = p.Spread * WaveConst.VoicePhaseSpreadMult;
            bend += p.Strength * (d / Math.Max(ps, 1e-6)) * Math.Exp(-(d * d) / (2.0 * ps * ps));
        }
        var density = env > 1e-6 ? Math.Clamp(dens / env, WaveConst.VoiceDensityMin, WaveConst.VoiceDensityMax) : 1;
        var phase = voicePhase + pos * Math.PI * 2 / WaveConst.VoiceWavelength * 0.25 * density + bend * WaveConst.VoicePhaseBend * Math.PI * 2;
        var wave = Math.Sin(phase) * (0.55 + 0.45 * Math.Min(1.3, accent));
        var pin = pos < WaveConst.LeftPressureZone ? 1 - leftPressure * (1 - pos / WaveConst.LeftPressureZone) * (1 - WaveConst.LeftPressurePinFloor) : 1;
        return wave * Math.Min(1.2, env) * max * 0.95 * pin;
    }

    /// <summary>Vertical offsets from the centre line (positive = down), within ±<paramref name="maxDisplacement"/>.</summary>
    public double[] Displacements(int pointCount, double maxDisplacement)
    {
        if (pointCount <= 1 || maxDisplacement <= 0) return new double[Math.Max(pointCount, 0)];
        var raw = new double[pointCount];
        for (var i = 0; i < pointCount; i++)
        {
            var pos = (double)i / (pointCount - 1);
            var rest = Rest(pos, maxDisplacement);
            var presence = Math.Min(1, speechDrive * 1.12 + speechPulse * 0.42 + render.Mid * 0.16);
            var x = rest * Math.Max(0.72, 1.0 - presence * 0.22) + Voice(pos, maxDisplacement);
            raw[i] = maxDisplacement * Math.Tanh(x / maxDisplacement);
        }
        if (pointCount < 3) return raw;
        var s = new double[pointCount];
        s[0] = raw[0];
        s[pointCount - 1] = raw[pointCount - 1];
        for (var i = 1; i < pointCount - 1; i++) s[i] = raw[i - 1] * 0.18 + raw[i] * 0.64 + raw[i + 1] * 0.18;
        return s;
    }
}