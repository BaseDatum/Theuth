import CryptoKit
import Foundation

/// Shared constants matching `desktop_iOS.entitlements`, `WidgetExtension`, and the push contract.
public enum NotificationExtensionConstants {
    public static let appGroupID = "group.io.theuth.ios"
    public static let keychainAccessGroupSuffix = "io.theuth.ios"
    public static let pushKeychainService = "io.theuth.ios.push-crypto"
    public static let pushKeychainAccount = "primary-push-credentials"
    public static let widgetKeychainService = "io.theuth.ios.widget-mailbox"
    public static let widgetKeychainAccount = "primary-mailbox-credentials"

    public static let categoryResponseReady = "theuth.response_ready"
    public static let categoryNeedsYou = "theuth.needs_you"
    public static let categoryTurnFailed = "theuth.turn_failed"
}

/// Decryption material loaded from the shared Keychain access group.
public struct NotificationCryptoKeys: Equatable {
    /// Optional 32-byte symmetric key (ChaCha20-Poly1305 / AES-256-GCM).
    public var symmetricKey: Data?
    /// Optional 32-byte Curve25519 (X25519) private key for sealed ephemeral push envelopes.
    public var x25519PrivateKey: Data?

    public init(symmetricKey: Data? = nil, x25519PrivateKey: Data? = nil) {
        self.symmetricKey = symmetricKey
        self.x25519PrivateKey = x25519PrivateKey
    }
}

/// Platform-neutral notification content snapshot processed by `NotificationPayloadProcessor`.
public struct MutableNotificationSnapshot {
    public var title: String
    public var subtitle: String
    public var body: String
    public var categoryIdentifier: String
    public var threadIdentifier: String
    public var userInfo: [String: Any]

    public init(
        title: String = "",
        subtitle: String = "",
        body: String = "",
        categoryIdentifier: String = "",
        threadIdentifier: String = "",
        userInfo: [String: Any] = [:]
    ) {
        self.title = title
        self.subtitle = subtitle
        self.body = body
        self.categoryIdentifier = categoryIdentifier
        self.threadIdentifier = threadIdentifier
        self.userInfo = userInfo
    }
}

public enum NotificationDecryptError: Error, Equatable {
    case missingKey
    case invalidEncoding
    case unsupportedVersion(Int)
    case decryptionFailed
}

/// Decrypted rich notification payload placed inside an encrypted APNs field.
public struct DecryptedNotificationPayload: Codable, Equatable {
    public var title: String?
    public var subtitle: String?
    public var body: String?
    public var category: String?
    public var threadId: String?
    public var theuth: TheuthMeta?

    public struct TheuthMeta: Codable, Equatable {
        public var session: String?
        public var turn: String?
        public var attention: String?
        public var engine: String?

        public init(session: String? = nil, turn: String? = nil, attention: String? = nil, engine: String? = nil) {
            self.session = session
            self.turn = turn
            self.attention = attention
            self.engine = engine
        }

        public init(from decoder: Decoder) throws {
            let c = try decoder.container(keyedBy: CodingKeys.self)
            session = try c.decodeIfPresent(String.self, forKey: .session)
            if let s = try? c.decodeIfPresent(String.self, forKey: .turn) {
                turn = s
            } else if let n = try? c.decodeIfPresent(Int64.self, forKey: .turn) {
                turn = String(n)
            } else {
                turn = nil
            }
            attention = try c.decodeIfPresent(String.self, forKey: .attention)
            engine = try c.decodeIfPresent(String.self, forKey: .engine)
        }
    }

    enum CodingKeys: String, CodingKey {
        case title
        case subtitle
        case body
        case category
        case threadId = "thread_id"
        case theuth
    }
}

private struct JSONEncryptedEnvelope: Decodable {
    let v: Int
    let alg: String?
    let epk: String?
    let salt: String?
    let info: String?
    let nonce: String
    let ciphertext: String
    let aad: String?
}

/// Processes incoming APNs alert payloads inside `NotificationServiceExtension`.
///
/// - When an encrypted field (`theuth_enc`, `enc`, `encrypted`, or `theuth.enc`) is present,
///   decrypts it using keys from the shared Keychain access group and fills `title`, `subtitle`,
///   `body`, `categoryIdentifier`, `threadIdentifier`, and `userInfo["theuth"]`.
/// - When no encrypted field is present (plaintext push), passes the alert through untouched
///   while ensuring `threadIdentifier` is grouped per session id when `theuth.session` exists.
/// - Never drops a notification on decryption error; falls back to the original content.
public enum NotificationPayloadProcessor {
    private static let envelopeVersion: UInt8 = 1
    private static let defaultHkdfInfo = Data("theuth-push-v1".utf8)

    public static func base64URLDecode(_ input: String) -> Data? {
        var s = input
            .trimmingCharacters(in: .whitespacesAndNewlines)
            .replacingOccurrences(of: "-", with: "+")
            .replacingOccurrences(of: "_", with: "/")
        let rem = s.count % 4
        if rem > 0 {
            s.append(String(repeating: "=", count: 4 - rem))
        }
        return Data(base64Encoded: s)
    }

    public static func base64URLEncode(_ data: Data) -> String {
        data.base64EncodedString()
            .replacingOccurrences(of: "+", with: "-")
            .replacingOccurrences(of: "/", with: "_")
            .replacingOccurrences(of: "=", with: "")
    }

    /// Seal a plaintext payload into a v1 JSON ChaCha20-Poly1305 envelope (used by tests & tooling).
    public static func sealJSONEnvelope(
        plaintext: Data,
        symmetricKey: Data,
        aad: String? = nil,
        alg: String = "chacha20-poly1305"
    ) throws -> Data {
        guard symmetricKey.count == 32 else { throw NotificationDecryptError.missingKey }
        let key = SymmetricKey(data: symmetricKey)
        let aadData = aad.map { Data($0.utf8) } ?? Data()
        let nonceBytes: Data
        let ctAndTag: Data

        if alg.lowercased() == "aes-256-gcm" {
            let nonce = AES.GCM.Nonce()
            let sealed = try AES.GCM.seal(plaintext, using: key, nonce: nonce, authenticating: aadData)
            nonceBytes = Data(nonce)
            ctAndTag = sealed.ciphertext + sealed.tag
        } else {
            let nonce = ChaChaPoly.Nonce()
            let sealed = try ChaChaPoly.seal(plaintext, using: key, nonce: nonce, authenticating: aadData)
            nonceBytes = Data(nonce)
            ctAndTag = sealed.ciphertext + sealed.tag
        }

        var obj: [String: Any] = [
            "v": Int(envelopeVersion),
            "alg": alg,
            "nonce": base64URLEncode(nonceBytes),
            "ciphertext": base64URLEncode(ctAndTag),
        ]
        if let aad {
            obj["aad"] = aad
        }
        return try JSONSerialization.data(withJSONObject: obj, options: [])
    }

    /// Seal a plaintext payload into a v1 binary ChaCha20-Poly1305 envelope (`0x01 || nonce(12) || ct || tag(16)`).
    public static func sealBinaryEnvelope(plaintext: Data, symmetricKey: Data) throws -> Data {
        guard symmetricKey.count == 32 else { throw NotificationDecryptError.missingKey }
        let key = SymmetricKey(data: symmetricKey)
        let sealed = try ChaChaPoly.seal(plaintext, using: key)
        var out = Data([envelopeVersion])
        out.append(sealed.combined)
        return out
    }

    /// Seal a plaintext payload to a recipient X25519 public key using ephemeral X25519 + HKDF-SHA256 + ChaCha20-Poly1305.
    public static func sealEphemeralX25519JSON(
        plaintext: Data,
        recipientPublicKey: Data,
        aad: String? = nil
    ) throws -> Data {
        let recip = try Curve25519.KeyAgreement.PublicKey(rawRepresentation: recipientPublicKey)
        let eph = Curve25519.KeyAgreement.PrivateKey()
        let shared = try eph.sharedSecretFromKeyAgreement(with: recip)
        let symKey = shared.hkdfDerivedSymmetricKey(
            using: SHA256.self,
            salt: Data(),
            sharedInfo: defaultHkdfInfo,
            outputByteCount: 32
        )
        let aadData = aad.map { Data($0.utf8) } ?? Data()
        let nonce = ChaChaPoly.Nonce()
        let sealed = try ChaChaPoly.seal(plaintext, using: symKey, nonce: nonce, authenticating: aadData)
        var obj: [String: Any] = [
            "v": Int(envelopeVersion),
            "alg": "x25519-chacha20-poly1305",
            "epk": base64URLEncode(eph.publicKey.rawRepresentation),
            "nonce": base64URLEncode(Data(nonce)),
            "ciphertext": base64URLEncode(sealed.ciphertext + sealed.tag),
        ]
        if let aad {
            obj["aad"] = aad
        }
        return try JSONSerialization.data(withJSONObject: obj, options: [])
    }

    /// Decrypt either a JSON envelope (symmetric or ephemeral X25519) or a binary v1 ChaChaPoly envelope.
    public static func openEnvelope(_ rawData: Data, keys: NotificationCryptoKeys) throws -> Data {
        if let firstNonWS = rawData.first(where: { $0 != 0x20 && $0 != 0x09 && $0 != 0x0A && $0 != 0x0D }),
           firstNonWS == UInt8(ascii: "{") {
            return try openJSONEnvelope(rawData, keys: keys)
        }
        return try openBinaryEnvelope(rawData, keys: keys)
    }

    private static func openBinaryEnvelope(_ rawData: Data, keys: NotificationCryptoKeys) throws -> Data {
        guard let symBytes = keys.symmetricKey, symBytes.count == 32 else {
            throw NotificationDecryptError.missingKey
        }
        guard rawData.count >= 1 + 12 + 16 else {
            throw NotificationDecryptError.invalidEncoding
        }
        let version = rawData[rawData.startIndex]
        guard version == envelopeVersion else {
            throw NotificationDecryptError.unsupportedVersion(Int(version))
        }
        let combined = rawData.subdata(in: (rawData.startIndex + 1)..<rawData.endIndex)
        do {
            let box = try ChaChaPoly.SealedBox(combined: combined)
            return try ChaChaPoly.open(box, using: SymmetricKey(data: symBytes))
        } catch {
            throw NotificationDecryptError.decryptionFailed
        }
    }

    private static func openJSONEnvelope(_ rawData: Data, keys: NotificationCryptoKeys) throws -> Data {
        let env: JSONEncryptedEnvelope
        do {
            env = try JSONDecoder().decode(JSONEncryptedEnvelope.self, from: rawData)
        } catch {
            throw NotificationDecryptError.invalidEncoding
        }
        guard env.v == Int(envelopeVersion) else {
            throw NotificationDecryptError.unsupportedVersion(env.v)
        }
        guard let nonceBytes = base64URLDecode(env.nonce),
              let ctAndTag = base64URLDecode(env.ciphertext),
              nonceBytes.count == 12,
              ctAndTag.count >= 16
        else {
            throw NotificationDecryptError.invalidEncoding
        }
        let ciphertext = ctAndTag.prefix(ctAndTag.count - 16)
        let tag = ctAndTag.suffix(16)
        let aadData = env.aad.map { Data($0.utf8) } ?? Data()

        let key: SymmetricKey
        if let epkB64 = env.epk, !epkB64.isEmpty {
            guard let privBytes = keys.x25519PrivateKey, privBytes.count == 32 else {
                throw NotificationDecryptError.missingKey
            }
            guard let epkBytes = base64URLDecode(epkB64) else {
                throw NotificationDecryptError.invalidEncoding
            }
            do {
                let priv = try Curve25519.KeyAgreement.PrivateKey(rawRepresentation: privBytes)
                let pub = try Curve25519.KeyAgreement.PublicKey(rawRepresentation: epkBytes)
                let shared = try priv.sharedSecretFromKeyAgreement(with: pub)
                let saltData = env.salt.flatMap { base64URLDecode($0) } ?? Data()
                let infoData = env.info.map { Data($0.utf8) } ?? defaultHkdfInfo
                key = shared.hkdfDerivedSymmetricKey(
                    using: SHA256.self,
                    salt: saltData,
                    sharedInfo: infoData,
                    outputByteCount: 32
                )
            } catch {
                throw NotificationDecryptError.decryptionFailed
            }
        } else {
            guard let symBytes = keys.symmetricKey, symBytes.count == 32 else {
                throw NotificationDecryptError.missingKey
            }
            key = SymmetricKey(data: symBytes)
        }

        let alg = (env.alg ?? "chacha20-poly1305").lowercased()
        do {
            if alg == "aes-256-gcm" || alg == "aes256gcm" {
                let nonce = try AES.GCM.Nonce(data: nonceBytes)
                let box = try AES.GCM.SealedBox(nonce: nonce, ciphertext: ciphertext, tag: tag)
                return try AES.GCM.open(box, using: key, authenticating: aadData)
            } else {
                let nonce = try ChaChaPoly.Nonce(data: nonceBytes)
                let box = try ChaChaPoly.SealedBox(nonce: nonce, ciphertext: ciphertext, tag: tag)
                return try ChaChaPoly.open(box, using: key, authenticating: aadData)
            }
        } catch {
            throw NotificationDecryptError.decryptionFailed
        }
    }

    private static func extractEncryptedField(from userInfo: [String: Any]) -> Data? {
        let candidates: [Any?] = [
            userInfo["theuth_enc"],
            userInfo["enc"],
            userInfo["encrypted"],
            (userInfo["theuth"] as? [String: Any])?["enc"],
        ]
        for candidate in candidates {
            if let str = candidate as? String {
                let trimmed = str.trimmingCharacters(in: .whitespacesAndNewlines)
                if trimmed.isEmpty { continue }
                if trimmed.hasPrefix("{") {
                    return Data(trimmed.utf8)
                }
                if let decoded = base64URLDecode(trimmed) {
                    return decoded
                }
            } else if let dict = candidate as? [String: Any],
                      JSONSerialization.isValidJSONObject(dict),
                      let data = try? JSONSerialization.data(withJSONObject: dict, options: []) {
                return data
            }
        }
        return nil
    }

    /// Process a notification snapshot, decrypting any encrypted envelope and enriching thread grouping.
    public static func process(
        _ input: MutableNotificationSnapshot,
        keys: NotificationCryptoKeys?
    ) -> MutableNotificationSnapshot {
        var out = input

        if let encData = extractEncryptedField(from: out.userInfo), let keys {
            if let plaintext = try? openEnvelope(encData, keys: keys),
               let decoded = try? JSONDecoder().decode(DecryptedNotificationPayload.self, from: plaintext) {
                if let title = decoded.title, !title.isEmpty {
                    out.title = title
                }
                if let subtitle = decoded.subtitle, !subtitle.isEmpty {
                    out.subtitle = subtitle
                }
                if let body = decoded.body, !body.isEmpty {
                    out.body = body
                }
                if let category = decoded.category, !category.isEmpty {
                    out.categoryIdentifier = category
                }
                if let threadId = decoded.threadId, !threadId.isEmpty {
                    out.threadIdentifier = threadId
                }
                if let meta = decoded.theuth {
                    var existing = (out.userInfo["theuth"] as? [String: Any]) ?? [:]
                    if let s = meta.session, !s.isEmpty { existing["session"] = s }
                    if let t = meta.turn, !t.isEmpty { existing["turn"] = t }
                    if let a = meta.attention, !a.isEmpty { existing["attention"] = a }
                    if let e = meta.engine, !e.isEmpty { existing["engine"] = e }
                    out.userInfo["theuth"] = existing
                }
            }
        }

        // Ensure notifications group per chat session when `theuth.session` is present.
        if (out.threadIdentifier.isEmpty || out.threadIdentifier == "theuth"),
           let theuth = out.userInfo["theuth"] as? [String: Any],
           let session = theuth["session"] as? String,
           !session.isEmpty {
            out.threadIdentifier = session
        }

        return out
    }
}
