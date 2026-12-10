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
            dependencies: ["FerrovisorFFI", "ProxyKit"],
            path: "Sources/FerrovisorKit",
            linkerSettings: [
                .unsafeFlags(["-L", rustLibDir]),
                .linkedLibrary("fv_ffi"),
                .linkedFramework("SystemConfiguration"),
                .linkedFramework("Security"),
            ]
        ),
        // Phase 6b : tout ce que l'app et les relais du Dock partagent (messages, socket Unix,
        // génération des bundles). Swift pur, sans la bibliothèque Rust.
        .target(name: "ProxyKit", path: "Sources/ProxyKit"),
        .testTarget(
            name: "FerrovisorKitTests",
            dependencies: ["FerrovisorKit"],
            path: "Tests/FerrovisorKitTests"
        ),
        .testTarget(
            name: "ProxyKitTests",
            dependencies: ["ProxyKit"],
            path: "Tests/ProxyKitTests"
        ),
        .executableTarget(
            name: "Ferrovisor",
            dependencies: ["FerrovisorKit", "ProxyKit"],
            path: "Sources/Ferrovisor"
        ),
        // Relais du Dock (un bundle par application Windows, voir ProxyKit/ProxyBundle.swift) :
        // exécutable commun copié dans chaque bundle ; embarqué dans Ferrovisor.app/Contents/Helpers.
        .executableTarget(
            name: "FerrovisorAppProxy",
            dependencies: ["ProxyKit"],
            path: "Sources/FerrovisorAppProxy"
        ),
    ]
)
