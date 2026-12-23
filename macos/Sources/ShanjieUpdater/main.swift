import AppKit
import os
import Security
import Sparkle
import UpdateHost

/// 善解更新.app (docs/spec/install-and-update.md §4.1–§4.5): not sandboxed, at `<input method>.app/Contents/Helpers`.
/// It updates the one bundle that contains it, and only when that bundle sits in an Input Methods folder under its own name;
/// it takes no argument and no input from whoever launched it. Feed and key come from the host's Info.plist (the key Sparkle
/// reads from the host bundle; the feed this delegate pins, since Sparkle would read the host domain's defaults first); this
/// bundle's own Info.plist has none, so it can update nothing else. Logging follows R2:
/// static strings only.
final class Helper: NSObject, NSApplicationDelegate, SPUUpdaterDelegate {
    static let log = Logger(subsystem: "com.nyanako.inputmethod.shanjie", category: "updater")
    /// Only release builds ship, so the requirement names the shipping ID and Team 2LJ882GPY8.
    /// The two certificate fields make it a Developer ID signature: the Developer ID intermediate
    /// (1.2.840.113635.100.6.2.6) and the Developer ID Application leaf (1.2.840.113635.100.6.1.13), as Apple's own
    /// Developer ID requirement names them, not only any Apple-anchored certificate with that Team.
    static let requirementText =
        #"anchor apple generic and identifier "com.nyanako.inputmethod.shanjie" and certificate 1[field.1.2.840.113635.100.6.2.6] exists and certificate leaf[field.1.2.840.113635.100.6.1.13] exists and certificate leaf[subject.OU] = "2LJ882GPY8""#

    private let host: Bundle
    /// What the host's Info.plist said when it was admitted. Its `SUFeedURL` is pinned through `feedURLString(for:)`
    /// (docs/spec/install-and-update.md §4.1).
    private let admitted: UpdateHost.Admitted
    /// Admits the host again, from the disk.
    private let admitAgain: () -> Result<UpdateHost.Admitted, UpdateHost.Refusal>
    private var updater: SPUUpdater?
    private var found = false

    init(host: Bundle, admitted: UpdateHost.Admitted, admitAgain: @escaping () -> Result<UpdateHost.Admitted, UpdateHost.Refusal>) {
        self.host = host
        self.admitted = admitted
        self.admitAgain = admitAgain
    }

    /// The host is still the one admitted at the start. Sparkle reads the host's Info.plist, the public key too, from the disk each
    /// time it needs a key, so one check at the start would not cover what it reads later (docs/spec/install-and-update.md §4.3).
    private var hostIsUnchanged: Bool { admitAgain() == .success(admitted) }

    func applicationDidFinishLaunching(_ note: Notification) {
        let driver = SPUStandardUserDriver(hostBundle: host, delegate: nil)
        let u = SPUUpdater(hostBundle: host, applicationBundle: host, userDriver: driver, delegate: self)
        updater = u
        do { try u.start() } catch {
            Self.log.error("the updater did not start")
            NSApp.terminate(nil)
            return
        }
        // Silent first: with no newer version nothing is shown, so a caller that only launches this app learns nothing and
        // cannot make Sparkle's own alerts appear.
        u.checkForUpdateInformation()
    }

    /// An open-document event (`open -a 善解更新.app <file>`) shows nothing: without this AppKit would put up its own "cannot
    /// open" alert with the caller's file name (docs/spec/install-and-update.md §4.1). The URL variant is the one AppKit calls
    /// when it is implemented; the file-name variants are then not called.
    func application(_ application: NSApplication, open urls: [URL]) {}

    /// The host's Info.plist value, never the host domain's user defaults, which Sparkle would read first (S2).
    func feedURLString(for updater: SPUUpdater) -> String? { admitted.feed }

    /// Only this helper's own silent check and the interactive one it starts (`UpdateHost.helperMayPerform`); a scheduled
    /// background check, should Sparkle's scheduler ever be on, is refused.
    func updater(_ updater: SPUUpdater, mayPerform updateCheck: SPUUpdateCheck) throws {
        guard UpdateHost.helperMayPerform(Self.check(updateCheck)) else {
            throw NSError(domain: "ShanjieUpdater", code: 2, userInfo: [NSLocalizedDescriptionKey: "background checks are off"])
        }
    }

    static func check(_ c: SPUUpdateCheck) -> UpdateHost.Check {
        switch c {
        case .updates: .userInitiated
        case .updateInformation: .information
        default: .background  // updatesInBackground, and anything a later Sparkle adds: refused
        }
    }

    /// Only plain application updates (`UpdateHost.allowsInstall`): a guided package would run Apple's installer as root. And only
    /// while the host is unchanged. Sparkle asks in the silent check and again in the interactive one, before its dialog.
    func updater(_ updater: SPUUpdater, shouldProceedWithUpdate item: SUAppcastItem, updateCheck: SPUUpdateCheck) throws {
        guard UpdateHost.allowsInstall(type: item.installationType) else {
            throw NSError(domain: "ShanjieUpdater", code: 1, userInfo: [NSLocalizedDescriptionKey: "unsupported update type"])
        }
        guard hostIsUnchanged else {
            throw NSError(domain: "ShanjieUpdater", code: 3, userInfo: [NSLocalizedDescriptionKey: "善解輸入法的檔案在檢查更新時被改動，所以沒有更新。請重新下載安裝。"])
        }
    }

    /// After the download and before Sparkle starts its installer, which reads the public key from the host's Info.plist. This
    /// callback cannot refuse, so the helper ends.
    func updater(_ updater: SPUUpdater, willExtractUpdate item: SUAppcastItem) {
        if !hostIsUnchanged { exitQuietly("the input method changed during the update") }
    }

    func updater(_ updater: SPUUpdater, didFindValidUpdate item: SUAppcastItem) { found = true }

    func updater(_ updater: SPUUpdater, didFinishUpdateCycleFor updateCheck: SPUUpdateCheck, error: (any Error)?) {
        // A refused background cycle says nothing about ours, which is still running or about to.
        if Self.check(updateCheck) == .background { return }
        if updateCheck == .updateInformation, found, error == nil {
            found = false
            // One main-queue turn later: the information session ends before the interactive one starts.
            DispatchQueue.main.async { updater.checkForUpdates() }
            return
        }
        found = false
        // Checked a turn later, when Sparkle's own session bookkeeping has ended; an install in progress keeps the app alive.
        DispatchQueue.main.async { if !updater.sessionInProgress { NSApp.terminate(nil) } }
    }
}

/// `why` is always a literal (R2: static strings only), so it is logged public.
private func exitQuietly(_ why: StaticString) -> Never {
    Helper.log.error("\(String(describing: why), privacy: .public)")
    exit(1)
}

/// Security's SecTranslocateCreateOriginalPathForURL, looked up at run time: it is exported by Security.framework but not
/// declared in the SDK headers. Missing symbol or a failed call gives `nil`, and the helper exits (no host).
private func translocationOriginal(_ url: URL) -> URL? {
    typealias Original = @convention(c) (CFURL, UnsafeMutablePointer<Unmanaged<CFError>?>?) -> Unmanaged<CFURL>?
    guard let lib = dlopen("/System/Library/Frameworks/Security.framework/Security", RTLD_NOW),
          let sym = dlsym(lib, "SecTranslocateCreateOriginalPathForURL")
    else { return nil }
    let original = unsafeBitCast(sym, to: Original.self)
    return original(url as CFURL, nil)?.takeRetainedValue() as URL?
}

/// The host's Info.plist when the host satisfies the Developer ID requirement, its resources and nested programs included; `nil`
/// otherwise. The dictionary is the one the signature was checked against, held by the code object: the file is not opened again,
/// so it cannot be swapped between the check and the reading. A new `SecStaticCode` each time: nothing is kept from an earlier look.
private func signedInfo(_ host: URL) -> [String: Any]? {
    var code: SecStaticCode?
    var req: SecRequirement?
    guard SecStaticCodeCreateWithPath(host as CFURL, [], &code) == errSecSuccess, let code,
          SecRequirementCreateWithString(Helper.requirementText as CFString, [], &req) == errSecSuccess, let req
    else { return nil }
    let flags = SecCSFlags(rawValue: kSecCSCheckAllArchitectures | kSecCSCheckNestedCode)
    guard SecStaticCodeCheckValidity(code, flags, req) == errSecSuccess else { return nil }
    var info: CFDictionary?
    guard SecCodeCopySigningInformation(code, [], &info) == errSecSuccess else { return nil }
    return (info as? [String: Any])?[kSecCodeInfoPList as String] as? [String: Any]
}

let home = getpwuid(getuid()).map { String(cString: $0.pointee.pw_dir) } ?? ""
guard !home.isEmpty, let me = UpdateHost.untranslocated(Bundle.main.bundleURL, original: translocationOriginal),
      let hostURL = UpdateHost.host(helper: me, roots: UpdateHost.roots(home: home))
else { exitQuietly("not inside an installed input method") }
#if SHANJIE_RELEASE_BUILD
let releaseBinary = true
#else
let releaseBinary = false
#endif
let admit = {
    UpdateHost.admit(releaseBinary: releaseBinary, signedInfo: { signedInfo(hostURL) }, infoOnDisk: { UpdateHost.infoOnDisk(hostURL) })
}
let admitted: UpdateHost.Admitted
switch admit() {
case .success(let a): admitted = a
case .failure(.notDeveloperID): exitQuietly("the input method is not signed by the developer")
case .failure(.build): exitQuietly("this build does not update")
case .failure(.noFeed): exitQuietly("the input method has no feed URL")
case .failure(.noBundleID): exitQuietly("the input method has no bundle identifier")
}
// Sparkle reads the skipped versions and its scheduler settings from the host's domain (SUHost: a suite named by the host's
// bundle ID when the host is not the main bundle) before Info.plist; cleared before Sparkle starts, so neither a press of
// 跳過這個版本 nor a value written by anyone else hides the next update or starts a background session (docs/spec/install-and-update.md §4.1).
guard let host = Bundle(url: hostURL), let hostDefaults = UserDefaults(suiteName: admitted.bundleID) else {
    exitQuietly("the input method cannot be read")
}
UpdateHost.clearHostDefaults(in: hostDefaults)

let app = NSApplication.shared
let helper = Helper(host: host, admitted: admitted, admitAgain: admit)
app.delegate = helper
app.setActivationPolicy(.regular)
app.run()
