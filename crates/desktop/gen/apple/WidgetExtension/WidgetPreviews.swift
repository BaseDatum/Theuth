import SwiftUI
import WidgetKit

// MARK: - Previews for Every Sample Widget, Every Family, and Every Node Type

#Preview("Next meeting · Small", as: .systemSmall) {
    TheuthAgentWidget()
} timeline: {
    let s = WidgetSampleFixtures.nextMeeting()
    TheuthWidgetEntry(date: Date(), spec: s.spec, snapshot: s.snapshot)
}

#Preview("Next meeting · Medium", as: .systemMedium) {
    TheuthAgentWidget()
} timeline: {
    let s = WidgetSampleFixtures.nextMeeting()
    TheuthWidgetEntry(date: Date(), spec: s.spec, snapshot: s.snapshot)
}

#Preview("Front-page headline · Medium", as: .systemMedium) {
    TheuthAgentWidget()
} timeline: {
    let s = WidgetSampleFixtures.frontPageHeadline()
    TheuthWidgetEntry(date: Date(), spec: s.spec, snapshot: s.snapshot)
}

#Preview("Front-page headline · Large", as: .systemLarge) {
    TheuthAgentWidget()
} timeline: {
    let s = WidgetSampleFixtures.frontPageHeadline()
    TheuthWidgetEntry(date: Date(), spec: s.spec, snapshot: s.snapshot)
}

#Preview("Cost today · Small & Stale", as: .systemSmall) {
    TheuthAgentWidget()
} timeline: {
    let fresh = WidgetSampleFixtures.costToday()
    let stale = WidgetSampleFixtures.staleExample()
    TheuthWidgetEntry(date: Date(), spec: fresh.spec, snapshot: fresh.snapshot, isStale: false)
    TheuthWidgetEntry(date: Date(), spec: stale.spec, snapshot: stale.snapshot, isStale: true)
}

#Preview("Cost today · Medium", as: .systemMedium) {
    TheuthAgentWidget()
} timeline: {
    let s = WidgetSampleFixtures.costToday()
    TheuthWidgetEntry(date: Date(), spec: s.spec, snapshot: s.snapshot)
}

#Preview("Task count · Large", as: .systemLarge) {
    TheuthAgentWidget()
} timeline: {
    let s = WidgetSampleFixtures.taskCount()
    TheuthWidgetEntry(date: Date(), spec: s.spec, snapshot: s.snapshot)
}

#Preview("Task count · Extra Large", as: .systemExtraLarge) {
    TheuthAgentWidget()
} timeline: {
    let s = WidgetSampleFixtures.taskCount()
    TheuthWidgetEntry(date: Date(), spec: s.spec, snapshot: s.snapshot)
}

#Preview("Lock Screen · Circular", as: .accessoryCircular) {
    TheuthAgentWidget()
} timeline: {
    let cost = WidgetSampleFixtures.costToday()
    let tasks = WidgetSampleFixtures.taskCount()
    TheuthWidgetEntry(date: Date(), spec: cost.spec, snapshot: cost.snapshot)
    TheuthWidgetEntry(date: Date(), spec: tasks.spec, snapshot: tasks.snapshot)
}

#Preview("Lock Screen · Rectangular", as: .accessoryRectangular) {
    TheuthAgentWidget()
} timeline: {
    let meeting = WidgetSampleFixtures.nextMeeting()
    let cost = WidgetSampleFixtures.costToday()
    TheuthWidgetEntry(date: Date(), spec: meeting.spec, snapshot: meeting.snapshot)
    TheuthWidgetEntry(date: Date(), spec: cost.spec, snapshot: cost.snapshot)
}

#Preview("Lock Screen · Inline", as: .accessoryInline) {
    TheuthAgentWidget()
} timeline: {
    let meeting = WidgetSampleFixtures.nextMeeting()
    let tasks = WidgetSampleFixtures.taskCount()
    TheuthWidgetEntry(date: Date(), spec: meeting.spec, snapshot: meeting.snapshot)
    TheuthWidgetEntry(date: Date(), spec: tasks.spec, snapshot: tasks.snapshot)
}

private enum WidgetPreviewFixtures {
    static func allNodesEntry() -> TheuthWidgetEntry {
        let now = Date()
        let nowMs = Int64(now.timeIntervalSince1970 * 1000)
        let iso = ISO8601DateFormatter()
        iso.formatOptions = [.withInternetDateTime]
        let allNodes: WidgetNode = .stack(StackNodeData(dir: .v, gap: 6, align: "leading", children: [
            .stack(StackNodeData(dir: .h, gap: 6, align: "center", children: [
                .symbol(SymbolNodeData(name: "sparkles", tone: "accent")),
                .text(TextNodeData(text: "All Nodes Showcase", style: .title, tone: "default", lines: 1)),
                .spacer,
                .date(DateNodeData(date: iso.string(from: now.addingTimeInterval(900)), style: .relative)),
            ])),
            .text(TextNodeData(text: "Headline · Body · Caption · Mono", style: .headline, tone: "muted", lines: 1)),
            .stack(StackNodeData(dir: .h, gap: 10, align: "bottom", children: [
                .metric(MetricNodeData(label: "Pass Rate", value: "98.4%", delta: "+1.2%", trend: "up")),
                .spacer,
                .sparkline(SparklineNodeData(values: .numbers([91, 93, 92, 95, 96, 97.5, 98.4]))),
            ])),
            .gauge(GaugeNodeData(value: .number(82), min: .number(0), max: .number(100), label: "Quota")),
            .divider,
            .list(ListNodeData(items: .items([
                WidgetListItem(title: "Text tones: default / muted / accent", detail: "ok", tone: "success"),
                WidgetListItem(title: "Warning & danger indicators", detail: "warn", tone: "warning"),
                WidgetListItem(title: "Unknown nodes render cleanly", detail: "safe", tone: "danger"),
            ]), max: 3)),
            .unknown,
            .spacer,
            .stack(StackNodeData(dir: .h, gap: 8, align: "center", children: [
                .button(ButtonNodeData(label: "Open", symbol: "arrow.up.right", intent: .openURL(url: "theuth://decks/demo"))),
                .button(ButtonNodeData(label: "Run", symbol: "play.fill", intent: .deckAction(deck: "demo", action: "run", args: nil))),
            ])),
        ]))
        let spec = WidgetSpec(id: "w_all_nodes", name: "All Nodes", rev: 1, layout: allNodes, updatedMs: nowMs)
        let snap = WidgetSnapshot(widgetId: spec.id, rev: 1, generatedMs: nowMs, layout: allNodes, data: .object([:]), staleAfterMs: 3_600_000)
        return TheuthWidgetEntry(date: now, spec: spec, snapshot: snap)
    }
}

/// Exhaustive Node Showcase preview exercising all 11 closed-set node types + `.unknown` safety.
#Preview("All 11 Node Types · Large", as: .systemLarge) {
    TheuthAgentWidget()
} timeline: {
    WidgetPreviewFixtures.allNodesEntry()
}
