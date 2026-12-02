import CoreGraphics
import Foundation
import Testing
@testable import CompanionCore

// MARK: - Helpers

private func sineWave(frequency: Double, sampleRate: Double, count: Int, amplitude: Float = 0.5) -> [Float] {
    (0..<count).map { i in
        amplitude * Float(sin(2.0 * Double.pi * frequency * Double(i) / sampleRate))
    }
}

private func maxAbs(_ values: [CGFloat]) -> CGFloat {
    values.map { abs($0) }.max() ?? 0
}

// MARK: - WaveformEngine Tests

struct WaveformEngineTests {
    @Test func idleMotionBoundedAndMovesOverTime() {
        let engine = WaveformEngine()
        let maxD: CGFloat = 11

        engine.update(features: .zero, isRecording: false, time: 0)
        let d0 = engine.displacements(pointCount: WaveConst.pointCount, maxDisplacement: maxD)
        #expect(d0.count == WaveConst.pointCount)
        #expect(engine.activePacketCount == 0)

        var maxSeen: CGFloat = 0
        var moved = false
        for step in 1...60 {
            engine.update(features: .zero, isRecording: false, time: Double(step) / 60.0)
            let d = engine.displacements(pointCount: WaveConst.pointCount, maxDisplacement: maxD)
            #expect(d.count == WaveConst.pointCount)
            for v in d {
                #expect(!v.isNaN)
                #expect(abs(v) <= maxD)
            }
            maxSeen = max(maxSeen, maxAbs(d))
            if zip(d0, d).contains(where: { abs($0 - $1) > 0.05 }) {
                moved = true
            }
        }
        #expect(maxSeen > 0.5, "idle ocean wave should have non-zero amplitude")
        #expect(maxSeen <= maxD * 0.45, "idle swell should stay gentle relative to maxDisplacement")
        #expect(moved, "idle ocean motion should evolve over time")
    }

    @Test func loudSpeechSpawnsPacketsAndExceedsIdle() {
        let maxD: CGFloat = 11

        // Baseline idle peak over 2 seconds
        let idle = WaveformEngine()
        var idlePeak: CGFloat = 0
        for step in 0...120 {
            idle.update(features: .zero, isRecording: false, time: Double(step) / 60.0)
            idlePeak = max(idlePeak, maxAbs(idle.displacements(pointCount: WaveConst.pointCount, maxDisplacement: maxD)))
        }

        // Loud speech over 2 seconds (packets spawn on the right and travel left across the line)
        let speech = WaveformEngine()
        let loud = AudioFeatures(level: 0.85, low: 0.55, mid: 0.80, high: 0.45, transient: 0.70, brightness: 0.50)
        var speechPeak: CGFloat = 0
        var maxPackets = 0
        for step in 0...120 {
            speech.update(features: loud, isRecording: true, time: Double(step) / 60.0)
            maxPackets = max(maxPackets, speech.activePacketCount)
            let d = speech.displacements(pointCount: WaveConst.pointCount, maxDisplacement: maxD)
            for v in d {
                #expect(!v.isNaN)
                #expect(abs(v) <= maxD)
            }
            speechPeak = max(speechPeak, maxAbs(d))
        }

        #expect(maxPackets > 0, "loud speech must spawn voice packets")
        #expect(speechPeak > idlePeak * 1.5, "loud speech displacement (\(speechPeak)) should clearly exceed idle (\(idlePeak))")
    }

    @Test func edgesFallOffToNearZero() {
        let engine = WaveformEngine()
        let maxD: CGFloat = 11

        for step in 0...30 {
            engine.update(features: .zero, isRecording: false, time: Double(step) / 60.0)
            let d = engine.displacements(pointCount: WaveConst.pointCount, maxDisplacement: maxD)
            #expect(abs(d[0]) < 1e-4, "left edge should fall off to ~0 in idle (got \(d[0]))")
            #expect(abs(d[d.count - 1]) < 1e-4, "right edge should fall off to ~0 in idle (got \(d[d.count - 1]))")
        }

        // Even under active speech, the pinned left edge stays tightly damped near 0
        let loud = AudioFeatures(level: 0.75, low: 0.5, mid: 0.7, high: 0.4, transient: 0.5, brightness: 0.4)
        for step in 31...90 {
            engine.update(features: loud, isRecording: true, time: Double(step) / 60.0)
        }
        let dSpeech = engine.displacements(pointCount: WaveConst.pointCount, maxDisplacement: maxD)
        let interiorPeak = maxAbs(Array(dSpeech[8..<(dSpeech.count - 8)]))
        #expect(abs(dSpeech[0]) < interiorPeak * 0.25, "left edge should remain damped compared to interior")
    }

    @Test func deterministicGivenSameInputs() {
        let a = WaveformEngine()
        let b = WaveformEngine()
        let features = AudioFeatures(level: 0.6, low: 0.3, mid: 0.65, high: 0.25, transient: 0.4, brightness: 0.45)

        for step in 0...45 {
            let t = 100.0 + Double(step) / 60.0
            a.update(features: features, isRecording: true, time: t)
            b.update(features: features, isRecording: true, time: t)
        }

        #expect(a.activePacketCount == b.activePacketCount)
        #expect(a.displacements(maxDisplacement: 11) == b.displacements(maxDisplacement: 11))
    }

    @Test func resetClearsPacketsAndReplaysCleanly() {
        let engine = WaveformEngine()
        let loud = AudioFeatures(level: 0.8, low: 0.4, mid: 0.8, high: 0.3, transient: 0.6, brightness: 0.4)
        for step in 0...60 {
            engine.update(features: loud, isRecording: true, time: Double(step) / 60.0)
        }
        #expect(engine.activePacketCount > 0)

        engine.reset()
        #expect(engine.activePacketCount == 0)

        let fresh = WaveformEngine()
        engine.update(features: .zero, isRecording: false, time: 5.0)
        fresh.update(features: .zero, isRecording: false, time: 5.0)
        #expect(engine.displacements(maxDisplacement: 11) == fresh.displacements(maxDisplacement: 11))
    }
}

// MARK: - AudioFeatures & AudioFeatureExtractor Tests

struct AudioFeaturesTests {
    @Test func silenceProducesZeroFeatures() {
        let extractor = AudioFeatureExtractor(sampleRate: 16_000)
        let silence = [Float](repeating: 0, count: 1024)
        let f = extractor.extract(from: silence, sampleRate: 16_000)
        #expect(f.level == 0)
        #expect(f.low == 0)
        #expect(f.mid == 0)
        #expect(f.high == 0)
        #expect(f.transient == 0)
        #expect(f.brightness == 0)
    }

    @Test func sineWaveBandDominanceAt16kHz() {
        let sr = 16_000.0

        // Low band (70–260 Hz): 150 Hz sine
        let lowExt = AudioFeatureExtractor(sampleRate: sr)
        let lowTone = sineWave(frequency: 150, sampleRate: sr, count: 1024, amplitude: 0.25)
        var lowF = AudioFeatures.zero
        for _ in 0..<8 { lowF = lowExt.extract(from: lowTone, sampleRate: sr) }
        #expect(lowF.level > 0.2)
        #expect(lowF.low > lowF.mid && lowF.low > lowF.high, "150 Hz should dominate low band (got low=\(lowF.low) mid=\(lowF.mid) high=\(lowF.high))")

        // Mid band (260–1800 Hz): 800 Hz sine
        let midExt = AudioFeatureExtractor(sampleRate: sr)
        let midTone = sineWave(frequency: 800, sampleRate: sr, count: 1024, amplitude: 0.25)
        var midF = AudioFeatures.zero
        for _ in 0..<8 { midF = midExt.extract(from: midTone, sampleRate: sr) }
        #expect(midF.level > 0.2)
        #expect(midF.mid > midF.low && midF.mid > midF.high, "800 Hz should dominate mid band (got low=\(midF.low) mid=\(midF.mid) high=\(midF.high))")

        // High band (1800–6000 Hz): 3500 Hz sine
        let highExt = AudioFeatureExtractor(sampleRate: sr)
        let highTone = sineWave(frequency: 3500, sampleRate: sr, count: 1024, amplitude: 0.25)
        var highF = AudioFeatures.zero
        for _ in 0..<8 { highF = highExt.extract(from: highTone, sampleRate: sr) }
        #expect(highF.level > 0.2)
        #expect(highF.high > highF.low && highF.high > highF.mid, "3500 Hz should dominate high band (got low=\(highF.low) mid=\(highF.mid) high=\(highF.high))")
        #expect(highF.brightness > lowF.brightness, "3500 Hz should have higher brightness than 150 Hz")
    }

    @Test func sineWaveBandDominanceAt48kHz() {
        let sr = 48_000.0

        let midExt = AudioFeatureExtractor(sampleRate: sr)
        let midTone = sineWave(frequency: 900, sampleRate: sr, count: 1024, amplitude: 0.25)
        var midF = AudioFeatures.zero
        for _ in 0..<8 { midF = midExt.extract(from: midTone, sampleRate: sr) }
        #expect(midF.level > 0.2)
        #expect(midF.mid > midF.low && midF.mid > midF.high)

        let highExt = AudioFeatureExtractor(sampleRate: sr)
        let highTone = sineWave(frequency: 4000, sampleRate: sr, count: 1024, amplitude: 0.25)
        var highF = AudioFeatures.zero
        for _ in 0..<8 { highF = highExt.extract(from: highTone, sampleRate: sr) }
        #expect(highF.level > 0.2)
        #expect(highF.high > highF.low && highF.high > highF.mid)
    }

    @Test func onsetTriggersTransientAndAllChannelsClamped() {
        let extractor = AudioFeatureExtractor(sampleRate: 16_000)
        let silence = [Float](repeating: 0, count: 1024)
        _ = extractor.extract(from: silence, sampleRate: 16_000)

        let burst = sineWave(frequency: 1000, sampleRate: 16_000, count: 1024, amplitude: 0.9)
        let onset = extractor.extract(from: burst, sampleRate: 16_000)
        #expect(onset.transient > 0.3, "sudden onset from silence should spike transient (got \(onset.transient))")

        for v in [onset.level, onset.low, onset.mid, onset.high, onset.transient, onset.brightness] {
            #expect(v >= 0 && v <= 1)
        }
    }

    @Test func fromLevelFallback() {
        #expect(AudioFeatures.fromLevel(0) == .zero)
        #expect(AudioFeatures.fromLevel(-0.5) == .zero)

        let mid = AudioFeatures.fromLevel(0.5)
        #expect(abs(mid.level - 0.5) < 1e-5)
        #expect(abs(mid.low - 0.2) < 1e-5)
        #expect(abs(mid.mid - 0.3) < 1e-5)
        #expect(abs(mid.high - 0.15) < 1e-5)
        #expect(abs(mid.brightness - 0.3) < 1e-5)

        let clamped = AudioFeatures.fromLevel(2.5)
        #expect(clamped.level == 1.0)
    }
}
