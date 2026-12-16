import Foundation
import CoreFoundation

public enum WidgetStoreError: Error, Equatable {
    case appGroupUnavailable(String)
    case invalidSegment(String)
}

/// Atomic App Group persistence shared between `WidgetExtension` and `crates/desktop/src/ios_widgets.rs`.
///
/// Directory layout under `<group.io.theuth.ios>/widgets/`:
/// - `specs.json`                        synced `[WidgetSpec]` from the engine
/// - `snapshots/<widget_id>.json`        last-good `WidgetSnapshot` per widget
/// - `push-token.json`                   latest `WidgetPushTokenRecord` from `WidgetPushHandler`
/// - `mailbox-config.json`               non-secret `WidgetMailboxConfig` (engine_id, device_id, relay_url)
/// - `pending-actions/<ts>-<id>.json`    queued `deck_action` intents awaiting main-app RPC drain
/// - `pending-open-url.json`             queued `open_url` target for iOS 17.4–17.x handoff
/// - `action-feedback/<widget_id>.json`  short-lived optimistic feedback label after button tap
public final class WidgetAppGroupStore: @unchecked Sendable {
    public let containerURL: URL
    public let rootURL: URL
    public let snapshotsDirURL: URL
    public let pendingActionsDirURL: URL
    public let actionFeedbackDirURL: URL
    public let specsFileURL: URL
    public let pushTokenFileURL: URL
    public let mailboxConfigFileURL: URL
    public let pendingOpenURLFileURL: URL

    private let fileManager: FileManager

    public init(containerURL: URL, fileManager: FileManager = .default) {
        self.containerURL = containerURL
        self.fileManager = fileManager
        self.rootURL = containerURL.appendingPathComponent(WidgetConstants.widgetsDirName, isDirectory: true)
        self.snapshotsDirURL = rootURL.appendingPathComponent(WidgetConstants.snapshotsDirName, isDirectory: true)
        self.pendingActionsDirURL = rootURL.appendingPathComponent(WidgetConstants.pendingActionsDirName, isDirectory: true)
        self.actionFeedbackDirURL = rootURL.appendingPathComponent(WidgetConstants.actionFeedbackDirName, isDirectory: true)
        self.specsFileURL = rootURL.appendingPathComponent(WidgetConstants.specsFileName, isDirectory: false)
        self.pushTokenFileURL = rootURL.appendingPathComponent(WidgetConstants.pushTokenFileName, isDirectory: false)
        self.mailboxConfigFileURL = rootURL.appendingPathComponent(WidgetConstants.mailboxConfigFileName, isDirectory: false)
        self.pendingOpenURLFileURL = rootURL.appendingPathComponent(WidgetConstants.pendingOpenURLFileName, isDirectory: false)
    }

    public static func shared(fileManager: FileManager = .default) -> WidgetAppGroupStore? {
        guard let url = fileManager.containerURL(forSecurityApplicationGroupIdentifier: WidgetConstants.appGroupID) else {
            return nil
        }
        return WidgetAppGroupStore(containerURL: url, fileManager: fileManager)
    }

    public static func validateSegment(_ seg: String) throws {
        if seg.isEmpty
            || seg == "."
            || seg == ".."
            || seg.hasPrefix(".")
            || seg.contains("/")
            || seg.contains("\\")
            || seg.contains("\0")
        {
            throw WidgetStoreError.invalidSegment(seg)
        }
    }

    private func ensureDir(_ url: URL) throws {
        if !fileManager.fileExists(atPath: url.path) {
            try fileManager.createDirectory(at: url, withIntermediateDirectories: true)
        }
    }

    private func writeAtomic(_ data: Data, to targetURL: URL) throws {
        let dir = targetURL.deletingLastPathComponent()
        try ensureDir(dir)
        let tmp = dir.appendingPathComponent(".\(targetURL.lastPathComponent).\(UUID().uuidString).tmp")
        #if os(iOS)
        try data.write(to: tmp, options: [.completeFileProtectionUntilFirstUserAuthentication])
        #else
        try data.write(to: tmp, options: [.atomic])
        #endif
        if fileManager.fileExists(atPath: targetURL.path) {
            _ = try fileManager.replaceItemAt(targetURL, withItemAt: tmp)
        } else {
            try fileManager.moveItem(at: tmp, to: targetURL)
        }
    }

    // MARK: - Specs

    public func loadSpecs() -> [WidgetSpec] {
        guard let data = try? Data(contentsOf: specsFileURL),
              let specs = try? JSONDecoder().decode([WidgetSpec].self, from: data)
        else {
            return []
        }
        return specs
    }

    public func saveSpecs(_ specs: [WidgetSpec]) throws {
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys]
        let data = try encoder.encode(specs)
        try writeAtomic(data, to: specsFileURL)
    }

    public func spec(for widgetId: String) -> WidgetSpec? {
        loadSpecs().first { $0.id == widgetId }
    }

    // MARK: - Snapshots

    public func snapshotFileURL(for widgetId: String) throws -> URL {
        try Self.validateSegment(widgetId)
        return snapshotsDirURL.appendingPathComponent("\(widgetId).json", isDirectory: false)
    }

    public func loadSnapshot(for widgetId: String) -> WidgetSnapshot? {
        guard let url = try? snapshotFileURL(for: widgetId),
              let data = try? Data(contentsOf: url),
              let snapshot = try? JSONDecoder().decode(WidgetSnapshot.self, from: data)
        else {
            return nil
        }
        return snapshot
    }

    public func saveSnapshot(_ snapshot: WidgetSnapshot) throws {
        let url = try snapshotFileURL(for: snapshot.widgetId)
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys]
        let data = try encoder.encode(snapshot)
        try writeAtomic(data, to: url)
    }

    // MARK: - Push Token

    public func loadPushToken() -> WidgetPushTokenRecord? {
        guard let data = try? Data(contentsOf: pushTokenFileURL) else { return nil }
        return try? JSONDecoder().decode(WidgetPushTokenRecord.self, from: data)
    }

    public func savePushToken(_ record: WidgetPushTokenRecord) throws {
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys]
        let data = try encoder.encode(record)
        try writeAtomic(data, to: pushTokenFileURL)
        Self.postDarwinNotification(WidgetConstants.darwinPushTokenUpdated)
    }

    // MARK: - Mailbox Config

    public func loadMailboxConfig() -> WidgetMailboxConfig? {
        guard let data = try? Data(contentsOf: mailboxConfigFileURL) else { return nil }
        return try? JSONDecoder().decode(WidgetMailboxConfig.self, from: data)
    }

    public func saveMailboxConfig(_ config: WidgetMailboxConfig) throws {
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys]
        let data = try encoder.encode(config)
        try writeAtomic(data, to: mailboxConfigFileURL)
    }

    // MARK: - Pending Deck Actions

    @discardableResult
    public func enqueueAction(_ action: QueuedWidgetAction) throws -> URL {
        try Self.validateSegment(action.id)
        try ensureDir(pendingActionsDirURL)
        let ts = String(format: "%013lld", max(0, action.createdAtMs))
        let fileURL = pendingActionsDirURL.appendingPathComponent("\(ts)-\(action.id).json", isDirectory: false)
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys]
        let data = try encoder.encode(action)
        try writeAtomic(data, to: fileURL)
        Self.postDarwinNotification(WidgetConstants.darwinActionQueued)
        return fileURL
    }

    public func listPendingActions() -> [QueuedWidgetAction] {
        guard let names = try? fileManager.contentsOfDirectory(atPath: pendingActionsDirURL.path) else {
            return []
        }
        let sorted = names.filter { !$0.hasPrefix(".") && $0.hasSuffix(".json") }.sorted()
        var actions: [QueuedWidgetAction] = []
        for name in sorted {
            let url = pendingActionsDirURL.appendingPathComponent(name, isDirectory: false)
            if let data = try? Data(contentsOf: url),
               let item = try? JSONDecoder().decode(QueuedWidgetAction.self, from: data) {
                actions.append(item)
            }
        }
        return actions.sorted {
            if $0.createdAtMs != $1.createdAtMs { return $0.createdAtMs < $1.createdAtMs }
            return $0.id < $1.id
        }
    }

    @discardableResult
    public func ackAction(id: String) throws -> Bool {
        try Self.validateSegment(id)
        guard let names = try? fileManager.contentsOfDirectory(atPath: pendingActionsDirURL.path) else {
            return false
        }
        var removed = false
        let suffix = "-\(id).json"
        let exact = "\(id).json"
        for name in names where name == exact || name.hasSuffix(suffix) {
            let url = pendingActionsDirURL.appendingPathComponent(name, isDirectory: false)
            if fileManager.fileExists(atPath: url.path) {
                try fileManager.removeItem(at: url)
                removed = true
            }
        }
        return removed
    }

    // MARK: - Pending Open URL (iOS 17 fallback)

    public func writePendingOpenURL(_ urlString: String, nowMs: Int64 = Int64(Date().timeIntervalSince1970 * 1000)) throws {
        let record = PendingWidgetOpenURL(url: urlString, createdAtMs: nowMs)
        let data = try JSONEncoder().encode(record)
        try writeAtomic(data, to: pendingOpenURLFileURL)
        Self.postDarwinNotification(WidgetConstants.darwinOpenURL)
    }

    public func takePendingOpenURL() -> PendingWidgetOpenURL? {
        guard let data = try? Data(contentsOf: pendingOpenURLFileURL),
              let record = try? JSONDecoder().decode(PendingWidgetOpenURL.self, from: data)
        else {
            return nil
        }
        try? fileManager.removeItem(at: pendingOpenURLFileURL)
        return record
    }

    // MARK: - Optimistic Action Feedback

    public func saveActionFeedback(widgetId: String, label: String, nowMs: Int64 = Int64(Date().timeIntervalSince1970 * 1000)) {
        guard (try? Self.validateSegment(widgetId)) != nil else { return }
        let url = actionFeedbackDirURL.appendingPathComponent("\(widgetId).json", isDirectory: false)
        let feedback = WidgetActionFeedback(label: label, recordedAtMs: nowMs)
        if let data = try? JSONEncoder().encode(feedback) {
            try? writeAtomic(data, to: url)
        }
    }

    /// Returns feedback only while recent (< 20 seconds old) so the badge clears cleanly on next tick.
    public func recentActionFeedback(widgetId: String, nowMs: Int64 = Int64(Date().timeIntervalSince1970 * 1000), maxAgeMs: Int64 = 20_000) -> String? {
        guard (try? Self.validateSegment(widgetId)) != nil else { return nil }
        let url = actionFeedbackDirURL.appendingPathComponent("\(widgetId).json", isDirectory: false)
        guard let data = try? Data(contentsOf: url),
              let fb = try? JSONDecoder().decode(WidgetActionFeedback.self, from: data)
        else {
            return nil
        }
        guard nowMs >= fb.recordedAtMs, (nowMs - fb.recordedAtMs) <= maxAgeMs else { return nil }
        return fb.label
    }

    // MARK: - Darwin Notifications

    public static func postDarwinNotification(_ name: String) {
        let center = CFNotificationCenterGetDarwinNotifyCenter()
        CFNotificationCenterPostNotification(
            center,
            CFNotificationName(name as CFString),
            nil,
            nil,
            true
        )
    }
}
