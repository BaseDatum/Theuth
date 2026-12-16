import Foundation
import AppIntents
import CoreFoundation

/// Compiled into BOTH `WidgetExtension` and `desktop_iOS` so `openAppWhenRun = true`
/// launches the host app cleanly from every widget family (including `systemSmall` on iOS 17.4+).
///
/// Writes `pending-open-url.json` into `group.io.theuth.ios/widgets/` and posts the
/// `io.theuth.ios.widgetOpenURL` Darwin notification so `crates/desktop/src/ios_widgets.rs`
/// immediately routes `theuth://` links through `deep_link_route` (or opens external URLs).
public struct OpenWidgetURLIntent: AppIntent {
    public static var title: LocalizedStringResource = "Open in theuth"
    public static var description = IntentDescription("Opens a theuth link or URL from an agent widget.")
    public static var openAppWhenRun: Bool = true
    public static var isDiscoverable: Bool = false

    @Parameter(title: "URL")
    public var url: String

    public init() {
        self.url = ""
    }

    public init(url: String) {
        self.url = url
    }

    public func perform() async throws -> some IntentResult {
        let trimmed = url.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty,
              let container = FileManager.default.containerURL(forSecurityApplicationGroupIdentifier: "group.io.theuth.ios")
        else {
            return .result()
        }

        let widgetsDir = container.appendingPathComponent("widgets", isDirectory: true)
        try? FileManager.default.createDirectory(at: widgetsDir, withIntermediateDirectories: true)
        let target = widgetsDir.appendingPathComponent("pending-open-url.json", isDirectory: false)
        let payload: [String: Any] = [
            "url": trimmed,
            "created_at_ms": Int64(Date().timeIntervalSince1970 * 1000),
        ]
        if let data = try? JSONSerialization.data(withJSONObject: payload, options: []) {
            let tmp = widgetsDir.appendingPathComponent(".pending-open-url.\(UUID().uuidString).tmp")
            #if os(iOS)
            try? data.write(to: tmp, options: [.completeFileProtectionUntilFirstUserAuthentication])
            #else
            try? data.write(to: tmp, options: [.atomic])
            #endif
            if FileManager.default.fileExists(atPath: target.path) {
                _ = try? FileManager.default.replaceItemAt(target, withItemAt: tmp)
            } else {
                try? FileManager.default.moveItem(at: tmp, to: target)
            }
        }

        let center = CFNotificationCenterGetDarwinNotifyCenter()
        CFNotificationCenterPostNotification(
            center,
            CFNotificationName("io.theuth.ios.widgetOpenURL" as CFString),
            nil,
            nil,
            true
        )
        return .result()
    }
}
