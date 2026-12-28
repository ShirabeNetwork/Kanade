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
                url: "https://github.com/ShirabeNetwork/Kanade/releases/download/v0.4.0-beta/CKanade.xcframework.zip",
                checksum: "0000000000000000000000000000000000000000000000000000000000000000"
            ),
            .binaryTarget(
                name: "Cronet",
                url: "https://github.com/ShirabeNetwork/Kanade-Cronet/releases/download/v154.0.8037.49-3/Cronet.xcframework.zip",
                checksum: "0000000000000000000000000000000000000000000000000000000000000000"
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
