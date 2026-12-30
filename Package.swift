// swift-tools-version:5.9
// A kanade client for apps, see ffi/README.md. The libraries come from the
// releases of kanade and Kanade-Cronet.
import PackageDescription

let libraries: [Target] =
    if let directory = Context.environment["KANADE_XCFRAMEWORKS"] {
        // Built here, in a directory below this one.
        [
            .binaryTarget(name: "CKanade", path: "\(directory)/CKanade.xcframework"),
            .binaryTarget(name: "Cronet", path: "\(directory)/Cronet.xcframework"),
        ]
    } else {
        [
            .binaryTarget(
                name: "CKanade",
                url: "https://github.com/ShirabeNetwork/Kanade/releases/download/v0.4.2-beta/CKanade.xcframework.zip",
                checksum: "ee8d393e879f0f1dc9436c9ecf62bccb487160274838f26714195ed941bce404"
            ),
            .binaryTarget(
                name: "Cronet",
                url: "https://github.com/ShirabeNetwork/Kanade-Cronet/releases/download/v154.0.8037.49-3/Cronet.xcframework.zip",
                checksum: "16f6339261cdf3d4cf14d7c779cb49e477f2a2b5fb511f9fa9aa7811a57fd250"
            ),
        ]
    }

let package = Package(
    name: "Kanade",
    platforms: [.macOS(.v13), .iOS(.v15)],
    products: [
        .library(name: "Kanade", targets: ["Kanade"]),
    ],
    targets: libraries + [
        .target(
            name: "Kanade",
            // Nothing in it uses Cronet, but it loads it.
            dependencies: ["CKanade", "Cronet"],
            path: "ffi/objc",
            sources: ["Kanade.m"],
            publicHeadersPath: "include"
        ),
        .executableTarget(name: "kanade-example", dependencies: ["Kanade"], path: "ffi/objc/example"),
        .testTarget(name: "KanadeTests", dependencies: ["Kanade"], path: "ffi/objc/tests"),
    ]
)
