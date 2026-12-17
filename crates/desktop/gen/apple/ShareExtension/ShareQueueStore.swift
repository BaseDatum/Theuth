import Foundation
import CoreFoundation
import os

/// Shared constants matching `crates/desktop/src/ios_share_queue.rs`.
public enum ShareConstants {
    public static let appGroupID = "group.io.theuth.ios"
    public static let queueDirName = "share-queue"
    public static let itemsDirName = "items"
    public static let filesDirName = "files"
    public static let targetsFileName = "targets.json"
    public static let darwinNotificationName = "io.theuth.ios.shareQueueUpdated"
    public static let defaultNote = "Save this for later"
    public static let schemaVersion = 1
}

public enum ShareTargetKind: String, Codable, Equatable, Hashable, Sendable {
    case `default` = "default"
    case desk = "desk"
    case session = "session"
    case new = "new"
}

public struct ShareTarget: Codable, Equatable, Hashable, Identifiable, Sendable {
    public let id: String
    public let kind: ShareTargetKind
    public let engineId: String?
    public let sessionId: String?
    public let deskName: String?
    public let title: String
    public let subtitle: String?

    enum CodingKeys: String, CodingKey {
        case id
        case kind
        case engineId = "engine_id"
        case sessionId = "session_id"
        case deskName = "desk_name"
        case title
        case subtitle
    }

    public init(
        id: String,
        kind: ShareTargetKind,
        engineId: String? = nil,
        sessionId: String? = nil,
        deskName: String? = nil,
        title: String,
        subtitle: String? = nil
    ) {
        self.id = id
        self.kind = kind
        self.engineId = engineId
        self.sessionId = sessionId
        self.deskName = deskName
        self.title = title
        self.subtitle = subtitle
    }

    public static let fallbackMainChat = ShareTarget(
        id: "default",
        kind: .default,
        title: "Main chat",
        subtitle: "theuth"
    )

    public static let fallbackNewChat = ShareTarget(
        id: "new",
        kind: .new,
        title: "New chat",
        subtitle: "Start a fresh conversation"
    )
}

public struct ShareTargetsSnapshot: Codable, Equatable, Sendable {
    public let version: Int
    public let updatedAtMs: Int64
    public let defaultTargetId: String
    public let engineName: String?
    public let targets: [ShareTarget]

    enum CodingKeys: String, CodingKey {
        case version
        case updatedAtMs = "updated_at_ms"
        case defaultTargetId = "default_target_id"
        case engineName = "engine_name"
        case targets
    }

    public init(
        version: Int = ShareConstants.schemaVersion,
        updatedAtMs: Int64,
        defaultTargetId: String,
        engineName: String? = nil,
        targets: [ShareTarget]
    ) {
        self.version = version
        self.updatedAtMs = updatedAtMs
        self.defaultTargetId = defaultTargetId
        self.engineName = engineName
        self.targets = targets
    }
}

public struct SharedUrl: Codable, Equatable, Hashable, Sendable {
    public let url: String
    public let title: String?

    public init(url: String, title: String? = nil) {
        self.url = url
        self.title = title
    }
}

public struct SharedFile: Codable, Equatable, Hashable, Sendable {
    public let storedName: String
    public let originalName: String
    public let mimeType: String?
    public let ext: String
    public let bytes: UInt64
    public let isImage: Bool

    enum CodingKeys: String, CodingKey {
        case storedName = "stored_name"
        case originalName = "original_name"
        case mimeType = "mime_type"
        case ext
        case bytes
        case isImage = "is_image"
    }

    public init(
        storedName: String,
        originalName: String,
        mimeType: String? = nil,
        ext: String,
        bytes: UInt64,
        isImage: Bool
    ) {
        self.storedName = storedName
        self.originalName = originalName
        self.mimeType = mimeType
        self.ext = ext
        self.bytes = bytes
        self.isImage = isImage
    }
}

public struct SharedPayload: Codable, Equatable, Sendable {
    public let urls: [SharedUrl]
    public let texts: [String]
    public let files: [SharedFile]

    public init(urls: [SharedUrl] = [], texts: [String] = [], files: [SharedFile] = []) {
        self.urls = urls
        self.texts = texts
        self.files = files
    }

    public var isEmpty: Bool {
        urls.isEmpty && texts.isEmpty && files.isEmpty
    }
}

public struct QueuedShareItem: Codable, Equatable, Identifiable, Sendable {
    public let version: Int
    public let id: String
    public let clientInputId: String
    public let createdAtMs: Int64
    public let note: String
    public let target: ShareTarget
    public let payload: SharedPayload

    enum CodingKeys: String, CodingKey {
        case version
        case id
        case clientInputId = "client_input_id"
        case createdAtMs = "created_at_ms"
        case note
        case target
        case payload
    }

    public init(
        version: Int = ShareConstants.schemaVersion,
        id: String,
        clientInputId: String,
        createdAtMs: Int64,
        note: String,
        target: ShareTarget,
        payload: SharedPayload
    ) {
        self.version = version
        self.id = id
        self.clientInputId = clientInputId
        self.createdAtMs = createdAtMs
        self.note = note
        self.target = target
        self.payload = payload
    }
}

/// Source payload for a file to be copied into the App Group queue container on send.
public struct StagedShareFile: Sendable {
    public enum Source: Sendable {
        case fileURL(URL)
        case data(Data)
    }

    public let source: Source
    public let originalName: String
    public let mimeType: String?
    public let ext: String
    public let isImage: Bool
    public let estimatedBytes: UInt64

    public init(
        source: Source,
        originalName: String,
        mimeType: String? = nil,
        ext: String,
        isImage: Bool,
        estimatedBytes: UInt64 = 0
    ) {
        self.source = source
        self.originalName = originalName
        self.mimeType = mimeType
        self.ext = ext
        self.isImage = isImage
        self.estimatedBytes = estimatedBytes
    }
}

/// Which step of an enqueue touched the filesystem when it failed.
public enum ShareQueueStage: String, Equatable, Sendable {
    case prepareQueueFolder = "prepare the share queue folder"
    case copyAttachment = "copy an attachment into the share queue"
    case writeItem = "save the item to the share queue"
}

/// Coarse classification of an underlying filesystem `NSError`.
public enum ShareIOFailureKind: Equatable, Sendable {
    case permissionDenied
    case outOfSpace
    case other
}

public enum ShareQueueError: Error, LocalizedError, Equatable {
    /// `containerURL(forSecurityApplicationGroupIdentifier:)` returned nil. On iOS this happens only
    /// when the signed extension lacks the `com.apple.security.application-groups` entitlement for the
    /// group, which re-opening the app cannot fix.
    case appGroupNotEntitled(groupID: String)
    case emptyPayload
    case invalidSegment(String)
    case io(stage: ShareQueueStage, kind: ShareIOFailureKind, detail: String)

    public var errorDescription: String? {
        switch self {
        case .appGroupNotEntitled(let groupID):
            return "This theuth build's share extension is not signed for the App Group \(groupID), so it can't reach theuth's shared container. Re-opening theuth won't fix this; install an updated theuth build."
        case .emptyPayload:
            return "Nothing to send."
        case .invalidSegment(let seg):
            return "Invalid share queue identifier: \(seg)"
        case .io(let stage, .permissionDenied, let detail):
            return "Couldn't \(stage.rawValue): permission denied. (\(detail))"
        case .io(let stage, .outOfSpace, _):
            return "Couldn't \(stage.rawValue): not enough free storage. Free up space and try again."
        case .io(let stage, .other, let detail):
            return "Couldn't \(stage.rawValue). (\(detail))"
        }
    }

    /// Map a filesystem error raised during `stage` to a specific, user-readable failure.
    public static func classify(_ error: Error, stage: ShareQueueStage) -> ShareQueueError {
        let ns = error as NSError
        let underlying = ns.userInfo[NSUnderlyingErrorKey] as? NSError
        let codes: [(String, Int)] = [(ns.domain, ns.code)] + (underlying.map { [($0.domain, $0.code)] } ?? [])
        let kind: ShareIOFailureKind
        if codes.contains(where: { isPermission(domain: $0.0, code: $0.1) }) {
            kind = .permissionDenied
        } else if codes.contains(where: { isOutOfSpace(domain: $0.0, code: $0.1) }) {
            kind = .outOfSpace
        } else {
            kind = .other
        }
        var detail = "\(ns.domain) \(ns.code)"
        if let underlying {
            detail += " / \(underlying.domain) \(underlying.code)"
        }
        return .io(stage: stage, kind: kind, detail: detail)
    }

    private static func isPermission(domain: String, code: Int) -> Bool {
        switch domain {
        case NSCocoaErrorDomain:
            return code == NSFileWriteNoPermissionError || code == NSFileReadNoPermissionError
                || code == NSFileWriteVolumeReadOnlyError
        case NSPOSIXErrorDomain:
            return code == Int(EACCES) || code == Int(EPERM) || code == Int(EROFS)
        default:
            return false
        }
    }

    private static func isOutOfSpace(domain: String, code: Int) -> Bool {
        switch domain {
        case NSCocoaErrorDomain:
            return code == NSFileWriteOutOfSpaceError
        case NSPOSIXErrorDomain:
            return code == Int(ENOSPC) || code == Int(EDQUOT)
        default:
            return false
        }
    }
}

enum ShareLog {
    static let queue = Logger(subsystem: "io.theuth.ios.ShareExtension", category: "share-queue")
}

/// Durable App Group container queue writer/reader shared with `crates/desktop/src/ios_share_queue.rs`.
public final class ShareQueueStore {
    public let rootURL: URL
    private let fileManager: FileManager

    public init(containerURL: URL, fileManager: FileManager = .default) {
        self.rootURL = containerURL.appendingPathComponent(ShareConstants.queueDirName, isDirectory: true)
        self.fileManager = fileManager
    }

    /// Open the queue in the App Group container. `resolveContainer` defaults to
    /// `FileManager.containerURL(forSecurityApplicationGroupIdentifier:)`; tests inject it.
    public static func appGroupStore(
        fileManager: FileManager = .default,
        resolveContainer: ((String) -> URL?)? = nil
    ) throws(ShareQueueError) -> ShareQueueStore {
        let groupID = ShareConstants.appGroupID
        let resolve = resolveContainer ?? { fileManager.containerURL(forSecurityApplicationGroupIdentifier: $0) }
        guard let container = resolve(groupID) else {
            ShareLog.queue.fault(
                "containerURL(forSecurityApplicationGroupIdentifier: \(groupID, privacy: .public)) returned nil; the extension is not signed with this App Group entitlement"
            )
            throw ShareQueueError.appGroupNotEntitled(groupID: groupID)
        }
        return ShareQueueStore(containerURL: container, fileManager: fileManager)
    }

    /// Run a filesystem step, logging the underlying `NSError` and mapping it to `ShareQueueError.io`.
    private func perform<T>(_ stage: ShareQueueStage, _ body: () throws -> T) throws -> T {
        do {
            return try body()
        } catch {
            let ns = error as NSError
            let underlying = ns.userInfo[NSUnderlyingErrorKey] as? NSError
            ShareLog.queue.error(
                "failed to \(stage.rawValue, privacy: .public): \(ns.domain, privacy: .public) \(ns.code, privacy: .public) underlying=\(underlying?.domain ?? "-", privacy: .public) \(underlying?.code ?? 0, privacy: .public) \(ns.localizedDescription, privacy: .private)"
            )
            throw ShareQueueError.classify(error, stage: stage)
        }
    }

    public var itemsDirURL: URL {
        rootURL.appendingPathComponent(ShareConstants.itemsDirName, isDirectory: true)
    }

    public var filesDirURL: URL {
        rootURL.appendingPathComponent(ShareConstants.filesDirName, isDirectory: true)
    }

    public var targetsFileURL: URL {
        rootURL.appendingPathComponent(ShareConstants.targetsFileName, isDirectory: false)
    }

    /// Load synced chat targets from `targets.json`, falling back to `Main chat` + `New chat`.
    public func loadTargets() -> (targets: [ShareTarget], defaultTargetId: String, engineName: String?) {
        guard let data = try? Data(contentsOf: targetsFileURL),
              let snapshot = try? JSONDecoder().decode(ShareTargetsSnapshot.self, from: data),
              !snapshot.targets.isEmpty
        else {
            return (
                targets: [.fallbackMainChat, .fallbackNewChat],
                defaultTargetId: ShareTarget.fallbackMainChat.id,
                engineName: nil
            )
        }
        let defaultId = snapshot.targets.contains(where: { $0.id == snapshot.defaultTargetId })
            ? snapshot.defaultTargetId
            : snapshot.targets[0].id
        return (targets: snapshot.targets, defaultTargetId: defaultId, engineName: snapshot.engineName)
    }

    /// Copy any staged files and atomically commit the queued share item JSON into the App Group queue.
    @discardableResult
    public func enqueue(
        note: String,
        target: ShareTarget,
        urls: [SharedUrl],
        texts: [String],
        stagedFiles: [StagedShareFile],
        nowMs: Int64? = nil,
        id: String? = nil,
        clientInputId: String? = nil
    ) throws -> QueuedShareItem {
        let trimmedNote = note.trimmingCharacters(in: .whitespacesAndNewlines)
        if trimmedNote.isEmpty && urls.isEmpty && texts.isEmpty && stagedFiles.isEmpty {
            throw ShareQueueError.emptyPayload
        }

        let itemId = id ?? UUID().uuidString.lowercased()
        guard Self.isSafeSegment(itemId) else {
            throw ShareQueueError.invalidSegment(itemId)
        }
        let inputId = clientInputId ?? UUID().uuidString.lowercased()
        let createdAtMs = nowMs ?? Int64((Date().timeIntervalSince1970 * 1000.0).rounded())

        try perform(.prepareQueueFolder) {
            try fileManager.createDirectory(at: itemsDirURL, withIntermediateDirectories: true)
        }

        let itemFilesDir = filesDirURL.appendingPathComponent(itemId, isDirectory: true)
        var committedFiles: [SharedFile] = []

        do {
            if !stagedFiles.isEmpty {
                try perform(.copyAttachment) {
                    try fileManager.createDirectory(at: itemFilesDir, withIntermediateDirectories: true)
                }
                for (idx, staged) in stagedFiles.enumerated() {
                    let (storedName, cleanExt) = Self.sanitizeFilename(
                        staged.originalName,
                        index: idx + 1,
                        fallbackExt: staged.ext
                    )
                    let dst = itemFilesDir.appendingPathComponent(storedName, isDirectory: false)
                    let byteCount: UInt64 = try perform(.copyAttachment) {
                        switch staged.source {
                        case .fileURL(let srcURL):
                            let accessed = srcURL.startAccessingSecurityScopedResource()
                            defer {
                                if accessed {
                                    srcURL.stopAccessingSecurityScopedResource()
                                }
                            }
                            if fileManager.fileExists(atPath: dst.path) {
                                try fileManager.removeItem(at: dst)
                            }
                            try fileManager.copyItem(at: srcURL, to: dst)
                            let attrs = try fileManager.attributesOfItem(atPath: dst.path)
                            return (attrs[.size] as? NSNumber)?.uint64Value ?? staged.estimatedBytes
                        case .data(let data):
                            try data.write(to: dst, options: .atomic)
                            return UInt64(data.count)
                        }
                    }
                    committedFiles.append(
                        SharedFile(
                            storedName: storedName,
                            originalName: staged.originalName.isEmpty ? storedName : staged.originalName,
                            mimeType: staged.mimeType,
                            ext: cleanExt,
                            bytes: byteCount,
                            isImage: staged.isImage
                        )
                    )
                }
            }

            let item = QueuedShareItem(
                version: ShareConstants.schemaVersion,
                id: itemId,
                clientInputId: inputId,
                createdAtMs: createdAtMs,
                note: trimmedNote,
                target: target,
                payload: SharedPayload(urls: urls, texts: texts, files: committedFiles)
            )

            let finalName = Self.itemFilename(createdAtMs: createdAtMs, id: itemId)
            let tmpURL = itemsDirURL.appendingPathComponent(".tmp-\(itemId).json", isDirectory: false)
            let finalURL = itemsDirURL.appendingPathComponent(finalName, isDirectory: false)

            try perform(.writeItem) {
                let encoder = JSONEncoder()
                encoder.outputFormatting = [.prettyPrinted, .sortedKeys]
                let jsonData = try encoder.encode(item)
                try jsonData.write(to: tmpURL, options: .atomic)
                if fileManager.fileExists(atPath: finalURL.path) {
                    try fileManager.removeItem(at: finalURL)
                }
                try fileManager.moveItem(at: tmpURL, to: finalURL)
            }
            return item
        } catch {
            // Roll back any partially copied files so no orphaned blobs accumulate.
            try? fileManager.removeItem(at: itemFilesDir)
            let tmpURL = itemsDirURL.appendingPathComponent(".tmp-\(itemId).json", isDirectory: false)
            try? fileManager.removeItem(at: tmpURL)
            throw error
        }
    }

    /// List pending items in FIFO order (matches Rust `ShareQueueStore::list_items`).
    public func listPending() throws -> [QueuedShareItem] {
        guard fileManager.fileExists(atPath: itemsDirURL.path) else {
            return []
        }
        let entries = try fileManager.contentsOfDirectory(
            at: itemsDirURL,
            includingPropertiesForKeys: nil,
            options: [.skipsHiddenFiles]
        )
        let sorted = entries
            .filter { $0.pathExtension == "json" }
            .sorted { $0.lastPathComponent < $1.lastPathComponent }
        let decoder = JSONDecoder()
        return sorted.compactMap { url in
            guard let data = try? Data(contentsOf: url) else { return nil }
            return try? decoder.decode(QueuedShareItem.self, from: data)
        }
    }

    public static func itemFilename(createdAtMs: Int64, id: String) -> String {
        let clamped = max(0, createdAtMs)
        let padded = String(format: "%013lld", clamped)
        return "\(padded)-\(id).json"
    }

    public static func isSafeSegment(_ seg: String) -> Bool {
        guard !seg.isEmpty, seg != ".", seg != "..", !seg.hasPrefix(".") else {
            return false
        }
        return !seg.contains("/") && !seg.contains("\\") && !seg.contains("\0")
    }

    /// Build a safe single-segment stored filename (`01_stem.ext`) and sanitized lowercase extension
    /// matching `put_attachment`'s alphanumeric extension rule (≤ 16 ASCII chars).
    public static func sanitizeFilename(
        _ originalName: String,
        index: Int,
        fallbackExt: String
    ) -> (storedName: String, ext: String) {
        let base = (originalName as NSString).lastPathComponent
        let rawExt = (base as NSString).pathExtension
        let extCandidate = rawExt.isEmpty ? fallbackExt : rawExt
        let cleanExt = sanitizeExtension(extCandidate)

        let rawStem = rawExt.isEmpty ? base : (base as NSString).deletingPathExtension
        let allowed = CharacterSet.alphanumerics.union(CharacterSet(charactersIn: "-_"))
        var stem = rawStem
            .unicodeScalars
            .map { allowed.contains($0) ? Character($0) : "_" }
            .reduce(into: "") { acc, ch in
                if ch == "_" && acc.last == "_" { return }
                acc.append(ch)
            }
            .trimmingCharacters(in: CharacterSet(charactersIn: "_-"))

        if stem.isEmpty {
            stem = "attachment"
        }
        if stem.count > 48 {
            stem = String(stem.prefix(48))
        }
        let prefix = String(format: "%02d", max(1, index))
        let stored = cleanExt.isEmpty ? "\(prefix)_\(stem)" : "\(prefix)_\(stem).\(cleanExt)"
        return (storedName: stored, ext: cleanExt)
    }

    public static func sanitizeExtension(_ raw: String) -> String {
        let filtered = raw.lowercased().unicodeScalars.filter {
            ($0.value >= 48 && $0.value <= 57) || ($0.value >= 97 && $0.value <= 122)
        }
        let s = String(String.UnicodeScalarView(filtered))
        return s.count <= 16 ? s : String(s.prefix(16))
    }

    public static func formatBytes(_ bytes: UInt64) -> String {
        if bytes < 1024 {
            return "\(bytes) B"
        }
        let kb = Double(bytes) / 1024.0
        if kb < 1024.0 {
            return kb < 10 ? String(format: "%.1f KB", kb).replacingOccurrences(of: ".0 KB", with: " KB") : "\(Int(kb.rounded())) KB"
        }
        let mb = kb / 1024.0
        if mb < 1024.0 {
            return mb < 10 ? String(format: "%.1f MB", mb).replacingOccurrences(of: ".0 MB", with: " MB") : "\(Int(mb.rounded())) MB"
        }
        let gb = mb / 1024.0
        return String(format: "%.1f GB", gb).replacingOccurrences(of: ".0 GB", with: " GB")
    }

    /// Post a Darwin notification so an awake main app (e.g. iPad Split View) drains immediately.
    public static func postDarwinNotification() {
        let center = CFNotificationCenterGetDarwinNotifyCenter()
        let name = CFNotificationName(ShareConstants.darwinNotificationName as CFString)
        CFNotificationCenterPostNotification(center, name, nil, nil, true)
    }
}
