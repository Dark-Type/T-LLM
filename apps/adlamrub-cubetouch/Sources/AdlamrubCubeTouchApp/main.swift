import AdlamrubCubeTouch
import SwiftUI

@main
struct AdlamrubCubeTouchApp: App {
    var body: some Scene {
        WindowGroup("Adlamrub CubeTouch") {
            CubeTouchView()
                #if os(macOS)
                .frame(minWidth: 480, minHeight: 340)
                #endif
        }
    }
}
