import Accelerate
import Foundation

// MARK: - Audio Features

/// Six-channel audio feature vector ported from Dialogue's waveform system.
///
/// All values are normalized to 0…1. `WaveformEngine` uses these to drive
/// voice-packet physics: `level` controls overall amplitude, `mid`/`transient`
/// trigger packet emission, `low` affects spread, `high`/`brightness` modulate
/// density and decay.
public struct AudioFeatures: Equatable, Sendable {
    public var level: Float = 0
    public var low: Float = 0
    public var mid: Float = 0
    public var high: Float = 0
    public var transient: Float = 0
    public var brightness: Float = 0

    public static let zero = AudioFeatures()

    public init(
        level: Float = 0,
        low: Float = 0,
        mid: Float = 0,
        high: Float = 0,
        transient: Float = 0,
        brightness: Float = 0
    ) {
        self.level = level
        self.low = low
        self.mid = mid
        self.high = high
        self.transient = transient
        self.brightness = brightness
    }

    /// Synthesise features from a single scalar level 0…1 (Dialogue's legacy fallback path).
    public static func fromLevel(_ rawLevel: Float) -> AudioFeatures {
        let level = max(0, min(1, rawLevel))
        guard level > 0 else { return .zero }
        return AudioFeatures(
            level: level,
            low: level * 0.4,
            mid: level * 0.6,
            high: level * 0.3,
            transient: 0,
            brightness: 0.3
        )
    }
}

// MARK: - Feature Extractor

/// Extracts 6-channel spectral audio features from mono Float32 PCM windows using
/// Accelerate/vDSP real-to-complex FFT.
///
/// Frequency bands (any sample rate; companion records 16 kHz, mic taps are often 48 kHz):
/// - Low: 70–260 Hz (voice fundamental)
/// - Mid: 260–1800 Hz (formants, intelligibility)
/// - High: 1800–6000 Hz (sibilants, presence)
///
/// Not internally synchronized — own one instance per serial queue or protect with a lock.
public final class AudioFeatureExtractor: @unchecked Sendable {
    /// Preferred FFT window size (~1024 frames).
    public static let preferredWindowSize = 1024

    private var fftSetup: FFTSetup?
    private var fftLog2N: vDSP_Length = 0
    private var fftN: Int = 0
    private var cachedSampleRate: Float = 0

    // Reusable FFT buffers (allocated once per FFT size, reused each frame).
    private var windowBuffer: [Float] = []
    private var windowedSamples: [Float] = []
    private var realPart: [Float] = []
    private var imagPart: [Float] = []
    private var powerBuffer: [Float] = []
    private var freqBins: [Float] = []

    // Envelope state
    private var previous = AudioFeatures.zero
    private var prevLevelRaw: Float = 0
    private var prevMidRaw: Float = 0
    private var prevHighRaw: Float = 0

    private let defaultSampleRate: Double

    public init(sampleRate: Double = 16_000) {
        self.defaultSampleRate = sampleRate
    }

    deinit {
        if let setup = fftSetup {
            vDSP_destroy_fftsetup(setup)
        }
    }

    /// Extract audio features from a mono Float32 buffer at the given sample rate.
    public func extract(from samples: UnsafeBufferPointer<Float>, sampleRate: Double? = nil) -> AudioFeatures {
        let count = samples.count
        guard count > 0, let base = samples.baseAddress else { return .zero }

        let sr = Float(sampleRate ?? defaultSampleRate)
        guard sr > 0 else { return .zero }

        // --- RMS + Peak → raw level ---
        var sumSq: Float = 0
        var peak: Float = 0
        vDSP_svesq(base, 1, &sumSq, vDSP_Length(count))
        vDSP_maxmgv(base, 1, &peak, vDSP_Length(count))
        let rms = sqrtf(sumSq / Float(count))
        let rawLevel = min(max(rms * 4.0, peak * 1.75), 1.0)

        // --- FFT → power spectrum ---
        let n = fftSize(for: count)
        ensureFFTSetup(n: n, sampleRate: sr)

        let halfN = fftN / 2 + 1
        let binWidth = sr / Float(fftN)

        computePowerSpectrum(base: base, count: count)

        // --- Band energies ---
        let lowRaw = bandValue(binWidth: binWidth, halfN: halfN, lowHz: 70, highHz: 260, gain: 18.0)
        let midRaw = bandValue(binWidth: binWidth, halfN: halfN, lowHz: 260, highHz: 1800, gain: 20.0)
        let highRaw = bandValue(binWidth: binWidth, halfN: halfN, lowHz: 1800, highHz: 6000, gain: 26.0)

        // --- Spectral centroid → brightness ---
        var totalPower: Float = 0
        vDSP_sve(powerBuffer, 1, &totalPower, vDSP_Length(halfN))
        var centroid: Float = 0
        if totalPower > 0 {
            var weightedSum: Float = 0
            vDSP_dotpr(freqBins, 1, powerBuffer, 1, &weightedSum, vDSP_Length(halfN))
            centroid = weightedSum / totalPower
        }
        let brightnessRaw = clamp((centroid - 400.0) / 3200.0)

        // --- Transient detection (frame-to-frame delta) ---
        let transientRaw = clamp(
            max(0, rawLevel - prevLevelRaw) * 4.0 +
            max(0, midRaw - prevMidRaw) * 2.6 +
            max(0, highRaw - prevHighRaw) * 1.8
        )

        prevLevelRaw = rawLevel
        prevMidRaw = midRaw
        prevHighRaw = highRaw

        // --- Envelope following (attack/release smoothing) ---
        let levelTarget = max(rawLevel, 0.45 * midRaw + 0.28 * lowRaw + 0.18 * highRaw)

        let features = AudioFeatures(
            level: follow(previous.level, target: levelTarget, attack: 0.45, release: 0.14),
            low: follow(previous.low, target: lowRaw, attack: 0.34, release: 0.12),
            mid: follow(previous.mid, target: midRaw, attack: 0.45, release: 0.15),
            high: follow(previous.high, target: highRaw, attack: 0.52, release: 0.18),
            transient: follow(previous.transient, target: transientRaw, attack: 0.82, release: 0.16),
            brightness: follow(previous.brightness, target: brightnessRaw, attack: 0.35, release: 0.20)
        )

        previous = features
        return features
    }

    /// Convenience overload for `[Float]`.
    public func extract(from samples: [Float], sampleRate: Double? = nil) -> AudioFeatures {
        samples.withUnsafeBufferPointer { extract(from: $0, sampleRate: sampleRate) }
    }

    /// Reset envelope and transient state (call when recording stops).
    public func reset() {
        previous = .zero
        prevLevelRaw = 0
        prevMidRaw = 0
        prevHighRaw = 0
    }

    // MARK: - FFT Internals

    /// Pick a power-of-2 window size up to `preferredWindowSize` (1024), floor at 64.
    private func fftSize(for sampleCount: Int) -> Int {
        if sampleCount >= Self.preferredWindowSize { return Self.preferredWindowSize }
        if sampleCount < 64 { return 64 }
        let log2N = Int(floor(log2(Double(sampleCount))))
        return 1 << log2N
    }

    private func ensureFFTSetup(n: Int, sampleRate: Float) {
        if n != fftN {
            if let old = fftSetup {
                vDSP_destroy_fftsetup(old)
                fftSetup = nil
            }
            let log2N = vDSP_Length(round(log2(Double(n))))
            fftLog2N = log2N
            fftN = n
            fftSetup = vDSP_create_fftsetup(log2N, FFTRadix(kFFTRadix2))

            windowBuffer = [Float](repeating: 0, count: n)
            vDSP_hann_window(&windowBuffer, vDSP_Length(n), Int32(vDSP_HANN_NORM))

            let halfN = n / 2
            windowedSamples = [Float](repeating: 0, count: n)
            realPart = [Float](repeating: 0, count: halfN)
            imagPart = [Float](repeating: 0, count: halfN)
            powerBuffer = [Float](repeating: 0, count: halfN + 1)
            cachedSampleRate = 0 // force freqBins rebuild
        }

        if cachedSampleRate != sampleRate {
            cachedSampleRate = sampleRate
            let halfN = fftN / 2 + 1
            let binWidth = sampleRate / Float(fftN)
            freqBins = [Float](repeating: 0, count: halfN)
            for i in 0..<halfN {
                freqBins[i] = Float(i) * binWidth
            }
        }
    }

    private func computePowerSpectrum(base: UnsafePointer<Float>, count: Int) {
        guard let fftSetup, fftN > 0 else { return }

        let n = fftN
        let halfN = n / 2

        // Take the most recent `n` samples (or zero-pad if `count < n`).
        let startOffset = max(0, count - n)
        let copyCount = min(count, n)
        let src = base + startOffset

        if copyCount == n {
            vDSP_vmul(src, 1, windowBuffer, 1, &windowedSamples, 1, vDSP_Length(n))
        } else {
            for i in 0..<copyCount {
                windowedSamples[i] = src[i] * windowBuffer[i]
            }
            for i in copyCount..<n {
                windowedSamples[i] = 0
            }
        }

        // Pack `n` real samples into `n / 2` split-complex pairs for real-to-complex FFT.
        windowedSamples.withUnsafeBufferPointer { inputPtr in
            realPart.withUnsafeMutableBufferPointer { realPtr in
                imagPart.withUnsafeMutableBufferPointer { imagPtr in
                    inputPtr.baseAddress!.withMemoryRebound(to: DSPComplex.self, capacity: halfN) { complexPtr in
                        var split = DSPSplitComplex(realp: realPtr.baseAddress!, imagp: imagPtr.baseAddress!)
                        vDSP_ctoz(complexPtr, 2, &split, 1, vDSP_Length(halfN))
                        vDSP_fft_zrip(fftSetup, &split, 1, fftLog2N, FFTDirection(kFFTDirection_Forward))
                    }
                }
            }
        }

        // Power (magnitude squared): DC in realPart[0], Nyquist in imagPart[0], bins 1..<halfN in realPart[i]/imagPart[i].
        // Scale by 0.25 (0.5 amplitude factor from vDSP_fft_zrip's 2x scaling) to match standard DFT magnitudes.
        powerBuffer[0] = (realPart[0] * realPart[0]) * 0.25
        powerBuffer[halfN] = (imagPart[0] * imagPart[0]) * 0.25
        for i in 1..<halfN {
            powerBuffer[i] = (realPart[i] * realPart[i] + imagPart[i] * imagPart[i]) * 0.25
        }
    }

    private func bandValue(binWidth: Float, halfN: Int, lowHz: Float, highHz: Float, gain: Float) -> Float {
        let lowBin = max(0, Int(lowHz / binWidth))
        let highBin = min(halfN, max(lowBin + 1, Int(highHz / binWidth)))
        guard lowBin < halfN, highBin > lowBin else { return 0 }

        let bandCount = highBin - lowBin
        var bandMean: Float = 0
        powerBuffer.withUnsafeBufferPointer { ptr in
            vDSP_meanv(ptr.baseAddress! + lowBin, 1, &bandMean, vDSP_Length(bandCount))
        }
        let bandRMS = sqrtf(bandMean)
        let normalized = bandRMS / max(1.0, Float(halfN) * 0.5)
        return clamp(normalized * gain)
    }

    // MARK: - Helpers

    private func follow(_ current: Float, target: Float, attack: Float, release: Float) -> Float {
        let speed = target > current ? attack : release
        return clamp(current + (target - current) * speed)
    }

    private func clamp(_ value: Float) -> Float {
        max(0, min(1, value))
    }
}
