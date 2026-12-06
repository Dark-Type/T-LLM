// swift-tools-version: 6.0
import Foundation
import PackageDescription

let sdkPath = ProcessInfo.processInfo.environment["BURMALDA_QPID_SWIFT_SDK"] ?? "../Q-PID"

let package = Package(
    name: "AdlamrubCubeTouch",
    platforms: [.macOS(.v14), .iOS(.v17)],
    products: [
        .library(name: "AdlamrubCubeTouch", targets: ["AdlamrubCubeTouch"]),
        .executable(name: "AdlamrubCubeTouchApp", targets: ["AdlamrubCubeTouchApp"]),
    ],
    dependencies: [.package(name: "QPID", path: sdkPath)],
    targets: [
        .target(name: "AdlamrubCubeTouch", dependencies: [.product(name: "QPID", package: "QPID")]),
        .executableTarget(name: "AdlamrubCubeTouchApp", dependencies: ["AdlamrubCubeTouch"]),
    ]
)
