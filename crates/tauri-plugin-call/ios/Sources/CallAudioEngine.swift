import AVFoundation
import AudioToolbox
import Foundation
import os

/// Continuous full-duplex `AVAudioEngine` for CallKit-backed iOS Talk:
/// - Hardware echo cancellation via `inputNode.setVoiceProcessingEnabled(true)`
/// - Hardware-rate capture converted to 16 kHz mono `Int16` (100 ms chunks via `PcmCaptureBuffer`)
/// - Continuous streaming across listening, thinking, working, speaking, mute, and hold
///   (mute/hold zeroes PCM instead of stopping the engine so iOS keeps the background assertion)
/// - FIFO Opus playback via AudioToolbox `kAudioFormatOpus` → 48 kHz mono Float32 `AVAudioConverter`
///   and `AVAudioPlayerNode` with `.dataPlayedBack` reporting `(playedSpeech, playedSeq)`.
/// - Buffers Opus packets arriving before `provider(_:didActivate:)` (or during a route-change restart)
///   and drains them as soon as the engine and player are running.
final class CallAudioEngine {
  static let captureRate: Double = 16_000
  static let playbackRate: Double = 48_000
  static let opusFramesPerPacket: UInt32 = 3_840 // 80 ms at 48 kHz

  private let log = Logger(subsystem: "io.theuth.ios", category: "call-audio")
  private let audioQueue = DispatchQueue(label: "io.theuth.ios.call.audio", qos: .userInteractive)
  private let playbackQueue = OpusPlaybackQueue()
  private let pendingOpus = PendingOpusBuffer()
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
  private var inputTapInstalled: Bool = false
  private var inputConverter: AVAudioConverter?
  private var inputConverterSourceFormat: AVAudioFormat?
  private var opusDecoders: [String: AVAudioConverter] = [:]
  private var loggedFirstCapture: Bool = false
  private var loggedSpeechIds: Set<String> = []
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

  /// Retry installing the microphone tap if permission was granted after `startLocked()` ran.
  func ensureInputTapIfRunning() {
    audioQueue.async { [weak self] in
      guard let self, let eng = self.engine, eng.isRunning, !self.inputTapInstalled else { return }
      self.log.info("ensureInputTapIfRunning retrying input tap installation")
      self.installInputTapLocked(engine: eng)
    }
  }

  func speechStart(id: String) {
    playbackQueue.start(id: id)
    audioQueue.async { [weak self] in
      guard let self else { return }
      self.log.info("speechStart id=\(id, privacy: .public) engineRunning=\(self.engine?.isRunning == true)")
      if self.opusDecoders[id] == nil, let opus = Self.opusFormat(),
         let conv = AVAudioConverter(from: opus, to: self.playbackFormat)
      {
        self.opusDecoders[id] = conv
      } else if self.opusDecoders[id] == nil {
        self.log.error("speechStart failed to create Opus AVAudioConverter id=\(id, privacy: .public)")
      }
    }
  }

  func speechAudio(id: String, seq: UInt32, opusData: Data) {
    audioQueue.async { [weak self] in
      guard let self else { return }
      guard let player = self.player, self.engine?.isRunning == true else {
        if self.pendingOpus.isEmpty {
          self.log.info(
            "speechAudio engine not yet running; buffering id=\(id, privacy: .public) seq=\(seq) bytes=\(opusData.count)"
          )
        }
        self.pendingOpus.enqueue(id: id, seq: seq, data: opusData)
        return
      }
      self.scheduleOpusLocked(id: id, seq: seq, opusData: opusData, player: player)
    }
  }

  func speechFinish(id: String, ok: Bool) {
    playbackQueue.finish(id: id, ok: ok)
    audioQueue.async { [weak self] in
      guard let self else { return }
      self.log.info("speechFinish id=\(id, privacy: .public) ok=\(ok)")
      self.opusDecoders.removeValue(forKey: id)
      self.loggedSpeechIds.remove(id)
    }
  }

  func speechFlush() {
    playbackQueue.flush()
    audioQueue.async { [weak self] in
      guard let self else { return }
      self.log.info("speechFlush clearing pending=\(self.pendingOpus.count)")
      self.pendingOpus.clear()
      self.opusDecoders.removeAll()
      self.loggedSpeechIds.removeAll()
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
      log.info("startLocked skipped: engine already running")
      if !inputTapInstalled, let eng = engine {
        installInputTapLocked(engine: eng)
      }
      drainPendingOpusLocked()
      return
    }
    tearDownEngineLocked(resetQueue: false)

    let eng = AVAudioEngine()
    let pl = AVAudioPlayerNode()

    // Enable hardware voice processing (AEC + AGC + noise suppression) on the input node.
    // On iOS Simulator VPIO may not be supported; fall back gracefully so Simulator calls still run.
    var vpioEnabled = false
    do {
      try eng.inputNode.setVoiceProcessingEnabled(true)
      vpioEnabled = true
    } catch {
      log.warning("setVoiceProcessingEnabled failed (simulator or route): \(error.localizedDescription, privacy: .public)")
    }

    eng.attach(pl)
    connectPlaybackGraphLocked(engine: eng, player: pl)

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
      // Some iOS routes/VPIO only populate inputNode's hardware format after engine.start().
      if !inputTapInstalled {
        installInputTapLocked(engine: eng)
      }
      if !isHeld {
        pl.play()
      }
      engine = eng
      player = pl
      loggedFirstCapture = false
      stateLock.withLock { _running = true }

      let inFmt = eng.inputNode.outputFormat(forBus: 0)
      let outFmt = eng.outputNode.inputFormat(forBus: 0)
      log.info(
        "AVAudioEngine started vpio=\(vpioEnabled) tapInstalled=\(self.inputTapInstalled) playerPlaying=\(pl.isPlaying) inRate=\(inFmt.sampleRate) inCh=\(inFmt.channelCount) outRate=\(outFmt.sampleRate) outCh=\(outFmt.channelCount)"
      )
      drainPendingOpusLocked()
    } catch {
      log.error("AVAudioEngine start failed: \(error.localizedDescription, privacy: .public)")
      tearDownEngineLocked(resetQueue: false)
    }
  }

  private func connectPlaybackGraphLocked(engine eng: AVAudioEngine, player pl: AVAudioPlayerNode) {
    let mixer = eng.mainMixerNode
    eng.connect(pl, to: mixer, format: playbackFormat)
    eng.connect(mixer, to: eng.outputNode, format: nil)
    pl.volume = 1.0
    mixer.outputVolume = 1.0
  }

  private func restartAfterConfigChangeLocked() {
    guard let eng = engine, let pl = player else { return }
    log.info("AVAudioEngineConfigurationChange received; reconnecting graph and restarting")
    if inputTapInstalled {
      eng.inputNode.removeTap(onBus: 0)
      inputTapInstalled = false
    }
    inputConverter = nil
    inputConverterSourceFormat = nil

    eng.disconnectNodeOutput(pl)
    connectPlaybackGraphLocked(engine: eng, player: pl)
    installInputTapLocked(engine: eng)

    do {
      if !eng.isRunning {
        eng.prepare()
        try eng.start()
      }
      if !inputTapInstalled {
        installInputTapLocked(engine: eng)
      }
      if !isHeld {
        pl.play()
      }
      let outFmt = eng.outputNode.inputFormat(forBus: 0)
      log.info(
        "AVAudioEngine restarted after config change running=\(eng.isRunning) tapInstalled=\(self.inputTapInstalled) playerPlaying=\(pl.isPlaying) outRate=\(outFmt.sampleRate) outCh=\(outFmt.channelCount)"
      )
      drainPendingOpusLocked()
    } catch {
      log.error(
        "AVAudioEngine restart after route change failed (\(error.localizedDescription, privacy: .public)); rebuilding engine"
      )
      startLocked()
    }
  }

  private func drainPendingOpusLocked() {
    guard let pl = player, engine?.isRunning == true else { return }
    let buffered = pendingOpus.drain()
    guard !buffered.isEmpty else { return }
    log.info("Draining \(buffered.count) buffered Opus packet(s) into AVAudioPlayerNode")
    for pkt in buffered {
      scheduleOpusLocked(id: pkt.id, seq: pkt.seq, opusData: pkt.data, player: pl)
    }
  }

  private func scheduleOpusLocked(
    id: String,
    seq: UInt32,
    opusData: Data,
    player: AVAudioPlayerNode
  ) {
    let converter: AVAudioConverter
    if let existing = opusDecoders[id] {
      converter = existing
    } else if let opus = Self.opusFormat(),
              let created = AVAudioConverter(from: opus, to: playbackFormat)
    {
      opusDecoders[id] = created
      converter = created
    } else {
      log.error("scheduleOpusLocked failed to create Opus decoder id=\(id, privacy: .public)")
      return
    }

    guard let pcmBuf = decodeOpus(packet: opusData, converter: converter, speechId: id, seq: seq) else {
      return
    }
    let gen = playbackQueue.recordScheduled(id: id)
    if !player.isPlaying && !isHeld {
      player.play()
    }
    if loggedSpeechIds.insert(id).inserted {
      log.info(
        "speechAudio first packet scheduled id=\(id, privacy: .public) seq=\(seq) opusBytes=\(opusData.count) pcmFrames=\(pcmBuf.frameLength) playerPlaying=\(player.isPlaying) held=\(self.isHeld)"
      )
    }
    player.scheduleBuffer(pcmBuf, completionCallbackType: .dataPlayedBack) { [weak self] _ in
      self?.playbackQueue.markPlayedBack(id: id, seq: seq, generation: gen)
    }
  }

  private func installInputTapLocked(engine: AVAudioEngine) {
    let input = engine.inputNode
    let fmt = input.outputFormat(forBus: 0)
    if fmt.sampleRate == 0 || fmt.channelCount == 0 {
      log.warning(
        "input format unavailable (sampleRate=\(fmt.sampleRate), channels=\(fmt.channelCount)); skipping tap for now"
      )
      return
    }
    // Pass `format: nil` so CoreAudio delivers the hardware bus's native format across
    // earpiece, speakerphone, AirPods HFP, and CarPlay without throwing a format mismatch.
    input.installTap(onBus: 0, bufferSize: 1024, format: nil) { [weak self] buffer, _ in
      self?.handleInputBuffer(buffer)
    }
    inputTapInstalled = true
    log.info("input tap installed sampleRate=\(fmt.sampleRate) channels=\(fmt.channelCount)")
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
      log.error("failed to create input AVAudioConverter from rate=\(srcFormat.sampleRate) ch=\(srcFormat.channelCount)")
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
    if !loggedFirstCapture {
      loggedFirstCapture = true
      log.info(
        "first captured 16kHz PCM chunk ready bytes=\(chunks[0].count) srcRate=\(srcFormat.sampleRate) srcCh=\(srcFormat.channelCount) silenced=\(silenced)"
      )
    }
    let cursor = playbackQueue.playedCursor()
    for chunk in chunks {
      onCapturedChunk?(chunk, cursor)
    }
  }

  private func stopLocked() {
    log.info("stopLocked tearing down AVAudioEngine")
    stateLock.withLock { _running = false }
    pendingOpus.clear()
    loggedSpeechIds.removeAll()
    tearDownEngineLocked(resetQueue: true)
  }

  private func tearDownEngineLocked(resetQueue: Bool) {
    if let obs = configObserver {
      NotificationCenter.default.removeObserver(obs)
      configObserver = nil
    }
    if let eng = engine {
      if inputTapInstalled {
        eng.inputNode.removeTap(onBus: 0)
        inputTapInstalled = false
      }
      player?.stop()
      eng.stop()
    }
    engine = nil
    player = nil
    inputTapInstalled = false
    inputConverter = nil
    inputConverterSourceFormat = nil
    opusDecoders.removeAll()
    captureBuffer.reset()
    if resetQueue {
      playbackQueue.reset()
    }
  }

  /// Decode one 80 ms Opus packet into 48 kHz mono Float32 PCM (matches `SpeechPlayer.swift`).
  private func decodeOpus(
    packet: Data,
    converter: AVAudioConverter,
    speechId: String,
    seq: UInt32
  ) -> AVAudioPCMBuffer? {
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
    if let err {
      log.error(
        "decodeOpus error id=\(speechId, privacy: .public) seq=\(seq) bytes=\(packet.count) err=\(err.localizedDescription, privacy: .public)"
      )
      return nil
    }
    if status == .error || out.frameLength == 0 {
      log.warning(
        "decodeOpus produced 0 frames id=\(speechId, privacy: .public) seq=\(seq) bytes=\(packet.count) status=\(status.rawValue)"
      )
      return nil
    }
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
