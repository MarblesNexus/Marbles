import Foundation
import LocalAuthentication
import Security

/// Das Passwort im Schlüsselbund, freigegeben nur mit Face ID oder Touch ID. Es verlässt
/// dieses Gerät nicht. Kommt ein neues Gesicht dazu, macht iOS den Eintrag unbrauchbar.
enum Vault {
    private static func query(_ net: String) -> [CFString: Any] {
        [kSecClass: kSecClassGenericPassword, kSecAttrService: "marbles.wallet", kSecAttrAccount: net]
    }

    /// „Face ID“ oder „Touch ID“, `nil`: Das Gerät kann keins oder es ist nicht eingerichtet.
    static var kind: String? {
        let context = LAContext()
        guard context.canEvaluatePolicy(.deviceOwnerAuthenticationWithBiometrics, error: nil) else { return nil }
        return context.biometryType == .touchID ? "Touch ID" : "Face ID"
    }

    /// Fragt nicht nach dem Gesicht.
    static func has(_ net: String) -> Bool {
        let context = LAContext()
        context.interactionNotAllowed = true
        var q = query(net)
        q[kSecUseAuthenticationContext] = context
        let status = SecItemCopyMatching(q as CFDictionary, nil)
        return status == errSecSuccess || status == errSecInteractionNotAllowed
    }

    static func save(_ password: String, _ net: String) -> Bool {
        remove(net)
        guard let access = SecAccessControlCreateWithFlags(nil, kSecAttrAccessibleWhenPasscodeSetThisDeviceOnly, .biometryCurrentSet, nil)
        else { return false }
        var q = query(net)
        q[kSecAttrAccessControl] = access
        q[kSecValueData] = Data(password.utf8)
        return SecItemAdd(q as CFDictionary, nil) == errSecSuccess
    }

    static func remove(_ net: String) { SecItemDelete(query(net) as CFDictionary) }

    /// Zeigt die Abfrage von iOS. `nil`: abgebrochen oder nicht mehr gültig.
    static func read(_ net: String, reason: String) async -> String? {
        let context = LAContext()
        guard (try? await context.evaluatePolicy(.deviceOwnerAuthenticationWithBiometrics, localizedReason: reason)) == true else { return nil }
        var q = query(net)
        q[kSecReturnData] = true
        q[kSecUseAuthenticationContext] = context
        var found: CFTypeRef?
        guard SecItemCopyMatching(q as CFDictionary, &found) == errSecSuccess, let data = found as? Data else { return nil }
        return String(data: data, encoding: .utf8)
    }
}
