import AppKit
import CompanionCore

extension AppDelegate {
    /// 149 W1: the agents panel (mouse/menu — no global hotkey), what the rail capsule items and agent dots do, and the W1 probes.
    func installW1(rail: RailController, attention: PanelController) {
        let agents = AgentsPanelController(store: store)
        AgentsPanelController.shared = agents

        // D23: an agent dot opens the agents panel scrolled to its row; a needs-you/finished mark opens its card.
        rail.onMark = { [weak self, weak rail, weak agents] mark in
            guard let self, let rail, let agents, !AskFlags.automated else { return }
            if let id = mark.itemId {
                self.store.focus(id: id)
                attention.open(anchor: .rail(rail.frame(of: mark)))
            } else {
                agents.open(anchor: .rail(rail.frame(of: mark)), scrollTo: mark.session)
            }
        }
        // Single-capsule rail mirror: Broadcast · Inbox · New chat · Agents | Active · Pinned · Projects | Settings.
        rail.onItem = { [weak self, weak agents] kind, frame in
            guard let self, !AskFlags.automated else { return }
            switch kind {
            case .broadcast:
                agents?.close(returnKey: false)
                attention.openBroadcast()
            case .inbox:
                agents?.close(returnKey: false)
                if let oldest = self.store.rail.needsYou.first?.itemId { self.store.focus(id: oldest) }
                attention.openInbox(anchor: .mouse)
            case .newChat:
                agents?.close(returnKey: false)
                attention.openNewChat(project: nil)
            case .agents:
                attention.close(returnKey: false)
                agents?.toggle(anchor: .rail(frame))
            case .settings:
                self.store.onSettings?()
            case .active, .pinned, .project:
                break
            }
        }
        rail.onSettingsMenu = { [weak self] frame in
            guard let self, !AskFlags.automated else { return }
            let menu = self.statusMenu()
            let at = NSPoint(x: Settings.railSide == "left" ? frame.maxX + 4 : frame.minX - 4, y: frame.maxY)
            menu.popUp(positioning: nil, at: at, in: nil)
        }
        rail.onSelectSession = { sessionId in
            guard !AskFlags.automated else { return }
            attention.openChat(sessionId: sessionId)
        }
        rail.onNewChatInProject = { project in
            guard !AskFlags.automated else { return }
            attention.openNewChat(project: project)
        }
        rail.onShowAll = { section in
            guard !AskFlags.automated else { return }
            let url = section.firstSessionId.map(DeepLink.session) ?? DeepLink.new
            NSWorkspace.shared.open(url)
        }

        if let s = Flags.probeRail { RailProbe.run(seconds: s, store: store, rail: rail) }
        if let s = Flags.probeAgents { AgentsProbe.run(seconds: s, store: store, agents: agents) }
        if let kind = Flags.probePanel { PanelProbe.run(kind: kind, store: store, attention: attention) }
    }
}
