import Foundation
import CryptoKit

/// Lightweight HTTPS mailbox client used inside the WidgetKit extension (no iroh; tiny memory footprint).
///
/// Endpoints (documented in the cross-lane contract for `widgets-relay` and `widgets-engine`):
/// - `GET  <relay>/widgets/v1/mailbox/<device_id>/<widget_id>`  -> encrypted `WidgetSnapshot` (binary or JSON envelope)
/// - `GET  <relay>/widgets/v1/mailbox/<device_id>/specs`        -> encrypted `[WidgetSpec]` index
/// - `POST <relay>/widgets/v1/mailbox/<device_id>/actions`      -> encrypted `QueuedWidgetAction` uplink
public final class WidgetMailboxClient: @unchecked Sendable {
    public static let shared = WidgetMailboxClient()

    private let session: URLSession
    private let timeoutSecs: TimeInterval

    public init(timeoutSecs: TimeInterval = 8.0) {
        self.timeoutSecs = timeoutSecs
        let config = URLSessionConfiguration.ephemeral
        config.timeoutIntervalForRequest = timeoutSecs
        config.timeoutIntervalForResource = timeoutSecs + 2.0
        config.waitsForConnectivity = false
        config.requestCachePolicy = .reloadIgnoringLocalCacheData
        config.urlCache = nil
        self.session = URLSession(configuration: config)
    }

    /// Normalize a relay URL (accepts `https://`, `http://`, `wss://`, `ws://`, or bare `host[:port]`).
    public static func normalizedHTTPBase(_ raw: String) -> URL? {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return nil }
        var normalized = trimmed
        if normalized.hasPrefix("wss://") {
            normalized = "https://" + normalized.dropFirst("wss://".count)
        } else if normalized.hasPrefix("ws://") {
            normalized = "http://" + normalized.dropFirst("ws://".count)
        } else if !normalized.contains("://") {
            normalized = "https://" + normalized
        }
        while normalized.hasSuffix("/") {
            normalized.removeLast()
        }
        return URL(string: normalized)
    }

    /// Fetch and decrypt the latest `WidgetSnapshot` for `widgetId` from the relay mailbox.
    ///
    /// On success, persists the decrypted snapshot atomically to `store` and returns it.
    /// On `304 Not Modified`, offline, or missing credentials, falls back cleanly to the cached snapshot.
    public func fetchSnapshot(
        widgetId: String,
        store: WidgetAppGroupStore? = WidgetAppGroupStore.shared()
    ) async -> WidgetSnapshot? {
        let cached = store?.loadSnapshot(for: widgetId)

        guard (try? WidgetAppGroupStore.validateSegment(widgetId)) != nil,
              let creds = WidgetKeychainStore.load(),
              let base = Self.normalizedHTTPBase(creds.relayUrl),
              let keys = try? WidgetMailboxCrypto.resolveKeys(from: creds)
        else {
            return cached
        }

        let endpoint = base
            .appendingPathComponent("widgets")
            .appendingPathComponent("v1")
            .appendingPathComponent("mailbox")
            .appendingPathComponent(creds.deviceId)
            .appendingPathComponent(widgetId)

        var req = URLRequest(url: endpoint)
        req.httpMethod = "GET"
        req.timeoutInterval = timeoutSecs
        req.setValue("Bearer \(keys.authToken)", forHTTPHeaderField: "Authorization")
        req.setValue("application/octet-stream, application/json", forHTTPHeaderField: "Accept")
        req.setValue(creds.engineId, forHTTPHeaderField: "X-Theuth-Engine")
        if let cached {
            req.setValue(String(cached.rev), forHTTPHeaderField: "X-Widget-Rev")
            req.setValue(String(cached.generatedMs), forHTTPHeaderField: "X-Widget-Generated-Ms")
        }

        do {
            let (data, response) = try await session.data(for: req)
            guard let http = response as? HTTPURLResponse else {
                return cached
            }
            if http.statusCode == 304 {
                return cached
            }
            guard (200..<300).contains(http.statusCode), !data.isEmpty else {
                return cached
            }

            let plaintext = try WidgetMailboxCrypto.openEnvelope(
                data,
                key: keys.symmetricKey,
                expectedAAD: Data(widgetId.utf8)
            )
            let snapshot = try JSONDecoder().decode(WidgetSnapshot.self, from: plaintext)
            try? store?.saveSnapshot(snapshot)
            return snapshot
        } catch {
            return cached
        }
    }

    /// Fetch and decrypt the synced `[WidgetSpec]` list from the relay mailbox (updates App Group cache).
    @discardableResult
    public func fetchSpecsIndex(
        store: WidgetAppGroupStore? = WidgetAppGroupStore.shared()
    ) async -> [WidgetSpec]? {
        guard let creds = WidgetKeychainStore.load(),
              let base = Self.normalizedHTTPBase(creds.relayUrl),
              let keys = try? WidgetMailboxCrypto.resolveKeys(from: creds)
        else {
            return nil
        }

        let endpoint = base
            .appendingPathComponent("widgets")
            .appendingPathComponent("v1")
            .appendingPathComponent("mailbox")
            .appendingPathComponent(creds.deviceId)
            .appendingPathComponent("specs")

        var req = URLRequest(url: endpoint)
        req.httpMethod = "GET"
        req.timeoutInterval = timeoutSecs
        req.setValue("Bearer \(keys.authToken)", forHTTPHeaderField: "Authorization")
        req.setValue("application/octet-stream, application/json", forHTTPHeaderField: "Accept")
        req.setValue(creds.engineId, forHTTPHeaderField: "X-Theuth-Engine")

        do {
            let (data, response) = try await session.data(for: req)
            guard let http = response as? HTTPURLResponse,
                  (200..<300).contains(http.statusCode),
                  !data.isEmpty
            else {
                return nil
            }
            let plaintext = try WidgetMailboxCrypto.openEnvelope(
                data,
                key: keys.symmetricKey,
                expectedAAD: Data("specs".utf8)
            )
            let specs = try JSONDecoder().decode([WidgetSpec].self, from: plaintext)
            try? store?.saveSpecs(specs)
            return specs
        } catch {
            return nil
        }
    }

    /// Post an encrypted `deck_action` to the relay mailbox action uplink.
    /// Returns `true` if the relay accepted the action (2xx); `false` if the caller should queue it
    /// in the App Group for the main app's paired RPC client to drain.
    public func postAction(_ action: QueuedWidgetAction) async -> Bool {
        guard let creds = WidgetKeychainStore.load(),
              let base = Self.normalizedHTTPBase(creds.relayUrl),
              let keys = try? WidgetMailboxCrypto.resolveKeys(from: creds)
        else {
            return false
        }

        let endpoint = base
            .appendingPathComponent("widgets")
            .appendingPathComponent("v1")
            .appendingPathComponent("mailbox")
            .appendingPathComponent(creds.deviceId)
            .appendingPathComponent("actions")

        do {
            let plaintext = try JSONEncoder().encode(action)
            let body = try WidgetMailboxCrypto.sealBinary(
                plaintext: plaintext,
                key: keys.symmetricKey,
                aad: Data(action.widgetId.utf8)
            )
            var req = URLRequest(url: endpoint)
            req.httpMethod = "POST"
            req.timeoutInterval = timeoutSecs
            req.httpBody = body
            req.setValue("application/octet-stream", forHTTPHeaderField: "Content-Type")
            req.setValue("Bearer \(keys.authToken)", forHTTPHeaderField: "Authorization")
            req.setValue(creds.engineId, forHTTPHeaderField: "X-Theuth-Engine")
            req.setValue(action.requestId, forHTTPHeaderField: "X-Request-Id")

            let (_, response) = try await session.data(for: req)
            guard let http = response as? HTTPURLResponse else { return false }
            return (200..<300).contains(http.statusCode)
        } catch {
            return false
        }
    }
}
