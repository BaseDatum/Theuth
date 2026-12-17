import Foundation

/// Standalone Swift test runner for `ShareQueueStore.swift` (compiles and runs directly on macOS
/// via `swiftc ShareExtension/ShareQueueStore.swift ShareExtensionTests/ShareQueueStoreTests.swift -o ...`).
@main
struct ShareQueueStoreTests {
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
            .appendingPathComponent("theuth-swift-share-test-\(name)-\(UUID().uuidString)", isDirectory: true)
        try! FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        return dir
    }

    static func testFallbackTargetsWhenUnsynced() {
        let dir = tempContainer("fallback")
        defer { try? FileManager.default.removeItem(at: dir) }

        let store = ShareQueueStore(containerURL: dir)
        let loaded = store.loadTargets()
        expect(loaded.targets.count == 2, "expected 2 fallback targets, got \(loaded.targets.count)")
        expect(loaded.defaultTargetId == "default", "default target should be 'default'")
        expect(loaded.targets[0].title == "Main chat", "first fallback should be Main chat")
        expect(loaded.targets[1].kind == .new, "second fallback should be new chat")
        expect(ShareConstants.defaultNote == "Save this for later", "default note must match spec")
    }

    static func testSyncedTargetsParsingFromRustJson() {
        let dir = tempContainer("synced")
        defer { try? FileManager.default.removeItem(at: dir) }

        let store = ShareQueueStore(containerURL: dir)
        try! FileManager.default.createDirectory(at: store.rootURL, withIntermediateDirectories: true)

        let rustJson = """
        {
          "version": 1,
          "updated_at_ms": 1765850000000,
          "default_target_id": "desk:theuth",
          "engine_name": "Studio Mac",
          "targets": [
            {
              "id": "desk:theuth",
              "kind": "desk",
              "engine_id": "eng-1",
              "session_id": "0196a1b2-c3d4-7000-8000-000000000001",
              "desk_name": "theuth",
              "title": "theuth",
              "subtitle": "Main chat"
            },
            {
              "id": "session:s2",
              "kind": "session",
              "engine_id": "eng-1",
              "session_id": "s2",
              "title": "Listing notebook",
              "subtitle": "Dec 15"
            },
            {
              "id": "new",
              "kind": "new",
              "engine_id": "eng-1",
              "title": "New chat",
              "subtitle": "Start a fresh conversation"
            }
          ]
        }
        """
        try! rustJson.data(using: .utf8)!.write(to: store.targetsFileURL)

        let loaded = store.loadTargets()
        expect(loaded.targets.count == 3, "expected 3 synced targets")
        expect(loaded.defaultTargetId == "desk:theuth", "expected default desk:theuth")
        expect(loaded.engineName == "Studio Mac", "expected engineName Studio Mac")
        expect(loaded.targets[0].deskName == "theuth", "expected deskName theuth")
        expect(loaded.targets[1].kind == .session, "expected session kind")
    }

    static func testEnqueueUrlTextImageAndPdfFifoAndFiles() {
        let dir = tempContainer("enqueue")
        defer { try? FileManager.default.removeItem(at: dir) }

        let store = ShareQueueStore(containerURL: dir)
        let target = ShareTarget(
            id: "desk:theuth",
            kind: .desk,
            engineId: "eng-1",
            sessionId: "sess-main",
            deskName: "theuth",
            title: "theuth",
            subtitle: "Main chat"
        )

        // Write a real temp PDF file to test file-URL copying.
        let srcPDF = dir.appendingPathComponent("Contract Draft (v2).pdf")
        let pdfBytes = Data("%PDF-1.7 sample".utf8)
        try! pdfBytes.write(to: srcPDF)

        let imgBytes = Data([0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A])

        // Enqueue later item first to verify FIFO sort by created_at_ms.
        let second = try! store.enqueue(
            note: "remind me Friday",
            target: target,
            urls: [],
            texts: ["Follow up on clause 4"],
            stagedFiles: [
                StagedShareFile(
                    source: .fileURL(srcPDF),
                    originalName: "Contract Draft (v2).pdf",
                    mimeType: "application/pdf",
                    ext: "pdf",
                    isImage: false,
                    estimatedBytes: UInt64(pdfBytes.count)
                ),
            ],
            nowMs: 1_765_850_002_000,
            id: "item-2",
            clientInputId: "client-2"
        )

        let first = try! store.enqueue(
            note: ShareConstants.defaultNote,
            target: target,
            urls: [SharedUrl(url: "https://example.com/listing/42", title: "Sunny Flat")],
            texts: [],
            stagedFiles: [
                StagedShareFile(
                    source: .data(imgBytes),
                    originalName: "IMG_0042.PNG",
                    mimeType: "image/png",
                    ext: "png",
                    isImage: true,
                    estimatedBytes: UInt64(imgBytes.count)
                ),
            ],
            nowMs: 1_765_850_001_000,
            id: "item-1",
            clientInputId: "client-1"
        )

        let pending = try! store.listPending()
        expect(pending.count == 2, "expected 2 pending items")
        expect(pending[0] == first, "first item in FIFO order should be item-1")
        expect(pending[1] == second, "second item in FIFO order should be item-2")

        // Verify copied bytes on disk under files/<id>/<stored_name>.
        let storedImg = store.filesDirURL
            .appendingPathComponent("item-1")
            .appendingPathComponent(first.payload.files[0].storedName)
        expect((try? Data(contentsOf: storedImg)) == imgBytes, "copied PNG bytes must match")
        expect(first.payload.files[0].ext == "png", "extension should be lowercased png")
        expect(first.payload.files[0].isImage == true, "image flag should be true")

        let storedPdf = store.filesDirURL
            .appendingPathComponent("item-2")
            .appendingPathComponent(second.payload.files[0].storedName)
        expect((try? Data(contentsOf: storedPdf)) == pdfBytes, "copied PDF bytes must match")
        expect(second.payload.files[0].storedName == "01_Contract_Draft_v2.pdf", "sanitized filename mismatch: \(second.payload.files[0].storedName)")

        // Ensure no hidden .tmp-* files remain in items/.
        let allEntries = try! FileManager.default.contentsOfDirectory(atPath: store.itemsDirURL.path)
        expect(allEntries.allSatisfy { !$0.hasPrefix(".") }, "no temp files should remain: \(allEntries)")
    }

    static func testSanitizeAndRejectsEmptyOrTraversal() {
        let dir = tempContainer("errors")
        defer { try? FileManager.default.removeItem(at: dir) }

        let store = ShareQueueStore(containerURL: dir)
        do {
            _ = try store.enqueue(note: "   ", target: .fallbackMainChat, urls: [], texts: [], stagedFiles: [])
            expect(false, "empty payload should throw")
        } catch let err as ShareQueueError {
            expect(err == .emptyPayload, "expected emptyPayload error")
        } catch {
            expect(false, "unexpected error: \(error)")
        }

        do {
            _ = try store.enqueue(note: "hi", target: .fallbackMainChat, urls: [], texts: [], stagedFiles: [], id: "../escape")
            expect(false, "traversal id should throw")
        } catch let err as ShareQueueError {
            expect(err == .invalidSegment("../escape"), "expected invalidSegment error")
        } catch {
            expect(false, "unexpected error: \(error)")
        }

        let (stored, ext) = ShareQueueStore.sanitizeFilename("../../weird file!!.PDF", index: 3, fallbackExt: "bin")
        expect(stored == "03_weird_file.pdf", "unexpected sanitized name: \(stored)")
        expect(ext == "pdf", "unexpected sanitized ext: \(ext)")

        expect(ShareQueueStore.formatBytes(512) == "512 B", "512 B format")
        expect(ShareQueueStore.formatBytes(1536) == "1.5 KB", "1.5 KB format")
        expect(ShareQueueStore.formatBytes(2_500_000) == "2.4 MB", "2.4 MB format")
    }

    static func testMissingAppGroupEntitlementIsNotReportedAsReopenApp() {
        do {
            _ = try ShareQueueStore.appGroupStore(resolveContainer: { _ in nil })
            expect(false, "nil App Group container must throw")
        } catch {
            expect(error == .appGroupNotEntitled(groupID: "group.io.theuth.ios"), "expected appGroupNotEntitled, got \(error)")
            let msg = error.localizedDescription
            expect(msg.contains("group.io.theuth.ios"), "message must name the App Group: \(msg)")
            expect(msg.contains("not signed"), "message must say the extension is not signed for the group: \(msg)")
            expect(!msg.contains("Re-open theuth and try again"), "message must not tell the user to re-open theuth: \(msg)")
        }

        let dir = tempContainer("resolved")
        defer { try? FileManager.default.removeItem(at: dir) }
        let opened = try? ShareQueueStore.appGroupStore(resolveContainer: { $0 == "group.io.theuth.ios" ? dir : nil })
        expect(opened?.rootURL == dir.appendingPathComponent("share-queue", isDirectory: true), "resolved container must root the queue")
    }

    static func testClassifiesFilesystemErrors() {
        let cocoaPerm = NSError(domain: NSCocoaErrorDomain, code: NSFileWriteNoPermissionError)
        expect(
            ShareQueueError.classify(cocoaPerm, stage: .prepareQueueFolder)
                == .io(stage: .prepareQueueFolder, kind: .permissionDenied, detail: "\(NSCocoaErrorDomain) \(NSFileWriteNoPermissionError)"),
            "Cocoa write-no-permission must classify as permissionDenied"
        )

        let wrappedPosix = NSError(
            domain: NSCocoaErrorDomain,
            code: NSFileWriteUnknownError,
            userInfo: [NSUnderlyingErrorKey: NSError(domain: NSPOSIXErrorDomain, code: Int(EPERM))]
        )
        let wrapped = ShareQueueError.classify(wrappedPosix, stage: .writeItem)
        expect(
            wrapped == .io(stage: .writeItem, kind: .permissionDenied, detail: "\(NSCocoaErrorDomain) \(NSFileWriteUnknownError) / \(NSPOSIXErrorDomain) \(EPERM)"),
            "underlying POSIX EPERM must classify as permissionDenied: \(wrapped)"
        )

        let full = ShareQueueError.classify(NSError(domain: NSPOSIXErrorDomain, code: Int(ENOSPC)), stage: .copyAttachment)
        expect(full == .io(stage: .copyAttachment, kind: .outOfSpace, detail: "\(NSPOSIXErrorDomain) \(ENOSPC)"), "ENOSPC must classify as outOfSpace: \(full)")
        expect(full.localizedDescription.contains("not enough free storage"), "outOfSpace message: \(full.localizedDescription)")

        let other = ShareQueueError.classify(NSError(domain: NSCocoaErrorDomain, code: NSFileWriteUnknownError), stage: .writeItem)
        expect(other == .io(stage: .writeItem, kind: .other, detail: "\(NSCocoaErrorDomain) \(NSFileWriteUnknownError)"), "unknown write error must classify as other: \(other)")
        expect(other.localizedDescription.hasPrefix("Couldn't save the item to the share queue."), "other message: \(other.localizedDescription)")

        let messages = [
            ShareQueueError.appGroupNotEntitled(groupID: "g"),
            ShareQueueError.classify(cocoaPerm, stage: .prepareQueueFolder),
            full,
            other,
        ].map(\.localizedDescription)
        expect(Set(messages).count == messages.count, "each failure must have its own message: \(messages)")
    }

    static func testExtensionCreatesQueueFoldersAndReportsUnwritableContainer() {
        // Fresh container with no share-queue/ (the app never ran): the extension creates what it needs.
        let fresh = tempContainer("fresh")
        defer { try? FileManager.default.removeItem(at: fresh) }
        let store = ShareQueueStore(containerURL: fresh)
        let url = SharedUrl(url: "https://x.com/theuth/status/1", title: nil)
        let item = try? store.enqueue(note: "", target: .fallbackMainChat, urls: [url], texts: [], stagedFiles: [])
        expect(item != nil, "enqueue into a fresh container must create share-queue/items itself")
        expect((try? store.listPending().count) == 1, "fresh container should hold the queued item")

        // Read-only container: the folder step fails with a permission error, not a generic one.
        let locked = tempContainer("readonly")
        try! FileManager.default.setAttributes([.posixPermissions: 0o500], ofItemAtPath: locked.path)
        defer {
            try? FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: locked.path)
            try? FileManager.default.removeItem(at: locked)
        }
        do {
            _ = try ShareQueueStore(containerURL: locked)
                .enqueue(note: "hi", target: .fallbackMainChat, urls: [], texts: [], stagedFiles: [])
            expect(false, "enqueue into a read-only container must throw")
        } catch let err as ShareQueueError {
            if case .io(.prepareQueueFolder, .permissionDenied, _) = err {
                expect(true, "")
            } else {
                expect(false, "expected io(prepareQueueFolder, permissionDenied), got \(err)")
            }
        } catch {
            expect(false, "unexpected error: \(error)")
        }
    }

    static func main() {
        testFallbackTargetsWhenUnsynced()
        testSyncedTargetsParsingFromRustJson()
        testEnqueueUrlTextImageAndPdfFifoAndFiles()
        testSanitizeAndRejectsEmptyOrTraversal()
        testMissingAppGroupEntitlementIsNotReportedAsReopenApp()
        testClassifiesFilesystemErrors()
        testExtensionCreatesQueueFoldersAndReportsUnwritableContainer()

        if failed > 0 {
            fputs("ShareQueueStoreTests: \(passed) passed, \(failed) failed\n", stderr)
            exit(1)
        }
        print("ShareQueueStoreTests: all \(passed) assertions passed")
    }
}
