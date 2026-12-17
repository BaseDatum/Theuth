import SwiftUI
import UIKit

/// Entry point (`NSExtensionPrincipalClass`) for the iOS/iPadOS "Send to theuth" Share Extension.
@objc(ShareViewController)
final class ShareViewController: UIViewController {
    private let viewModel: ShareSheetViewModel
    private let store: Result<ShareQueueStore, ShareQueueError>
    private var loadedContent: LoadedShareContent?

    override init(nibName nibNameOrNil: String?, bundle nibBundleOrNil: Bundle?) {
        let store: Result<ShareQueueStore, ShareQueueError>
        do {
            store = .success(try ShareQueueStore.appGroupStore())
        } catch {
            store = .failure(error)
        }
        self.store = store
        if case .success(let opened) = store {
            let loaded = opened.loadTargets()
            self.viewModel = ShareSheetViewModel(
                targets: loaded.targets,
                selectedTargetId: loaded.defaultTargetId,
                engineName: loaded.engineName
            )
        } else {
            self.viewModel = ShareSheetViewModel()
        }
        super.init(nibName: nibNameOrNil, bundle: nibBundleOrNil)
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("ShareViewController is instantiated directly via NSExtensionPrincipalClass")
    }

    override func viewDidLoad() {
        super.viewDidLoad()

        preferredContentSize = CGSize(width: 420, height: 340)

        let rootView = ShareSheetView(
            model: viewModel,
            onCancel: { [weak self] in self?.handleCancel() },
            onSend: { [weak self] in self?.handleSend() }
        )
        let hosting = UIHostingController(rootView: rootView)
        addChild(hosting)
        hosting.view.translatesAutoresizingMaskIntoConstraints = false
        hosting.view.backgroundColor = .clear
        view.addSubview(hosting.view)
        NSLayoutConstraint.activate([
            hosting.view.topAnchor.constraint(equalTo: view.topAnchor),
            hosting.view.bottomAnchor.constraint(equalTo: view.bottomAnchor),
            hosting.view.leadingAnchor.constraint(equalTo: view.leadingAnchor),
            hosting.view.trailingAnchor.constraint(equalTo: view.trailingAnchor),
        ])
        hosting.didMove(toParent: self)

        if let sheet = presentationController as? UISheetPresentationController {
            sheet.detents = [
                .custom(identifier: .init("compact")) { _ in 340 },
                .medium(),
            ]
            sheet.prefersGrabberVisible = true
            sheet.preferredCornerRadius = 20
        }

        loadAttachments()
    }

    private func loadAttachments() {
        let items = (extensionContext?.inputItems as? [NSExtensionItem]) ?? []
        Task { @MainActor [weak self] in
            guard let self else { return }
            let content = await ShareAttachmentLoader.load(from: items)
            self.loadedContent = content
            self.viewModel.applyLoadedContent(content)
        }
    }

    private func handleCancel() {
        loadedContent?.cleanupStaging()
        loadedContent = nil
        let err = NSError(
            domain: NSCocoaErrorDomain,
            code: NSUserCancelledError,
            userInfo: [NSLocalizedDescriptionKey: "Cancelled by user"]
        )
        extensionContext?.cancelRequest(withError: err)
    }

    private func handleSend() {
        guard viewModel.canSend else { return }
        let store: ShareQueueStore
        switch self.store {
        case .success(let opened):
            store = opened
        case .failure(let err):
            let msg = err.localizedDescription
            viewModel.errorMessage = msg
            viewModel.phase = .failed(msg)
            return
        }

        viewModel.errorMessage = nil
        viewModel.phase = .sending

        let note = viewModel.note
        let target = viewModel.selectedTarget
        let urls = viewModel.urls
        let texts = viewModel.texts
        let files = viewModel.files

        Task.detached(priority: .userInitiated) { [weak self] in
            do {
                _ = try store.enqueue(
                    note: note,
                    target: target,
                    urls: urls,
                    texts: texts,
                    stagedFiles: files
                )
                ShareQueueStore.postDarwinNotification()

                await MainActor.run {
                    guard let self else { return }
                    self.loadedContent?.cleanupStaging()
                    self.loadedContent = nil
                    let haptic = UINotificationFeedbackGenerator()
                    haptic.notificationOccurred(.success)
                    self.viewModel.phase = .sent
                    DispatchQueue.main.asyncAfter(deadline: .now() + 0.35) { [weak self] in
                        self?.extensionContext?.completeRequest(returningItems: nil, completionHandler: nil)
                    }
                }
            } catch {
                await MainActor.run {
                    guard let self else { return }
                    let msg = error.localizedDescription
                    self.viewModel.errorMessage = msg
                    self.viewModel.phase = .failed(msg)
                }
            }
        }
    }
}
