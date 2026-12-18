import Foundation

// Standalone Swift unit test for `RemoteCommandTargets` (248 Brief me headset commands).
// Executed on macOS via:
//   swiftc crates/tauri-plugin-call/ios/Sources/RemoteCommandTargets.swift \
//          crates/tauri-plugin-call/ios/Tests/RemoteCommandTargetsTests.swift \
//          -o /tmp/remote_command_tests && /tmp/remote_command_tests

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

/// Stands in for `MPRemoteCommand`: counts live targets and where they were touched.
private final class FakeCommand {
  var targets = 0
  var enabled = false
  var offMain = 0
  var fire: [() -> Void] = []
}

private func drainMain() {
  RunLoop.main.run(until: Date().addingTimeInterval(0.2))
}

private func registrar() -> RemoteCommandTargets<FakeCommand> {
  RemoteCommandTargets<FakeCommand>(
    add: { command, fire in
      if !Thread.isMainThread { command.offMain += 1 }
      command.targets += 1
      command.enabled = true
      command.fire.append(fire)
      return command.targets
    },
    remove: { command, _ in
      if !Thread.isMainThread { command.offMain += 1 }
      command.targets -= 1
      command.enabled = command.targets > 0
      command.fire.removeLast()
    }
  )
}

/// CallKit's delegate queue starts and stops the targets; every add/remove lands on the main thread.
private func testRegistersAndRemovesOnTheMainThread() {
  let reg = registrar()
  let play = FakeCommand()
  let next = FakeCommand()
  let callkit = DispatchQueue(label: "callkit")
  var fired: [String] = []
  callkit.sync {
    reg.start { [(play, { fired.append("play") }), (next, { fired.append("next") })] }
  }
  drainMain()
  check(play.targets == 1 && play.enabled && next.targets == 1, "both commands registered once")
  check(play.offMain == 0 && next.offMain == 0, "added on the main thread")
  play.fire.first?()
  next.fire.first?()
  check(fired == ["play", "next"], "each target fires its own command")

  callkit.sync { reg.stop() }
  drainMain()
  check(play.targets == 0 && !play.enabled && next.targets == 0, "stop removes every target")
  check(play.offMain == 0 && next.offMain == 0, "removed on the main thread")
}

/// A call that starts and ends quickly (start, stop, start, stop from different threads) leaves no
/// target behind: the main queue runs them in call order.
private func testStartStopFromAnyThreadKeepsCallOrder() {
  let reg = registrar()
  let toggle = FakeCommand()
  let first = DispatchQueue(label: "first")
  let second = DispatchQueue(label: "second")
  first.sync { reg.start { [(toggle, {})] } }
  second.sync { reg.stop() }
  first.sync { reg.start { [(toggle, {})] } }
  drainMain()
  check(toggle.targets == 1, "the second start's target is the only one (got \(toggle.targets))")
  reg.start { [(toggle, {})] }
  drainMain()
  check(toggle.targets == 1, "a restart replaces, never stacks (got \(toggle.targets))")
  second.sync { reg.stop() }
  drainMain()
  check(toggle.targets == 0 && !toggle.enabled, "the last stop leaves nothing registered")
}

@main
struct RemoteCommandTargetsTestsRunner {
  static func main() {
    testRegistersAndRemovesOnTheMainThread()
    testStartStopFromAnyThreadKeepsCallOrder()
    print("Swift RemoteCommandTargetsTests: \(passed) checks passed, \(failed) failed")
    exit(failed == 0 ? 0 : 1)
  }
}
