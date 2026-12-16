import AVFoundation
import FluidAudio
import Foundation
#if canImport(Speech)
import Speech
#endif

/// Availability and readiness snapshot returned across the C ABI as JSON.
public struct AppleSpeechStatus: Codable, Sendable, Equatable, Error {
    /// True iff Apple's on-device SpeechAnalyzer can transcribe right now for `locale`.
    public let available: Bool
    /// Resolved locale identifier (e.g. `en_US`) when supported/installed.
    public let locale: String?
    /// Host OS name and version (e.g. `macOS 26.7.3` or `iOS 26.0`).
    public let osVersion: String
    /// Human-readable reason when `available == false`.
    public let reason: String?

    public init(available: Bool, locale: String?, osVersion: String, reason: String?) {
        self.available = available
        self.locale = locale
        self.osVersion = osVersion
        self.reason = reason
    }
}

/// Transcription result returned across the C ABI as JSON.
public struct AppleSpeechTranscript: Codable, Sendable, Equatable {
    /// Transcribed text (trimmed).
    public let text: String
    /// Audio duration in milliseconds.
    public let durationMs: UInt64
    /// Locale identifier used for recognition (empty on error).
    public let locale: String
    /// Non-nil when transcription could not run or failed.
    public let error: String?

    public init(text: String, durationMs: UInt64, locale: String, error: String? = nil) {
        self.text = text
        self.durationMs = durationMs
        self.locale = locale
        self.error = error
    }
}

/// Core on-device speech recognition engine combining FluidAudio's `AudioConverter` / `AudioStream`
/// with Apple's `SpeechAnalyzer` + `SpeechTranscriber` (`macOS 26+` / `iOS 26+`).
///
/// Strictly on-device: never invokes server/cloud recognition. On older OS releases or locales
/// without an installed on-device speech model, returns an explicit unavailable reason so the
/// caller falls back to the existing backend.
public enum AppleSpeechEngine {
    /// Minimum OS description surfaced in diagnostics.
    public static let minimumOSRequirement = "macOS 26 / iOS 26 or later"

    /// Human-readable OS name and version for error/status messages.
    public static func currentOSDescription() -> String {
        let v = ProcessInfo.processInfo.operatingSystemVersion
        #if os(iOS)
        let name = "iOS"
        #elseif os(macOS)
        let name = "macOS"
        #else
        let name = "Apple OS"
        #endif
        return "\(name) \(v.majorVersion).\(v.minorVersion).\(v.patchVersion)"
    }

    /// Canonical BCP-47 comparison (`en_US` == `en-US`, case-insensitive).
    static func canonicalBCP47(_ locale: Locale) -> String {
        locale.identifier(.bcp47).lowercased()
    }

    /// Resolve `localeIdentifier` (or `Locale.current` when nil/empty) and check strictly on-device readiness.
    public static func status(localeIdentifier: String? = nil) async -> AppleSpeechStatus {
        let osDesc = currentOSDescription()
        #if canImport(Speech)
        guard #available(macOS 26.0, iOS 26.0, *) else {
            return AppleSpeechStatus(
                available: false,
                locale: nil,
                osVersion: osDesc,
                reason: "Apple SpeechAnalyzer requires \(minimumOSRequirement) (running \(osDesc))"
            )
        }
        return await status26(localeIdentifier: localeIdentifier, osDesc: osDesc)
        #else
        return AppleSpeechStatus(
            available: false,
            locale: nil,
            osVersion: osDesc,
            reason: "Apple Speech framework is not available on \(osDesc)"
        )
        #endif
    }

    #if canImport(Speech)
    @available(macOS 26.0, iOS 26.0, *)
    static func resolveInstalledLocale(
        localeIdentifier: String?,
        osDesc: String
    ) async -> Result<Locale, AppleSpeechStatus> {
        guard SpeechTranscriber.isAvailable else {
            return .failure(
                AppleSpeechStatus(
                    available: false,
                    locale: nil,
                    osVersion: osDesc,
                    reason: "Apple SpeechTranscriber is not available on this device"
                )
            )
        }
        let requested: Locale
        if let raw = localeIdentifier?.trimmingCharacters(in: .whitespacesAndNewlines), !raw.isEmpty {
            requested = Locale(identifier: raw)
        } else {
            requested = Locale.current
        }
        guard let supported = await SpeechTranscriber.supportedLocale(equivalentTo: requested) else {
            return .failure(
                AppleSpeechStatus(
                    available: false,
                    locale: nil,
                    osVersion: osDesc,
                    reason: "Apple SpeechAnalyzer does not support locale '\(requested.identifier)' on device"
                )
            )
        }
        let installed = await SpeechTranscriber.installedLocales
        let targetKey = canonicalBCP47(supported)
        let inInstalled = installed.contains { canonicalBCP47($0) == targetKey }
        if inInstalled {
            return .success(supported)
        }
        let probe = SpeechTranscriber(locale: supported, preset: .transcription)
        let assetStatus = await AssetInventory.status(forModules: [probe])
        if assetStatus == .installed {
            return .success(supported)
        }
        let detail: String
        switch assetStatus {
        case .downloading:
            detail = "Apple on-device speech model for locale '\(supported.identifier)' is still downloading"
        case .supported:
            detail = "Apple on-device speech model for locale '\(supported.identifier)' is not installed on this device"
        case .unsupported:
            detail = "Apple SpeechAnalyzer has no on-device model for locale '\(supported.identifier)'"
        case .installed:
            return .success(supported)
        @unknown default:
            detail = "Apple on-device speech model for locale '\(supported.identifier)' is not installed on this device"
        }
        return .failure(
            AppleSpeechStatus(
                available: false,
                locale: supported.identifier,
                osVersion: osDesc,
                reason: detail
            )
        )
    }

    @available(macOS 26.0, iOS 26.0, *)
    private static func status26(localeIdentifier: String?, osDesc: String) async -> AppleSpeechStatus {
        switch await resolveInstalledLocale(localeIdentifier: localeIdentifier, osDesc: osDesc) {
        case .success(let locale):
            return AppleSpeechStatus(
                available: true,
                locale: locale.identifier,
                osVersion: osDesc,
                reason: nil
            )
        case .failure(let status):
            return status
        }
    }
    #endif

    /// Pack mono Float32 samples (already at `format.sampleRate`) into an `AVAudioPCMBuffer` matching `format`.
    public static func makePCMBuffer(
        samples: ArraySlice<Float>,
        format: AVAudioFormat
    ) throws -> AVAudioPCMBuffer {
        let count = samples.count
        guard count > 0 else {
            throw NSError(
                domain: "VoiceAppleShim",
                code: 1,
                userInfo: [NSLocalizedDescriptionKey: "cannot build AVAudioPCMBuffer from empty slice"]
            )
        }
        let frameCount = AVAudioFrameCount(count)
        guard let buffer = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: frameCount) else {
            throw NSError(
                domain: "VoiceAppleShim",
                code: 2,
                userInfo: [NSLocalizedDescriptionKey: "failed to allocate AVAudioPCMBuffer for \(format)"]
            )
        }
        buffer.frameLength = frameCount
        let channels = Int(format.channelCount)

        switch format.commonFormat {
        case .pcmFormatFloat32:
            if format.isInterleaved {
                let dst = buffer.audioBufferList.pointee.mBuffers.mData!
                    .assumingMemoryBound(to: Float.self)
                for (i, sample) in samples.enumerated() {
                    for ch in 0..<channels {
                        dst[i * channels + ch] = sample
                    }
                }
            } else if let channelData = buffer.floatChannelData {
                samples.withUnsafeBufferPointer { src in
                    guard let base = src.baseAddress else { return }
                    for ch in 0..<channels {
                        channelData[ch].update(from: base, count: count)
                    }
                }
            }
        case .pcmFormatInt16:
            let scale = Float(Int16.max)
            if format.isInterleaved {
                let dst = buffer.audioBufferList.pointee.mBuffers.mData!
                    .assumingMemoryBound(to: Int16.self)
                for (i, sample) in samples.enumerated() {
                    let clamped = max(-1.0, min(1.0, sample))
                    let q = Int16((clamped * scale).rounded())
                    for ch in 0..<channels {
                        dst[i * channels + ch] = q
                    }
                }
            } else if let channelData = buffer.int16ChannelData {
                for (i, sample) in samples.enumerated() {
                    let clamped = max(-1.0, min(1.0, sample))
                    let q = Int16((clamped * scale).rounded())
                    for ch in 0..<channels {
                        channelData[ch][i] = q
                    }
                }
            }
        case .pcmFormatInt32:
            let scale = Double(Int32.max)
            if format.isInterleaved {
                let dst = buffer.audioBufferList.pointee.mBuffers.mData!
                    .assumingMemoryBound(to: Int32.self)
                for (i, sample) in samples.enumerated() {
                    let clamped = Double(max(-1.0, min(1.0, sample)))
                    let q = Int32((clamped * scale).rounded())
                    for ch in 0..<channels {
                        dst[i * channels + ch] = q
                    }
                }
            } else if let channelData = buffer.int32ChannelData {
                for (i, sample) in samples.enumerated() {
                    let clamped = Double(max(-1.0, min(1.0, sample)))
                    let q = Int32((clamped * scale).rounded())
                    for ch in 0..<channels {
                        channelData[ch][i] = q
                    }
                }
            }
        default:
            throw NSError(
                domain: "VoiceAppleShim",
                code: 3,
                userInfo: [NSLocalizedDescriptionKey: "unsupported analyzer audio format: \(format)"]
            )
        }
        return buffer
    }

    /// Transcribe mono Float32 PCM at `sampleRate` Hz on-device.
    /// Uses FluidAudio's `AudioConverter` to resample into `SpeechAnalyzer`'s preferred format.
    public static func transcribePCM(
        samples: [Float],
        sampleRate: Double,
        localeIdentifier: String? = nil
    ) async -> AppleSpeechTranscript {
        let osDesc = currentOSDescription()
        guard sampleRate > 0 else {
            return AppleSpeechTranscript(
                text: "",
                durationMs: 0,
                locale: "",
                error: "invalid sample rate: \(sampleRate)"
            )
        }
        let durationMs = UInt64((Double(samples.count) * 1000.0 / sampleRate).rounded())
        #if canImport(Speech)
        guard #available(macOS 26.0, iOS 26.0, *) else {
            return AppleSpeechTranscript(
                text: "",
                durationMs: durationMs,
                locale: "",
                error: "Apple SpeechAnalyzer requires \(minimumOSRequirement) (running \(osDesc))"
            )
        }
        let locale: Locale
        switch await resolveInstalledLocale(localeIdentifier: localeIdentifier, osDesc: osDesc) {
        case .success(let loc):
            locale = loc
        case .failure(let st):
            return AppleSpeechTranscript(
                text: "",
                durationMs: durationMs,
                locale: st.locale ?? "",
                error: st.reason ?? "Apple SpeechAnalyzer is unavailable"
            )
        }
        if samples.isEmpty {
            return AppleSpeechTranscript(text: "", durationMs: 0, locale: locale.identifier)
        }
        do {
            return try await runAnalyzerOnPCM(
                samples: samples,
                sampleRate: sampleRate,
                locale: locale,
                durationMs: durationMs
            )
        } catch {
            return AppleSpeechTranscript(
                text: "",
                durationMs: durationMs,
                locale: locale.identifier,
                error: "Apple SpeechAnalyzer failed: \(error.localizedDescription)"
            )
        }
        #else
        return AppleSpeechTranscript(
            text: "",
            durationMs: durationMs,
            locale: "",
            error: "Apple Speech framework is not available on \(osDesc)"
        )
        #endif
    }

    /// Transcribe an audio file at `path` on-device.
    /// Uses FluidAudio's `AudioConverter.resampleAudioFile` to decode and normalize any audio container
    /// (`wav`, `m4a`, `caf`, `aac`, `mp3`, etc.) before feeding `SpeechAnalyzer`.
    public static func transcribeFile(
        path: String,
        localeIdentifier: String? = nil
    ) async -> AppleSpeechTranscript {
        let osDesc = currentOSDescription()
        let url = URL(fileURLWithPath: path)
        guard FileManager.default.fileExists(atPath: path) else {
            return AppleSpeechTranscript(
                text: "",
                durationMs: 0,
                locale: "",
                error: "audio file not found: \(path)"
            )
        }
        #if canImport(Speech)
        guard #available(macOS 26.0, iOS 26.0, *) else {
            return AppleSpeechTranscript(
                text: "",
                durationMs: 0,
                locale: "",
                error: "Apple SpeechAnalyzer requires \(minimumOSRequirement) (running \(osDesc))"
            )
        }
        let locale: Locale
        switch await resolveInstalledLocale(localeIdentifier: localeIdentifier, osDesc: osDesc) {
        case .success(let loc):
            locale = loc
        case .failure(let st):
            return AppleSpeechTranscript(
                text: "",
                durationMs: 0,
                locale: st.locale ?? "",
                error: st.reason ?? "Apple SpeechAnalyzer is unavailable"
            )
        }
        do {
            let probe = SpeechTranscriber(locale: locale, preset: .transcription)
            let targetFormat = await bestFormat(for: probe)
            // FluidAudio's AudioConverter decodes and resamples the file to mono Float32 at targetFormat.sampleRate.
            let converter = AudioConverter(sampleRate: targetFormat.sampleRate)
            let samples = try converter.resampleAudioFile(url)
            let durationMs = UInt64((Double(samples.count) * 1000.0 / targetFormat.sampleRate).rounded())
            if samples.isEmpty {
                return AppleSpeechTranscript(text: "", durationMs: 0, locale: locale.identifier)
            }
            return try await runAnalyzerOnNormalizedPCM(
                samples: samples,
                targetFormat: targetFormat,
                locale: locale,
                durationMs: durationMs
            )
        } catch {
            return AppleSpeechTranscript(
                text: "",
                durationMs: 0,
                locale: locale.identifier,
                error: "Apple SpeechAnalyzer file transcription failed: \(error.localizedDescription)"
            )
        }
        #else
        return AppleSpeechTranscript(
            text: "",
            durationMs: 0,
            locale: "",
            error: "Apple Speech framework is not available on \(osDesc)"
        )
        #endif
    }

    #if canImport(Speech)
    @available(macOS 26.0, iOS 26.0, *)
    static func bestFormat(for transcriber: SpeechTranscriber) async -> AVAudioFormat {
        if let preferred = await SpeechAnalyzer.bestAvailableAudioFormat(compatibleWith: [transcriber]) {
            return preferred
        }
        return AVAudioFormat(
            commonFormat: .pcmFormatFloat32,
            sampleRate: 16_000,
            channels: 1,
            interleaved: false
        )!
    }

    @available(macOS 26.0, iOS 26.0, *)
    private static func runAnalyzerOnPCM(
        samples: [Float],
        sampleRate: Double,
        locale: Locale,
        durationMs: UInt64
    ) async throws -> AppleSpeechTranscript {
        let probe = SpeechTranscriber(locale: locale, preset: .transcription)
        let targetFormat = await bestFormat(for: probe)
        let converter = AudioConverter(sampleRate: targetFormat.sampleRate)
        let normalized = try converter.resample(samples, from: sampleRate)
        if normalized.isEmpty {
            return AppleSpeechTranscript(text: "", durationMs: durationMs, locale: locale.identifier)
        }
        return try await runAnalyzerOnNormalizedPCM(
            samples: normalized,
            targetFormat: targetFormat,
            locale: locale,
            durationMs: durationMs
        )
    }

    @available(macOS 26.0, iOS 26.0, *)
    private static func runAnalyzerOnNormalizedPCM(
        samples: [Float],
        targetFormat: AVAudioFormat,
        locale: Locale,
        durationMs: UInt64
    ) async throws -> AppleSpeechTranscript {
        let transcriber = SpeechTranscriber(locale: locale, preset: .transcription)
        let (inputStream, continuation) = AsyncStream<AnalyzerInput>.makeStream()
        let analyzer = SpeechAnalyzer(modules: [transcriber])

        let collectTask = Task<String, Error> {
            var parts: [String] = []
            for try await result in transcriber.results {
                if result.isFinal {
                    let s = String(result.text.characters).trimmingCharacters(in: .whitespacesAndNewlines)
                    if !s.isEmpty {
                        parts.append(s)
                    }
                }
            }
            return parts.joined(separator: " ")
        }

        try await analyzer.start(inputSequence: inputStream)

        // Feed ~1 s buffers so SpeechAnalyzer processes long clips smoothly without a giant single buffer.
        let chunkFrames = max(4096, Int(targetFormat.sampleRate))
        var offset = 0
        while offset < samples.count {
            let end = min(samples.count, offset + chunkFrames)
            let buffer = try makePCMBuffer(samples: samples[offset..<end], format: targetFormat)
            continuation.yield(AnalyzerInput(buffer: buffer))
            offset = end
        }
        continuation.finish()

        try await analyzer.finalizeAndFinishThroughEndOfInput()
        let text = try await collectTask.value
        return AppleSpeechTranscript(
            text: text.trimmingCharacters(in: .whitespacesAndNewlines),
            durationMs: durationMs,
            locale: locale.identifier
        )
    }
    #endif
}
