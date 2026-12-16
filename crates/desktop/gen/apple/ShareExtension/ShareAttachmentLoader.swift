import Foundation
import ImageIO
import UIKit
import UniformTypeIdentifiers

/// Extracted preview + staged payload ready for display in `ShareSheetView` and commit via `ShareQueueStore`.
struct LoadedShareContent {
    var urls: [SharedUrl] = []
    var texts: [String] = []
    var files: [StagedShareFile] = []
    /// Memory-safe downsampled thumbnail for the first shared image (at most 320px).
    var primaryThumbnail: UIImage?
    /// Temporary staging directory holding copied provider files until `enqueue` or cancel cleans it up.
    let stagingDir: URL

    var isEmpty: Bool {
        urls.isEmpty && texts.isEmpty && files.isEmpty
    }

    func cleanupStaging() {
        try? FileManager.default.removeItem(at: stagingDir)
    }
}

/// Loads `NSExtensionItem` attachments asynchronously into `LoadedShareContent`, keeping peak
/// memory well under iOS Share Extension's ~120 MB ceiling.
enum ShareAttachmentLoader {
    static func load(from extensionItems: [NSExtensionItem]) async -> LoadedShareContent {
        let stagingDir = FileManager.default.temporaryDirectory
            .appendingPathComponent("theuth-share-stage-\(UUID().uuidString)", isDirectory: true)
        try? FileManager.default.createDirectory(at: stagingDir, withIntermediateDirectories: true)

        var content = LoadedShareContent(stagingDir: stagingDir)
        var seenURLStrings = Set<String>()
        var fileCounter = 0

        for item in extensionItems {
            let itemTitle = normalizedNonEmpty(item.attributedTitle?.string)
                ?? normalizedNonEmpty(item.attributedContentText?.string)
            let providers = item.attachments ?? []

            for provider in providers {
                // 1. PDF explicitly first (some apps expose PDF as both `com.adobe.pdf` and `public.file-url`).
                if provider.hasItemConformingToTypeIdentifier(UTType.pdf.identifier) {
                    fileCounter += 1
                    if let staged = await loadFileAttachment(
                        provider: provider,
                        typeIdentifier: UTType.pdf.identifier,
                        defaultExt: "pdf",
                        defaultMime: "application/pdf",
                        isImage: false,
                        stagingDir: stagingDir,
                        index: fileCounter
                    ) {
                        content.files.append(staged)
                        continue
                    }
                }

                // 2. Images (Photos, Screenshots, Safari images). Prefer file representation to avoid decoding full bitmap into RAM.
                if provider.hasItemConformingToTypeIdentifier(UTType.image.identifier) {
                    fileCounter += 1
                    if let (staged, thumb) = await loadImageAttachment(
                        provider: provider,
                        stagingDir: stagingDir,
                        index: fileCounter,
                        needsThumbnail: content.primaryThumbnail == nil
                    ) {
                        content.files.append(staged)
                        if content.primaryThumbnail == nil {
                            content.primaryThumbnail = thumb
                        }
                        continue
                    }
                }

                // 3. File URLs (Files app, Mail attachments, arbitrary documents).
                if provider.hasItemConformingToTypeIdentifier(UTType.fileURL.identifier) {
                    fileCounter += 1
                    if let staged = await loadFileURLAttachment(
                        provider: provider,
                        stagingDir: stagingDir,
                        index: fileCounter
                    ) {
                        if staged.isImage, content.primaryThumbnail == nil,
                           case .fileURL(let localURL) = staged.source {
                            content.primaryThumbnail = makeDownsampledThumbnail(from: localURL, maxPixelSize: 320)
                        }
                        content.files.append(staged)
                        continue
                    }
                }

                // 4. Web / App URLs (Safari, News, YouTube, etc.).
                if provider.hasItemConformingToTypeIdentifier(UTType.url.identifier) {
                    if let url = await loadURL(provider: provider) {
                        if url.isFileURL {
                            fileCounter += 1
                            if let staged = copyLocalFileToStaging(
                                srcURL: url,
                                suggestedName: provider.suggestedName,
                                stagingDir: stagingDir,
                                index: fileCounter
                            ) {
                                if staged.isImage, content.primaryThumbnail == nil,
                                   case .fileURL(let localURL) = staged.source {
                                    content.primaryThumbnail = makeDownsampledThumbnail(from: localURL, maxPixelSize: 320)
                                }
                                content.files.append(staged)
                                continue
                            }
                        } else {
                            let urlStr = url.absoluteString
                            if seenURLStrings.insert(urlStr).inserted {
                                let title = bestURLTitle(
                                    url: url,
                                    suggestedName: provider.suggestedName,
                                    itemTitle: itemTitle
                                )
                                content.urls.append(SharedUrl(url: urlStr, title: title))
                            }
                            continue
                        }
                    }
                }

                // 5. Plain text (Notes, Mail, selected text, apps that pass a URL as text).
                if provider.hasItemConformingToTypeIdentifier(UTType.plainText.identifier) {
                    if let text = await loadPlainText(provider: provider),
                       let trimmed = normalizedNonEmpty(text) {
                        if let standaloneURL = parseStandaloneWebURL(trimmed) {
                            let urlStr = standaloneURL.absoluteString
                            if seenURLStrings.insert(urlStr).inserted {
                                let title = bestURLTitle(
                                    url: standaloneURL,
                                    suggestedName: provider.suggestedName,
                                    itemTitle: itemTitle
                                )
                                content.urls.append(SharedUrl(url: urlStr, title: title))
                            }
                        } else if !seenURLStrings.contains(trimmed) {
                            content.texts.append(trimmed)
                        }
                        continue
                    }
                }

                // 6. Fallback generic data/item attachment.
                if let fallbackType = provider.registeredTypeIdentifiers.first {
                    fileCounter += 1
                    if let staged = await loadFileAttachment(
                        provider: provider,
                        typeIdentifier: fallbackType,
                        defaultExt: UTType(fallbackType)?.preferredFilenameExtension ?? "bin",
                        defaultMime: UTType(fallbackType)?.preferredMIMEType,
                        isImage: UTType(fallbackType)?.conforms(to: .image) ?? false,
                        stagingDir: stagingDir,
                        index: fileCounter
                    ) {
                        content.files.append(staged)
                    }
                }
            }

            // If the extension item had body text with no provider (rare host apps), preserve it.
            if providers.isEmpty, let body = normalizedNonEmpty(item.attributedContentText?.string) {
                if let standaloneURL = parseStandaloneWebURL(body) {
                    let urlStr = standaloneURL.absoluteString
                    if seenURLStrings.insert(urlStr).inserted {
                        content.urls.append(SharedUrl(url: urlStr, title: itemTitle))
                    }
                } else {
                    content.texts.append(body)
                }
            }
        }

        // Drop duplicate plain-text strings that are identical to an extracted URL or its title.
        if !content.urls.isEmpty {
            let urlSet = Set(content.urls.map(\.url))
            content.texts.removeAll { text in
                urlSet.contains(text)
            }
        }

        return content
    }

    // MARK: - Provider Loaders

    private static func loadURL(provider: NSItemProvider) async -> URL? {
        await withCheckedContinuation { cont in
            provider.loadItem(forTypeIdentifier: UTType.url.identifier, options: nil) { item, _ in
                if let url = item as? URL {
                    cont.resume(returning: url)
                } else if let nsurl = item as? NSURL, let url = nsurl as URL? {
                    cont.resume(returning: url)
                } else if let str = item as? String, let url = URL(string: str) {
                    cont.resume(returning: url)
                } else if let data = item as? Data,
                          let str = String(data: data, encoding: .utf8),
                          let url = URL(string: str.trimmingCharacters(in: .whitespacesAndNewlines)) {
                    cont.resume(returning: url)
                } else {
                    cont.resume(returning: nil)
                }
            }
        }
    }

    private static func loadPlainText(provider: NSItemProvider) async -> String? {
        await withCheckedContinuation { cont in
            provider.loadItem(forTypeIdentifier: UTType.plainText.identifier, options: nil) { item, _ in
                if let str = item as? String {
                    cont.resume(returning: str)
                } else if let attr = item as? NSAttributedString {
                    cont.resume(returning: attr.string)
                } else if let data = item as? Data, let str = String(data: data, encoding: .utf8) {
                    cont.resume(returning: str)
                } else {
                    cont.resume(returning: nil)
                }
            }
        }
    }

    private static func loadFileURLAttachment(
        provider: NSItemProvider,
        stagingDir: URL,
        index: Int
    ) async -> StagedShareFile? {
        let loadedURL: URL? = await withCheckedContinuation { cont in
            provider.loadItem(forTypeIdentifier: UTType.fileURL.identifier, options: nil) { item, _ in
                if let url = item as? URL {
                    cont.resume(returning: url)
                } else if let data = item as? Data, let url = URL(dataRepresentation: data, relativeTo: nil) {
                    cont.resume(returning: url)
                } else {
                    cont.resume(returning: nil)
                }
            }
        }
        guard let url = loadedURL, url.isFileURL else { return nil }
        return copyLocalFileToStaging(
            srcURL: url,
            suggestedName: provider.suggestedName,
            stagingDir: stagingDir,
            index: index
        )
    }

    private static func loadFileAttachment(
        provider: NSItemProvider,
        typeIdentifier: String,
        defaultExt: String,
        defaultMime: String?,
        isImage: Bool,
        stagingDir: URL,
        index: Int
    ) async -> StagedShareFile? {
        let suggestedName = provider.suggestedName
        return await withCheckedContinuation { cont in
            provider.loadFileRepresentation(forTypeIdentifier: typeIdentifier) { url, _ in
                guard let srcURL = url else {
                    cont.resume(returning: nil)
                    return
                }
                let originalName = Self.resolveOriginalName(
                    srcURL: srcURL,
                    suggestedName: suggestedName,
                    fallbackExt: defaultExt
                )
                let ut = UTType(filenameExtension: (originalName as NSString).pathExtension) ?? UTType(typeIdentifier)
                let ext = ShareQueueStore.sanitizeExtension(
                    (originalName as NSString).pathExtension.isEmpty
                        ? (ut?.preferredFilenameExtension ?? defaultExt)
                        : (originalName as NSString).pathExtension
                )
                let mime = ut?.preferredMIMEType ?? defaultMime
                let (storedName, _) = ShareQueueStore.sanitizeFilename(originalName, index: index, fallbackExt: ext)
                let dst = stagingDir.appendingPathComponent(storedName, isDirectory: false)
                do {
                    if FileManager.default.fileExists(atPath: dst.path) {
                        try FileManager.default.removeItem(at: dst)
                    }
                    try FileManager.default.copyItem(at: srcURL, to: dst)
                    let attrs = try? FileManager.default.attributesOfItem(atPath: dst.path)
                    let bytes = (attrs?[.size] as? NSNumber)?.uint64Value ?? 0
                    let imageFlag = isImage || (ut?.conforms(to: .image) ?? false)
                    cont.resume(returning: StagedShareFile(
                        source: .fileURL(dst),
                        originalName: originalName,
                        mimeType: mime,
                        ext: ext,
                        isImage: imageFlag,
                        estimatedBytes: bytes
                    ))
                } catch {
                    cont.resume(returning: nil)
                }
            }
        }
    }

    private static func loadImageAttachment(
        provider: NSItemProvider,
        stagingDir: URL,
        index: Int,
        needsThumbnail: Bool
    ) async -> (StagedShareFile, UIImage?)? {
        // First try file representation so original bytes stay on disk without loading full bitmap into RAM.
        let imageType = provider.registeredTypeIdentifiers
            .first(where: { UTType($0)?.conforms(to: .image) == true }) ?? UTType.image.identifier

        if let staged = await loadFileAttachment(
            provider: provider,
            typeIdentifier: imageType,
            defaultExt: "jpg",
            defaultMime: "image/jpeg",
            isImage: true,
            stagingDir: stagingDir,
            index: index
        ) {
            var thumb: UIImage?
            if needsThumbnail, case .fileURL(let stagedURL) = staged.source {
                thumb = makeDownsampledThumbnail(from: stagedURL, maxPixelSize: 320)
            }
            return (staged, thumb)
        }

        // Fallback: in-memory UIImage (e.g. screenshot markup or clipboard image).
        let image: UIImage? = await withCheckedContinuation { cont in
            provider.loadObject(ofClass: UIImage.self) { object, _ in
                cont.resume(returning: object as? UIImage)
            }
        }
        guard let uiImage = image else { return nil }
        guard let data = uiImage.jpegData(compressionQuality: 0.9) ?? uiImage.pngData() else {
            return nil
        }
        let isJPEG = uiImage.jpegData(compressionQuality: 0.9) != nil
        let ext = isJPEG ? "jpg" : "png"
        let mime = isJPEG ? "image/jpeg" : "image/png"
        let name = (normalizedNonEmpty(provider.suggestedName) ?? "image")
            .appending(provider.suggestedName?.contains(".") == true ? "" : ".\(ext)")
        let staged = StagedShareFile(
            source: .data(data),
            originalName: name,
            mimeType: mime,
            ext: ext,
            isImage: true,
            estimatedBytes: UInt64(data.count)
        )
        let thumb = needsThumbnail ? makeDownsampledThumbnail(from: data, maxPixelSize: 320) ?? uiImage : nil
        return (staged, thumb)
    }

    private static func copyLocalFileToStaging(
        srcURL: URL,
        suggestedName: String?,
        stagingDir: URL,
        index: Int
    ) -> StagedShareFile? {
        let accessed = srcURL.startAccessingSecurityScopedResource()
        defer {
            if accessed { srcURL.stopAccessingSecurityScopedResource() }
        }
        let originalName = resolveOriginalName(srcURL: srcURL, suggestedName: suggestedName, fallbackExt: "")
        let ext = ShareQueueStore.sanitizeExtension((originalName as NSString).pathExtension)
        let ut = ext.isEmpty ? nil : UTType(filenameExtension: ext)
        let mime = ut?.preferredMIMEType
        let isImage = ut?.conforms(to: .image) ?? false
        let (storedName, _) = ShareQueueStore.sanitizeFilename(originalName, index: index, fallbackExt: ext)
        let dst = stagingDir.appendingPathComponent(storedName, isDirectory: false)
        do {
            if FileManager.default.fileExists(atPath: dst.path) {
                try FileManager.default.removeItem(at: dst)
            }
            try FileManager.default.copyItem(at: srcURL, to: dst)
            let attrs = try? FileManager.default.attributesOfItem(atPath: dst.path)
            let bytes = (attrs?[.size] as? NSNumber)?.uint64Value ?? 0
            return StagedShareFile(
                source: .fileURL(dst),
                originalName: originalName,
                mimeType: mime,
                ext: ext,
                isImage: isImage,
                estimatedBytes: bytes
            )
        } catch {
            return nil
        }
    }

    // MARK: - Helpers

    private static func resolveOriginalName(srcURL: URL, suggestedName: String?, fallbackExt: String) -> String {
        let urlName = srcURL.lastPathComponent
        if !urlName.isEmpty, urlName != "/" {
            if (urlName as NSString).pathExtension.isEmpty, !fallbackExt.isEmpty {
                return "\(urlName).\(fallbackExt)"
            }
            return urlName
        }
        if let suggested = normalizedNonEmpty(suggestedName) {
            if (suggested as NSString).pathExtension.isEmpty, !fallbackExt.isEmpty {
                return "\(suggested).\(fallbackExt)"
            }
            return suggested
        }
        return fallbackExt.isEmpty ? "attachment" : "attachment.\(fallbackExt)"
    }

    private static func normalizedNonEmpty(_ raw: String?) -> String? {
        guard let trimmed = raw?.trimmingCharacters(in: .whitespacesAndNewlines), !trimmed.isEmpty else {
            return nil
        }
        return trimmed
    }

    private static func parseStandaloneWebURL(_ text: String) -> URL? {
        guard !text.contains("\n"), !text.contains(" "),
              let url = URL(string: text),
              let scheme = url.scheme?.lowercased(),
              (scheme == "http" || scheme == "https"),
              url.host != nil
        else {
            return nil
        }
        return url
    }

    private static func bestURLTitle(url: URL, suggestedName: String?, itemTitle: String?) -> String? {
        for candidate in [itemTitle, normalizedNonEmpty(suggestedName)] {
            if let c = candidate, c != url.absoluteString {
                return c
            }
        }
        return nil
    }

    private static func makeDownsampledThumbnail(from url: URL, maxPixelSize: Int) -> UIImage? {
        guard let source = CGImageSourceCreateWithURL(url as CFURL, nil) else { return nil }
        return downsample(source: source, maxPixelSize: maxPixelSize)
    }

    private static func makeDownsampledThumbnail(from data: Data, maxPixelSize: Int) -> UIImage? {
        guard let source = CGImageSourceCreateWithData(data as CFData, nil) else { return nil }
        return downsample(source: source, maxPixelSize: maxPixelSize)
    }

    private static func downsample(source: CGImageSource, maxPixelSize: Int) -> UIImage? {
        let options: [CFString: Any] = [
            kCGImageSourceCreateThumbnailFromImageAlways: true,
            kCGImageSourceShouldCacheImmediately: true,
            kCGImageSourceCreateThumbnailWithTransform: true,
            kCGImageSourceThumbnailMaxPixelSize: maxPixelSize,
        ]
        guard let cgImage = CGImageSourceCreateThumbnailAtIndex(source, 0, options as CFDictionary) else {
            return nil
        }
        return UIImage(cgImage: cgImage)
    }
}
