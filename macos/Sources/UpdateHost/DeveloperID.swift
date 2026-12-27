import Foundation
import Security

/// The Developer ID checks around the updater (docs/spec/install-and-update.md §3.6, §4.3), used by 善解更新.app on its host and by
/// the input method on 善解更新.app before it opens it.
public enum DeveloperID {
    /// Whether this program was compiled as the build that ships (`SHANJIE_RELEASE_BUILD`, set by scripts/build-app.sh for release.yml
    /// only). Compiled in, so nothing on the disk can change it. scripts/build-app.sh looks for `developmentMark` in the updater's
    /// executable: a release build that lost the flag stops there.
    #if SHANJIE_RELEASE_BUILD
    public static let releaseBinary = true
    public static let developmentMark: StaticString = ""
    #else
    public static let releaseBinary = false
    public static let developmentMark: StaticString = "development build: update signatures are not enforced"
    #endif

    public static let hostIdentifier = "com.nyanako.inputmethod.shanjie"
    public static let updaterIdentifier = "com.nyanako.inputmethod.shanjie.updater"

    /// Team 2LJ882GPY8 and `identifier`. The two certificate fields make it a Developer ID signature: the Developer ID intermediate
    /// (1.2.840.113635.100.6.2.6) and the Developer ID Application leaf (1.2.840.113635.100.6.1.13), as Apple's own Developer ID
    /// requirement names them, not only any Apple-anchored certificate with that Team.
    public static func requirement(identifier: String) -> String {
        #"anchor apple generic and identifier "\#(identifier)" and certificate 1[field.1.2.840.113635.100.6.2.6] exists and certificate leaf[field.1.2.840.113635.100.6.1.13] exists and certificate leaf[subject.OU] = "2LJ882GPY8""#
    }

    /// The Info.plist of the bundle at `url` when its signature is valid, its resources and nested programs included, and satisfies
    /// `requirement`; `nil` otherwise. The dictionary is the one the signature was checked against, held by the code object: the file
    /// is not opened again, so it cannot be swapped between the check and the reading. A new `SecStaticCode` each time: nothing is
    /// kept from an earlier look.
    public static func signedInfo(_ url: URL, requirement: String) -> [String: Any]? { signedInfo(url, requirement: requirement, checked: {}) }

    /// `checked` runs between the check and the reading: the tests swap the file there.
    static func signedInfo(_ url: URL, requirement: String, checked: () -> Void) -> [String: Any]? {
        var code: SecStaticCode?
        var req: SecRequirement?
        guard SecStaticCodeCreateWithPath(url as CFURL, [], &code) == errSecSuccess, let code,
              SecRequirementCreateWithString(requirement as CFString, [], &req) == errSecSuccess, let req
        else { return nil }
        let flags = SecCSFlags(rawValue: kSecCSStrictValidate | kSecCSCheckAllArchitectures | kSecCSCheckNestedCode)
        guard SecStaticCodeCheckValidity(code, flags, req) == errSecSuccess else { return nil }
        checked()
        var info: CFDictionary?
        guard SecCodeCopySigningInformation(code, [], &info) == errSecSuccess else { return nil }
        return (info as? [String: Any])?[kSecCodeInfoPList as String] as? [String: Any]
    }

    /// Whether the input method may open the updater at `url`. A release build opens only one signed as `updaterIdentifier`; any other
    /// build is ad-hoc signed and has no Team to check. `check` is `signedInfo`, but for the tests, which have no Developer ID signature.
    public static func mayOpenUpdater(_ url: URL, releaseBinary: Bool = releaseBinary,
                                      check: (URL, String) -> [String: Any]? = { signedInfo($0, requirement: $1) }) -> Bool {
        !releaseBinary || check(url, requirement(identifier: updaterIdentifier)) != nil
    }
}
