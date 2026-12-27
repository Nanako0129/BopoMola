import Foundation

/// The decisions of 善解更新.app (docs/spec/install-and-update.md §4.1–§4.5): which input method bundle it may
/// update, and when that bundle's Info.plist is believed (`admit`). The signature check itself is
/// `DeveloperID`. No Sparkle, so the tests reach the decisions without it.
public enum UpdateHost {
    /// The folder names scripts/build-app.sh gives the shipping and the development ID.
    public static let appNames = ["善解輸入法.app", "善解（開發版）.app"]

    /// The two places an input method bundle may be installed: the system's and the user's Input Methods folder. The home
    /// (`pw_dir`) is resolved with realpath first, so a home given through a symlink, with other letter case or a trailing
    /// slash still matches the real path `host` compares with; a home that does not exist is used as given, minus trailing
    /// slashes.
    public static func roots(home: String) -> [String] {
        var h = home
        if let real = realpath(home, nil) {
            h = String(cString: real)
            free(real)
        }
        while h.count > 1, h.hasSuffix("/") { h.removeLast() }
        return ["/Library/Input Methods", h + "/Library/Input Methods"]
    }

    /// App Translocation: a quarantined bundle may run from a read-only mount under `/AppTranslocation/` (the same test as
    /// Sparkle's SUHost.isRunningTranslocated), where three levels up is the mount, never an allowed place. Such a helper URL is mapped back to the
    /// original path by `original` (the helper passes Security's SecTranslocateCreateOriginalPathForURL); `nil` from it
    /// means no host. The original then goes through the same realpath check as any other path.
    public static func untranslocated(_ helper: URL, original: (URL) -> URL?) -> URL? {
        helper.path.contains("/AppTranslocation/") ? original(helper) : helper
    }

    /// The host: the bundle three levels above the helper (`<host>/Contents/Helpers/善解更新.app`), only when its real path
    /// is exactly `<root>/<one of appNames>`. Any other place (a copy in a container or on the Desktop, a symlink that leads
    /// elsewhere) gives `nil`, and the helper exits without a window. The caller supplies nothing: not an argument, not a path.
    public static func host(helper: URL, roots: [String]) -> URL? {
        let up = helper.deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
        guard let real = realpath(up.path, nil) else { return nil }
        defer { free(real) }
        let path = String(cString: real)
        guard roots.contains(where: { r in appNames.contains { path == r + "/" + $0 } }) else { return nil }
        return URL(fileURLWithPath: path)
    }

    /// What the helper goes by in the host's Info.plist, taken once the host is trusted. Sparkle reads the same file again for every
    /// key it needs, so the helper compares a later `admit` with the first one.
    public struct Admitted: Equatable, Sendable {
        public let feed: String
        public let bundleID: String
        public let publicKey: String?
    }

    public enum Refusal: Error, Equatable, Sendable {
        /// No signature that satisfies the Developer ID requirement.
        case notDeveloperID
        /// `ShanjieUpdateBuild` is not one this helper updates.
        case build
        case noFeed
        case noBundleID
    }

    /// Whether this helper may update the host, and with what (docs/spec/install-and-update.md §4.3).
    ///
    /// `releaseBinary` is decided when the helper is compiled (`SHANJIE_RELEASE_BUILD`), never by the host: the marker
    /// `ShanjieUpdateBuild` is in the very file the signature vouches for, so a host that says `test` must not be able to turn the
    /// signature check off. A release binary goes by `signedInfo` alone and accepts nothing but `release`. Any other binary also
    /// takes `test` (an ad-hoc update test build has no Team to check); `local`, a missing value and anything else never read a feed.
    ///
    /// `signedInfo` is the Info.plist that a valid Developer ID signature was just checked against, `nil` without one. Checking the
    /// signature and then opening the file would be two reads, with room to swap the file in between. `infoOnDisk` is the file as it
    /// is, vouched for by nobody. Both have to look at the disk each time, not at a bundle's cached copy.
    public static func admit(releaseBinary: Bool, signedInfo: () -> [String: Any]?, infoOnDisk: () -> [String: Any]?) -> Result<Admitted, Refusal> {
        let plist: [String: Any]
        if !releaseBinary, let unsigned = infoOnDisk(), unsigned["ShanjieUpdateBuild"] as? String != "release" {
            guard unsigned["ShanjieUpdateBuild"] as? String == "test" else { return .failure(.build) }
            plist = unsigned
        } else {
            guard let signed = signedInfo() else { return .failure(.notDeveloperID) }
            guard signed["ShanjieUpdateBuild"] as? String == "release" else { return .failure(.build) }
            plist = signed
        }
        guard let feed = feedURL(info: plist) else { return .failure(.noFeed) }
        guard let id = plist["CFBundleIdentifier"] as? String, !id.isEmpty else { return .failure(.noBundleID) }
        return .success(Admitted(feed: feed, bundleID: id, publicKey: plist["SUPublicEDKey"] as? String))
    }

    /// `admit` for the input method at `host`, as this program was compiled: what 善解更新.app goes by, at the start and again during the update.
    /// `check` is `DeveloperID.signedInfo`, but for the tests, which have no Developer ID signature.
    public static func admit(_ host: URL, check: (URL, String) -> [String: Any]? = { DeveloperID.signedInfo($0, requirement: $1) }) -> Result<Admitted, Refusal> {
        admit(releaseBinary: DeveloperID.releaseBinary,
              signedInfo: { check(host, DeveloperID.requirement(identifier: DeveloperID.hostIdentifier)) },
              infoOnDisk: { infoOnDisk(host) })
    }

    /// The Info.plist of the bundle at `url` as it is on disk now. `Bundle.infoDictionary` keeps what it read first; Sparkle reads a
    /// host that is not the main bundle this way too.
    public static func infoOnDisk(_ url: URL) -> [String: Any]? {
        CFBundleCopyInfoDictionaryInDirectory(url as CFURL) as? [String: Any]
    }

    /// The feed URL from a bundle's own Info.plist (`infoDictionary` or `infoOnDisk`, neither localized nor read through user
    /// defaults), `nil` when it is missing or empty. Sparkle reads `SUFeedURL` from the host's user defaults before its
    /// Info.plist when the host is not the main bundle (docs/spec/install-and-update.md §3.7), so both the helper and the input method
    /// return this from the delegate's `feedURLString(for:)`, and neither starts without it.
    public static func feedURL(info: [String: Any]?) -> String? {
        guard let s = info?["SUFeedURL"] as? String, !s.isEmpty else { return nil }
        return s
    }

    /// The keys Sparkle stores "skip this version" under in the host's defaults domain (SUConstants.m in 2.11.1: the
    /// constant SUSkippedMinorVersionKey stores `SUSkippedVersion`). Both apps remove them before every check
    /// (docs/spec/install-and-update.md §4.1–§4.5): the helper writes another domain than the sandboxed input method reads, and a
    /// skipped version written by anyone would hide every update.
    public static let skippedVersionKeys = ["SUSkippedVersion", "SUSkippedMajorVersion", "SUSkippedMajorSubreleaseVersion"]
    /// Sparkle's scheduler settings, which it also reads from the host's defaults before Info.plist (SPUUpdaterSettings.m in
    /// 2.11.1): a value there would start background checks the Info.plist turns off (SUEnableAutomaticChecks false), and in
    /// the helper a running background session made the user's check return without a window.
    public static let schedulerKeys = ["SUEnableAutomaticChecks", "SUScheduledCheckInterval", "SUAutomaticallyUpdate"]

    /// Removes the skipped versions and the scheduler settings before Sparkle reads them.
    public static func clearHostDefaults(in defaults: some KeyRemoving) {
        for k in skippedVersionKeys + schedulerKeys { defaults.removeObject(forKey: k) }
    }

    /// Which of Sparkle's checks may run (the delegate's `updater(_:mayPerform:)`): the helper runs its own silent check and
    /// then the user's interactive one; the input method only ever probes. Background (scheduled) checks never run in either.
    public enum Check: Sendable { case userInitiated, background, information }
    public static func helperMayPerform(_ c: Check) -> Bool { c != .background }
    public static func inputMethodMayPerform(_ c: Check) -> Bool { c == .information }

    /// Only a plain application update proceeds; a package (`package`, `interactive-package`) would run Apple's installer
    /// as root in the system domain.
    public static func allowsInstall(type: String) -> Bool { type == "application" }
}

/// What `clearHostDefaults` needs from a defaults store; the tests use an in-memory one, so they write no real preferences.
public protocol KeyRemoving {
    func removeObject(forKey defaultName: String)
}

extension UserDefaults: KeyRemoving {}
