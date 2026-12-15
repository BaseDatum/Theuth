import AVFoundation
import AudioToolbox
import Foundation

/// Continuous full-duplex `AVAudioEngine` for CallKit-backed iOS Talk:
/// - Hardware echo cancellation via `inputNode.setVoiceProcessingEnabled(true)`
/// - Hardware-rate capture converted to 16 kHz mono `Int16` (100 ms chunks via `PcmCaptureBuffer`)
/// - Continuous streaming across listening, thinking, working, speaking, mute, and hold
///   (mute/hold zeroes PCM instead of stopping the engine so iOS keeps the background assertion)
/// - FIFO Opus playback via AudioToolbox `kAudioFormatOpus` → 48 kHz mono Float32 `AVAudioConverter`
///   and `AVAudioPlayerNode` with `.dataPlayedBack` reporting `(playedSpeech, playedSeq)`.
final class CallAudioEngine {
  static let captureRate: Double = 16_000
  static let playbackRate: Double = 48_000
  static let opusFramesPerPacket: UInt32 = 3_840 // 80 ms at 48 kHz

  private let audioQueue = DispatchQueue(label: "io.theuth.ios.call.audio", qos: .userInteractive)
  private let playbackQueue = OpusPlaybackQueue()
  private let captureBuffer = PcmCaptureBuffer(chunkSamples: PcmCaptureBuffer.defaultChunkSamples)

  private let captureFormat = AVAudioFormat(
    commonFormat: .pcmFormatInt16,
    sampleRate: CallAudioEngine.captureRate,
    channels: 1,
    interleaved: true
  )!
  private let playbackFormat = AVAudioFormat(
    standardFormatWithSampleRate: CallAudioEngine.playbackRate,
    channels: 1
  )!

  private var engine: AVAudioEngine?
  private var player: AVAudioPlayerNode?
  private var inputConverter: AVAudioConverter?
  private var inputConverterSourceFormat: AVAudioFormat?
  private var opusDecoders: [String: AVAudioConverter] = [:]
  private var configObserver: NSObjectProtocol?

  private let stateLock = NSLock()
  private var _muted: Bool = false
  private var _held: Bool = false
  private var _running: Bool = false

  /// Emits each 100 ms 16 kHz mono i16 LE PCM chunk + the latest `(playedSpeech, playedSeq)` cursor.
  var onCapturedChunk: ((Data, OpusPlaybackQueue.PlayedCursor?) -> Void)?
  /// Emits when the utterance being played on the speaker changes (`nil` when idle; `cut` on flush).
  var onPlayingChanged: ((String?, Bool) -> Void)? {
    didSet {
      playbackQueue.onPlayingChanged = onPlayingChanged
    }
  }

  var isMuted: Bool {
    get { stateLock.withLock { _muted } }
    set { stateLock.withLock { _muted = newValue } }
  }

  var isHeld: Bool {
    get { stateLock.withLock { _held } }
    set {
      stateLock.withLock { _held = newValue }
      audioQueue.async { [weak self] in
        guard let self, let p = self.player else { return }
        if newValue {
          p.pause()
        } else if self.engine?.isRunning == true {
          p.play()
        }
      }
    }
  }

  func start() {
    audioQueue.async { [weak self] in
      self?.startLocked()
    }
  }

  func stop() {
    audioQueue.async { [weak self] in
      self?.stopLocked()
    }
  }

  func speechStart(id: String) {
    playbackQueue.start(id: id)
    audioQueue.async { [weak self] in
      guard let self else { return }
      if self.opusDecoders[id] == nil, let opus = Self.opusFormat(),
         let conv = AVAudioConverter(from: opus, to: self.playbackFormat)
      {
        self.opusDecoders[id] = conv
      }
    }
  }

  func speechAudio(id: String, seq: UInt32, opusData: Data) {
    audioQueue.async { [weak self] in
      guard let self, let player = self.player, self.engine?.isRunning == true else { return }
      let converter: AVAudioConverter
      if let existing = self.opusDecoders[id] {
        converter = existing
      } else if let opus = Self.opusFormat(),
                let created = AVAudioConverter(from: opus, to: self.playbackFormat)
      {
        self.opusDecoders[id] = created
        converter = created
      } else {
        return
      }

      guard let pcmBuf = self.decodeOpus(packet: opusData, converter: converter) else { return }
      let gen = self.playbackQueue.recordScheduled(id: id)
      if !player.isPlaying && !self.isHeld {
        player.play()
      }
      player.scheduleBuffer(pcmBuf, completionCallbackType: .dataPlayedBack) { [weak self] _ in
        self?.playbackQueue.markPlayedBack(id: id, seq: seq, generation: gen)
      }
    }
  }

  func speechFinish(id: String, ok: Bool) {
    playbackQueue.finish(id: id, ok: ok)
    audioQueue.async { [weak self] in
      self?.opusDecoders.removeValue(forKey: id)
    }
  }

  func speechFlush() {
    playbackQueue.flush()
    audioQueue.async { [weak self] in
      guard let self else { return }
      self.opusDecoders.removeAll()
      if let p = self.player {
        p.stop()
        if self.engine?.isRunning == true && !self.isHeld {
          p.play()
        }
      }
    }
  }

  // MARK: - Private (`audioQueue` isolated)

  private func startLocked() {
    if stateLock.withLock({ _running }), engine?.isRunning == true {
      return
    }
    tearDownEngineLocked(resetQueue: false)

    let eng = AVAudioEngine()
    let pl = AVAudioPlayerNode()

    // Enable hardware voice processing (AEC + AGC + noise suppression) on the input node.
    // On iOS Simulator VPIO may not be supported; fall back gracefully so Simulator calls still run.
    do {
      try eng.inputNode.setVoiceProcessingEnabled(true)
    } catch {
      NSLog("[theuth-call] setVoiceProcessingEnabled failed (simulator or route): %@", "\(error)")
    }

    eng.attach(pl)
    eng.connect(pl, to: eng.mainMixerNode, format: playbackFormat)

    installInputTapLocked(engine: eng)

    configObserver = NotificationCenter.default.addObserver(
      forName: .AVAudioEngineConfigurationChange,
      object: eng,
      queue: nil
    ) { [weak self] _ in
      self?.audioQueue.async {
        guard let self, self.stateLock.withLock({ self._running }) else { return }
        self.restartAfterConfigChangeLocked()
      }
    }

    do {
      eng.prepare()
      try eng.start()
      if !isHeld {
        pl.play()
      }
      engine = eng
      player = pl
      stateLock.withLock { _running = true }
    } catch {
      NSLog("[theuth-call] AVAudioEngine start failed: %@", "\(error)")
      tearDownEngineLocked(resetQueue: false)
    }
  }

  private func restartAfterConfigChangeLocked() {
    guard let eng = engine else { return }
    eng.inputNode.removeTap(onBus: 0)
    inputConverter = nil
    inputConverterSourceFormat = nil
    installInputTapLocked(engine: eng)
    do {
      if !eng.isRunning {
        eng.prepare()
        try eng.start()
      }
      if !isHeld {
        player?.play()
      }
    } catch {
      NSLog("[theuth-call] AVAudioEngine restart after route change failed: %@", "\(error)")
    }
  }

  private func installInputTapLocked(engine: AVAudioEngine) {
    let input = engine.inputNode
    let fmt = input.outputFormat(forBus: 0)
    if fmt.sampleRate == 0 || fmt.channelCount == 0 {
      NSLog(
        "[theuth-call] input format unavailable (sampleRate=%.0f, channels=%u); skipping tap",
        fmt.sampleRate,
        fmt.channelCount
      )
      return
    }
    // Pass `format: nil` so CoreAudio delivers the hardware bus's native format across
    // earpiece, speakerphone, AirPods HFP, and CarPlay without throwing a format mismatch.
    input.installTap(onBus: 0, bufferSize: 1024, format: nil) { [weak self] buffer, _ in
      self?.handleInputBuffer(buffer)
    }
  }

  private func handleInputBuffer(_ buffer: AVAudioPCMBuffer) {
    let srcFormat = buffer.format
    guard srcFormat.sampleRate > 0, buffer.frameLength > 0 else { return }

    let silenced = stateLock.withLock { _muted || _held }

    let converter: AVAudioConverter
    if let existing = inputConverter, inputConverterSourceFormat == srcFormat {
      converter = existing
    } else if let created = AVAudioConverter(from: srcFormat, to: captureFormat) {
      inputConverter = created
      inputConverterSourceFormat = srcFormat
      converter = created
    } else {
      return
    }

    let ratio = captureFormat.sampleRate / srcFormat.sampleRate
    let outCapacity = AVAudioFrameCount(ceil(Double(buffer.frameLength) * ratio)) + 32
    guard let outBuf = AVAudioPCMBuffer(pcmFormat: captureFormat, frameCapacity: outCapacity) else {
      return
    }

    var fed = false
    var err: NSError?
    let status = converter.convert(to: outBuf, error: &err) { _, outStatus in
      if fed {
        outStatus.pointee = .noDataNow
        return nil
      }
      fed = true
      outStatus.pointee = .haveData
      return buffer
    }
    guard err == nil, status != .error, outBuf.frameLength > 0,
          let chData = outBuf.int16ChannelData
    else {
      return
    }

    let samples = UnsafeBufferPointer(start: chData[0], count: Int(outBuf.frameLength))
    let chunks = captureBuffer.append(samples: samples, silenced: silenced)
    guard !chunks.isEmpty else { return }
    let cursor = playbackQueue.playedCursor()
    for chunk in chunks {
      onCapturedChunk?(chunk, cursor)
    }
  }

  private func stopLocked() {
    stateLock.withLock { _running = false }
    tearDownEngineLocked(resetQueue: true)
  }

  private func tearDownEngineLocked(resetQueue: Bool) {
    if let obs = configObserver {
      NotificationCenter.default.removeObserver(obs)
      configObserver = nil
    }
    if let eng = engine {
      eng.inputNode.removeTap(onBus: 0)
      player?.stop()
      eng.stop()
    }
    engine = nil
    player = nil
    inputConverter = nil
    inputConverterSourceFormat = nil
    opusDecoders.removeAll()
    captureBuffer.reset()
    if resetQueue {
      playbackQueue.reset()
    }
  }

  /// Decode one 80 ms Opus packet into 48 kHz mono Float32 PCM (matches `SpeechPlayer.swift`).
  private func decodeOpus(packet: Data, converter: AVAudioConverter) -> AVAudioPCMBuffer? {
    let opus = converter.inputFormat
    let inBuf = AVAudioCompressedBuffer(
      format: opus,
      packetCapacity: 1,
      maximumPacketSize: packet.count
    )
    inBuf.byteLength = UInt32(packet.count)
    inBuf.packetCount = 1
    packet.withUnsafeBytes { raw in
      if let base = raw.baseAddress {
        inBuf.data.copyMemory(from: base, byteCount: packet.count)
      }
    }
    inBuf.packetDescriptions?.pointee = AudioStreamPacketDescription(
      mStartOffset: 0,
      mVariableFramesInPacket: 0,
      mDataByteSize: UInt32(packet.count)
    )
    guard let out = AVAudioPCMBuffer(
      pcmFormat: playbackFormat,
      frameCapacity: Self.opusFramesPerPacket * 2
    ) else {
      return nil
    }
    var fed = false
    var err: NSError?
    let status = converter.convert(to: out, error: &err) { _, outStatus in
      if fed {
        outStatus.pointee = .noDataNow
        return nil
      }
      fed = true
      outStatus.pointee = .haveData
      return inBuf
    }
    guard err == nil, status != .error, out.frameLength > 0 else { return nil }
    return out
  }

  /// Opus format as AudioToolbox's decoder expects it: 48 kHz mono, `mFramesPerPacket = 0` (variable).
  static func opusFormat() -> AVAudioFormat? {
    var asbd = AudioStreamBasicDescription(
      mSampleRate: playbackRate,
      mFormatID: kAudioFormatOpus,
      mFormatFlags: 0,
      mBytesPerPacket: 0,
      mFramesPerPacket: 0,
      mBytesPerFrame: 0,
      mChannelsPerFrame: 1,
      mBitsPerChannel: 0,
      mReserved: 0
    )
    return AVAudioFormat(streamDescription: &asbd)
  }
}

private extension NSLock {
  func withLock<T>(_ body: () -> T) -> T {
    lock()
    defer { unlock() }
    return body()
  }
}
