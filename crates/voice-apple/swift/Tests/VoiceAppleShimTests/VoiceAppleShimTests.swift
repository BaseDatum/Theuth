import AVFoundation
import FluidAudio
import Foundation
import XCTest
@testable import VoiceAppleShim

final class VoiceAppleShimTests: XCTestCase {
    private func sampleWavURL() throws -> URL {
        let url =
            Bundle.module.url(forResource: "sample", withExtension: "wav")
            ?? Bundle.module.url(forResource: "sample", withExtension: "wav", subdirectory: "Resources")
        return try XCTUnwrap(url, "bundled sample.wav missing")
    }

    private func normalize(_ text: String) -> String {
        text.lowercased()
            .filter { $0.isLetter || $0.isNumber || $0.isWhitespace }
            .split(whereSeparator: \.isWhitespace)
            .joined(separator: " ")
    }

    func testUnsupportedLocaleRefusesWithVisibleReason() async {
        let status = await AppleSpeechEngine.status(localeIdentifier: "la")
        XCTAssertFalse(status.available)
        XCTAssertNotNil(status.reason)
        let reason = (status.reason ?? "").lowercased()
        XCTAssertTrue(
            reason.contains("locale") || reason.contains("requires") || reason.contains("not available"),
            "unexpected reason: \(status.reason ?? "<nil>")"
        )

        let res = await AppleSpeechEngine.transcribePCM(
            samples: [Float](repeating: 0, count: 1600),
            sampleRate: 16_000,
            localeIdentifier: "la"
        )
        XCTAssertNotNil(res.error)
    }

    func testFluidAudioConverterResamplesBundledWav() throws {
        let url = try sampleWavURL()
        let converter16 = AudioConverter(sampleRate: 16_000)
        let samples16 = try converter16.resampleAudioFile(url)
        XCTAssertGreaterThan(samples16.count, 16_000, "expected >1s of speech audio")

        let converter48 = AudioConverter(sampleRate: 48_000)
        let samples48 = try converter48.resample(samples16, from: 16_000)
        XCTAssertGreaterThan(samples48.count, samples16.count * 2)
    }

    func testTranscribeBundledAudioFileOnDevice() async throws {
        let status = await AppleSpeechEngine.status(localeIdentifier: "en_US")
        try XCTSkipUnless(
            status.available,
            "Apple SpeechAnalyzer on-device en_US not available here: \(status.reason ?? "unknown")"
        )
        let url = try sampleWavURL()
        let transcript = await AppleSpeechEngine.transcribeFile(path: url.path, localeIdentifier: "en_US")
        XCTAssertNil(transcript.error, "unexpected error: \(transcript.error ?? "")")
        XCTAssertGreaterThan(transcript.durationMs, 1000)
        let norm = normalize(transcript.text)
        XCTAssertTrue(
            norm.contains("deploy") && norm.contains("image"),
            "expected bundled utterance in transcript, got: '\(transcript.text)'"
        )
    }

    func testTranscribePCMAndStreamBundledAudioOnDevice() async throws {
        let status = await AppleSpeechEngine.status(localeIdentifier: "en_US")
        try XCTSkipUnless(
            status.available,
            "Apple SpeechAnalyzer on-device en_US not available here: \(status.reason ?? "unknown")"
        )
        let url = try sampleWavURL()
        // Resample to 48 kHz first to exercise FluidAudio's resampling in both PCM and streaming paths.
        let samples48 = try AudioConverter(sampleRate: 48_000).resampleAudioFile(url)

        let pcmResult = await AppleSpeechEngine.transcribePCM(
            samples: samples48,
            sampleRate: 48_000,
            localeIdentifier: "en_US"
        )
        XCTAssertNil(pcmResult.error, "unexpected PCM error: \(pcmResult.error ?? "")")
        let pcmNorm = normalize(pcmResult.text)
        XCTAssertTrue(
            pcmNorm.contains("deploy") && pcmNorm.contains("image"),
            "unexpected PCM transcript: '\(pcmResult.text)'"
        )

        final class Collector: @unchecked Sendable {
            private let lock = NSLock()
            var updates: [(String, Bool)] = []
            func append(_ text: String, _ isFinal: Bool) {
                lock.lock()
                updates.append((text, isFinal))
                lock.unlock()
            }
        }
        let collector = Collector()
        let opened = await AppleSpeechStreamSession.open(
            sampleRate: 48_000,
            localeIdentifier: "en_US"
        ) { text, isFinal in
            collector.append(text, isFinal)
        }
        guard case .success(let session) = opened else {
            XCTFail("failed to open stream: \(opened)")
            return
        }
        // Push in 100 ms chunks (4800 samples at 48 kHz), matching dictation_audio cadence.
        let chunkSize = 4800
        var idx = 0
        while idx < samples48.count {
            let end = min(samples48.count, idx + chunkSize)
            try samples48[idx..<end].withUnsafeBufferPointer { buf in
                try session.push(samples: buf)
            }
            idx = end
        }
        let finalResult = await session.finish()
        XCTAssertNil(finalResult.error, "unexpected stream finish error: \(finalResult.error ?? "")")
        let streamNorm = normalize(finalResult.text)
        XCTAssertTrue(
            streamNorm.contains("deploy") && streamNorm.contains("image"),
            "unexpected stream transcript: '\(finalResult.text)' (updates: \(collector.updates))"
        )
    }
}
