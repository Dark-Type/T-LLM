import Foundation
import Security

enum DeviceKind: String, Codable {
    case cubetouch, lock
}

enum DeviceAction: String, Codable {
    case press, lock, unlock

    var kind: DeviceKind { self == .press ? .cubetouch : .lock }
}

struct PublicDevice: Codable {
    let id: UUID
    let name: String
    let kind: DeviceKind
}

struct ImportRequest: Decodable {
    let name: String
    let paste: String
    let replace: UUID?
}

struct Credentials: Codable {
    let mac: String
    let uuid: String
    let localKey: String
    let deviceId: String
    let category: String
    let productId: String
    let deviceName: String
    var peripheralId: UUID?

    var macBytes: [UInt8] {
        mac.split(separator: ":").compactMap { $0.count == 2 ? UInt8($0, radix: 16) : nil }
    }

    var valid: Bool {
        macBytes.count == 6 && mac.count == 17 && localKey.utf8.count == 16
            && uuid.utf8.count == 16 && deviceId.utf8.count == 16
            && productId.utf8.count == 8 && (1...64).contains(deviceName.utf8.count)
            && [localKey, uuid, deviceId, productId].allSatisfy { $0.utf8.allSatisfy { (33...126).contains($0) } }
    }

    static func parse(_ pasted: String) throws -> Self {
        let text = pasted.trimmingCharacters(in: .whitespacesAndNewlines)
        if text.hasPrefix("{") {
            guard let value = try? JSONDecoder().decode(Self.self, from: Data(text.utf8))
            else { throw VaultError.invalid }
            return value
        }
        let parts = text.components(separatedBy: "TuyaBLEDeviceCredentials(")
        guard parts.count == 2, let arguments = parts.last else { throw VaultError.invalid }
        let pattern = try NSRegularExpression(pattern: #"\b(mac|uuid|localKey|deviceId|category|productId|deviceName|peripheralId)\s*:\s*("(?:[^"\\]|\\.)*")"#)
        let source = arguments as NSString
        var values: [String: String] = [:]
        for match in pattern.matches(in: arguments, range: NSRange(location: 0, length: source.length)) {
            let key = source.substring(with: match.range(at: 1))
            let literal = source.substring(with: match.range(at: 2))
            guard values[key] == nil,
                  let value = try? JSONDecoder().decode(String.self, from: Data(literal.utf8))
            else { throw VaultError.invalid }
            values[key] = value
        }
        guard let data = try? JSONEncoder().encode(values),
              let credentials = try? JSONDecoder().decode(Self.self, from: data)
        else { throw VaultError.invalid }
        return credentials
    }
}

enum VaultError: Int32, Error {
    case invalid = 64
    case duplicate = 65
    case unavailable = 66
    case changed = 67
}

struct DeviceVault {
    private static let serviceName = "com.adlamrub.bluetooth.devices"
    var service = Self.serviceName

    private var query: [String: Any] {
        [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrSynchronizable as String: false,
        ]
    }

    static func name(_ input: String) throws -> String {
        let name = input.trimmingCharacters(in: .whitespacesAndNewlines).precomposedStringWithCanonicalMapping
        let allowed = CharacterSet.alphanumerics.union(CharacterSet(charactersIn: " -_.'"))
        guard (1...64).contains(name.utf8.count), name.unicodeScalars.allSatisfy(allowed.contains),
              name.unicodeScalars.contains(where: CharacterSet.alphanumerics.contains)
        else { throw VaultError.invalid }
        return name
    }

    private func account(_ name: String) -> String {
        name.lowercased()
    }

    func list() throws -> [PublicDevice] {
        if service == Self.serviceName {
            migrateItems(from: "com.\(String("adlamrub".reversed())).bluetooth.devices")
        }
        var lookup = query
        lookup[kSecReturnAttributes as String] = true
        lookup[kSecMatchLimit as String] = kSecMatchLimitAll
        var raw: CFTypeRef?
        let status = SecItemCopyMatching(lookup as CFDictionary, &raw)
        if status == errSecItemNotFound { return [] }
        guard status == errSecSuccess, let items = raw as? [[String: Any]]
        else { throw VaultError.unavailable }
        return try items.map(metadata).sorted { $0.name.localizedCaseInsensitiveCompare($1.name) == .orderedAscending }
    }

    func migrateItems(from previous: String) {
        var lookup = query
        lookup[kSecAttrService as String] = previous
        var listing = lookup
        listing[kSecReturnAttributes as String] = true
        listing[kSecMatchLimit as String] = kSecMatchLimitAll
        var raw: CFTypeRef?
        guard SecItemCopyMatching(listing as CFDictionary, &raw) == errSecSuccess,
              let items = raw as? [[String: Any]] else { return }
        for item in items {
            guard let account = item[kSecAttrAccount as String] as? String else { continue }
            lookup[kSecAttrAccount as String] = account
            SecItemUpdate(lookup as CFDictionary, [kSecAttrService as String: service] as CFDictionary)
        }
    }

    private func metadata(_ item: [String: Any]) throws -> PublicDevice {
        guard let data = item[kSecAttrGeneric as String] as? Data,
              let device = try? JSONDecoder().decode(PublicDevice.self, from: data)
        else { throw VaultError.unavailable }
        return device
    }

    func credentials(for id: UUID) throws -> (PublicDevice, Credentials) {
        guard let device = try list().first(where: { $0.id == id }) else { throw VaultError.changed }
        var lookup = query
        lookup[kSecAttrAccount as String] = account(device.name)
        lookup[kSecReturnAttributes as String] = true
        lookup[kSecReturnData as String] = true
        var raw: CFTypeRef?
        let status = SecItemCopyMatching(lookup as CFDictionary, &raw)
        if status == errSecItemNotFound { throw VaultError.changed }
        guard status == errSecSuccess, let item = raw as? [String: Any],
              let data = item[kSecValueData as String] as? Data,
              let credentials = try? JSONDecoder().decode(Credentials.self, from: data)
        else { throw VaultError.unavailable }
        guard try metadata(item).id == id else { throw VaultError.changed }
        return (device, credentials)
    }

    func save(name: String, kind: DeviceKind, credentials: Credentials, replace: UUID?) throws -> PublicDevice {
        if replace == nil {
            guard try list().count < 32 else { throw VaultError.unavailable }
        }
        var values: [String: Any] = [kSecValueData as String: try JSONEncoder().encode(credentials)]
        return try write(name: name, kind: kind, replace: replace, values: &values)
    }

    func rename(id: UUID, name: String) throws -> PublicDevice {
        guard let previous = try list().first(where: { $0.id == id }) else { throw VaultError.changed }
        if previous.name == name { return previous }
        var values: [String: Any] = [:]
        return try write(name: name, kind: previous.kind, replace: id, values: &values)
    }

    private func write(name: String, kind: DeviceKind, replace: UUID?, values: inout [String: Any]) throws -> PublicDevice {
        let device = PublicDevice(id: UUID(), name: name, kind: kind)
        var lookup = query
        values[kSecAttrAccount as String] = account(name)
        values[kSecAttrLabel as String] = "Adlamrub Bluetooth · " + name
        values[kSecAttrGeneric as String] = try JSONEncoder().encode(device)
        let status: OSStatus
        if let replace {
            guard let device = try list().first(where: { $0.id == replace })
            else { throw VaultError.changed }
            lookup[kSecAttrAccount as String] = account(device.name)
            var previousLookup = lookup
            previousLookup[kSecReturnAttributes as String] = true
            var previous: CFTypeRef?
            let found = SecItemCopyMatching(previousLookup as CFDictionary, &previous)
            if found == errSecItemNotFound { throw VaultError.changed }
            guard found == errSecSuccess, let item = previous as? [String: Any]
            else { throw VaultError.unavailable }
            guard try metadata(item).id == replace else { throw VaultError.changed }
            lookup[kSecAttrGeneric as String] = item[kSecAttrGeneric as String]
            status = SecItemUpdate(lookup as CFDictionary, values as CFDictionary)
        } else {
            values.merge(lookup) { current, _ in current }
            status = SecItemAdd(values as CFDictionary, nil)
        }
        switch status {
        case errSecSuccess: return device
        case errSecDuplicateItem: throw VaultError.duplicate
        case errSecItemNotFound: throw VaultError.changed
        default: throw VaultError.unavailable
        }
    }

    #if VAULT_TEST
    func removeTestItems() { SecItemDelete(query as CFDictionary) }
    #endif
}
