import AVFoundation
import FluidAudio
import Foundation
import os
#if canImport(Speech)
import Speech
#endif

/// Streaming on-device transcription session backed by FluidAudio's `AudioStream` (for format
/// conversion and fixed-duration chunk buffering) and Apple's `SpeechAnalyzer` / `SpeechTranscriber`
/// (`reportingOptions: [.volatileResults, .fastResults]`).
public final class AppleSpeechStreamSession: @unchecked Sendable {
    public typealias ResultHandler = @Sendable (_ text: String, _ isFinal: Bool) -> Void

    private let inputSampleRate: Double
    private let localeIdentifier: String
    private let targetFormat: AVAudioFormat
    private let audioStream: AudioStream
    private let sourceFormat: AVAudioFormat
    private let totalInputSamples = OSAllocatedUnfairLock<UInt64>(initialState: 0)
    private let closed = OSAllocatedUnfairLock<Bool>(initialState: false)

    #if canImport(Speech)
    private let finishImpl: () async -> AppleSpeechTranscript
    private let cancelImpl: () async -> Void
    #endif

    #if canImport(Speech)
    @available(macOS 26.0, iOS 26.0, *)
    private init(
        inputSampleRate: Double,
        locale: Locale,
        targetFormat: AVAudioFormat,
        audioStream: AudioStream,
        sourceFormat: AVAudioFormat,
        finishImpl: @escaping () async -> AppleSpeechTranscript,
        cancelImpl: @escaping () async -> Void
    ) {
        self.inputSampleRate = inputSampleRate
        self.localeIdentifier = locale.identifier
        self.targetFormat = targetFormat
        self.audioStream = audioStream
        self.sourceFormat = sourceFormat
        self.finishImpl = finishImpl
        self.cancelImpl = cancelImpl
    }
    #endif

    /// Open a streaming on-device session for `inputSampleRate` Hz mono Float32 PCM.
    /// Fails immediately with a visible reason on older OS versions or locales without an on-device model.
    public static func open(
        sampleRate: Double,
        localeIdentifier: String? = nil,
        onResult: @escaping ResultHandler
    ) async -> Result<AppleSpeechStreamSession, AppleSpeechStatus> {
        let osDesc = AppleSpeechEngine.currentOSDescription()
        guard sampleRate > 0 else {
            return .failure(
                AppleSpeechStatus(
                    available: false,
                    locale: nil,
                    osVersion: osDesc,
                    reason: "invalid sample rate: \(sampleRate)"
                )
            )
        }
        #if canImport(Speech)
        guard #available(macOS 26.0, iOS 26.0, *) else {
            return .failure(
                AppleSpeechStatus(
                    available: false,
                    locale: nil,
                    osVersion: osDesc,
                    reason: "Apple SpeechAnalyzer requires \(AppleSpeechEngine.minimumOSRequirement) (running \(osDesc))"
                )
            )
        }
        let locale: Locale
        switch await AppleSpeechEngine.resolveInstalledLocale(localeIdentifier: localeIdentifier, osDesc: osDesc) {
        case .success(let loc):
            locale = loc
        case .failure(let st):
            return .failure(st)
        }

        let transcriber = SpeechTranscriber(
            locale: locale,
            transcriptionOptions: [],
            reportingOptions: [.volatileResults, .fastResults],
            attributeOptions: []
        )
        let targetFormat = await AppleSpeechEngine.bestFormat(for: transcriber)
        guard let sourceFormat = AVAudioFormat(
            commonFormat: .pcmFormatFloat32,
            sampleRate: sampleRate,
            channels: 1,
            interleaved: false
        ) else {
            return .failure(
                AppleSpeechStatus(
                    available: false,
                    locale: locale.identifier,
                    osVersion: osDesc,
                    reason: "unsupported input sample rate: \(sampleRate)"
                )
            )
        }

        let audioStream: AudioStream
        do {
            audioStream = try AudioStream(
                chunkDuration: 0.2,
                chunkSkip: 0.2,
                chunkingStrategy: .useFixedSkip,
                startupStrategy: .waitForFullChunk,
                sampleRate: targetFormat.sampleRate,
                bufferCapacitySeconds: 4.0
            )
        } catch {
            return .failure(
                AppleSpeechStatus(
                    available: false,
                    locale: locale.identifier,
                    osVersion: osDesc,
                    reason: "FluidAudio AudioStream init failed: \(error.localizedDescription)"
                )
            )
        }

        let (inputStream, continuation) = AsyncStream<AnalyzerInput>.makeStream()
        audioStream.bind { chunk, _ in
            guard !chunk.isEmpty else { return }
            if let buffer = try? AppleSpeechEngine.makePCMBuffer(samples: chunk[...], format: targetFormat) {
                continuation.yield(AnalyzerInput(buffer: buffer))
            }
        }

        let analyzer = SpeechAnalyzer(modules: [transcriber])
        let collectTask = Task<String, Error> {
            var committed = ""
            for try await result in transcriber.results {
                let piece = String(result.text.characters)
                if result.isFinal {
                    let trimmedPiece = piece.trimmingCharacters(in: .whitespacesAndNewlines)
                    if !trimmedPiece.isEmpty {
                        if !committed.isEmpty {
                            committed += " "
                        }
                        committed += trimmedPiece
                        onResult(committed, true)
                    }
                } else {
                    let trimmedVolatile = piece.trimmingCharacters(in: .whitespacesAndNewlines)
                    if !trimmedVolatile.isEmpty {
                        let combined = committed.isEmpty ? trimmedVolatile : "\(committed) \(trimmedVolatile)"
                        onResult(combined, false)
                    }
                }
            }
            return committed
        }

        do {
            try await analyzer.start(inputSequence: inputStream)
        } catch {
            audioStream.unbind()
            continuation.finish()
            collectTask.cancel()
            return .failure(
                AppleSpeechStatus(
                    available: false,
                    locale: locale.identifier,
                    osVersion: osDesc,
                    reason: "Apple SpeechAnalyzer failed to start: \(error.localizedDescription)"
                )
            )
        }

        let totalSamplesRef = OSAllocatedUnfairLock<UInt64>(initialState: 0)
        let session = AppleSpeechStreamSession(
            inputSampleRate: sampleRate,
            locale: locale,
            targetFormat: targetFormat,
            audioStream: audioStream,
            sourceFormat: sourceFormat,
            finishImpl: {
                // Flush any partial tail (< chunkSize) held inside FluidAudio's AudioStream.
                let pad = [Float](repeating: 0.0, count: audioStream.chunkSize)
                try? audioStream.write(from: pad)
                audioStream.unbind()
                continuation.finish()
                let total = totalSamplesRef.withLock { $0 }
                let durationMs = UInt64((Double(total) * 1000.0 / sampleRate).rounded())
                do {
                    try await analyzer.finalizeAndFinishThroughEndOfInput()
                    let finalText = try await collectTask.value
                    return AppleSpeechTranscript(
                        text: finalText.trimmingCharacters(in: .whitespacesAndNewlines),
                        durationMs: durationMs,
                        locale: locale.identifier
                    )
                } catch {
                    collectTask.cancel()
                    return AppleSpeechTranscript(
                        text: "",
                        durationMs: durationMs,
                        locale: locale.identifier,
                        error: "Apple SpeechAnalyzer stream finish failed: \(error.localizedDescription)"
                    )
                }
            },
            cancelImpl: {
                audioStream.unbind()
                continuation.finish()
                await analyzer.cancelAndFinishNow()
                collectTask.cancel()
            }
        )
        // Share sample counter via push wrapper below.
        session.onPushCount = { added in
            totalSamplesRef.withLock { $0 += added }
        }
        return .success(session)
        #else
        return .failure(
            AppleSpeechStatus(
                available: false,
                locale: nil,
                osVersion: osDesc,
                reason: "Apple Speech framework is not available on \(osDesc)"
            )
        )
        #endif
    }

    private var onPushCount: ((UInt64) -> Void)?

    /// Push mono Float32 PCM samples at `inputSampleRate` Hz into FluidAudio's `AudioStream`.
    public func push(samples: UnsafeBufferPointer<Float>) throws {
        let count = samples.count
        guard count > 0 else { return }
        let isClosed = closed.withLock { $0 }
        guard !isClosed else { return }
        let added = UInt64(count)
        totalInputSamples.withLock { $0 += added }
        onPushCount?(added)

        let frameCount = AVAudioFrameCount(count)
        guard let buffer = AVAudioPCMBuffer(pcmFormat: sourceFormat, frameCapacity: frameCount),
            let dst = buffer.floatChannelData?[0],
            let src = samples.baseAddress
        else {
            throw NSError(
                domain: "VoiceAppleShim",
                code: 4,
                userInfo: [NSLocalizedDescriptionKey: "failed to build source AVAudioPCMBuffer"]
            )
        }
        buffer.frameLength = frameCount
        dst.update(from: src, count: count)
        try audioStream.write(from: buffer)
    }

    /// Flush remaining buffered audio, finalize `SpeechAnalyzer`, and return the full final transcript.
    public func finish() async -> AppleSpeechTranscript {
        let alreadyClosed = closed.withLock { state -> Bool in
            let was = state
            state = true
            return was
        }
        if alreadyClosed {
            let total = totalInputSamples.withLock { $0 }
            let durationMs = UInt64((Double(total) * 1000.0 / inputSampleRate).rounded())
            return AppleSpeechTranscript(text: "", durationMs: durationMs, locale: localeIdentifier)
        }
        #if canImport(Speech)
        return await finishImpl()
        #else
        return AppleSpeechTranscript(text: "", durationMs: 0, locale: "", error: "Speech framework unavailable")
        #endif
    }

    /// Cancel and tear down without waiting for finalization.
    public func cancel() async {
        let alreadyClosed = closed.withLock { state -> Bool in
            let was = state
            state = true
            return was
        }
        guard !alreadyClosed else { return }
        #if canImport(Speech)
        await cancelImpl()
        #endif
    }
}
