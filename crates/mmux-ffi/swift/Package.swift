// swift-tools-version:5.9
// MmuxCore Swift package: C ABI (MmuxCore.xcframework, module MmuxCoreFFI) + typed Swift wrapper.
// Generated into app/Frameworks by scripts/build-xcframework.sh — edit crates/mmux-ffi/swift instead.
import PackageDescription

let package = Package(
    name: "MmuxCore",
    platforms: [.macOS(.v13)],
    products: [.library(name: "MmuxCore", targets: ["MmuxCore"])],
    targets: [
        .binaryTarget(name: "MmuxCoreFFI", path: "MmuxCore.xcframework"),
        .target(
            name: "MmuxCore",
            dependencies: ["MmuxCoreFFI"],
            path: "Sources/MmuxCore",
            linkerSettings: [.linkedLibrary("c++"), .linkedLibrary("iconv"), .linkedFramework("CoreFoundation"), .linkedFramework("Security")]
        ),
        .testTarget(name: "MmuxCoreTests", dependencies: ["MmuxCore"], path: "Tests/MmuxCoreTests"),
    ]
)
