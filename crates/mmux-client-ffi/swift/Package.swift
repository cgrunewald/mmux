// swift-tools-version:5.9
// MmuxClient: Swift bindings for crates/mmux-client (docs/mobile.md).
// `scripts/build-mobile.sh` generates Sources/MmuxClient/Generated/ and MmuxClientFFI.xcframework (both gitignored).
import PackageDescription

let package = Package(
    name: "MmuxClient",
    platforms: [.iOS(.v15), .macOS(.v12)],
    products: [.library(name: "MmuxClient", targets: ["MmuxClient"])],
    targets: [
        .binaryTarget(name: "MmuxClientFFI", path: "MmuxClientFFI.xcframework"),
        .target(
            name: "MmuxClient",
            dependencies: ["MmuxClientFFI"],
            path: "Sources/MmuxClient",
            linkerSettings: [.linkedFramework("Security"), .linkedFramework("SystemConfiguration")]
        ),
        .testTarget(name: "MmuxClientTests", dependencies: ["MmuxClient"], path: "Tests/MmuxClientTests"),
    ]
)
