// swift-tools-version: 6.0
import PackageDescription

// Bibliothèque statique Rust produite par `cargo build --release -p fv-ffi`.
let rustLibDir = "\(Context.packageDirectory)/../target/release"

let package = Package(
    name: "Ferrovisor",
    platforms: [.macOS(.v15)],
    products: [
        .executable(name: "Ferrovisor", targets: ["Ferrovisor"])
    ],
    targets: [
        // Cible C : en-tête et modulemap générés par UniFFI (non versionnés).
        .target(name: "FerrovisorFFI", path: "Sources/FerrovisorFFI"),
        .target(
            name: "FerrovisorKit",
            dependencies: ["FerrovisorFFI"],
            path: "Sources/FerrovisorKit",
            linkerSettings: [
                .unsafeFlags(["-L", rustLibDir]),
                .linkedLibrary("fv_ffi"),
                .linkedFramework("SystemConfiguration"),
                .linkedFramework("Security"),
            ]
        ),
        .testTarget(
            name: "FerrovisorKitTests",
            dependencies: ["FerrovisorKit"],
            path: "Tests/FerrovisorKitTests"
        ),
        .executableTarget(
            name: "Ferrovisor",
            dependencies: ["FerrovisorKit"],
            path: "Sources/Ferrovisor"
        ),
    ]
)
