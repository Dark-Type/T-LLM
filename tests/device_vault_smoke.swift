import Foundation

@main
struct DeviceVaultSmoke {
    static func main() throws {
        let vault = DeviceVault(service: "com.adlamrub.bluetooth.test.\(UUID())")
        let previous = DeviceVault(service: "com.adlamrub.bluetooth.test.\(UUID())")
        defer { vault.removeTestItems() }
        defer { previous.removeTestItems() }
        let original = Credentials(
            mac: "02:00:00:00:00:01", uuid: "fixture-uuid0001",
            localKey: "fixture-key-0001", deviceId: "fixture-device01",
            category: "kg", productId: "fixture1", deviceName: "Fixture", peripheralId: nil
        )
        let button = try previous.save(name: "Desk Button", kind: .cubetouch, credentials: original, replace: nil)
        vault.migrateItems(from: previous.service)
        let migrated = try vault.credentials(for: button.id)
        let oldItems = try previous.list()
        precondition(migrated.0.id == button.id && migrated.1.localKey == original.localKey && oldItems.isEmpty)
        let lock = try vault.save(name: "Door", kind: .lock, credentials: original, replace: nil)
        do {
            _ = try vault.rename(id: button.id, name: "door")
            fatalError("A case-insensitive duplicate name was accepted")
        } catch VaultError.duplicate {}

        let renamed = try vault.rename(id: button.id, name: "Lights")
        let (_, preserved) = try vault.credentials(for: renamed.id)
        precondition(renamed.name == "Lights" && renamed.id != button.id && preserved.localKey == original.localKey)
        do {
            _ = try vault.credentials(for: button.id)
            fatalError("The old registration could still authorize an action")
        } catch VaultError.changed {}

        let replacement = Credentials(
            mac: "02:00:00:00:00:02", uuid: "fixture-uuid0002",
            localKey: "fixture-key-0002", deviceId: "fixture-device02",
            category: "kg", productId: "fixture2", deviceName: "Fixture", peripheralId: nil
        )
        let updated = try vault.save(name: "Hall Lights", kind: .cubetouch, credentials: replacement, replace: renamed.id)
        let (_, saved) = try vault.credentials(for: updated.id)
        let remaining = try vault.list()
        precondition(saved.localKey == replacement.localKey)
        precondition(Set(remaining.map(\.id)) == Set([lock.id, updated.id]))
        print("Passed private Keychain migration, rename, credential replacement, duplicate handling, and stale registration.")
    }
}
