import AppKit
import SwiftUI

/// A segmented picker whose segments can be individually disabled (SwiftUI's `Picker(.segmented)` ignores
/// `.disabled` on a segment). Used where a choice depends on another setting (Settings › Rail: Top and Dot need
/// Separate pills). A disabled segment is greyed and cannot be picked; `selection` is what is shown as chosen.
struct SegmentedChoice<Value: Hashable>: NSViewRepresentable {
    struct Option {
        let value: Value
        let title: String
        var enabled = true
    }

    let label: String
    let options: [Option]
    let selection: Value
    let onSelect: (Value) -> Void

    func makeCoordinator() -> Coordinator { Coordinator() }

    func makeNSView(context: Context) -> NSSegmentedControl {
        let control = NSSegmentedControl(labels: options.map(\.title), trackingMode: .selectOne,
                                         target: context.coordinator, action: #selector(Coordinator.picked(_:)))
        control.setContentHuggingPriority(.required, for: .horizontal)
        return control
    }

    func updateNSView(_ control: NSSegmentedControl, context: Context) {
        context.coordinator.options = options
        context.coordinator.onSelect = onSelect
        control.setAccessibilityLabel(label)
        for (i, option) in options.enumerated() {
            control.setLabel(option.title, forSegment: i)
            control.setEnabled(option.enabled, forSegment: i)
        }
        control.selectedSegment = options.firstIndex { $0.value == selection } ?? -1
    }

    @MainActor final class Coordinator: NSObject {
        var options: [Option] = []
        var onSelect: (Value) -> Void = { _ in }

        @objc func picked(_ sender: NSSegmentedControl) {
            guard options.indices.contains(sender.selectedSegment), options[sender.selectedSegment].enabled else { return }
            onSelect(options[sender.selectedSegment].value)
        }
    }
}
