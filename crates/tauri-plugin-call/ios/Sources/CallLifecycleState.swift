import Foundation

/// Pure state machine governing CallKit outgoing call lifecycle transitions, out-of-order
/// `reportConnected()` deferral, stale-UUID guarding, and audio activation tracking.
///
/// Foundation-only so host macOS unit tests (`swiftc` + `CallAudioTests.swift`) can exercise
/// every transition without a CallKit daemon.
public final class CallLifecycleState {
  public struct EndActionOutcome: Equatable {
    public let isCurrentCall: Bool
    public let shouldEmitUserEnded: Bool

    public init(isCurrentCall: Bool, shouldEmitUserEnded: Bool) {
      self.isCurrentCall = isCurrentCall
      self.shouldEmitUserEnded = shouldEmitUserEnded
    }
  }

  private let lock = NSLock()
  private var _activeUUID: UUID?
  private var _startActionFulfilled: Bool = false
  private var _pendingConnected: Bool = false
  private var _endingProgrammatically: Bool = false
  private var _audioActive: Bool = false

  public init() {}

  public var activeUUID: UUID? {
    lock.lock()
    defer { lock.unlock() }
    return _activeUUID
  }

  public var isAudioActive: Bool {
    lock.lock()
    defer { lock.unlock() }
    return _audioActive
  }

  /// Reserve a new outgoing call slot. Returns `false` if a call is already active.
  public func beginOutgoing(uuid: UUID) -> Bool {
    lock.lock()
    defer { lock.unlock() }
    if _activeUUID != nil {
      return false
    }
    _activeUUID = uuid
    _startActionFulfilled = false
    _pendingConnected = false
    _endingProgrammatically = false
    _audioActive = false
    return true
  }

  /// Called when `provider(_:perform: CXStartCallAction)` runs for `uuid`.
  /// Returns `true` if `reportConnected()` already arrived earlier and should now be reported
  /// to CallKit immediately after `startedConnectingAt` + `action.fulfill()`.
  public func onStartActionPerformed(uuid: UUID) -> Bool {
    lock.lock()
    defer { lock.unlock() }
    guard _activeUUID == uuid else {
      return false
    }
    _startActionFulfilled = true
    if _pendingConnected {
      _pendingConnected = false
      return true
    }
    return false
  }

  /// Called when Rust's Noise session finishes `talk_start` and wants to mark the CallKit call connected.
  /// - If `CXStartCallAction` was already fulfilled, returns the active `UUID` to report immediately.
  /// - If `CXStartCallAction` has NOT run yet, remembers `pendingConnected = true` and returns `nil`
  ///   so `onStartActionPerformed` reports `connectedAt` in order right after `startedConnectingAt`.
  public func onReportConnected() -> UUID? {
    lock.lock()
    defer { lock.unlock() }
    guard let uuid = _activeUUID else {
      return nil
    }
    if _startActionFulfilled {
      return uuid
    }
    _pendingConnected = true
    return nil
  }

  /// Called if `CXCallController.request(CXStartCallAction)` fails with an error.
  /// Returns `true` only if `uuid` still matches the active call.
  public func onStartRequestFailed(uuid: UUID) -> Bool {
    lock.lock()
    defer { lock.unlock() }
    guard _activeUUID == uuid else {
      return false
    }
    resetLocked()
    return true
  }

  /// Called on `provider(_:didActivate:)`. NEVER ends the call.
  /// Returns `true` if a call is currently active (audio engine should start).
  public func onAudioActivated() -> Bool {
    lock.lock()
    defer { lock.unlock() }
    _audioActive = true
    return _activeUUID != nil
  }

  /// Called on `provider(_:didDeactivate:)`. NEVER ends the call.
  public func onAudioDeactivated() {
    lock.lock()
    _audioActive = false
    lock.unlock()
  }

  /// App UI explicitly requested ending the call ("End talk"). Returns the active UUID if any.
  public func beginEndFromApp() -> UUID? {
    lock.lock()
    defer { lock.unlock() }
    guard let uuid = _activeUUID else {
      return nil
    }
    _endingProgrammatically = true
    return uuid
  }

  /// Called when `provider(_:perform: CXEndCallAction)` fires.
  /// Stale end actions for previous call UUIDs are ignored (`isCurrentCall == false`) so they
  /// never tear down a newly started call's audio engine or emit a spurious `userEnded`.
  public func onEndActionPerformed(uuid: UUID) -> EndActionOutcome {
    lock.lock()
    defer { lock.unlock() }
    guard _activeUUID == uuid else {
      return EndActionOutcome(isCurrentCall: false, shouldEmitUserEnded: false)
    }
    let programmatic = _endingProgrammatically
    resetLocked()
    return EndActionOutcome(isCurrentCall: true, shouldEmitUserEnded: !programmatic)
  }

  /// Remote engine ended Talk or reconnect grace expired. Returns the active UUID if any.
  public func endFromRemote() -> UUID? {
    lock.lock()
    defer { lock.unlock() }
    guard let uuid = _activeUUID else {
      return nil
    }
    resetLocked()
    return uuid
  }

  /// Force cleanup for `uuid` when `CXEndCallAction` request itself failed.
  public func forceClear(uuid: UUID) -> Bool {
    lock.lock()
    defer { lock.unlock() }
    guard _activeUUID == uuid else {
      return false
    }
    resetLocked()
    return true
  }

  /// Called on `providerDidReset(_:)`. Returns `true` if a call was active.
  public func onProviderDidReset() -> Bool {
    lock.lock()
    defer { lock.unlock() }
    let hadCall = _activeUUID != nil
    resetLocked()
    return hadCall
  }

  private func resetLocked() {
    _activeUUID = nil
    _startActionFulfilled = false
    _pendingConnected = false
    _endingProgrammatically = false
    _audioActive = false
  }
}

/// Bounded FIFO buffer for Opus speech packets that arrive before CallKit fires
/// `provider(_:didActivate:)` (or while `AVAudioEngine` is recovering from a route change).
public final class PendingOpusBuffer {
  public struct Packet: Equatable {
    public let id: String
    public let seq: UInt32
    public let data: Data

    public init(id: String, seq: UInt32, data: Data) {
      self.id = id
      self.seq = seq
      self.data = data
    }
  }

  public static let defaultCapacity: Int = 256

  private let capacity: Int
  private var items: [Packet] = []

  public init(capacity: Int = PendingOpusBuffer.defaultCapacity) {
    self.capacity = max(1, capacity)
  }

  public var count: Int {
    items.count
  }

  public var isEmpty: Bool {
    items.isEmpty
  }

  /// Append a packet, dropping the oldest buffered packet if capacity is exceeded.
  public func enqueue(id: String, seq: UInt32, data: Data) {
    if items.count >= capacity {
      items.removeFirst(items.count - capacity + 1)
    }
    items.append(Packet(id: id, seq: seq, data: data))
  }

  /// Drain all buffered packets in FIFO order.
  public func drain() -> [Packet] {
    guard !items.isEmpty else { return [] }
    let out = items
    items.removeAll(keepingCapacity: true)
    return out
  }

  /// Discard all buffered packets (on `speechFlush` or call stop).
  public func clear() {
    items.removeAll(keepingCapacity: true)
  }
}
