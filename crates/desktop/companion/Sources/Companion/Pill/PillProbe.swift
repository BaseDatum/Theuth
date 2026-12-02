import AppKit
import CompanionCore
import SwiftUI

extension Flags {
    /// Headless visual + live probe for the bottom-centre waveform pill (`PillProbe`).
    static let probePill = args.contains("--probe-pill")
}

/// `--probe-pill`: cycles through each pill mode (dictation, agent, point), error, and typing state
/// on screen for ~1.5 s each, logs `pill shown mode=… frame=…` lines to companion.log, renders light
/// and dark PNG snapshots of each state via `ImageRenderer` into `/tmp/theuth-pill-probe/<state>.png`
/// (`<state>-light.png` and `<state>-dark.png`), and exits 0.
@MainActor
enum PillProbe {
    static let outputDir = URL(fileURLWithPath: "/tmp/theuth-pill-probe", isDirectory: true)

    struct Sample {
        let name: String
        let content: PillContent
        let typing: Bool
        let typingText: String
        let features: AudioFeatures
    }

    static let samples: [Sample] = [
        Sample(
            name: "dictation",
            content: PillContent(
                mode: .dictation,
                label: "Dictating into Notes",
                finals: "Let's ship the bottom waveform pill",
                partial: "today before lunch",
                status: "listening…",
                recording: true
            ),
            typing: false,
            typingText: "",
            features: AudioFeatures(level: 0.72, low: 0.45, mid: 0.75, high: 0.35, transient: 0.55, brightness: 0.42)
        ),
        Sample(
            name: "agent",
            content: PillContent(
                mode: .agent,
                label: "theuth",
                finals: "Check why the build failed on",
                partial: "companion core tests",
                status: "listening…",
                recording: true
            ),
            typing: false,
            typingText: "",
            features: AudioFeatures(level: 0.85, low: 0.50, mid: 0.82, high: 0.48, transient: 0.65, brightness: 0.50)
        ),
        Sample(
            name: "point",
            content: PillContent(
                mode: .point,
                label: "Point & ask",
                finals: "What does this chart mean?",
                partial: "",
                status: "sending…",
                recording: false
            ),
            typing: false,
            typingText: "",
            features: .zero
        ),
        Sample(
            name: "error",
            content: PillContent(
                mode: .dictation,
                label: "Dictating",
                error: "Microphone access denied — enable it in System Settings › Privacy › Microphone",
                recording: false
            ),
            typing: false,
            typingText: "",
            features: .zero
        ),
        Sample(
            name: "typing",
            content: PillContent(
                mode: .agent,
                label: "theuth",
                status: nil,
                recording: false
            ),
            typing: true,
            typingText: "Summarize today's commits",
            features: .zero
        ),
    ]

    /// Render light and dark PNG snapshots for every sample state via SwiftUI `ImageRenderer`.
    /// Returns the written file URLs.
    @discardableResult
    static func renderSnapshots(to directory: URL = outputDir) -> [URL] {
        try? FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        var written: [URL] = []

        for sample in samples {
            let displacements = syntheticDisplacements(for: sample)
            for (schemeName, scheme) in [("light", ColorScheme.light), ("dark", ColorScheme.dark)] {
                let state = PillState()
                state.content = sample.content
                state.features = sample.features
                state.isTyping = sample.typing
                state.typingText = sample.typingText
                state.typingPlaceholder = "Ask theuth…"

                let view = PillView(state: state, staticDisplacements: displacements)
                    .environment(\.colorScheme, scheme)

                let renderer = ImageRenderer(content: view)
                renderer.scale = 2.0
                guard let cgImage = renderer.cgImage else {
                    Log.write("probe-pill: ImageRenderer failed for \(sample.name)-\(schemeName)")
                    continue
                }
                let rep = NSBitmapImageRep(cgImage: cgImage)
                guard let png = rep.representation(using: .png, properties: [:]) else {
                    Log.write("probe-pill: PNG encode failed for \(sample.name)-\(schemeName)")
                    continue
                }
                let url = directory.appendingPathComponent("\(sample.name)-\(schemeName).png")
                do {
                    try png.write(to: url)
                    written.append(url)
                    Log.write("probe-pill: wrote \(url.path) (\(cgImage.width)x\(cgImage.height) px)")
                } catch {
                    Log.write("probe-pill: write failed \(url.path): \(error)")
                }
            }
        }
        return written
    }

    /// Pre-run `WaveformEngine` deterministically so snapshots show a lively wave (or gentle idle swell).
    private static func syntheticDisplacements(for sample: Sample) -> [CGFloat] {
        let engine = WaveformEngine()
        for step in 0...75 {
            engine.update(
                features: sample.features,
                isRecording: sample.content.recording,
                time: Double(step) / 60.0
            )
        }
        return engine.displacements(
            pointCount: WaveConst.pointCount,
            maxDisplacement: max(0, WaveformPillView.pillHeight / 2 - 3)
        )
    }

    /// Run the full `--probe-pill` sequence (snapshots + on-screen 1.5 s per state) and exit 0.
    static func run() -> Never {
        Log.write("probe-pill: start (\(samples.count) states, 1.5 s each)")
        _ = renderSnapshots()

        let pill = PillController.shared
        let stepDuration: TimeInterval = 1.5

        for (index, sample) in samples.enumerated() {
            let delay = Double(index) * stepDuration
            DispatchQueue.main.asyncAfter(deadline: .now() + delay) {
                if sample.typing {
                    pill.show(sample.content)
                    pill.beginTyping(
                        placeholder: "Ask theuth…",
                        initial: sample.typingText,
                        onSubmit: { _ in },
                        onCancel: {}
                    )
                } else {
                    pill.show(sample.content)
                    if sample.features.level > 0 {
                        pill.feed(level: sample.features.level)
                    }
                }
                Log.write("pill shown mode=\(sample.name) frame=\(pill.anchorFrame)")
            }
        }

        let finishAt = Double(samples.count) * stepDuration
        DispatchQueue.main.asyncAfter(deadline: .now() + finishAt) {
            pill.dismiss()
        }
        DispatchQueue.main.asyncAfter(deadline: .now() + finishAt + 0.3) {
            Log.write("probe-pill: done — exiting 0")
            exit(0)
        }

        NSApplication.shared.run()
        exit(0)
    }
}
