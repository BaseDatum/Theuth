import SwiftUI
import WidgetKit
import AppIntents

/// Renders a `WidgetSnapshot` (and optional `WidgetSpec`) declaratively across all 7 WidgetKit families,
/// light & dark color schemes, and `.fullColor` / `.accented` (tinted) / `.vibrant` rendering modes.
public struct AgentWidgetRootView: View {
    public let spec: WidgetSpec?
    public let snapshot: WidgetSnapshot
    public let renderDate: Date
    public let isStale: Bool
    public let feedbackMessage: String?

    @Environment(\.widgetFamily) private var family
    @Environment(\.colorScheme) private var colorScheme
    @Environment(\.widgetRenderingMode) private var renderingMode

    public init(
        spec: WidgetSpec?,
        snapshot: WidgetSnapshot,
        renderDate: Date = Date(),
        isStale: Bool? = nil,
        feedbackMessage: String? = nil
    ) {
        self.spec = spec
        self.snapshot = snapshot
        self.renderDate = renderDate
        self.isStale = isStale ?? snapshot.isStale(at: renderDate)
        self.feedbackMessage = feedbackMessage
    }

    private var theme: WidgetTheme {
        WidgetTheme(colorScheme: colorScheme, renderingMode: renderingMode)
    }

    private var tapURL: URL? {
        let raw = snapshot.tap?.open ?? spec?.tap?.open
        guard let raw, !raw.isEmpty else { return nil }
        let resolved = snapshot.data.interpolate(raw).trimmingCharacters(in: .whitespacesAndNewlines)
        guard !resolved.isEmpty else { return nil }
        return URL(string: resolved)
    }

    public var body: some View {
        AgentWidgetCanvasView(
            spec: spec,
            snapshot: snapshot,
            renderDate: renderDate,
            isStale: isStale,
            feedbackMessage: feedbackMessage,
            family: family,
            colorScheme: colorScheme,
            renderingMode: renderingMode
        )
        .widgetURL(tapURL)
        .containerBackground(for: .widget) {
            if isAccessoryFamily {
                Color.clear
            } else {
                theme.containerBackgroundView
            }
        }
    }

    private var isAccessoryFamily: Bool {
        switch family {
        case .accessoryCircular, .accessoryRectangular, .accessoryInline:
            return true
        default:
            return false
        }
    }
}

/// Pure SwiftUI canvas view shared by `AgentWidgetRootView` (live WidgetKit extension) and
/// simulator/preview harnesses so every family, color scheme, rendering mode, and stale badge
/// renders through the exact same code path.
public struct AgentWidgetCanvasView: View {
    public let spec: WidgetSpec?
    public let snapshot: WidgetSnapshot
    public let renderDate: Date
    public let isStale: Bool
    public let feedbackMessage: String?
    public let family: WidgetFamily
    public let colorScheme: ColorScheme
    public let renderingMode: WidgetRenderingMode

    public init(
        spec: WidgetSpec?,
        snapshot: WidgetSnapshot,
        renderDate: Date = Date(),
        isStale: Bool? = nil,
        feedbackMessage: String? = nil,
        family: WidgetFamily,
        colorScheme: ColorScheme,
        renderingMode: WidgetRenderingMode = .fullColor
    ) {
        self.spec = spec
        self.snapshot = snapshot
        self.renderDate = renderDate
        self.isStale = isStale ?? snapshot.isStale(at: renderDate)
        self.feedbackMessage = feedbackMessage
        self.family = family
        self.colorScheme = colorScheme
        self.renderingMode = renderingMode
    }

    private var theme: WidgetTheme {
        WidgetTheme(colorScheme: colorScheme, renderingMode: renderingMode)
    }

    public var body: some View {
        switch family {
        case .accessoryInline:
            AccessoryInlineNodeView(
                node: snapshot.layout,
                data: snapshot.data,
                fallbackName: spec?.name ?? "theuth",
                isStale: isStale
            )
        case .accessoryCircular:
            AccessoryCircularNodeView(
                node: snapshot.layout,
                data: snapshot.data,
                fallbackName: spec?.name ?? "theuth",
                isStale: isStale,
                theme: theme
            )
        case .accessoryRectangular:
            AccessoryRectangularNodeView(
                node: snapshot.layout,
                data: snapshot.data,
                widgetId: snapshot.widgetId,
                isStale: isStale,
                ageLabel: snapshot.ageLabel(at: renderDate),
                theme: theme
            )
        default:
            homeScreenBody
        }
    }

    private var homeScreenBody: some View {
        VStack(alignment: .leading, spacing: family == .systemSmall ? 4 : 6) {
            WidgetNodeView(
                node: snapshot.layout,
                data: snapshot.data,
                widgetId: snapshot.widgetId,
                family: family,
                theme: theme,
                depth: 0
            )
            .opacity(isStale ? 0.84 : 1.0)
            .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)

            if isStale || feedbackMessage != nil {
                statusFooter
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
    }

    @ViewBuilder
    private var statusFooter: some View {
        HStack(spacing: 4) {
            if isStale {
                HStack(spacing: 3) {
                    Image(systemName: "clock.arrow.circlepath")
                        .font(.system(size: 8.5, weight: .semibold))
                    let age = snapshot.ageLabel(at: renderDate)
                    Text(age.isEmpty ? "Stale" : "Stale · \(age)")
                        .font(.system(size: 9.5, weight: .medium))
                        .lineLimit(1)
                }
                .foregroundStyle(theme.staleForeground)
                .padding(.horizontal, 6)
                .padding(.vertical, 2)
                .background(
                    Capsule(style: .continuous)
                        .fill(theme.staleBackground)
                )
            }
            Spacer(minLength: 4)
            if let feedbackMessage, !feedbackMessage.isEmpty {
                Text(feedbackMessage)
                    .font(.system(size: 9.5, weight: .semibold))
                    .foregroundStyle(theme.accent)
                    .widgetAccentable()
                    .lineLimit(1)
            } else if isStale {
                WidgetThetaMark(
                    ringColor: theme.fgTertiary,
                    barColor: theme.staleForeground,
                    size: 10
                )
            }
        }
    }
}

// MARK: - Recursive Node Renderer

public struct WidgetNodeView: View {
    public let node: WidgetNode
    public let data: JSONValue
    public let widgetId: String
    public let family: WidgetFamily
    public let theme: WidgetTheme
    public let depth: Int

    public init(
        node: WidgetNode,
        data: JSONValue,
        widgetId: String,
        family: WidgetFamily,
        theme: WidgetTheme,
        depth: Int = 0
    ) {
        self.node = node
        self.data = data
        self.widgetId = widgetId
        self.family = family
        self.theme = theme
        self.depth = depth
    }

    public var body: some View {
        if depth >= WidgetConstants.maxRenderDepth {
            EmptyView()
        } else {
            renderedNode
        }
    }

    @ViewBuilder
    private var renderedNode: some View {
        switch node {
        case .stack(let s):
            renderStack(s)
        case .text(let t):
            renderText(t)
        case .metric(let m):
            renderMetric(m)
        case .gauge(let g):
            renderGauge(g)
        case .sparkline(let sp):
            renderSparkline(sp)
        case .list(let l):
            renderList(l)
        case .symbol(let sym):
            renderSymbol(sym)
        case .spacer:
            Spacer(minLength: 2)
        case .divider:
            renderDivider()
        case .button(let b):
            renderButton(b)
        case .date(let d):
            renderDate(d)
        case .unknown:
            EmptyView()
        }
    }

    // MARK: Stack

    @ViewBuilder
    private func renderStack(_ s: StackNodeData) -> some View {
        let isCompact = family == .systemSmall || family == .accessoryRectangular
        let isMedium = family == .systemMedium
        let defaultGap: CGFloat = s.dir == .h
            ? (isCompact ? 5 : 8)
            : (isCompact ? 3.5 : (isMedium ? 4.5 : 6))
        let rawGap = s.gap.map { CGFloat(max(0, min($0, 32))) } ?? defaultGap
        let spacing = (isCompact || isMedium) ? min(rawGap, defaultGap + 1) : rawGap

        switch s.dir {
        case .v:
            VStack(alignment: horizontalAlignment(s.align), spacing: spacing) {
                ForEach(Array(s.children.enumerated()), id: \.offset) { _, child in
                    WidgetNodeView(
                        node: child,
                        data: data,
                        widgetId: widgetId,
                        family: family,
                        theme: theme,
                        depth: depth + 1
                    )
                }
            }
        case .h:
            HStack(alignment: verticalAlignment(s.align), spacing: spacing) {
                ForEach(Array(s.children.enumerated()), id: \.offset) { _, child in
                    WidgetNodeView(
                        node: child,
                        data: data,
                        widgetId: widgetId,
                        family: family,
                        theme: theme,
                        depth: depth + 1
                    )
                }
            }
        }
    }

    private func horizontalAlignment(_ align: String?) -> HorizontalAlignment {
        switch align?.lowercased() {
        case "center": return .center
        case "trailing", "end", "right": return .trailing
        default: return .leading
        }
    }

    private func verticalAlignment(_ align: String?) -> VerticalAlignment {
        switch align?.lowercased() {
        case "top", "start": return .top
        case "bottom", "end": return .bottom
        case "baseline", "firsttextbaseline": return .firstTextBaseline
        default: return .center
        }
    }

    // MARK: Text

    @ViewBuilder
    private func renderText(_ t: TextNodeData) -> some View {
        let resolved = data.interpolate(t.text)
        let tone = WidgetTone.from(t.tone.map { data.interpolate($0) })
        let font = fontForTextStyle(t.style)
        Text(resolved)
            .font(font)
            .foregroundStyle(theme.color(for: tone))
            .widgetAccentableIf(theme.isAccentable(tone: tone))
            .lineLimit(t.lines)
            .fixedSize(horizontal: false, vertical: t.lines == nil && family != .systemSmall)
    }

    private func fontForTextStyle(_ style: WidgetTextStyle) -> Font {
        let small = family == .systemSmall || family == .accessoryRectangular
        switch style {
        case .title:
            return .system(size: small ? 16 : 20, weight: .bold, design: .default)
        case .headline:
            return .system(size: small ? 13.5 : 15.5, weight: .semibold, design: .default)
        case .body:
            return .system(size: small ? 12 : 13.5, weight: .regular, design: .default)
        case .caption:
            return .system(size: small ? 10 : 11, weight: .medium, design: .default)
        case .mono:
            return .system(size: small ? 10 : 11.5, weight: .medium, design: .monospaced)
        }
    }

    // MARK: Metric

    @ViewBuilder
    private func renderMetric(_ m: MetricNodeData) -> some View {
        let label = data.interpolate(m.label)
        let value = data.interpolate(m.value)
        let delta = m.delta.map { data.interpolate($0) }.flatMap { $0.isEmpty ? nil : $0 }
        let trend = WidgetTrend.from(m.trend.map { data.interpolate($0) })
        let isSmall = family == .systemSmall || family == .accessoryRectangular
        let isMedium = family == .systemMedium

        VStack(alignment: .leading, spacing: 1.5) {
            if !label.isEmpty {
                Text(label)
                    .font(.system(size: isSmall ? 10 : 11, weight: .medium))
                    .foregroundStyle(theme.fgSecondary)
                    .lineLimit(1)
            }
            Text(value)
                .font(.system(size: isSmall ? 22 : (isMedium ? 25 : 30), weight: .bold, design: .rounded))
                .monospacedDigit()
                .foregroundStyle(theme.fgPrimary)
                .widgetAccentable()
                .minimumScaleFactor(0.55)
                .lineLimit(1)
            if delta != nil || trend != nil {
                HStack(spacing: 3) {
                    if let trend {
                        Image(systemName: trendSymbol(trend))
                            .font(.system(size: 9.5, weight: .bold))
                    }
                    if let delta {
                        Text(delta)
                            .font(.system(size: isSmall ? 10 : 11, weight: .semibold))
                            .monospacedDigit()
                            .lineLimit(1)
                    }
                }
                .foregroundStyle(trendColor(trend))
                .widgetAccentableIf(trend == .up || trend == .down)
            }
        }
    }

    private func trendSymbol(_ trend: WidgetTrend) -> String {
        switch trend {
        case .up: return "arrow.up.right"
        case .down: return "arrow.down.right"
        case .flat: return "minus"
        }
    }

    private func trendColor(_ trend: WidgetTrend?) -> Color {
        switch trend {
        case .up: return theme.success
        case .down: return theme.danger
        case .flat, .none: return theme.fgSecondary
        }
    }

    // MARK: Gauge

    @ViewBuilder
    private func renderGauge(_ g: GaugeNodeData) -> some View {
        let rawVal = g.value.resolve(against: data) ?? 0
        let minVal = g.min?.resolve(against: data) ?? 0
        let inferredMax = rawVal > 1.0 ? 100.0 : 1.0
        let maxValRaw = g.max?.resolve(against: data) ?? inferredMax
        let maxVal = maxValRaw > minVal ? maxValRaw : minVal + 1.0
        let clamped = min(max(rawVal, minVal), maxVal)
        let progress = (clamped - minVal) / (maxVal - minVal)
        let label = g.label.map { data.interpolate($0) } ?? ""
        let pctText = formatGaugeValue(clamped: clamped, minVal: minVal, maxVal: maxVal, progress: progress)

        if family == .accessoryRectangular {
            Gauge(value: clamped, in: minVal...maxVal) {
                if !label.isEmpty {
                    Text(label).font(.caption2).lineLimit(1)
                }
            } currentValueLabel: {
                Text(pctText).font(.caption2).monospacedDigit()
            }
            .gaugeStyle(.accessoryLinear)
            .widgetAccentable()
        } else {
            VStack(alignment: .leading, spacing: 4) {
                HStack(spacing: 4) {
                    if !label.isEmpty {
                        Text(label)
                            .font(.system(size: family == .systemSmall ? 10 : 11, weight: .medium))
                            .foregroundStyle(theme.fgSecondary)
                            .lineLimit(1)
                    }
                    Spacer(minLength: 4)
                    Text(pctText)
                        .font(.system(size: family == .systemSmall ? 10.5 : 11.5, weight: .semibold, design: .monospaced))
                        .foregroundStyle(theme.fgPrimary)
                        .lineLimit(1)
                }
                GeometryReader { geo in
                    ZStack(alignment: .leading) {
                        Capsule(style: .continuous)
                            .fill(theme.bgPill)
                        Capsule(style: .continuous)
                            .fill(theme.accent)
                            .frame(width: max(4, geo.size.width * CGFloat(progress)))
                            .widgetAccentable()
                    }
                }
                .frame(height: family == .systemSmall ? 6 : 7)
            }
        }
    }

    private func formatGaugeValue(clamped: Double, minVal: Double, maxVal: Double, progress: Double) -> String {
        if (minVal == 0 && maxVal == 100) || (minVal == 0 && maxVal == 1) {
            return "\(Int((progress * 100).rounded()))%"
        }
        if clamped.rounded() == clamped {
            return "\(Int(clamped))/\(Int(maxVal))"
        }
        return String(format: "%.1f/%.0f", clamped, maxVal)
    }

    // MARK: Sparkline

    @ViewBuilder
    private func renderSparkline(_ sp: SparklineNodeData) -> some View {
        let values = sp.values.resolve(against: data)
        let height: CGFloat = {
            switch family {
            case .systemSmall: return 22
            case .systemMedium: return 28
            case .systemLarge, .systemExtraLarge: return 44
            default: return 20
            }
        }()
        SparklinePathView(values: values, theme: theme)
            .frame(minWidth: 48, idealWidth: 96, maxWidth: .infinity, minHeight: height, maxHeight: height)
    }

    // MARK: List

    @ViewBuilder
    private func renderList(_ l: ListNodeData) -> some View {
        let allItems = l.items.resolve(against: data)
        let familyCap: Int = {
            switch family {
            case .systemSmall: return 2
            case .systemMedium: return 2
            case .systemLarge: return 5
            case .systemExtraLarge: return 8
            case .accessoryRectangular: return 2
            default: return 1
            }
        }()
        let cap = l.max.map { max(0, min($0, familyCap)) } ?? familyCap
        let shown = Array(allItems.prefix(cap))

        if shown.isEmpty {
            EmptyView()
        } else {
            VStack(alignment: .leading, spacing: family == .systemSmall ? 3 : 4) {
                ForEach(Array(shown.enumerated()), id: \.offset) { idx, item in
                    let tone = WidgetTone.from(item.tone)
                    HStack(spacing: 5) {
                        if tone != .default {
                            Circle()
                                .fill(theme.color(for: tone))
                                .frame(width: 5.5, height: 5.5)
                                .widgetAccentableIf(theme.isAccentable(tone: tone))
                        }
                        Text(item.title)
                            .font(.system(size: family == .systemSmall ? 11 : 12.5, weight: .medium))
                            .foregroundStyle(theme.fgPrimary)
                            .lineLimit(1)
                        Spacer(minLength: 4)
                        if let detail = item.detail, !detail.isEmpty {
                            Text(detail)
                                .font(.system(size: family == .systemSmall ? 10 : 11, weight: .medium, design: .monospaced))
                                .foregroundStyle(tone == .danger || tone == .warning ? theme.color(for: tone) : theme.fgTertiary)
                                .lineLimit(1)
                        }
                    }
                    if idx < shown.count - 1 {
                        Rectangle()
                            .fill(theme.border.opacity(0.65))
                            .frame(height: 0.5)
                    }
                }
            }
        }
    }

    // MARK: Symbol

    @ViewBuilder
    private func renderSymbol(_ sym: SymbolNodeData) -> some View {
        let name = data.interpolate(sym.name).trimmingCharacters(in: .whitespacesAndNewlines)
        let resolvedName = name.isEmpty ? "circle.fill" : name
        let tone = WidgetTone.from(sym.tone.map { data.interpolate($0) })
        Image(systemName: resolvedName)
            .font(.system(size: family == .systemSmall ? 12 : 13.5, weight: .semibold))
            .foregroundStyle(theme.color(for: tone))
            .widgetAccentableIf(theme.isAccentable(tone: tone))
    }

    // MARK: Divider

    @ViewBuilder
    private func renderDivider() -> some View {
        if theme.isVibrant {
            Divider()
        } else {
            Rectangle()
                .fill(theme.border)
                .frame(height: 0.5)
        }
    }

    // MARK: Button

    @ViewBuilder
    private func renderButton(_ b: ButtonNodeData) -> some View {
        let label = data.interpolate(b.label)
        let symbol = b.symbol.map { data.interpolate($0).trimmingCharacters(in: .whitespacesAndNewlines) }

        switch b.intent {
        case .openURL(let rawURL):
            let resolvedURL = data.interpolate(rawURL).trimmingCharacters(in: .whitespacesAndNewlines)
            if #available(iOS 18.0, *),
               let parsed = URL(string: resolvedURL),
               let scheme = parsed.scheme?.lowercased(),
               scheme == "https" || scheme == "http" {
                Button(intent: OpenURLIntent(parsed)) {
                    buttonLabel(label: label, symbol: symbol)
                }
                .buttonStyle(.plain)
            } else {
                Button(intent: OpenWidgetURLIntent(url: resolvedURL)) {
                    buttonLabel(label: label, symbol: symbol)
                }
                .buttonStyle(.plain)
            }

        case .deckAction(let rawDeck, let rawAction, let rawArgs):
            let deck = data.interpolate(rawDeck)
            let action = data.interpolate(rawAction)
            let resolvedArgs: [String: JSONValue]? = rawArgs.map { dict in
                var out: [String: JSONValue] = [:]
                for (k, v) in dict {
                    out[k] = data.interpolateJSON(v)
                }
                return out
            }
            Button(intent: DeckActionWidgetIntent(
                widgetId: widgetId,
                deck: deck,
                action: action,
                args: resolvedArgs,
                label: label
            )) {
                buttonLabel(label: label, symbol: symbol)
            }
            .buttonStyle(.plain)

        case .unknown:
            EmptyView()
        }
    }

    private func buttonLabel(label: String, symbol: String?) -> some View {
        HStack(spacing: 4) {
            if let symbol, !symbol.isEmpty {
                Image(systemName: symbol)
                    .font(.system(size: family == .systemSmall ? 10 : 11, weight: .semibold))
            }
            if !label.isEmpty {
                Text(label)
                    .font(.system(size: family == .systemSmall ? 11 : 12, weight: .semibold))
                    .lineLimit(1)
            }
        }
        .foregroundStyle(theme.isFullColor ? theme.accent : .primary)
        .widgetAccentable()
        .padding(.horizontal, family == .systemSmall ? 7 : 10)
        .padding(.vertical, family == .systemSmall ? 3.5 : 4.5)
        .background(
            Capsule(style: .continuous)
                .fill(theme.isFullColor ? theme.accent.opacity(theme.colorScheme == .dark ? 0.18 : 0.12) : theme.bgPill)
        )
        .overlay(
            Capsule(style: .continuous)
                .strokeBorder(theme.isFullColor ? theme.accent.opacity(0.32) : theme.border, lineWidth: 0.75)
        )
        .fixedSize(horizontal: true, vertical: false)
        .layoutPriority(1)
    }

    // MARK: Date

    @ViewBuilder
    private func renderDate(_ d: DateNodeData) -> some View {
        let raw = data.interpolate(d.date)
        if let parsed = WidgetDateParser.parseRFC3339(raw) {
            Text(parsed, style: swiftDateStyle(d.style))
                .font(.system(size: family == .systemSmall ? 10.5 : 11.5, weight: .semibold, design: .monospaced))
                .monospacedDigit()
                .foregroundStyle(theme.fgSecondary)
                .lineLimit(1)
        } else {
            Text(raw)
                .font(.system(size: family == .systemSmall ? 10.5 : 11.5, weight: .medium, design: .monospaced))
                .foregroundStyle(theme.fgSecondary)
                .lineLimit(1)
        }
    }

    private func swiftDateStyle(_ style: WidgetDateStyle) -> Text.DateStyle {
        switch style {
        case .relative: return .relative
        case .time: return .time
        case .date: return .date
        }
    }
}

// MARK: - Sparkline View

private struct SparklinePathView: View {
    let values: [Double]
    let theme: WidgetTheme

    var body: some View {
        GeometryReader { geo in
            let w = geo.size.width
            let h = geo.size.height
            let padY: CGFloat = 3
            let usableH = max(2, h - padY * 2)

            if values.isEmpty {
                Path { p in
                    p.move(to: CGPoint(x: 0, y: h / 2))
                    p.addLine(to: CGPoint(x: w, y: h / 2))
                }
                .stroke(theme.border, style: StrokeStyle(lineWidth: 1, dash: [3, 3]))
            } else {
                let minV = values.min() ?? 0
                let maxV = values.max() ?? 1
                let span = maxV - minV
                let points: [CGPoint] = values.enumerated().map { idx, val in
                    let x: CGFloat = values.count == 1 ? w : w * CGFloat(idx) / CGFloat(values.count - 1)
                    let norm: CGFloat = span > 1e-9 ? CGFloat((val - minV) / span) : 0.5
                    let y = padY + usableH * (1.0 - norm)
                    return CGPoint(x: x, y: y)
                }

                ZStack {
                    if theme.isFullColor && points.count > 1 {
                        Path { p in
                            p.move(to: CGPoint(x: points[0].x, y: h))
                            for pt in points { p.addLine(to: pt) }
                            p.addLine(to: CGPoint(x: points[points.count - 1].x, y: h))
                            p.closeSubpath()
                        }
                        .fill(
                            LinearGradient(
                                colors: [theme.accent.opacity(0.24), theme.accent.opacity(0.02)],
                                startPoint: .top,
                                endPoint: .bottom
                            )
                        )
                    }

                    Path { p in
                        if points.count == 1 {
                            p.move(to: CGPoint(x: 0, y: points[0].y))
                            p.addLine(to: points[0])
                        } else {
                            p.move(to: points[0])
                            for pt in points.dropFirst() {
                                p.addLine(to: pt)
                            }
                        }
                    }
                    .stroke(
                        theme.accent,
                        style: StrokeStyle(lineWidth: 1.75, lineCap: .round, lineJoin: .round)
                    )
                    .widgetAccentable()

                    if let last = points.last {
                        Circle()
                            .fill(theme.accent)
                            .frame(width: 4.5, height: 4.5)
                            .position(last)
                            .widgetAccentable()
                    }
                }
            }
        }
    }
}

// MARK: - Lock Screen Accessory Adapters

private struct NodeSummaryExtractor {
    var symbol: String?
    var metric: MetricNodeData?
    var gauge: GaugeNodeData?
    var date: DateNodeData?
    var texts: [String] = []

    static func extract(from node: WidgetNode, data: JSONValue, depth: Int = 0) -> NodeSummaryExtractor {
        var acc = NodeSummaryExtractor()
        walk(node, data: data, depth: depth, into: &acc)
        return acc
    }

    private static func walk(_ node: WidgetNode, data: JSONValue, depth: Int, into acc: inout NodeSummaryExtractor) {
        guard depth < WidgetConstants.maxRenderDepth else { return }
        switch node {
        case .stack(let s):
            for child in s.children { walk(child, data: data, depth: depth + 1, into: &acc) }
        case .symbol(let sym):
            if acc.symbol == nil {
                let s = data.interpolate(sym.name).trimmingCharacters(in: .whitespacesAndNewlines)
                if !s.isEmpty { acc.symbol = s }
            }
        case .metric(let m):
            if acc.metric == nil { acc.metric = m }
        case .gauge(let g):
            if acc.gauge == nil { acc.gauge = g }
        case .date(let d):
            if acc.date == nil { acc.date = d }
        case .text(let t):
            let s = data.interpolate(t.text).trimmingCharacters(in: .whitespacesAndNewlines)
            if !s.isEmpty { acc.texts.append(s) }
        case .list(let l):
            if let first = l.items.resolve(against: data).first {
                acc.texts.append(first.title)
            }
        case .button, .sparkline, .spacer, .divider, .unknown:
            break
        }
    }
}

/// Lock Screen `.accessoryInline`: single crisp line (SF Symbol + headline/metric/date).
private struct AccessoryInlineNodeView: View {
    let node: WidgetNode
    let data: JSONValue
    let fallbackName: String
    let isStale: Bool

    var body: some View {
        let summary = NodeSummaryExtractor.extract(from: node, data: data)
        let prefix = isStale ? "↻ " : ""
        let sym = summary.symbol ?? "circle.dotted"

        if let m = summary.metric {
            let lbl = data.interpolate(m.label)
            let val = data.interpolate(m.value)
            let text = lbl.isEmpty ? "\(prefix)\(val)" : "\(prefix)\(lbl) \(val)"
            Label(text, systemImage: sym)
        } else if let d = summary.date, let parsed = WidgetDateParser.parseRFC3339(data.interpolate(d.date)) {
            let headline = summary.texts.dropFirst().first ?? summary.texts.first ?? fallbackName
            HStack(spacing: 4) {
                Image(systemName: sym)
                Text("\(prefix)\(headline) · ") + Text(parsed, style: d.style == .time ? .time : (d.style == .date ? .date : .relative))
            }
        } else if let text = summary.texts.dropFirst().first ?? summary.texts.first {
            Label("\(prefix)\(text)", systemImage: sym)
        } else {
            Label("\(prefix)\(fallbackName)", systemImage: sym)
        }
    }
}

/// Lock Screen `.accessoryCircular`: native circular gauge, hero metric, or compact icon+countdown.
private struct AccessoryCircularNodeView: View {
    let node: WidgetNode
    let data: JSONValue
    let fallbackName: String
    let isStale: Bool
    let theme: WidgetTheme

    var body: some View {
        let summary = NodeSummaryExtractor.extract(from: node, data: data)
        ZStack {
            if let g = summary.gauge {
                let rawVal = g.value.resolve(against: data) ?? 0
                let minVal = g.min?.resolve(against: data) ?? 0
                let maxValRaw = g.max?.resolve(against: data) ?? (rawVal > 1.0 ? 100.0 : 1.0)
                let maxVal = maxValRaw > minVal ? maxValRaw : minVal + 1.0
                let clamped = min(max(rawVal, minVal), maxVal)
                let pct = Int(((clamped - minVal) / (maxVal - minVal) * 100).rounded())
                Gauge(value: clamped, in: minVal...maxVal) {
                    Image(systemName: summary.symbol ?? "gauge.medium")
                } currentValueLabel: {
                    if let m = summary.metric {
                        Text(data.interpolate(m.value))
                            .font(.system(size: 13, weight: .bold, design: .rounded))
                            .minimumScaleFactor(0.55)
                            .lineLimit(1)
                    } else {
                        Text("\(pct)%")
                            .font(.system(size: 13, weight: .bold, design: .rounded))
                    }
                }
                .gaugeStyle(.accessoryCircular)
                .widgetAccentable()
            } else {
                AccessoryWidgetBackground()
                VStack(spacing: 1) {
                    if let m = summary.metric {
                        let lbl = data.interpolate(m.label)
                        if !lbl.isEmpty {
                            Text(lbl)
                                .font(.system(size: 8.5, weight: .semibold))
                                .foregroundStyle(.secondary)
                                .lineLimit(1)
                        }
                        Text(data.interpolate(m.value))
                            .font(.system(size: 17, weight: .bold, design: .rounded))
                            .monospacedDigit()
                            .minimumScaleFactor(0.55)
                            .lineLimit(1)
                            .widgetAccentable()
                    } else if let d = summary.date, let parsed = WidgetDateParser.parseRFC3339(data.interpolate(d.date)) {
                        Image(systemName: summary.symbol ?? "clock")
                            .font(.system(size: 11, weight: .semibold))
                        Text(parsed, style: d.style == .date ? .date : .time)
                            .font(.system(size: 11, weight: .bold, design: .monospaced))
                            .minimumScaleFactor(0.65)
                            .lineLimit(1)
                            .widgetAccentable()
                    } else {
                        Image(systemName: summary.symbol ?? "sparkles")
                            .font(.system(size: 16, weight: .semibold))
                            .widgetAccentable()
                        Text(summary.texts.first ?? fallbackName)
                            .font(.system(size: 9, weight: .semibold))
                            .lineLimit(1)
                    }
                }
                .padding(4)
            }
        }
        .opacity(isStale ? 0.78 : 1.0)
    }
}

/// Lock Screen `.accessoryRectangular`: tight multi-line summary adapted for Lock Screen vibrancy.
private struct AccessoryRectangularNodeView: View {
    let node: WidgetNode
    let data: JSONValue
    let widgetId: String
    let isStale: Bool
    let ageLabel: String
    let theme: WidgetTheme

    var body: some View {
        let summary = NodeSummaryExtractor.extract(from: node, data: data)
        VStack(alignment: .leading, spacing: 2) {
            HStack(spacing: 4) {
                if let sym = summary.symbol {
                    Image(systemName: sym)
                        .font(.system(size: 10, weight: .bold))
                        .widgetAccentable()
                }
                Text(summary.texts.first ?? "theuth")
                    .font(.system(size: 10.5, weight: .bold))
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
                Spacer(minLength: 2)
                if isStale {
                    Image(systemName: "clock.arrow.circlepath")
                        .font(.system(size: 9))
                        .foregroundStyle(.secondary)
                } else if let d = summary.date, let parsed = WidgetDateParser.parseRFC3339(data.interpolate(d.date)) {
                    Text(parsed, style: d.style == .time ? .time : (d.style == .date ? .date : .relative))
                        .font(.system(size: 10, weight: .semibold, design: .monospaced))
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                }
            }

            if let m = summary.metric {
                HStack(alignment: .firstTextBaseline, spacing: 5) {
                    Text(data.interpolate(m.value))
                        .font(.system(size: 18, weight: .bold, design: .rounded))
                        .monospacedDigit()
                        .widgetAccentable()
                        .lineLimit(1)
                    if let delta = m.delta {
                        Text(data.interpolate(delta))
                            .font(.system(size: 10.5, weight: .medium))
                            .foregroundStyle(.secondary)
                            .lineLimit(1)
                    }
                }
                if let g = summary.gauge {
                    WidgetNodeView(
                        node: .gauge(g),
                        data: data,
                        widgetId: widgetId,
                        family: .accessoryRectangular,
                        theme: theme,
                        depth: 0
                    )
                }
            } else if let headline = summary.texts.dropFirst().first {
                Text(headline)
                    .font(.system(size: 12.5, weight: .semibold))
                    .lineLimit(2)
            }
            if isStale && !ageLabel.isEmpty {
                Text("Stale · \(ageLabel)")
                    .font(.system(size: 9, weight: .medium))
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .leading)
        .opacity(isStale ? 0.8 : 1.0)
    }
}
