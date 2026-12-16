# 247 — Apple on-device speech recognition STT shim

An on-device speech-to-text backend built as a thin Swift shim (`crates/voice-apple`) over Apple's `SpeechAnalyzer` / `SpeechTranscriber` API (`Speech` framework) with **FluidAudio** (`FluidInference/FluidAudio`) handling audio resampling, file decoding, and streaming chunk buffering. Exposed to the Rust engine beside Parakeet ONNX (45 §4.2) and Parakeet MLX (202):

- **iOS:** default STT backend for the phone's embedded engine (`ios_engine`), so voice notes and dictation transcribe on-device with no downloaded speech model.
- **macOS:** selectable option (`voice.stt_engine: apple`) in Settings › Voice › Dictation; the existing default (`onnx`) stays unchanged.

## 1. FluidAudio inspection and role

Inspected `github.com/FluidInference/FluidAudio` at `v0.18.7` (commit `e2097ea7cca9e1457c927d16e3aea97053f0e3b0`):

- **Apple `SpeechAnalyzer` support:** FluidAudio does **not** wrap Apple's `Speech` framework (`SpeechAnalyzer`, `SpeechTranscriber`, or `SFSpeechRecognizer`). It is a CoreML/Apple Neural Engine SDK for open-source models (Parakeet TDT/EOU, SenseVoice, Nemotron, Silero VAD, Kokoro/PocketTTS, Sortformer diarization). Its only reference to `SpeechAnalyzer` is a doc-comment analogy in `Sources/FluidAudio/ASR/Parakeet/SlidingWindow/SlidingWindowAsrManager.swift:9` (`"Similar to Apple's SpeechAnalyzer, it handles audio conversion and buffering automatically."`).
- **Audio & streaming layer:** `Sources/FluidAudio/Shared/AudioConverter.swift` (`AudioConverter`, `Sendable`, backed by `AVAudioConverter`) provides stateless resampling of raw `[Float]` PCM, `AVAudioPCMBuffer`, and `AVAudioFile` URLs to any target sample rate, including packetized EOF handling (#1112). `Sources/FluidAudio/Shared/AudioStream.swift` (`AudioStream`) provides a thread-safe sliding-window audio stream with built-in format conversion and fixed-duration chunk callbacks.
- **Platform minimums (`Package.swift`):** `.macOS(.v14)`, `.iOS(.v17)`, `.visionOS(.v2)`, `.tvOS(.v17)`.
- **Swift 6.2 traits (`Package@swift-6.2.swift`):** FluidAudio exposes `NemoTextProcessing`, `TTS`, and `Diarizer` as opt-out package traits on Swift 6.2+ (Xcode 26+). Passing `traits: []` drops `TTS`, `Diarizer`, and the prebuilt `NemoTextProcessing.xcframework` Rust staticlib (~8 MB per slice, explicitly documented as an opt-out for apps that link their own Rust runtime, FluidAudio issues #880/#888).

**Decision:** Use FluidAudio (`from: "0.18.7"`, `traits: []`) inside the Swift shim for audio decoding, resampling (`AudioConverter`), and streaming chunk buffering (`AudioStream`), and call Apple's `SpeechAnalyzer` / `SpeechTranscriber` directly in the same Swift shim (`VoiceAppleShim`).

## 2. API choice and minimum OS

- **API:** `SpeechAnalyzer` + `SpeechTranscriber` (`import Speech`, WWDC 2025, `@available(macOS 26.0, iOS 26.0, *)`), verified against Xcode 26.0's `MacOSX26.0.sdk` `Speech.swiftinterface`. Chosen over legacy `SFSpeechRecognizer` because `SpeechAnalyzer` is on-device by construction, supports long-form and progressive volatile/final streaming via `AsyncSequence`, reports its preferred native audio format (`SpeechAnalyzer.bestAvailableAudioFormat(compatibleWith:)` — observed as 16 kHz mono Int16 on macOS 26), and manages assets through `SpeechTranscriber.installedLocales` and `AssetInventory`.
- **Deployment floor vs. runtime floor:** Compile-time deployment minimums stay `.macOS(.v14)` and `.iOS(.v17)` (matching FluidAudio and the repo's `IPHONEOS_DEPLOYMENT_TARGET=17.4` in `justfile` / `tauri.ios.conf.json`). All `SpeechAnalyzer` calls sit behind `#if canImport(Speech)` and runtime `if #available(macOS 26.0, iOS 26.0, *)`.
- **Older OS behavior:** Below macOS 26 / iOS 26 (or on non-Apple targets), the shim returns `Unavailable` with the explicit OS requirement and detected version (e.g., `"Apple SpeechAnalyzer requires macOS 26 / iOS 26 or later (running macOS 15.4)"`). The Rust engine logs a warning and falls back to the existing backend (ONNX on macOS), and Settings › Voice surfaces the reason inline.

## 3. On-device-only guarantee

No audio ever leaves the device:

1. `SpeechAnalyzer` / `SpeechTranscriber` has no cloud/server transcription mode (unlike `SFSpeechRecognizer`, which is never called).
2. Before any transcription or status report, the shim checks in order:
   - Runtime OS is macOS 26+ / iOS 26+.
   - `SpeechTranscriber.isAvailable == true`.
   - `SpeechTranscriber.supportedLocale(equivalentTo: requestedLocale)` returns a supported locale (`Locale.current` when no locale is passed; no hardcoded locale).
   - The resolved locale is present in `SpeechTranscriber.installedLocales` (matched by canonical BCP-47 identifier) or `AssetInventory.status(forModules: [transcriber]) == .installed`.
     - *Empirical note (macOS 26.7.3 probe):* `AssetInventory.status(forModules:)` returns `.supported` even for already-installed system locales (`en_US`) until explicitly reserved, whereas `SpeechTranscriber.installedLocales` accurately reports installed on-device locales (`en_US` installed, `fr_FR` supported-not-installed, `la` unsupported). Checking both prevents false negatives while refusing uninstalled locales.
3. If the locale is unsupported or has no installed on-device model, the shim refuses to transcribe and returns a visible reason (`"Apple SpeechAnalyzer does not support locale '<id>' on device"` or `"Apple on-device speech model for locale '<id>' is not installed on this device"`). On macOS, callers fall back to ONNX with that reason visible in Settings › Voice and engine logs.

## 4. Transcript shape and permissions

The shim exposes both shapes theuth's voice stack uses:

- **Whole-chunk / file (`transcribe_pcm`, `transcribe_file`):** matches `voice::stt::Transcriber` (voice notes) and `voice::mlx::Whole` (utterance finals). FluidAudio's `AudioConverter` decodes/resamples the input to `SpeechAnalyzer.bestAvailableAudioFormat`, packs `AVAudioPCMBuffer`, and runs `SpeechAnalyzer` + `SpeechTranscriber(locale:, preset: .transcription)` to completion, returning trimmed text plus duration.
- **Streaming (`AppleStream`):** matches live dictation (`VoiceEvent::DictationText` partials and finals). FluidAudio's `AudioStream` buffers incoming arbitrary-length mono f32 PCM at the caller's sample rate into fixed chunks, resamples via `AudioConverter` to the analyzer's target format, and feeds an `AsyncStream<AnalyzerInput>` into `SpeechAnalyzer` + `SpeechTranscriber(locale:, reportingOptions: [.volatileResults, .fastResults])`. Volatile results emit `is_final: false` callbacks; finalized results emit `is_final: true` callbacks; `finish()` calls `finalizeAndFinishThroughEndOfInput()` and drains the final transcript before returning.
- **Permissions and `Info.plist`:**
  - Microphone capture continues to use `NSMicrophoneUsageDescription` (already present in `crates/desktop/Info.plist`, `crates/desktop/ios/Info.ios.plist`, and `crates/desktop/gen/apple/desktop_iOS/Info.plist`).
  - `SpeechAnalyzer` runs on-device without legacy cloud speech authorization, and we add `NSSpeechRecognitionUsageDescription` to all three plists (`crates/desktop/Info.plist`, `crates/desktop/ios/Info.ios.plist`, `crates/desktop/gen/apple/desktop_iOS/Info.plist`) to satisfy TCC and App Store Connect static checks whenever `Speech.framework` is linked.

## 5. Binding and release pipeline

- **Crate layout (`crates/voice-apple`):** mirrors `crates/voice-mlx`. On `cfg(any(target_os = "macos", target_os = "ios"))`, `build.rs` compiles `crates/voice-apple/swift` (`VoiceAppleShim` static library) in Swift `release` mode directly via `swift build --disable-keychain --disable-netrc` (avoiding macOS Keychain prompts in headless/CI builds when SwiftPM fetches FluidAudio's declared binary target metadata, and keeping debug `t` below Apple Silicon's 2 GiB dyld shared-cache ceiling). On Linux and Windows, `crates/voice-apple` compiles pure-Rust stubs (`compiled() == false`, zero Swift/Xcode dependency).
- **C ABI:** flat `@_cdecl` functions (`theuth_apple_stt_status`, `theuth_apple_stt_transcribe_pcm`, `theuth_apple_stt_transcribe_file`, `theuth_apple_stt_stream_open/push/finish/close`, `theuth_apple_stt_free_string`) returning owned UTF-8 JSON/strings freed by the shim — no `swift-rs` runtime type coupling across the boundary.
- **Frameworks & rpath:** `build.rs` links `Speech`, `AVFoundation`, `CoreMedia`, `Accelerate`, `CoreML`, and `c++` (for FluidAudio's C++17 `FastClusterWrapper`). On macOS, `crates/theuth/build.rs` already adds `-Wl,-rpath,/usr/lib/swift`, and `crates/voice-apple/build.rs` adds the same rpath + toolchain `lib/swift/macosx` search path (matching `crates/computer/build.rs`) so unit tests and `package-macos.sh`'s `check_sidecar` gate pass unchanged.
- **Deterministic CI builds:** `crates/voice-apple/swift/Package.resolved` is committed, pinning FluidAudio `0.18.7`. Cargo invokes `build.rs` automatically in `just check-ios`, `scripts/package-ios.sh`, `cargo build -p theuth`, and `scripts/package-macos.sh` — no second build system and no new manual release step.

## 6. Engine, iOS, and Settings integration

- **`voice::mlx::SttEngine`:** adds `Apple` (`"apple"`). Default stays `Onnx` on desktop (`cfg(not(target_os = "ios"))`) and is `Apple` on iOS (`cfg(target_os = "ios")`).
- **`voice::apple`:** exposes `AppleState` (`Unavailable { reason }` | `Ready { locale }`), `AppleStatus`, `Apple` (implementing `voice::mlx::Whole` for live finals), and `transcribe_clip` (for `Transcriber`). When `voice.stt_engine: apple` is active and Apple STT is unavailable or fails at runtime, callers log a warning with the exact reason and fall back to ONNX.
- **Wire (`voice_mlx_status`):** extends `MlxStatus` additively with `#[serde(default)] pub apple: AppleStatus` so existing capability gates and older engines remain compatible without adding a new required RPC method.
- **Settings › Voice › Dictation (`Voice.tsx`):** adds `"Apple Speech — on-device (macOS 26+, no download)"` to the Speech model selector and an `"Apple speech"` status row showing `Ready (on-device, <locale>)` or `Unavailable: <reason>` (with `"ONNX is used as fallback."` whenever `engine === 'apple'` and not ready).
- **iOS embedded engine (`crates/desktop/src/ios_engine.rs`):** links `voice-apple` directly (no ONNX, Parakeet, or PocketTTS in the iOS binary) and registers `IosVoicePlugin` + iOS voice RPC handlers (`voice_status`, `voice_mlx_status`, `set_stt_engine`, `transcribe`, `dictation_prewarm`, `dictation_start`, `dictation_audio`, `dictation_stop`, `dictation_status`) backed by `voice-apple` as the default STT with zero model downloads. `Composer.tsx` streams mic audio to `ios_engine` on iOS (`isIos()`).

## 7. Verification notes

- **macOS 26.7.3 (real on-device `SpeechAnalyzer`):** `swift test` (`VoiceAppleShimTests`, 4/4 passed) and `cargo test -p voice-apple` (2/2 passed) transcribe the bundled spoken fixture (`Resources/sample.wav`) on-device across file, 48 kHz PCM (resampled via FluidAudio `AudioConverter`), and streaming `AppleStream` (buffered via FluidAudio `AudioStream`) paths, and refuse unsupported locale `"la"` with a visible reason.
- **iOS 26.0 Simulator (`iPhone 17 Pro`):** `xcodebuild test -scheme VoiceAppleShim -destination "platform=iOS Simulator,name=iPhone 17 Pro"` compiles and links FluidAudio + `VoiceAppleShim` for `arm64-apple-ios-simulator` and runs `VoiceAppleShimTests` (`TEST SUCCEEDED`: 2 passed, 2 skipped, 0 failures). Apple's iOS Simulator runtime does not ship on-device `SpeechTranscriber` Neural Engine assets (`SpeechTranscriber.isAvailable == false`), confirming the shim reports a visible unavailable reason without contacting Apple's servers; end-to-end iOS audio transcription requires a real iPhone running iOS 26+.
- **Release pipeline parity:** `just check-ios` (`aarch64-apple-ios`, iOS 17.4 floor) resolves FluidAudio via committed `Package.resolved` and compiles `voice-apple` + `desktop` cleanly; `cargo build -p theuth` produces `t` with `LC_RPATH /usr/lib/swift` that passes `t --version`.

