import Foundation

/// 248 Brief me: the headset / AirPods commands a call listens to (`MPRemoteCommand` in the app, a fake in
/// tests). `MPRemoteCommandCenter` is main-thread API while CallKit calls us on its delegate queue, so every
/// lookup, add and remove runs on `queue` (main in the app), in call order: a stop queued after a start
/// always removes what that start added, whatever thread each came from.
final class RemoteCommandTargets<Command: AnyObject> {
  typealias Add = (Command, @escaping () -> Void) -> Any
  typealias Remove = (Command, Any) -> Void

  private let queue: DispatchQueue
  private let add: Add
  private let remove: Remove
  /// Registered `(command, target)` pairs; only touched on `queue`.
  private var targets: [(Command, Any)] = []

  init(queue: DispatchQueue = .main, add: @escaping Add, remove: @escaping Remove) {
    self.queue = queue
    self.add = add
    self.remove = remove
  }

  /// Replace the registered targets with `commands()` (evaluated on `queue`): each command fires its closure.
  func start(_ commands: @escaping () -> [(Command, () -> Void)]) {
    queue.async { [self] in
      removeAll()
      targets = commands().map { command, fire in (command, add(command, fire)) }
    }
  }

  /// Remove every registered target.
  func stop() {
    queue.async { [self] in removeAll() }
  }

  private func removeAll() {
    for (command, target) in targets {
      remove(command, target)
    }
    targets.removeAll()
  }
}
