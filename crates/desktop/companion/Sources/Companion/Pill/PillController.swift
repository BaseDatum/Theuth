// Design: companion waveform pill — LANE CONTRACT (owner ruling 2026-12-02).
// The Ask panel and every live-dictation HUD are replaced by ONE bottom-centre waveform pill,
// ported from Dialogue's WaveformPillView (180x28 capsule, single 56-point line, idle swell +
// right-to-left voice packets), recoloured to theuth: fill bone #f3eadf / soot #1c1915,
// line soot #1a1612 / bone #e8dcc8, glow Egyptian blue #1d5f82 / #52a2cc.
// Placement: centred on the screen under the mouse, origin.y = visibleFrame.minY + 60.
//
// Lane "pill-ui" implements everything in this file (keep these signatures exactly).
// Lane "pill-modes" only CALLS this API. Neither lane renames or removes a member.
import AppKit
import Combine
import CompanionCore
import QuartzCore

/// Which hotkey owns the pill right now. Exactly three exist (owner ruling).
enum PillMode: Equatable {
    case dictation   // ⌃⌥D — text inserted at the cursor, no agent
    case agent       // ⌃⇧Space — the theuth agent; it decides command vs answer
    case point       // ⌃S — point/draw on the screen, then the agent
}

/// Everything the pill renders. The caller owns the state; the pill only draws it.
struct PillContent: Equatable {
    var mode: PillMode
    /// Small capsule under the waveform, e.g. "Dictating into Notes", "theuth", "Point & ask".
    var label: String
    /// Committed transcript (primary colour).
    var finals: String = ""
    /// Open partial (tertiary colour).
    var partial: String = ""
    /// One short status, e.g. "listening…", "sending…", "polishing…", a mic/device hint.
    var status: String? = nil
    /// When set the pill shows the warning row instead of the waveform.
    var error: String? = nil
    /// false = idle swell; true = speech-reactive.
    var recording: Bool = true
}

/// Audio-thread-safe extraction box owned by `PillController`; runs off the main thread and
/// throttles publications to at most ~60 Hz.
private final class PillAudioPipeline: @unchecked Sendable {
    private let queue = DispatchQueue(label: "io.theuth.companion.pill.audio", qos: .userInteractive)
    private let extractor = AudioFeatureExtractor(sampleRate: 16_000)
    private var lastPublishedAt: CFAbsoluteTime = 0
    private var generation: UInt64 = 0
    private static let minPublishInterval: CFAbsoluteTime = 1.0 / 60.0

    func process(samples: [Float], sampleRate: Double, onFeatures: @escaping @Sendable (AudioFeatures, UInt64) -> Void) {
        queue.async { [weak self] in
            guard let self else { return }
            let features = self.extractor.extract(from: samples, sampleRate: sampleRate)
            let now = CFAbsoluteTimeGetCurrent()
            if now - self.lastPublishedAt >= Self.minPublishInterval {
                self.lastPublishedAt = now
                onFeatures(features, self.generation)
            }
        }
    }

    func reset() -> UInt64 {
        queue.sync {
            generation &+= 1
            extractor.reset()
            lastPublishedAt = 0
            return generation
        }
    }
}

@MainActor
final class PillController {
    static let shared = PillController()

    private let state = PillState()
    private lazy var panel: PillPanel = {
        let p = PillPanel(rootView: PillView(state: state))
        NotificationCenter.default.publisher(for: NSWindow.didResignKeyNotification, object: p)
            .sink { [weak self] _ in
                MainActor.assumeIsolated { self?.handleResignKey() }
            }
            .store(in: &subs)
        return p
    }()
    private let audio = PillAudioPipeline()
    private var audioGeneration: UInt64 = 0

    private var visible = false
    private var fadingOut = false
    private var dismissTimer: Timer?
    private var dismissGeneration: UInt64 = 0
    private var keyMonitor: Any?
    private var subs = Set<AnyCancellable>()

    /// Active typing callbacks (cleared when typing finishes or is superseded).
    private var pendingOnSubmit: ((String) -> Void)?
    private var pendingOnCancel: (() -> Void)?

    private init() {
        state.onTypingSubmit = { [weak self] text in self?.commitTyping(text) }
        state.onTypingCancel = { [weak self] in self?.cancelTyping(notify: true) }
    }

    /// Fade in (0.15 s) bottom-centre. Click-through unless typing. Last caller wins.
    func show(_ content: PillContent) {
        cancelPendingDismiss()
        if state.isTyping {
            endTypingState(restoreFocus: false)
        }

        let wasHidden = !visible || fadingOut
        if wasHidden {
            state.engine.reset()
            state.features = .zero
            audioGeneration = audio.reset()
            panel.targetScreen = PillPanel.screenUnderMouse()
        } else {
            // Re-centre on the screen currently under the mouse if the user moved screens.
            panel.targetScreen = PillPanel.screenUnderMouse()
        }

        state.content = content
        panel.allowsKey = false
        panel.ignoresMouseEvents = true
        panel.resizeAndCenter()

        if wasHidden {
            panel.alphaValue = 0
            panel.orderFrontRegardless()
            NSAnimationContext.runAnimationGroup { ctx in
                ctx.duration = 0.15
                ctx.timingFunction = CAMediaTimingFunction(name: .easeOut)
                panel.animator().alphaValue = 1
            }
        } else {
            panel.alphaValue = 1
            panel.orderFrontRegardless()
        }

        visible = true
        fadingOut = false
        scheduleRelayout()
        let modeName = (content.error?.isEmpty == false) ? "error" : "\(content.mode)"
        Log.write("pill shown mode=\(modeName) frame=\(panel.frame)")
    }

    /// Replace the rendered content (no fade).
    func update(_ content: PillContent) {
        guard state.content != content else { return }
        state.content = content
        if visible {
            scheduleRelayout()
        }
    }

    /// Raw mono float PCM from the recorder tap; the pill derives 6-channel AudioFeatures itself.
    /// Safe to call from the audio thread.
    nonisolated func feed(samples: UnsafeBufferPointer<Float>, sampleRate: Double) {
        guard !samples.isEmpty, sampleRate > 0 else { return }
        let copy = Array(samples)
        audio.process(samples: copy, sampleRate: sampleRate) { [weak self] features, gen in
            Task { @MainActor [weak self] in
                guard let self, self.visible, self.audioGeneration == gen else { return }
                self.state.features = features
            }
        }
    }

    /// Fallback when only a scalar level 0…1 is available (e.g. engine DictationLevel).
    func feed(level: Float) {
        state.features = AudioFeatures.fromLevel(level)
    }

    /// Typed agent input: the pill grows a text field and takes key focus.
    /// Return → onSubmit(text) (pill stays, shows "sending…"); Esc → onCancel (pill dismisses).
    func beginTyping(placeholder: String, initial: String = "",
                     onSubmit: @escaping (String) -> Void, onCancel: @escaping () -> Void) {
        cancelPendingDismiss()
        if state.isTyping {
            endTypingState(restoreFocus: false)
        }

        let wasHidden = !visible || fadingOut
        if wasHidden {
            state.engine.reset()
            state.features = .zero
            audioGeneration = audio.reset()
            panel.targetScreen = PillPanel.screenUnderMouse()
            state.content = PillContent(mode: .agent, label: "theuth", recording: false)
        } else {
            var c = state.content
            c.recording = false
            c.error = nil
            state.content = c
        }

        pendingOnSubmit = onSubmit
        pendingOnCancel = onCancel
        state.typingPlaceholder = placeholder.isEmpty ? "Ask theuth…" : placeholder
        state.typingText = initial
        state.isTyping = true
        state.focusToken &+= 1

        panel.allowsKey = true
        panel.ignoresMouseEvents = false
        panel.resizeAndCenter()

        if wasHidden {
            panel.alphaValue = 0
            panel.makeKeyAndOrderFront(nil)
            NSAnimationContext.runAnimationGroup { ctx in
                ctx.duration = 0.15
                ctx.timingFunction = CAMediaTimingFunction(name: .easeOut)
                panel.animator().alphaValue = 1
            }
        } else {
            panel.alphaValue = 1
            panel.makeKeyAndOrderFront(nil)
        }

        visible = true
        fadingOut = false
        installKeyMonitor()
        scheduleRelayout()
        Log.write("pill shown mode=typing frame=\(panel.frame)")
    }

    /// Fade out (0.15 s) after `after` seconds; a later show() cancels a pending dismiss.
    func dismiss(after: TimeInterval = 0) {
        dismissTimer?.invalidate()
        dismissTimer = nil

        if after > 0 {
            let gen = dismissGeneration
            dismissTimer = Timer.scheduledTimer(withTimeInterval: after, repeats: false) { [weak self] _ in
                Task { @MainActor [weak self] in
                    guard let self, self.dismissGeneration == gen else { return }
                    self.performDismiss()
                }
            }
        } else {
            performDismiss()
        }
    }

    /// Screen frame of the pill panel (for cards that sit above it, e.g. DictionarySuggestionCard).
    var anchorFrame: NSRect {
        if visible {
            return panel.frame
        }
        return PillPanel.centeredFrame(for: PillPanel.minSize, on: PillPanel.screenUnderMouse())
    }

    var isVisible: Bool { visible }

    // MARK: - Internal Helpers

    private func cancelPendingDismiss() {
        dismissTimer?.invalidate()
        dismissTimer = nil
        dismissGeneration &+= 1
    }

    private func performDismiss() {
        dismissTimer?.invalidate()
        dismissTimer = nil
        if state.isTyping {
            endTypingState(restoreFocus: false)
        }
        guard visible else { return }

        fadingOut = true
        let gen = dismissGeneration
        NSAnimationContext.runAnimationGroup({ ctx in
            ctx.duration = 0.15
            ctx.timingFunction = CAMediaTimingFunction(name: .easeIn)
            panel.animator().alphaValue = 0
        }, completionHandler: { [weak self] in
            Task { @MainActor [weak self] in
                guard let self, self.dismissGeneration == gen else { return }
                self.panel.orderOut(nil)
                self.visible = false
                self.fadingOut = false
                self.state.engine.reset()
                self.state.features = .zero
                self.audioGeneration = self.audio.reset()
            }
        })
    }

    private func commitTyping(_ text: String) {
        guard state.isTyping else { return }
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return }
        let onSubmit = pendingOnSubmit
        endTypingState(restoreFocus: false)
        var c = state.content
        c.status = "sending…"
        c.recording = false
        state.content = c
        scheduleRelayout()
        onSubmit?(trimmed)
    }

    private func cancelTyping(notify: Bool) {
        guard state.isTyping else { return }
        let onCancel = notify ? pendingOnCancel : nil
        endTypingState(restoreFocus: false)
        dismiss()
        onCancel?()
    }

    private func endTypingState(restoreFocus: Bool) {
        removeKeyMonitor()
        pendingOnSubmit = nil
        pendingOnCancel = nil
        state.isTyping = false
        state.typingText = ""
        panel.allowsKey = false
        panel.ignoresMouseEvents = true
        if panel.isKeyWindow {
            panel.resignKey()
        }
        _ = restoreFocus
    }

    private func handleResignKey() {
        // Only dismiss on resignKey when typing; passive HUD never takes key.
        guard state.isTyping else { return }
        cancelTyping(notify: true)
    }

    private func installKeyMonitor() {
        guard keyMonitor == nil else { return }
        keyMonitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { [weak self] event in
            let handled = MainActor.assumeIsolated { () -> Bool in
                guard let self, self.state.isTyping, self.panel.isKeyWindow else { return false }
                if event.keyCode == 53 { // Escape
                    self.cancelTyping(notify: true)
                    return true
                }
                return false
            }
            return handled ? nil : event
        }
    }

    private func removeKeyMonitor() {
        if let monitor = keyMonitor {
            NSEvent.removeMonitor(monitor)
            keyMonitor = nil
        }
    }

    private func scheduleRelayout() {
        DispatchQueue.main.async { [weak self] in
            guard let self, self.visible else { return }
            self.panel.resizeAndCenter()
        }
    }
}
