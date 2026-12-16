import Foundation
import Security

/// Reads and writes `WidgetMailboxCredentials` in the shared Keychain access group
/// (`$(AppIdentifierPrefix)io.theuth.ios`) with `kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly`
/// so WidgetKit can decrypt mailbox snapshots while the device is locked after first unlock.
public enum WidgetKeychainStore {
    private static func baseQuery(accessGroup: String?) -> [String: Any] {
        var q: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: WidgetConstants.keychainService,
            kSecAttrAccount as String: WidgetConstants.keychainAccount,
        ]
        if let accessGroup, !accessGroup.isEmpty {
            q[kSecAttrAccessGroup as String] = accessGroup
        }
        return q
    }

    /// Resolve the shared Keychain access group if signed with a team prefix; returns nil in unsigned simulator builds.
    public static func resolvedAccessGroup() -> String? {
        if let prefix = Bundle.main.object(forInfoDictionaryKey: "AppIdentifierPrefix") as? String, !prefix.isEmpty {
            return "\(prefix)\(WidgetConstants.keychainAccessGroupSuffix)"
        }
        // Fallback: probe default shared team prefix from entitlements if present; else let iOS pick the first group.
        return nil
    }

    @discardableResult
    public static func save(_ credentials: WidgetMailboxCredentials) -> Bool {
        guard let data = try? JSONEncoder().encode(credentials) else { return false }
        return saveRawJSON(data)
    }

    @discardableResult
    public static func saveRawJSON(_ data: Data) -> Bool {
        let group = resolvedAccessGroup()
        if upsert(data: data, accessGroup: group) {
            return true
        }
        // Unsigned simulator fallback when keychain-access-groups entitlement is absent.
        if group != nil {
            return upsert(data: data, accessGroup: nil)
        }
        return false
    }

    private static func upsert(data: Data, accessGroup: String?) -> Bool {
        let query = baseQuery(accessGroup: accessGroup)
        let updateAttrs: [String: Any] = [
            kSecValueData as String: data,
            kSecAttrAccessible as String: kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly,
        ]
        let status = SecItemUpdate(query as CFDictionary, updateAttrs as CFDictionary)
        if status == errSecSuccess {
            return true
        }
        if status == errSecItemNotFound {
            var addQuery = query
            addQuery[kSecValueData as String] = data
            addQuery[kSecAttrAccessible as String] = kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
            let addStatus = SecItemAdd(addQuery as CFDictionary, nil)
            return addStatus == errSecSuccess
        }
        return false
    }

    public static func load() -> WidgetMailboxCredentials? {
        let group = resolvedAccessGroup()
        if let creds = load(accessGroup: group) {
            return creds
        }
        if group != nil {
            return load(accessGroup: nil)
        }
        return nil
    }

    private static func load(accessGroup: String?) -> WidgetMailboxCredentials? {
        var query = baseQuery(accessGroup: accessGroup)
        query[kSecReturnData as String] = true
        query[kSecMatchLimit as String] = kSecMatchLimitOne

        var result: AnyObject?
        let status = SecItemCopyMatching(query as CFDictionary, &result)
        guard status == errSecSuccess, let data = result as? Data else {
            return nil
        }
        return try? JSONDecoder().decode(WidgetMailboxCredentials.self, from: data)
    }

    @discardableResult
    public static func delete() -> Bool {
        let group = resolvedAccessGroup()
        let s1 = SecItemDelete(baseQuery(accessGroup: group) as CFDictionary)
        let s2 = group != nil ? SecItemDelete(baseQuery(accessGroup: nil) as CFDictionary) : errSecItemNotFound
        return s1 == errSecSuccess || s1 == errSecItemNotFound || s2 == errSecSuccess
    }
}
