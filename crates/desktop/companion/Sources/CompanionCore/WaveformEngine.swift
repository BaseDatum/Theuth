import CoreGraphics
import Foundation

// MARK: - Constants (ported from Dialogue WaveformViews.swift / WAVEFORM_TUNING.md)

public enum WaveConst {
    // Idle ocean motion
    public static let idlePrimarySpeed: CGFloat = 1.375
    public static let idleSecondarySpeed: CGFloat = 1.78125
    public static let idleAmplitudeScale: CGFloat = 0.26
    public static let idlePrimaryFreq: CGFloat = 0.78
    public static let idleSecondaryFreq: CGFloat = 1.34
    public static let idleSecondaryAmp: CGFloat = 0.18
    public static let edgeFalloffExponent: CGFloat = 1.16

    // Voice wave
    public static let voiceWavelength: CGFloat = 0.20
    public static let voiceTravelSpeed: CGFloat = 0.30
    public static let voiceSpeedDrivePush: CGFloat = 0.055
    public static let voiceSpeedPulsePush: CGFloat = 0.028

    // Voice packet emission
    public static let voiceInjectionCadence: CGFloat = 0.145
    public static let voiceMinCadence: CGFloat = 0.060
    public static let voiceMaxCadence: CGFloat = 0.220
    public static let voicePacketSpawnPos: CGFloat = 1.10
    public static let voicePacketSpread: CGFloat = 0.070
    public static let voicePacketMinSpread: CGFloat = 0.040
    public static let voicePacketMaxSpread: CGFloat = 0.132
    public static let voicePacketSpreadGrowth: CGFloat = 0.010
    public static let voicePacketMaxSpreadGrowth: CGFloat = 0.032

    // Voice displacement
    public static let voicePhaseBend: CGFloat = 0.34
    public static let voicePhaseSpreadMult: CGFloat = 1.75
    public static let voiceDensityMin: CGFloat = 0.88
    public static let voiceDensityMax: CGFloat = 1.22
    public static let voiceDensityLevelPush: CGFloat = 0.24
    public static let voiceDensityDrivePush: CGFloat = 0.10

    // Left pressure sink
    public static let leftPressureZone: CGFloat = 0.24
    public static let leftPressureAbsorb: CGFloat = 1.10
    public static let leftPressurePinRelax: CGFloat = 0.24
    public static let leftPressurePinFloor: CGFloat = 0.18
    public static let leftPressureSpine: CGFloat = 0.20

    // Point count
    public static let pointCount = 56
}

// MARK: - Voice Packet

public struct VoicePacket: Equatable, Sendable {
    public var pos: CGFloat
    public var speed: CGFloat
    public var density: CGFloat
    public var strength: CGFloat
    public var spread: CGFloat
    public var spreadGrowth: CGFloat
    public var decay: CGFloat
    public var accent: CGFloat
}

// MARK: - Waveform Engine

/// Physics-based waveform engine ported from Dialogue's `WaveformViews.swift`.
///
/// Drives a single-line waveform with voice-packet physics, ocean idle motion,
/// left pressure sink, and spectral feature response. Pure and deterministic
/// given `(features, isRecording, time)` so it is unit-testable without timers.
public final class WaveformEngine {
    // Render features (smoothed)
    private var renderFeatures = AudioFeatures.zero
    private var targetFeatures = AudioFeatures.zero

    // Derived envelopes
    private var speechDrive: CGFloat = 0
    private var speechPulse: CGFloat = 0
    private var edgeOnset: CGFloat = 0
    private var leftPressure: CGFloat = 0

    // Time
    private var lastTime: TimeInterval?
    private var timeOffset: CGFloat = 0
    private var elapsedTime: CGFloat = 0
    private var voicePhase: CGFloat = 0

    // Packet state
    private var packets: [VoicePacket] = []
    private var packetGap: CGFloat = WaveConst.voiceInjectionCadence
    private var lastPacketAt: CGFloat = -1

    // Recording state
    private var isRecording = false

    public init() {}

    /// Active voice packets currently travelling right-to-left across the line.
    public var activePacketCount: Int { packets.count }

    /// Advance the simulation to an injected timestamp `time` (seconds).
    /// On the first call after `init()` or `reset()`, establishes the reference clock (`dt = 0`).
    /// Subsequent steps clamp `dt` to `0...0.05` s to match Dialogue's frame cap.
    public func update(features: AudioFeatures, isRecording: Bool, time: TimeInterval) {
        let dt: CGFloat
        if let prev = lastTime {
            dt = CGFloat(max(0, time - prev))
        } else {
            dt = 0
        }
        lastTime = time
        update(features: features, isRecording: isRecording, deltaSeconds: dt)
    }

    /// Push new audio features and advance the simulation by `deltaSeconds` (clamped to `0...0.05`).
    public func update(features: AudioFeatures, isRecording: Bool, deltaSeconds: CGFloat = 1.0 / 60.0) {
        self.isRecording = isRecording
        self.targetFeatures = isRecording ? features : .zero

        let dt = min(max(0, deltaSeconds), 0.05)
        elapsedTime += dt
        timeOffset += dt

        smoothFeatures(dt: dt)
        advanceEnvelopes(dt: dt)
        voicePhase += CGFloat.pi * 2 * WaveConst.voiceTravelSpeed * dt / max(0.12, WaveConst.voiceWavelength)
        advanceVoicePackets(dt: dt)
    }

    /// Compute waveform displacements for `pointCount` points (default `WaveConst.pointCount` = 56).
    ///
    /// Returns vertical offsets from center (positive = down), bounded within `±maxDisplacement`.
    public func displacements(pointCount: Int = WaveConst.pointCount, maxDisplacement: CGFloat) -> [CGFloat] {
        guard pointCount > 1, maxDisplacement > 0 else {
            return [CGFloat](repeating: 0, count: max(pointCount, 0))
        }

        var raw = [CGFloat](repeating: 0, count: pointCount)

        for i in 0..<pointCount {
            let pos = CGFloat(i) / CGFloat(pointCount - 1)
            let rest = restDisplacement(at: pos, maxDisplacement: maxDisplacement)

            let speechPresence = min(
                1.0,
                speechDrive * 1.12 + speechPulse * 0.42 + CGFloat(renderFeatures.mid) * 0.16
            )
            let restComponent = rest * max(0.72, 1.0 - speechPresence * 0.22)
            let voice = voiceDisplacement(
                at: pos,
                maxDisplacement: maxDisplacement,
                restDisplacement: rest,
                restComponent: restComponent
            )
            raw[i] = softLimit(restComponent + voice, maxDisplacement: maxDisplacement)
        }

        // Spatial smoothing: 0.18 / 0.64 / 0.18
        guard pointCount >= 3 else { return raw }
        var smoothed = [CGFloat](repeating: 0, count: pointCount)
        smoothed[0] = raw[0]
        smoothed[pointCount - 1] = raw[pointCount - 1]
        for i in 1..<(pointCount - 1) {
            smoothed[i] = raw[i - 1] * 0.18 + raw[i] * 0.64 + raw[i + 1] * 0.18
        }
        return smoothed
    }

    /// Reset all simulation state (call when a pill session ends).
    public func reset() {
        renderFeatures = .zero
        targetFeatures = .zero
        speechDrive = 0
        speechPulse = 0
        edgeOnset = 0
        leftPressure = 0
        lastTime = nil
        timeOffset = 0
        elapsedTime = 0
        voicePhase = 0
        packets.removeAll()
        packetGap = WaveConst.voiceInjectionCadence
        lastPacketAt = -1
        isRecording = false
    }

    // MARK: - Feature Smoothing (renderer-level, exponential)

    private func smoothFeatures(dt: CGFloat) {
        guard dt > 0 else { return }
        let t = targetFeatures
        var r = renderFeatures
        r.level = smoothValue(r.level, target: t.level, dt: dt, rise: 12, fall: 4.2)
        r.low = smoothValue(r.low, target: t.low, dt: dt, rise: 8.2, fall: 3.6)
        r.mid = smoothValue(r.mid, target: t.mid, dt: dt, rise: 9.2, fall: 4.1)
        r.high = smoothValue(r.high, target: t.high, dt: dt, rise: 10.2, fall: 4.4)
        r.transient = smoothValue(r.transient, target: t.transient, dt: dt, rise: 15, fall: 6)
        r.brightness = smoothValue(r.brightness, target: t.brightness, dt: dt, rise: 6.8, fall: 3.6)
        renderFeatures = r
    }

    private func smoothValue(_ current: Float, target: Float, dt: CGFloat, rise: CGFloat, fall: CGFloat) -> Float {
        let speed = CGFloat(target) > CGFloat(current) ? rise : fall
        let alpha = 1.0 - exp(-speed * dt)
        return Float(CGFloat(current) + (CGFloat(target) - CGFloat(current)) * alpha)
    }

    // MARK: - Envelope Advancement

    private func advanceEnvelopes(dt: CGFloat) {
        let t = targetFeatures
        let r = renderFeatures

        let driveTarget = min(
            1.0,
            CGFloat(t.level) * 0.96 + CGFloat(t.mid) * 0.26 + CGFloat(t.transient) * 0.38
        )
        let pulseTarget = min(
            1.0,
            CGFloat(t.transient) * 1.05 +
            max(0, CGFloat(t.level) - CGFloat(r.level) * 0.58) * 0.85 +
            max(0, CGFloat(t.mid) - CGFloat(r.mid) * 0.70) * 0.35
        )

        speechDrive = smoothCGFloat(speechDrive, target: driveTarget, dt: dt, rise: 10, fall: 3.4)
        speechPulse = smoothCGFloat(speechPulse, target: pulseTarget, dt: dt, rise: 18, fall: 7.2)

        let onsetTarget = min(
            1.0,
            CGFloat(t.transient) * 1.12 +
            max(0, CGFloat(t.level) - CGFloat(r.level)) * 1.10 +
            max(0, CGFloat(t.mid) - CGFloat(r.mid)) * 0.40
        )
        edgeOnset = smoothCGFloat(edgeOnset, target: onsetTarget, dt: dt, rise: 22, fall: 8.2)
    }

    private func smoothCGFloat(_ current: CGFloat, target: CGFloat, dt: CGFloat, rise: CGFloat, fall: CGFloat) -> CGFloat {
        let speed = target > current ? rise : fall
        let alpha = 1.0 - exp(-speed * dt)
        return current + (target - current) * alpha
    }

    // MARK: - Idle Ocean Motion

    private func restDisplacement(at pos: CGFloat, maxDisplacement: CGFloat) -> CGFloat {
        guard maxDisplacement > 0 else { return 0 }

        let edgeFalloff = pow(max(0, sin(pos * CGFloat.pi)), WaveConst.edgeFalloffExponent)
        let primary = sin(pos * CGFloat.pi * 2 * WaveConst.idlePrimaryFreq + timeOffset * WaveConst.idlePrimarySpeed)
        let secondary = sin(pos * CGFloat.pi * 2 * WaveConst.idleSecondaryFreq + timeOffset * WaveConst.idleSecondarySpeed + 0.55) * WaveConst.idleSecondaryAmp
        let amplitude = maxDisplacement * WaveConst.idleAmplitudeScale
        return (primary * 0.88 + secondary) * amplitude * edgeFalloff
    }

    private func oceanEnvelope(at pos: CGFloat) -> CGFloat {
        let clamped = max(0, min(1, pos))
        return 0.5 + 0.5 * sin(clamped * CGFloat.pi * 2 * 0.46 + timeOffset * (WaveConst.idlePrimarySpeed * 0.72) + 0.35)
    }

    // MARK: - Voice Packets

    private func advanceVoicePackets(dt: CGFloat) {
        guard isRecording else {
            speechDrive = 0
            speechPulse = 0
            edgeOnset = 0
            leftPressure = 0
            packetGap = WaveConst.voiceInjectionCadence
            packets.removeAll()
            lastPacketAt = -1
            return
        }

        let drive = min(
            1.0,
            speechDrive * 0.94 + CGFloat(renderFeatures.mid) * 0.20 + CGFloat(renderFeatures.level) * 0.08
        )
        let pulse = min(
            1.0,
            speechPulse * 0.92 + CGFloat(renderFeatures.transient) * 0.22
        )
        let onset = min(
            1.0,
            edgeOnset * 0.88 + pulse * 0.24
        )

        let ageSinceEmit: CGFloat = lastPacketAt < 0 ? .infinity : elapsedTime - lastPacketAt
        let canEmit = lastPacketAt < 0 ||
            ageSinceEmit >= packetGap ||
            (onset > 0.58 && ageSinceEmit >= 0.048)

        if drive > 0.05 && canEmit {
            let oceanPush: CGFloat = 0.92 + 0.12 * oceanEnvelope(at: 1.0)
            let packetSpeed = min(
                0.44,
                WaveConst.voiceTravelSpeed +
                speechDrive * WaveConst.voiceSpeedDrivePush +
                speechPulse * WaveConst.voiceSpeedPulsePush
            )
            let packetDensity = max(
                WaveConst.voiceDensityMin,
                min(
                    WaveConst.voiceDensityMax,
                    0.88 + CGFloat(renderFeatures.level) * WaveConst.voiceDensityLevelPush +
                    speechDrive * WaveConst.voiceDensityDrivePush
                )
            )
            let packetSpread = max(
                WaveConst.voicePacketMinSpread,
                min(
                    WaveConst.voicePacketMaxSpread,
                    WaveConst.voicePacketSpread +
                    CGFloat(renderFeatures.low) * 0.028 +
                    max(0, drive - pulse) * 0.024 -
                    pulse * 0.030 -
                    CGFloat(renderFeatures.brightness) * 0.014
                )
            )
            let packetSpreadGrowth = max(
                WaveConst.voicePacketSpreadGrowth,
                min(
                    WaveConst.voicePacketMaxSpreadGrowth,
                    WaveConst.voicePacketSpreadGrowth +
                    pulse * 0.020 +
                    CGFloat(renderFeatures.brightness) * 0.008
                )
            )
            let strength = min(
                0.98,
                (0.08 + drive * 0.42 + pulse * 0.28 + CGFloat(renderFeatures.level) * 0.14) * oceanPush
            )
            let decay = max(
                0.16,
                0.34 - CGFloat(renderFeatures.level) * 0.07 -
                CGFloat(renderFeatures.low) * 0.04 +
                max(0, 0.24 - pulse) * 0.12
            )
            let accent: CGFloat = 0.84 + pulse * 0.34

            packets.append(VoicePacket(
                pos: WaveConst.voicePacketSpawnPos,
                speed: packetSpeed,
                density: packetDensity,
                strength: strength,
                spread: packetSpread,
                spreadGrowth: packetSpreadGrowth,
                decay: decay,
                accent: accent
            ))
            lastPacketAt = elapsedTime

            // Compute next gap
            var nextGap = WaveConst.voiceInjectionCadence +
                max(0, 0.24 - CGFloat(renderFeatures.level)) * 0.18 +
                max(0, 0.38 - onset) * 0.12 -
                onset * 0.065
            if onset > 0.72 {
                nextGap -= 0.050
            } else if onset < 0.16 && drive < 0.20 {
                nextGap += 0.035
            }
            packetGap = max(WaveConst.voiceMinCadence, min(WaveConst.voiceMaxCadence, nextGap))
        }

        // Advance existing packets
        var pressureTarget: CGFloat = 0
        packets = packets.compactMap { packet in
            var p = packet
            p.pos -= p.speed * dt
            p.strength *= CGFloat(exp(-Double(dt * p.decay)))

            let leftZone = max(0, min(1, (WaveConst.leftPressureZone - p.pos) / WaveConst.leftPressureZone))
            if leftZone > 0 {
                pressureTarget += p.strength * leftZone * (0.80 + p.speed / max(WaveConst.voiceTravelSpeed, 1e-6) * 0.20)
                p.strength *= CGFloat(exp(-Double(dt * WaveConst.leftPressureAbsorb * leftZone)))
            }
            p.spread = min(0.20, p.spread + dt * p.spreadGrowth)

            guard p.pos > -0.30, p.strength > 0.02 else { return nil }
            return p
        }

        leftPressure = smoothCGFloat(leftPressure, target: max(0, min(1, pressureTarget * 0.74)), dt: dt, rise: 10, fall: 1.5)
    }

    // MARK: - Voice Displacement

    private func voiceDisplacement(
        at pos: CGFloat,
        maxDisplacement: CGFloat,
        restDisplacement rest: CGFloat,
        restComponent: CGFloat
    ) -> CGFloat {
        guard maxDisplacement > 0, !packets.isEmpty else { return 0 }

        var envelopeStrength: CGFloat = 0
        var accentStrength: CGFloat = 0
        var phaseBend: CGFloat = 0
        var densityStrength: CGFloat = 0

        for packet in packets {
            let distance = pos - packet.pos
            let gaussian = CGFloat(exp(-Double(distance * distance) / Double(2.0 * packet.spread * packet.spread)))
            envelopeStrength += packet.strength * gaussian
            accentStrength = max(accentStrength, packet.accent * gaussian)
            densityStrength += packet.density * packet.strength * gaussian

            let phaseSpread = packet.spread * WaveConst.voicePhaseSpreadMult
            let phaseGaussian = CGFloat(exp(-Double(distance * distance) / Double(2.0 * phaseSpread * phaseSpread)))
            phaseBend += packet.strength * (distance / max(phaseSpread, 1e-6)) * phaseGaussian * WaveConst.voicePhaseBend
        }

        guard envelopeStrength > 0 else { return 0 }

        let restRatio = rest / max(1, maxDisplacement)
        let oceanPhase = restRatio * 0.46 + (oceanEnvelope(at: pos) - 0.5) * 0.22
        let shapedEnvelope = 1.0 - CGFloat(exp(-Double(envelopeStrength * 0.95)))
        let localPhaseBend = max(-0.48, min(0.48, phaseBend * (0.72 + shapedEnvelope * 0.22)))
        let voiceDensity = max(
            WaveConst.voiceDensityMin,
            min(
                WaveConst.voiceDensityMax,
                densityStrength / max(envelopeStrength, 1e-6)
            )
        )
        let localDensity: CGFloat = 1.0 + (voiceDensity - 1.0) * min(1, shapedEnvelope * 0.92)

        let spatialPhase = pos * CGFloat.pi * 2 / max(0.12, WaveConst.voiceWavelength)
        let carrier = sin(spatialPhase * localDensity + voicePhase + oceanPhase + localPhaseBend)

        // Left anchor with pressure
        let baseLeftAnchor = pow(max(0, sin(max(0, min(1, pos)) * (CGFloat.pi / 2))), 1.02)
        let leftYield = leftPressure * CGFloat(exp(-Double(max(0, pos) * 8.5)))
        let leftAnchor = baseLeftAnchor * (1.0 - leftYield * WaveConst.leftPressurePinRelax) + leftYield * WaveConst.leftPressurePinFloor

        let oceanBias = max(0.78, min(1.18, 0.98 + restRatio * 0.28))
        let oceanLift: CGFloat = 0.88 + 0.22 * oceanEnvelope(at: pos)
        let accentScale: CGFloat = 0.72 + 0.34 * min(1, accentStrength)

        // Speech spine
        var speechSpine = (rest * (0.18 + 0.16 * oceanEnvelope(at: pos)) + maxDisplacement * (oceanEnvelope(at: pos) - 0.5) * 0.12) * min(0.42, 0.14 + shapedEnvelope * 0.30)
        speechSpine += (restComponent * 0.22 + maxDisplacement * (oceanEnvelope(at: pos) - 0.5) * 0.08) * leftPressure * WaveConst.leftPressureSpine * CGFloat(exp(-Double(max(0, pos) * 7.2)))

        let availableHeadroom = max(0, maxDisplacement * 0.96 - abs(restComponent + speechSpine))
        let waveAmplitude = availableHeadroom * shapedEnvelope * 0.92 * leftAnchor * oceanBias * oceanLift * accentScale

        return speechSpine + waveAmplitude * carrier
    }

    // MARK: - Soft Limit

    private func softLimit(_ value: CGFloat, maxDisplacement: CGFloat) -> CGFloat {
        guard maxDisplacement > 0 else { return 0 }
        return tanh(value / (maxDisplacement * 0.82)) * maxDisplacement * 0.92
    }
}
