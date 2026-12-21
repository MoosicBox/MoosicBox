// swift-tools-version:5.9

import PackageDescription

// HyperChad's UIKit toolkit: an app's routes, layout and actions run in Rust
// (`hyperchad_renderer_ios`); these views mirror the result with UIKit.
let package = Package(
    name: "HyperChadUIKit",
    platforms: [.iOS(.v16), .macOS(.v13)],
    products: [
        .library(name: "HyperChadUIKit", targets: ["HyperChadUIKit"]),
        .library(name: "HyperChadSwiftUI", targets: ["HyperChadSwiftUI"]),
        .library(name: "HyperChadProtocol", targets: ["HyperChadProtocol"]),
    ],
    targets: [
        // `hyperchad.h`; the functions come from the app's Rust static library.
        .target(name: "CHyperChad"),
        // The native protocol: Foundation only, so it is tested on macOS.
        .target(name: "HyperChadProtocol"),
        .target(name: "HyperChadUIKit", dependencies: ["CHyperChad", "HyperChadProtocol"]),
        // The SwiftUI toolkit, on the UIKit toolkit's session and text layout.
        .target(name: "HyperChadSwiftUI", dependencies: ["HyperChadUIKit", "HyperChadProtocol"]),
        .testTarget(
            name: "HyperChadProtocolTests",
            dependencies: ["HyperChadProtocol"]
        ),
    ]
)
