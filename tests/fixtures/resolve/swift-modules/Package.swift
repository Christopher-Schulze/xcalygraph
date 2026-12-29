// swift-tools-version:5.9
import PackageDescription

let package = Package(
    name: "shop",
    targets: [
        .target(name: "Rows"),
        .target(name: "Tool", dependencies: ["Rows"]),
        .target(name: "Other"),
    ]
)
