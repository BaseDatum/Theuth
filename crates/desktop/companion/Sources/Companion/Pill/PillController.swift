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
import CompanionCore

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

@MainActor
final class PillController {
    static let shared = PillController()

    /// Fade in (0.15 s) bottom-centre. Click-through unless typing. Last caller wins.
    func show(_ content: PillContent) {}
    /// Replace the rendered content (no fade).
    func update(_ content: PillContent) {}
    /// Raw mono float PCM from the recorder tap; the pill derives 6-channel AudioFeatures itself.
    /// Safe to call from the audio thread.
    nonisolated func feed(samples: UnsafeBufferPointer<Float>, sampleRate: Double) {}
    /// Fallback when only a scalar level 0…1 is available (e.g. engine DictationLevel).
    func feed(level: Float) {}
    /// Typed agent input: the pill grows a text field and takes key focus.
    /// Return → onSubmit(text) (pill stays, shows "sending…"); Esc → onCancel (pill dismisses).
    func beginTyping(placeholder: String, initial: String = "",
                     onSubmit: @escaping (String) -> Void, onCancel: @escaping () -> Void) {}
    /// Fade out (0.15 s) after `after` seconds; a later show() cancels a pending dismiss.
    func dismiss(after: TimeInterval = 0) {}
    /// Screen frame of the pill panel (for cards that sit above it, e.g. DictionarySuggestionCard).
    var anchorFrame: NSRect { .zero }
    var isVisible: Bool { false }
}
