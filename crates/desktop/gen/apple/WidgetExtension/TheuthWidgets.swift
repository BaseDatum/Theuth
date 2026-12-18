import SwiftUI
import WidgetKit
import AppIntents

// MARK: - Timeline Entry

public struct TheuthWidgetEntry: TimelineEntry {
    public let date: Date
    public let spec: WidgetSpec?
    public let snapshot: WidgetSnapshot
    public let isPlaceholder: Bool
    public let isStale: Bool
    public let feedbackMessage: String?

    public init(
        date: Date,
        spec: WidgetSpec?,
        snapshot: WidgetSnapshot,
        isPlaceholder: Bool = false,
        isStale: Bool? = nil,
        feedbackMessage: String? = nil
    ) {
        self.date = date
        self.spec = spec
        self.snapshot = snapshot
        self.isPlaceholder = isPlaceholder
        self.isStale = isStale ?? snapshot.isStale(at: date)
        self.feedbackMessage = feedbackMessage
    }
}

// MARK: - AppIntentTimelineProvider

public struct TheuthWidgetProvider: AppIntentTimelineProvider {
    public typealias Entry = TheuthWidgetEntry
    public typealias Intent = SelectAgentWidgetIntent

    public init() {}

    public func placeholder(in context: Context) -> TheuthWidgetEntry {
        let sample = WidgetSampleFixtures.nextMeeting()
        return TheuthWidgetEntry(
            date: Date(),
            spec: sample.spec,
            snapshot: sample.snapshot,
            isPlaceholder: true,
            isStale: false
        )
    }

    public func snapshot(for configuration: SelectAgentWidgetIntent, in context: Context) async -> TheuthWidgetEntry {
        let now = Date()
        let store = WidgetAppGroupStore.shared()
        let selectedId = configuration.widget?.id

        if let id = selectedId,
           let spec = store?.spec(for: id),
           let cached = store?.loadSnapshot(for: id) {
            return TheuthWidgetEntry(date: now, spec: spec, snapshot: cached)
        }
        if let id = selectedId, let sample = WidgetSampleFixtures.byId(id, now: now) {
            return TheuthWidgetEntry(date: now, spec: sample.spec, snapshot: sample.snapshot)
        }
        if let firstSpec = store?.loadSpecs().first {
            let snap = store?.loadSnapshot(for: firstSpec.id) ?? firstSpec.staticFallbackSnapshot()
            return TheuthWidgetEntry(date: now, spec: firstSpec, snapshot: snap)
        }
        let fallback = WidgetSampleFixtures.nextMeeting(now: now)
        return TheuthWidgetEntry(date: now, spec: fallback.spec, snapshot: fallback.snapshot)
    }

    public func timeline(for configuration: SelectAgentWidgetIntent, in context: Context) async -> Timeline<TheuthWidgetEntry> {
        let now = Date()
        let nowMs = Int64(now.timeIntervalSince1970 * 1000)
        let store = WidgetAppGroupStore.shared()

        var specs = store?.loadSpecs() ?? []
        if specs.isEmpty {
            if let remoteSpecs = await WidgetMailboxClient.shared.fetchSpecsIndex(store: store) {
                specs = remoteSpecs
            }
        }

        let targetSpec: WidgetSpec? = {
            if let selectedId = configuration.widget?.id {
                if let match = specs.first(where: { $0.id == selectedId }) {
                    return match
                }
                if let sample = WidgetSampleFixtures.byId(selectedId, now: now) {
                    return sample.spec
                }
            }
            return specs.first
        }()

        let snapshot: WidgetSnapshot
        if let spec = targetSpec {
            if let sample = WidgetSampleFixtures.byId(spec.id, now: now), specs.isEmpty {
                snapshot = sample.snapshot
            } else if let fetched = await WidgetMailboxClient.shared.fetchSnapshot(widgetId: spec.id, store: store) {
                snapshot = fetched
            } else if let cached = store?.loadSnapshot(for: spec.id) {
                snapshot = cached
            } else {
                snapshot = spec.staticFallbackSnapshot(nowMs: nowMs)
            }
        } else {
            let sample = WidgetSampleFixtures.nextMeeting(now: now)
            return Timeline(
                entries: [TheuthWidgetEntry(date: now, spec: sample.spec, snapshot: sample.snapshot)],
                policy: .after(now.addingTimeInterval(TimeInterval(WidgetConstants.defaultRefreshIntervalSecs)))
            )
        }

        let feedback = store?.recentActionFeedback(widgetId: snapshot.widgetId, nowMs: nowMs)
        let refreshSecs = targetSpec?.refresh?.clampedSeconds ?? TimeInterval(WidgetConstants.defaultRefreshIntervalSecs)
        let nextReload = now.addingTimeInterval(refreshSecs)

        var entries: [TheuthWidgetEntry] = [
            TheuthWidgetEntry(
                date: now,
                spec: targetSpec,
                snapshot: snapshot,
                isPlaceholder: false,
                isStale: snapshot.isStale(at: now),
                feedbackMessage: feedback
            ),
        ]

        // Clear optimistic feedback badge after 20s without a network call.
        if feedback != nil {
            let clearDate = now.addingTimeInterval(20)
            if clearDate < nextReload {
                entries.append(TheuthWidgetEntry(
                    date: clearDate,
                    spec: targetSpec,
                    snapshot: snapshot,
                    isPlaceholder: false,
                    isStale: snapshot.isStale(at: clearDate),
                    feedbackMessage: nil
                ))
            }
        }

        // Pre-schedule the stale transition at `staleDeadlineDate` so the widget flips to
        // the subtle stale indicator automatically even if no push or timeline reload fires yet.
        if let staleAt = snapshot.staleDeadlineDate, staleAt > now, staleAt < nextReload {
            entries.append(TheuthWidgetEntry(
                date: staleAt,
                spec: targetSpec,
                snapshot: snapshot,
                isPlaceholder: false,
                isStale: true,
                feedbackMessage: nil
            ))
        }

        entries.sort { $0.date < $1.date }
        return Timeline(entries: entries, policy: .after(nextReload))
    }
}

// MARK: - iOS 26 WidgetKit Push Token Handler

@available(iOS 26.0, *)
public struct TheuthWidgetPushHandler: WidgetPushHandler {
    public init() {}

    public func pushTokenDidChange(_ pushInfo: WidgetPushInfo, widgets: [WidgetInfo]) {
        let hexToken = pushInfo.token.map { String(format: "%02x", $0) }.joined()
        guard !hexToken.isEmpty else { return }

        let activeWidgetIds: [String] = widgets.compactMap { info in
            if let intent = info.configuration as? SelectAgentWidgetIntent {
                return intent.widget?.id
            }
            return nil
        }

        #if DEBUG
        let isSandbox = true
        #else
        let isSandbox = false
        #endif

        let record = WidgetPushTokenRecord(
            token: hexToken,
            app: WidgetConstants.appBundleID,
            topic: WidgetConstants.widgetPushTopic,
            sandbox: isSandbox,
            widgetIds: Array(Set(activeWidgetIds)).sorted(),
            updatedAtMs: Int64(Date().timeIntervalSince1970 * 1000)
        )

        if let store = WidgetAppGroupStore.shared() {
            try? store.savePushToken(record)
        }
    }
}

// MARK: - Widget & Bundle

public struct TheuthAgentWidget: Widget {
    public let kind: String = WidgetConstants.widgetKind

    public init() {}

    public var body: some WidgetConfiguration {
        let base = AppIntentConfiguration(
            kind: kind,
            intent: SelectAgentWidgetIntent.self,
            provider: TheuthWidgetProvider()
        ) { entry in
            AgentWidgetRootView(
                spec: entry.spec,
                snapshot: entry.snapshot,
                renderDate: entry.date,
                isStale: entry.isStale,
                feedbackMessage: entry.feedbackMessage
            )
            .redacted(reason: entry.isPlaceholder ? .placeholder : [])
        }
        .configurationDisplayName("theuth Widget")
        .description("Agent-built live widgets bound to your theuth Decks.")
        .supportedFamilies([
            .systemSmall,
            .systemMedium,
            .systemLarge,
            .systemExtraLarge,
            .accessoryCircular,
            .accessoryRectangular,
            .accessoryInline,
        ])

        return attachPushHandler(base)
    }

    private func attachPushHandler<C: WidgetConfiguration>(_ config: C) -> some WidgetConfiguration {
        if #available(iOS 26.0, *) {
            return config.pushHandler(TheuthWidgetPushHandler.self)
        } else {
            return config
        }
    }
}

@main
public struct TheuthWidgetBundle: WidgetBundle {
    public init() {}

    public var body: some Widget {
        TheuthAgentWidget()
        TheuthAudioLiveActivity()
    }
}
