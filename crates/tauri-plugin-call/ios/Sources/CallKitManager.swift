import AVFAudio
import CallKit
import Foundation
import MediaPlayer
import Network
import os

// C-ABI callback signatures matching `crates/tauri-plugin-call/src/native.rs`.
public typealias TheuthOnAudioCb = @convention(c) (
  UnsafeMutableRawPointer?,
  UnsafePointer<UInt8>,
  Int,
  Int32,
  UnsafePointer<CChar>?
) -> Void

public typealias TheuthOnActionCb = @convention(c) (
  UnsafeMutableRawPointer?,
  Int32,
  Int32
) -> Void

public typealias TheuthOnNetworkCb = @convention(c) (
  UnsafeMutableRawPointer?,
  Int32
) -> Void

public typealias TheuthOnPlayingCb = @convention(c) (
  UnsafeMutableRawPointer?,
  UnsafePointer<CChar>?,
  Int32
) -> Void

private enum CallActionCode: Int32 {
  case audioActivated = 1
  case audioDeactivated = 2
  case userEnded = 3
  case muteChanged = 4
  case holdChanged = 5
  case callFailed = 6
  /// Headset / AirPods remote command (`arg`: `RemoteCommandCode`), 248 Brief me.
  case remoteCommand = 7
}

/// `arg` of `CallActionCode.remoteCommand`; mirrors `RemoteCommand` in `crates/tauri-plugin-call/src/models.rs`.
private enum RemoteCommandCode: Int32 {
  case togglePlayPause = 1
  case play = 2
  case pause = 3
  case nextTrack = 4
}

/// Process-wide CallKit controller + `AVAudioSession` + `CallAudioEngine` + `NWPathMonitor`.
///
/// Owner policy:
/// - CallKit ONLY, everywhere on iOS (no CN guard, no LiveCommunicationKit, no web-audio fallback).
/// - `includesCallsInRecents = false`.
/// - Zero `WKWebView` dependency: all audio and control callbacks cross directly to Rust via C-ABI.
/// - NEVER calls `AVAudioSession.setActive(true)`: CallKit owns audio-session activation and invokes
///   `provider(_:didActivate:)` / `provider(_:didDeactivate:)` to start/stop `CallAudioEngine`.
final class CallKitManager: NSObject, CXProviderDelegate {
  static let shared = CallKitManager()

  private let log = Logger(subsystem: "io.theuth.ios", category: "callkit")

  private let provider: CXProvider
  private let callController = CXCallController()
  private let audioEngine = CallAudioEngine()
  private let lifecycle = CallLifecycleState()
  private let delegateQueue = DispatchQueue(label: "io.theuth.ios.call.callkit")
  private let netQueue = DispatchQueue(label: "io.theuth.ios.call.network")

  private let lock = NSLock()
  private var lastOneShotCueEndUptime: Double = 0
  private var pathMonitor: NWPathMonitor?
  private var lastPathKey: String?
  private var audioObservers: [NSObjectProtocol] = []
  /// 248 Brief me: headset play-pause / next-track targets, added and removed on the main queue.
  private let remoteCommands = RemoteCommandTargets<MPRemoteCommand>(
    add: { command, fire in
      command.isEnabled = true
      return command.addTarget { _ in
        fire()
        return .success
      }
    },
    remove: { command, target in
      command.removeTarget(target)
      command.isEnabled = false
    }
  )

  private var cbCtx: UnsafeMutableRawPointer?
  private var onAudio: TheuthOnAudioCb?
  private var onAction: TheuthOnActionCb?
  private var onNetwork: TheuthOnNetworkCb?
  private var onPlaying: TheuthOnPlayingCb?

  private override init() {
    let config = CXProviderConfiguration()
    config.supportsVideo = false
    config.maximumCallsPerCallGroup = 1
    config.maximumCallGroups = 1
    config.supportedHandleTypes = [.generic]
    config.includesCallsInRecents = false
    self.provider = CXProvider(configuration: config)
    super.init()

    self.provider.setDelegate(self, queue: delegateQueue)

    self.audioEngine.onCapturedChunk = { [weak self] data, cursor in
      self?.emitAudio(data: data, cursor: cursor)
    }
    self.audioEngine.onPlayingChanged = { [weak self] speechId, cut in
      self?.emitPlaying(speechId: speechId, cut: cut)
    }
    log.info("CallKitManager initialized (includesCallsInRecents=false)")
  }

  func registerCallbacks(
    ctx: UnsafeMutableRawPointer?,
    onAudio: TheuthOnAudioCb,
    onAction: TheuthOnActionCb,
    onNetwork: TheuthOnNetworkCb,
    onPlaying: TheuthOnPlayingCb
  ) {
    lock.lock()
    self.cbCtx = ctx
    self.onAudio = onAudio
    self.onAction = onAction
    self.onNetwork = onNetwork
    self.onPlaying = onPlaying
    lock.unlock()
    log.info("registerCallbacks completed")
  }

  /// Start a new outgoing CallKit call for `handleName`. Returns `true` if the request was accepted.
  func startOutgoing(handleName: String) -> Bool {
    let uuid = UUID()
    guard lifecycle.beginOutgoing(uuid: uuid) else {
      let existing = lifecycle.activeUUID?.uuidString ?? "unknown"
      log.warning("startOutgoing rejected: call already active uuid=\(existing, privacy: .public)")
      return false
    }

    log.info("startOutgoing uuid=\(uuid.uuidString, privacy: .public) handle=\(handleName, privacy: .public)")
    ensureRecordPermission()
    // Configure AVAudioSession category/mode BEFORE requesting CallKit start. NEVER call setActive(true).
    configureAudioSession()
    startAudioSessionObservers()
    startPathMonitor()

    let handle = CXHandle(type: .generic, value: handleName.isEmpty ? "theuth" : handleName)
    let action = CXStartCallAction(call: uuid, handle: handle)
    action.isVideo = false
    let tx = CXTransaction(action: action)

    callController.request(tx) { [weak self] error in
      guard let self else { return }
      if let error {
        let nsErr = error as NSError
        self.log.error(
          "CXStartCallAction request FAILED uuid=\(uuid.uuidString, privacy: .public) domain=\(nsErr.domain, privacy: .public) code=\(nsErr.code) desc=\(nsErr.localizedDescription, privacy: .public)"
        )
        if self.lifecycle.onStartRequestFailed(uuid: uuid) {
          self.stopAudioSessionObservers()
          self.stopPathMonitor()
          self.audioEngine.stop()
          self.emitAction(.callFailed, arg: 0)
        }
      } else {
        self.log.info("CXStartCallAction request accepted by CallKit uuid=\(uuid.uuidString, privacy: .public)")
      }
    }
    return true
  }

  /// Mark the active outgoing call as connected (starts the lock screen / Dynamic Island timer).
  /// Defers until `provider(_:perform: CXStartCallAction)` fulfills if called earlier.
  func reportConnected() {
    if let uuid = lifecycle.onReportConnected() {
      log.info("reportConnected immediate uuid=\(uuid.uuidString, privacy: .public)")
      provider.reportOutgoingCall(with: uuid, connectedAt: Date())
    } else if let pending = lifecycle.activeUUID {
      log.info("reportConnected deferred until CXStartCallAction fulfills uuid=\(pending.uuidString, privacy: .public)")
    } else {
      log.info("reportConnected ignored: no active call")
    }
  }

  /// End the call from the app UI ("End talk" in Composer).
  func endFromApp() {
    guard let uuid = lifecycle.beginEndFromApp() else {
      log.info("endFromApp ignored: no active call")
      return
    }
    let delay = remainingOneShotCueDelay()
    log.info("endFromApp requesting CXEndCallAction uuid=\(uuid.uuidString, privacy: .public) cueDelay=\(delay)")

    let requestEnd = { [weak self] in
      guard let self else { return }
      let action = CXEndCallAction(call: uuid)
      self.callController.request(CXTransaction(action: action)) { [weak self] error in
        guard let self else { return }
        if let error {
          let nsErr = error as NSError
          self.log.error(
            "CXEndCallAction request failed uuid=\(uuid.uuidString, privacy: .public) domain=\(nsErr.domain, privacy: .public) code=\(nsErr.code) desc=\(nsErr.localizedDescription, privacy: .public)"
          )
          self.forceTearDown(uuid: uuid)
        } else {
          self.log.info("CXEndCallAction request accepted uuid=\(uuid.uuidString, privacy: .public)")
        }
      }
    }
    if delay > 0 {
      delegateQueue.asyncAfter(deadline: .now() + delay, execute: requestEnd)
    } else {
      requestEnd()
    }
  }

  /// End the call because the remote engine stopped Talk or reconnect grace expired.
  func endFromRemote() {
    guard let uuid = lifecycle.endFromRemote() else {
      log.info("endFromRemote ignored: no active call")
      return
    }
    let delay = remainingOneShotCueDelay()
    log.info("endFromRemote reporting call ended uuid=\(uuid.uuidString, privacy: .public) cueDelay=\(delay)")
    let finish = { [weak self] in
      guard let self else { return }
      if self.lifecycle.activeUUID == nil {
        self.stopAudioSessionObservers()
        self.stopPathMonitor()
        self.audioEngine.stop()
      }
      self.provider.reportCall(with: uuid, endedAt: Date(), reason: .remoteEnded)
    }
    if delay > 0 {
      delegateQueue.asyncAfter(deadline: .now() + delay, execute: finish)
    } else {
      finish()
    }
  }

  private func remainingOneShotCueDelay() -> TimeInterval {
    let rem = lock.withLock { lastOneShotCueEndUptime - ProcessInfo.processInfo.systemUptime }
    return rem > 0.01 ? min(rem + 0.03, 0.30) : 0
  }

  func setMuted(_ muted: Bool) {
    guard let uuid = lifecycle.activeUUID else { return }
    log.info("setMuted muted=\(muted) uuid=\(uuid.uuidString, privacy: .public)")
    let action = CXSetMutedCallAction(call: uuid, muted: muted)
    callController.request(CXTransaction(action: action)) { [weak self] error in
      if let error {
        self?.log.error("CXSetMutedCallAction failed: \(error.localizedDescription, privacy: .public)")
      }
    }
  }

  func speechStart(id: String) {
    audioEngine.speechStart(id: id)
  }

  func speechAudio(id: String, seq: UInt32, opus: Data) {
    audioEngine.speechAudio(id: id, seq: seq, opusData: opus)
  }

  func speechFinish(id: String, ok: Bool) {
    audioEngine.speechFinish(id: id, ok: ok)
  }

  func speechFlush() {
    audioEngine.speechFlush()
  }

  func playCue(wav: Data, gain: Float, looping: Bool) {
    if !looping, wav.count > 44 {
      let duration = min(0.30, Double(wav.count - 44) / (CallAudioEngine.playbackRate * 2.0))
      lock.withLock {
        lastOneShotCueEndUptime = ProcessInfo.processInfo.systemUptime + duration
      }
    }
    audioEngine.playCue(wavData: wav, gain: gain, looping: looping)
  }

  func stopCueLoop(fadeMs: UInt32) {
    audioEngine.stopCueLoop(fadeMs: fadeMs)
  }

  func stopCues() {
    audioEngine.stopCues()
  }

  // MARK: - CXProviderDelegate

  func providerDidBegin(_ provider: CXProvider) {
    log.info("CXProviderDelegate.providerDidBegin")
  }

  func providerDidReset(_ provider: CXProvider) {
    let hadCall = lifecycle.onProviderDidReset()
    log.warning("CXProviderDelegate.providerDidReset hadCall=\(hadCall)")
    stopAudioSessionObservers()
    stopPathMonitor()
    audioEngine.stop()
    if hadCall {
      emitAction(.userEnded, arg: 0)
    }
  }

  func provider(_ provider: CXProvider, perform action: CXStartCallAction) {
    log.info(
      "CXProviderDelegate.perform CXStartCallAction uuid=\(action.callUUID.uuidString, privacy: .public) handle=\(action.handle.value, privacy: .public)"
    )
    // Configure AVAudioSession BEFORE fulfilling CXStartCallAction (never call setActive(true)).
    configureAudioSession()

    let update = CXCallUpdate()
    update.remoteHandle = action.handle
    update.localizedCallerName = action.handle.value
    update.hasVideo = false
    update.supportsHolding = true
    update.supportsGrouping = false
    update.supportsUngrouping = false
    update.supportsDTMF = false
    provider.reportCall(with: action.callUUID, updated: update)
    provider.reportOutgoingCall(with: action.callUUID, startedConnectingAt: Date())

    audioEngine.isMuted = false
    audioEngine.isHeld = false
    action.fulfill()

    let shouldReportConnectedNow = lifecycle.onStartActionPerformed(uuid: action.callUUID)
    log.info(
      "CXStartCallAction fulfilled uuid=\(action.callUUID.uuidString, privacy: .public) deferredConnected=\(shouldReportConnectedNow)"
    )
    if shouldReportConnectedNow {
      provider.reportOutgoingCall(with: action.callUUID, connectedAt: Date())
    }
  }

  func provider(_ provider: CXProvider, perform action: CXAnswerCallAction) {
    log.info("CXProviderDelegate.perform CXAnswerCallAction uuid=\(action.callUUID.uuidString, privacy: .public)")
    action.fulfill()
  }

  func provider(_ provider: CXProvider, perform action: CXEndCallAction) {
    let outcome = lifecycle.onEndActionPerformed(uuid: action.callUUID)
    log.info(
      "CXProviderDelegate.perform CXEndCallAction uuid=\(action.callUUID.uuidString, privacy: .public) isCurrent=\(outcome.isCurrentCall) emitUserEnded=\(outcome.shouldEmitUserEnded)"
    )
    action.fulfill()

    guard outcome.isCurrentCall else {
      log.warning("Ignoring stale CXEndCallAction for non-active uuid=\(action.callUUID.uuidString, privacy: .public)")
      return
    }

    stopAudioSessionObservers()
    stopPathMonitor()
    audioEngine.stop()

    if outcome.shouldEmitUserEnded {
      emitAction(.userEnded, arg: 0)
    }
  }

  func provider(_ provider: CXProvider, perform action: CXSetMutedCallAction) {
    log.info(
      "CXProviderDelegate.perform CXSetMutedCallAction uuid=\(action.callUUID.uuidString, privacy: .public) muted=\(action.isMuted)"
    )
    // Mute zeroes captured PCM without stopping AVAudioEngine.
    audioEngine.isMuted = action.isMuted
    action.fulfill()
    emitAction(.muteChanged, arg: action.isMuted ? 1 : 0)
  }

  func provider(_ provider: CXProvider, perform action: CXSetHeldCallAction) {
    log.info(
      "CXProviderDelegate.perform CXSetHeldCallAction uuid=\(action.callUUID.uuidString, privacy: .public) onHold=\(action.isOnHold)"
    )
    // Hold zeroes captured PCM and pauses playback without dropping the call.
    audioEngine.isHeld = action.isOnHold
    action.fulfill()
    emitAction(.holdChanged, arg: action.isOnHold ? 1 : 0)
  }

  func provider(_ provider: CXProvider, timedOutPerforming action: CXAction) {
    log.error(
      "CXProviderDelegate.timedOutPerforming action=\(String(describing: type(of: action)), privacy: .public) uuid=\(action.uuid.uuidString, privacy: .public)"
    )
  }

  func provider(_ provider: CXProvider, didActivate audioSession: AVAudioSession) {
    let hasActiveCall = lifecycle.onAudioActivated()
    let inputs = audioSession.currentRoute.inputs.map { "\($0.portType.rawValue):\($0.portName)" }.joined(separator: ",")
    let outputs = audioSession.currentRoute.outputs.map { "\($0.portType.rawValue):\($0.portName)" }.joined(separator: ",")
    log.info(
      "CXProviderDelegate.didActivate hasActiveCall=\(hasActiveCall) cat=\(audioSession.category.rawValue, privacy: .public) mode=\(audioSession.mode.rawValue, privacy: .public) rate=\(audioSession.sampleRate) ioDur=\(audioSession.ioBufferDuration) vol=\(audioSession.outputVolume) in=[\(inputs, privacy: .public)] out=[\(outputs, privacy: .public)]"
    )
    // Do NOT call setCategory or setActive here — CallKit already activated the session.
    guard hasActiveCall else {
      log.warning("didActivate fired with no active call; skipping audioEngine.start()")
      return
    }
    audioEngine.start()
    emitAction(.audioActivated, arg: 0)
  }

  func provider(_ provider: CXProvider, didDeactivate audioSession: AVAudioSession) {
    lifecycle.onAudioDeactivated()
    log.info("CXProviderDelegate.didDeactivate stopping audioEngine (call remains alive unless ended)")
    audioEngine.stop()
    emitAction(.audioDeactivated, arg: 0)
  }

  // MARK: - AVAudioSession, Permissions & NWPathMonitor

  private func ensureRecordPermission() {
    let perm = AVAudioApplication.shared.recordPermission
    switch perm {
    case .granted:
      log.info("recordPermission=granted")
    case .denied:
      log.error("recordPermission=denied — microphone capture will be silent until enabled in iOS Settings")
    case .undetermined:
      log.info("recordPermission=undetermined — requesting permission")
      AVAudioApplication.requestRecordPermission { [weak self] granted in
        guard let self else { return }
        self.log.info("requestRecordPermission completed granted=\(granted)")
        if granted {
          self.audioEngine.ensureInputTapIfRunning()
        }
      }
    @unknown default:
      log.warning("recordPermission=unknown")
    }
  }

  private func configureAudioSession(_ session: AVAudioSession = AVAudioSession.sharedInstance()) {
    do {
      #if compiler(>=6.2)
      let btOption: AVAudioSession.CategoryOptions = .allowBluetoothHFP
      #else
      let btOption: AVAudioSession.CategoryOptions = .allowBluetooth
      #endif
      // Use .defaultToSpeaker so iPhone Talk plays audibly out of the loudspeaker when held in hand
      // (AirPods/Bluetooth HFP, wired headsets, and CarPlay still override automatically), and omit
      // .allowBluetoothA2DP which is output-only and conflicts with full-duplex .voiceChat.
      try session.setCategory(
        .playAndRecord,
        mode: .voiceChat,
        options: [btOption, .defaultToSpeaker]
      )
      try session.setPreferredSampleRate(CallAudioEngine.playbackRate)
      try session.setPreferredIOBufferDuration(0.02)
      log.info(
        "configureAudioSession ok cat=\(session.category.rawValue, privacy: .public) mode=\(session.mode.rawValue, privacy: .public) prefRate=\(CallAudioEngine.playbackRate)"
      )
    } catch {
      log.error("configureAudioSession failed: \(error.localizedDescription, privacy: .public)")
    }
  }

  private func startAudioSessionObservers() {
    stopAudioSessionObservers()
    let center = NotificationCenter.default
    let interruptionObs = center.addObserver(
      forName: AVAudioSession.interruptionNotification,
      object: AVAudioSession.sharedInstance(),
      queue: nil
    ) { [weak self] note in
      guard let self else { return }
      let rawType = (note.userInfo?[AVAudioSessionInterruptionTypeKey] as? UInt) ?? 0
      let rawReason = (note.userInfo?[AVAudioSessionInterruptionReasonKey] as? UInt) ?? 0
      self.log.info(
        "AVAudioSession.interruptionNotification type=\(rawType) reason=\(rawReason) (informational; CallKit owns lifecycle)"
      )
    }
    let routeObs = center.addObserver(
      forName: AVAudioSession.routeChangeNotification,
      object: AVAudioSession.sharedInstance(),
      queue: nil
    ) { [weak self] note in
      guard let self else { return }
      let rawReason = (note.userInfo?[AVAudioSessionRouteChangeReasonKey] as? UInt) ?? 0
      let session = AVAudioSession.sharedInstance()
      let outputs = session.currentRoute.outputs.map { "\($0.portType.rawValue):\($0.portName)" }.joined(separator: ",")
      self.log.info(
        "AVAudioSession.routeChangeNotification reason=\(rawReason) rate=\(session.sampleRate) out=[\(outputs, privacy: .public)]"
      )
    }
    lock.lock()
    audioObservers = [interruptionObs, routeObs]
    lock.unlock()
    startRemoteCommands()
  }

  /// 248 Brief me: headset / AirPods play-pause and next-track while the call runs. Rust maps them onto the
  /// briefing (pause / resume / skip); without a briefing they are no-ops. iOS may route a press to CallKit
  /// (mute / end) instead during a call; mute pauses the briefing on the Rust side too. Registered on the main
  /// queue (`RemoteCommandTargets`): `MPRemoteCommandCenter` is main-thread API and CallKit calls us off it.
  private func startRemoteCommands() {
    remoteCommands.start { [weak self] in
      let center = MPRemoteCommandCenter.shared()
      let pairs: [(MPRemoteCommand, RemoteCommandCode)] = [
        (center.togglePlayPauseCommand, .togglePlayPause),
        (center.playCommand, .play),
        (center.pauseCommand, .pause),
        (center.nextTrackCommand, .nextTrack),
      ]
      return pairs.map { command, code in
        (command, {
          guard let self else { return }
          self.log.info("MPRemoteCommand code=\(code.rawValue)")
          self.emitAction(.remoteCommand, arg: code.rawValue)
        })
      }
    }
  }

  private func stopRemoteCommands() {
    remoteCommands.stop()
  }

  private func stopAudioSessionObservers() {
    lock.lock()
    let obs = audioObservers
    audioObservers.removeAll()
    lock.unlock()
    for o in obs {
      NotificationCenter.default.removeObserver(o)
    }
    stopRemoteCommands()
  }

  private func startPathMonitor() {
    stopPathMonitor()
    let monitor = NWPathMonitor()
    lock.lock()
    lastPathKey = nil
    pathMonitor = monitor
    lock.unlock()

    monitor.pathUpdateHandler = { [weak self] path in
      guard let self else { return }
      let ifaces = path.availableInterfaces.map { "\(String(describing: $0.type)):\($0.name)" }.joined(separator: ",")
      let key = "\(path.status):\(ifaces)"
      self.lock.lock()
      let prev = self.lastPathKey
      self.lastPathKey = key
      self.lock.unlock()
      // Skip the initial snapshot emitted right when NWPathMonitor starts.
      if prev != nil && prev != key {
        self.log.info("NWPathMonitor changed satisfied=\(path.status == .satisfied) key=\(key, privacy: .public)")
        self.emitNetwork(satisfied: path.status == .satisfied)
      }
    }
    monitor.start(queue: netQueue)
  }

  private func stopPathMonitor() {
    lock.lock()
    let monitor = pathMonitor
    pathMonitor = nil
    lastPathKey = nil
    lock.unlock()
    monitor?.cancel()
  }

  private func forceTearDown(uuid: UUID) {
    guard lifecycle.forceClear(uuid: uuid) else { return }
    log.warning("forceTearDown uuid=\(uuid.uuidString, privacy: .public)")
    stopAudioSessionObservers()
    stopPathMonitor()
    audioEngine.stop()
    provider.reportCall(with: uuid, endedAt: Date(), reason: .remoteEnded)
  }

  // MARK: - C-ABI Callback Dispatch

  private func emitAudio(data: Data, cursor: OpusPlaybackQueue.PlayedCursor?) {
    lock.lock()
    let ctx = cbCtx
    let cb = onAudio
    lock.unlock()
    guard let cb else { return }

    let seq: Int32 = cursor.map { Int32(truncatingIfNeeded: $0.seq) } ?? -1
    data.withUnsafeBytes { raw in
      guard let ptr = raw.bindMemory(to: UInt8.self).baseAddress else { return }
      if let speech = cursor?.speech {
        speech.withCString { cSpeech in
          cb(ctx, ptr, data.count, seq, cSpeech)
        }
      } else {
        cb(ctx, ptr, data.count, seq, nil)
      }
    }
  }

  private func emitAction(_ code: CallActionCode, arg: Int32) {
    lock.lock()
    let ctx = cbCtx
    let cb = onAction
    lock.unlock()
    cb?(ctx, code.rawValue, arg)
  }

  private func emitNetwork(satisfied: Bool) {
    lock.lock()
    let ctx = cbCtx
    let cb = onNetwork
    lock.unlock()
    cb?(ctx, satisfied ? 1 : 0)
  }

  private func emitPlaying(speechId: String?, cut: Bool) {
    lock.lock()
    let ctx = cbCtx
    let cb = onPlaying
    lock.unlock()
    guard let cb else { return }
    let cutFlag: Int32 = cut ? 1 : 0
    if let speechId {
      speechId.withCString { cId in
        cb(ctx, cId, cutFlag)
      }
    } else {
      cb(ctx, nil, cutFlag)
    }
  }
}

// MARK: - C-ABI FFI exports for `crates/tauri-plugin-call/src/native.rs`

@_cdecl("theuth_call_register_callbacks")
public func theuthCallRegisterCallbacks(
  _ ctx: UnsafeMutableRawPointer?,
  _ onAudio: TheuthOnAudioCb,
  _ onAction: TheuthOnActionCb,
  _ onNetwork: TheuthOnNetworkCb,
  _ onPlaying: TheuthOnPlayingCb
) {
  CallKitManager.shared.registerCallbacks(
    ctx: ctx,
    onAudio: onAudio,
    onAction: onAction,
    onNetwork: onNetwork,
    onPlaying: onPlaying
  )
}

@_cdecl("theuth_call_start_outgoing")
public func theuthCallStartOutgoing(_ handleName: UnsafePointer<CChar>) -> Int32 {
  let name = String(cString: handleName)
  return CallKitManager.shared.startOutgoing(handleName: name) ? 1 : 0
}

@_cdecl("theuth_call_report_connected")
public func theuthCallReportConnected() {
  CallKitManager.shared.reportConnected()
}

@_cdecl("theuth_call_end")
public func theuthCallEnd() {
  CallKitManager.shared.endFromApp()
}

@_cdecl("theuth_call_end_remote")
public func theuthCallEndRemote() {
  CallKitManager.shared.endFromRemote()
}

@_cdecl("theuth_call_set_muted")
public func theuthCallSetMuted(_ muted: Int32) {
  CallKitManager.shared.setMuted(muted != 0)
}

@_cdecl("theuth_call_speech_start")
public func theuthCallSpeechStart(_ speechId: UnsafePointer<CChar>) {
  CallKitManager.shared.speechStart(id: String(cString: speechId))
}

@_cdecl("theuth_call_speech_audio")
public func theuthCallSpeechAudio(
  _ speechId: UnsafePointer<CChar>,
  _ seq: UInt32,
  _ opusPtr: UnsafePointer<UInt8>,
  _ opusLen: Int
) {
  guard opusLen > 0 else { return }
  let data = Data(bytes: opusPtr, count: opusLen)
  CallKitManager.shared.speechAudio(id: String(cString: speechId), seq: seq, opus: data)
}

@_cdecl("theuth_call_speech_finish")
public func theuthCallSpeechFinish(_ speechId: UnsafePointer<CChar>, _ ok: Int32) {
  CallKitManager.shared.speechFinish(id: String(cString: speechId), ok: ok != 0)
}

@_cdecl("theuth_call_speech_flush")
public func theuthCallSpeechFlush() {
  CallKitManager.shared.speechFlush()
}

@_cdecl("theuth_call_play_cue")
public func theuthCallPlayCue(
  _ wavPtr: UnsafePointer<UInt8>,
  _ wavLen: Int,
  _ gain: Float,
  _ looping: Int32
) {
  guard wavLen > 0 else { return }
  let data = Data(bytes: wavPtr, count: wavLen)
  CallKitManager.shared.playCue(wav: data, gain: gain, looping: looping != 0)
}

@_cdecl("theuth_call_stop_cue_loop")
public func theuthCallStopCueLoop(_ fadeMs: UInt32) {
  CallKitManager.shared.stopCueLoop(fadeMs: fadeMs)
}

@_cdecl("theuth_call_stop_cues")
public func theuthCallStopCues() {
  CallKitManager.shared.stopCues()
}
