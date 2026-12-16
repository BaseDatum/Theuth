import SwiftUI
import UIKit

/// theuth warm-ink-on-bone / soot-and-bone palette (`crates/desktop/ui/src/styles.css`).
/// No pure #000/#FFF; mineral accents (Egyptian blue, malachite, carnelian).
struct ShareTheme {
    let scheme: ColorScheme

    var bgPage: Color { scheme == .dark ? Color(hex: 0x12100E) : Color(hex: 0xE8DCC8) }
    var bgLayer1: Color { scheme == .dark ? Color(hex: 0x1C1915) : Color(hex: 0xF3EADF) }
    var bgLayer2: Color { scheme == .dark ? Color(hex: 0x2A241C) : Color(hex: 0xD4C4A8) }
    var bgInput: Color { scheme == .dark ? Color(hex: 0x221E18) : Color(hex: 0xFAF5EC) }
    var fgPrimary: Color { scheme == .dark ? Color(hex: 0xE8DCC8) : Color(hex: 0x1A1612) }
    var fgSecondary: Color { scheme == .dark ? Color(hex: 0xC9B89A) : Color(hex: 0x6B5E4F) }
    var fgTertiary: Color { scheme == .dark ? Color(hex: 0x9A8B72) : Color(hex: 0x8F7F6A) }
    var fgAccent: Color { scheme == .dark ? Color(hex: 0x52A2CC) : Color(hex: 0x1D5F82) }
    var fgOnAccent: Color { scheme == .dark ? Color(hex: 0x12100E) : Color(hex: 0xF3EADF) }
    var border: Color { scheme == .dark ? Color(hex: 0x342D24) : Color(hex: 0xCFC0A4) }
    var carnelian: Color { scheme == .dark ? Color(hex: 0xD95038) : Color(hex: 0x8F2F1F) }
    var carnelianBg: Color { carnelian.opacity(scheme == .dark ? 0.16 : 0.12) }
    var malachite: Color { scheme == .dark ? Color(hex: 0x4F9C7C) : Color(hex: 0x265C47) }
    var accentWash: Color { fgAccent.opacity(scheme == .dark ? 0.16 : 0.11) }
}

private extension Color {
    init(hex: UInt32) {
        let r = Double((hex >> 16) & 0xFF) / 255.0
        let g = Double((hex >> 8) & 0xFF) / 255.0
        let b = Double(hex & 0xFF) / 255.0
        self.init(.sRGB, red: r, green: g, blue: b, opacity: 1.0)
    }
}

/// Vector Theta moon mark matching `assets/brand/theta-mark-{light,dark}.svg`.
struct ThetaMarkView: View {
    let ringColor: Color
    let barColor: Color
    var size: CGFloat = 22

    var body: some View {
        Canvas { ctx, sz in
            // SVG viewBox is 14 14 92 92; map coordinates into [0, sz].
            let scale = min(sz.width, sz.height) / 92.0
            func pt(_ x: CGFloat, _ y: CGFloat) -> CGPoint {
                CGPoint(x: (x - 14.0) * scale, y: (y - 14.0) * scale)
            }

            var ring = Path()
            let outerR = 42.0 * scale
            let outerC = pt(60, 60)
            ring.addEllipse(in: CGRect(
                x: outerC.x - outerR, y: outerC.y - outerR,
                width: outerR * 2, height: outerR * 2
            ))
            let innerR = 37.0 * scale
            let innerC = pt(64, 60)
            ring.addEllipse(in: CGRect(
                x: innerC.x - innerR, y: innerC.y - innerR,
                width: innerR * 2, height: innerR * 2
            ))
            ctx.fill(ring, with: .color(ringColor), style: FillStyle(eoFill: true))

            var bar = Path()
            bar.move(to: pt(24, 56.5))
            bar.addLine(to: pt(86, 56.5))
            bar.addLine(to: pt(101, 60))
            bar.addLine(to: pt(86, 63.5))
            bar.addLine(to: pt(24, 63.5))
            bar.closeSubpath()
            ctx.fill(bar, with: .color(barColor))
        }
        .frame(width: size, height: size)
        .accessibilityHidden(true)
    }
}

/// View model shared by `ShareViewController` and simulator previews.
@MainActor
final class ShareSheetViewModel: ObservableObject {
    enum Phase: Equatable {
        case loading
        case ready
        case sending
        case sent
        case failed(String)
    }

    @Published var phase: Phase = .loading
    @Published var note: String = ShareConstants.defaultNote
    @Published var targets: [ShareTarget]
    @Published var selectedTargetId: String
    @Published var engineName: String?
    @Published var urls: [SharedUrl] = []
    @Published var texts: [String] = []
    @Published var files: [StagedShareFile] = []
    @Published var primaryThumbnail: UIImage?
    @Published var errorMessage: String?

    init(
        targets: [ShareTarget] = [.fallbackMainChat, .fallbackNewChat],
        selectedTargetId: String = ShareTarget.fallbackMainChat.id,
        engineName: String? = nil
    ) {
        self.targets = targets
        self.selectedTargetId = selectedTargetId
        self.engineName = engineName
    }

    var selectedTarget: ShareTarget {
        targets.first(where: { $0.id == selectedTargetId })
            ?? targets.first
            ?? .fallbackMainChat
    }

    var canSend: Bool {
        switch phase {
        case .ready, .failed:
            let hasNote = !note.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            return hasNote || !urls.isEmpty || !texts.isEmpty || !files.isEmpty
        case .loading, .sending, .sent:
            return false
        }
    }

    func applyLoadedContent(_ content: LoadedShareContent) {
        self.urls = content.urls
        self.texts = content.texts
        self.files = content.files
        self.primaryThumbnail = content.primaryThumbnail
        self.phase = .ready
    }
}

struct ShareSheetView: View {
    @ObservedObject var model: ShareSheetViewModel
    let onCancel: () -> Void
    let onSend: () -> Void

    @Environment(\.colorScheme) private var colorScheme
    @FocusState private var noteFocused: Bool

    private var theme: ShareTheme { ShareTheme(scheme: colorScheme) }

    var body: some View {
        VStack(spacing: 0) {
            headerBar

            ScrollView(.vertical, showsIndicators: false) {
                VStack(alignment: .leading, spacing: 14) {
                    previewCard
                    noteField
                    if let err = model.errorMessage {
                        errorBanner(err)
                    }
                    footerBar
                }
                .padding(.horizontal, 16)
                .padding(.top, 12)
                .padding(.bottom, 18)
            }
        }
        .background(theme.bgPage.ignoresSafeArea())
        .tint(theme.fgAccent)
    }

    // MARK: - Header

    private var headerBar: some View {
        HStack(spacing: 10) {
            ThetaMarkView(
                ringColor: theme.fgPrimary,
                barColor: Color(red: 0x8F / 255.0, green: 0x2F / 255.0, blue: 0x1F / 255.0),
                size: 22
            )
            Text("Send to theuth")
                .font(.system(size: 16, weight: .semibold))
                .foregroundStyle(theme.fgPrimary)

            Spacer()

            Button("Cancel", action: onCancel)
                .font(.system(size: 15, weight: .medium))
                .foregroundStyle(theme.fgSecondary)
                .disabled(model.phase == .sending || model.phase == .sent)
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 13)
        .background(theme.bgLayer1)
        .overlay(alignment: .bottom) {
            Rectangle()
                .fill(theme.border)
                .frame(height: 0.5)
        }
    }

    // MARK: - Compact Preview Card

    @ViewBuilder
    private var previewCard: some View {
        VStack(alignment: .leading, spacing: 8) {
            if model.phase == .loading {
                HStack(spacing: 10) {
                    ProgressView()
                        .tint(theme.fgSecondary)
                    Text("Preparing shared item…")
                        .font(.system(size: 14))
                        .foregroundStyle(theme.fgSecondary)
                    Spacer()
                }
                .padding(14)
            } else if let firstURL = model.urls.first {
                urlPreview(firstURL, extraURLs: model.urls.count - 1)
            } else if let firstFile = model.files.first {
                filePreview(firstFile, extraFiles: model.files.count - 1)
            } else if let firstText = model.texts.first {
                textPreview(firstText)
            } else {
                HStack(spacing: 10) {
                    Image(systemName: "tray.and.arrow.down")
                        .font(.system(size: 16, weight: .medium))
                        .foregroundStyle(theme.fgSecondary)
                    Text("No attachment detected — send your note anyway.")
                        .font(.system(size: 14))
                        .foregroundStyle(theme.fgSecondary)
                    Spacer()
                }
                .padding(14)
            }

            // Compact secondary pills when sharing mixed content (e.g., URL + files, or URL + quoted text).
            let extras = secondarySummaryPills
            if !extras.isEmpty {
                HStack(spacing: 6) {
                    ForEach(extras, id: \.self) { label in
                        Text(label)
                            .font(.system(size: 11, weight: .medium))
                            .foregroundStyle(theme.fgSecondary)
                            .padding(.horizontal, 8)
                            .padding(.vertical, 3)
                            .background(theme.bgLayer2.opacity(0.65), in: Capsule())
                    }
                    Spacer()
                }
                .padding(.horizontal, 14)
                .padding(.bottom, 10)
            }
        }
        .background(theme.bgLayer1, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: 14, style: .continuous)
                .strokeBorder(theme.border, lineWidth: 1)
        )
    }

    private func urlPreview(_ item: SharedUrl, extraURLs: Int) -> some View {
        let parsed = URL(string: item.url)
        let host = parsed?.host?.replacingOccurrences(of: "^www\\.", with: "", options: .regularExpression) ?? item.url
        let headline = item.title ?? host

        return HStack(alignment: .center, spacing: 12) {
            ZStack {
                RoundedRectangle(cornerRadius: 10, style: .continuous)
                    .fill(theme.accentWash)
                    .frame(width: 44, height: 44)
                Image(systemName: "link")
                    .font(.system(size: 18, weight: .semibold))
                    .foregroundStyle(theme.fgAccent)
            }

            VStack(alignment: .leading, spacing: 3) {
                HStack(spacing: 6) {
                    Text(headline)
                        .font(.system(size: 15, weight: .semibold))
                        .foregroundStyle(theme.fgPrimary)
                        .lineLimit(2)
                    if extraURLs > 0 {
                        Text("+\(extraURLs)")
                            .font(.system(size: 11, weight: .semibold))
                            .foregroundStyle(theme.fgAccent)
                            .padding(.horizontal, 6)
                            .padding(.vertical, 2)
                            .background(theme.accentWash, in: Capsule())
                    }
                }
                Text(item.url)
                    .font(.system(size: 12, design: .monospaced))
                    .foregroundStyle(theme.fgTertiary)
                    .lineLimit(1)
                    .truncationMode(.middle)
            }
            Spacer(minLength: 0)
        }
        .padding(12)
    }

    private func filePreview(_ file: StagedShareFile, extraFiles: Int) -> some View {
        let isPDF = file.ext.lowercased() == "pdf" || file.mimeType == "application/pdf"
        let metaParts = [
            file.ext.isEmpty ? nil : file.ext.uppercased(),
            file.estimatedBytes > 0 ? ShareQueueStore.formatBytes(file.estimatedBytes) : nil,
        ].compactMap { $0 }
        let metaLine = metaParts.joined(separator: " · ")

        return HStack(alignment: .center, spacing: 12) {
            if file.isImage, let thumb = model.primaryThumbnail {
                ZStack(alignment: .bottomTrailing) {
                    Image(uiImage: thumb)
                        .resizable()
                        .aspectRatio(contentMode: .fill)
                        .frame(width: 54, height: 54)
                        .clipShape(RoundedRectangle(cornerRadius: 10, style: .continuous))
                        .overlay(
                            RoundedRectangle(cornerRadius: 10, style: .continuous)
                                .strokeBorder(theme.border, lineWidth: 0.75)
                        )
                    if extraFiles > 0 {
                        Text("+\(extraFiles)")
                            .font(.system(size: 10, weight: .bold))
                            .foregroundStyle(theme.fgOnAccent)
                            .padding(.horizontal, 5)
                            .padding(.vertical, 2)
                            .background(theme.fgAccent, in: Capsule())
                            .padding(3)
                    }
                }
            } else {
                ZStack {
                    RoundedRectangle(cornerRadius: 10, style: .continuous)
                        .fill(isPDF ? theme.carnelianBg : theme.accentWash)
                        .frame(width: 46, height: 46)
                    Image(systemName: isPDF ? "doc.richtext" : (file.isImage ? "photo" : "doc"))
                        .font(.system(size: 20, weight: .medium))
                        .foregroundStyle(isPDF ? theme.carnelian : theme.fgAccent)
                }
            }

            VStack(alignment: .leading, spacing: 3) {
                HStack(spacing: 6) {
                    Text(file.originalName)
                        .font(.system(size: 15, weight: .semibold))
                        .foregroundStyle(theme.fgPrimary)
                        .lineLimit(1)
                        .truncationMode(.middle)
                    if extraFiles > 0 && !(file.isImage && model.primaryThumbnail != nil) {
                        Text("+\(extraFiles)")
                            .font(.system(size: 11, weight: .semibold))
                            .foregroundStyle(theme.fgAccent)
                            .padding(.horizontal, 6)
                            .padding(.vertical, 2)
                            .background(theme.accentWash, in: Capsule())
                    }
                }
                if !metaLine.isEmpty {
                    Text(metaLine)
                        .font(.system(size: 12))
                        .foregroundStyle(theme.fgSecondary)
                }
            }
            Spacer(minLength: 0)
        }
        .padding(12)
    }

    private func textPreview(_ text: String) -> some View {
        HStack(alignment: .top, spacing: 12) {
            ZStack {
                RoundedRectangle(cornerRadius: 10, style: .continuous)
                    .fill(theme.bgLayer2.opacity(0.65))
                    .frame(width: 40, height: 40)
                Image(systemName: "text.quote")
                    .font(.system(size: 16, weight: .medium))
                    .foregroundStyle(theme.fgSecondary)
            }
            VStack(alignment: .leading, spacing: 4) {
                Text(text)
                    .font(.system(size: 14))
                    .foregroundStyle(theme.fgPrimary)
                    .lineLimit(3)
                Text("\(text.count) characters")
                    .font(.system(size: 11))
                    .foregroundStyle(theme.fgTertiary)
            }
            Spacer(minLength: 0)
        }
        .padding(12)
    }

    private var secondarySummaryPills: [String] {
        var pills: [String] = []
        if !model.urls.isEmpty {
            if !model.files.isEmpty {
                pills.append("\(model.files.count) \(model.files.count == 1 ? "attachment" : "attachments")")
            }
            if !model.texts.isEmpty {
                pills.append("With text")
            }
        } else if !model.files.isEmpty && !model.texts.isEmpty {
            pills.append("With text")
        }
        return pills
    }

    // MARK: - One-line Note Field

    private var noteField: some View {
        VStack(alignment: .leading, spacing: 6) {
            Text("Note")
                .font(.system(size: 12, weight: .medium))
                .foregroundStyle(theme.fgSecondary)

            HStack(spacing: 8) {
                TextField(
                    "Add a note (e.g. remind me Friday)",
                    text: $model.note
                )
                .font(.system(size: 15))
                .foregroundStyle(theme.fgPrimary)
                .submitLabel(.send)
                .focused($noteFocused)
                .onSubmit {
                    if model.canSend {
                        onSend()
                    }
                }
                .disabled(model.phase == .sending || model.phase == .sent)

                if !model.note.isEmpty && model.phase != .sending && model.phase != .sent {
                    Button {
                        model.note = ""
                        noteFocused = true
                    } label: {
                        Image(systemName: "xmark.circle.fill")
                            .font(.system(size: 16))
                            .foregroundStyle(theme.fgTertiary)
                    }
                    .buttonStyle(.plain)
                    .accessibilityLabel("Clear note")
                }
            }
            .padding(.horizontal, 12)
            .padding(.vertical, 11)
            .background(theme.bgInput, in: RoundedRectangle(cornerRadius: 11, style: .continuous))
            .overlay(
                RoundedRectangle(cornerRadius: 11, style: .continuous)
                    .strokeBorder(noteFocused ? theme.fgAccent : theme.border, lineWidth: noteFocused ? 1.5 : 1)
            )
        }
    }

    // MARK: - Target Picker + Send Button

    private var footerBar: some View {
        HStack(spacing: 10) {
            Menu {
                ForEach(model.targets) { target in
                    Button {
                        model.selectedTargetId = target.id
                    } label: {
                        HStack {
                            Text(targetMenuLabel(target))
                            if target.id == model.selectedTarget.id {
                                Image(systemName: "checkmark")
                            }
                        }
                    }
                }
            } label: {
                HStack(spacing: 7) {
                    Text("To")
                        .font(.system(size: 12, weight: .medium))
                        .foregroundStyle(theme.fgTertiary)

                    Image(systemName: iconForTarget(model.selectedTarget))
                        .font(.system(size: 13, weight: .medium))
                        .foregroundStyle(theme.fgAccent)

                    VStack(alignment: .leading, spacing: 1) {
                        Text(model.selectedTarget.title)
                            .font(.system(size: 14, weight: .semibold))
                            .foregroundStyle(theme.fgPrimary)
                            .lineLimit(1)
                        if let sub = targetSubtitle(model.selectedTarget) {
                            Text(sub)
                                .font(.system(size: 11))
                                .foregroundStyle(theme.fgSecondary)
                                .lineLimit(1)
                        }
                    }

                    Spacer(minLength: 4)

                    Image(systemName: "chevron.up.chevron.down")
                        .font(.system(size: 11, weight: .semibold))
                        .foregroundStyle(theme.fgTertiary)
                }
                .padding(.horizontal, 12)
                .padding(.vertical, 8)
                .frame(minHeight: 44)
                .background(theme.bgLayer1, in: RoundedRectangle(cornerRadius: 11, style: .continuous))
                .overlay(
                    RoundedRectangle(cornerRadius: 11, style: .continuous)
                        .strokeBorder(theme.border, lineWidth: 1)
                )
            }
            .disabled(model.phase == .sending || model.phase == .sent)

            Button(action: onSend) {
                HStack(spacing: 6) {
                    switch model.phase {
                    case .sending:
                        ProgressView()
                            .controlSize(.small)
                            .tint(theme.fgOnAccent)
                        Text("Sending")
                    case .sent:
                        Image(systemName: "checkmark")
                            .font(.system(size: 14, weight: .bold))
                        Text("Saved")
                    default:
                        Image(systemName: "paperplane.fill")
                            .font(.system(size: 13, weight: .semibold))
                        Text("Send")
                    }
                }
                .font(.system(size: 15, weight: .semibold))
                .foregroundStyle(theme.fgOnAccent)
                .padding(.horizontal, 18)
                .frame(minHeight: 44)
                .background(
                    (model.phase == .sent ? theme.malachite : theme.fgAccent)
                        .opacity(model.canSend || model.phase == .sending || model.phase == .sent ? 1.0 : 0.45),
                    in: RoundedRectangle(cornerRadius: 11, style: .continuous)
                )
            }
            .buttonStyle(.plain)
            .disabled(!model.canSend)
        }
    }

    private func errorBanner(_ message: String) -> some View {
        HStack(spacing: 8) {
            Image(systemName: "exclamationmark.triangle.fill")
                .font(.system(size: 14))
                .foregroundStyle(theme.carnelian)
            Text(message)
                .font(.system(size: 13))
                .foregroundStyle(theme.carnelian)
                .fixedSize(horizontal: false, vertical: true)
            Spacer(minLength: 0)
        }
        .padding(10)
        .background(theme.carnelianBg, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: 10, style: .continuous)
                .strokeBorder(theme.carnelian.opacity(0.35), lineWidth: 1)
        )
    }

    private func iconForTarget(_ target: ShareTarget) -> String {
        switch target.kind {
        case .default, .desk:
            return "sparkles"
        case .session:
            return "bubble.left"
        case .new:
            return "square.and.pencil"
        }
    }

    private func targetSubtitle(_ target: ShareTarget) -> String? {
        if let sub = target.subtitle, !sub.isEmpty {
            if let engine = model.engineName, !engine.isEmpty, target.kind == .desk || target.kind == .default {
                return "\(sub) · \(engine)"
            }
            return sub
        }
        return model.engineName
    }

    private func targetMenuLabel(_ target: ShareTarget) -> String {
        if let sub = target.subtitle, !sub.isEmpty {
            return "\(target.title) — \(sub)"
        }
        return target.title
    }
}
