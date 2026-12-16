// swift-tools-version: 6.2
// 247: Thin Swift shim over Apple's on-device SpeechAnalyzer / SpeechTranscriber,
// using FluidAudio (`traits: []`) for audio decoding, resampling, and streaming chunk buffering.

import PackageDescription

let package = Package(
    name: "VoiceAppleShim",
    platforms: [
        .macOS(.v14),
        .iOS(.v17),
    ],
    products: [
        .library(
            name: "VoiceAppleShim",
            type: .static,
            targets: ["VoiceAppleShim"]
        ),
    ],
    dependencies: [
        // Opt out of NemoTextProcessing (prebuilt Rust staticlib, FluidAudio #880/#888),
        // TTS, and Diarizer; keep AudioConverter and AudioStream.
        .package(
            url: "https://github.com/FluidInference/FluidAudio.git",
            from: "0.18.7",
            traits: []
        ),
    ],
    targets: [
        .target(
            name: "VoiceAppleShim",
            dependencies: [
                .product(name: "FluidAudio", package: "FluidAudio"),
            ],
            path: "Sources/VoiceAppleShim",
            linkerSettings: [
                .linkedFramework("Speech"),
                .linkedFramework("AVFoundation"),
                .linkedFramework("CoreMedia"),
                .linkedFramework("Accelerate"),
                .linkedFramework("CoreML"),
            ]
        ),
        .testTarget(
            name: "VoiceAppleShimTests",
            dependencies: ["VoiceAppleShim"],
            path: "Tests/VoiceAppleShimTests",
            resources: [
                // Keep .process: .copy of a Resources-named directory breaks Apple code signing on iOS.
                .process("Resources"),
            ]
        ),
    ]
)
