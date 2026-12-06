import CoreBluetooth
import Foundation

private enum Outcome: Int32 {
    case acknowledged = 0
    case bluetoothUnavailable = 10
    case deviceNotFound = 11
    case connectionFailed = 12
    case authenticationUnconfirmed = 13
    case pressUnconfirmed = 14
    case ambiguousDevice = 15
    case statusUnavailable = 16
    case pushModeRequired = 17
    case invalidCredentials = 64
}

private enum Operation {
    case probe, status
    case action(DeviceAction, registration: UUID?)
    case enroll(name: String, replace: UUID?)
}

private enum Profile {
    case cubetouch(mode: Int, push: Int)
    case lock

    init?(_ credentials: Credentials) {
        switch (credentials.category, credentials.productId) {
        case ("kg", "riecov42"): self = .cubetouch(mode: 101, push: 108)
        case ("szjqr", "3yqdo5yt"), ("szjqr", "xhf790if"): self = .cubetouch(mode: 2, push: 1)
        case ("jtmspro", _): self = .lock
        default: return nil
        }
    }

    var kind: DeviceKind {
        switch self {
        case .cubetouch: return .cubetouch
        case .lock: return .lock
        }
    }
}

private final class Press: NSObject, CBCentralManagerDelegate, CBPeripheralDelegate {
    private let credentials: Credentials
    private let operation: Operation
    private let profile: Profile
    private let loginKey: Data
    private let service = CBUUID(string: "1910")
    private let advertisementService = CBUUID(string: "FD50")
    private let writeUUID = CBUUID(string: "2B11")
    private let notifyUUID = CBUUID(string: "2B10")
    private let response = TuyaBLEPacketParser.AssemblyState()
    private var sequence = UInt32.random(in: 1...0x7fff_fff0)
    private var pendingSequence: UInt32 = 0
    private var expected: TuyaBLECode = .senderDeviceInfo
    private var central: CBCentralManager!
    private var candidate: CBPeripheral?
    private var candidates: [UUID: (peripheral: CBPeripheral, priority: Int)] = [:]
    private var sessionKey: Data?
    private var writer: CBCharacteristic?
    private var frames: [Data] = []
    private var notifications = 0
    private var scanning = false
    private var pressDispatched = false
    private var acknowledged = false
    private var mode: Int?
    private var pushState: Bool?
    private var on: Bool?
    private var reportedLocked: Bool?
    private var before: Bool?
    private var requested: Bool?
    private var reportedAfterPress: Bool?
    private var sawRequestedState = false
    private var failure: Outcome = .bluetoothUnavailable

    init(_ credentials: Credentials, operation: Operation, profile: Profile) {
        self.credentials = credentials
        self.operation = operation
        self.profile = profile
        loginKey = TuyaBLECrypto.deriveLoginKey(from: credentials.localKey)
        super.init()
        central = CBCentralManager(delegate: self, queue: nil, options: [CBCentralManagerOptionShowPowerAlertKey: false])
        DispatchQueue.main.asyncAfter(deadline: .now() + 22) { self.endConnection() }
    }

    private func finish(_ outcome: Outcome) {
        central.stopScan()
        if let candidate { central.cancelPeripheralConnection(candidate) }
        exit(outcome.rawValue)
    }

    private func endConnection() {
        if acknowledged { reportAndFinish() }
        else { finish(failure) }
    }

    func centralManagerDidUpdateState(_ central: CBCentralManager) {
        switch central.state {
        case .poweredOn:
            guard !scanning else { return }
            scanning = true
            failure = .deviceNotFound
            if let id = credentials.peripheralId,
               let known = central.retrievePeripherals(withIdentifiers: [id]).first {
                connect(to: known)
                return
            }
            central.scanForPeripherals(withServices: nil, options: [CBCentralManagerScanOptionAllowDuplicatesKey: true])
            DispatchQueue.main.asyncAfter(deadline: .now() + 11) { self.selectCandidate() }
        case .unknown, .resetting: break
        default: finish(pressDispatched ? .pressUnconfirmed : .bluetoothUnavailable)
        }
    }

    func centralManager(_ central: CBCentralManager, didDiscover peripheral: CBPeripheral,
                        advertisementData: [String: Any], rssi RSSI: NSNumber) {
        guard advertisementData[CBAdvertisementDataIsConnectable] as? Bool != false else { return }
        if let id = credentials.peripheralId {
            if peripheral.identifier == id, candidate == nil { connect(to: peripheral) }
            return
        }
        let manufacturer = advertisementData[CBAdvertisementDataManufacturerDataKey] as? Data
        let services = advertisementData[CBAdvertisementDataServiceUUIDsKey] as? [CBUUID] ?? []
        let serviceData = advertisementData[CBAdvertisementDataServiceDataKey] as? [CBUUID: Data] ?? [:]
        let payloads = (manufacturer.map { [$0] } ?? []) + Array(serviceData.values)
        let vendor = manufacturer?.prefix(2) == Data([0xd0, 0x07]) || services.contains(service)
            || services.contains(advertisementService) || serviceData[service] != nil || serviceData[advertisementService] != nil
        let mac = credentials.macBytes
        let macMatch = payloads.contains { $0.range(of: Data(mac)) != nil || $0.range(of: Data(mac.reversed())) != nil }
        let productMatch = payloads.contains { $0.range(of: Data(credentials.productId.utf8)) != nil }
        let name = advertisementData[CBAdvertisementDataLocalNameKey] as? String ?? peripheral.name ?? ""
        let named = name.caseInsensitiveCompare(credentials.deviceName) == .orderedSame
        let priority = macMatch ? 3 : (productMatch || named) ? 2 : vendor ? 1 : 0
        if priority > (candidates[peripheral.identifier]?.priority ?? 0) {
            candidates[peripheral.identifier] = (peripheral, priority)
        }
    }

    private func selectCandidate() {
        guard candidate == nil else { return }
        central.stopScan()
        guard let priority = candidates.values.map(\.priority).max() else { finish(.deviceNotFound); return }
        let matches = candidates.values.filter { $0.priority == priority }
        guard matches.count == 1, let match = matches.first else { finish(.ambiguousDevice); return }
        connect(to: match.peripheral)
    }

    private func connect(to peripheral: CBPeripheral) {
        central.stopScan()
        candidate = peripheral
        peripheral.delegate = self
        failure = .connectionFailed
        central.connect(peripheral)
    }

    func centralManager(_ central: CBCentralManager, didConnect peripheral: CBPeripheral) {
        peripheral.discoverServices([service])
    }

    func centralManager(_ central: CBCentralManager, didFailToConnect peripheral: CBPeripheral, error: Error?) {
        finish(failure)
    }

    func centralManager(_ central: CBCentralManager, didDisconnectPeripheral peripheral: CBPeripheral, error: Error?) {
        endConnection()
    }

    func peripheral(_ peripheral: CBPeripheral, didDiscoverServices error: Error?) {
        guard error == nil, let match = peripheral.services?.first(where: { $0.uuid == service })
        else { finish(.connectionFailed); return }
        peripheral.discoverCharacteristics([writeUUID, notifyUUID], for: match)
    }

    func peripheral(_ peripheral: CBPeripheral, didDiscoverCharacteristicsFor service: CBService, error: Error?) {
        guard error == nil, let list = service.characteristics,
              let write = list.first(where: { $0.uuid == writeUUID }),
              let notify = list.first(where: { $0.uuid == notifyUUID }),
              notify.properties.contains(.notify),
              write.properties.contains(.write) || write.properties.contains(.writeWithoutResponse)
        else { finish(.connectionFailed); return }
        writer = write
        peripheral.setNotifyValue(true, for: notify)
    }

    func peripheral(_ peripheral: CBPeripheral, didUpdateNotificationStateFor characteristic: CBCharacteristic, error: Error?) {
        guard error == nil, characteristic.uuid == notifyUUID, characteristic.isNotifying
        else { finish(.connectionFailed); return }
        failure = .authenticationUnconfirmed
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.5) {
            self.send(.senderDeviceInfo, Data(), key: self.loginKey, to: peripheral)
        }
    }

    private func send(_ code: TuyaBLECode, _ payload: Data, key: Data, to peripheral: CBPeripheral) {
        expected = code
        pendingSequence = enqueue(code, payload, responseTo: 0, key: key, to: peripheral)
    }

    @discardableResult
    private func enqueue(_ code: TuyaBLECode, _ payload: Data, responseTo: UInt32, key: Data, to peripheral: CBPeripheral) -> UInt32 {
        sequence += 1
        do {
            let idle = frames.isEmpty
            frames += try TuyaBLEPacketBuilder.buildPackets(seqNum: sequence, code: code, data: payload, responseTo: responseTo, key: key)
            if idle { writeNext(peripheral) }
        } catch { finish(failure) }
        return sequence
    }

    private func writeNext(_ peripheral: CBPeripheral) {
        guard let writer, !frames.isEmpty else { return }
        if writer.properties.contains(.writeWithoutResponse) {
            guard peripheral.canSendWriteWithoutResponse else { return }
            peripheral.writeValue(frames.removeFirst(), for: writer, type: .withoutResponse)
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.025) { self.writeNext(peripheral) }
        } else {
            peripheral.writeValue(frames.removeFirst(), for: writer, type: .withResponse)
        }
    }

    func peripheralIsReady(toSendWriteWithoutResponse peripheral: CBPeripheral) { writeNext(peripheral) }

    func peripheral(_ peripheral: CBPeripheral, didWriteValueFor characteristic: CBCharacteristic, error: Error?) {
        guard error == nil else { finish(failure); return }
        writeNext(peripheral)
    }

    func peripheral(_ peripheral: CBPeripheral, didUpdateValueFor characteristic: CBCharacteristic, error: Error?) {
        guard error == nil, characteristic.uuid == notifyUUID, let data = characteristic.value, (1...20).contains(data.count) else { return }
        notifications += 1
        guard notifications <= 128 else { finish(failure); return }
        do {
            let flag = expected == .senderDeviceInfo ? 4 : 5
            guard let payload = try response.processPacket(data), payload.first == UInt8(flag) else { return }
            let key = flag == 4 ? loginKey : sessionKey
            let packet = try TuyaBLEPacketParser.parsePayload(payload) { $0 == flag ? key : nil }
            if packet.responseTo == 0, let sessionKey {
                try observe(packet, key: sessionKey, from: peripheral)
            } else if packet.code == expected, packet.responseTo == pendingSequence {
                handle(packet, from: peripheral)
            }
        } catch { response.reset() }
    }

    private func handle(_ packet: TuyaBLEParsedPacket, from peripheral: CBPeripheral) {
        switch packet.code {
        case .senderDeviceInfo:
            guard packet.data.count >= 46, packet.data[2] == 3 else { finish(.authenticationUnconfirmed); return }
            if case .probe = operation {
                FileHandle.standardOutput.write(Data((peripheral.identifier.uuidString + "\n").utf8))
                finish(.acknowledged)
                return
            }
            let key = TuyaBLECrypto.deriveSessionKey(localKey: credentials.localKey, srand: Data(packet.data[6..<12]))
            sessionKey = key
            let payload = TuyaBLEPacketBuilder.buildPairingRequest(uuid: credentials.uuid, localKey: credentials.localKey, deviceId: credentials.deviceId)
            send(.senderPair, payload, key: key, to: peripheral)
        case .senderPair:
            guard let result = packet.data.first, result == 0 || result == 2, let sessionKey, !pressDispatched
            else { finish(.authenticationUnconfirmed); return }
            if case .enroll(let name, let replace) = operation {
                var bound = credentials
                bound.peripheralId = peripheral.identifier
                do {
                    let device = try DeviceVault().save(name: name, kind: profile.kind, credentials: bound, replace: replace)
                    try Fingerbot.printJSON(device)
                    finish(.acknowledged)
                } catch let error as VaultError {
                    exit(error.rawValue)
                } catch { exit(VaultError.unavailable.rawValue) }
                return
            }
            failure = .statusUnavailable
            send(.senderDeviceStatus, Data(), key: sessionKey, to: peripheral)
        case .senderDeviceStatus:
            guard packet.data.isEmpty || packet.data == Data([0]) else { finish(.statusUnavailable); return }
            DispatchQueue.main.asyncAfter(deadline: .now() + 2.5) { self.statusReady(from: peripheral) }
        case .senderDPS:
            guard packet.data.isEmpty || packet.data == Data([0]) else { finish(.pressUnconfirmed); return }
            acknowledged = true
            DispatchQueue.main.asyncAfter(deadline: .now() + 2.5) { self.reportAndFinish() }
        default: finish(failure)
        }
    }

    private func observe(_ packet: TuyaBLEParsedPacket, key: Data, from peripheral: CBPeripheral) throws {
        let start: Int
        var acknowledgement = Data()
        switch packet.code {
        case .receiveDP: start = 0
        case .receiveTimeDP:
            start = try TuyaBLEPacketParser.parseTimestamp(packet.data, startPos: 0).nextPos
        case .receiveSignDP, .receiveSignTimeDP:
            guard packet.data.count >= 3 else { return }
            acknowledgement = Data(packet.data.prefix(3)) + Data([0])
            start = packet.code == .receiveSignDP ? 3 : try TuyaBLEPacketParser.parseTimestamp(packet.data, startPos: 3).nextPos
        default: return
        }
        for point in try TuyaBLEPacketParser.parseDatapointsV3(packet.data, startPos: start) {
            switch profile {
            case .cubetouch(let modeId, let pushId):
                if point.id == modeId, case .enumValue(let value) = point.value { mode = value }
                if point.id == 1, case .bool(let value) = point.value { on = value }
                if point.id == pushId, case .bool(let value) = point.value {
                    pushState = value
                    if pressDispatched {
                        reportedAfterPress = value
                        sawRequestedState = sawRequestedState || requested == value
                    }
                }
            case .lock:
                if point.id == 47, case .bool(let unlocked) = point.value { reportedLocked = !unlocked }
            }
        }
        enqueue(packet.code, acknowledgement, responseTo: packet.seqNum, key: key, to: peripheral)
    }

    private func statusReady(from peripheral: CBPeripheral) {
        if case .status = operation {
            if case .cubetouch = profile, mode == nil { finish(.statusUnavailable); return }
            reportAndFinish()
            return
        }
        guard case .action(let action, let registration) = operation, action.kind == profile.kind,
              !pressDispatched, let sessionKey else { finish(.authenticationUnconfirmed); return }
        if let registration {
            do {
                guard try DeviceVault().list().contains(where: { $0.id == registration })
                else { exit(VaultError.changed.rawValue) }
            } catch { exit(VaultError.unavailable.rawValue) }
        }
        let point: UInt8
        let value: Bool
        switch profile {
        case .cubetouch(_, let push):
            guard let mode else { finish(.statusUnavailable); return }
            guard mode == 0 else { finish(.pushModeRequired); return }
            point = UInt8(push)
            before = pushState
            value = !(pushState ?? false)
            requested = value
        case .lock:
            // The matching jtmspro profile uses the owner's SmartLock SDK commands.
            point = action == .lock ? 46 : 6
            value = true
            reportedLocked = nil
        }
        pressDispatched = true
        failure = .pressUnconfirmed
        send(.senderDPS, Data([point, 1, 1, value ? 1 : 0]), key: sessionKey, to: peripheral)
    }


    private func reportAndFinish() {
        var result: [String: Any] = ["acknowledged": acknowledged]
        result["mode"] = mode
        result["switch_on"] = on
        result["trigger_state"] = pushState
        result["trigger_before"] = before
        result["trigger_requested"] = requested
        result["trigger_reported_after"] = reportedAfterPress
        result["requested_trigger_reported"] = sawRequestedState
        result["lock_state"] = reportedLocked.map { $0 ? "locked" : "unlocked" }
        if let output = try? JSONSerialization.data(withJSONObject: result) {
            FileHandle.standardOutput.write(output + Data([10]))
        }
        finish(.acknowledged)
    }
}

@main
struct Fingerbot {
    static func printJSON<T: Encodable>(_ value: T) throws {
        let data = try JSONEncoder().encode(value)
        FileHandle.standardOutput.write(data + Data([10]))
    }

    static func main() {
        do { try run() }
        catch let error as VaultError { exit(error.rawValue) }
        catch { exit(VaultError.unavailable.rawValue) }
    }

    private static func run() throws {
        let args = Array(CommandLine.arguments.dropFirst())
        let vault = DeviceVault()
        if args == ["--vault-list"] {
            try printJSON(vault.list())
            return
        }
        let credentials: Credentials
        let operation: Operation
        if args == ["--vault-add"] || args == ["--vault-rename"] {
            let data = FileHandle.standardInput.readData(ofLength: 8193)
            guard data.count <= 8192,
                  let request = try? JSONDecoder().decode(ImportRequest.self, from: data)
            else { throw VaultError.invalid }
            let name = try DeviceVault.name(request.name)
            if args == ["--vault-rename"] {
                guard let id = request.replace, request.paste.isEmpty else { throw VaultError.invalid }
                try printJSON(vault.rename(id: id, name: name))
                return
            }
            let stored = try vault.list().first { $0.name.caseInsensitiveCompare(name) == .orderedSame }
            if let replace = request.replace {
                guard try vault.list().contains(where: { $0.id == replace }) else { throw VaultError.changed }
                if let stored, stored.id != replace { throw VaultError.duplicate }
            } else if stored != nil { throw VaultError.duplicate }
            credentials = try Credentials.parse(request.paste)
            operation = .enroll(name: name, replace: request.replace)
        } else if args.count == 3, args[0] == "--vault-run" {
            guard let id = UUID(uuidString: args[1]), let action = DeviceAction(rawValue: args[2])
            else { throw VaultError.invalid }
            let (device, saved) = try vault.credentials(for: id)
            guard device.kind == action.kind else { throw VaultError.invalid }
            credentials = saved
            operation = .action(action, registration: id)
        } else {
            switch args {
            case ["--probe"]: operation = .probe
            case ["--status"]: operation = .status
            case ["--press"]: operation = .action(.press, registration: nil)
            default: throw VaultError.invalid
            }
            let input = FileHandle.standardInput.readData(ofLength: 4097)
            guard input.count <= 4096,
                  let decoded = try? JSONDecoder().decode(Credentials.self, from: input)
            else { throw VaultError.invalid }
            credentials = decoded
        }
        guard credentials.valid, let profile = Profile(credentials) else { throw VaultError.invalid }
        if case .action(let action, _) = operation {
            guard credentials.peripheralId != nil, profile.kind == action.kind else { throw VaultError.invalid }
        }
        let press = Press(credentials, operation: operation, profile: profile)
        withExtendedLifetime(press) { RunLoop.main.run() }
    }
}
