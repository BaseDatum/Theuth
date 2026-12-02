import AppKit
import CompanionCore
import TheuthKit

/// 153 §16 row 24 (render half): `--probe-anyapp <refused|landed|notlanded>` — scripted `AXSnapshot`s through the
/// real `AnyAppSession`, the waveform pill / failure card rendered not key, quit.
@MainActor
enum AnyAppProbe {
    static let dir = AnyAppController.dir
    static let log = dir.appendingPathComponent("probe.log")

    static func run(kind: String, store: Store, controller c: PointController) {
        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        try? FileManager.default.removeItem(at: log)
        c.anyApp.dryRun = true
        let mail = AppProfile(id: "com.apple.mail", name: "Mail")
        let terminal = AppProfile(id: "com.apple.Terminal", name: "Terminal", terminal: true)
        let mouse = NSEvent.mouseLocation
        var panel: NSWindow?
        switch kind {
        case "refused":
            let s = AnyAppSession(snapshot: AXSnapshot(role: "AXButton", appBundleId: mail.id), profile: mail)
            guard case .refused(let hint) = s.entry else { return bad(kind) }
            PillController.shared.show(PillContent(mode: .dictation, label: mail.name, error: hint, recording: false))
            write("refused: \(hint) verdict=\(s.verdict) pillAnchor=\(PillController.shared.anchorFrame)")
        case "landed":
            var s = AnyAppSession(snapshot: AXSnapshot(role: "AXTextArea", isEditable: true, hasValue: true, appBundleId: mail.id), profile: mail)
            s.record(utterance: 0, text: "Hi Dana, the deploy is done.", method: .direct, verified: true)
            PillController.shared.show(PillContent(mode: .dictation, label: s.label, finals: "Hi Dana, the deploy is done.",
                                                   partial: "the rollback plan is in the", recording: true))
            PillController.shared.feed(level: 0.6)
            write("landed: method=\(s.method) returnAllowed=\(s.returnAllowed) done=“\(s.doneCopy)” pillAnchor=\(PillController.shared.anchorFrame)")
        case "notlanded":
            let s = AnyAppSession(snapshot: AXSnapshot(role: "AXGroup", appBundleId: terminal.id), profile: terminal)
            let m = c.anyApp.card.model
            m.title = "Couldn't type into \(s.profile.name) · paste not landed"
            m.text = "git rebase -i HEAD~3 then force push with lease"
            m.note = "checked at 150 · 350 · 1000 ms — field unchanged · clipboard restored"
            c.anyApp.card.show(near: mouse, key: false)
            panel = c.anyApp.card.panel
            write("notlanded: verdict=\(s.verdict) method=\(s.method) outcome=\(PasteVerifier.verify(text: m.text, before: FieldRead(value: "$ "), reads: [FieldRead(value: "$ "), FieldRead(value: "$ "), FieldRead(value: "$ ")]))")
        default:
            return bad(kind)
        }
        Task {
            try? await Task.sleep(for: .milliseconds(700))
            if let panel {
                let png = dir.appendingPathComponent("153-anyapp-\(kind).png")
                let shot = Process()
                shot.executableURL = URL(fileURLWithPath: "/usr/sbin/screencapture")
                shot.arguments = ["-x", "-o", "-l", "\(panel.windowNumber)", png.path]
                try? shot.run()
                shot.waitUntilExit()
                let size = (try? FileManager.default.attributesOfItem(atPath: png.path)[.size] as? Int) ?? 0
                write("probe \(kind): frame=\(panel.frame) visible=\(panel.isVisible) png=\(png.path) bytes=\(size)")
            }
            try? await Task.sleep(for: .milliseconds(300))
            NSApp.terminate(nil)
        }
    }

    private static func bad(_ kind: String) {
        write("probe: unknown kind \(kind)")
        NSApp.terminate(nil)
    }

    static func write(_ s: String) {
        Log.write(s)
        let line = "[companion \(Date()) pid \(getpid())] \(s)\n"
        if let h = try? FileHandle(forWritingTo: log) { h.seekToEndOfFile(); h.write(Data(line.utf8)); try? h.close() }
        else { try? Data(line.utf8).write(to: log) }
    }
}
