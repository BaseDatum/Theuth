import CryptoKit
import Foundation

/// Standalone Swift unit test runner for `NotificationServiceExtension`
/// (run via `swiftc NotificationServiceExtension/NotificationPayloadProcessor.swift NotificationServiceExtensionTests/NotificationPayloadProcessorTests.swift -o ...`).
@main
struct NotificationPayloadProcessorTests {
    static var passed = 0
    static var failed = 0

    static func expect(_ condition: Bool, _ msg: String, line: Int = #line) {
        if condition {
            passed += 1
        } else {
            failed += 1
            fputs("FAIL (line \(line)): \(msg)\n", stderr)
        }
    }

    static func expectEqual<T: Equatable>(_ actual: T, _ expected: T, _ msg: String, line: Int = #line) {
        if actual == expected {
            passed += 1
        } else {
            failed += 1
            fputs("FAIL (line \(line)): \(msg): expected \(expected), got \(actual)\n", stderr)
        }
    }

    static func main() {
        testPlaintextEnrichesThreadId()
        testEncryptedJSONChaChaEnvelope()
        testEncryptedJSONAesGcmEnvelope()
        testEncryptedBinaryEnvelope()
        testEncryptedEphemeralX25519Envelope()
        testDecryptionFailureFallsBackSafely()
        testLaneAV2WireEnvelope()

        if failed > 0 {
            fputs("NotificationPayloadProcessorTests: \(passed) passed, \(failed) failed\n", stderr)
            exit(1)
        }
        
print("NotificationPayloadProcessorTests: all \(passed) assertions passed")
    }

    static func testPlaintextEnrichesThreadId() {
        let input = MutableNotificationSnapshot(
            title: "theuth · Refactor auth",
            subtitle: "theuth",
            body: "Updated all callers cleanly.",
            categoryIdentifier: NotificationExtensionConstants.categoryResponseReady,
            threadIdentifier: "theuth",
            userInfo: [
                "theuth": [
                    "session": "sess-abc",
                    "turn": "12",
                    "engine": "eng-1",
                ]
            ]
        )
        let out = NotificationPayloadProcessor.process(input, keys: nil)
        expectEqual(out.title, "theuth · Refactor auth", "plaintext title preserved")
        expectEqual(out.subtitle, "theuth", "plaintext subtitle preserved")
        expectEqual(out.body, "Updated all callers cleanly.", "plaintext body preserved")
        expectEqual(out.categoryIdentifier, "theuth.response_ready", "category preserved")
        expectEqual(out.threadIdentifier, "sess-abc", "generic thread-id replaced with session id")
    }

    static func testEncryptedJSONChaChaEnvelope() {
        let symKey = Data((0..<32).map { UInt8($0) })
        let payload: [String: Any] = [
            "title": "theuth · Deploy check",
            "subtitle": "infra",
            "body": "Approve running `kubectl apply -f prod.yaml`?",
            "category": "theuth.needs_you",
            "thread_id": "sess-deploy",
            "theuth": [
                "session": "sess-deploy",
                "attention": "attn-77",
                "engine": "eng-prod",
            ],
        ]
        let plaintext = try! JSONSerialization.data(withJSONObject: payload)
        let envData = try! NotificationPayloadProcessor.sealJSONEnvelope(
            plaintext: plaintext,
            symmetricKey: symKey,
            aad: "apns-v1"
        )
        let envStr = String(data: envData, encoding: .utf8)!

        let input = MutableNotificationSnapshot(
            title: "theuth",
            body: "Needs you",
            userInfo: ["theuth_enc": envStr]
        )
        let out = NotificationPayloadProcessor.process(input, keys: NotificationCryptoKeys(symmetricKey: symKey))
        expectEqual(out.title, "theuth · Deploy check", "decrypted title")
        expectEqual(out.subtitle, "infra", "decrypted subtitle")
        expectEqual(out.body, "Approve running `kubectl apply -f prod.yaml`?", "decrypted body")
        expectEqual(out.categoryIdentifier, "theuth.needs_you", "decrypted category")
        expectEqual(out.threadIdentifier, "sess-deploy", "decrypted thread id")
        let meta = out.userInfo["theuth"] as? [String: Any]
        expectEqual(meta?["session"] as? String, "sess-deploy", "decrypted session meta")
        expectEqual(meta?["attention"] as? String, "attn-77", "decrypted attention meta")
        expectEqual(meta?["engine"] as? String, "eng-prod", "decrypted engine meta")
    }

    static func testEncryptedJSONAesGcmEnvelope() {
        let symKey = Data((100..<132).map { UInt8($0) })
        let payload: [String: Any] = [
            "title": "theuth · Build summary",
            "body": "All 42 tests passed.",
            "category": "theuth.response_ready",
            "theuth": ["session": "sess-build", "turn": 9],
        ]
        let plaintext = try! JSONSerialization.data(withJSONObject: payload)
        let envData = try! NotificationPayloadProcessor.sealJSONEnvelope(
            plaintext: plaintext,
            symmetricKey: symKey,
            alg: "aes-256-gcm"
        )
        let envDict = try! JSONSerialization.jsonObject(with: envData) as! [String: Any]

        let input = MutableNotificationSnapshot(
            title: "theuth",
            body: "Response ready",
            userInfo: ["enc": envDict]
        )
        let out = NotificationPayloadProcessor.process(input, keys: NotificationCryptoKeys(symmetricKey: symKey))
        expectEqual(out.title, "theuth · Build summary", "aes-gcm title")
        expectEqual(out.body, "All 42 tests passed.", "aes-gcm body")
        expectEqual(out.threadIdentifier, "sess-build", "aes-gcm thread id derived from session")
        let meta = out.userInfo["theuth"] as? [String: Any]
        expectEqual(meta?["turn"] as? String, "9", "numeric turn stringified")
    }

    static func testEncryptedBinaryEnvelope() {
        let symKey = Data((200..<232).map { UInt8($0) })
        let payload: [String: Any] = [
            "title": "theuth · Release",
            "body": "Ready to ship.",
            "theuth": ["session": "sess-rel"],
        ]
        let plaintext = try! JSONSerialization.data(withJSONObject: payload)
        let bin = try! NotificationPayloadProcessor.sealBinaryEnvelope(plaintext: plaintext, symmetricKey: symKey)
        let b64 = NotificationPayloadProcessor.base64URLEncode(bin)

        let input = MutableNotificationSnapshot(
            title: "theuth",
            body: "Response ready",
            userInfo: ["theuth_enc": b64]
        )
        let out = NotificationPayloadProcessor.process(input, keys: NotificationCryptoKeys(symmetricKey: symKey))
        expectEqual(out.title, "theuth · Release", "binary envelope title")
        expectEqual(out.body, "Ready to ship.", "binary envelope body")
        expectEqual(out.threadIdentifier, "sess-rel", "binary envelope thread id")
    }

    static func testEncryptedEphemeralX25519Envelope() {
        let priv = Curve25519.KeyAgreement.PrivateKey()
        let payload: [String: Any] = [
            "title": "theuth · Voice call needed",
            "subtitle": "payments",
            "body": "Which staging region should I target?",
            "category": "theuth.needs_you",
            "theuth": ["session": "sess-pay", "attention": "attn-pay", "engine": "eng-mac"],
        ]
        let plaintext = try! JSONSerialization.data(withJSONObject: payload)
        let envData = try! NotificationPayloadProcessor.sealEphemeralX25519JSON(
            plaintext: plaintext,
            recipientPublicKey: priv.publicKey.rawRepresentation
        )
        let input = MutableNotificationSnapshot(
            title: "theuth",
            body: "Needs you",
            userInfo: ["theuth_enc": String(data: envData, encoding: .utf8)!]
        )
        let out = NotificationPayloadProcessor.process(
            input,
            keys: NotificationCryptoKeys(x25519PrivateKey: priv.rawRepresentation)
        )
        expectEqual(out.title, "theuth · Voice call needed", "x25519 title")
        expectEqual(out.subtitle, "payments", "x25519 subtitle")
        expectEqual(out.body, "Which staging region should I target?", "x25519 body")
        expectEqual(out.threadIdentifier, "sess-pay", "x25519 thread id")
    }

    static func testDecryptionFailureFallsBackSafely() {
        let rightKey = Data((0..<32).map { UInt8($0) })
        let wrongKey = Data((1..<33).map { UInt8($0) })
        let plaintext = Data(#"{"title":"secret","body":"secret"}"#.utf8)
        let envData = try! NotificationPayloadProcessor.sealJSONEnvelope(plaintext: plaintext, symmetricKey: rightKey)

        let input = MutableNotificationSnapshot(
            title: "theuth",
            body: "Needs you",
            categoryIdentifier: "theuth.needs_you",
            userInfo: ["theuth_enc": String(data: envData, encoding: .utf8)!]
        )
        let out = NotificationPayloadProcessor.process(input, keys: NotificationCryptoKeys(symmetricKey: wrongKey))
        expectEqual(out.title, "theuth", "wrong key keeps original title")
        expectEqual(out.body, "Needs you", "wrong key keeps original body")
        expectEqual(out.categoryIdentifier, "theuth.needs_you", "wrong key keeps category")
    }

    static func testLaneAV2WireEnvelope() {
        // Exact Lane A v2 APNs wire payload shape: `theuth.enc` is base64url-no-pad JSON with
        // v=1, alg="chacha20-poly1305", epk, info="theuth-push-v1", nonce, ciphertext, aad=category,
        // salt omitted, plaintext = { title, subtitle, body }, while `theuth` keeps session/turn/attention/engine.
        do {
            let devicePriv = Curve25519.KeyAgreement.PrivateKey()
            let ephPriv = Curve25519.KeyAgreement.PrivateKey()
            let category = "theuth.needs_you"
            let shared = try ephPriv.sharedSecretFromKeyAgreement(with: devicePriv.publicKey)
            let derived = shared.hkdfDerivedSymmetricKey(
                using: SHA256.self,
                salt: Data(),
                sharedInfo: Data("theuth-push-v1".utf8),
                outputByteCount: 32
            )
            let nonceBytes = Data([1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12])
            let plaintext = Data(#"{"title":"theuth · Deploy PR","subtitle":"prod","body":"Approve bash: deploy.sh?"}"#.utf8)
            let sealed = try ChaChaPoly.seal(
                plaintext,
                using: derived,
                nonce: try ChaChaPoly.Nonce(data: nonceBytes),
                authenticating: Data(category.utf8)
            )
            let ctAndTag = sealed.ciphertext + sealed.tag
            let envDict: [String: Any] = [
                "v": 1,
                "alg": "chacha20-poly1305",
                "epk": NotificationPayloadProcessor.base64URLEncode(ephPriv.publicKey.rawRepresentation),
                "info": "theuth-push-v1",
                "nonce": NotificationPayloadProcessor.base64URLEncode(nonceBytes),
                "ciphertext": NotificationPayloadProcessor.base64URLEncode(ctAndTag),
                "aad": category,
            ]
            let envJSON = try JSONSerialization.data(withJSONObject: envDict, options: [])
            let encB64Url = NotificationPayloadProcessor.base64URLEncode(envJSON)

            let snap = MutableNotificationSnapshot(
                title: "theuth",
                subtitle: "",
                body: "Needs you",
                categoryIdentifier: category,
                threadIdentifier: "sess-42",
                userInfo: [
                    "theuth": [
                        "session": "sess-42",
                        "turn": "7",
                        "attention": "ask:99",
                        "engine": "eng-123",
                        "enc": encB64Url,
                    ]
                ]
            )
            let out = NotificationPayloadProcessor.process(
                snap,
                keys: NotificationCryptoKeys(x25519PrivateKey: devicePriv.rawRepresentation)
            )
            expectEqual(out.title, "theuth · Deploy PR", "Lane A v2 title decrypted")
            expectEqual(out.subtitle, "prod", "Lane A v2 subtitle decrypted")
            expectEqual(out.body, "Approve bash: deploy.sh?", "Lane A v2 body decrypted")
            expectEqual(out.categoryIdentifier, "theuth.needs_you", "Lane A v2 category preserved")
            expectEqual(out.threadIdentifier, "sess-42", "Lane A v2 thread-id preserved")
            let outTheuth = out.userInfo["theuth"] as? [String: Any]
            expectEqual(outTheuth?["session"] as? String ?? "", "sess-42", "Lane A v2 theuth.session preserved")
            expectEqual(outTheuth?["turn"] as? String ?? "", "7", "Lane A v2 theuth.turn preserved")
            expectEqual(outTheuth?["attention"] as? String ?? "", "ask:99", "Lane A v2 theuth.attention preserved")
            expectEqual(outTheuth?["engine"] as? String ?? "", "eng-123", "Lane A v2 theuth.engine preserved")
        } catch {
            expect(false, "Lane A v2 wire test threw \(error)")
        }
    }
}
