import AppKit
import Combine
import CompanionCore
import KeyboardShortcuts
import TheuthKit

extension KeyboardShortcuts.Name {
    /// Dictation (`KeyAction.dictateAnywhere`, ⌘D on macOS): pure dictation into the active app.
    static let dictateKey = Self("dictateKey")
    static let dictateEscapeHeld = Self("dictateEscapeHeld")
    /// Agent (`KeyAction.agent`, ⌃⇧Space on macOS): hold to speak, tap (<250 ms) to type in the pill.
    static let agentKey = Self("agentKey")
    static let agentEscapeHeld = Self("agentEscapeHeld")
    /// Point & ask (`KeyAction.voiceKey`, ⌃S on macOS): draw/point on screen, then unified agent turn.
    static let voiceKey = Self("voiceKey")
    static let pointEscapeHeld = Self("pointEscapeHeld")
    /// ⎋ between press and send only — enabled/disabled per gesture.
    static let pointEscape = Self("pointEscape", default: .init(.escape))
}

@MainActor private var pointAndSay: PointController?

extension AppDelegate {
    /// Installs the unified three-hotkey controller (Dictation ⌘D, Agent ⌃⇧Space, Point & ask ⌃S) and probes.
    func installPointAndSay() {
        let c = PointController(store: store)
        pointAndSay = c
        if let seconds = Flags.probePoint { PointProbe.run(seconds: seconds, store: store, controller: c) }
        if let kind = Flags.probeCommand { CommandProbe.run(kind: kind, card: false, store: store, controller: c) }
        if let kind = Flags.probeCard { CommandProbe.run(kind: kind, card: true, store: store, controller: c) }
        if let kind = Flags.probeAnyApp { AnyAppProbe.run(kind: kind, store: store, controller: c) }
        if let seconds = AskFlags.probe { AgentProbe.run(seconds: seconds, store: store, controller: c) }
        else if AskFlags.ask { c.openTypedAgent() }
    }

    func openTypedAgent() { pointAndSay?.openTypedAgent() }
}

extension Store {
    /// Every raw event (after `askObserve`): `Dictation*` for the controller's own session, the desk's reply, `Approval*`.
    func pointObserve(_ data: Data) { pointAndSay?.observe(data) }
    /// `Store.showAnswerCard` hands its reply state to the one shared `AnswerCard`.
    func pointShowCard(_ state: AnswerCardState) { pointAndSay?.showExternal(state) }
}

extension Flags {
    /// `--probe-point N`: spiral on every display, Stop sequence with synthetic tone + `screen_context`, quit after N s.
    static let probePoint: TimeInterval? = {
        guard let i = args.firstIndex(of: "--probe-point"), i + 1 < args.count else { return nil }
        return TimeInterval(args[i + 1])
    }()
    /// `--probe-command <heard|working|approval|done>` / `--probe-card <collapsed|expanded|failed>` → PNGs.
    static let probeCommand: String? = {
        guard let i = args.firstIndex(of: "--probe-command"), i + 1 < args.count else { return nil }
        return args[i + 1]
    }()
    static let probeCard: String? = {
        guard let i = args.firstIndex(of: "--probe-card"), i + 1 < args.count else { return nil }
        return args[i + 1]
    }()
    /// `--probe-anyapp <refused|landed|notlanded>` → PNGs under `/tmp/153-d2/` (render only).
    static let probeAnyApp: String? = {
        guard let i = args.firstIndex(of: "--probe-anyapp"), i + 1 < args.count else { return nil }
        return args[i + 1]
    }()
}

/// Captured user context at hotkey press (before any panel or pill can move focus).
struct CapturedContext {
    var line: String?
    var sample: PointerSample?
}

/// Unified driver for the three global hotkeys (owner ruling 2026-12-02):
/// 1. DICTATION `⌘D` (`.dictate`): hold/lock, pure dictation inserted at cursor via Direct AX / ClipboardLease.
/// 2. AGENT `⌃⇧Space` (`.agent`): hold (≥ 250 ms) to speak or tap (< 250 ms) to type in the pill; always sends
///    `AXTarget` context + optional screen context as `[command, N s]` / `[command]` to `theuth`'s desk.
/// 3. POINT `⌃S` (`.point`): existing draw/point-on-screen gesture (`OverlayWindows`, `PointerSampler`, `screen_context`),
///    routed through the exact same unified agent send and reply pipeline.
/// All live dictation/agent/point UI renders in `PillController.shared`; replies render in `AnswerCard`.
@MainActor
final class PointController {
    /// How long the final flush may take after `dictation_stop` before what we have is sent.
    static let finalTextMs: TimeInterval = 8
    nonisolated static let hintDismissSeconds: TimeInterval = 2

    private let store: Store
    private(set) var state = PointMachine.State.idle
    private var pressAt: UInt64 = 0
    /// Bumped on every gesture start: an in-flight stop/dictation that outlives its gesture drops its result.
    private(set) var gesture = 0
    private(set) var mode = PointMachine.Mode.point
    private var gestureKind = PointMachine.Gesture.holdLock
    private var cardWasUp = false
    private var followUp: Bool { cardWasUp && card.state.session != nil }

    let sampler = PointerSampler()
    let overlays = OverlayWindows()
    let card = AnswerCard()
    let anyApp: AnyAppController

    private var speaker: Speaker { store.speaker }
    private let recorder = VoiceRecorder()
    private(set) var dictation = AskDictation()
    private var router = AskRouter()
    private var displays: [OverlayDisplay] = []
    private var subs = Set<AnyCancellable>()
    private let watchdog = ReplyWatchdog()
    private var sendTask: Task<Void, Never>?
    private var pendingChunks: [[Int16]] = []
    private var stopWanted = false
    private var finalWaiter: CheckedContinuation<Void, Never>?
    private var doneTimer: Timer?
    private var wasSpeaking = false
    private var desk: String?
    private var currentReceiptId: String?
    private var meetingLive = false
    private var prewarmed = false
    private var approvalListen: Timer?

    /// Agent hotkey (`⌃⇧Space`) hold-vs-tap (< 250 ms) state machine & context captured at key-down.
    private var agentMachine = AskVoiceMachine()
    private var agentGate = VoiceKeyGate()
    private var agentTickTimer: Timer?
    private var agentMicOpen = false
    private var agentTyping = false
    private var capturedContext = CapturedContext()

    /// Current live pill state tracked for updates & probes.
    private var pillLabelText = "theuth"
    private(set) var lastHint = ""

    /// Probes: Stop sequence stops before `desk_open`.
    var dryRun = false
    /// Probes: artificial delay before `dictation_start`.
    var probeStartDelay: Duration = .zero
    private var gate = VoiceKeyGate()
    /// Bundle ID of the currently frontmost macOS app (`NSWorkspace`); used to yield `.dictateKey` while `theuth.app` is frontmost.
    private var frontmostBundleID: String?
    private var workspaceObservers: [NSObjectProtocol] = []
    /// Tracks whether `.dictateKey` is currently disabled in Carbon because `theuth.app` is frontmost.
    private var dictateHotkeyYielded = false

    init(store: Store) {
        self.store = store
        anyApp = AnyAppController(store: store)
        if !AskFlags.automated {
            frontmostBundleID = NSWorkspace.shared.frontmostApplication?.bundleIdentifier
            applyHotkey(SettingsModel.shared.value)
            SettingsModel.shared.$value.removeDuplicates().dropFirst().receive(on: RunLoop.main)
                .sink { [weak self] v in MainActor.assumeIsolated { self?.applyHotkey(v) } }
                .store(in: &subs)
            KeyboardShortcuts.onKeyDown(for: .dictateKey) { [weak self] in self?.keyDown(.dictate) }
            KeyboardShortcuts.onKeyUp(for: .dictateKey) { [weak self] in self?.keyUp(.dictate) }
            KeyboardShortcuts.onKeyDown(for: .agentKey) { [weak self] in self?.agentKeyDown() }
            KeyboardShortcuts.onKeyUp(for: .agentKey) { [weak self] in self?.agentKeyUp() }
            KeyboardShortcuts.onKeyDown(for: .voiceKey) { [weak self] in self?.keyDown(.point) }
            KeyboardShortcuts.onKeyUp(for: .voiceKey) { [weak self] in self?.keyUp(.point) }
            for name in [KeyboardShortcuts.Name.pointEscape, .pointEscapeHeld, .agentEscapeHeld, .dictateEscapeHeld] {
                KeyboardShortcuts.onKeyDown(for: name) { [weak self] in self?.handleEscape() }
            }
            escapeHotkeys(false)
            // Must run after `onKeyDown`/`onKeyUp` because those call `registerShortcutIfNeeded`.
            syncDictateHotkey(force: true)
            installWorkspaceObservers()
        }
        recorder.onChunk = { [weak self] c in self?.feed(c) }
        anyApp.onLabel = { [weak self] l in
            guard let self else { return }
            self.pillLabelText = l
            self.updatePill(status: l == "polishing…" ? "polishing…" : nil, recording: self.isLive)
        }
        anyApp.onHint = { [weak self] h in self?.showPillHint(h, mode: .dictation) }
        card.onEscape = { [weak self] in self?.cardEscape() }
        card.onOpen = { [weak self] in
            guard let self, let d = self.card.state.session ?? self.desk else { return }
            self.store.onOpenURL?(DeepLink.session(d))
        }
        card.onStop = { [weak self] in self?.speaker.stop() }
        card.onHide = { [weak self] in self?.store.askCardHidden() }
        card.model.onApprove = { [weak self] d in self?.resolveApproval(d, spoken: false) }
        card.model.onFollowUp = { [weak self] t in self?.typedFollowUp(t) }
        card.model.onExpandChanged = { [weak self] expanded in
            guard let self else { return }
            if expanded { self.doneTimer?.invalidate(); self.doneTimer = nil } else { self.armDoneIfReady() }
        }
        card.historySource = { [weak self] in self?.store.ask.receipts.entries ?? [] }
        speaker.$surface.removeDuplicates().receive(on: RunLoop.main)
            .sink { [weak self] s in MainActor.assumeIsolated { self?.speakingChanged(s == .agent) } }
            .store(in: &subs)
        store.$connection.removeDuplicates().receive(on: RunLoop.main)
            .sink { [weak self] s in MainActor.assumeIsolated { if s == .open { self?.refreshMeeting(); self?.catchUp(.reconnect) } } }
            .store(in: &subs)
    }

    // MARK: hotkeys

    /// Register the three global hotkeys (Dictation ⌘D, Agent ⌃⇧Space, Point & ask ⌃S) plus held-⎋ twins.
    /// Kept out of `Hotkeys.names` so Tauri's `⌃S` before `companion-alive` never wipes the user's binding.
    private func applyHotkey(_ v: CompanionSettings) {
        guard !AskFlags.automated else { return }
        var heldSeen: [KeyboardShortcuts.Shortcut] = []
        var dictateShortcutChanged = false
        let rows: [(KeyAction, Bool, KeyboardShortcuts.Name, KeyboardShortcuts.Name)] = [
            (.dictateAnywhere, AnyAppController.hotkeyEnabled, .dictateKey, .dictateEscapeHeld),
            (.agent, ModeKeySettings.agentKeyEnabled(Settings.defaults), .agentKey, .agentEscapeHeld),
            (.voiceKey, VoiceKeySettings.enabled, .voiceKey, .pointEscapeHeld),
        ]
        for (action, enabled, name, heldName) in rows {
            let chord = enabled ? v.keys.chord(for: action) : nil
            let want = chord.map(Hotkeys.shortcut)
            if KeyboardShortcuts.getShortcut(for: name) != want {
                KeyboardShortcuts.setShortcut(want, for: name)
                if name == .dictateKey { dictateShortcutChanged = true }
                PointLog.write("hotkey \(name.rawValue) \(want.map { "registered \($0)" } ?? "unregistered")")
            }
            var held = chord.flatMap { KeyTable.escapeDuringHold(of: $0, reserved: Hotkeys.reserved) }.map(Hotkeys.shortcut)
            if let h = held { if heldSeen.contains(h) { held = nil } else { heldSeen.append(h) } }
            guard KeyboardShortcuts.getShortcut(for: heldName) != held else { continue }
            KeyboardShortcuts.setShortcut(held, for: heldName)
            if !isLive && !agentMachine.isRecording { KeyboardShortcuts.disable(heldName) }
            PointLog.write("hotkey \(heldName.rawValue) \(held.map { "set \($0)" } ?? "cleared")")
        }
        // `setShortcut` unconditionally registers in Carbon; re-apply yield if `theuth.app` is frontmost.
        syncDictateHotkey(force: dictateShortcutChanged)
    }

    private func installWorkspaceObservers() {
        let nc = NSWorkspace.shared.notificationCenter
        workspaceObservers.append(nc.addObserver(
            forName: NSWorkspace.didActivateApplicationNotification, object: nil, queue: .main
        ) { [weak self] note in
            let id = (note.userInfo?[NSWorkspace.applicationUserInfoKey] as? NSRunningApplication)?.bundleIdentifier
                ?? NSWorkspace.shared.frontmostApplication?.bundleIdentifier
            MainActor.assumeIsolated { self?.frontmostAppChanged(id) }
        })
        workspaceObservers.append(nc.addObserver(
            forName: NSWorkspace.didDeactivateApplicationNotification, object: nil, queue: .main
        ) { [weak self] note in
            let deactivated = (note.userInfo?[NSWorkspace.applicationUserInfoKey] as? NSRunningApplication)?.bundleIdentifier
            guard MainApp.isTheuthApp(bundleId: deactivated) else { return }
            let current = NSWorkspace.shared.frontmostApplication?.bundleIdentifier
            guard !MainApp.isTheuthApp(bundleId: current) else { return }
            MainActor.assumeIsolated { self?.frontmostAppChanged(current) }
        })
    }

    private func frontmostAppChanged(_ bundleID: String?) {
        guard bundleID != frontmostBundleID else { return }
        frontmostBundleID = bundleID
        syncDictateHotkey()
    }

    /// Temporarily disable `.dictateKey` in Carbon while any theuth main-app build is frontmost so a shared dictation chord
    /// (e.g. `⌘D`) reaches the main app's chat composer untouched; re-enable as soon as another app activates.
    /// Never disables mid-gesture (so Carbon still delivers `keyUp` / unlock tap); `after(_:_:)` re-syncs on idle.
    private func syncDictateHotkey(force: Bool = false) {
        guard !AskFlags.automated else { return }
        let chord = AnyAppController.hotkeyEnabled ? SettingsModel.shared.value.keys.chord(for: .dictateAnywhere) : nil
        guard let chord else {
            dictateHotkeyYielded = false
            return
        }
        let shouldYield = !(isLive && mode == .dictate)
            && AnyAppSession.shouldYieldHotkey(frontmostBundleId: frontmostBundleID, companionChord: chord)
        let changed = shouldYield != dictateHotkeyYielded
        guard force || changed else { return }
        dictateHotkeyYielded = shouldYield
        if shouldYield {
            KeyboardShortcuts.disable(.dictateKey)
            if changed || force { PointLog.write("hotkey dictateKey yielded to \(frontmostBundleID ?? "nil")") }
        } else {
            KeyboardShortcuts.enable(.dictateKey)
            if changed { PointLog.write("hotkey dictateKey enabled (frontmost=\(frontmostBundleID ?? "nil"))") }
        }
    }

    private func escapeHotkeys(_ on: Bool) {
        guard !AskFlags.automated else { return }
        let names: [KeyboardShortcuts.Name] = [.pointEscape, .pointEscapeHeld, .agentEscapeHeld, .dictateEscapeHeld]
        for name in names { on ? KeyboardShortcuts.enable(name) : KeyboardShortcuts.disable(name) }
        PointLog.write("hotkey pointEscape \(on ? "registered" : "unregistered") \(names.compactMap(KeyboardShortcuts.getShortcut).map { "\($0)" }.joined(separator: " "))")
    }

    static func hotkeyChanged() { pointAndSay?.applyHotkey(SettingsModel.shared.value) }

    private func chordSymbol(_ m: PointMachine.Mode) -> String {
        let keys = SettingsModel.shared.value.keys
        switch m {
        case .dictate: return keys.chord(for: .dictateAnywhere)?.symbol ?? "⌘D"
        case .agent: return keys.chord(for: .agent)?.symbol ?? "⌃⇧Space"
        case .point: return keys.chord(for: .voiceKey)?.symbol ?? "⌃S"
        }
    }

    private func pillMode(for m: PointMachine.Mode) -> PillMode {
        switch m {
        case .dictate: return .dictation
        case .agent: return .agent
        case .point: return .point
        }
    }

    private func pillLabel(_ m: PointMachine.Mode) -> String {
        switch m {
        case .dictate: return anyApp.session?.label ?? "Dictating"
        case .agent: return "theuth"
        case .point: return "Point & ask"
        }
    }

    private func showPill(mode m: PillMode, label: String, finals: String = "", partial: String = "",
                          status: String? = "listening…", error: String? = nil, recording: Bool = true) {
        pillLabelText = label
        PillController.shared.show(PillContent(mode: m, label: label, finals: finals, partial: partial,
                                               status: status, error: error, recording: recording))
    }

    private func updatePill(status: String? = nil, error: String? = nil, recording: Bool = true) {
        PillController.shared.update(PillContent(mode: pillMode(for: mode), label: pillLabelText,
                                                 finals: dictation.finalText, partial: dictation.partialText,
                                                 status: status ?? dictation.deviceHint, error: error, recording: recording))
    }

    func showPillHint(_ text: String, mode m: PillMode? = nil, isError: Bool = false, after: TimeInterval = hintDismissSeconds) {
        lastHint = text
        let pm = m ?? pillMode(for: mode)
        PillController.shared.show(PillContent(mode: pm, label: pillLabelText,
                                               status: isError ? nil : text, error: isError ? text : nil, recording: false))
        PillController.shared.dismiss(after: after)
    }

    private func refreshMeeting() {
        Task { [weak self] in
            guard let self, let live = try? await self.store.client.meetingStatus().state.isLive else { return }
            self.meetingLive = live
        }
    }

    /// Capture frontmost app, window title, focused element role, selected text (never on secure fields) and pointer sample.
    private func captureContext() -> CapturedContext {
        let p = PointerSampler.flipped(NSEvent.mouseLocation)
        let sample = PointerSample(tMs: 0, x: Float(p.x), y: Float(p.y), pen: true)
        guard !AskFlags.automated, !dryRun else { return CapturedContext(line: nil, sample: sample) }
        let (target, snapshot, selection) = AXTarget.capture()
        let line = AnswerCardState.contextLine(snapshot: snapshot, appName: target?.app.localizedName, selection: selection)
        return CapturedContext(line: line, sample: sample)
    }

    // MARK: Agent hotkey (⌃⇧Space) — hold to speak, tap (< 250 ms) to type in the pill

    func agentKeyDown() {
        guard agentGate.press(now: PointClock.now()) else { return }
        if agentTyping {
            agentTyping = false
            PillController.shared.dismiss()
            return
        }
        guard !isLive, !agentMachine.isBusy else { return }
        mode = .agent
        capturedContext = captureContext()
        agentMachine.micOnKeyDown = ModeKeySettings.micOnKeyDown(Settings.defaults)
        let fx = agentMachine.handle(.keyDown(Date()))
        applyAgentEffects(fx)
        startAgentTick()
    }

    func agentKeyUp() {
        guard agentGate.release() else { return }
        let fx = agentMachine.handle(.keyUp(Date()))
        applyAgentEffects(fx)
        if !agentMachine.isBusy { stopAgentTick() }
    }

    private func startAgentTick() {
        agentTickTimer?.invalidate()
        agentTickTimer = Timer.scheduledTimer(withTimeInterval: 0.05, repeats: true) { [weak self] _ in
            Task { @MainActor in
                guard let self else { return }
                let fx = self.agentMachine.handle(.tick(Date()))
                self.applyAgentEffects(fx)
                if !self.agentMachine.isBusy { self.stopAgentTick() }
            }
        }
    }

    private func stopAgentTick() {
        agentTickTimer?.invalidate()
        agentTickTimer = nil
    }

    private func applyAgentEffects(_ effects: [AskVoiceMachine.Effect]) {
        for fx in effects {
            switch fx {
            case .openMic:
                agentMicOpen = true
                pendingChunks = []
                if !AskFlags.automated {
                    let g = gesture
                    Task { [weak self] in
                        guard let self, let why = await self.recorder.start(), g == self.gesture else { return }
                        self.agentMicOpen = false
                        _ = self.agentMachine.handle(.failed(why))
                        self.stopAgentTick()
                        self.showPillHint(Self.hint(for: why), mode: .agent, isError: true)
                    }
                }
            case .discardMic:
                agentMicOpen = false
                recorder.cancel()
                pendingChunks = []
            case .tap:
                stopAgentTick()
                openTypedAgent(context: capturedContext)
            case .startRecording:
                if meetingLive || store.meeting?.isLive == true {
                    agentMicOpen = false
                    recorder.cancel()
                    pendingChunks = []
                    _ = agentMachine.handle(.failed("talking"))
                    stopAgentTick()
                    showPillHint(Self.hint(for: "talking"), mode: .agent, isError: true)
                    return
                }
                gesture += 1
                mode = .agent
                pressAt = PointClock.now()
                endApprovalListen()
                cardWasUp = card.isVisible
                card.hide(returnKey: false)
                doneTimer?.invalidate(); doneTimer = nil
                speaker.stop()
                resetReply()
                showPill(mode: .agent, label: "theuth", status: "listening…", recording: true)
                escapeHotkeys(true)
                prewarm()
                let agoMs = agentMachine.pressedAt.map { UInt32(max(0, Date().timeIntervalSince($0) * 1000)) } ?? 0
                let opts = DictationOpts(surface: .companion, destination: .agentPrompt, app: nil, commands: [], pressAgoMs: agoMs)
                let opened = agentMicOpen
                agentMicOpen = false
                beginDictation(opts: opts, micAlreadyOpen: opened)
            case .stopDictation:
                stopAgentTick()
                let g = gesture
                let durationMs = PointClock.now() &- pressAt
                Task { await self.agentStopSequence(gesture: g, durationMs: durationMs, reason: "release") }
            case .setText(let t), .sendNow(let t):
                stopAgentTick()
                let g = gesture
                let durationMs = PointClock.now() &- pressAt
                Task { await self.agentFinishVoice(gesture: g, text: t, durationMs: durationMs, reason: "dictated") }
            case .fail(let why):
                stopAgentTick()
                escapeHotkeys(false)
                teardownGesture()
                showPillHint(Self.hint(for: why), mode: .agent, isError: why != "Nothing recognized")
                if followUp { card.show(near: NSEvent.mouseLocation, key: !AskFlags.automated) }
                cardWasUp = false
            }
        }
    }

    private func agentStopSequence(gesture g: Int, durationMs: UInt64, reason: String) async {
        recorder.stop()
        endDictation()
        escapeHotkeys(false)
        updatePill(status: "sending…", recording: false)
        let ctxSnapshot = capturedContext
        async let text = finalText()
        async let screen: ScreenContextReply? = {
            guard VoiceKeySettings.includeScreen, let sample = ctxSnapshot.sample else { return nil }
            return await self.screenContext(samples: [sample], durationMs: durationMs)
        }()
        let (t, screenReply) = await (text, screen)
        guard g == gesture else { return }
        _ = agentMachine.handle(.dictated(t, send: true))
        let note = t.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !note.isEmpty else {
            showPillHint("Nothing recognized", mode: .agent)
            if followUp { card.show(near: NSEvent.mouseLocation, key: !AskFlags.automated) }
            cardWasUp = false
            return
        }
        await sendAgentTurn(note: note, durationMs: durationMs, contextLine: ctxSnapshot.line,
                            screen: screenReply, point: false, reason: reason)
    }

    private func agentFinishVoice(gesture g: Int, text: String, durationMs: UInt64, reason: String) async {
        guard g == gesture else { return }
        escapeHotkeys(false)
        updatePill(status: "sending…", recording: false)
        let ctxSnapshot = capturedContext
        var screenReply: ScreenContextReply?
        if VoiceKeySettings.includeScreen, let sample = ctxSnapshot.sample {
            screenReply = await screenContext(samples: [sample], durationMs: durationMs)
        }
        guard g == gesture else { return }
        await sendAgentTurn(note: text, durationMs: durationMs, contextLine: ctxSnapshot.line,
                            screen: screenReply, point: false, reason: reason)
    }

    /// Open typed input in the waveform pill (tap `⌃⇧Space`, menu "Ask theuth…", Attention `⌘L`, rail actions pill, `--ask`).
    func openTypedAgent(context: CapturedContext? = nil) {
        let ctx = context ?? captureContext()
        capturedContext = ctx
        mode = .agent
        agentTyping = true
        speaker.stop()
        cardWasUp = card.isVisible
        showPill(mode: .agent, label: "theuth", status: nil, recording: false)
        PillController.shared.beginTyping(
            placeholder: "Ask or command theuth…",
            initial: "",
            onSubmit: { [weak self] text in
                self?.submitTypedAgent(text, context: ctx)
            },
            onCancel: { [weak self] in
                self?.agentTyping = false
                self?.cardWasUp = false
                PillController.shared.dismiss()
            }
        )
    }

    private func submitTypedAgent(_ text: String, context: CapturedContext) {
        agentTyping = false
        let note = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !note.isEmpty else {
            cardWasUp = false
            PillController.shared.dismiss()
            return
        }
        gesture += 1
        let g = gesture
        mode = .agent
        card.hide(returnKey: false)
        doneTimer?.invalidate(); doneTimer = nil
        speaker.stop()
        resetReply()
        PillController.shared.update(PillContent(mode: .agent, label: "theuth", finals: note, status: "sending…", recording: false))
        Task { [weak self] in
            guard let self else { return }
            var screenReply: ScreenContextReply?
            if VoiceKeySettings.includeScreen, let sample = context.sample, !self.dryRun, !AskFlags.automated {
                screenReply = await self.screenContext(samples: [sample], durationMs: 0)
            }
            guard g == self.gesture else { return }
            await self.sendAgentTurn(note: note, durationMs: nil, contextLine: context.line,
                                     screen: screenReply, point: false, reason: "typed")
        }
    }

    // MARK: PointMachine driver (Dictation ⌘D and Point & ask ⌃S)

    func keyDown(_ m: PointMachine.Mode = .point) {
        if m == .agent { agentKeyDown(); return }
        if m == .dictate, !isLive, !AskFlags.automated, !dryRun {
            let currentFront = NSWorkspace.shared.frontmostApplication?.bundleIdentifier
            if currentFront != frontmostBundleID {
                frontmostBundleID = currentFront
                syncDictateHotkey()
            }
            let chord = SettingsModel.shared.value.keys.chord(for: .dictateAnywhere)
            if AnyAppSession.shouldYieldHotkey(frontmostBundleId: currentFront, companionChord: chord) {
                PointLog.write("hotkey dictateKey pressed while \(currentFront ?? "nil") frontmost — yielding")
                return
            }
        }
        guard gate.press(now: PointClock.now()) else { return }
        if !isLive {
            mode = m
            gestureKind = ModeKeySettings.gesture(m, Settings.defaults)
        }
        send(.pressed)
    }

    func keyUp(_ m: PointMachine.Mode = .point) {
        if m == .agent { agentKeyUp(); return }
        guard gate.release() else { return PointLog.write("hotkey key-up without a key-down (ignored)") }
        send(.released)
    }

    private func handleEscape() {
        if agentMachine.isBusy {
            stopAgentTick()
            _ = agentMachine.handle(.failed("cancelled"))
            escapeHotkeys(false)
            teardownGesture()
            PillController.shared.dismiss()
            if followUp { card.show(near: NSEvent.mouseLocation, key: !AskFlags.automated) }
            cardWasUp = false
            return
        }
        send(.esc)
    }

    private var isLive: Bool {
        switch state {
        case .idle, .sending, .replying: return false
        default: return true
        }
    }

    func send(_ e: PointMachine.Event) {
        let now = PointClock.now()
        let refused: String? = (meetingLive || store.meeting?.isLive == true) ? "talking" : nil
        let (next, effects) = PointMachine.step(state, e, now: now, refused: refused, gesture: gestureKind)
        let prev = state
        state = next
        if prev != next || !effects.isEmpty { PointLog.write("point \(e) \(prev) → \(next) \(effects)") }
        publish()
        for fx in effects { run(fx, now: now) }
        after(prev, next)
    }

    private func publish() {
        store.point = state == .idle ? nil : PointSlice(state: state, samples: sampler.samples, text: dictation.liveText)
    }

    private func run(_ fx: PointMachine.Effect, now: UInt64) {
        switch fx {
        case .start:
            gesture += 1
            pressAt = now
            endApprovalListen()
            cardWasUp = card.isVisible
            card.hide(returnKey: false)
            doneTimer?.invalidate(); doneTimer = nil
            speaker.stop()
            resetReply()
            if mode == .dictate, !anyAppPress() { return }
            if mode == .point {
                capturedContext = captureContext()
                displays = PointerSampler.displays()
                let mouse = VoiceKeySettings.annotateMouse
                overlays.reveal(catchMouse: mouse)
                sampler.onTick = { [weak self] s, _ in self?.tick(s) }
                sampler.start(t0: now, penAlways: !mouse, displays: displays)
            }
            showPill(mode: pillMode(for: mode), label: pillLabel(mode), status: "listening…", recording: true)
            escapeHotkeys(true)
            prewarm()
            beginDictation(opts: mode == .dictate ? anyApp.opts(pressAgoMs: 0) : nil)
        case .showLock:
            updatePill(status: "locked · tap \(chordSymbol(mode)) to send", recording: true)
        case .relabel(let m):
            let was = mode
            mode = m
            if was == .dictate, m != .dictate { anyApp.abandon() }
            if m == .dictate, was != .dictate, !anyAppPress() { return }
            pillLabelText = pillLabel(m)
            updatePill(status: "listening…", recording: true)
            PointLog.write("point mode → \(m)")
        case .stop(let reason):
            let g = gesture
            Task { await self.stopSequence(gesture: g, reason: reason) }
        case .discard(let reason, let hint):
            if mode == .dictate { anyApp.abandon() }
            teardownGesture()
            if let hint { showPillHint(hint) } else { PillController.shared.dismiss() }
            if followUp { card.show(near: NSEvent.mouseLocation, key: !AskFlags.automated) }
            cardWasUp = false
            PointLog.write("point discarded: \(reason)")
        case .conceal:
            card.hide(returnKey: true)
            PillController.shared.dismiss()
            doneTimer?.invalidate(); doneTimer = nil
            endApprovalListen()
            stopSpeaking()
            resetReply()
        case .refuse(let reason):
            showPillHint(Self.hint(for: reason), isError: true)
            PointLog.write("point refused: \(reason)")
        }
    }

    private func after(_ prev: PointMachine.State, _ next: PointMachine.State) {
        switch next {
        case .armed(let t0): armTick(at: t0 + (gestureKind == .automatic ? PointMachine.tapToggleMs : PointMachine.holdMs))
        case .tap1(_, let released): armTick(at: released + PointMachine.doubleTapMs + 1)
        case .idle, .replying:
            switch prev {
            case .idle, .replying: break
            default: escapeHotkeys(false); refreshMeeting(); syncDictateHotkey()
            }
        default: break
        }
    }

    private func armTick(at: UInt64) {
        DispatchQueue.main.asyncAfter(deadline: DispatchTime(uptimeNanoseconds: at * 1_000_000)) { [weak self] in
            self?.send(.tick(now: at))
        }
    }

    static func hint(for reason: String) -> String {
        if reason.contains("talking") { return "Meeting running — use the island to ask" }
        if reason.contains("already dictating") { return "dictating elsewhere" }
        return reason
    }

    private func tick(_ s: PointerSample?) {
        if s != nil { overlays.draw(samples: sampler.samples, displays: displays) }
    }

    private func teardownGesture() {
        sampler.stop()
        overlays.conceal()
        recorder.cancel()
        if let id = dictation.id { enqueue { [store] in try await store.client.dictationStop(id: id) } }
        dictation = AskDictation()
        pendingChunks = []; stopWanted = false
        resumeFinal()
        publish()
    }

    // MARK: Stop sequences & unified Agent send pipeline

    private func stopSequence(gesture g: Int, reason: String) async {
        if mode == .dictate { return await dictateStop(gesture: g, reason: reason) }
        let samples = sampler.stop()
        let durationMs = PointClock.now() &- pressAt
        overlays.conceal()
        await Self.runLoopTurn()
        recorder.stop()
        endDictation()
        updatePill(status: "sending…", recording: false)
        let ctxSnapshot = capturedContext
        async let text = finalText()
        async let context = VoiceKeySettings.includeScreen ? screenContext(samples: samples, durationMs: durationMs) : nil
        let (t, ctx) = await (text, context)
        guard g == gesture, case .sending = state else { return }
        let note = t.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !note.isEmpty else { return finish(hint: "Nothing recognized") }
        await sendAgentTurn(note: note, durationMs: durationMs, contextLine: ctxSnapshot.line,
                            screen: ctx, point: true, reason: reason)
    }

    /// Unified send path for both Agent (`⌃⇧Space` spoken/typed) and Point & ask (`⌃S`):
    /// builds `[command, N s]` (spoken) or `[command]` (typed) + optional `[context …]` + optional `[screen …]` + PNGs,
    /// sends via `steer`/`send_input` to `theuth`'s desk, attaches a `CommandCard`, and shows `AnswerCard`.
    private func sendAgentTurn(note: String, durationMs: UInt64?, contextLine: String?,
                               screen: ScreenContextReply?, point: Bool, reason: String) async {
        if dryRun || AskFlags.automated {
            let msg = "probe — stopped before desk_open (would send \(note.count) chars, \(screen?.files.count ?? 0) files)"
            if case .sending = state { finish(hint: msg) } else { showPillHint(msg, mode: point ? .point : .agent) }
            return
        }
        let desk: String
        do { desk = try await store.resolveDesk() } catch {
            if case .sending = state { finish(hint: "\(error)") } else { showPillHint("\(error)", mode: point ? .point : .agent, isError: true) }
            return
        }
        self.desk = desk
        let body = AnswerCardState.composeMessage(text: note, durationMs: durationMs,
                                                  contextLine: contextLine, screenLines: screen?.lines ?? [])
        do { try await deliver(body, files: screen?.files ?? [], to: desk) } catch {
            if case .sending = state { finish(hint: "\(error)") } else { showPillHint("\(error)", mode: point ? .point : .agent, isError: true) }
            return
        }
        let rid = "agent:\(UUID().uuidString)"
        currentReceiptId = rid
        store.ask.receipts.add(CompanionCore.Receipt(id: rid, kind: .ask, at: Date(), who: "theuth", text: note, session: desk), now: Date())
        store.setReceiptCount(store.ask.receipts.count)
        PointLog.write("agent sent to desk \(desk) (\(note.count) chars, \(screen?.files.count ?? 0) files, point=\(point), reason=\(reason), follow-up=\(followUp))")
        if followUp { card.state.followUp(question: note) } else { card.state.begin(question: note, point: point) }
        cardWasUp = false
        card.state.session = desk
        card.state.status = "working…"
        PillController.shared.dismiss()
        card.show(near: NSEvent.mouseLocation, key: !AskFlags.automated)
        if case .sending = state { send(.panelDone) }
    }

    // MARK: Dictate anywhere (⌘D) — pure dictation, no agent, no rewrite

    private func anyAppPress() -> Bool {
        switch anyApp.press() {
        case .dictate:
            return true
        case .yield:
            Task { @MainActor in
                self.send(.cancel)
                self.syncDictateHotkey()
            }
            return false
        case .refused(let hint):
            Task { @MainActor in
                self.send(.cancel)
                self.showPillHint(hint, mode: .dictation, isError: true)
            }
            return false
        }
    }

    private func dictateStop(gesture g: Int, reason: String) async {
        let mouse = NSEvent.mouseLocation
        recorder.stop()
        endDictation()
        updatePill(status: "finishing…", recording: false)
        let text = await finalText()
        guard g == gesture, mode == .dictate, state != .idle else { return }
        let sendIt = dictation.send
        PointLog.write("anyapp stop (\(reason)): \(dictation.utterances.count) utterances, send it \(sendIt)")
        let hint = await anyApp.finish(text: text, sendIt: sendIt, mouse: mouse)
        guard g == gesture else { return }
        send(.cancel)
        if !hint.isEmpty { showPillHint(hint, mode: .dictation) } else { PillController.shared.dismiss() }
    }

    /// The desk's path: `steer` into a running turn, else `send_input`.
    private func deliver(_ body: String, files: [String], to desk: String) async throws {
        let running = store.sessions.first { $0.id == desk }?.running ?? false
        let clientId = UUID().uuidString
        store.claimFocus(.point, [desk])
        do {
            if running { _ = try await store.client.steer(session: desk, text: body, id: clientId, files: files, delivery: nil) }
            else { _ = try await store.client.sendInput(session: desk, text: body, files: files, delivery: nil, id: clientId) }
        } catch {
            if router.reply?.finished ?? true { store.claimFocus(.point, []) }
            throw error
        }
        router.sent(on: desk, question: body)
        armWatchdog()
        PointLog.write("delivered via \(running ? "steer" : "send_input")")
    }

    private func resetReply() {
        router = AskRouter()
        currentReceiptId = nil
        store.claimFocus(.point, [])
        armWatchdog()
    }

    /// Unified agent prefix helper (spoken when `durationMs != nil`, typed when `nil`).
    static func agentLine(_ text: String, durationMs: UInt64?) -> String {
        AnswerCardState.marker(durationMs: durationMs) + text
    }

    /// Typed follow-up inside the expanded AnswerCard: `[command] <text>` on the same desk session.
    private func typedFollowUp(_ text: String) {
        guard let desk = card.state.session else { return }
        let body = AnswerCardState.composeMessage(text: text, durationMs: nil)
        doneTimer?.invalidate(); doneTimer = nil
        Task {
            do { try await deliver(body, files: [], to: desk) } catch { card.state.status = "couldn't send — \(error)"; return }
            self.desk = desk
            card.state.followUp(question: text)
            card.state.status = "working…"
        }
    }

    private func finish(hint: String) {
        PointLog.write("point not sent: \(hint)")
        send(.cancel)
        showPillHint(hint)
        if followUp { card.show(near: NSEvent.mouseLocation, key: !AskFlags.automated) }
        cardWasUp = false
    }

    static func runLoopTurn() async {
        await withCheckedContinuation { c in DispatchQueue.main.async { c.resume() } }
    }

    func screenContext(samples: [PointerSample], durationMs: UInt64, color: String? = nil) async -> ScreenContextReply? {
        let req = ScreenContextReq(samples: samples, color: color ?? Self.accentHex, sinceMs: durationMs, accessibility: VoiceKeySettings.accessibility)
        do {
            let r = try await store.client.screenContext(req)
            PointLog.write("screen_context: \(r.lines.count) lines, \(r.files.count) files")
            return r
        } catch {
            PointLog.write("screen_context failed: \(error)")
            lastHint = "Screenshots off — sent without the screen"
            return nil
        }
    }

    // MARK: dictation session

    private func enqueue(_ op: @escaping () async throws -> Void) {
        let prev = sendTask
        sendTask = Task {
            await prev?.value
            do { try await op() } catch { PointLog.write("dictation call failed: \(error)") }
        }
    }

    private func prewarm() {
        guard !prewarmed else { return }
        prewarmed = true
        Task { [store] in
            do { try await store.client.dictationPrewarm() } catch { PointLog.write("dictation_prewarm failed: \(error)") }
        }
    }

    func beginDictation(opts: DictationOpts? = nil, micAlreadyOpen: Bool = false) {
        _ = dictation.handle(.start)
        if !micAlreadyOpen { pendingChunks = [] }
        stopWanted = false
        let g = gesture
        if !AskFlags.automated, !micAlreadyOpen {
            Task { [weak self] in
                guard let self, let why = await self.recorder.start(), g == self.gesture else { return }
                self.refuse(why)
            }
        }
        enqueue { [weak self, store] in
            do {
                if let d = self?.probeStartDelay, d > .zero { try? await Task.sleep(for: d) }
                let id = try await store.client.dictationStart(opts: opts)
                guard let self else { return }
                guard self.dictation.awaitsStart(from: g, current: self.gesture) else {
                    PointLog.write("dictation_start → \(id) landed after the gesture ended: dictation_stop")
                    return try await store.client.dictationStop(id: id)
                }
                _ = self.dictation.handle(.started(id: id))
                PointLog.write("dictation_start → \(id)")
                for c in self.pendingChunks { self.sendChunk(c, id: id) }
                self.pendingChunks = []
                if self.stopWanted { self.stopWanted = false; self.endDictation() }
            } catch {
                guard let self else { return }
                PointLog.write("dictation_start failed: \(error)")
                guard self.dictation.awaitsStart(from: g, current: self.gesture) else { return }
                _ = self.dictation.handle(.startFailed("\(error)"))
                self.refuse(self.dictation.error ?? "\(error)")
            }
        }
    }

    private func refuse(_ why: String) {
        PointLog.write("dictation refused: \(why)")
        resumeFinal()
        if agentMachine.isBusy {
            let fx = agentMachine.handle(.failed(why))
            applyAgentEffects(fx)
            return
        }
        switch state {
        case .armed, .holding, .tap1, .locked, .toggled: send(.cancel)
        default: endApprovalListen(); return
        }
        showPillHint(Self.hint(for: why), isError: true)
    }

    func feed(_ chunk: [Int16]) {
        if let id = dictation.id { sendChunk(chunk, id: id) }
        else if dictation.phase == .starting || agentMicOpen { pendingChunks.append(chunk) }
    }

    private func sendChunk(_ chunk: [Int16], id: String) {
        enqueue { [store] in try await store.client.dictationAudio(id: id, pcm16: chunk) }
    }

    func endDictation() {
        guard let id = dictation.id else { stopWanted = dictation.phase == .starting; return }
        _ = dictation.handle(.stop)
        enqueue { [store] in try await store.client.dictationStop(id: id) }
    }

    func finalText() async -> String {
        if dictation.isActive {
            await withCheckedContinuation { c in
                finalWaiter = c
                DispatchQueue.main.asyncAfter(deadline: .now() + Self.finalTextMs) { [weak self] in self?.resumeFinal() }
            }
        }
        return dictation.liveText
    }

    private func resumeFinal() {
        finalWaiter?.resume()
        finalWaiter = nil
    }

    // MARK: wire events

    struct Wire: Decodable {
        struct Reason: Decodable { let reason: String; let message: String? }
        let type: String
        let id: String?
        let session: String?
        let text: String?
        let stopReason: String?
        let message: String?
        let utterance: Int?
        let isFinal: Bool?
        let levels: [Float]?
        let reason: Reason?
        let name: String?
        let callId: String?
        let args: JSONValue?
        let arguments: JSONValue?
        let isError: Bool?
        let tool: String?
        let risk: String?
        let decision: String?
        let timedOut: Bool?
        let shaped: String?
        let command: EndCommand?
        let turnSeq: Int64?
        enum CodingKeys: String, CodingKey {
            case type, id, session, text, stopReason, message, utterance, isFinal = "final", levels, reason, name, callId, args, arguments, isError, tool, risk, decision, timedOut, shaped, command, turnSeq
        }
    }

    func observe(_ data: Data) {
        guard let w = try? TheuthJSON.decoder.decode(Wire.self, from: data) else { return }
        switch w.type {
        case "DictationText":
            guard let id = w.id else { return }
            let text = mode == .dictate ? (w.shaped ?? w.text ?? "") : (w.text ?? "")
            let i = w.utterance ?? 0, final = w.isFinal ?? false
            if dictation.handle(.text(id: id, utterance: i, text: text, final: final, command: w.command)) {
                if approvalListen != nil { if final { spokenApproval(w.text ?? "") }; return }
                updatePill(recording: true)
                publish()
                if mode == .dictate, final { anyApp.utterance(i, text: text, final: true) }
            }
        case "DictationLevel":
            guard let id = w.id else { return }
            if dictation.handle(.level(id: id, levels: w.levels ?? [])) || id == dictation.id {
                PillController.shared.feed(level: dictation.levels.max() ?? 0)
            }
        case "DictationFinished":
            guard let id = w.id, id == dictation.id else { return }
            _ = dictation.handle(.finished(id: id, error: w.reason?.reason == "error" ? (w.reason?.message ?? "dictation failed") : nil))
            if approvalListen != nil { return endApprovalListen() }
            updatePill(recording: false)
            resumeFinal()
            if mode == .dictate, dictation.send, isLive {
                let g = gesture; Task { await self.dictateStop(gesture: g, reason: "send it") }
            } else if mode == .agent, dictation.send, agentMachine.isRecording {
                let fx = agentMachine.handle(.dictated(dictation.liveText, send: true))
                applyAgentEffects(fx)
            }
        case "SpeechStarted", "SpeechAudio", "SpeechFinished": break
        case "TextDelta", "TurnStarted", "TurnFinished", "Error", "ToolCallPending", "ToolCallStarted", "ToolCallFinished", "ReasoningDelta":
            replyEvent(w)
        case "ReasoningDone":
            replyEvent(w, ms: ReasoningDoneWire.ms(data))
        case "Lagged":
            catchUp(.lagged)
        case "ApprovalRequested", "ApprovalResolved":
            approvalEvent(w, data: data)
        default:
            if ((try? MeetingEvent.decode(data)) ?? nil) != nil { refreshMeeting() }
        }
    }

    private func replyEvent(_ w: Wire, ms: UInt64 = 0) {
        guard let r = router.reply, !r.finished, let session = w.session, session == r.session else { return }
        defer { armWatchdog() }
        switch w.type {
        case "TextDelta":
            if router.observe(.textDelta(session: session, text: w.text ?? "")) { card.state.command?.observe(.textDelta(w.text ?? "")) }
            if router.reply?.deltas == 1 { PointLog.write("agent: first TextDelta from \(session.prefix(8))") }
        case "ReasoningDelta":
            router.observe(.reasoningDelta(session: session, text: w.text ?? ""))
            if router.reply?.reasoningDeltas == 1 { PointLog.write("agent: first ReasoningDelta from \(session.prefix(8))") }
        case "ReasoningDone":
            router.observe(.reasoningDone(session: session, ms: ms))
        case "TurnStarted":
            router.observe(.turnStarted(session: session, turnSeq: w.turnSeq, text: w.text ?? ""))
        case "TurnFinished":
            router.observe(.turnFinished(session: session, stopReason: w.stopReason ?? ""))
            catchUp(.turnFinished)
        case "Error":
            router.observe(.error(session: session, message: w.message ?? ""))
        case "ToolCallStarted":
            router.observe(.activity(session: session))
            guard let n = w.name else { return }
            card.state.tools.append(n)
            card.state.status = "working · \(n)"
            let args = w.args ?? w.arguments
            let purpose = args?["purpose"]?.string ?? args?["reason"]?.string
            if card.state.command?.observe(.toolCallStarted(id: w.callId ?? n, tool: n, purpose: purpose)) == true { capReached(session) }
            return
        case "ToolCallFinished":
            router.observe(.activity(session: session))
            card.state.command?.observe(.toolCallFinished(id: w.callId ?? "", ok: !(w.isError ?? false)))
            return
        default:
            router.observe(.activity(session: session))
            if let n = w.name { card.state.status = "working · \(n)" }
            return
        }
        renderReply()
    }

    /// Reply shape decides UI: ✓/✗ one-liner → compact command confirmation (auto-dismiss); prose → expanded markdown card.
    private func renderReply() {
        guard let reply = router.reply else { return }
        if reply.finished { card.state.command?.finish(text: reply.text, failure: reply.failure) }
        card.state.text = reply.text
        card.state.thinking = reply.thinking
        card.state.applyReplyShape(text: reply.text, finished: reply.finished)
        if let rid = currentReceiptId, !reply.receiptText.isEmpty {
            store.ask.receipts.update(id: rid, text: reply.receiptText)
        }
        if let c = card.state.command, c.finished {
            card.state.status = c.verdict.map { v -> String in
                switch v { case .ok: return "done"; case .failed: return "failed"; case .replied: return "replied" }
            } ?? "stopped"
        } else {
            card.state.status = reply.finished ? (reply.failureLine ?? "replied") : "working…"
        }
        let failed = reply.failure != nil || card.state.command?.verdict.map { if case .failed = $0 { return true } else { return false } } == true
            || (card.state.command?.frozen?.hasPrefix("✗") ?? false)
        card.state.phase = failed ? .failed : (reply.finished || !reply.text.isEmpty ? .answer : .thinking)
        guard reply.finished else { return }
        PointLog.write("agent finished: stop \(reply.stopReason ?? "none"), \(reply.failure.map { "failed — \($0)" } ?? "ok"), \(reply.text.count) chars, compact=\(card.state.isCompactConfirmation)")
        store.claimFocus(.point, [])
        card.state.turnFinished = true
        if SpokenReplies.shouldSpeak(enabled: VoiceKeySettings.speak, reply: reply) {
            speaker.speak(reply.text, on: reply.session, from: .agent)
        } else {
            armDoneIfReady()
        }
    }

    private func catchUp(_ trigger: CatchUpTrigger) {
        guard let r = router.reply, !r.finished else { return }
        Task {
            let loaded = AskFlags.automated ? nil : await store.loadTranscript(r.session)
            guard router.caughtUp(id: r.id, loaded: loaded, trigger: trigger, now: Date()), let reply = router.reply else { return }
            PointLog.write("agent catch-up (\(trigger.rawValue)): \(reply.text.count) chars, running \(loaded.map { "\($0.running)" } ?? "unknown")")
            armWatchdog()
            renderReply()
        }
    }

    private func armWatchdog() {
        watchdog.arm(at: router.reply?.watchdogDeadline) { [weak self] in
            guard let self else { return }
            if self.router.watchdogFired(now: Date()) {
                PointLog.write("agent watchdog: no desk event for \(Int(AskReply.watchdog)) s")
                self.catchUp(.watchdog)
            }
            self.armWatchdog()
        }
    }

    private func capReached(_ session: String) {
        PointLog.write("command cap reached (\(CommandCard.maxSteps)): cancel(\(session), root)")
        card.state.status = "stopped"
        card.state.phase = .failed
        Task { try? await store.client.cancel(session: session, scope: .root) }
    }

    private func cardEscape() {
        if card.state.phase == .thinking, let s = card.state.session, !card.state.turnFinished {
            PointLog.write("card esc while thinking: cancel(\(s), root)")
            Task { try? await store.client.cancel(session: s, scope: .root) }
            card.state.status = "stopped"
            card.state.phase = .failed
            card.state.turnFinished = true
            return
        }
        switch state {
        case .replying: send(.esc)
        default: card.hide(returnKey: true); doneTimer?.invalidate(); doneTimer = nil; stopSpeaking()
        }
    }

    // MARK: approvals (all unified agent turns)

    private func approvalEvent(_ w: Wire, data: Data) {
        guard card.isVisible, let s = card.state.session, w.session == s || w.type == "ApprovalResolved" else { return }
        switch w.type {
        case "ApprovalRequested":
            guard let a = try? TheuthJSON.decoder.decode(ApprovalRequested.self, from: data), card.state.approval?.outcome != nil || card.state.approval == nil else { return }
            card.state.approval = .init(id: a.id, tool: a.tool, target: Self.target(of: a), risk: a.risk.rawValue)
            card.state.status = "needs your ok"
            PointLog.write("approval \(a.id) in the card: \(a.tool) \(a.risk.rawValue)")
            beginApprovalListen()
        case "ApprovalResolved":
            guard var a = card.state.approval, a.id == w.id, a.outcome == nil else { return }
            a.outcome = w.timedOut == true ? .timedOut : (w.decision == "allow" ? .allowed : .denied)
            a.listening = false
            card.state.approval = a
            card.state.status = "working…"
            endApprovalListen()
        default: break
        }
    }

    static func target(of a: ApprovalRequested) -> String {
        let args = a.args
        let keys: [String] = ["command", "cmd", "script", "name", "purpose", "path"]
        var s: String = a.tool
        for key in keys {
            if let v = args[key]?.string { s = v; break }
        }
        let first: Substring? = s.split(whereSeparator: { (c: Character) -> Bool in c.isNewline }).first
        let line: String = first.map { String($0) } ?? s
        return line.count > 80 ? String(line.prefix(79)) + "…" : line
    }

    private func beginApprovalListen() {
        guard !AskFlags.automated, !dictation.isActive, !isLive, !agentMachine.isBusy else { return }
        card.state.approval?.listening = true
        beginDictation(opts: DictationOpts(surface: .companion, destination: .agentPrompt))
        approvalListen?.invalidate()
        approvalListen = Timer.scheduledTimer(withTimeInterval: TimeInterval(SpokenApproval.listenSecs), repeats: false) { [weak self] _ in
            Task { @MainActor in self?.endApprovalListen() }
        }
    }

    private func spokenApproval(_ utterance: String) {
        if let d = SpokenApproval.decide(utterance) {
            PointLog.write("spoken approval “\(utterance)” → \(d)")
            resolveApproval(d, spoken: true)
        } else {
            PointLog.write("spoken approval “\(utterance)” → no match")
            card.state.approval?.missed = true
        }
    }

    private func endApprovalListen() {
        guard approvalListen != nil else { return }
        approvalListen?.invalidate(); approvalListen = nil
        card.state.approval?.listening = false
        recorder.cancel()
        if let id = dictation.id { enqueue { [store] in try await store.client.dictationStop(id: id) } }
        dictation = AskDictation()
        pendingChunks = []; stopWanted = false
    }

    private func resolveApproval(_ d: Decision, spoken: Bool) {
        guard var a = card.state.approval, a.outcome == nil else { return }
        endApprovalListen()
        a.outcome = d == .allow ? .allowed : .denied
        card.state.approval = a
        card.state.status = "working…"
        PointLog.write("resolve_approval(\(a.id), \(d)) \(spoken ? "spoken" : "key")")
        guard !AskFlags.automated else { return }
        Task { [store] in
            do { _ = try await store.client.resolveApproval(id: a.id, decision: d) } catch { PointLog.write("resolve_approval failed: \(error)") }
        }
    }

    // MARK: external AnswerCard updates

    func showExternal(_ s: AnswerCardState) {
        var next = s
        if card.isVisible, card.state.generation == s.generation { next.expanded = card.state.expanded || s.expanded; next.current = card.state.current }
        card.state = next
        if !next.visible { card.hide(returnKey: true); return }
        if !card.isVisible { card.show(near: NSEvent.mouseLocation, key: !AskFlags.automated) }
        armDoneIfReady()
    }

    private func speakingChanged(_ ours: Bool) {
        card.state.speaking = ours
        defer { wasSpeaking = ours }
        if wasSpeaking, !ours { armDoneIfReady() }
    }

    private func stopSpeaking() {
        if speaker.surface == .agent { speaker.stop() }
    }

    private func armDoneIfReady() {
        doneTimer?.invalidate(); doneTimer = nil
        guard card.state.armsDone else { return }
        let g = card.state.generation
        doneTimer = Timer.scheduledTimer(withTimeInterval: TimeInterval(AnswerCardState.doneMs) / 1000, repeats: false) { [weak self] _ in
            Task { @MainActor in
                guard let self, self.card.state.armsDone, self.card.state.hide(generation: g) else { return }
                switch self.state {
                case .replying: self.send(.panelDone)
                default: self.card.hide(returnKey: true)
                }
            }
        }
    }
}

/// Point & ask / screen-context settings in `Settings.defaults`.
enum VoiceKeySettings {
    static let enabledKey = "voiceKeyEnabled", includeScreenKey = "voiceKeyIncludeScreen", accessibilityKey = "voiceKeyAccessibility",
               annotateMouseKey = "voiceKeyAnnotateMouse"
    static var enabled: Bool { flag(enabledKey, true) }
    static var includeScreen: Bool { flag(includeScreenKey, true) }
    static var accessibility: Bool { flag(accessibilityKey, true) }
    static var annotateMouse: Bool { flag(annotateMouseKey, false) }
    /// Unified spoken reply toggle (`agentSpeak`, migrated from `voiceKeySpeak || askSpeak`).
    static var speak: Bool { SpokenReplies.agent(Settings.defaults) }

    static func flag(_ key: String, _ def: Bool) -> Bool {
        Settings.defaults.object(forKey: key) == nil ? def : Settings.defaults.bool(forKey: key)
    }
}

extension PointController {
    static var accentSRGB: NSColor {
        var c = NSColor.controlAccentColor
        NSApp.effectiveAppearance.performAsCurrentDrawingAppearance {
            c = c.usingColorSpace(.sRGB) ?? NSColor(srgbRed: 0, green: 0, blue: 0, alpha: 1)
        }
        return c
    }

    static var accentHex: String {
        let c = accentSRGB
        return OverlayModel.hex(red: c.redComponent, green: c.greenComponent, blue: c.blueComponent)
    }
}

/// `--ask-probe N` / `--probe-agent N`: exercises desk resolution, the waveform pill, and optional `--probe-speak`
/// without opening the mic or sending anything.
@MainActor
enum AgentProbe {
    private static var subs = Set<AnyCancellable>()

    static func run(seconds: TimeInterval, store: Store, controller c: PointController) {
        AskLog.write("agent-probe start seconds=\(seconds) shareable=\(Flags.shareable)")
        var resolved = false
        store.$connection.receive(on: RunLoop.main).sink { s in
            MainActor.assumeIsolated {
                guard s == .open, !resolved else { return }
                resolved = true
                Task {
                    do {
                        let desk = try await store.resolveDesk()
                        AskLog.write("agent-probe desk=\(desk) (nothing sent)")
                    } catch {
                        AskLog.write("agent-probe desk unresolved: \(error)")
                    }
                    if AskFlags.probeSpeak { await speakScenario(store: store) }
                }
            }
        }.store(in: &subs)
        DispatchQueue.main.asyncAfter(deadline: .now() + 1.0) {
            PillController.shared.show(PillContent(mode: .agent, label: "theuth", finals: "probe — do not act", status: "listening…", recording: false))
            AskLog.write("agent-probe pill shown visible=\(PillController.shared.isVisible) anchor=\(PillController.shared.anchorFrame)")
        }
        DispatchQueue.main.asyncAfter(deadline: .now() + seconds) {
            PillController.shared.dismiss()
            AskLog.write("agent-probe done after \(seconds) s — quitting without sending")
            NSApp.terminate(nil)
        }
    }

    private static func speakScenario(store: Store) async {
        guard let desk = try? await store.resolveDesk() else { return AskLog.write("probe-speak skipped: no desk") }
        store.speech.volume = 0
        let text = "Probe reply: the spoken-reply path works end to end."
        store.ask.router.sent(on: desk)
        func event(_ type: String, _ extra: [String: String]) -> Data {
            var o = extra; o["type"] = type; o["session"] = desk
            return try! JSONSerialization.data(withJSONObject: o)
        }
        store.askObserve(event("TextDelta", ["text": text]))
        store.askObserve(event("TurnFinished", ["stop_reason": "end_turn"]))
        try? await Task.sleep(for: .seconds(3))
        AskLog.write("probe-speak decoded=\(store.speech.decoded) surface=\(String(describing: store.speaker.surface))")
        store.speaker.stop()
    }
}

enum PointLog {
    static let file = URL(fileURLWithPath: "/tmp/149-W2-probe.log")
    static let file153 = URL(fileURLWithPath: "/tmp/153-c1/probe.log")

    static func write(_ s: String) {
        Log.write(s)
        let target: URL
        if Flags.probePoint != nil { target = file } else if Flags.probeCommand != nil || Flags.probeCard != nil { target = file153 } else { return }
        let line = "[companion \(Date()) pid \(getpid())] \(s)\n"
        if let h = try? FileHandle(forWritingTo: target) { h.seekToEndOfFile(); h.write(Data(line.utf8)); try? h.close() }
        else { try? Data(line.utf8).write(to: target) }
    }
}
