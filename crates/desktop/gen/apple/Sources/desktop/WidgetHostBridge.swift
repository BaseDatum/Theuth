import Foundation
import Security
import WidgetKit

/// Objective-C visible bridge compiled into `desktop_iOS` and invoked safely from
/// `crates/desktop/src/ios_widgets.rs` via `AnyClass::get(c"TheuthWidgetBridge")`.
@objc(TheuthWidgetBridge)
public final class TheuthWidgetBridge: NSObject {
    private static let keychainService = "io.theuth.ios.widget-mailbox"
    private static let keychainAccount = "primary-mailbox-credentials"
    private static let keychainAccessGroupSuffix = "io.theuth.ios"

    @objc public static func reloadAll() {
        WidgetCenter.shared.reloadAllTimelines()
    }

    @objc public static func reloadKind(_ kind: NSString) {
        WidgetCenter.shared.reloadTimelines(ofKind: kind as String)
    }

    @objc public static func saveKeychainCredentials(_ jsonData: NSData) -> Bool {
        let data = jsonData as Data
        let group = resolvedAccessGroup()
        if upsert(data: data, accessGroup: group) {
            return true
        }
        if group != nil {
            return upsert(data: data, accessGroup: nil)
        }
        return false
    }

    @objc public static func deleteKeychainCredentials() -> Bool {
        let group = resolvedAccessGroup()
        let s1 = SecItemDelete(baseQuery(accessGroup: group) as CFDictionary)
        let s2 = group != nil ? SecItemDelete(baseQuery(accessGroup: nil) as CFDictionary) : errSecItemNotFound
        return s1 == errSecSuccess || s1 == errSecItemNotFound || s2 == errSecSuccess
    }

    /// Queries iOS 26 `WidgetCenter.shared.currentPushInfo` asynchronously and persists
    /// the hex token into `group.io.theuth.ios/widgets/push-token.json`.
    @objc public static func syncCurrentPushToken() {
        if #available(iOS 26.0, *) {
            Task {
                guard let info = await WidgetCenter.shared.currentPushInfo else { return }
                let hex = info.token.map { String(format: "%02x", $0) }.joined()
                guard !hex.isEmpty else { return }
                guard let container = FileManager.default.containerURL(
                    forSecurityApplicationGroupIdentifier: "group.io.theuth.ios"
                ) else { return }
                let widgetsDir = container.appendingPathComponent("widgets", isDirectory: true)
                try? FileManager.default.createDirectory(at: widgetsDir, withIntermediateDirectories: true)
                let target = widgetsDir.appendingPathComponent("push-token.json", isDirectory: false)
                #if DEBUG
                let sandbox = true
                #else
                let sandbox = false
                #endif
                let payload: [String: Any] = [
                    "token": hex,
                    "app": "io.theuth.ios",
                    "topic": "io.theuth.ios.push-type.widgets",
                    "sandbox": sandbox,
                    "widget_ids": [] as [String],
                    "updated_at_ms": Int64(Date().timeIntervalSince1970 * 1000),
                ]
                guard let data = try? JSONSerialization.data(withJSONObject: payload, options: [.sortedKeys]) else {
                    return
                }
                let tmp = widgetsDir.appendingPathComponent(".push-token.\(UUID().uuidString).tmp")
                try? data.write(to: tmp, options: [.completeFileProtectionUntilFirstUserAuthentication])
                if FileManager.default.fileExists(atPath: target.path) {
                    _ = try? FileManager.default.replaceItemAt(target, withItemAt: tmp)
                } else {
                    try? FileManager.default.moveItem(at: tmp, to: target)
                }
                let center = CFNotificationCenterGetDarwinNotifyCenter()
                CFNotificationCenterPostNotification(
                    center,
                    CFNotificationName("io.theuth.ios.widgetPushTokenUpdated" as CFString),
                    nil,
                    nil,
                    true
                )
            }
        }
    }

    private static func resolvedAccessGroup() -> String? {
        if let prefix = Bundle.main.object(forInfoDictionaryKey: "AppIdentifierPrefix") as? String, !prefix.isEmpty {
            return "\(prefix)\(keychainAccessGroupSuffix)"
        }
        return nil
    }

    private static func baseQuery(accessGroup: String?) -> [String: Any] {
        var q: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: keychainService,
            kSecAttrAccount as String: keychainAccount,
        ]
        if let accessGroup, !accessGroup.isEmpty {
            q[kSecAttrAccessGroup as String] = accessGroup
        }
        return q
    }

    private static func upsert(data: Data, accessGroup: String?) -> Bool {
        let query = baseQuery(accessGroup: accessGroup)
        let attrs: [String: Any] = [
            kSecValueData as String: data,
            kSecAttrAccessible as String: kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly,
        ]
        let status = SecItemUpdate(query as CFDictionary, attrs as CFDictionary)
        if status == errSecSuccess {
            return true
        }
        if status == errSecItemNotFound {
            var addQuery = query
            addQuery[kSecValueData as String] = data
            addQuery[kSecAttrAccessible as String] = kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
            return SecItemAdd(addQuery as CFDictionary, nil) == errSecSuccess
        }
        return false
    }
}
