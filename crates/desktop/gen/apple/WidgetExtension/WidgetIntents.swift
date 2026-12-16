import Foundation
import AppIntents
import WidgetKit

// MARK: - Widget Picker Configuration Intent

/// Selectable widget option shown in WidgetKit's "Edit Widget" sheet.
/// Options come from the synced list of `WidgetSpec`s (id & name) in the App Group.
public struct WidgetChoiceEntity: AppEntity, Identifiable, Hashable {
    public let id: String
    public let name: String

    public static var typeDisplayRepresentation = TypeDisplayRepresentation(name: "Widget")
    public static var defaultQuery = WidgetChoiceQuery()

    public var displayRepresentation: DisplayRepresentation {
        DisplayRepresentation(title: "\(name)")
    }

    public init(id: String, name: String) {
        self.id = id
        self.name = name
    }
}

public struct WidgetChoiceQuery: EntityQuery {
    public init() {}

    private func availableChoices() -> [WidgetChoiceEntity] {
        let synced = WidgetAppGroupStore.shared()?.loadSpecs() ?? []
        if !synced.isEmpty {
            return synced.map { WidgetChoiceEntity(id: $0.id, name: $0.name) }
        }
        // Fallback to built-in sample specs before the user's first engine sync so
        // the Widget Gallery and Edit Widget sheet always present meaningful options.
        return WidgetSampleFixtures.all().map { WidgetChoiceEntity(id: $0.spec.id, name: $0.spec.name) }
    }

    public func entities(for identifiers: [WidgetChoiceEntity.ID]) async throws -> [WidgetChoiceEntity] {
        let all = availableChoices()
        let byId = Dictionary(uniqueKeysWithValues: all.map { ($0.id, $0) })
        return identifiers.compactMap { byId[$0] }
    }

    public func suggestedEntities() async throws -> [WidgetChoiceEntity] {
        availableChoices()
    }

    public func defaultResult() async -> WidgetChoiceEntity? {
        availableChoices().first
    }
}

/// `WidgetConfigurationIntent` allowing the user to pick which agent-made widget to display.
public struct SelectAgentWidgetIntent: WidgetConfigurationIntent {
    public static var title: LocalizedStringResource = "Choose theuth Widget"
    public static var description = IntentDescription("Pick an agent-made widget synced from your theuth engine.")

    @Parameter(title: "Widget")
    public var widget: WidgetChoiceEntity?

    public init() {}

    public init(widget: WidgetChoiceEntity?) {
        self.widget = widget
    }
}

// MARK: - Interactive Deck Action Intent

/// Executes a declared `deck_action` button tap without launching the app.
///
/// 1. Posts the encrypted action directly to the relay mailbox action uplink when reachable.
/// 2. Falls back to queuing the action in `<AppGroup>/widgets/pending-actions/` + Darwin
///    notification so the main app drains it over the existing paired RPC client (`deck_interact`).
/// 3. Records brief optimistic feedback and reloads the widget timeline.
public struct DeckActionWidgetIntent: AppIntent {
    public static var title: LocalizedStringResource = "Run Deck Action"
    public static var description = IntentDescription("Runs a declared action on a bound theuth Deck.")
    public static var openAppWhenRun: Bool = false
    public static var isDiscoverable: Bool = false

    @Parameter(title: "Widget ID")
    public var widgetId: String

    @Parameter(title: "Deck")
    public var deck: String

    @Parameter(title: "Action")
    public var action: String

    @Parameter(title: "Args JSON")
    public var argsJSON: String?

    @Parameter(title: "Label")
    public var label: String?

    public init() {
        self.widgetId = ""
        self.deck = ""
        self.action = ""
        self.argsJSON = nil
        self.label = nil
    }

    public init(widgetId: String, deck: String, action: String, args: [String: JSONValue]?, label: String? = nil) {
        self.widgetId = widgetId
        self.deck = deck
        self.action = action
        self.label = label
        if let args, !args.isEmpty, let data = try? JSONEncoder().encode(args), let s = String(data: data, encoding: .utf8) {
            self.argsJSON = s
        } else {
            self.argsJSON = nil
        }
    }

    public func perform() async throws -> some IntentResult {
        guard !deck.isEmpty, !action.isEmpty else {
            return .result()
        }

        let parsedArgs: [String: JSONValue]?
        if let argsJSON, let data = argsJSON.data(using: .utf8) {
            parsedArgs = try? JSONDecoder().decode([String: JSONValue].self, from: data)
        } else {
            parsedArgs = nil
        }

        let nowMs = Int64(Date().timeIntervalSince1970 * 1000)
        let actionId = "wa_\(UUID().uuidString.replacingOccurrences(of: "-", with: "").lowercased().prefix(16))"
        let queued = QueuedWidgetAction(
            id: actionId,
            requestId: "widget-\(actionId)",
            widgetId: widgetId,
            deck: deck,
            action: action,
            args: parsedArgs,
            createdAtMs: nowMs
        )

        let store = WidgetAppGroupStore.shared()
        let deliveredViaRelay = await WidgetMailboxClient.shared.postAction(queued)
        if !deliveredViaRelay {
            _ = try? store?.enqueueAction(queued)
        }

        let feedback = deliveredViaRelay ? "Sent" : "Queued"
        store?.saveActionFeedback(widgetId: widgetId, label: feedback, nowMs: nowMs)

        // Opportunistically fetch updated snapshot if relay already updated it, then reload timelines.
        if deliveredViaRelay, !widgetId.isEmpty {
            _ = await WidgetMailboxClient.shared.fetchSnapshot(widgetId: widgetId, store: store)
        }
        WidgetCenter.shared.reloadTimelines(ofKind: WidgetConstants.widgetKind)
        return .result()
    }
}
