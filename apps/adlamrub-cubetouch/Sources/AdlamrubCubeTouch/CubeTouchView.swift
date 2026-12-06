import Foundation
import QPID
import SwiftUI

public struct CubeTouchView: View {
    @State private var options: [Device] = []
    @State private var operation: Task<Void, Never>?
    @State private var status = ""

    public init() {}

    public var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 14) {
                Text("CubeTouch").font(.title)
                Button("Find devices", action: scan).disabled(operation != nil)
                if !status.isEmpty { Text(status).foregroundStyle(.secondary) }
                ForEach(options) { device in
                    Text(device.label)
                }
            }
            .padding(24)
            .frame(maxWidth: 560)
        }
        .onDisappear {
            operation?.cancel()
            options = []
        }
    }

    private func scan() {
        options = []
        // Directory discovery is BLE-only. A reserved hostname prevents accidental registration.
        guard let url = URL(string: "https://ble-discovery.invalid"),
              let settings = try? QPIDConfiguration(backendBaseURL: url)
        else { return }
        let client = QPID(configuration: settings)
        status = "Finding nearby CubeTouch devices…"
        operation = Task { @MainActor in
            defer { operation = nil }
            do {
                let knots = try await client.nearbyKnots(timeout: 4)
                try Task.checkCancellation()
                options = knots.flatMap { knot in
                    knot.doors.filter { $0.deviceKind == .cubeTouch }.map { Device(knot: knot, door: $0) }
                }
                status = options.isEmpty ? "No nearby CubeTouch devices found." : "Nearby devices reported by KNOT"
            } catch {
                if !Task.isCancelled { status = "Discovery failed. Check Bluetooth and KNOT availability." }
            }
        }
    }

}

private struct Device: Identifiable {
    let knot: NearbyKnot
    let door: NearbyDoor

    var id: String { "\(knot.id):\(door.id)" }
    var label: String {
        let names = [door.roomName, door.doorName, door.deviceName].map { value in
            String(value.filter { $0.unicodeScalars.allSatisfy { !CharacterSet.controlCharacters.contains($0) } }.prefix(60))
        }
        return "\(names.joined(separator: " / ")) · KNOT \(knot.id.uuidString.suffix(8)) · slot \(door.slot)"
    }
}
