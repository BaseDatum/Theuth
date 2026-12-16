import Foundation

/// Shared constants matching `crates/desktop/src/ios_widgets.rs`, `WidgetExtension.entitlements`,
/// and the cross-lane Agent Widgets contract (T-821).
public enum WidgetConstants {
    /// Reuses the same App Group container as `ShareExtension`.
    public static let appGroupID = "group.io.theuth.ios"
    /// Keychain access group suffix (prefixed at runtime with `$(AppIdentifierPrefix)`).
    public static let keychainAccessGroupSuffix = "io.theuth.ios"
    /// Keychain service identifier for encrypted widget mailbox credentials.
    public static let keychainService = "io.theuth.ios.widget-mailbox"
    /// Keychain account identifier for the active paired engine's widget mailbox credentials.
    public static let keychainAccount = "primary-mailbox-credentials"
    /// Stable WidgetKit kind identifier for the generic agent-made widget renderer.
    public static let widgetKind = "io.theuth.ios.AgentWidget"
    /// Main iOS app bundle identifier.
    public static let appBundleID = "io.theuth.ios"
    /// APNs WidgetKit push topic (`<app bundle id>.push-type.widgets`).
    public static let widgetPushTopic = "io.theuth.ios.push-type.widgets"

    // App Group relative directory & file layout under `<group.io.theuth.ios>/widgets/`.
    public static let widgetsDirName = "widgets"
    public static let specsFileName = "specs.json"
    public static let snapshotsDirName = "snapshots"
    public static let pushTokenFileName = "push-token.json"
    public static let mailboxConfigFileName = "mailbox-config.json"
    public static let pendingActionsDirName = "pending-actions"
    public static let pendingOpenURLFileName = "pending-open-url.json"
    public static let actionFeedbackDirName = "action-feedback"

    // Darwin notifications posted between the widget extension and the main iOS app.
    public static let darwinPushTokenUpdated = "io.theuth.ios.widgetPushTokenUpdated"
    public static let darwinActionQueued = "io.theuth.ios.widgetActionQueued"
    public static let darwinOpenURL = "io.theuth.ios.widgetOpenURL"

    /// Default timeline refresh floor (15 minutes) when `refresh.min_interval_secs` is omitted.
    public static let defaultRefreshIntervalSecs: Int = 900
    /// Absolute lower clamp to respect WidgetKit's daily timeline budget.
    public static let minAllowedRefreshIntervalSecs: Int = 300
    /// Maximum node recursion depth so pathological trees can never blow the stack.
    public static let maxRenderDepth: Int = 16
    /// Threshold separating relative millisecond durations (< 1e12, ~31.7 years) from Unix epoch ms.
    public static let epochMsThreshold: Int64 = 1_000_000_000_000
}

// MARK: - Recursive JSON Value & Template Interpolation

/// Arbitrary JSON value for `WidgetSnapshot.data`, `WidgetSpec.data.static`, and `Button.intent.args`.
public enum JSONValue: Sendable {
    case null
    case bool(Bool)
    case int(Int64)
    case double(Double)
    case string(String)
    case array([JSONValue])
    case object([String: JSONValue])
}

extension JSONValue: Equatable, Hashable {
    public static func == (lhs: JSONValue, rhs: JSONValue) -> Bool {
        switch (lhs, rhs) {
        case (.null, .null): return true
        case (.bool(let a), .bool(let b)): return a == b
        case (.int(let a), .int(let b)): return a == b
        case (.double(let a), .double(let b)): return a == b
        case (.int(let a), .double(let b)): return Double(a) == b
        case (.double(let a), .int(let b)): return a == Double(b)
        case (.string(let a), .string(let b)): return a == b
        case (.array(let a), .array(let b)): return a == b
        case (.object(let a), .object(let b)): return a == b
        default: return false
        }
    }

    public func hash(into hasher: inout Hasher) {
        switch self {
        case .null:
            hasher.combine(0)
        case .bool(let b):
            hasher.combine(1)
            hasher.combine(b)
        case .int(let i):
            hasher.combine(2)
            hasher.combine(Double(i))
        case .double(let d):
            hasher.combine(2)
            hasher.combine(d)
        case .string(let s):
            hasher.combine(3)
            hasher.combine(s)
        case .array(let arr):
            hasher.combine(4)
            hasher.combine(arr)
        case .object(let obj):
            hasher.combine(5)
            hasher.combine(obj)
        }
    }
}

extension JSONValue: Codable {
    public init(from decoder: Decoder) throws {
        let container = try decoder.singleValueContainer()
        if container.decodeNil() {
            self = .null
        } else if let b = try? container.decode(Bool.self) {
            self = .bool(b)
        } else if let i = try? container.decode(Int64.self) {
            self = .int(i)
        } else if let d = try? container.decode(Double.self) {
            self = .double(d)
        } else if let s = try? container.decode(String.self) {
            self = .string(s)
        } else if let arr = try? container.decode([JSONValue].self) {
            self = .array(arr)
        } else if let obj = try? container.decode([String: JSONValue].self) {
            self = .object(obj)
        } else {
            self = .null
        }
    }

    public func encode(to encoder: Encoder) throws {
        var container = encoder.singleValueContainer()
        switch self {
        case .null:
            try container.encodeNil()
        case .bool(let b):
            try container.encode(b)
        case .int(let i):
            try container.encode(i)
        case .double(let d):
            try container.encode(d)
        case .string(let s):
            try container.encode(s)
        case .array(let arr):
            try container.encode(arr)
        case .object(let obj):
            try container.encode(obj)
        }
    }
}

public extension JSONValue {
    /// Resolve a dot-separated path such as `"meeting.title"` or `"items.0.detail"`.
    /// Also supports `"."` or `""` to refer to `self`.
    func resolve(path rawPath: String) -> JSONValue? {
        let trimmed = rawPath.trimmingCharacters(in: .whitespacesAndNewlines)
        if trimmed.isEmpty || trimmed == "." {
            return self
        }
        var current: JSONValue = self
        for segment in trimmed.split(separator: ".", omittingEmptySubsequences: true) {
            let key = String(segment)
            switch current {
            case .object(let dict):
                guard let next = dict[key] else { return nil }
                current = next
            case .array(let arr):
                guard let idx = Int(key), idx >= 0, idx < arr.count else { return nil }
                current = arr[idx]
            default:
                return nil
            }
        }
        return current
    }

    /// Format scalar JSON values cleanly for template substitution (`{{path}}`).
    var displayString: String {
        switch self {
        case .null:
            return ""
        case .bool(let b):
            return b ? "true" : "false"
        case .int(let i):
            return String(i)
        case .double(let d):
            if d.isNaN || d.isInfinite { return "" }
            if d.rounded() == d && abs(d) < 1e15 {
                return String(Int64(d))
            }
            return String(format: "%g", d)
        case .string(let s):
            return s
        case .array(let arr):
            return arr.map(\.displayString).filter { !$0.isEmpty }.joined(separator: ", ")
        case .object:
            return ""
        }
    }

    var doubleValue: Double? {
        switch self {
        case .int(let i):
            return Double(i)
        case .double(let d):
            return d.isFinite ? d : nil
        case .string(let s):
            let cleaned = s.trimmingCharacters(in: .whitespacesAndNewlines)
            if let v = Double(cleaned), v.isFinite { return v }
            return nil
        default:
            return nil
        }
    }

    var doubleArrayValue: [Double]? {
        guard case .array(let arr) = self else { return nil }
        return arr.compactMap(\.doubleValue)
    }

    /// Interpolate all `{{path}}` placeholders in `template` against `self`.
    /// Missing paths resolve to an empty string; unclosed braces are left intact.
    func interpolate(_ template: String) -> String {
        guard template.contains("{{") else { return template }
        var out = ""
        out.reserveCapacity(template.count)
        var cursor = template.startIndex
        while cursor < template.endIndex {
            guard let openRange = template.range(of: "{{", range: cursor..<template.endIndex) else {
                out.append(contentsOf: template[cursor..<template.endIndex])
                break
            }
            out.append(contentsOf: template[cursor..<openRange.lowerBound])
            guard let closeRange = template.range(of: "}}", range: openRange.upperBound..<template.endIndex) else {
                out.append(contentsOf: template[openRange.lowerBound..<template.endIndex])
                break
            }
            let path = String(template[openRange.upperBound..<closeRange.lowerBound])
            if let resolved = resolve(path: path) {
                out.append(resolved.displayString)
            }
            cursor = closeRange.upperBound
        }
        return out
    }

    /// If `template` is a single pure placeholder `"{{path}}"`, return the underlying `JSONValue`.
    func resolveExactTemplate(_ template: String) -> JSONValue? {
        let trimmed = template.trimmingCharacters(in: .whitespacesAndNewlines)
        guard trimmed.hasPrefix("{{"), trimmed.hasSuffix("}}") else { return nil }
        let inner = String(trimmed.dropFirst(2).dropLast(2))
        guard !inner.contains("{{"), !inner.contains("}}") else { return nil }
        return resolve(path: inner)
    }

    /// Recursively interpolate string values inside an arbitrary JSON dictionary/array (e.g. Button args).
    func interpolateJSON(_ value: JSONValue) -> JSONValue {
        switch value {
        case .string(let s):
            if let exact = resolveExactTemplate(s) {
                return exact
            }
            return .string(interpolate(s))
        case .array(let arr):
            return .array(arr.map { interpolateJSON($0) })
        case .object(let obj):
            var result: [String: JSONValue] = [:]
            result.reserveCapacity(obj.count)
            for (k, v) in obj {
                result[k] = interpolateJSON(v)
            }
            return .object(result)
        default:
            return value
        }
    }
}

// MARK: - Shared Contract Types

/// Supported WidgetKit family names in the shared JSON contract.
public enum WidgetFamilyName: String, Codable, CaseIterable, Equatable, Hashable, Sendable {
    case small
    case medium
    case large
    case extraLarge
    case accessoryCircular
    case accessoryRectangular
    case accessoryInline

    public init(from decoder: Decoder) throws {
        let raw = try decoder.singleValueContainer().decode(String.self)
        switch raw {
        case "small", "systemSmall": self = .small
        case "medium", "systemMedium": self = .medium
        case "large", "systemLarge": self = .large
        case "extraLarge", "systemExtraLarge": self = .extraLarge
        case "accessoryCircular": self = .accessoryCircular
        case "accessoryRectangular": self = .accessoryRectangular
        case "accessoryInline": self = .accessoryInline
        default:
            throw DecodingError.dataCorrupted(
                DecodingError.Context(codingPath: decoder.codingPath, debugDescription: "Unknown family: \(raw)")
            )
        }
    }
}

/// Data source declaration on `WidgetSpec`.
public enum WidgetDataSource: Equatable, Hashable, Sendable, Codable {
    case deck(deck: String, key: String?)
    case `static`(JSONValue)
    case none

    private enum CodingKeys: String, CodingKey {
        case deck
        case key
        case `static`
    }

    public init(from decoder: Decoder) throws {
        if let single = try? decoder.singleValueContainer(), single.decodeNil() {
            self = .none
            return
        }
        let container = try decoder.container(keyedBy: CodingKeys.self)
        if let deckId = try container.decodeIfPresent(String.self, forKey: .deck) {
            let key = try container.decodeIfPresent(String.self, forKey: .key)
            self = .deck(deck: deckId, key: key)
        } else if let staticVal = try container.decodeIfPresent(JSONValue.self, forKey: .static) {
            self = .static(staticVal)
        } else {
            self = .none
        }
    }

    public func encode(to encoder: Encoder) throws {
        switch self {
        case .none:
            var single = encoder.singleValueContainer()
            try single.encodeNil()
        case .deck(let deck, let key):
            var container = encoder.container(keyedBy: CodingKeys.self)
            try container.encode(deck, forKey: .deck)
            try container.encodeIfPresent(key, forKey: .key)
        case .static(let value):
            var container = encoder.container(keyedBy: CodingKeys.self)
            try container.encode(value, forKey: .static)
        }
    }
}

public struct WidgetRefreshPolicy: Codable, Equatable, Hashable, Sendable {
    public let minIntervalSecs: Int

    enum CodingKeys: String, CodingKey {
        case minIntervalSecs = "min_interval_secs"
    }

    public init(minIntervalSecs: Int = WidgetConstants.defaultRefreshIntervalSecs) {
        self.minIntervalSecs = minIntervalSecs
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        self.minIntervalSecs = (try? c.decode(Int.self, forKey: .minIntervalSecs)) ?? WidgetConstants.defaultRefreshIntervalSecs
    }

    /// Effective timeline reload interval clamped to protect WidgetKit's daily budget.
    public var clampedSeconds: TimeInterval {
        TimeInterval(max(minIntervalSecs, WidgetConstants.minAllowedRefreshIntervalSecs))
    }
}

public struct WidgetTapAction: Codable, Equatable, Hashable, Sendable {
    public let open: String?

    public init(open: String?) {
        self.open = open
    }
}

/// Declarative widget specification synced from the engine (`WidgetSpec` in the shared contract).
public struct WidgetSpec: Codable, Equatable, Hashable, Identifiable, Sendable {
    public let id: String
    public let name: String
    public let rev: Int
    public let families: [WidgetFamilyName]
    public let layout: WidgetNode
    public let data: WidgetDataSource?
    public let refresh: WidgetRefreshPolicy?
    public let tap: WidgetTapAction?
    public let createdBy: String?
    public let updatedMs: Int64?

    enum CodingKeys: String, CodingKey {
        case id
        case name
        case rev
        case families
        case layout
        case data
        case refresh
        case tap
        case createdBy = "created_by"
        case updatedMs = "updated_ms"
    }

    public init(
        id: String,
        name: String,
        rev: Int = 1,
        families: [WidgetFamilyName] = WidgetFamilyName.allCases,
        layout: WidgetNode,
        data: WidgetDataSource? = nil,
        refresh: WidgetRefreshPolicy? = nil,
        tap: WidgetTapAction? = nil,
        createdBy: String? = nil,
        updatedMs: Int64? = nil
    ) {
        self.id = id
        self.name = name
        self.rev = rev
        self.families = families
        self.layout = layout
        self.data = data
        self.refresh = refresh
        self.tap = tap
        self.createdBy = createdBy
        self.updatedMs = updatedMs
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        self.id = try c.decode(String.self, forKey: .id)
        self.name = try c.decode(String.self, forKey: .name)
        self.rev = (try? c.decode(Int.self, forKey: .rev)) ?? 1
        // Decode families leniently so an unknown future family never drops the whole spec.
        if let rawFamilies = try? c.decode([String].self, forKey: .families) {
            let parsed: [WidgetFamilyName] = rawFamilies.compactMap { raw in
                guard let data = try? JSONEncoder().encode(raw) else { return nil }
                return try? JSONDecoder().decode(WidgetFamilyName.self, from: data)
            }
            self.families = parsed.isEmpty ? WidgetFamilyName.allCases : parsed
        } else {
            self.families = WidgetFamilyName.allCases
        }
        self.layout = (try? c.decode(WidgetNode.self, forKey: .layout)) ?? .unknown
        self.data = try? c.decodeIfPresent(WidgetDataSource.self, forKey: .data)
        self.refresh = try? c.decodeIfPresent(WidgetRefreshPolicy.self, forKey: .refresh)
        self.tap = try? c.decodeIfPresent(WidgetTapAction.self, forKey: .tap)
        self.createdBy = try? c.decodeIfPresent(String.self, forKey: .createdBy)
        self.updatedMs = try? c.decodeIfPresent(Int64.self, forKey: .updatedMs)
    }

    /// Build a static fallback snapshot when `data` is `.static(...)` and no mailbox snapshot exists yet.
    public func staticFallbackSnapshot(nowMs: Int64 = Int64(Date().timeIntervalSince1970 * 1000)) -> WidgetSnapshot {
        let payload: JSONValue
        if case .static(let v) = data {
            payload = v
        } else {
            payload = .object([:])
        }
        return WidgetSnapshot(
            widgetId: id,
            rev: rev,
            generatedMs: updatedMs ?? nowMs,
            layout: layout,
            data: payload,
            staleAfterMs: nil,
            tap: tap
        )
    }
}

/// Resolved snapshot rendered by the phone (`WidgetSnapshot` in the shared contract).
public struct WidgetSnapshot: Codable, Equatable, Hashable, Sendable {
    public let widgetId: String
    public let rev: Int
    public let generatedMs: Int64
    public let layout: WidgetNode
    public let data: JSONValue
    public let staleAfterMs: Int64?
    /// Optional tap action carried inline on snapshots (falls back to `WidgetSpec.tap`).
    public let tap: WidgetTapAction?

    enum CodingKeys: String, CodingKey {
        case widgetId = "widget_id"
        case rev
        case generatedMs = "generated_ms"
        case layout
        case data
        case staleAfterMs = "stale_after_ms"
        case tap
    }

    public init(
        widgetId: String,
        rev: Int,
        generatedMs: Int64,
        layout: WidgetNode,
        data: JSONValue = .object([:]),
        staleAfterMs: Int64? = nil,
        tap: WidgetTapAction? = nil
    ) {
        self.widgetId = widgetId
        self.rev = rev
        self.generatedMs = generatedMs
        self.layout = layout
        self.data = data
        self.staleAfterMs = staleAfterMs
        self.tap = tap
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        self.widgetId = try c.decode(String.self, forKey: .widgetId)
        self.rev = (try? c.decode(Int.self, forKey: .rev)) ?? 1
        self.generatedMs = (try? c.decode(Int64.self, forKey: .generatedMs)) ?? 0
        self.layout = (try? c.decode(WidgetNode.self, forKey: .layout)) ?? .unknown
        self.data = (try? c.decode(JSONValue.self, forKey: .data)) ?? .object([:])
        self.staleAfterMs = try? c.decodeIfPresent(Int64.self, forKey: .staleAfterMs)
        self.tap = try? c.decodeIfPresent(WidgetTapAction.self, forKey: .tap)
    }

    /// Epoch millisecond timestamp at which this snapshot becomes stale.
    ///
    /// Supports both engine conventions seamlessly:
    /// - Absolute Unix epoch ms (`stale_after_ms >= 1_000_000_000_000`) -> used directly.
    /// - Relative TTL duration in ms (`0 < stale_after_ms < 1_000_000_000_000`) -> `generated_ms + stale_after_ms`.
    public var staleDeadlineMs: Int64? {
        guard let raw = staleAfterMs, raw > 0 else { return nil }
        if raw >= WidgetConstants.epochMsThreshold {
            return raw
        }
        guard generatedMs > 0 else { return nil }
        let (deadline, overflow) = generatedMs.addingReportingOverflow(raw)
        return overflow ? Int64.max : deadline
    }

    public var staleDeadlineDate: Date? {
        guard let deadlineMs = staleDeadlineMs else { return nil }
        return Date(timeIntervalSince1970: Double(deadlineMs) / 1000.0)
    }

    public var generatedDate: Date {
        Date(timeIntervalSince1970: Double(generatedMs) / 1000.0)
    }

    public func isStale(at date: Date = Date()) -> Bool {
        isStale(atMs: Int64(date.timeIntervalSince1970 * 1000))
    }

    public func isStale(atMs nowMs: Int64) -> Bool {
        guard let deadline = staleDeadlineMs else { return false }
        return nowMs >= deadline
    }

    /// Concise human-readable snapshot age (e.g. `"2m ago"`, `"3h ago"`, `"2d ago"`).
    public func ageLabel(at date: Date = Date()) -> String {
        guard generatedMs > 0 else { return "" }
        let elapsedSecs = max(0, Int(date.timeIntervalSince1970 - Double(generatedMs) / 1000.0))
        if elapsedSecs < 60 { return "now" }
        let mins = elapsedSecs / 60
        if mins < 60 { return "\(mins)m ago" }
        let hours = mins / 60
        if hours < 48 { return "\(hours)h ago" }
        let days = hours / 24
        return "\(days)d ago"
    }
}

// MARK: - Closed Node Vocabulary

/// Helper allowing a numeric field to be either a literal number or a `"{{path}}"` string template.
public enum TemplateOrDouble: Equatable, Hashable, Sendable, Codable {
    case number(Double)
    case template(String)

    public init(from decoder: Decoder) throws {
        let single = try decoder.singleValueContainer()
        if let d = try? single.decode(Double.self) {
            self = .number(d)
        } else if let s = try? single.decode(String.self) {
            self = .template(s)
        } else {
            self = .number(0)
        }
    }

    public func encode(to encoder: Encoder) throws {
        var single = encoder.singleValueContainer()
        switch self {
        case .number(let d): try single.encode(d)
        case .template(let s): try single.encode(s)
        }
    }

    public func resolve(against data: JSONValue) -> Double? {
        switch self {
        case .number(let d):
            return d.isFinite ? d : nil
        case .template(let s):
            if let exact = data.resolveExactTemplate(s), let v = exact.doubleValue {
                return v
            }
            let rendered = data.interpolate(s).trimmingCharacters(in: .whitespacesAndNewlines)
            if let v = Double(rendered), v.isFinite {
                return v
            }
            return nil
        }
    }
}

/// Helper allowing `Sparkline.values` to be either `[Double]` or a `"{{path}}"` template resolving to an array.
public enum TemplateOrDoubleArray: Equatable, Hashable, Sendable, Codable {
    case numbers([Double])
    case template(String)

    public init(from decoder: Decoder) throws {
        let single = try decoder.singleValueContainer()
        if let arr = try? single.decode([Double].self) {
            self = .numbers(arr)
        } else if let s = try? single.decode(String.self) {
            self = .template(s)
        } else {
            self = .numbers([])
        }
    }

    public func encode(to encoder: Encoder) throws {
        var single = encoder.singleValueContainer()
        switch self {
        case .numbers(let arr): try single.encode(arr)
        case .template(let s): try single.encode(s)
        }
    }

    public func resolve(against data: JSONValue) -> [Double] {
        switch self {
        case .numbers(let arr):
            return arr.filter(\.isFinite)
        case .template(let s):
            if let exact = data.resolveExactTemplate(s), let arr = exact.doubleArrayValue {
                return arr
            }
            return []
        }
    }
}

public enum WidgetStackDirection: String, Codable, Equatable, Hashable, Sendable {
    case v
    case h

    public init(from decoder: Decoder) throws {
        let raw = (try? decoder.singleValueContainer().decode(String.self))?.lowercased() ?? "v"
        switch raw {
        case "h", "horizontal", "row": self = .h
        default: self = .v
        }
    }
}

public enum WidgetTextStyle: String, Codable, Equatable, Hashable, Sendable {
    case title
    case headline
    case body
    case caption
    case mono

    public init(from decoder: Decoder) throws {
        let raw = (try? decoder.singleValueContainer().decode(String.self))?.lowercased() ?? "body"
        self = WidgetTextStyle(rawValue: raw) ?? .body
    }
}

public enum WidgetTone: String, Codable, Equatable, Hashable, Sendable {
    case `default`
    case muted
    case accent
    case success
    case warning
    case danger

    public init(from decoder: Decoder) throws {
        let raw = (try? decoder.singleValueContainer().decode(String.self))?.lowercased() ?? "default"
        self = WidgetTone(rawValue: raw) ?? .default
    }

    public static func from(_ string: String?) -> WidgetTone {
        guard let raw = string?.trimmingCharacters(in: .whitespacesAndNewlines).lowercased(), !raw.isEmpty else {
            return .default
        }
        return WidgetTone(rawValue: raw) ?? .default
    }
}

public enum WidgetTrend: String, Codable, Equatable, Hashable, Sendable {
    case up
    case down
    case flat

    public init(from decoder: Decoder) throws {
        let raw = (try? decoder.singleValueContainer().decode(String.self))?.lowercased() ?? "flat"
        self = WidgetTrend(rawValue: raw) ?? .flat
    }

    public static func from(_ string: String?) -> WidgetTrend? {
        guard let raw = string?.trimmingCharacters(in: .whitespacesAndNewlines).lowercased(), !raw.isEmpty else {
            return nil
        }
        return WidgetTrend(rawValue: raw)
    }
}

public enum WidgetDateStyle: String, Codable, Equatable, Hashable, Sendable {
    case relative
    case time
    case date

    public init(from decoder: Decoder) throws {
        let raw = (try? decoder.singleValueContainer().decode(String.self))?.lowercased() ?? "relative"
        self = WidgetDateStyle(rawValue: raw) ?? .relative
    }
}

public struct WidgetListItem: Codable, Equatable, Hashable, Sendable {
    public let title: String
    public let detail: String?
    public let tone: String?

    public init(title: String, detail: String? = nil, tone: String? = nil) {
        self.title = title
        self.detail = detail
        self.tone = tone
    }
}

/// Helper allowing `List.items` to be either literal `[WidgetListItem]` or a `"{{path}}"` array reference.
public enum TemplateOrListItems: Equatable, Hashable, Sendable, Codable {
    case items([WidgetListItem])
    case template(String)

    public init(from decoder: Decoder) throws {
        let single = try decoder.singleValueContainer()
        if let items = try? single.decode([WidgetListItem].self) {
            self = .items(items)
        } else if let s = try? single.decode(String.self) {
            self = .template(s)
        } else {
            self = .items([])
        }
    }

    public func encode(to encoder: Encoder) throws {
        var single = encoder.singleValueContainer()
        switch self {
        case .items(let items): try single.encode(items)
        case .template(let s): try single.encode(s)
        }
    }

    public func resolve(against data: JSONValue) -> [WidgetListItem] {
        switch self {
        case .items(let items):
            return items.map { item in
                WidgetListItem(
                    title: data.interpolate(item.title),
                    detail: item.detail.map { data.interpolate($0) },
                    tone: item.tone.map { data.interpolate($0) }
                )
            }
        case .template(let s):
            guard let exact = data.resolveExactTemplate(s), case .array(let arr) = exact else {
                return []
            }
            return arr.compactMap { entry -> WidgetListItem? in
                switch entry {
                case .object(let dict):
                    let title = dict["title"]?.displayString ?? dict["name"]?.displayString ?? ""
                    guard !title.isEmpty else { return nil }
                    let detail = dict["detail"]?.displayString ?? dict["subtitle"]?.displayString
                    let tone = dict["tone"]?.displayString
                    return WidgetListItem(title: title, detail: detail, tone: tone)
                case .string(let str):
                    return WidgetListItem(title: str)
                default:
                    return nil
                }
            }
        }
    }
}

public enum WidgetButtonIntent: Equatable, Hashable, Sendable, Codable {
    case openURL(url: String)
    case deckAction(deck: String, action: String, args: [String: JSONValue]?)
    case unknown

    private enum CodingKeys: String, CodingKey {
        case kind
        case url
        case deck
        case action
        case args
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        let kind = (try? c.decode(String.self, forKey: .kind))?.lowercased() ?? ""
        switch kind {
        case "open_url", "openurl":
            let url = (try? c.decode(String.self, forKey: .url)) ?? ""
            self = .openURL(url: url)
        case "deck_action", "deckaction":
            let deck = (try? c.decode(String.self, forKey: .deck)) ?? ""
            let action = (try? c.decode(String.self, forKey: .action)) ?? ""
            let args = try? c.decodeIfPresent([String: JSONValue].self, forKey: .args)
            self = .deckAction(deck: deck, action: action, args: args)
        default:
            self = .unknown
        }
    }

    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        switch self {
        case .openURL(let url):
            try c.encode("open_url", forKey: .kind)
            try c.encode(url, forKey: .url)
        case .deckAction(let deck, let action, let args):
            try c.encode("deck_action", forKey: .kind)
            try c.encode(deck, forKey: .deck)
            try c.encode(action, forKey: .action)
            try c.encodeIfPresent(args, forKey: .args)
        case .unknown:
            try c.encode("unknown", forKey: .kind)
        }
    }
}

// Per-node payloads
public struct StackNodeData: Codable, Equatable, Hashable, Sendable {
    public let dir: WidgetStackDirection
    public let gap: Double?
    public let align: String?
    public let children: [WidgetNode]

    public init(dir: WidgetStackDirection = .v, gap: Double? = nil, align: String? = nil, children: [WidgetNode] = []) {
        self.dir = dir
        self.gap = gap
        self.align = align
        self.children = children
    }

    enum CodingKeys: String, CodingKey { case dir, gap, align, children }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        self.dir = (try? c.decode(WidgetStackDirection.self, forKey: .dir)) ?? .v
        self.gap = try? c.decodeIfPresent(Double.self, forKey: .gap)
        self.align = try? c.decodeIfPresent(String.self, forKey: .align)
        self.children = (try? c.decode([WidgetNode].self, forKey: .children)) ?? []
    }
}

public struct TextNodeData: Codable, Equatable, Hashable, Sendable {
    public let text: String
    public let style: WidgetTextStyle
    public let tone: String?
    public let lines: Int?

    public init(text: String, style: WidgetTextStyle = .body, tone: String? = nil, lines: Int? = nil) {
        self.text = text
        self.style = style
        self.tone = tone
        self.lines = lines
    }

    enum CodingKeys: String, CodingKey { case text, style, tone, lines }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        self.text = (try? c.decode(String.self, forKey: .text)) ?? ""
        self.style = (try? c.decode(WidgetTextStyle.self, forKey: .style)) ?? .body
        self.tone = try? c.decodeIfPresent(String.self, forKey: .tone)
        self.lines = try? c.decodeIfPresent(Int.self, forKey: .lines)
    }
}

public struct MetricNodeData: Codable, Equatable, Hashable, Sendable {
    public let label: String
    public let value: String
    public let delta: String?
    public let trend: String?

    public init(label: String, value: String, delta: String? = nil, trend: String? = nil) {
        self.label = label
        self.value = value
        self.delta = delta
        self.trend = trend
    }

    enum CodingKeys: String, CodingKey { case label, value, delta, trend }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        self.label = (try? c.decode(String.self, forKey: .label)) ?? ""
        if let str = try? c.decode(String.self, forKey: .value) {
            self.value = str
        } else if let jv = try? c.decode(JSONValue.self, forKey: .value) {
            self.value = jv.displayString
        } else {
            self.value = ""
        }
        self.delta = try? c.decodeIfPresent(String.self, forKey: .delta)
        self.trend = try? c.decodeIfPresent(String.self, forKey: .trend)
    }
}

public struct GaugeNodeData: Codable, Equatable, Hashable, Sendable {
    public let value: TemplateOrDouble
    public let min: TemplateOrDouble?
    public let max: TemplateOrDouble?
    public let label: String?

    public init(value: TemplateOrDouble, min: TemplateOrDouble? = nil, max: TemplateOrDouble? = nil, label: String? = nil) {
        self.value = value
        self.min = min
        self.max = max
        self.label = label
    }

    enum CodingKeys: String, CodingKey { case value, min, max, label }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        self.value = (try? c.decode(TemplateOrDouble.self, forKey: .value)) ?? .number(0)
        self.min = try? c.decodeIfPresent(TemplateOrDouble.self, forKey: .min)
        self.max = try? c.decodeIfPresent(TemplateOrDouble.self, forKey: .max)
        self.label = try? c.decodeIfPresent(String.self, forKey: .label)
    }
}

public struct SparklineNodeData: Codable, Equatable, Hashable, Sendable {
    public let values: TemplateOrDoubleArray

    public init(values: TemplateOrDoubleArray) {
        self.values = values
    }

    enum CodingKeys: String, CodingKey { case values }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        self.values = (try? c.decode(TemplateOrDoubleArray.self, forKey: .values)) ?? .numbers([])
    }
}

public struct ListNodeData: Codable, Equatable, Hashable, Sendable {
    public let items: TemplateOrListItems
    public let max: Int?

    public init(items: TemplateOrListItems, max: Int? = nil) {
        self.items = items
        self.max = max
    }

    enum CodingKeys: String, CodingKey { case items, max }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        self.items = (try? c.decode(TemplateOrListItems.self, forKey: .items)) ?? .items([])
        self.max = try? c.decodeIfPresent(Int.self, forKey: .max)
    }
}

public struct SymbolNodeData: Codable, Equatable, Hashable, Sendable {
    public let name: String
    public let tone: String?

    public init(name: String, tone: String? = nil) {
        self.name = name
        self.tone = tone
    }

    enum CodingKeys: String, CodingKey { case name, tone }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        self.name = (try? c.decode(String.self, forKey: .name)) ?? ""
        self.tone = try? c.decodeIfPresent(String.self, forKey: .tone)
    }
}

public struct ButtonNodeData: Codable, Equatable, Hashable, Sendable {
    public let label: String
    public let symbol: String?
    public let intent: WidgetButtonIntent

    public init(label: String, symbol: String? = nil, intent: WidgetButtonIntent) {
        self.label = label
        self.symbol = symbol
        self.intent = intent
    }

    enum CodingKeys: String, CodingKey { case label, symbol, intent }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        self.label = (try? c.decode(String.self, forKey: .label)) ?? ""
        self.symbol = try? c.decodeIfPresent(String.self, forKey: .symbol)
        self.intent = (try? c.decode(WidgetButtonIntent.self, forKey: .intent)) ?? .unknown
    }
}

public struct DateNodeData: Codable, Equatable, Hashable, Sendable {
    public let date: String
    public let style: WidgetDateStyle

    public init(date: String, style: WidgetDateStyle = .relative) {
        self.date = date
        self.style = style
    }

    enum CodingKeys: String, CodingKey { case date, style }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        self.date = (try? c.decode(String.self, forKey: .date)) ?? ""
        self.style = (try? c.decode(WidgetDateStyle.self, forKey: .style)) ?? .relative
    }
}

/// Closed vocabulary of declarative WidgetKit layout nodes.
///
/// Decodes both internally tagged (`{"type":"Stack", ...}` / `{"kind":"stack", ...}`)
/// and Rust default externally tagged (`{"Stack": { ... }}`) representations.
/// Unknown node types decode to `.unknown` and render as nothing; never crash.
public indirect enum WidgetNode: Equatable, Hashable, Sendable {
    case stack(StackNodeData)
    case text(TextNodeData)
    case metric(MetricNodeData)
    case gauge(GaugeNodeData)
    case sparkline(SparklineNodeData)
    case list(ListNodeData)
    case symbol(SymbolNodeData)
    case spacer
    case divider
    case button(ButtonNodeData)
    case date(DateNodeData)
    case unknown
}

extension WidgetNode: Codable {
    private struct AnyCodingKey: CodingKey {
        var stringValue: String
        var intValue: Int?
        init?(stringValue: String) { self.stringValue = stringValue }
        init?(intValue: Int) { self.intValue = intValue; self.stringValue = "\(intValue)" }
    }

    private enum TagKey: String, CodingKey {
        case type
        case kind
    }

    public init(from decoder: Decoder) throws {
        // 1. Try internally tagged: { "type": "Stack", ... } or { "kind": "stack", ... }
        if let tagContainer = try? decoder.container(keyedBy: TagKey.self) {
            let rawTag = (try? tagContainer.decodeIfPresent(String.self, forKey: .type))
                ?? (try? tagContainer.decodeIfPresent(String.self, forKey: .kind))
            if let tag = rawTag {
                self = WidgetNode.decodePayload(tag: tag, from: decoder)
                return
            }
        }

        // 2. Try externally tagged: { "Stack": { ... } } or string shorthand "Spacer" / "Divider"
        if let single = try? decoder.singleValueContainer(), let bareTag = try? single.decode(String.self) {
            switch bareTag.lowercased() {
            case "spacer": self = .spacer
            case "divider": self = .divider
            default: self = .unknown
            }
            return
        }

        if let dyn = try? decoder.container(keyedBy: AnyCodingKey.self),
           dyn.allKeys.count == 1,
           let onlyKey = dyn.allKeys.first {
            self = WidgetNode.decodeExternal(tag: onlyKey.stringValue, container: dyn, key: onlyKey)
            return
        }

        self = .unknown
    }

    private static func decodePayload(tag: String, from decoder: Decoder) -> WidgetNode {
        switch tag.lowercased() {
        case "stack":
            return (try? StackNodeData(from: decoder)).map(WidgetNode.stack) ?? .unknown
        case "text":
            return (try? TextNodeData(from: decoder)).map(WidgetNode.text) ?? .unknown
        case "metric":
            return (try? MetricNodeData(from: decoder)).map(WidgetNode.metric) ?? .unknown
        case "gauge":
            return (try? GaugeNodeData(from: decoder)).map(WidgetNode.gauge) ?? .unknown
        case "sparkline":
            return (try? SparklineNodeData(from: decoder)).map(WidgetNode.sparkline) ?? .unknown
        case "list":
            return (try? ListNodeData(from: decoder)).map(WidgetNode.list) ?? .unknown
        case "symbol":
            return (try? SymbolNodeData(from: decoder)).map(WidgetNode.symbol) ?? .unknown
        case "spacer":
            return .spacer
        case "divider":
            return .divider
        case "button":
            return (try? ButtonNodeData(from: decoder)).map(WidgetNode.button) ?? .unknown
        case "date":
            return (try? DateNodeData(from: decoder)).map(WidgetNode.date) ?? .unknown
        default:
            return .unknown
        }
    }

    private static func decodeExternal(
        tag: String,
        container: KeyedDecodingContainer<AnyCodingKey>,
        key: AnyCodingKey
    ) -> WidgetNode {
        switch tag.lowercased() {
        case "stack":
            return (try? container.decode(StackNodeData.self, forKey: key)).map(WidgetNode.stack) ?? .unknown
        case "text":
            return (try? container.decode(TextNodeData.self, forKey: key)).map(WidgetNode.text) ?? .unknown
        case "metric":
            return (try? container.decode(MetricNodeData.self, forKey: key)).map(WidgetNode.metric) ?? .unknown
        case "gauge":
            return (try? container.decode(GaugeNodeData.self, forKey: key)).map(WidgetNode.gauge) ?? .unknown
        case "sparkline":
            return (try? container.decode(SparklineNodeData.self, forKey: key)).map(WidgetNode.sparkline) ?? .unknown
        case "list":
            return (try? container.decode(ListNodeData.self, forKey: key)).map(WidgetNode.list) ?? .unknown
        case "symbol":
            return (try? container.decode(SymbolNodeData.self, forKey: key)).map(WidgetNode.symbol) ?? .unknown
        case "spacer":
            return .spacer
        case "divider":
            return .divider
        case "button":
            return (try? container.decode(ButtonNodeData.self, forKey: key)).map(WidgetNode.button) ?? .unknown
        case "date":
            return (try? container.decode(DateNodeData.self, forKey: key)).map(WidgetNode.date) ?? .unknown
        default:
            return .unknown
        }
    }

    public func encode(to encoder: Encoder) throws {
        var tag = encoder.container(keyedBy: TagKey.self)
        switch self {
        case .stack(let d):
            try tag.encode("Stack", forKey: .type)
            try d.encode(to: encoder)
        case .text(let d):
            try tag.encode("Text", forKey: .type)
            try d.encode(to: encoder)
        case .metric(let d):
            try tag.encode("Metric", forKey: .type)
            try d.encode(to: encoder)
        case .gauge(let d):
            try tag.encode("Gauge", forKey: .type)
            try d.encode(to: encoder)
        case .sparkline(let d):
            try tag.encode("Sparkline", forKey: .type)
            try d.encode(to: encoder)
        case .list(let d):
            try tag.encode("List", forKey: .type)
            try d.encode(to: encoder)
        case .symbol(let d):
            try tag.encode("Symbol", forKey: .type)
            try d.encode(to: encoder)
        case .spacer:
            try tag.encode("Spacer", forKey: .type)
        case .divider:
            try tag.encode("Divider", forKey: .type)
        case .button(let d):
            try tag.encode("Button", forKey: .type)
            try d.encode(to: encoder)
        case .date(let d):
            try tag.encode("Date", forKey: .type)
            try d.encode(to: encoder)
        case .unknown:
            try tag.encode("Unknown", forKey: .type)
        }
    }
}

// MARK: - RFC3339 Parsing

public enum WidgetDateParser {
    public static func parseRFC3339(_ raw: String) -> Date? {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return nil }
        let withFrac = ISO8601DateFormatter()
        withFrac.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        if let d = withFrac.date(from: trimmed) { return d }
        let plain = ISO8601DateFormatter()
        plain.formatOptions = [.withInternetDateTime]
        return plain.date(from: trimmed)
    }
}

// MARK: - Transport, Push Token, and Action Records

/// Persisted WidgetKit push token received from `WidgetPushHandler` / `WidgetCenter.currentPushInfo`.
public struct WidgetPushTokenRecord: Codable, Equatable, Sendable {
    public let token: String
    public let app: String
    public let topic: String
    public let sandbox: Bool
    public let widgetIds: [String]
    public let updatedAtMs: Int64

    enum CodingKeys: String, CodingKey {
        case token
        case app
        case topic
        case sandbox
        case widgetIds = "widget_ids"
        case updatedAtMs = "updated_at_ms"
    }

    public init(
        token: String,
        app: String = WidgetConstants.appBundleID,
        topic: String = WidgetConstants.widgetPushTopic,
        sandbox: Bool,
        widgetIds: [String] = [],
        updatedAtMs: Int64
    ) {
        self.token = token
        self.app = app
        self.topic = topic
        self.sandbox = sandbox
        self.widgetIds = widgetIds
        self.updatedAtMs = updatedAtMs
    }
}

/// Interactive `deck_action` queued when a user taps a widget button.
public struct QueuedWidgetAction: Codable, Equatable, Sendable {
    public let id: String
    public let requestId: String
    public let widgetId: String
    public let deck: String
    public let action: String
    public let args: [String: JSONValue]?
    public let createdAtMs: Int64

    enum CodingKeys: String, CodingKey {
        case id
        case requestId = "request_id"
        case widgetId = "widget_id"
        case deck
        case action
        case args
        case createdAtMs = "created_at_ms"
    }

    public init(
        id: String,
        requestId: String,
        widgetId: String,
        deck: String,
        action: String,
        args: [String: JSONValue]? = nil,
        createdAtMs: Int64
    ) {
        self.id = id
        self.requestId = requestId
        self.widgetId = widgetId
        self.deck = deck
        self.action = action
        self.args = args
        self.createdAtMs = createdAtMs
    }
}

/// Non-secret relay mailbox locator written to the App Group container.
public struct WidgetMailboxConfig: Codable, Equatable, Sendable {
    public let engineId: String
    public let deviceId: String
    public let relayUrl: String
    public let updatedAtMs: Int64

    enum CodingKeys: String, CodingKey {
        case engineId = "engine_id"
        case deviceId = "device_id"
        case relayUrl = "relay_url"
        case updatedAtMs = "updated_at_ms"
    }

    public init(engineId: String, deviceId: String, relayUrl: String, updatedAtMs: Int64) {
        self.engineId = engineId
        self.deviceId = deviceId
        self.relayUrl = relayUrl
        self.updatedAtMs = updatedAtMs
    }
}

/// Pairing credentials stored ONLY in the shared App Group Keychain (`$(AppIdentifierPrefix)io.theuth.ios`).
public struct WidgetMailboxCredentials: Codable, Equatable, Sendable {
    public let engineId: String
    public let deviceId: String
    public let devicePubB64: String
    public let devicePrivB64: String
    /// Optional explicit 32-byte symmetric key (base64url). When absent, derived via X25519 + HKDF-SHA256.
    public let mailboxKeyB64: String?
    /// Optional explicit bearer token for relay mailbox HTTP endpoints. When absent, derived via HKDF-SHA256.
    public let mailboxTokenB64: String?
    public let relayUrl: String

    enum CodingKeys: String, CodingKey {
        case engineId = "engine_id"
        case deviceId = "device_id"
        case devicePubB64 = "device_pub_b64"
        case devicePrivB64 = "device_priv_b64"
        case mailboxKeyB64 = "mailbox_key_b64"
        case mailboxTokenB64 = "mailbox_token_b64"
        case relayUrl = "relay_url"
    }

    public init(
        engineId: String,
        deviceId: String,
        devicePubB64: String,
        devicePrivB64: String,
        mailboxKeyB64: String? = nil,
        mailboxTokenB64: String? = nil,
        relayUrl: String
    ) {
        self.engineId = engineId
        self.deviceId = deviceId
        self.devicePubB64 = devicePubB64
        self.devicePrivB64 = devicePrivB64
        self.mailboxKeyB64 = mailboxKeyB64
        self.mailboxTokenB64 = mailboxTokenB64
        self.relayUrl = relayUrl
    }
}

/// Optimistic action feedback persisted briefly per widget so button taps feel immediate.
public struct WidgetActionFeedback: Codable, Equatable, Sendable {
    public let label: String
    public let recordedAtMs: Int64

    enum CodingKeys: String, CodingKey {
        case label
        case recordedAtMs = "recorded_at_ms"
    }

    public init(label: String, recordedAtMs: Int64) {
        self.label = label
        self.recordedAtMs = recordedAtMs
    }
}

/// Pending URL handoff record written by `OpenWidgetURLIntent` for iOS 17.4–17.x deep-link routing.
public struct PendingWidgetOpenURL: Codable, Equatable, Sendable {
    public let url: String
    public let createdAtMs: Int64

    enum CodingKeys: String, CodingKey {
        case url
        case createdAtMs = "created_at_ms"
    }

    public init(url: String, createdAtMs: Int64) {
        self.url = url
        self.createdAtMs = createdAtMs
    }
}

// MARK: - Sample Fixtures (Gallery, Previews, and Simulator Screenshots)

public struct WidgetSamplePair: Sendable {
    public let spec: WidgetSpec
    public let snapshot: WidgetSnapshot
}

public enum WidgetSampleFixtures {
    public static func all(now: Date = Date()) -> [WidgetSamplePair] {
        [
            nextMeeting(now: now),
            frontPageHeadline(now: now),
            costToday(now: now),
            taskCount(now: now),
        ]
    }

    public static func byId(_ id: String, now: Date = Date()) -> WidgetSamplePair? {
        all(now: now).first { $0.spec.id == id }
    }

    private static func iso(_ date: Date) -> String {
        let fmt = ISO8601DateFormatter()
        fmt.formatOptions = [.withInternetDateTime]
        return fmt.string(from: date)
    }

    /// 1. Next meeting: ticking relative countdown, brief notes, Join button.
    public static func nextMeeting(now: Date = Date()) -> WidgetSamplePair {
        let nowMs = Int64(now.timeIntervalSince1970 * 1000)
        let startsAt = now.addingTimeInterval(18 * 60)
        let layout: WidgetNode = .stack(StackNodeData(dir: .v, gap: 6, align: "leading", children: [
            .stack(StackNodeData(dir: .h, gap: 6, align: "center", children: [
                .symbol(SymbolNodeData(name: "calendar.badge.clock", tone: "accent")),
                .text(TextNodeData(text: "NEXT MEETING", style: .caption, tone: "muted", lines: 1)),
                .spacer,
                .date(DateNodeData(date: "{{meeting.starts_at}}", style: .relative)),
            ])),
            .text(TextNodeData(text: "{{meeting.title}}", style: .headline, tone: "default", lines: 2)),
            .text(TextNodeData(text: "{{meeting.room}} · {{meeting.attendees}}", style: .caption, tone: "muted", lines: 1)),
            .divider,
            .list(ListNodeData(items: .template("{{meeting.prep}}"), max: 2)),
            .spacer,
            .stack(StackNodeData(dir: .h, gap: 8, align: "center", children: [
                .button(ButtonNodeData(
                    label: "Join Call",
                    symbol: "video.fill",
                    intent: .openURL(url: "{{meeting.join_url}}")
                )),
                .spacer,
                .date(DateNodeData(date: "{{meeting.starts_at}}", style: .time)),
            ])),
        ]))

        let data: JSONValue = .object([
            "meeting": .object([
                "title": .string("Q4 Design Review · iOS Widgets"),
                "room": .string("Meet"),
                "attendees": .string("Sky, Priya, Ben"),
                "starts_at": .string(iso(startsAt)),
                "join_url": .string("theuth://meetings/mtg_q4_widgets"),
                "prep": .array([
                    .object(["title": .string("Share simulator screenshots"), "detail": .string("4 decks"), "tone": .string("accent")]),
                    .object(["title": .string("Confirm APNs widget topic"), "detail": .string("ready"), "tone": .string("success")]),
                ]),
            ]),
        ])

        let spec = WidgetSpec(
            id: "w_sample_next_meeting",
            name: "Next meeting",
            rev: 3,
            families: WidgetFamilyName.allCases,
            layout: layout,
            data: .deck(deck: "calendar-today", key: "meeting"),
            refresh: WidgetRefreshPolicy(minIntervalSecs: 900),
            tap: WidgetTapAction(open: "theuth://meetings/mtg_q4_widgets"),
            createdBy: "sess_sample",
            updatedMs: nowMs - 120_000
        )
        let snapshot = WidgetSnapshot(
            widgetId: spec.id,
            rev: spec.rev,
            generatedMs: nowMs - 120_000,
            layout: layout,
            data: data,
            staleAfterMs: 3_600_000,
            tap: spec.tap
        )
        return WidgetSamplePair(spec: spec, snapshot: snapshot)
    }

    /// 2. Front-page headline: theuth Front Page lead story + top picks.
    public static func frontPageHeadline(now: Date = Date()) -> WidgetSamplePair {
        let nowMs = Int64(now.timeIntervalSince1970 * 1000)
        let layout: WidgetNode = .stack(StackNodeData(dir: .v, gap: 6, align: "leading", children: [
            .stack(StackNodeData(dir: .h, gap: 6, align: "center", children: [
                .symbol(SymbolNodeData(name: "newspaper.fill", tone: "accent")),
                .text(TextNodeData(text: "FRONT PAGE", style: .caption, tone: "muted", lines: 1)),
                .spacer,
                .text(TextNodeData(text: "{{edition.label}}", style: .mono, tone: "muted", lines: 1)),
            ])),
            .text(TextNodeData(text: "{{lead.headline}}", style: .headline, tone: "default", lines: 2)),
            .text(TextNodeData(text: "{{lead.summary}}", style: .body, tone: "muted", lines: 2)),
            .divider,
            .list(ListNodeData(items: .template("{{stories}}"), max: 3)),
            .spacer,
            .button(ButtonNodeData(
                label: "Open Edition",
                symbol: "arrow.up.right",
                intent: .openURL(url: "theuth://decks/front-page")
            )),
        ]))

        let data: JSONValue = .object([
            "edition": .object(["label": .string("Morning · 14 sources")]),
            "lead": .object([
                "headline": .string("Apple opens WidgetKit push tokens for live deck sync"),
                "summary": .string("Declarative SwiftUI renderers now refresh from encrypted relay mailboxes."),
            ]),
            "stories": .array([
                .object(["title": .string("Rust 1.92 stabilizes async closures"), "detail": .string("HN"), "tone": .string("accent")]),
                .object(["title": .string("SQLite WAL2 lands in preview"), "detail": .string("Lobsters"), "tone": .string("default")]),
                .object(["title": .string("Local speech models hit 18x RTF"), "detail": .string("arXiv"), "tone": .string("success")]),
            ]),
        ])

        let spec = WidgetSpec(
            id: "w_sample_frontpage",
            name: "Front-page headline",
            rev: 5,
            families: WidgetFamilyName.allCases,
            layout: layout,
            data: .deck(deck: "front-page", key: "edition"),
            refresh: WidgetRefreshPolicy(minIntervalSecs: 1800),
            tap: WidgetTapAction(open: "theuth://decks/front-page"),
            createdBy: "sess_sample",
            updatedMs: nowMs - 360_000
        )
        let snapshot = WidgetSnapshot(
            widgetId: spec.id,
            rev: spec.rev,
            generatedMs: nowMs - 360_000,
            layout: layout,
            data: data,
            staleAfterMs: 3_600_000,
            tap: spec.tap
        )
        return WidgetSamplePair(spec: spec, snapshot: snapshot)
    }

    /// 3. Cost today: metric with trend delta, sparkline, budget gauge, and refresh deck action.
    public static func costToday(now: Date = Date()) -> WidgetSamplePair {
        let nowMs = Int64(now.timeIntervalSince1970 * 1000)
        let layout: WidgetNode = .stack(StackNodeData(dir: .v, gap: 6, align: "leading", children: [
            .stack(StackNodeData(dir: .h, gap: 6, align: "center", children: [
                .symbol(SymbolNodeData(name: "chart.line.uptrend.xyaxis", tone: "success")),
                .text(TextNodeData(text: "AGENT SPEND", style: .caption, tone: "muted", lines: 1)),
                .spacer,
                .text(TextNodeData(text: "{{cost.models}}", style: .mono, tone: "muted", lines: 1)),
            ])),
            .stack(StackNodeData(dir: .h, gap: 10, align: "bottom", children: [
                .metric(MetricNodeData(
                    label: "Today",
                    value: "{{cost.today}}",
                    delta: "{{cost.delta}}",
                    trend: "down"
                )),
                .spacer,
                .sparkline(SparklineNodeData(values: .template("{{cost.hourly}}"))),
            ])),
            .gauge(GaugeNodeData(
                value: .template("{{cost.budget_pct}}"),
                min: .number(0),
                max: .number(100),
                label: "Daily cap ($15.00)"
            )),
            .spacer,
            .button(ButtonNodeData(
                label: "Refresh",
                symbol: "arrow.clockwise",
                intent: .deckAction(deck: "agent-costs", action: "refresh", args: ["window": .string("today")])
            )),
        ]))

        let data: JSONValue = .object([
            "cost": .object([
                "today": .string("$4.82"),
                "delta": .string("-18% vs avg"),
                "models": .string("142 calls"),
                "budget_pct": .double(32.1),
                "hourly": .array([
                    .double(0.3), .double(0.45), .double(0.9), .double(0.62),
                    .double(1.15), .double(0.84), .double(0.56),
                ]),
            ]),
        ])

        let spec = WidgetSpec(
            id: "w_sample_cost_today",
            name: "Cost today",
            rev: 2,
            families: WidgetFamilyName.allCases,
            layout: layout,
            data: .deck(deck: "agent-costs", key: "cost"),
            refresh: WidgetRefreshPolicy(minIntervalSecs: 900),
            tap: WidgetTapAction(open: "theuth://costs"),
            createdBy: "sess_sample",
            updatedMs: nowMs - 240_000
        )
        let snapshot = WidgetSnapshot(
            widgetId: spec.id,
            rev: spec.rev,
            generatedMs: nowMs - 240_000,
            layout: layout,
            data: data,
            staleAfterMs: 3_600_000,
            tap: spec.tap
        )
        return WidgetSamplePair(spec: spec, snapshot: snapshot)
    }

    /// 4. Task count: active tasks metric, sprint gauge, top items list, and triage deck action.
    public static func taskCount(now: Date = Date()) -> WidgetSamplePair {
        let nowMs = Int64(now.timeIntervalSince1970 * 1000)
        let layout: WidgetNode = .stack(StackNodeData(dir: .v, gap: 6, align: "leading", children: [
            .stack(StackNodeData(dir: .h, gap: 6, align: "center", children: [
                .symbol(SymbolNodeData(name: "checklist", tone: "accent")),
                .text(TextNodeData(text: "TASKS", style: .caption, tone: "muted", lines: 1)),
                .spacer,
                .text(TextNodeData(text: "{{tasks.blocked}} blocked", style: .caption, tone: "warning", lines: 1)),
            ])),
            .stack(StackNodeData(dir: .h, gap: 10, align: "center", children: [
                .metric(MetricNodeData(
                    label: "Open",
                    value: "{{tasks.open}}",
                    delta: "{{tasks.done_today}} done",
                    trend: "up"
                )),
                .spacer,
                .gauge(GaugeNodeData(
                    value: .template("{{tasks.completed_pct}}"),
                    min: .number(0),
                    max: .number(100),
                    label: "Sprint"
                )),
            ])),
            .divider,
            .list(ListNodeData(items: .template("{{tasks.top}}"), max: 3)),
            .spacer,
            .button(ButtonNodeData(
                label: "Run Triage",
                symbol: "sparkles",
                intent: .deckAction(deck: "tasks-board", action: "triage", args: ["scope": .string("urgent")])
            )),
        ]))

        let data: JSONValue = .object([
            "tasks": .object([
                "open": .int(7),
                "done_today": .string("+4"),
                "blocked": .int(1),
                "completed_pct": .double(74.0),
                "top": .array([
                    .object(["title": .string("Ship iOS WidgetKit extension"), "detail": .string("T-821"), "tone": .string("accent")]),
                    .object(["title": .string("Verify APNs widget topic"), "detail": .string("blocked"), "tone": .string("danger")]),
                    .object(["title": .string("Merge front-page reliability"), "detail": .string("review"), "tone": .string("success")]),
                ]),
            ]),
        ])

        let spec = WidgetSpec(
            id: "w_sample_tasks",
            name: "Task count",
            rev: 4,
            families: WidgetFamilyName.allCases,
            layout: layout,
            data: .deck(deck: "tasks-board", key: "tasks"),
            refresh: WidgetRefreshPolicy(minIntervalSecs: 900),
            tap: WidgetTapAction(open: "theuth://tasks"),
            createdBy: "sess_sample",
            updatedMs: nowMs - 180_000
        )
        let snapshot = WidgetSnapshot(
            widgetId: spec.id,
            rev: spec.rev,
            generatedMs: nowMs - 180_000,
            layout: layout,
            data: data,
            staleAfterMs: 3_600_000,
            tap: spec.tap
        )
        return WidgetSamplePair(spec: spec, snapshot: snapshot)
    }

    /// Stale variant of Next meeting (generated 3 hours ago, `stale_after_ms` = 30 min) for stale-state previews.
    public static func staleExample(now: Date = Date()) -> WidgetSamplePair {
        let base = costToday(now: now)
        let threeHoursAgoMs = Int64(now.addingTimeInterval(-3 * 3600).timeIntervalSince1970 * 1000)
        let staleSnap = WidgetSnapshot(
            widgetId: base.snapshot.widgetId,
            rev: base.snapshot.rev,
            generatedMs: threeHoursAgoMs,
            layout: base.snapshot.layout,
            data: base.snapshot.data,
            staleAfterMs: 1_800_000,
            tap: base.snapshot.tap
        )
        return WidgetSamplePair(spec: base.spec, snapshot: staleSnap)
    }
}
