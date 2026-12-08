// swift-tools-version: 5.9
import PackageDescription

let package = Package(
    name: "SchoolviewSparkleBridge",
    platforms: [.macOS(.v12)],
    products: [
        .library(name: "SchoolviewSparkleBridge", type: .dynamic, targets: ["SchoolviewSparkleBridge"])
    ],
    dependencies: [
        .package(url: "https://github.com/sparkle-project/Sparkle", from: "2.10.1")
    ],
    targets: [
        .target(
            name: "SchoolviewSparkleBridge",
            dependencies: [.product(name: "Sparkle", package: "Sparkle")]
        )
    ]
)
