import Foundation

// Standalone Swift unit test suite for `OpusPlaybackQueue`, `PcmCaptureBuffer`,
// `CallLifecycleState`, and `PendingOpusBuffer`.
// Executed on macOS via:
//   swiftc crates/tauri-plugin-call/ios/Sources/OpusPlaybackQueue.swift \
//          crates/tauri-plugin-call/ios/Sources/PcmCaptureBuffer.swift \
//          crates/tauri-plugin-call/ios/Sources/CallLifecycleState.swift \
//          crates/tauri-plugin-call/ios/Tests/CallAudioTests.swift \
//          -o /tmp/call_audio_tests && /tmp/call_audio_tests

private var passed = 0
private var failed = 0

private func check(_ cond: Bool, _ msg: String, file: String = #file, line: Int = #line) {
  if cond {
    passed += 1
  } else {
    failed += 1
    fputs("FAIL \(file):\(line): \(msg)\n", stderr)
  }
}

private func testFifoMultiUtteranceQueueAndTailPreservation() {
  let q = OpusPlaybackQueue()
  var events: [(String?, Bool)] = []
  q.onPlayingChanged = { id, cut in events.append((id, cut)) }

  // Utterance 1 starts and schedules 2 packets.
  q.start(id: "u1")
  let g1a = q.recordScheduled(id: "u1")
  let g1b = q.recordScheduled(id: "u1")
  check(q.activeUtterance() == "u1", "u1 should be active")
  check(events.count == 1 && events[0].0 == "u1" && events[0].1 == false, "Playing(u1) emitted once")

  // Utterance 2 starts and schedules while u1 is still playing: MUST NOT cut u1!
  q.start(id: "u2")
  let g2a = q.recordScheduled(id: "u2")
  check(q.activeUtterance() == "u1", "u2 must queue FIFO behind u1")
  check(q.queuedCount() == 2, "both u1 and u2 queued")

  // SpeechFinished(u1, ok: true) arrives while u1 packets still play: tail MUST be preserved!
  q.finish(id: "u1", ok: true)
  check(q.activeUtterance() == "u1", "u1 stays active while tail plays")

  // First packet of u1 plays back -> cursor advances to (u1, 0), u1 still active.
  q.markPlayedBack(id: "u1", seq: 0, generation: g1a)
  check(q.playedCursor() == OpusPlaybackQueue.PlayedCursor(speech: "u1", seq: 0), "cursor (u1, 0)")
  check(q.activeUtterance() == "u1", "u1 still has packet 1 in flight")

  // Last packet of u1 plays back -> u1 retires, u2 becomes active!
  q.markPlayedBack(id: "u1", seq: 1, generation: g1b)
  check(q.playedCursor() == OpusPlaybackQueue.PlayedCursor(speech: "u1", seq: 1), "cursor (u1, 1)")
  check(q.activeUtterance() == "u2", "u2 becomes active after u1 tail finishes")
  check(events.count == 2 && events[1].0 == "u2" && events[1].1 == false, "Playing(u2) emitted")

  // u2 finishes and plays out -> queue becomes idle, cursor retains (u2, 0).
  q.finish(id: "u2", ok: true)
  q.markPlayedBack(id: "u2", seq: 0, generation: g2a)
  check(q.activeUtterance() == nil, "idle after u2 finishes")
  check(q.playedCursor() == OpusPlaybackQueue.PlayedCursor(speech: "u2", seq: 0), "cursor (u2, 0) retained")
  check(events.count == 3 && events[2].0 == nil && events[2].1 == false, "Playing(nil, cut=false)")
}

private func testFlushCutsImmediatelyAndIgnoresStaleCallbacks() {
  let q = OpusPlaybackQueue()
  var events: [(String?, Bool)] = []
  q.onPlayingChanged = { id, cut in events.append((id, cut)) }

  q.start(id: "u1")
  let g1 = q.recordScheduled(id: "u1")
  let g2 = q.recordScheduled(id: "u1")
  q.markPlayedBack(id: "u1", seq: 0, generation: g1)
  check(q.playedCursor() == OpusPlaybackQueue.PlayedCursor(speech: "u1", seq: 0), "cursor before flush")

  // Barge-in Flush!
  q.flush()
  check(q.activeUtterance() == nil, "flush clears active utterance")
  check(q.queuedCount() == 0, "flush empties FIFO queue")
  check(events.last?.0 == nil && events.last?.1 == true, "flush emits Playing(nil, cut=true)")
  // Cursor preserves last actually-heard packet (u1, 0) for heard-prefix ledger.
  check(q.playedCursor() == OpusPlaybackQueue.PlayedCursor(speech: "u1", seq: 0), "cursor kept after flush")

  // Stale `.dataPlayedBack` callback from flushed packet MUST NOT advance cursor!
  q.markPlayedBack(id: "u1", seq: 1, generation: g2)
  check(q.playedCursor() == OpusPlaybackQueue.PlayedCursor(speech: "u1", seq: 0), "stale callback ignored")
}

private func testPcmCaptureBufferChunkingAndMuteZeroing() {
  let buf = PcmCaptureBuffer(chunkSamples: 1600)

  // Feed 800 non-zero samples (50 ms): not yet a full 100 ms chunk.
  let half = [Int16](repeating: 1234, count: 800)
  check(buf.append(samples: half, silenced: false).isEmpty, "50 ms emits no chunk yet")

  // Feed another 800 samples: emits 1 exact 3,200-byte LE chunk.
  let out1 = buf.append(samples: half, silenced: false)
  check(out1.count == 1, "100 ms emits 1 chunk")
  check(out1[0].count == 3200, "1600 i16 samples = 3200 bytes")
  // Verify little-endian encoding of 1234 (0x04D2 -> [0xD2, 0x04]).
  check(out1[0][0] == 0xD2 && out1[0][1] == 0x04, "little-endian i16 sample encoding")

  // Now mute: feed 1600 loud samples with silenced=true -> emits 3200 all-zero bytes!
  let loud = [Int16](repeating: 20_000, count: 1600)
  let mutedOut = buf.append(samples: loud, silenced: true)
  check(mutedOut.count == 1, "muted still emits 100 ms keepalive chunk")
  check(mutedOut[0].count == 3200, "muted chunk is 3200 bytes")
  check(mutedOut[0].allSatisfy { $0 == 0 }, "muted chunk is completely zeroed")
}

private func testCallLifecycleDefersConnectedAndNeverEndsOnAudioEvents() {
  let st = CallLifecycleState()
  let call1 = UUID()
  let call2 = UUID()

  check(st.beginOutgoing(uuid: call1) == true, "first outgoing call accepted")
  check(st.beginOutgoing(uuid: call2) == false, "second concurrent outgoing call rejected")

  // Rust connects BEFORE CXStartCallAction callback runs -> reportConnected defers!
  check(st.onReportConnected() == nil, "reportConnected defers until CXStartCallAction fulfills")

  // Audio activation / deactivation MUST NEVER end the call.
  check(st.onAudioActivated() == true, "audioActivated sees active call")
  check(st.activeUUID == call1, "audioActivated keeps call active")
  st.onAudioDeactivated()
  check(st.activeUUID == call1, "audioDeactivated keeps call active")
  check(st.isAudioActive == false, "audioDeactivated clears audioActive flag")

  // Now CXStartCallAction runs -> returns true so manager reports connectedAt immediately after fulfill().
  check(st.onStartActionPerformed(uuid: call1) == true, "startAction triggers deferred connectedAt")
  check(st.onReportConnected() == call1, "subsequent reportConnected returns UUID immediately")

  // App ends call -> programmatic end suppresses userEnded callback.
  check(st.beginEndFromApp() == call1, "beginEndFromApp returns active UUID")
  let appEnd = st.onEndActionPerformed(uuid: call1)
  check(appEnd == CallLifecycleState.EndActionOutcome(isCurrentCall: true, shouldEmitUserEnded: false), "programmatic end does not emit userEnded")
  check(st.activeUUID == nil, "activeUUID cleared after end")

  // Start call2; a stale CXEndCallAction for call1 MUST NOT end call2!
  check(st.beginOutgoing(uuid: call2) == true, "call2 accepted")
  let staleEnd = st.onEndActionPerformed(uuid: call1)
  check(staleEnd == CallLifecycleState.EndActionOutcome(isCurrentCall: false, shouldEmitUserEnded: false), "stale CXEndCallAction ignored")
  check(st.activeUUID == call2, "call2 remains active after stale end")

  // User hangs up call2 from CallKit UI -> emits userEnded.
  let userEnd = st.onEndActionPerformed(uuid: call2)
  check(userEnd == CallLifecycleState.EndActionOutcome(isCurrentCall: true, shouldEmitUserEnded: true), "system hangup emits userEnded")
  check(st.activeUUID == nil, "activeUUID cleared after user hangup")
}

private func testPendingOpusBufferFifoCapacityAndClear() {
  let buf = PendingOpusBuffer(capacity: 3)
  check(buf.isEmpty, "starts empty")

  buf.enqueue(id: "s1", seq: 0, data: Data([1]))
  buf.enqueue(id: "s1", seq: 1, data: Data([2]))
  buf.enqueue(id: "s1", seq: 2, data: Data([3]))
  buf.enqueue(id: "s1", seq: 3, data: Data([4])) // drops seq 0

  let drained = buf.drain()
  check(drained.count == 3, "capacity caps buffered packets at 3")
  check(drained.map { $0.seq } == [1, 2, 3], "drains newest 3 in FIFO order")
  check(buf.isEmpty, "drain empties buffer")

  buf.enqueue(id: "s2", seq: 0, data: Data([9]))
  buf.clear()
  check(buf.isEmpty && buf.drain().isEmpty, "clear discards buffered packets on flush/stop")
}

private func testCueWavDecoderParsesPcmWavAndAppliesGain() {
  // Build a minimal valid 48 kHz mono 16-bit PCM WAV with 4 samples: [0, 16384, -16384, 32767].
  var wav = Data()
  let samples: [Int16] = [0, 16_384, -16_384, 32_767]
  let dataBytes = UInt32(samples.count * 2)
  let riffSize = UInt32(36 + dataBytes)
  func appendU16(_ v: UInt16) {
    wav.append(UInt8(v & 0xFF))
    wav.append(UInt8((v >> 8) & 0xFF))
  }
  func appendU32(_ v: UInt32) {
    wav.append(UInt8(v & 0xFF))
    wav.append(UInt8((v >> 8) & 0xFF))
    wav.append(UInt8((v >> 16) & 0xFF))
    wav.append(UInt8((v >> 24) & 0xFF))
  }
  wav.append(contentsOf: Array("RIFF".utf8))
  appendU32(riffSize)
  wav.append(contentsOf: Array("WAVE".utf8))
  wav.append(contentsOf: Array("fmt ".utf8))
  appendU32(16)
  appendU16(1) // PCM
  appendU16(1) // mono
  appendU32(48_000)
  appendU32(48_000 * 2)
  appendU16(2)
  appendU16(16)
  wav.append(contentsOf: Array("data".utf8))
  appendU32(dataBytes)
  for s in samples {
    appendU16(UInt16(bitPattern: s))
  }

  let decoded = CueWavDecoder.decode(wavData: wav, gain: 0.5)
  check(decoded != nil, "valid 48 kHz mono PCM WAV decodes")
  if let d = decoded {
    check(d.sampleRate == 48_000, "sampleRate 48 kHz")
    check(d.channels == 1, "mono")
    check(d.samples.count == 4, "4 decoded samples")
    check(abs(d.samples[0] - 0.0) < 1e-4, "sample 0 == 0")
    check(abs(d.samples[1] - 0.25) < 1e-4, "sample 1 scaled by gain 0.5")
    check(abs(d.samples[2] + 0.25) < 1e-4, "sample 2 scaled by gain 0.5")
    check(abs(d.samples[3] - 0.5) < 1e-3, "sample 3 scaled by gain 0.5")
  }

  // +6 dB gain (~2.0) clamps at [-1, 1] rather than overflowing.
  let boosted = CueWavDecoder.decode(wavData: wav, gain: 2.0)
  check(boosted != nil && boosted!.samples[3] == 1.0, "gain clamps cleanly at +1.0")

  // Malformed data rejected cleanly.
  check(CueWavDecoder.decode(wavData: Data([0, 1, 2, 3])) == nil, "short garbage returns nil")

  // Real bundled set C WAV assets decode at exact 48 kHz mono frame counts (gapless 1.5 s loop).
  let cuesDir = URL(fileURLWithPath: #filePath)
    .deletingLastPathComponent() // Tests
    .deletingLastPathComponent() // ios
    .deletingLastPathComponent() // tauri-plugin-call
    .deletingLastPathComponent() // crates
    .appendingPathComponent("desktop/ui/public/cues")
  let sentPath = cuesDir.appendingPathComponent("C-sent.wav").path
  let loopPath = cuesDir.appendingPathComponent("C-thinking-loop.wav").path
  if let sentData = try? Data(contentsOf: URL(fileURLWithPath: sentPath)),
     let sent = CueWavDecoder.decode(wavData: sentData, gain: 1.0)
  {
    check(sent.sampleRate == 48_000 && sent.samples.count == 4_800, "C-sent.wav is 100 ms @ 48 kHz")
  } else {
    check(false, "C-sent.wav must be readable and decodable at \(sentPath)")
  }
  if let loopData = try? Data(contentsOf: URL(fileURLWithPath: loopPath)),
     let loop = CueWavDecoder.decode(wavData: loopData, gain: 0.4)
  {
    check(loop.sampleRate == 48_000 && loop.samples.count == 72_000, "C-thinking-loop.wav is exact 1.500 s @ 48 kHz")
  } else {
    check(false, "C-thinking-loop.wav must be readable and decodable at \(loopPath)")
  }
}

@main
struct CallAudioTestsRunner {
  static func main() {
    testFifoMultiUtteranceQueueAndTailPreservation()
    testFlushCutsImmediatelyAndIgnoresStaleCallbacks()
    testPcmCaptureBufferChunkingAndMuteZeroing()
    testCallLifecycleDefersConnectedAndNeverEndsOnAudioEvents()
    testPendingOpusBufferFifoCapacityAndClear()
    testCueWavDecoderParsesPcmWavAndAppliesGain()
    print("Swift CallAudioTests: \(passed) checks passed, \(failed) failed")
    exit(failed == 0 ? 0 : 1)
  }
}
