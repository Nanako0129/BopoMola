import XCTest
@testable import UpdateHost

final class UpdateHostTests: XCTestCase {
    private var tmp: URL!
    private var root: String!

    override func setUpWithError() throws {
        // realpath of the temp dir: /var is a symlink to /private/var on macOS.
        let base = URL(fileURLWithPath: NSTemporaryDirectory()).appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: base, withIntermediateDirectories: true)
        tmp = URL(fileURLWithPath: String(cString: realpath(base.path, nil)!))
        root = tmp.path + "/Input Methods"
        try FileManager.default.createDirectory(atPath: root, withIntermediateDirectories: true)
    }

    override func tearDownWithError() throws { try? FileManager.default.removeItem(at: tmp) }

    /// Makes `<dir>/<name>/Contents/Helpers/善解更新.app` and returns the helper's URL.
    @discardableResult
    private func helper(in dir: String, _ name: String) throws -> URL {
        let h = URL(fileURLWithPath: dir).appendingPathComponent(name + "/Contents/Helpers/善解更新.app")
        try FileManager.default.createDirectory(at: h, withIntermediateDirectories: true)
        return h
    }

    func testAllowedHostsAreAccepted() throws {
        for name in UpdateHost.appNames {
            let h = try helper(in: root, name)
            XCTAssertEqual(UpdateHost.host(helper: h, roots: [root])?.path, root + "/" + name)
        }
    }

    func testRootsAreTheSystemAndTheUserFolder() {
        XCTAssertEqual(UpdateHost.roots(home: "/Users/a"), ["/Library/Input Methods", "/Users/a/Library/Input Methods"])
    }

    func testACopyElsewhereIsRejected() throws {
        XCTAssertNil(UpdateHost.host(helper: try helper(in: tmp.path + "/Desktop", "善解輸入法.app"), roots: [root]))
        XCTAssertNil(UpdateHost.host(helper: try helper(in: root + "/sub", "善解輸入法.app"), roots: [root]), "not directly in the folder")
    }

    func testAnotherAppNameInTheRightFolderIsRejected() throws {
        XCTAssertNil(UpdateHost.host(helper: try helper(in: root, "別的.app"), roots: [root]))
    }

    func testAHelperThatIsNotNestedThreeDeepIsRejected() throws {
        let h = URL(fileURLWithPath: root + "/善解輸入法.app")  // the host itself as "helper": three levels up is not the folder
        try FileManager.default.createDirectory(at: h, withIntermediateDirectories: true)
        XCTAssertNil(UpdateHost.host(helper: h, roots: [root]))
    }

    func testASymlinkIsResolvedByRealpath() throws {
        // A link in the allowed folder that leads out of it: the real path is elsewhere.
        let real = try helper(in: tmp.path + "/elsewhere", "善解輸入法.app").deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
        try FileManager.default.createSymbolicLink(atPath: root + "/善解輸入法.app", withDestinationPath: real.path)
        let viaLink = URL(fileURLWithPath: root + "/善解輸入法.app/Contents/Helpers/善解更新.app")
        XCTAssertNil(UpdateHost.host(helper: viaLink, roots: [root]))
        // A link from elsewhere that leads into the allowed folder resolves to the allowed path.
        let h = try helper(in: root, "善解（開發版）.app")
        try FileManager.default.createSymbolicLink(atPath: tmp.path + "/link.app", withDestinationPath: root + "/善解（開發版）.app")
        let via = URL(fileURLWithPath: tmp.path + "/link.app/Contents/Helpers/善解更新.app")
        XCTAssertEqual(UpdateHost.host(helper: via, roots: [root])?.path, root + "/善解（開發版）.app")
        _ = h
    }

    /// Both places (the system's and the user's folder, here two temporary roots standing in for them) with both names.
    func testBothRootsWithBothNames() throws {
        let system = tmp.path + "/system/Library/Input Methods", user = tmp.path + "/home/Library/Input Methods"
        for r in [system, user] {
            for name in UpdateHost.appNames {
                let h = try helper(in: r, name)
                XCTAssertEqual(UpdateHost.host(helper: h, roots: [system, user])?.path, r + "/" + name)
            }
        }
    }

    /// Copies a sandboxed caller could make (its container) or a user could (the Desktop) are not installed copies.
    func testContainerAndDesktopCopiesAreRejected() throws {
        let home = tmp.path + "/home"
        let roots = UpdateHost.roots(home: home)
        for dir in [home + "/Library/Containers/com.nyanako.inputmethod.shanjie/Data/Library/Input Methods",
                    home + "/Library/Containers/com.nyanako.inputmethod.shanjie/Data", home + "/Desktop"] {
            XCTAssertNil(UpdateHost.host(helper: try helper(in: dir, "善解輸入法.app"), roots: roots), dir)
        }
        XCTAssertEqual(UpdateHost.host(helper: try helper(in: home + "/Library/Input Methods", "善解輸入法.app"), roots: roots)?.path,
                       home + "/Library/Input Methods/善解輸入法.app", "the control: the same home's real folder passes")
    }

    /// A home that is a prefix of another (`/Users/a` and `/Users/ab`) gives the other no way in.
    func testHomePrefixBoundary() throws {
        let a = tmp.path + "/a", ab = tmp.path + "/ab"
        let h = try helper(in: ab + "/Library/Input Methods", "善解輸入法.app")
        XCTAssertNil(UpdateHost.host(helper: h, roots: UpdateHost.roots(home: a)))
        XCTAssertNotNil(UpdateHost.host(helper: h, roots: UpdateHost.roots(home: ab)))
    }

    /// The feed comes from Info.plist only, and a missing or empty one stops the helper.
    func testFeedURLFromInfoPlist() {
        XCTAssertEqual(UpdateHost.feedURL(info: ["SUFeedURL": "https://example.com/appcast.xml"]), "https://example.com/appcast.xml")
        XCTAssertNil(UpdateHost.feedURL(info: [:]))
        XCTAssertNil(UpdateHost.feedURL(info: nil))
        XCTAssertNil(UpdateHost.feedURL(info: ["SUFeedURL": ""]))
        XCTAssertNil(UpdateHost.feedURL(info: ["SUFeedURL": 1]))
    }

    /// The committed feed names the shipping bundle ID in the place Sparkle reads it (`/rss/channel/*`, SUAppcast.m in 2.11.1). With
    /// `SURequireFeedBundleIdentifier` in Info.plist (docs/spec/install-and-update.md §2.2), a feed without it is refused by every
    /// installed copy that carries the key (v1.4.0 on), so none of them would see another update.
    func testTheCommittedFeedNamesTheShippingBundleID() throws {
        var repo = URL(fileURLWithPath: #filePath)
        for _ in 0..<4 { repo.deleteLastPathComponent() }
        let feed = try XMLDocument(contentsOf: repo.appendingPathComponent("appcast.xml"), options: .nodeLoadExternalEntitiesNever)
        let ids = try feed.nodes(forXPath: "/rss/channel/*")
            .filter { $0.localName == "bundleIdentifier" && $0.uri == "http://www.andymatuschak.org/xml-namespaces/sparkle" }
            .map(\.stringValue)
        XCTAssertEqual(ids, ["com.nyanako.inputmethod.shanjie"])
    }

    /// An in-memory store: the tests write nothing to real preferences (a suite name would create a plist in
    /// ~/Library/Preferences).
    final class FakeDefaults: KeyRemoving {
        var values: [String: Any]
        init(_ v: [String: Any]) { values = v }
        func removeObject(forKey defaultName: String) { values[defaultName] = nil }
    }

    /// The three keys Sparkle stores a skipped version under and its three scheduler settings are removed, nothing else.
    func testHostDefaultsAreCleared() {
        XCTAssertEqual(UpdateHost.skippedVersionKeys, ["SUSkippedVersion", "SUSkippedMajorVersion", "SUSkippedMajorSubreleaseVersion"],
                       "the stored names (SUConstants.m), not the constant names")
        XCTAssertEqual(UpdateHost.schedulerKeys, ["SUEnableAutomaticChecks", "SUScheduledCheckInterval", "SUAutomaticallyUpdate"])
        var all: [String: Any] = ["updateAutoCheck": true]
        for k in UpdateHost.skippedVersionKeys + UpdateHost.schedulerKeys { all[k] = "999" }
        let d = FakeDefaults(all)
        UpdateHost.clearHostDefaults(in: d)
        XCTAssertEqual(Array(d.values.keys), ["updateAutoCheck"])
    }

    /// Background checks never run; the helper runs its probe and the user's check, the input method only the probe.
    func testWhichChecksMayRun() {
        XCTAssertTrue(UpdateHost.helperMayPerform(.information))
        XCTAssertTrue(UpdateHost.helperMayPerform(.userInitiated))
        XCTAssertFalse(UpdateHost.helperMayPerform(.background))
        XCTAssertTrue(UpdateHost.inputMethodMayPerform(.information))
        XCTAssertFalse(UpdateHost.inputMethodMayPerform(.userInitiated))
        XCTAssertFalse(UpdateHost.inputMethodMayPerform(.background))
    }

    /// A home given through a symlink or with a trailing slash yields the real folder, so an installed copy still matches.
    func testRootsResolveTheHome() throws {
        let home = tmp.path + "/realhome"
        try FileManager.default.createDirectory(atPath: home, withIntermediateDirectories: true)
        try FileManager.default.createSymbolicLink(atPath: tmp.path + "/linkhome", withDestinationPath: home)
        for given in [tmp.path + "/linkhome", tmp.path + "/linkhome/", home + "/"] {
            XCTAssertEqual(UpdateHost.roots(home: given), ["/Library/Input Methods", home + "/Library/Input Methods"], given)
        }
        XCTAssertEqual(UpdateHost.roots(home: "/nonexistent/x/"), ["/Library/Input Methods", "/nonexistent/x/Library/Input Methods"])
        let h = try helper(in: home + "/Library/Input Methods", "善解輸入法.app")
        XCTAssertNotNil(UpdateHost.host(helper: h, roots: UpdateHost.roots(home: tmp.path + "/linkhome")))
    }

    /// A translocated helper is mapped to its original before the path check; anything else is left alone.
    func testTranslocationIsResolvedToTheOriginal() throws {
        let orig = try helper(in: root, "善解輸入法.app")
        let moved = URL(fileURLWithPath: "/private/var/folders/x/AppTranslocation/ABCD/d/善解輸入法.app/Contents/Helpers/善解更新.app")
        var asked: [URL] = []
        let resolver: (URL) -> URL? = { asked.append($0); return orig }
        XCTAssertEqual(UpdateHost.untranslocated(moved, original: resolver), orig)
        XCTAssertEqual(asked, [moved])
        XCTAssertEqual(UpdateHost.untranslocated(orig, original: { _ in XCTFail("not translocated"); return nil }), orig)
        XCTAssertNil(UpdateHost.untranslocated(moved, original: { _ in nil }), "no original: no host")
        XCTAssertNil(UpdateHost.host(helper: moved, roots: [root]), "the mount itself is never a host")
        XCTAssertEqual(UpdateHost.host(helper: try XCTUnwrap(UpdateHost.untranslocated(moved, original: resolver)), roots: [root])?.path,
                       root + "/善解輸入法.app")
    }

    func testOnlyApplicationUpdatesProceed() {
        XCTAssertTrue(UpdateHost.allowsInstall(type: "application"))
        for t in ["package", "interactive-package", "Application", ""] { XCTAssertFalse(UpdateHost.allowsInstall(type: t), t) }
    }

    private func plist(_ build: String?, feed: String? = "https://example.com/appcast.xml", key: String? = "K", id: String? = "org.example.ime") -> [String: Any] {
        var p: [String: Any] = [:]
        p["ShanjieUpdateBuild"] = build
        p["SUFeedURL"] = feed
        p["SUPublicEDKey"] = key
        p["CFBundleIdentifier"] = id
        return p
    }

    private func admit(release: Bool, signed: Bool, _ info: [String: Any]?) -> Result<UpdateHost.Admitted, UpdateHost.Refusal> {
        UpdateHost.admit(releaseBinary: release, signedInfo: { signed ? info : nil }, infoOnDisk: { info })
    }

    /// The helper that ships: the signature is checked whatever the host's Info.plist says, and the file itself is never read.
    func testAReleaseHelperNeverSkipsTheSignature() {
        for build in ["release", "test", "local", "Release", "", nil] {
            XCTAssertEqual(admit(release: true, signed: false, plist(build)), .failure(.notDeveloperID), build ?? "nil")
        }
        for signed in [plist("release"), nil] {
            _ = UpdateHost.admit(releaseBinary: true, signedInfo: { signed },
                                 infoOnDisk: { XCTFail("read a file no signature vouches for"); return nil })
        }
    }

    /// The file on disk was swapped while the signature was checked: what counts is what the signature covers.
    func testTheSignedCopyCountsNotTheFile() throws {
        for release in [true, false] {
            let a = try UpdateHost.admit(releaseBinary: release, signedInfo: { self.plist("release") },
                                         infoOnDisk: { self.plist("release", feed: "https://example.org/x", key: "OTHER", id: "org.example.other") }).get()
            XCTAssertEqual(a, .init(feed: "https://example.com/appcast.xml", bundleID: "org.example.ime", publicKey: "K"))
            XCTAssertEqual(UpdateHost.admit(releaseBinary: release, signedInfo: { self.plist("test") }, infoOnDisk: { self.plist("release") }),
                           .failure(.build), "the marker too")
        }
    }

    /// Signed or not, a release helper updates only a release build.
    func testAReleaseHelperTakesOnlyAReleaseBuild() {
        XCTAssertEqual(admit(release: true, signed: true, plist("release")),
                       .success(.init(feed: "https://example.com/appcast.xml", bundleID: "org.example.ime", publicKey: "K")))
        for build in ["test", "local", "Release", "", nil] {
            XCTAssertEqual(admit(release: true, signed: true, plist(build)), .failure(.build), build ?? "nil")
        }
    }

    /// Any other helper takes an ad-hoc update test build as well; a host that says `release` still has to be signed.
    func testATestHelperTakesTestBuildsUnsigned() {
        XCTAssertNoThrow(try admit(release: false, signed: false, plist("test")).get())
        XCTAssertNoThrow(try admit(release: false, signed: true, plist("release")).get())
        XCTAssertEqual(admit(release: false, signed: false, plist("release")), .failure(.notDeveloperID))
        for build in ["local", "Release", "", nil] {
            XCTAssertEqual(admit(release: false, signed: true, plist(build)), .failure(.build), build ?? "nil")
        }
    }

    func testAHostWithoutFeedOrIdentifierIsRefused() {
        XCTAssertEqual(admit(release: true, signed: true, plist("release", feed: nil)), .failure(.noFeed))
        XCTAssertEqual(admit(release: true, signed: true, plist("release", id: nil)), .failure(.noBundleID))
        XCTAssertEqual(admit(release: true, signed: true, plist("release", id: "")), .failure(.noBundleID))
        XCTAssertEqual(admit(release: true, signed: true, [:]), .failure(.build))
        XCTAssertEqual(admit(release: false, signed: false, nil), .failure(.notDeveloperID), "no Info.plist at all")
    }

    /// What the helper compares later: a feed, key or ID swapped on disk after the first look makes another answer, although a
    /// `Bundle` made before still gives the old values.
    func testASwappedInfoPlistIsSeenOnTheNextLook() throws {
        let app = tmp.appendingPathComponent("x.app")
        try FileManager.default.createDirectory(at: app.appendingPathComponent("Contents"), withIntermediateDirectories: true)
        func write(_ p: [String: Any]) throws {
            try PropertyListSerialization.data(fromPropertyList: p, format: .xml, options: 0).write(to: app.appendingPathComponent("Contents/Info.plist"))
        }
        func look() -> Result<UpdateHost.Admitted, UpdateHost.Refusal> {
            UpdateHost.admit(releaseBinary: false, signedInfo: { nil }, infoOnDisk: { UpdateHost.infoOnDisk(app) })
        }
        try write(plist("test"))
        let bundle = try XCTUnwrap(Bundle(url: app))
        XCTAssertEqual(bundle.infoDictionary?["SUPublicEDKey"] as? String, "K")
        let first = look()
        XCTAssertNoThrow(try first.get())
        XCTAssertEqual(look(), first, "nothing changed")
        for changed in [plist("test", key: "OTHER"), plist("test", key: nil), plist("test", feed: "https://example.org/x"), plist("test", id: "org.example.other")] {
            try write(changed)
            XCTAssertNotEqual(look(), first)
            XCTAssertEqual(bundle.infoDictionary?["SUPublicEDKey"] as? String, "K", "the cached copy would not show it")
        }
        try write(plist("test"))
        XCTAssertEqual(look(), first)
        XCTAssertNil(UpdateHost.infoOnDisk(tmp.appendingPathComponent("none.app"))?["SUFeedURL"])
    }

    // MARK: the signature checks (DeveloperID)

    private func sign(_ path: String, _ args: String...) throws {
        let p = Process()
        p.executableURL = URL(fileURLWithPath: "/usr/bin/codesign")
        p.arguments = ["--force", "--sign", "-"] + args + [path]
        p.standardError = FileHandle.nullDevice
        try p.run()
        p.waitUntilExit()
        XCTAssertEqual(p.terminationStatus, 0, path)
    }

    private static let id = "org.example.host"
    /// What an ad-hoc signature can satisfy, in place of the Developer ID requirement.
    private static let local = #"identifier "org.example.host""#

    /// An ad-hoc signed bundle with a resource and a nested bundle (its executables are scripts that are never run).
    private func signedApp(_ name: String) throws -> URL {
        func make(_ app: URL, _ id: String) throws {
            for d in ["MacOS", "Resources"] {
                try FileManager.default.createDirectory(at: app.appendingPathComponent("Contents/" + d), withIntermediateDirectories: true)
            }
            var p = plist("release", id: id)
            p["CFBundleExecutable"] = "x"
            p["CFBundlePackageType"] = "APPL"
            try PropertyListSerialization.data(fromPropertyList: p, format: .xml, options: 0).write(to: app.appendingPathComponent("Contents/Info.plist"))
            try "#!/bin/sh\nexit 1\n".write(to: app.appendingPathComponent("Contents/MacOS/x"), atomically: true, encoding: .utf8)
            try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: app.appendingPathComponent("Contents/MacOS/x").path)
            try "a".write(to: app.appendingPathComponent("Contents/Resources/r"), atomically: true, encoding: .utf8)
        }
        let app = tmp.appendingPathComponent(name + ".app"), nested = app.appendingPathComponent("Contents/Helpers/n.app")
        try make(app, Self.id)
        try make(nested, "org.example.nested")
        try sign(nested.path)
        try sign(app.path)
        return app
    }

    func testTheSignedInfoIsThatOfAnUntouchedBundle() throws {
        let app = try signedApp("ok")
        let info = try XCTUnwrap(DeveloperID.signedInfo(app, requirement: Self.local))
        XCTAssertEqual(info["SUPublicEDKey"] as? String, "K")
        XCTAssertEqual(info["ShanjieUpdateBuild"] as? String, "release")
        XCTAssertNil(DeveloperID.signedInfo(app, requirement: #"identifier "org.example.other""#), "another program")
        XCTAssertNil(DeveloperID.signedInfo(app, requirement: "not a requirement"))
        XCTAssertNil(DeveloperID.signedInfo(tmp.appendingPathComponent("none.app"), requirement: Self.local))
    }

    /// The Info.plist is replaced right after the check: the answer is still the one that was checked. A second read of the file would take the new one.
    func testTheInfoIsTheOneThatWasChecked() throws {
        let app = try signedApp("swapped")
        let url = app.appendingPathComponent("Contents/Info.plist")
        let other = try PropertyListSerialization.data(fromPropertyList: plist("test", feed: "https://example.org/x", key: "OTHER", id: Self.id),
                                                       format: .xml, options: 0)
        let info = DeveloperID.signedInfo(app, requirement: Self.local, checked: {
            XCTAssertTrue(FileManager.default.createFile(atPath: url.path, contents: other))
        })
        XCTAssertEqual(UpdateHost.infoOnDisk(app)?["SUPublicEDKey"] as? String, "OTHER", "premise: the file did change")
        XCTAssertEqual(info?["SUPublicEDKey"] as? String, "K")
        XCTAssertEqual(info?["SUFeedURL"] as? String, "https://example.com/appcast.xml")
        XCTAssertEqual(info?["ShanjieUpdateBuild"] as? String, "release")
        XCTAssertNil(DeveloperID.signedInfo(app, requirement: Self.local), "and the next look refuses it")
    }

    /// Each change after signing, the Info.plist first: `ShanjieUpdateBuild` = `test` was the way around the check.
    func testAnyChangeAfterSigningIsRefused() throws {
        for (i, file) in ["Info.plist", "Resources/r", "MacOS/x", "Helpers/n.app/Contents/MacOS/x", "Helpers/n.app/Contents/Resources/r"].enumerated() {
            let app = try signedApp("changed\(i)")
            XCTAssertNotNil(DeveloperID.signedInfo(app, requirement: Self.local), "premise")
            let url = app.appendingPathComponent("Contents/" + file)
            let old = try String(contentsOf: url, encoding: .utf8)
            let new = file == "Info.plist" ? old.replacingOccurrences(of: "<string>release</string>", with: "<string>test</string>") : old + "\n"
            XCTAssertNotEqual(old, new, "premise")
            try Data(new.utf8).write(to: url)
            XCTAssertNil(DeveloperID.signedInfo(app, requirement: Self.local), file)
        }
    }

    /// The requirement itself: an ad-hoc signature under the right identifier is not the developer's.
    func testAnAdHocSignatureIsNotDeveloperID() throws {
        let app = try signedApp("adhoc")
        for id in [Self.id, DeveloperID.hostIdentifier, DeveloperID.updaterIdentifier] {
            try sign(app.path, "--identifier", id)
            XCTAssertNotNil(DeveloperID.signedInfo(app, requirement: #"identifier "\#(id)""#), "premise: signed as \(id)")
            XCTAssertNil(DeveloperID.signedInfo(app, requirement: DeveloperID.requirement(identifier: id)), id)
        }
    }

    /// Written out again: no signature the tests can make gets as far as the certificate fields, so a part that went missing would not show.
    func testTheRequirementText() {
        XCTAssertEqual(DeveloperID.requirement(identifier: DeveloperID.hostIdentifier),
                       #"anchor apple generic and identifier "com.nyanako.inputmethod.shanjie" and certificate 1[field.1.2.840.113635.100.6.2.6] exists and certificate leaf[field.1.2.840.113635.100.6.1.13] exists and certificate leaf[subject.OU] = "2LJ882GPY8""#)
        XCTAssertEqual(DeveloperID.updaterIdentifier, "com.nyanako.inputmethod.shanjie.updater", "as scripts/build-app.sh names it")
    }

    func testAReleaseInputMethodOpensOnlyASignedUpdater() throws {
        let app = try signedApp("updater")
        XCTAssertFalse(DeveloperID.mayOpenUpdater(app, releaseBinary: true), "ad-hoc")
        var asked: [String] = []
        let check: (URL, String) -> [String: Any]? = { asked.append($1); return DeveloperID.signedInfo($0, requirement: Self.local) }
        XCTAssertTrue(DeveloperID.mayOpenUpdater(app, releaseBinary: true, check: check))
        XCTAssertEqual(asked, [DeveloperID.requirement(identifier: "com.nyanako.inputmethod.shanjie.updater")], "the updater's ID, not the input method's")
        try "b".write(to: app.appendingPathComponent("Contents/Resources/r"), atomically: true, encoding: .utf8)
        XCTAssertFalse(DeveloperID.mayOpenUpdater(app, releaseBinary: true, check: check), "changed after signing")
        XCTAssertFalse(DeveloperID.mayOpenUpdater(tmp.appendingPathComponent("none.app"), releaseBinary: true, check: check))
        XCTAssertTrue(DeveloperID.mayOpenUpdater(app, releaseBinary: false), "an ad-hoc update test build has no Team to check")
    }

    /// How this build decides, with nothing passed in: compiled with `SHANJIE_RELEASE_BUILD` (CI runs the tests once that way) an ad-hoc signature is
    /// never enough, whatever the host's Info.plist says; compiled without it an ad-hoc update test build works.
    func testWhatThisBuildEnforces() throws {
        let app = try signedApp("compiled")
        let url = app.appendingPathComponent("Contents/Info.plist")
        for build in ["test", "release", "local"] {
            var p = try XCTUnwrap(UpdateHost.infoOnDisk(app))
            p["ShanjieUpdateBuild"] = build
            p["CFBundleIdentifier"] = DeveloperID.hostIdentifier
            try PropertyListSerialization.data(fromPropertyList: p, format: .xml, options: 0).write(to: url)
            try sign(app.path)
            #if SHANJIE_RELEASE_BUILD
            XCTAssertEqual(UpdateHost.admit(app), .failure(.notDeveloperID), build)
            #else
            switch build {
            case "test": XCTAssertEqual(try? UpdateHost.admit(app).get().publicKey, "K")
            case "release": XCTAssertEqual(UpdateHost.admit(app), .failure(.notDeveloperID))
            default: XCTAssertEqual(UpdateHost.admit(app), .failure(.build))
            }
            #endif
        }
        // A host that says `release` is checked in either build, and as the input method, not as the updater.
        var p = try XCTUnwrap(UpdateHost.infoOnDisk(app)), asked: [String] = []
        p["ShanjieUpdateBuild"] = "release"
        try PropertyListSerialization.data(fromPropertyList: p, format: .xml, options: 0).write(to: url)
        XCTAssertEqual(try? UpdateHost.admit(app, check: { asked.append($1); XCTAssertEqual($0, app); return p }).get().publicKey, "K")
        XCTAssertEqual(asked, [DeveloperID.requirement(identifier: "com.nyanako.inputmethod.shanjie")])
        #if SHANJIE_RELEASE_BUILD
        XCTAssertTrue(DeveloperID.releaseBinary)
        XCTAssertFalse(DeveloperID.mayOpenUpdater(app), "ad-hoc")
        XCTAssertEqual("\(DeveloperID.developmentMark)", "")
        #else
        XCTAssertFalse(DeveloperID.releaseBinary)
        XCTAssertTrue(DeveloperID.mayOpenUpdater(app))
        let script = URL(fileURLWithPath: #filePath).deletingLastPathComponent().appendingPathComponent("../../../scripts/build-app.sh").standardized
        XCTAssertTrue(try String(contentsOf: script, encoding: .utf8).contains("UPDATER_MARK='\(DeveloperID.developmentMark)'\n"), "the packaging looks for this text")
        #endif
    }
}
