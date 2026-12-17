import Foundation
import CryptoKit

public enum WidgetMailboxCipher: String, Codable, Equatable, Sendable {
    case chacha20Poly1305 = "chacha20poly1305"
    case aes256Gcm = "aes-256-gcm"
}

public enum WidgetCryptoError: Error, Equatable {
    case invalidBase64
    case invalidKeyLength(expected: Int, actual: Int)
    case unsupportedVersion(UInt8)
    case truncatedEnvelope
    case invalidCiphertext
    case decryptionFailed
}

/// JSON envelope format optionally returned by the relay mailbox (`application/json`).
public struct WidgetEncryptedEnvelope: Codable, Equatable, Sendable {
    public let v: Int
    public let alg: String?
    public let nonce: String
    public let ciphertext: String
    public let aad: String?

    public init(v: Int = 1, alg: String = WidgetMailboxCipher.chacha20Poly1305.rawValue, nonce: String, ciphertext: String, aad: String? = nil) {
        self.v = v
        self.alg = alg
        self.nonce = nonce
        self.ciphertext = ciphertext
        self.aad = aad
    }
}

/// End-to-end encryption & key derivation for the relay widget mailbox.
///
/// Key derivation (zero extra round-trips using the existing X25519 pairing keys):
/// - `shared_secret = X25519(device_priv, engine_pub)` (identical to `X25519(engine_priv, device_pub)`)
/// - `mailbox_key   = HKDF-SHA256(ikm: shared_secret, salt: "theuth-widget-v1", info: "theuth/widget-mailbox/v1", len: 32)`
/// - `mailbox_token = base64url(HKDF-SHA256(ikm: shared_secret, salt: "theuth-widget-v1", info: "theuth/widget-mailbox-auth/v1", len: 32))`
///
/// Wire formats supported for decryption:
/// 1. Binary envelope (`application/octet-stream`): `[version: 0x01][nonce: 12B][ciphertext || tag(16B)]` (ChaCha20-Poly1305)
/// 2. JSON envelope (`application/json`): `{ "v": 1, "alg": "chacha20poly1305" | "aes-256-gcm", "nonce": "<b64url>", "ciphertext": "<b64url>", "aad"?: "<str>" }`
public enum WidgetMailboxCrypto {
    public static let envelopeVersion: UInt8 = 1
    public static let hkdfSalt = Data("theuth-widget-v1".utf8)
    public static let hkdfMailboxKeyInfo = Data("theuth/widget-mailbox/v1".utf8)
    public static let hkdfMailboxAuthInfo = Data("theuth/widget-mailbox-auth/v1".utf8)

    public struct DerivedKeys {
        public let symmetricKey: SymmetricKey
        public let authToken: String
    }

    // MARK: - Base64URL helpers

    public static func base64URLEncode(_ data: Data) -> String {
        data.base64EncodedString()
            .replacingOccurrences(of: "+", with: "-")
            .replacingOccurrences(of: "/", with: "_")
            .replacingOccurrences(of: "=", with: "")
    }

    public static func base64URLDecode(_ raw: String) -> Data? {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return Data() }
        var b64 = trimmed
            .replacingOccurrences(of: "-", with: "+")
            .replacingOccurrences(of: "_", with: "/")
        let rem = b64.count % 4
        if rem == 2 {
            b64.append("==")
        } else if rem == 3 {
            b64.append("=")
        } else if rem == 1 {
            return nil
        }
        return Data(base64Encoded: b64)
    }

    // MARK: - Key Derivation

    /// Derive the 8-char `device_id` path segment (`base64url_nopad(device_pub)[..8]`),
    /// matching `link::devices::device_id` and `crates/desktop/ui/src/link/keys.ts`.
    public static func deviceId(devicePublicRaw: Data) -> String {
        String(base64URLEncode(devicePublicRaw).prefix(8))
    }

    public static func deriveKeys(devicePrivateRaw: Data, enginePublicRaw: Data) throws -> DerivedKeys {
        guard devicePrivateRaw.count == 32 else {
            throw WidgetCryptoError.invalidKeyLength(expected: 32, actual: devicePrivateRaw.count)
        }
        guard enginePublicRaw.count == 32 else {
            throw WidgetCryptoError.invalidKeyLength(expected: 32, actual: enginePublicRaw.count)
        }
        let priv = try Curve25519.KeyAgreement.PrivateKey(rawRepresentation: devicePrivateRaw)
        let pub = try Curve25519.KeyAgreement.PublicKey(rawRepresentation: enginePublicRaw)
        let shared = try priv.sharedSecretFromKeyAgreement(with: pub)

        let symKey = shared.hkdfDerivedSymmetricKey(
            using: SHA256.self,
            salt: hkdfSalt,
            sharedInfo: hkdfMailboxKeyInfo,
            outputByteCount: 32
        )
        let authKey = shared.hkdfDerivedSymmetricKey(
            using: SHA256.self,
            salt: hkdfSalt,
            sharedInfo: hkdfMailboxAuthInfo,
            outputByteCount: 32
        )
        let authBytes = authKey.withUnsafeBytes { Data($0) }
        return DerivedKeys(symmetricKey: symKey, authToken: base64URLEncode(authBytes))
    }

    public static func resolveKeys(from credentials: WidgetMailboxCredentials) throws -> DerivedKeys {
        // Explicit symmetric key + auth token override if engine provisioned dedicated keys.
        if let explicitKeyB64 = credentials.mailboxKeyB64, !explicitKeyB64.isEmpty {
            guard let keyBytes = base64URLDecode(explicitKeyB64) else {
                throw WidgetCryptoError.invalidBase64
            }
            guard keyBytes.count == 32 else {
                throw WidgetCryptoError.invalidKeyLength(expected: 32, actual: keyBytes.count)
            }
            let symKey = SymmetricKey(data: keyBytes)
            let token: String
            if let explicitToken = credentials.mailboxTokenB64, !explicitToken.isEmpty {
                token = explicitToken
            } else {
                let authKey = HKDF<SHA256>.deriveKey(
                    inputKeyMaterial: symKey,
                    salt: hkdfSalt,
                    info: hkdfMailboxAuthInfo,
                    outputByteCount: 32
                )
                token = base64URLEncode(authKey.withUnsafeBytes { Data($0) })
            }
            return DerivedKeys(symmetricKey: symKey, authToken: token)
        }

        // Standard path: derive directly from existing X25519 pairing keys.
        guard let devPriv = base64URLDecode(credentials.devicePrivB64),
              let engPub = base64URLDecode(credentials.engineId)
        else {
            throw WidgetCryptoError.invalidBase64
        }
        let derived = try deriveKeys(devicePrivateRaw: devPriv, enginePublicRaw: engPub)
        if let explicitToken = credentials.mailboxTokenB64, !explicitToken.isEmpty {
            return DerivedKeys(symmetricKey: derived.symmetricKey, authToken: explicitToken)
        }
        return derived
    }

    // MARK: - Seal / Open

    /// Seal plaintext into the compact binary envelope: `[0x01][12B nonce][ct][16B Poly1305 tag]`.
    public static func sealBinary(
        plaintext: Data,
        key: SymmetricKey,
        aad: Data = Data(),
        nonce: ChaChaPoly.Nonce? = nil
    ) throws -> Data {
        let sealed = try ChaChaPoly.seal(plaintext, using: key, nonce: nonce, authenticating: aad)
        var out = Data(capacity: 1 + 12 + sealed.ciphertext.count + 16)
        out.append(envelopeVersion)
        out.append(sealed.combined)
        return out
    }

    /// Seal plaintext into the JSON envelope format.
    public static func sealJSON(
        plaintext: Data,
        key: SymmetricKey,
        aad: String? = nil,
        cipher: WidgetMailboxCipher = .chacha20Poly1305
    ) throws -> Data {
        let aadData = aad.map { Data($0.utf8) } ?? Data()
        let nonceBytes: Data
        let ctAndTag: Data

        switch cipher {
        case .chacha20Poly1305:
            let sealed = try ChaChaPoly.seal(plaintext, using: key, authenticating: aadData)
            nonceBytes = Data(sealed.nonce)
            var combined = Data(capacity: sealed.ciphertext.count + sealed.tag.count)
            combined.append(sealed.ciphertext)
            combined.append(sealed.tag)
            ctAndTag = combined
        case .aes256Gcm:
            let sealed = try AES.GCM.seal(plaintext, using: key, authenticating: aadData)
            nonceBytes = Data(sealed.nonce)
            var combined = Data(capacity: sealed.ciphertext.count + sealed.tag.count)
            combined.append(sealed.ciphertext)
            combined.append(sealed.tag)
            ctAndTag = combined
        }

        let envelope = WidgetEncryptedEnvelope(
            v: Int(envelopeVersion),
            alg: cipher.rawValue,
            nonce: base64URLEncode(nonceBytes),
            ciphertext: base64URLEncode(ctAndTag),
            aad: aad
        )
        return try JSONEncoder().encode(envelope)
    }

    /// Decrypt either a JSON envelope or binary envelope returned from the relay mailbox.
    public static func openEnvelope(
        _ rawData: Data,
        key: SymmetricKey,
        expectedAAD: Data? = nil
    ) throws -> Data {
        // Detect JSON envelope by leading `{` (ignoring ASCII whitespace).
        if let firstNonWS = rawData.first(where: { $0 != 0x20 && $0 != 0x09 && $0 != 0x0A && $0 != 0x0D }),
           firstNonWS == UInt8(ascii: "{") {
            return try openJSONEnvelope(rawData, key: key, expectedAAD: expectedAAD)
        }
        return try openBinaryEnvelope(rawData, key: key, expectedAAD: expectedAAD)
    }

    public static func openBinaryEnvelope(
        _ rawData: Data,
        key: SymmetricKey,
        expectedAAD: Data? = nil
    ) throws -> Data {
        guard rawData.count >= 1 + 12 + 16 else {
            throw WidgetCryptoError.truncatedEnvelope
        }
        let version = rawData[rawData.startIndex]
        guard version == envelopeVersion else {
            throw WidgetCryptoError.unsupportedVersion(version)
        }
        let combined = rawData.subdata(in: (rawData.startIndex + 1)..<rawData.endIndex)
        let box = try ChaChaPoly.SealedBox(combined: combined)
        let primaryAAD = expectedAAD ?? Data()
        do {
            return try ChaChaPoly.open(box, using: key, authenticating: primaryAAD)
        } catch {
            // If caller passed a widget_id AAD but sender used empty AAD, retry with empty AAD
            // only when expectedAAD was non-empty; tampered ciphertexts still fail authentication.
            if !primaryAAD.isEmpty {
                do {
                    return try ChaChaPoly.open(box, using: key, authenticating: Data())
                } catch {
                    throw WidgetCryptoError.decryptionFailed
                }
            }
            throw WidgetCryptoError.decryptionFailed
        }
    }

    public static func openJSONEnvelope(
        _ rawData: Data,
        key: SymmetricKey,
        expectedAAD: Data? = nil
    ) throws -> Data {
        let env = try JSONDecoder().decode(WidgetEncryptedEnvelope.self, from: rawData)
        guard env.v == Int(envelopeVersion) else {
            throw WidgetCryptoError.unsupportedVersion(UInt8(clamping: env.v))
        }
        guard let nonceBytes = base64URLDecode(env.nonce),
              let ctAndTag = base64URLDecode(env.ciphertext)
        else {
            throw WidgetCryptoError.invalidBase64
        }
        guard nonceBytes.count == 12, ctAndTag.count >= 16 else {
            throw WidgetCryptoError.invalidCiphertext
        }
        let ciphertext = ctAndTag.prefix(ctAndTag.count - 16)
        let tag = ctAndTag.suffix(16)
        let aadData: Data
        if let envAAD = env.aad {
            aadData = Data(envAAD.utf8)
        } else {
            aadData = expectedAAD ?? Data()
        }

        let alg = (env.alg ?? WidgetMailboxCipher.chacha20Poly1305.rawValue).lowercased()
        do {
            switch alg {
            case "aes-256-gcm", "aes256gcm":
                let nonce = try AES.GCM.Nonce(data: nonceBytes)
                let box = try AES.GCM.SealedBox(nonce: nonce, ciphertext: ciphertext, tag: tag)
                return try AES.GCM.open(box, using: key, authenticating: aadData)
            default:
                let nonce = try ChaChaPoly.Nonce(data: nonceBytes)
                let box = try ChaChaPoly.SealedBox(nonce: nonce, ciphertext: ciphertext, tag: tag)
                return try ChaChaPoly.open(box, using: key, authenticating: aadData)
            }
        } catch {
            throw WidgetCryptoError.decryptionFailed
        }
    }
}
