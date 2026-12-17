import Foundation
import Security
import UserNotifications

/// Notification Service Extension for decrypting encrypted APNs alert payloads and
/// ensuring per-session `threadIdentifier` grouping before iOS displays the banner.
final class NotificationService: UNNotificationServiceExtension {
    private var contentHandler: ((UNNotificationContent) -> Void)?
    private var bestAttemptContent: UNMutableNotificationContent?

    override func didReceive(
        _ request: UNNotificationRequest,
        withContentHandler contentHandler: @escaping (UNNotificationContent) -> Void
    ) {
        self.contentHandler = contentHandler
        guard let mutable = request.content.mutableCopy() as? UNMutableNotificationContent else {
            contentHandler(request.content)
            return
        }
        self.bestAttemptContent = mutable

        let keys = Self.loadSharedKeys()
        var stringUserInfo: [String: Any] = [:]
        for (k, v) in mutable.userInfo {
            if let keyStr = k as? String {
                stringUserInfo[keyStr] = v
            }
        }

        let snapshot = MutableNotificationSnapshot(
            title: mutable.title,
            subtitle: mutable.subtitle,
            body: mutable.body,
            categoryIdentifier: mutable.categoryIdentifier,
            threadIdentifier: mutable.threadIdentifier,
            userInfo: stringUserInfo
        )

        let processed = NotificationPayloadProcessor.process(snapshot, keys: keys)
        mutable.title = processed.title
        mutable.subtitle = processed.subtitle
        mutable.body = processed.body
        if !processed.categoryIdentifier.isEmpty {
            mutable.categoryIdentifier = processed.categoryIdentifier
        }
        if !processed.threadIdentifier.isEmpty {
            mutable.threadIdentifier = processed.threadIdentifier
        }
        mutable.userInfo = processed.userInfo

        contentHandler(mutable)
    }

    override func serviceExtensionTimeWillExpire() {
        if let contentHandler, let bestAttemptContent {
            contentHandler(bestAttemptContent)
        }
    }

    private struct SharedKeyRecord: Decodable {
        let pushKeyB64: String?
        let mailboxKeyB64: String?
        let devicePrivB64: String?
        let devicePrivateB64: String?

        enum CodingKeys: String, CodingKey {
            case pushKeyB64 = "push_key_b64"
            case mailboxKeyB64 = "mailbox_key_b64"
            case devicePrivB64 = "device_priv_b64"
            case devicePrivateB64 = "device_private_b64"
        }
    }

    private static func resolvedAccessGroup() -> String? {
        if let prefix = Bundle.main.object(forInfoDictionaryKey: "AppIdentifierPrefix") as? String,
           !prefix.isEmpty {
            return "\(prefix)\(NotificationExtensionConstants.keychainAccessGroupSuffix)"
        }
        return nil
    }

    private static func loadKeychainData(service: String, account: String, accessGroup: String?) -> Data? {
        var query: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: account,
            kSecReturnData as String: true,
            kSecMatchLimit as String: kSecMatchLimitOne,
        ]
        if let accessGroup, !accessGroup.isEmpty {
            query[kSecAttrAccessGroup as String] = accessGroup
        }
        var result: AnyObject?
        let status = SecItemCopyMatching(query as CFDictionary, &result)
        guard status == errSecSuccess, let data = result as? Data else {
            return nil
        }
        return data
    }

    /// Literal team-prefixed access group matching `NotificationServiceExtension.entitlements`
    /// and `WidgetExtension.entitlements` (tauri signs raw `.entitlements` without expanding `$(AppIdentifierPrefix)`).
    private static let literalTeamAccessGroup = "8H548FVL95.\(NotificationExtensionConstants.keychainAccessGroupSuffix)"

    private static func loadSharedKeys() -> NotificationCryptoKeys? {
        var groups: [String?] = []
        if let resolved = resolvedAccessGroup() {
            groups.append(resolved)
        }
        if !groups.contains(where: { $0 == literalTeamAccessGroup }) {
            groups.append(literalTeamAccessGroup)
        }
        groups.append(nil)

        let services: [(String, String)] = [
            (
                NotificationExtensionConstants.pushKeychainService,
                NotificationExtensionConstants.pushKeychainAccount
            ),
            (
                NotificationExtensionConstants.widgetKeychainService,
                NotificationExtensionConstants.widgetKeychainAccount
            ),
        ]

        var rawData: Data?
        outer: for (service, account) in services {
            for group in groups {
                if let found = loadKeychainData(service: service, account: account, accessGroup: group) {
                    rawData = found
                    break outer
                }
            }
        }

        guard let rawData,
              let rec = try? JSONDecoder().decode(SharedKeyRecord.self, from: rawData)
        else {
            return nil
        }
        let sym = (rec.pushKeyB64 ?? rec.mailboxKeyB64)
            .flatMap { NotificationPayloadProcessor.base64URLDecode($0) }
        let x25519 = (rec.devicePrivB64 ?? rec.devicePrivateB64)
            .flatMap { NotificationPayloadProcessor.base64URLDecode($0) }
        if sym == nil && x25519 == nil {
            return nil
        }
        return NotificationCryptoKeys(symmetricKey: sym, x25519PrivateKey: x25519)
    }
}
