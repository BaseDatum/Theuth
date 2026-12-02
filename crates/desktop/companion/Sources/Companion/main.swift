import AppKit

// 189 F2: `--probe-markdown` renders off-screen and exits before any delegate, engine connection or hotkey exists.
if Flags.probeMarkdown {
    NSApplication.shared.setActivationPolicy(.prohibited)
    MainActor.assumeIsolated { MarkdownProbe.run() }
}
// 189: `--probe-markdown-stream` replays the live ask through the real answer card (ordered front, off every screen) and exits.
if Flags.probeMarkdownStream {
    NSApplication.shared.setActivationPolicy(.accessory)
    MainActor.assumeIsolated { MarkdownStreamProbe.run() }
}
// 192 P6: `--probe-pictures` (a stub `fence_snapshot`) and `--probe-thinking`, the same way.
if Flags.probePictures || Flags.probeThinking {
    NSApplication.shared.setActivationPolicy(.accessory)
    MainActor.assumeIsolated { Flags.probePictures ? PicturesProbe.runPictures() : PicturesProbe.runThinking() }
}
// Waveform pill probe (`Pill/PillProbe.swift`): renders snapshots + cycles pill states, then exits 0.
if Flags.probePill {
    NSApplication.shared.setActivationPolicy(.accessory)
    MainActor.assumeIsolated { PillProbe.run() }
}

// Revision 1: a second instance (an `open` while the login item runs) exits 0 at once. 149 W1: a probe (`--probe-*`) is a
// deliberate second instance for N seconds — it quits itself, takes no key, acts on nothing, and skips `Hotkeys.start`.
if !Flags.anyProbe, let id = Bundle.main.bundleIdentifier,
   NSRunningApplication.runningApplications(withBundleIdentifier: id).count > 1 {
    FileHandle.standardError.write(Data("[companion] another instance is running — exiting 0\n".utf8))
    exit(0)
}

let app = NSApplication.shared
app.setActivationPolicy(.accessory)
let delegate = MainActor.assumeIsolated { AppDelegate() }
app.delegate = delegate
app.run()
