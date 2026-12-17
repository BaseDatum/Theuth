import Foundation
import CryptoKit

/// Standalone Swift test runner for `WidgetContract.swift`, `WidgetStore.swift`, and
/// `WidgetMailboxCrypto.swift` (compiles and runs directly on macOS via `swiftc`).
@main
struct WidgetExtensionTests {
    static var passed = 0
    static var failed = 0

    static func expect(_ cond: @autoclosure () -> Bool, _ msg: String, file: String = #file, line: Int = #line) {
        if cond() {
            passed += 1
        } else {
            failed += 1
            fputs("FAIL \(file):\(line): \(msg)\n", stderr)
        }
    }

    static func tempContainer(_ name: String) -> URL {
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("theuth-swift-widget-test-\(name)-\(UUID().uuidString)", isDirectory: true)
        try! FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        return dir
    }

    static func testAllElevenNodesAndUnknownSafety() {
        let json = """
        {
          "type": "Stack",
          "dir": "v",
          "gap": 8,
          "align": "leading",
          "children": [
            { "type": "Text", "text": "Hello {{user.name}}", "style": "title", "tone": "accent", "lines": 1 },
            { "type": "Metric", "label": "Cost", "value": "{{stats.cost}}", "delta": "-12%", "trend": "down" },
            { "type": "Gauge", "value": "{{stats.pct}}", "min": 0, "max": 100, "label": "Quota" },
            { "type": "Sparkline", "values": "{{stats.series}}" },
            { "type": "List", "items": [{ "title": "{{items.0.title}}", "detail": "{{items.0.age}}", "tone": "success" }], "max": 3 },
            { "type": "Symbol", "name": "sparkles", "tone": "warning" },
            { "type": "Spacer" },
            { "type": "Divider" },
            { "type": "Button", "label": "Open", "symbol": "arrow.up.right", "intent": { "kind": "open_url", "url": "theuth://decks/{{deck_id}}" } },
            { "type": "Button", "label": "Run", "intent": { "kind": "deck_action", "deck": "{{deck_id}}", "action": "refresh", "args": { "scope": "{{scope}}" } } },
            { "type": "Date", "date": "2026-12-16T23:45:00Z", "style": "relative" },
            { "type": "FutureVideoPlayer", "src": "https://example.com/x.mp4" },
            { "Stack": { "dir": "h", "children": [{ "Divider": {} }, { "Spacer": {} }] } }
          ]
        }
        """
        let data = Data(json.utf8)
        let decoded = try! JSONDecoder().decode(WidgetNode.self, from: data)
        guard case .stack(let root) = decoded else {
            expect(false, "root must decode as stack")
            return
        }
        expect(root.dir == .v, "dir == .v")
        expect(root.gap == 8, "gap == 8")
        expect(root.children.count == 13, "expected 13 children, got \(root.children.count)")

        // Verify unknown node safely decoded to .unknown
        expect(root.children[11] == .unknown, "unknown node type must decode to .unknown")

        // Verify Rust externally-tagged nested Stack decoded cleanly
        if case .stack(let nested) = root.children[12] {
            expect(nested.dir == .h, "externally tagged nested stack dir == .h")
            expect(nested.children == [.divider, .spacer], "externally tagged divider & spacer")
        } else {
            expect(false, "externally tagged nested stack should decode")
        }

        // Round-trip encode/decode
        let reencoded = try! JSONEncoder().encode(decoded)
        let redecoded = try! JSONDecoder().decode(WidgetNode.self, from: reencoded)
        expect(redecoded == decoded, "WidgetNode round-trip must preserve equality")
    }

    static func testTemplatePathResolution() {
        let payload: JSONValue = .object([
            "user": .object(["name": .string("Sky")]),
            "stats": .object([
                "cost": .string("$4.82"),
                "pct": .double(74.5),
                "count": .int(7),
                "ok": .bool(true),
                "series": .array([.double(1.0), .double(2.5), .double(4.0)]),
            ]),
            "items": .array([
                .object(["title": .string("Ship widgets"), "detail": .string("T-821"), "tone": .string("accent")]),
                .object(["title": .string("Verify APNs"), "detail": .string("blocked"), "tone": .string("danger")]),
            ]),
        ])

        expect(payload.interpolate("Hi {{user.name}}, {{stats.count}} tasks ({{stats.cost}})") == "Hi Sky, 7 tasks ($4.82)", "multi-path interpolation")
        expect(payload.interpolate("{{ items.0.title }} · {{items.1.detail}}") == "Ship widgets · blocked", "array index path + whitespace trim")
        expect(payload.interpolate("Missing: {{no.such.key}}!") == "Missing: !", "missing path resolves to empty string")
        expect(payload.interpolate("Malformed {{unclosed") == "Malformed {{unclosed", "unclosed brace stays intact")
        expect(payload.interpolate("Bool {{stats.ok}}") == "Bool true", "bool formatting")

        let gaugeVal = TemplateOrDouble.template("{{stats.pct}}").resolve(against: payload)
        expect(gaugeVal == 74.5, "TemplateOrDouble resolves numeric template")

        let sparkVals = TemplateOrDoubleArray.template("{{stats.series}}").resolve(against: payload)
        expect(sparkVals == [1.0, 2.5, 4.0], "TemplateOrDoubleArray resolves numeric array")

        let listItems = TemplateOrListItems.template("{{items}}").resolve(against: payload)
        expect(listItems.count == 2 && listItems[0].title == "Ship widgets" && listItems[1].tone == "danger", "TemplateOrListItems resolves list array")

        let args = payload.interpolateJSON(.object(["n": .string("{{stats.count}}"), "msg": .string("User {{user.name}}")]))
        if case .object(let d) = args {
            expect(d["n"] == .int(7), "exact template preserves int type")
            expect(d["msg"] == .string("User Sky"), "mixed template interpolates string")
        } else {
            expect(false, "interpolateJSON object")
        }
    }

    static func testSpecAndSnapshotStaleness() {
        let specJson = """
        {
          "id": "w_01JFK1234567890ABCDEF",
          "name": "Next meeting",
          "rev": 3,
          "families": ["small","medium","large","extraLarge","accessoryCircular","accessoryRectangular","accessoryInline"],
          "layout": { "type": "Text", "text": "{{title}}", "style": "headline" },
          "data": { "deck": "calendar", "key": "next" },
          "refresh": { "min_interval_secs": 900 },
          "tap": { "open": "theuth://decks/calendar" },
          "created_by": "sess-1",
          "updated_ms": 1765920000000
        }
        """
        let spec = try! JSONDecoder().decode(WidgetSpec.self, from: Data(specJson.utf8))
        expect(spec.id == "w_01JFK1234567890ABCDEF", "spec id")
        expect(spec.rev == 3, "spec rev")
        expect(spec.families.count == 7, "all 7 families")
        expect(spec.tap?.open == "theuth://decks/calendar", "tap open url")
        expect(spec.refresh?.minIntervalSecs == 900, "refresh interval")

        // Relative stale_after_ms (< 1e12): 30 min TTL after generated_ms
        let genMs: Int64 = 1_765_920_000_000
        let relSnap = WidgetSnapshot(
            widgetId: spec.id,
            rev: 3,
            generatedMs: genMs,
            layout: spec.layout,
            data: .object(["title": .string("Standup")]),
            staleAfterMs: 1_800_000
        )
        expect(relSnap.staleDeadlineMs == genMs + 1_800_000, "relative stale_after_ms deadline")
        expect(!relSnap.isStale(atMs: genMs + 1_799_999), "not stale 1ms before deadline")
        expect(relSnap.isStale(atMs: genMs + 1_800_000), "stale at deadline")

        // Absolute epoch stale_after_ms (>= 1e12)
        let absDeadline: Int64 = genMs + 600_000
        let absSnap = WidgetSnapshot(
            widgetId: spec.id,
            rev: 3,
            generatedMs: genMs,
            layout: spec.layout,
            data: .object(["title": .string("Standup")]),
            staleAfterMs: absDeadline
        )
        expect(absSnap.staleDeadlineMs == absDeadline, "absolute epoch stale_after_ms deadline")
        expect(!absSnap.isStale(atMs: absDeadline - 1), "not stale before epoch deadline")
        expect(absSnap.isStale(atMs: absDeadline + 1), "stale after epoch deadline")

        expect(WidgetDateParser.parseRFC3339("2026-12-16T23:45:00Z") != nil, "RFC3339 plain parses")
        expect(WidgetDateParser.parseRFC3339("2026-12-16T23:45:00.123Z") != nil, "RFC3339 fractional parses")
    }

    static func testAppGroupStorePersistenceAndSecurity() {
        let dir = tempContainer("store")
        defer { try? FileManager.default.removeItem(at: dir) }

        let store = WidgetAppGroupStore(containerURL: dir)
        let samples = WidgetSampleFixtures.all()
        try! store.saveSpecs(samples.map(\.spec))
        let loadedSpecs = store.loadSpecs()
        expect(loadedSpecs.count == 4, "4 sample specs saved and reloaded")
        expect(loadedSpecs.map(\.name) == ["Next meeting", "Front-page headline", "Cost today", "Task count"], "sample names match")

        for pair in samples {
            try! store.saveSnapshot(pair.snapshot)
            let reloaded = store.loadSnapshot(for: pair.spec.id)
            expect(reloaded == pair.snapshot, "snapshot round-trip for \(pair.spec.id)")
        }

        // Push token persistence
        let tok = WidgetPushTokenRecord(
            token: String(repeating: "ab", count: 32),
            sandbox: true,
            widgetIds: ["w_sample_next_meeting"],
            updatedAtMs: 1_765_925_000_000
        )
        try! store.savePushToken(tok)
        expect(store.loadPushToken() == tok, "push token round-trip")

        // Pending deck actions FIFO & ack
        let a2 = QueuedWidgetAction(id: "wa_2", requestId: "req-2", widgetId: "w_1", deck: "d1", action: "refresh", args: ["k": .string("v")], createdAtMs: 2000)
        let a1 = QueuedWidgetAction(id: "wa_1", requestId: "req-1", widgetId: "w_1", deck: "d1", action: "triage", args: nil, createdAtMs: 1000)
        try! store.enqueueAction(a2)
        try! store.enqueueAction(a1)
        let pending = store.listPendingActions()
        expect(pending == [a1, a2], "pending actions sorted FIFO")
        expect((try! store.ackAction(id: "wa_1")) == true, "ack removes wa_1")
        expect(store.listPendingActions() == [a2], "wa_2 remains after ack")

        // Pending open URL take-once
        try! store.writePendingOpenURL("theuth://decks/front-page", nowMs: 5000)
        let taken = store.takePendingOpenURL()
        expect(taken?.url == "theuth://decks/front-page", "pending open URL taken")
        expect(store.takePendingOpenURL() == nil, "pending open URL cleared after take")

        // Path traversal rejected
        do {
            _ = try store.snapshotFileURL(for: "../escape")
            expect(false, "traversal widget_id must throw")
        } catch let err as WidgetStoreError {
            expect(err == .invalidSegment("../escape"), "invalidSegment error thrown")
        } catch {
            expect(false, "unexpected error: \(error)")
        }
    }

    static func testMailboxCryptoECDHAndEnvelopes() {
        let devicePriv = Curve25519.KeyAgreement.PrivateKey()
        let enginePriv = Curve25519.KeyAgreement.PrivateKey()

        // Symmetry: phone derives with (devicePriv, enginePub); engine derives with (enginePriv, devicePub)
        let phoneKeys = try! WidgetMailboxCrypto.deriveKeys(
            devicePrivateRaw: devicePriv.rawRepresentation,
            enginePublicRaw: enginePriv.publicKey.rawRepresentation
        )
        let engineKeys = try! WidgetMailboxCrypto.deriveKeys(
            devicePrivateRaw: enginePriv.rawRepresentation,
            enginePublicRaw: devicePriv.publicKey.rawRepresentation
        )
        expect(phoneKeys.authToken == engineKeys.authToken, "ECDH+HKDF authToken must match between phone and engine")
        let phoneKeyBytes = phoneKeys.symmetricKey.withUnsafeBytes { Data($0) }
        let engineKeyBytes = engineKeys.symmetricKey.withUnsafeBytes { Data($0) }
        expect(phoneKeyBytes == engineKeyBytes, "ECDH+HKDF symmetric key must match between phone and engine")

        // Binary ChaCha20-Poly1305 snapshot round-trip
        let snap = WidgetSampleFixtures.costToday().snapshot
        let plain = try! JSONEncoder().encode(snap)
        let aad = Data(snap.widgetId.utf8)
        let binEnv = try! WidgetMailboxCrypto.sealBinary(plaintext: plain, key: engineKeys.symmetricKey, aad: aad)
        let binDec = try! WidgetMailboxCrypto.openEnvelope(binEnv, key: phoneKeys.symmetricKey, expectedAAD: aad)
        let decodedBin = try! JSONDecoder().decode(WidgetSnapshot.self, from: binDec)
        expect(decodedBin == snap, "binary ChaCha20-Poly1305 snapshot round-trip")

        // JSON ChaCha20-Poly1305 & AES-256-GCM envelope round-trips
        let jsonChacha = try! WidgetMailboxCrypto.sealJSON(plaintext: plain, key: engineKeys.symmetricKey, aad: snap.widgetId, cipher: .chacha20Poly1305)
        let jsonChachaDec = try! WidgetMailboxCrypto.openEnvelope(jsonChacha, key: phoneKeys.symmetricKey, expectedAAD: aad)
        expect(jsonChachaDec == plain, "JSON ChaCha20-Poly1305 round-trip")

        let jsonAes = try! WidgetMailboxCrypto.sealJSON(plaintext: plain, key: engineKeys.symmetricKey, aad: snap.widgetId, cipher: .aes256Gcm)
        let jsonAesDec = try! WidgetMailboxCrypto.openEnvelope(jsonAes, key: phoneKeys.symmetricKey, expectedAAD: aad)
        expect(jsonAesDec == plain, "JSON AES-256-GCM round-trip")

        // Tampered ciphertext rejected
        var tampered = binEnv
        tampered[tampered.count - 1] ^= 0xFF
        do {
            _ = try WidgetMailboxCrypto.openEnvelope(tampered, key: phoneKeys.symmetricKey, expectedAAD: aad)
            expect(false, "tampered envelope must fail decryption")
        } catch {
            passed += 1
        }

        // Wrong key rejected
        let wrongKey = SymmetricKey(size: .bits256)
        do {
            _ = try WidgetMailboxCrypto.openEnvelope(binEnv, key: wrongKey, expectedAAD: aad)
            expect(false, "wrong key must fail decryption")
        } catch {
            passed += 1
        }

        // Credentials resolution path
        let creds = WidgetMailboxCredentials(
            engineId: WidgetMailboxCrypto.base64URLEncode(enginePriv.publicKey.rawRepresentation),
            deviceId: WidgetMailboxCrypto.deviceId(devicePublicRaw: devicePriv.publicKey.rawRepresentation),
            devicePubB64: WidgetMailboxCrypto.base64URLEncode(devicePriv.publicKey.rawRepresentation),
            devicePrivB64: WidgetMailboxCrypto.base64URLEncode(devicePriv.rawRepresentation),
            relayUrl: "wss://relay.theuth.io"
        )
        let resolved = try! WidgetMailboxCrypto.resolveKeys(from: creds)
        expect(resolved.authToken == engineKeys.authToken, "resolveKeys matches ECDH derivation")
    }

    static func hexEncode(_ data: Data) -> String {
        data.map { String(format: "%02x", $0) }.joined()
    }

    static func hexDecode(_ hex: String) -> Data {
        var bytes = [UInt8]()
        bytes.reserveCapacity(hex.count / 2)
        var idx = hex.startIndex
        while idx < hex.endIndex {
            let next = hex.index(idx, offsetBy: 2)
            bytes.append(UInt8(hex[idx..<next], radix: 16)!)
            idx = next
        }
        return Data(bytes)
    }

    /// Pinned cross-language test vector matching `crates/link/src/widgets.rs`
    /// (`matches_apple_swift_cryptokit_test_vector`) bit-for-bit:
    /// - engine_priv = [0x11; 32]
    /// - device_priv = [0x22; 32]
    /// - nonce       = [0x33; 12]
    /// - widget_id   = "w_01JTESTVECTOR"
    /// - plaintext   = {"widget_id":"w_01JTESTVECTOR","rev":1}
    static func testCrossLanguageVectorMatchesRustLink() {
        let enginePrivRaw = Data(repeating: 0x11, count: 32)
        let devicePrivRaw = Data(repeating: 0x22, count: 32)
        let nonceRaw = Data(repeating: 0x33, count: 12)

        let enginePriv = try! Curve25519.KeyAgreement.PrivateKey(rawRepresentation: enginePrivRaw)
        let devicePriv = try! Curve25519.KeyAgreement.PrivateKey(rawRepresentation: devicePrivRaw)

        let engineId = WidgetMailboxCrypto.base64URLEncode(enginePriv.publicKey.rawRepresentation)
        let deviceId = WidgetMailboxCrypto.deviceId(devicePublicRaw: devicePriv.publicKey.rawRepresentation)

        expect(engineId == "e06Qm75__kTEZaIgA31gjuNYl9Me-XLwf3SJLLD3PxM", "pinned engine_id matches Rust link: got \(engineId)")
        expect(deviceId == "D6poTtKI", "pinned device_id matches Rust link: got \(deviceId)")

        // Device side: derive from (device_priv, engine_pub)
        let devKeys = try! WidgetMailboxCrypto.deriveKeys(
            devicePrivateRaw: devicePrivRaw,
            enginePublicRaw: enginePriv.publicKey.rawRepresentation
        )
        let encKeyB64 = WidgetMailboxCrypto.base64URLEncode(devKeys.symmetricKey.withUnsafeBytes { Data($0) })
        expect(encKeyB64 == "XZ6rR9PdyHPlOJTpWDlNHX1eQzPArRI0Aacs4a2e1PI", "pinned enc_key matches Rust link: got \(encKeyB64)")
        expect(devKeys.authToken == "mLn97cVGX9l5MCcL6whuo-5VwTbjUt-OaWyaW0zXwXQ", "pinned auth_token matches Rust link: got \(devKeys.authToken)")

        // Engine side: derive from (engine_priv, device_pub) and seal with fixed nonce
        let engKeys = try! WidgetMailboxCrypto.deriveKeys(
            devicePrivateRaw: enginePrivRaw,
            enginePublicRaw: devicePriv.publicKey.rawRepresentation
        )
        let widgetId = "w_01JTESTVECTOR"
        let plaintext = Data("{\"widget_id\":\"w_01JTESTVECTOR\",\"rev\":1}".utf8)
        let nonce = try! ChaChaPoly.Nonce(data: nonceRaw)
        let sealed = try! WidgetMailboxCrypto.sealBinary(
            plaintext: plaintext,
            key: engKeys.symmetricKey,
            aad: Data(widgetId.utf8),
            nonce: nonce
        )
        let expectedBlobHex = "0133333333333333333333333338b73a29f9e10a2833fd39fce5850594c0bc665e0430996d044943bf815972fd57565e6de79cf8b992bed67bcf5a2db4e30e6145ad06dd"
        expect(hexEncode(sealed) == expectedBlobHex, "pinned sealed blob matches Rust link: got \(hexEncode(sealed))")

        // Decrypt pinned Rust-produced blob via openEnvelope with device-side key and widget_id AAD
        let rustBlob = hexDecode(expectedBlobHex)
        let opened = try! WidgetMailboxCrypto.openEnvelope(rustBlob, key: devKeys.symmetricKey, expectedAAD: Data(widgetId.utf8))
        expect(opened == plaintext, "device decrypts Rust-sealed blob to exact plaintext")

        // Wrong AAD must fail (not fallback when AAD does not match empty either)
        do {
            _ = try WidgetMailboxCrypto.openEnvelope(rustBlob, key: devKeys.symmetricKey, expectedAAD: Data("w_WRONG".utf8))
            expect(false, "wrong widget_id AAD must fail decryption")
        } catch {
            passed += 1
        }

        // Credentials resolution path produces identical keys & deviceId
        let creds = WidgetMailboxCredentials(
            engineId: engineId,
            deviceId: deviceId,
            devicePubB64: WidgetMailboxCrypto.base64URLEncode(devicePriv.publicKey.rawRepresentation),
            devicePrivB64: WidgetMailboxCrypto.base64URLEncode(devicePrivRaw),
            relayUrl: "wss://relay.theuth.io"
        )
        let resolved = try! WidgetMailboxCrypto.resolveKeys(from: creds)
        expect(resolved.authToken == "mLn97cVGX9l5MCcL6whuo-5VwTbjUt-OaWyaW0zXwXQ", "resolveKeys pinned auth_token matches")
        let resolvedEncB64 = WidgetMailboxCrypto.base64URLEncode(resolved.symmetricKey.withUnsafeBytes { Data($0) })
        expect(resolvedEncB64 == "XZ6rR9PdyHPlOJTpWDlNHX1eQzPArRI0Aacs4a2e1PI", "resolveKeys pinned enc_key matches")

        // Also verify decoding a Rust-shaped [WidgetSpec] specs index payload sealed under AAD "specs"
        let specsPlain = Data("""
        [{"id":"w_01JTESTVECTOR","name":"CI Health","rev":1,"families":["small","medium"],"layout":{"type":"Text","text":"{{pct}}%","style":"headline"},"data":{"deck":"theuth-ci","key":"summary"},"refresh":{"min_interval_secs":900},"tap":{"open":"theuth://decks/theuth-ci"},"created_by":"sess-1","updated_ms":1765927600000}]
        """.utf8)
        let specsBlob = try! WidgetMailboxCrypto.sealBinary(
            plaintext: specsPlain,
            key: engKeys.symmetricKey,
            aad: Data("specs".utf8),
            nonce: nonce
        )
        let specsOpened = try! WidgetMailboxCrypto.openEnvelope(specsBlob, key: devKeys.symmetricKey, expectedAAD: Data("specs".utf8))
        let specsDecoded = try! JSONDecoder().decode([WidgetSpec].self, from: specsOpened)
        expect(specsDecoded.count == 1 && specsDecoded[0].id == "w_01JTESTVECTOR" && specsDecoded[0].name == "CI Health", "specs index round-trip decodes [WidgetSpec]")
    }

    static func main() {
        testAllElevenNodesAndUnknownSafety()
        testTemplatePathResolution()
        testSpecAndSnapshotStaleness()
        testAppGroupStorePersistenceAndSecurity()
        testMailboxCryptoECDHAndEnvelopes()
        testCrossLanguageVectorMatchesRustLink()

        if failed > 0 {
            fputs("WidgetExtensionTests: \(passed) passed, \(failed) failed\n", stderr)
            exit(1)
        }
        print("WidgetExtensionTests: all \(passed) assertions passed")
    }
}
