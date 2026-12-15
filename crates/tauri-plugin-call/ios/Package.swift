// swift-tools-version:5.9
// CallKit system call + continuous voice-processing AVAudioEngine + FIFO Opus playback + NWPathMonitor.

import PackageDescription

let package = Package(
  name: "tauri-plugin-call",
  platforms: [
    .iOS(.v17)
  ],
  products: [
    .library(
      name: "tauri-plugin-call",
      type: .static,
      targets: ["tauri-plugin-call"]
    )
  ],
  dependencies: [
    .package(name: "Tauri", path: "../.tauri/tauri-api")
  ],
  targets: [
    .target(
      name: "tauri-plugin-call",
      dependencies: [
        .byName(name: "Tauri")
      ],
      path: "Sources",
      linkerSettings: [
        .linkedFramework("CallKit"),
        .linkedFramework("AVFAudio"),
        .linkedFramework("AudioToolbox"),
        .linkedFramework("Network"),
      ]
    )
  ]
)
