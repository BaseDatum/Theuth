import Foundation

/// Pure FIFO multi-utterance playback queue tracking `(playedSpeech, playedSeq)` via
/// `.dataPlayedBack` callbacks, generation-guarded `Flush` cuts, and tail preservation.
///
/// Mirrors the Dec 6 (`f165eaf29` / `ae9bf7cae` / `99c26c982`) invariants from `speech.ts`:
/// - `SpeechStarted` for sentence N+1 queues behind sentence N; it NEVER cuts sentence N.
/// - `SpeechFinished(ok: true)` lets queued buffers play out their tail; retirement happens
///   only when the last `.dataPlayedBack` callback fires.
/// - `Flush` bumps `generation`, discards pending entries, keeps `lastPlayed` intact for the
///   engine's heard-prefix ledger, and reports `onPlayingChanged(nil, true)` (`cut = true`).
public final class OpusPlaybackQueue {
  public struct PlayedCursor: Equatable {
    public let speech: String
    public let seq: UInt32

    public init(speech: String, seq: UInt32) {
      self.speech = speech
      self.seq = seq
    }
  }

  private struct Entry {
    let id: String
    var scheduled: Int = 0
    var finished: Bool = false
  }

  private let lock = NSLock()
  private var entries: [Entry] = []
  private var generation: UInt64 = 0
  private var currentPlayingId: String?
  private var lastPlayed: PlayedCursor?

  /// Called whenever the utterance currently being heard changes (`nil` when idle; `cut == true` on flush).
  public var onPlayingChanged: ((String?, Bool) -> Void)?

  public init() {}

  /// Enqueue a new utterance at the tail of the FIFO queue (idempotent if already present).
  public func start(id: String) {
    lock.lock()
    if !entries.contains(where: { $0.id == id }) {
      entries.append(Entry(id: id))
    }
    lock.unlock()
  }

  /// Record that one Opus packet `(id, seq)` is being scheduled on `AVAudioPlayerNode`.
  /// Returns the current generation token to pass into the `.dataPlayedBack` completion callback.
  @discardableResult
  public func recordScheduled(id: String) -> UInt64 {
    var notify: (String?, Bool)?
    lock.lock()
    if let idx = entries.firstIndex(where: { $0.id == id }) {
      entries[idx].scheduled += 1
    } else {
      entries.append(Entry(id: id, scheduled: 1, finished: false))
    }
    let gen = generation
    if let head = entries.first, currentPlayingId != head.id {
      currentPlayingId = head.id
      notify = (head.id, false)
    }
    lock.unlock()
    if let n = notify {
      onPlayingChanged?(n.0, n.1)
    }
    return gen
  }

  /// Called from `AVAudioPlayerNode.scheduleBuffer(..., completionCallbackType: .dataPlayedBack)`.
  /// Ignores stale callbacks whose `generation` predates a `flush()`.
  public func markPlayedBack(id: String, seq: UInt32, generation callbackGen: UInt64) {
    var notify: (String?, Bool)?
    lock.lock()
    guard callbackGen == self.generation else {
      lock.unlock()
      return
    }
    lastPlayed = PlayedCursor(speech: id, seq: seq)
    if let idx = entries.firstIndex(where: { $0.id == id }) {
      entries[idx].scheduled = max(0, entries[idx].scheduled - 1)
    }
    notify = retireHeadLocked()
    lock.unlock()
    if let n = notify {
      onPlayingChanged?(n.0, n.1)
    }
  }

  /// Mark synthesis complete for `id`. When `ok == true` and buffers are still playing,
  /// the utterance remains active until its last `.dataPlayedBack` callback fires.
  public func finish(id: String, ok: Bool) {
    var notify: (String?, Bool)?
    lock.lock()
    if let idx = entries.firstIndex(where: { $0.id == id }) {
      entries[idx].finished = true
      if !ok {
        entries[idx].scheduled = 0
      }
    }
    notify = retireHeadLocked()
    lock.unlock()
    if let n = notify {
      onPlayingChanged?(n.0, n.1)
    }
  }

  /// Immediately discard all queued utterances (barge-in `Flush`).
  /// Preserves `lastPlayed` so the next `talk_audio` still reports what was actually heard.
  public func flush() {
    var notify: (String?, Bool)?
    lock.lock()
    generation &+= 1
    let hadActive = currentPlayingId != nil || !entries.isEmpty
    entries.removeAll()
    currentPlayingId = nil
    if hadActive {
      notify = (nil, true)
    }
    lock.unlock()
    if let n = notify {
      onPlayingChanged?(n.0, n.1)
    }
  }

  /// Reset everything at call teardown.
  public func reset() {
    lock.lock()
    generation &+= 1
    entries.removeAll()
    currentPlayingId = nil
    lastPlayed = nil
    lock.unlock()
  }

  /// Latest `(playedSpeech, playedSeq)` finished playing on the speaker.
  public func playedCursor() -> PlayedCursor? {
    lock.lock()
    let c = lastPlayed
    lock.unlock()
    return c
  }

  /// Current utterance at the head of the playback queue (for tests / diagnostics).
  public func activeUtterance() -> String? {
    lock.lock()
    let cur = currentPlayingId
    lock.unlock()
    return cur
  }

  /// Number of utterances currently tracked in FIFO order (for tests).
  public func queuedCount() -> Int {
    lock.lock()
    let n = entries.count
    lock.unlock()
    return n
  }

  private func retireHeadLocked() -> (String?, Bool)? {
    while let head = entries.first, head.finished && head.scheduled == 0 {
      entries.removeFirst()
    }
    let nextId = entries.first?.id
    if nextId != currentPlayingId {
      currentPlayingId = nextId
      return (nextId, false)
    }
    return nil
  }
}
