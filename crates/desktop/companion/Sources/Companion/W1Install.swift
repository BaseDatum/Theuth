import AppKit
import CompanionCore

extension AppDelegate {
    /// 149 W1: the agents panel (mouse/menu — no global hotkey), what the four rail pills and agent dots do, and the W1 probes.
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
        // §3.1 Behaviour: inbox → Attention panel; agents → Agents panel; actions → typed Agent pill; more → status menu.
        rail.onPill = { [weak self, weak rail, weak agents] kind, frame in
            guard let self, let rail, let agents, !AskFlags.automated else { return }
            switch kind {
            case .inbox:
                if let oldest = self.store.rail.needsYou.first?.itemId { self.store.focus(id: oldest) }
                attention.toggle(anchor: .rail(frame))
            case .agents:
                agents.toggle(anchor: .rail(frame))
            case .actions:
                self.openTypedAgent()
            case .more:
                let menu = self.statusMenu()
                let at = NSPoint(x: Settings.railSide == "left" ? frame.maxX + 4 : frame.minX - 4, y: frame.maxY)
                menu.popUp(positioning: nil, at: at, in: nil)
                _ = rail
            }
        }

        if let s = Flags.probeRail { RailProbe.run(seconds: s, store: store, rail: rail) }
        if let s = Flags.probeAgents { AgentsProbe.run(seconds: s, store: store, agents: agents) }
        if let kind = Flags.probePanel { PanelProbe.run(kind: kind, store: store, attention: attention) }
    }
}
