import AVFAudio
import CallKit
import Foundation
import Network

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
}

/// Process-wide CallKit controller + `AVAudioSession` + `CallAudioEngine` + `NWPathMonitor`.
///
/// Owner policy:
/// - CallKit ONLY, everywhere on iOS (no CN guard, no LiveCommunicationKit, no web-audio fallback).
/// - `includesCallsInRecents = false`.
/// - Zero `WKWebView` dependency: all audio and control callbacks cross directly to Rust via C-ABI.
final class CallKitManager: NSObject, CXProviderDelegate {
  static let shared = CallKitManager()

  private let provider: CXProvider
  private let callController = CXCallController()
  private let audioEngine = CallAudioEngine()
  private let delegateQueue = DispatchQueue(label: "io.theuth.ios.call.callkit")
  private let netQueue = DispatchQueue(label: "io.theuth.ios.call.network")

  private let lock = NSLock()
  private var activeCallUUID: UUID?
  private var endingProgrammatically: Bool = false

  private var pathMonitor: NWPathMonitor?
  private var lastPathKey: String?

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
  }

  /// Start a new outgoing CallKit call for `handleName`. Returns `true` if the request was accepted.
  func startOutgoing(handleName: String) -> Bool {
    let uuid = UUID()
    lock.lock()
    if activeCallUUID != nil {
      lock.unlock()
      return false
    }
    activeCallUUID = uuid
    endingProgrammatically = false
    lock.unlock()

    configureAudioSession()
    startPathMonitor()

    let handle = CXHandle(type: .generic, value: handleName.isEmpty ? "theuth" : handleName)
    let action = CXStartCallAction(call: uuid, handle: handle)
    action.isVideo = false
    let tx = CXTransaction(action: action)

    callController.request(tx) { [weak self] error in
      guard let self else { return }
      if let error {
        NSLog("[theuth-call] CXStartCallAction request failed: %@", "\(error)")
        self.clearActiveCall(uuid: uuid)
        self.stopPathMonitor()
        self.audioEngine.stop()
        self.emitAction(.callFailed, arg: 0)
      }
    }
    return true
  }

  /// Mark the active outgoing call as connected (starts the lock screen / Dynamic Island timer).
  func reportConnected() {
    lock.lock()
    let uuid = activeCallUUID
    lock.unlock()
    guard let uuid else { return }
    provider.reportOutgoingCall(with: uuid, connectedAt: Date())
  }

  /// End the call from the app UI ("End talk" in Composer).
  func endFromApp() {
    lock.lock()
    guard let uuid = activeCallUUID else {
      lock.unlock()
      return
    }
    endingProgrammatically = true
    lock.unlock()

    let action = CXEndCallAction(call: uuid)
    callController.request(CXTransaction(action: action)) { [weak self] error in
      if let error {
        NSLog("[theuth-call] CXEndCallAction failed: %@", "\(error)")
        self?.forceTearDown(uuid: uuid)
      }
    }
  }

  /// End the call because the remote engine stopped Talk or reconnect grace expired.
  func endFromRemote() {
    lock.lock()
    guard let uuid = activeCallUUID else {
      lock.unlock()
      return
    }
    activeCallUUID = nil
    endingProgrammatically = false
    lock.unlock()

    stopPathMonitor()
    audioEngine.stop()
    provider.reportCall(with: uuid, endedAt: Date(), reason: .remoteEnded)
  }

  func setMuted(_ muted: Bool) {
    lock.lock()
    let uuid = activeCallUUID
    lock.unlock()
    guard let uuid else { return }
    let action = CXSetMutedCallAction(call: uuid, muted: muted)
    callController.request(CXTransaction(action: action)) { error in
      if let error {
        NSLog("[theuth-call] CXSetMutedCallAction failed: %@", "\(error)")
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

  // MARK: - CXProviderDelegate

  func providerDidReset(_ provider: CXProvider) {
    lock.lock()
    let hadCall = activeCallUUID != nil
    activeCallUUID = nil
    endingProgrammatically = false
    lock.unlock()
    stopPathMonitor()
    audioEngine.stop()
    if hadCall {
      emitAction(.userEnded, arg: 0)
    }
  }

  func provider(_ provider: CXProvider, perform action: CXStartCallAction) {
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
  }

  func provider(_ provider: CXProvider, perform action: CXEndCallAction) {
    lock.lock()
    let programmatic = endingProgrammatically
    if activeCallUUID == action.callUUID {
      activeCallUUID = nil
    }
    endingProgrammatically = false
    lock.unlock()

    stopPathMonitor()
    audioEngine.stop()
    action.fulfill()

    if !programmatic {
      emitAction(.userEnded, arg: 0)
    }
  }

  func provider(_ provider: CXProvider, perform action: CXSetMutedCallAction) {
    // Mute zeroes captured PCM without stopping AVAudioEngine.
    audioEngine.isMuted = action.isMuted
    action.fulfill()
    emitAction(.muteChanged, arg: action.isMuted ? 1 : 0)
  }

  func provider(_ provider: CXProvider, perform action: CXSetHeldCallAction) {
    // Hold zeroes captured PCM and pauses playback without dropping the call.
    audioEngine.isHeld = action.isOnHold
    action.fulfill()
    emitAction(.holdChanged, arg: action.isOnHold ? 1 : 0)
  }

  func provider(_ provider: CXProvider, didActivate audioSession: AVAudioSession) {
    configureAudioSession(audioSession)
    audioEngine.start()
    emitAction(.audioActivated, arg: 0)
  }

  func provider(_ provider: CXProvider, didDeactivate audioSession: AVAudioSession) {
    audioEngine.stop()
    emitAction(.audioDeactivated, arg: 0)
  }

  // MARK: - AVAudioSession & NWPathMonitor

  private func configureAudioSession(_ session: AVAudioSession = AVAudioSession.sharedInstance()) {
    do {
      #if compiler(>=6.2)
      let btOption: AVAudioSession.CategoryOptions = .allowBluetoothHFP
      #else
      let btOption: AVAudioSession.CategoryOptions = .allowBluetooth
      #endif
      try session.setCategory(
        .playAndRecord,
        mode: .voiceChat,
        options: [btOption, .allowBluetoothA2DP]
      )
      try session.setPreferredSampleRate(CallAudioEngine.playbackRate)
      try session.setPreferredIOBufferDuration(0.02)
    } catch {
      NSLog("[theuth-call] AVAudioSession configuration failed: %@", "\(error)")
    }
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

  private func clearActiveCall(uuid: UUID) {
    lock.lock()
    if activeCallUUID == uuid {
      activeCallUUID = nil
    }
    endingProgrammatically = false
    lock.unlock()
  }

  private func forceTearDown(uuid: UUID) {
    clearActiveCall(uuid: uuid)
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
