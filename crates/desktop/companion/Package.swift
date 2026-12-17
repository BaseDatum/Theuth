// swift-tools-version: 6.0
// Spike SA: `.macOS(.v15)` needs PackageDescription 6.0; Swift 5 language mode keeps the AppKit
// top-level code free of strict-concurrency annotations.
import PackageDescription

let swift5: [SwiftSetting] = [.swiftLanguageMode(.v5)]

let package = Package(
    name: "TheuthCompanion",
    platforms: [.macOS(.v15)],
    products: [
        .library(name: "TheuthKit", targets: ["TheuthKit"]),
        .library(name: "CompanionCore", targets: ["CompanionCore"]),
        .executable(name: "Companion", targets: ["Companion"]),
    ],
    dependencies: [
        // 2.x+ tags carry `#Preview` blocks: like SwiftStreamingMarkdown below, the package builds only with Xcode's
        // toolchain (`scripts/bundle-companion.sh` uses xcodebuild). 3.x renamed `Name(_:default:)` to `Name(_:initial:)`.
        .package(url: "https://github.com/sindresorhus/KeyboardShortcuts", exact: "3.1.0"),
        // 189 D4: the answer card's markdown. Its `#Preview` blocks and asset catalogs need Xcode's toolchain
        // (`scripts/bundle-companion.sh` refuses without it); the Companion executable only — TheuthKit and CompanionCore stay free of it.
        // Pinned by commit (main 95bb755 = tag v0.7.0 + a test-dependency bump and CI action pins): SwiftPM refuses a
        // version requirement because the package itself pins highlightswift and iosMath by revision ("depends on an
        // unstable-version package").
        .package(url: "https://github.com/microsoft/SwiftStreamingMarkdown", revision: "95bb755a9b23a1aea8682b9ebc912cb72b176c95"),
    ],
    targets: [
        .target(name: "TheuthKit", swiftSettings: swift5),
        .target(name: "CompanionCore", dependencies: ["TheuthKit"], swiftSettings: swift5),
        .executableTarget(
            name: "Companion",
            dependencies: [
                "TheuthKit",
                "CompanionCore",
                .product(name: "KeyboardShortcuts", package: "KeyboardShortcuts"),
                .product(name: "SwiftStreamingMarkdown", package: "SwiftStreamingMarkdown"),
            ],
            swiftSettings: swift5
        ),
        .testTarget(
            name: "TheuthKitTests",
            dependencies: ["TheuthKit"],
            resources: [.copy("Fixtures")],
            swiftSettings: swift5
        ),
        .testTarget(name: "CompanionCoreTests", dependencies: ["CompanionCore"], swiftSettings: swift5),
        // 158 W2: the EventKit mapping lives in the executable; SwiftPM links it for tests (`@testable import Companion`).
        .testTarget(name: "CompanionTests", dependencies: ["Companion"], swiftSettings: swift5),
    ]
)
