import Foundation

/// C-ABI callback invoked for streaming partial (`isFinal == 0`) and finalized (`isFinal == 1`) text.
public typealias TheuthAppleSttStreamCallback = @convention(c) (
    UnsafeMutableRawPointer?,
    UnsafePointer<CChar>?,
    Int32
) -> Void

private func encodeJSON<T: Encodable>(_ value: T) -> UnsafeMutablePointer<CChar> {
    let encoder = JSONEncoder()
    encoder.keyEncodingStrategy = .convertToSnakeCase
    let json: String
    if let data = try? encoder.encode(value), let str = String(data: data, encoding: .utf8) {
        json = str
    } else {
        json = "{\"error\":\"failed to encode VoiceAppleShim JSON\"}"
    }
    return strdup(json)!
}

private func optionalCString(_ ptr: UnsafePointer<CChar>?) -> String? {
    guard let ptr else { return nil }
    let s = String(cString: ptr)
    return s.isEmpty ? nil : s
}

private final class SyncBox<T>: @unchecked Sendable {
    var value: T?
}

/// Bridge an async Swift task synchronously for the C ABI (callers run on a blocking thread).
private func blockOn<T: Sendable>(_ body: @escaping @Sendable () async -> T) -> T {
    let box = SyncBox<T>()
    let sem = DispatchSemaphore(value: 0)
    Task.detached(priority: .userInitiated) {
        box.value = await body()
        sem.signal()
    }
    sem.wait()
    return box.value!
}

/// Wrapper so raw C function pointer + context pointer can be captured in a `@Sendable` closure.
private struct SendableStreamCallback: @unchecked Sendable {
    let callback: TheuthAppleSttStreamCallback?
    let ctx: UnsafeMutableRawPointer?

    func invoke(text: String, isFinal: Bool) {
        guard let callback else { return }
        text.withCString { cstr in
            callback(ctx, cstr, isFinal ? 1 : 0)
        }
    }
}

/// Free a UTF-8 C string returned by any `theuth_apple_stt_*` function.
@_cdecl("theuth_apple_stt_free_string")
public func theuth_apple_stt_free_string(_ ptr: UnsafeMutablePointer<CChar>?) {
    if let ptr {
        free(ptr)
    }
}

/// Query on-device Apple SpeechAnalyzer availability for `locale` (NULL/empty = system locale).
/// Returns an owned JSON string (`AppleSpeechStatus` in snake_case). Free with `theuth_apple_stt_free_string`.
@_cdecl("theuth_apple_stt_status")
public func theuth_apple_stt_status(_ locale: UnsafePointer<CChar>?) -> UnsafeMutablePointer<CChar> {
    let loc = optionalCString(locale)
    let status = blockOn {
        await AppleSpeechEngine.status(localeIdentifier: loc)
    }
    return encodeJSON(status)
}

/// Transcribe mono Float32 PCM samples at `sampleRate` Hz on-device.
/// Returns an owned JSON string (`AppleSpeechTranscript` in snake_case). Free with `theuth_apple_stt_free_string`.
@_cdecl("theuth_apple_stt_transcribe_pcm")
public func theuth_apple_stt_transcribe_pcm(
    _ samples: UnsafePointer<Float>?,
    _ count: Int,
    _ sampleRate: UInt32,
    _ locale: UnsafePointer<CChar>?
) -> UnsafeMutablePointer<CChar> {
    let loc = optionalCString(locale)
    let pcm: [Float]
    if let samples, count > 0 {
        pcm = Array(UnsafeBufferPointer(start: samples, count: count))
    } else {
        pcm = []
    }
    let sr = Double(sampleRate)
    let transcript = blockOn {
        await AppleSpeechEngine.transcribePCM(samples: pcm, sampleRate: sr, localeIdentifier: loc)
    }
    return encodeJSON(transcript)
}

/// Transcribe an audio file at `path` on-device (decoded/resampled by FluidAudio `AudioConverter`).
/// Returns an owned JSON string (`AppleSpeechTranscript` in snake_case). Free with `theuth_apple_stt_free_string`.
@_cdecl("theuth_apple_stt_transcribe_file")
public func theuth_apple_stt_transcribe_file(
    _ path: UnsafePointer<CChar>?,
    _ locale: UnsafePointer<CChar>?
) -> UnsafeMutablePointer<CChar> {
    guard let filePath = optionalCString(path) else {
        return encodeJSON(
            AppleSpeechTranscript(text: "", durationMs: 0, locale: "", error: "empty audio file path")
        )
    }
    let loc = optionalCString(locale)
    let transcript = blockOn {
        await AppleSpeechEngine.transcribeFile(path: filePath, localeIdentifier: loc)
    }
    return encodeJSON(transcript)
}

/// Open a streaming on-device session. Returns an opaque handle on success, or NULL on failure
/// (writing an owned UTF-8 error string to `errOut` when non-null).
@_cdecl("theuth_apple_stt_stream_open")
public func theuth_apple_stt_stream_open(
    _ sampleRate: UInt32,
    _ locale: UnsafePointer<CChar>?,
    _ callback: TheuthAppleSttStreamCallback?,
    _ ctx: UnsafeMutableRawPointer?,
    _ errOut: UnsafeMutablePointer<UnsafeMutablePointer<CChar>?>?
) -> UnsafeMutableRawPointer? {
    let loc = optionalCString(locale)
    let sr = Double(sampleRate)
    let cb = SendableStreamCallback(callback: callback, ctx: ctx)
    let result = blockOn {
        await AppleSpeechStreamSession.open(sampleRate: sr, localeIdentifier: loc) { text, isFinal in
            cb.invoke(text: text, isFinal: isFinal)
        }
    }
    switch result {
    case .success(let session):
        return Unmanaged.passRetained(session).toOpaque()
    case .failure(let status):
        if let errOut {
            let msg = status.reason ?? "Apple SpeechAnalyzer stream unavailable"
            errOut.pointee = strdup(msg)
        }
        return nil
    }
}

/// Push mono Float32 PCM samples into an open stream. Returns 0 on success, non-zero on error.
@_cdecl("theuth_apple_stt_stream_push")
public func theuth_apple_stt_stream_push(
    _ handle: UnsafeMutableRawPointer?,
    _ samples: UnsafePointer<Float>?,
    _ count: Int
) -> Int32 {
    guard let handle else { return -1 }
    guard let samples, count > 0 else { return 0 }
    let session = Unmanaged<AppleSpeechStreamSession>.fromOpaque(handle).takeUnretainedValue()
    do {
        try session.push(samples: UnsafeBufferPointer(start: samples, count: count))
        return 0
    } catch {
        return -2
    }
}

/// Flush and finalize an open stream; returns an owned JSON string (`AppleSpeechTranscript`).
/// Does NOT release the handle — caller must still call `theuth_apple_stt_stream_close`.
@_cdecl("theuth_apple_stt_stream_finish")
public func theuth_apple_stt_stream_finish(
    _ handle: UnsafeMutableRawPointer?
) -> UnsafeMutablePointer<CChar> {
    guard let handle else {
        return encodeJSON(
            AppleSpeechTranscript(text: "", durationMs: 0, locale: "", error: "null stream handle")
        )
    }
    let session = Unmanaged<AppleSpeechStreamSession>.fromOpaque(handle).takeUnretainedValue()
    let transcript = blockOn {
        await session.finish()
    }
    return encodeJSON(transcript)
}

/// Cancel (if not already finished) and release a stream handle.
@_cdecl("theuth_apple_stt_stream_close")
public func theuth_apple_stt_stream_close(_ handle: UnsafeMutableRawPointer?) {
    guard let handle else { return }
    let session = Unmanaged<AppleSpeechStreamSession>.fromOpaque(handle).takeRetainedValue()
    blockOn {
        await session.cancel()
    }
}
