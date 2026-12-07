import AppKit
import CompanionCore
import SwiftUI

/// 149n — fully native: system semantic colours only. The web palette (bone/soot, gold, faience, malachite, carnelian,
/// sand) is gone; see docs/design/149-as-built-native-look.md for the mapping. Backgrounds are materials, never fills.
extension Color {
    static let tertiary = Color(nsColor: .tertiaryLabelColor)
    static let separator = Color(nsColor: .separatorColor)
    /// Status (shared with the Windows companion): needs you / waiting on the user = accent · running = no colour (secondary +
    /// ProgressView) · done = green · failed / stop = red · paused / blocked, waiting on something else = orange · remote / unknown =
    /// hollow tertiary circle.
    static let failed = Color(nsColor: .systemRed)
    static let done = Color(nsColor: .systemGreen)
    static let paused = Color(nsColor: .systemOrange)
}

/// Waveform pill colour tokens (theuth bone / soot / Egyptian blue).
enum PillPalette {
    static let fillLight = Color(red: 0xf3 / 255.0, green: 0xea / 255.0, blue: 0xdf / 255.0) // #f3eadf bone
    static let fillDark = Color(red: 0x1c / 255.0, green: 0x19 / 255.0, blue: 0x15 / 255.0)  // #1c1915 soot
    static let lineLight = Color(red: 0x1a / 255.0, green: 0x16 / 255.0, blue: 0x12 / 255.0) // #1a1612 soot
    static let lineDark = Color(red: 0xe8 / 255.0, green: 0xdc / 255.0, blue: 0xc8 / 255.0)  // #e8dcc8 bone
    static let glowLight = Color(red: 0x1d / 255.0, green: 0x5f / 255.0, blue: 0x82 / 255.0).opacity(0.35) // #1d5f82 @0.35
    static let glowDark = Color(red: 0x52 / 255.0, green: 0xa2 / 255.0, blue: 0xcc / 255.0).opacity(0.45)  // #52a2cc @0.45

    static func fill(isDark: Bool) -> Color { isDark ? fillDark : fillLight }
    static func line(isDark: Bool) -> Color { isDark ? lineDark : lineLight }
    static func glow(isDark: Bool) -> Color { isDark ? glowDark : glowLight }
}

/// stderr, always `~/.theuth/logs/companion.log` (append; rotated to `.1` past `rotateBytes` — 149f: the voice-key report had
/// no companion log to read), plus `/tmp/130-w1-probe.log` during `--probe` and `/tmp/130-w6-probe.log` during a W6 probe
/// (`open` gives the app no stdout).
enum Log {
    static let file = URL(fileURLWithPath: "/tmp/130-w1-probe.log")
    static let w6File = URL(fileURLWithPath: "/tmp/130-w6-probe.log")
    static let permanent = FileManager.default.homeDirectoryForCurrentUser.appending(path: ".theuth/logs/companion.log")
    static let rotateBytes: UInt64 = 5 * 1024 * 1024
    private static let f: DateFormatter = { let f = DateFormatter(); f.dateFormat = "yyyy-MM-dd HH:mm:ss.SSS"; return f }()
    private static let lock = NSLock()

    static func write(_ s: String) {
        let line = "[companion \(f.string(from: Date())) pid \(getpid())] \(s)\n"
        FileHandle.standardError.write(Data(line.utf8))
        lock.lock(); defer { lock.unlock() }
        append(line, to: permanent, rotate: true)
        if Flags.probe != nil { append(line, to: file, rotate: false) } else if Flags.w6Probe { append(line, to: w6File, rotate: false) }
    }

    private static func append(_ line: String, to file: URL, rotate: Bool) {
        if let h = try? FileHandle(forWritingTo: file) {
            let end = h.seekToEndOfFile()
            if rotate, end >= rotateBytes {
                try? h.close()
                let old = file.appendingPathExtension("1")
                try? FileManager.default.removeItem(at: old)
                try? FileManager.default.moveItem(at: file, to: old)
                return append(line, to: file, rotate: false)
            }
            h.write(Data(line.utf8)); try? h.close()
        } else {
            try? FileManager.default.createDirectory(at: file.deletingLastPathComponent(), withIntermediateDirectories: true)
            try? Data(line.utf8).write(to: file)
        }
    }
}

/// Command-line switches. `--probe N`: connect, log counts, show the surfaces for N s, quit; never activates,
/// never answers. `--shareable`: `sharingType = .readOnly` so `screencapture` can see the panels (spike SA).
/// W6: `--probe-settings <tab>` shows Settings on that tab (not key) for 3 s and quits 0; `--probe-legend` the
/// keyboard-shortcuts legend likewise. Both log to `/tmp/130-w6-probe.log` (the screenshot is the shell's job).
enum Flags {
    static let args = CommandLine.arguments
    static let shareable = args.contains("--shareable")
    static let probe: TimeInterval? = {
        guard let i = args.firstIndex(of: "--probe"), i + 1 < args.count else { return nil }
        return TimeInterval(args[i + 1])
    }()
    static let probeSettings: String? = {
        guard let i = args.firstIndex(of: "--probe-settings"), i + 1 < args.count else { return nil }
        return args[i + 1]
    }()
    static let probeLegend = args.contains("--probe-legend")
    static var w6Probe: Bool { probeSettings != nil || probeLegend }
}

/// UserDefaults-backed settings for this wave (D12 window is W2).
enum Settings {
    static var undoDelay: TimeInterval {
        let v = UserDefaults.standard.object(forKey: "undoDelay") as? Double ?? 3
        return min(5, max(0, v))
    }
    /// The effective dock edge: the live Settings value (a probe's `--dock` wins), `top` degrading to the default in 130's one-strip mode.
    @MainActor static var railDock: RailDock {
        let v = SettingsModel.shared.value
        return RailGeometry.effectiveDock(Flags.probeDock ?? v.railDock, separatePills: v.railPills)
    }
    /// The collapsed shape: the live Settings value (a probe's `--collapsed-shape` wins); the one-strip mode always has a sliver (`RailGeometry.effectiveShape`).
    @MainActor static var railShape: RailCollapsedShape {
        let v = SettingsModel.shared.value
        return RailGeometry.effectiveShape(Flags.probeShape ?? v.railCollapsedShape, separatePills: v.railPills)
    }
}

// MARK: 149n — the visual language, native

/// System text styles only (Dynamic Type sizes on macOS: title2 17 · title3 15 · body 13 · callout 12 · caption 10).
enum Type {
    static let headline = Font.title2.weight(.semibold)
    static let question = Font.title3.weight(.semibold)
    static let body = Font.body
    static let meta = Font.callout
    static let caps = Font.caption.weight(.medium)
    /// Key caps, counts, ids.
    static let mono = Font.caption.monospaced()
    /// Standard macOS radii: panels/cards 12, option rows 10, buttons 6, key caps 4. Rail pills are capsules.
    static let cardRadius: CGFloat = 12
    static let optionRadius: CGFloat = 10
    static let buttonRadius: CGFloat = 6
    static let capRadius: CGFloat = 4
}

/// 149 W1 probes (§10): `--probe-rail N` · `--probe-agents N` · `--probe-panel <finished|ask|approval|review|empty>`;
/// every one `--shareable`, seeded fixtures in place of the engine, never acting; log `/tmp/149-W1-<probe>.log`.
extension Flags {
    static let probeRail: TimeInterval? = {
        guard let i = args.firstIndex(of: "--probe-rail"), i + 1 < args.count else { return nil }
        return TimeInterval(args[i + 1])
    }()
    static let probeAgents: TimeInterval? = {
        guard let i = args.firstIndex(of: "--probe-agents"), i + 1 < args.count else { return nil }
        return TimeInterval(args[i + 1])
    }()
    static let probePanel: String? = {
        guard let i = args.firstIndex(of: "--probe-panel"), i + 1 < args.count else { return nil }
        return args[i + 1]
    }()
    static var w1Probe: Bool { probeRail != nil || probeAgents != nil || probePanel != nil }
    /// `--probe-rail` only: `--dock left|right|top`, `--collapsed-shape sliver|dot`, `--rail-phase expanded|collapsed`
    /// override the Settings and hold one phase for the whole probe (screenshots).
    static let probeDock: RailDock? = probeRail == nil ? nil : value(after: "--dock").flatMap(RailDock.init(rawValue:))
    static let probeShape: RailCollapsedShape? = probeRail == nil ? nil : value(after: "--collapsed-shape").flatMap(RailCollapsedShape.init(rawValue:))
    static let probeRailPhase: String? = probeRail == nil ? nil : value(after: "--rail-phase")
    /// `--backdrop light|dark`: a plain page behind the rail (and that appearance) so a screenshot never captures the user's screen.
    static let probeBackdrop: String? = probeRail == nil ? nil : value(after: "--backdrop")
    private static func value(after flag: String) -> String? {
        guard let i = args.firstIndex(of: flag), i + 1 < args.count else { return nil }
        return args[i + 1]
    }
    static var w1ProbeName: String? { probeRail != nil ? "rail" : probeAgents != nil ? "agents" : probePanel != nil ? "panel" : nil }
}

/// stderr plus `/tmp/149-W1-<probe>.log` during a W1 probe.
enum W1Log {
    static func write(_ s: String) {
        Log.write(s)
        guard let name = Flags.w1ProbeName else { return }
        let file = URL(fileURLWithPath: "/tmp/149-W1-\(name).log")
        let line = "[companion \(Date()) pid \(getpid())] \(s)\n"
        if let h = try? FileHandle(forWritingTo: file) { h.seekToEndOfFile(); h.write(Data(line.utf8)); try? h.close() }
        else { try? Data(line.utf8).write(to: file) }
    }
}
