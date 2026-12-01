// swift-tools-version:6.0
import PackageDescription
import Foundation

// libpj_photos_ffi.a is produced by scripts/build-ffi.sh (`mise run ffi`).
let libDir = Context.packageDirectory + "/lib"

let package = Package(
    name: "PjPhotos",
    platforms: [.macOS(.v14)],
    targets: [
        // C module for the UniFFI-generated header; links the Rust core.
        .target(
            name: "pj_photos_ffiFFI",
            path: "Sources/pj_photos_ffiFFI",
            linkerSettings: [
                .unsafeFlags(["-L", libDir]),
                .linkedLibrary("pj_photos_ffi"),
                .linkedFramework("CoreFoundation"),
                .linkedFramework("Security"),
                .linkedFramework("SystemConfiguration"),
            ]
        ),
        // Generated Swift bindings (pj_photos_ffi.swift).
        .target(
            name: "PjPhotosCore",
            dependencies: ["pj_photos_ffiFFI"],
            path: "Sources/PjPhotosCore"
        ),
        .executableTarget(
            name: "PjPhotos",
            dependencies: ["PjPhotosCore"],
            path: "Sources/PjPhotos"
        ),
    ],
    swiftLanguageModes: [.v6]
)
