import AppKit
import XCTest
@testable import ShanjieKit
@testable import ShanjieSettingsKit

/// SHUANGPIN-SCHEME-2 (docs/spec/macos-shell.md §9.3, docs/spec/privacy.md §6): the 雙拼方案 choice and the custom scheme import, from the
/// name sanitizer and the file store up to the shell and the settings model with the real core. Every file lives in a temporary directory.
@MainActor
final class ShuangpinTests: XCTestCase {
    private var resources: URL!
    private var temp: URL!

    /// The three schemes give 你好 and ㄎㄞ on different keys (core/src/flypy/scheme.rs): Microsoft `nihk`/`kl`, GB `nihc`/`kk`, Xiaohe `nihc`/`kd`.
    static let xiaoheINI = """
        # Xiaohe Double Pinyin
        [方案]
        方案名称=小鹤双拼
        [零声母标识]
        =OO
        [声母]
        zh=V
        ch=I
        sh=U
        [韵母]
        iu=Q
        ei=W
        uan=R
        ue=T
        ve=T
        un=Y
        uo=O
        ie=P
        ong=S
        iong=S
        ai=D
        en=F
        eng=G
        ang=H
        an=J
        ing=K
        uai=K
        iang=L
        uang=L
        ou=Z
        ia=X
        ua=X
        ao=C
        ui=V
        v=V
        in=B
        iao=N
        ian=M

        """
    static let xiaoheYAML = """
        schema:
          schema_id: double_pinyin_flypy
          name: Xiaohe
        speller:
          algebra:
            - erase/^xx$/
            - derive/^([jqxy])u$/$1v/
            - xform/^([aoe])(ng)?$/$1$1$2/
            - xform/iu$/Q/
            - xform/(.)ei$/$1W/
            - xform/uan$/R/
            - xform/[uv]e$/T/
            - xform/un$/Y/
            - xform/^sh/U/
            - xform/^ch/I/
            - xform/^zh/V/
            - xform/uo$/O/
            - xform/ie$/P/
            - xform/i?ong$/S/
            - xform/ing$|uai$/K/
            - xform/(.)ai$/$1D/
            - xform/(.)en$/$1F/
            - xform/(.)eng$/$1G/
            - xform/[iu]ang$/L/
            - xform/(.)ang$/$1H/
            - xform/ian$/M/
            - xform/(.)an$/$1J/
            - xform/(.)ou$/$1Z/
            - xform/[iu]a$/X/
            - xform/iao$/N/
            - xform/(.)ao$/$1C/
            - xform/ui$/V/
            - xform/in$/B/
            - xlit/QWRTYUIOPSDFGHJKLZXCVBNM/qwrtyuiopsdfghjklzxcvbnm/

        """
    static let xiaoheJSON = #"{"rawID":"xiaohe","rawTitle":"Xiaohe","initials":{"zh":"v","ch":"i","sh":"u"},"finals":{"iu":"q","ei":"w","uan":"r","ue":"t","ve":"t","un":"y","uo":"o","ie":"p","ong":"s","iong":"s","ai":"d","en":"f","eng":"g","ang":"h","an":"j","ing":"k","uai":"k","iang":"l","uang":"l","ou":"z","ia":"x","ua":"x","ao":"c","ui":"v","v":"v","in":"b","iao":"n","ian":"m"},"nullOnset":"finalInitialOrVerbatimDigraph"}"#

    override func setUp() async throws {
        let fm = FileManager.default
        temp = fm.temporaryDirectory.appendingPathComponent("shanjie-shuangpin-\(UUID().uuidString)", isDirectory: true)
        try fm.createDirectory(at: temp, withIntermediateDirectories: true)
        let res = temp.appendingPathComponent("res", isDirectory: true)
        try fm.createDirectory(at: res, withIntermediateDirectories: true)
        let lex = TestData.repo.appendingPathComponent("data/lexicon", isDirectory: true)
        for name in ["bopomola-data.txt", "overlay-add.tsv", "sandhi-add.tsv", "names-add.tsv", "demote.tsv", "variant-order.tsv", "rerank-protect.tsv"] {
            try fm.createSymbolicLink(at: res.appendingPathComponent(name), withDestinationURL: lex.appendingPathComponent(name))
        }
        resources = res
    }

    override func tearDown() async throws {
        if let temp { try? FileManager.default.removeItem(at: temp) }
    }

    private func write(_ text: String, _ name: String) throws -> URL {
        let url = temp.appendingPathComponent(name)
        try Data(text.utf8).write(to: url)
        return url
    }

    private func makeShell(layout: String? = "flypy", store: ShuangpinStore = MemoryShuangpinStore(), files: ShuangpinFileStore? = nil,
                           builder: PackBuilder = ImmediatePackBuilder(), acg: AcgPackStore = MemoryAcgPackStore()) -> Shell {
        let shell = Shell(resources: resources, panel: FakePanel(), isSecureInput: { false }, layoutStore: MemoryLayoutStore(layout),
                          learningDirectory: nil, dialogs: FakeDialogs(), demoteStore: MemoryDemoteStore(), predictionStore: MemoryPredictionStore(),
                          abbreviationStore: MemoryAbbreviationStore(), englishStore: MemoryEnglishStore(overwrite: true), acgPackStore: acg,
                          quotePackStore: MemoryQuotePackStore(), glassTintStore: MemoryGlassTintStore(), candidateOrientationStore: MemoryCandidateOrientationStore(),
                          rerankStore: MemoryRerankStore(), rerankRunner: HeldRerankRunner(), profileModeStore: MemoryProfileModeStore(),
                          appProfileStore: MemoryAppProfileStore(), packBuilder: builder, spacingStore: MemorySpacingStore(),
                          shuangpinStore: store, shuangpinFileStore: files)
        XCTAssertNotNil(shell.engine)
        return shell
    }

    /// What `keys` compose to, then discarded.
    private func typed(_ c: Controller, _ keys: String) -> String {
        c.type(keys)
        let marked = c.client.marked
        c.press(Keys.esc)
        return marked
    }

    private static func data(_ s: String) -> ShuangpinSchemeData { ShuangpinSchemeData(Array(s.utf8)) }

    // MARK: the name sanitizer

    func testNameSanitizer() {
        let S = ShuangpinNameSanitizer.self
        XCTAssertEqual(S.sanitize("xiaohe.ini"), "xiaohe.ini")
        XCTAssertEqual(S.sanitize("/a/b/Downloads/xiaohe.yaml"), "xiaohe.yaml", "basename only")
        XCTAssertEqual(S.sanitize("d\\e\\flypy.json"), "flypy.json", "backslash separators too")
        XCTAssertEqual(S.sanitize("dir/"), S.fallback)
        XCTAssertEqual(S.sanitize("abc\u{202E}lmth.exe"), "abclmth.exe", "BiDi override dropped")
        XCTAssertEqual(S.sanitize("a\u{2066}b\u{2069}\u{061C}\u{200E}\u{200F}c"), "abc")
        XCTAssertEqual(S.sanitize("line\u{2028}one\u{2029}two"), "lineonetwo")
        XCTAssertEqual(S.sanitize("\u{FEFF}zero\u{200B}\u{200C}\u{2060}\u{00AD}width"), "zerowidth")
        XCTAssertEqual(S.sanitize("\u{0007} \u{0085}  name  \u{001B}\n"), "name", "controls stripped before trimming")
        XCTAssertEqual(S.sanitize("."), S.fallback)
        XCTAssertEqual(S.sanitize(".."), S.fallback)
        XCTAssertEqual(S.sanitize("  \u{200B} "), S.fallback)
        XCTAssertEqual(S.sanitize(nil), S.fallback)
        XCTAssertEqual(S.sanitize(""), S.fallback)
        // NFD from the file system is shown composed.
        XCTAssertEqual(S.sanitize("cafe\u{0301}.ini"), "caf\u{00E9}.ini")
        // Over 64 scalars: cut on a character boundary, with the ellipsis inside the cap.
        let long = S.sanitize(String(repeating: "雙", count: 100))
        XCTAssertEqual(long.unicodeScalars.count, 64)
        XCTAssertTrue(long.hasSuffix("…"))
        let toned = "👍🏽"  // 2 scalars, one character
        let emoji = S.sanitize(String(repeating: toned, count: 40))
        XCTAssertEqual(emoji, String(repeating: toned, count: 31) + "…", "cut between characters, not inside one")
        let nfd = S.sanitize(String(repeating: "e\u{0301}", count: 70))
        XCTAssertEqual(nfd.unicodeScalars.count, 64)
        // A 100 KB name is scanned only so far.
        let huge = S.sanitize(String(repeating: "a", count: 100_000) + "/tail.ini")
        XCTAssertEqual(huge.unicodeScalars.count, 64, "the separator past the scan bound is not seen")
        XCTAssertEqual(S.sanitize(String(repeating: "/", count: 5000) + "x"), S.fallback)
    }

    /// Characters that show nothing are dropped, so a name made of them alone is the fallback, not a blank.
    func testNameSanitizerDropsInvisibleCharacters() {
        let S = ShuangpinNameSanitizer.self
        XCTAssertEqual(S.sanitize("a\u{180E}b\u{2061}c\u{2064}d"), "abcd")
        let invisible = [0x180E, 0x200D, 0xE0000, 0xE0001, 0xE0020, 0xE007F] + Array(0x2061...0x2064) + Array(0x206A...0x206F) + Array(0xFFF9...0xFFFB)
        for value in invisible {
            let c = String(UnicodeScalar(UInt32(value))!)
            XCTAssertEqual(S.sanitize(c), S.fallback, String(value, radix: 16))
            XCTAssertEqual(S.sanitize("a\(c)b"), "ab", String(value, radix: 16))
        }
        // The neighbours of those ranges are ordinary characters.
        for value in [0x180D, 0x2070, 0xFFFC, 0xE0100] as [UInt32] {
            let c = String(UnicodeScalar(value)!)
            XCTAssertEqual(S.sanitize("a\(c)b"), "a\(c)b", String(value, radix: 16))
        }
    }

    func testRandomNamesComeOutClean() {
        let seed: UInt64 = 0x5EED_CFC0_0003_0001
        var r = Xorshift64(seed: seed)
        let S = ShuangpinNameSanitizer.self
        let ranges: [ClosedRange<UInt32>] = [0x00...0x9F, 0x300...0x36F, 0x2000...0x206F, 0xFE00...0xFEFF, 0xFFF0...0xFFFF, 0x4E00...0x9FFF, 0xAC00...0xD7A3,
                                             0x0900...0x0DFF, 0x1F1E6...0x1F6FF, 0xE0000...0xE007F, 0x00...0x10FFFF]
        let picks: [UInt32] = [0x2F, 0x5C, 0x2E, 0x20, 0x3000, 0x200D, 0x202E, 0x2066, 0x61C, 0x180E, 0xFEFF, 0xAD, 0x61, 0x301]
        let banned = Set(([0x00...0x1F, 0x7F...0x9F, 0x200B...0x200F, 0x2028...0x202E, 0x2060...0x2064, 0x2066...0x206F, 0xFFF9...0xFFFB,
                           0xE0000...0xE007F] as [ClosedRange<UInt32>]).joined()).union([0xAD, 0x61C, 0x180E, 0xFEFF, 0x2F, 0x5C])
        var named = 0, cut = 0
        for round in 0..<10_000 {
            var raw = String.UnicodeScalarView()
            for _ in 0..<r.below(201) {
                let range = r.pick(ranges)
                let v = r.below(8) == 0 ? r.pick(picks) : range.lowerBound + UInt32(r.below(Int(range.upperBound - range.lowerBound) + 1))
                if let c = UnicodeScalar(v) { raw.append(c) }
            }
            let out = S.sanitize(String(raw)), at = "seed \(seed) round \(round)"
            XCTAssertFalse(out.isEmpty || out == "." || out == "..", at)
            XCTAssertLessThanOrEqual(out.unicodeScalars.count, 64, at)
            XCTAssertFalse(out.unicodeScalars.contains { banned.contains($0.value) }, at)
            XCTAssertEqual(S.sanitize(out), out, "\(at): not stable")
            named += out == S.fallback ? 0 : 1
            cut += out.hasSuffix("…") ? 1 : 0
        }
        XCTAssertGreaterThan(named, 5_000)
        XCTAssertGreaterThan(cut, 300)
    }

    // MARK: the file store

    func testDiskStoreRoundTripPermissionsAndDelete() throws {
        let dir = temp.appendingPathComponent("shanjie-schemes")
        let store = DiskShuangpinFileStore(directory: dir)
        XCTAssertNil(store.load())
        XCTAssertTrue(store.delete(), "nothing to delete is a success")
        XCTAssertFalse(FileManager.default.fileExists(atPath: dir.path), "delete does not create the directory")
        let data = Self.data(Self.xiaoheINI)
        XCTAssertTrue(store.save(data))
        XCTAssertEqual(store.load(), data)
        let dirMode = try XCTUnwrap(FileManager.default.attributesOfItem(atPath: dir.path)[.posixPermissions] as? Int)
        XCTAssertEqual(dirMode & 0o777, 0o700)
        let file = dir.appendingPathComponent(DiskShuangpinFileStore.fileName)
        let fileMode = try XCTUnwrap(FileManager.default.attributesOfItem(atPath: file.path)[.posixPermissions] as? Int)
        XCTAssertEqual(fileMode & 0o777, 0o600)
        XCTAssertFalse(FileManager.default.fileExists(atPath: dir.appendingPathComponent(DiskShuangpinFileStore.tempName).path))
        // A loose directory is tightened on save.
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: dir.path)
        XCTAssertTrue(store.save(data))
        XCTAssertEqual((try FileManager.default.attributesOfItem(atPath: dir.path)[.posixPermissions] as? Int).map { $0 & 0o777 }, 0o700)
        // delete removes the file and a stale temporary file.
        try Data("x".utf8).write(to: dir.appendingPathComponent(DiskShuangpinFileStore.tempName))
        XCTAssertTrue(store.delete())
        XCTAssertFalse(FileManager.default.fileExists(atPath: file.path))
        XCTAssertFalse(FileManager.default.fileExists(atPath: dir.appendingPathComponent(DiskShuangpinFileStore.tempName).path))
        XCTAssertNil(store.load())
    }

    func testDiskStoreSizeBounds() throws {
        let dir = temp.appendingPathComponent("shanjie-schemes")
        let store = DiskShuangpinFileStore(directory: dir)
        XCTAssertFalse(store.save(ShuangpinSchemeData([])), "0 bytes refused")
        XCTAssertFalse(store.save(ShuangpinSchemeData([UInt8](repeating: 0x61, count: 65537))), "65537 bytes refused")
        let max = ShuangpinSchemeData([UInt8](repeating: 0x61, count: 65536))
        XCTAssertTrue(store.save(max))
        XCTAssertEqual(store.load(), max, "65536 bytes accepted")
        let file = dir.appendingPathComponent(DiskShuangpinFileStore.fileName)
        try Data().write(to: file)
        XCTAssertNil(store.load(), "an empty file is refused")
        try Data(repeating: 0x61, count: 65537).write(to: file)
        XCTAssertNil(store.load(), "an oversized file is refused")
    }

    func testDiskStoreRefusesLinksAndFifos() throws {
        let fm = FileManager.default
        let victim = temp.appendingPathComponent("victim.txt")
        try Data("victim".utf8).write(to: victim)
        // The directory itself a link: refused for load, save and delete.
        let real = temp.appendingPathComponent("real-dir")
        try fm.createDirectory(at: real, withIntermediateDirectories: true)
        let linkedDir = temp.appendingPathComponent("linked-schemes")
        try fm.createSymbolicLink(at: linkedDir, withDestinationURL: real)
        let viaLink = DiskShuangpinFileStore(directory: linkedDir)
        XCTAssertFalse(viaLink.save(Self.data(Self.xiaoheINI)))
        XCTAssertNil(viaLink.load())
        XCTAssertFalse(viaLink.delete())
        XCTAssertEqual(try fm.contentsOfDirectory(atPath: real.path), [], "nothing was written through the link")

        let dir = temp.appendingPathComponent("shanjie-schemes")
        let store = DiskShuangpinFileStore(directory: dir)
        XCTAssertTrue(store.save(Self.data(Self.xiaoheINI)))
        let file = dir.appendingPathComponent(DiskShuangpinFileStore.fileName)
        // The scheme file a link: never followed on load; save replaces the link, not its target.
        try fm.removeItem(at: file)
        try fm.createSymbolicLink(at: file, withDestinationURL: victim)
        XCTAssertNil(store.load())
        XCTAssertTrue(store.save(Self.data(Self.xiaoheINI)))
        XCTAssertEqual(try String(contentsOf: victim, encoding: .utf8), "victim")
        XCTAssertNil(try? fm.destinationOfSymbolicLink(atPath: file.path), "the link was replaced by a regular file")
        // The temporary file a link: removed, never written through.
        try fm.createSymbolicLink(at: dir.appendingPathComponent(DiskShuangpinFileStore.tempName), withDestinationURL: victim)
        XCTAssertTrue(store.save(Self.data(Self.xiaoheJSON)))
        XCTAssertEqual(try String(contentsOf: victim, encoding: .utf8), "victim")
        XCTAssertEqual(store.load(), Self.data(Self.xiaoheJSON))
        // A FIFO in the file's place: refused at once, without blocking on a writer.
        try fm.removeItem(at: file)
        XCTAssertEqual(mkfifo(file.path, 0o600), 0)
        let start = Date()
        XCTAssertNil(store.load())
        XCTAssertLessThan(Date().timeIntervalSince(start), 2)
        XCTAssertTrue(store.delete())
    }

    // MARK: the importer

    func testImporterAcceptsRegularFilesAndLinksAndRefusesTheRest() throws {
        for (text, name) in [(Self.xiaoheINI, "xiaohe.ini"), (Self.xiaoheYAML, "double_pinyin_flypy.schema.yaml"), (Self.xiaoheJSON, "xiaohe.json")] {
            let url = try write(text, name)
            guard case .ok(let data) = ShuangpinImporter.read(url) else { return XCTFail("\(name) was refused") }
            XCTAssertEqual(data, Self.data(text))
        }
        let target = try write(Self.xiaoheINI, "target.ini")
        let link = temp.appendingPathComponent("link.ini")
        try FileManager.default.createSymbolicLink(at: link, withDestinationURL: target)
        guard case .ok = ShuangpinImporter.read(link) else { return XCTFail("a link to a regular file was refused") }

        func failure(_ url: URL) -> ShuangpinImportFailure? {
            if case .failed(let f) = ShuangpinImporter.read(url) { return f }
            return nil
        }
        let fifo = temp.appendingPathComponent("pipe.ini")
        XCTAssertEqual(mkfifo(fifo.path, 0o600), 0)
        let start = Date()
        XCTAssertEqual(failure(fifo), .unreadable)
        XCTAssertLessThan(Date().timeIntervalSince(start), 2, "a FIFO did not block")
        XCTAssertEqual(failure(temp), .unreadable, "a directory")
        XCTAssertEqual(failure(temp.appendingPathComponent("missing.ini")), .unreadable)
        XCTAssertEqual(failure(try write("", "empty.ini")), .size)
        let big = temp.appendingPathComponent("big.ini")
        try Data(repeating: 0x23, count: 65537).write(to: big)
        XCTAssertEqual(failure(big), .size)
        XCTAssertEqual(failure(try write("{\"format\":\"nothing\"}", "bad.json")), .invalid)
        XCTAssertEqual(failure(try write("[未知区段]\nx=y\n", "bad.ini")), .invalid, "an unknown INI section")

        // readBounded keeps the failure kind: a read error (read(2) on a directory fails with EISDIR) is .unreadable,
        // an empty file is .size.
        let dirFD = open(temp.path, O_RDONLY | O_CLOEXEC)
        XCTAssertGreaterThanOrEqual(dirFD, 0)
        defer { close(dirFD) }
        guard case .failed(.unreadable) = ShuangpinImporter.readBounded(dirFD) else { return XCTFail("a read error was not .unreadable") }
        let emptyFD = open(try write("", "empty2.ini").path, O_RDONLY | O_CLOEXEC)
        XCTAssertGreaterThanOrEqual(emptyFD, 0)
        defer { close(emptyFD) }
        guard case .failed(.size) = ShuangpinImporter.readBounded(emptyFD) else { return XCTFail("an empty file was not .size") }
    }

    /// The file changes between the size check and the read: what was read decides.
    func testReadBoundedSeesAFileThatGrewOrShrank() throws {
        for (name, change) in [("grown", { (fd: Int32) in _ = pwrite(fd, "a", 1, 65_536) }), ("emptied", { ftruncate($0, 0) })] {
            let url = temp.appendingPathComponent("\(name).ini")
            try Data(repeating: 0x61, count: 65_536).write(to: url)
            let fd = open(url.path, O_RDONLY | O_CLOEXEC), other = open(url.path, O_WRONLY | O_CLOEXEC)
            defer { close(fd); close(other) }
            change(other)
            guard case .failed(.size) = ShuangpinImporter.readBounded(fd) else { return XCTFail(name) }
        }
    }

    func testRandomSizesAreReadWholeOrRefused() throws {
        let seed: UInt64 = 0x5EED_CFC0_0003_0002
        var r = Xorshift64(seed: seed)
        let url = temp.appendingPathComponent("random.bin")
        let pool = (0..<71_000).map { _ in UInt8(r.below(256)) }
        var taken = 0, refused = 0
        for round in 0..<200 {
            let size = r.below(3) == 0 ? r.below(70_000) : r.pick([0, 1, 65_535, 65_536, 65_537, 65_538])
            let bytes = Array(pool[r.below(1_000)...].prefix(size))
            try Data(bytes).write(to: url)
            let fd = open(url.path, O_RDONLY | O_CLOEXEC)
            defer { close(fd) }
            let at = "seed \(seed) round \(round), \(size) bytes"
            switch ShuangpinImporter.readBounded(fd) {
            case .ok(let data):
                taken += 1
                XCTAssertTrue((1...65_536).contains(size), at)
                XCTAssertTrue(data.bytes == bytes, "\(at): other bytes")
            case .failed(let f):
                refused += 1
                XCTAssertEqual(f, .size, at)
                XCTAssertFalse((1...65_536).contains(size), at)
            }
        }
        XCTAssertGreaterThan(taken, 50)
        XCTAssertGreaterThan(refused, 30)
    }

    func testDiskStoreNeverWritesThroughAHardLink() throws {
        let dir = temp.appendingPathComponent("shanjie-schemes")
        let store = DiskShuangpinFileStore(directory: dir)
        XCTAssertTrue(store.save(Self.data(Self.xiaoheINI)))
        let file = dir.appendingPathComponent(DiskShuangpinFileStore.fileName), elsewhere = temp.appendingPathComponent("elsewhere.ini")
        XCTAssertEqual(link(file.path, elsewhere.path), 0)
        XCTAssertTrue(store.save(Self.data(Self.xiaoheJSON)))
        XCTAssertEqual(try Data(contentsOf: elsewhere), Data(Self.xiaoheINI.utf8))
        XCTAssertEqual(store.load(), Self.data(Self.xiaoheJSON))
        var st = stat()
        XCTAssertEqual(lstat(file.path, &st), 0)
        XCTAssertEqual(st.st_nlink, 1)
        XCTAssertEqual(st.st_mode & 0o777, 0o600)
    }

    func testDiskStoreWithUnreadableFilesOrFoldersInTheWay() throws {
        let fm = FileManager.default
        let dir = temp.appendingPathComponent("shanjie-schemes")
        let store = DiskShuangpinFileStore(directory: dir)
        let old = Self.data(Self.xiaoheINI)
        XCTAssertTrue(store.save(old))
        let file = dir.appendingPathComponent(DiskShuangpinFileStore.fileName)
        // A folder with something in it where the temporary file goes: the save fails and the old file stays.
        let inTheWay = dir.appendingPathComponent(DiskShuangpinFileStore.tempName)
        try fm.createDirectory(at: inTheWay.appendingPathComponent("inside"), withIntermediateDirectories: true)
        XCTAssertFalse(store.save(Self.data(Self.xiaoheJSON)))
        XCTAssertEqual(store.load(), old)
        try fm.removeItem(at: inTheWay)
        if geteuid() != 0 {
            XCTAssertEqual(chmod(file.path, 0), 0)
            XCTAssertNil(store.load())
        }
        try fm.removeItem(at: file)
        try fm.createDirectory(at: file, withIntermediateDirectories: true)
        XCTAssertNil(store.load())
    }

    func testAnImportThatCannotBeSavedChangesNothing() throws {
        let files = MemoryShuangpinFileStore()
        let store = MemoryShuangpinStore()
        let shell = makeShell(store: store, files: files)
        XCTAssertNil(shell.importShuangpinCustom(Self.data(Self.xiaoheINI), name: "first.ini"))
        files.failSave = true
        XCTAssertEqual(shell.importShuangpinCustom(Self.data(Self.xiaoheJSON), name: "second.json"), .save)
        XCTAssertEqual(files.stored, Self.data(Self.xiaoheINI))
        XCTAssertEqual(shell.shuangpinScheme, .custom)
        XCTAssertEqual(shell.shuangpinCustomName, "first.ini")
        XCTAssertEqual(store.shuangpinScheme, "custom")
        XCTAssertEqual(store.shuangpinCustomName, "first.ini")
    }

    func testFailedImportLeavesTheStoredSchemeAlone() throws {
        let files = DiskShuangpinFileStore(directory: temp.appendingPathComponent("shanjie-schemes"))
        let store = MemoryShuangpinStore()
        let shell = makeShell(store: store, files: files)
        let model = SettingsModel(shell: shell)
        XCTAssertTrue(runImport(model, try write(Self.xiaoheINI, "xiaohe.ini")))
        let before = files.load()
        for url in [try write("garbage", "bad.json"), temp.appendingPathComponent("missing.yaml")] {
            XCTAssertFalse(runImport(model, url))
            XCTAssertNotNil(model.shuangpinError)
            XCTAssertEqual(files.load(), before, "the stored scheme was touched")
            XCTAssertEqual(shell.shuangpinScheme, .custom)
            XCTAssertEqual(model.shuangpinCustomName, "xiaohe.ini")
        }
    }

    /// Runs one import through the settings model and waits for it.
    private func runImport(_ model: SettingsModel, _ url: URL) -> Bool {
        var result: Bool?
        XCTAssertTrue(model.importShuangpinCustom(from: url) { result = $0 })
        XCTAssertTrue(spin(timeout: 10) { result != nil }, "the import never came back")
        XCTAssertFalse(model.shuangpinImportBusy)
        return result ?? false
    }

    // MARK: the shell and the settings model with the real core

    func testDefaultIsMicrosoftAndTheThreeSchemesDiffer() throws {
        let files = MemoryShuangpinFileStore()
        let store = MemoryShuangpinStore()
        let shell = makeShell(store: store, files: files)
        let c = Controller(shell)
        c.session.activate()
        let model = SettingsModel(shell: shell)
        XCTAssertEqual(shell.shuangpinScheme, .microsoft)
        XCTAssertEqual(model.shuangpinScheme, .microsoft)
        XCTAssertFalse(model.hasCustomShuangpin)
        XCTAssertNil(model.shuangpinCustomName)
        XCTAssertTrue(model.showsShuangpinScheme)

        XCTAssertEqual(typed(c, "nihk"), "你好")
        let kai = typed(c, "kl")
        XCTAssertFalse(kai.isEmpty)
        XCTAssertNotEqual(typed(c, "nihc"), "你好")
        XCTAssertNotEqual(typed(c, "kk"), kai)

        model.selectShuangpinScheme(.gb)
        XCTAssertEqual(store.shuangpinScheme, "gb")
        XCTAssertEqual(model.shuangpinScheme, .gb)
        XCTAssertEqual(typed(c, "nihc"), "你好")
        XCTAssertEqual(typed(c, "kk"), kai)
        XCTAssertNotEqual(typed(c, "nihk"), "你好")

        XCTAssertNil(shell.importShuangpinCustom(Self.data(Self.xiaoheINI), name: "xiaohe.ini"))
        XCTAssertEqual(typed(c, "kd"), kai)
        XCTAssertEqual(typed(c, "nihc"), "你好")
        XCTAssertNotEqual(typed(c, "kk"), kai)
        XCTAssertNotEqual(typed(c, "kl"), kai)

        model.selectShuangpinScheme(.microsoft)
        XCTAssertEqual(store.shuangpinScheme, "microsoft")
        XCTAssertEqual(typed(c, "kl"), kai)
    }

    func testGBPersistsAcrossRebuildsAndPackSwaps() throws {
        let store = MemoryShuangpinStore(scheme: "gb")
        let builder = HeldPackBuilder()
        let acg = MemoryAcgPackStore()
        let shell = makeShell(store: store, builder: builder, acg: acg)
        let c = Controller(shell)
        c.session.activate()
        XCTAssertEqual(shell.shuangpinScheme, .gb)
        XCTAssertEqual(typed(c, "nihc"), "你好", "a new engine got the stored scheme")
        // A layout round trip switches the engine in place.
        c.session.perform(.layout(.standard))
        c.session.perform(.layout(.flypy))
        XCTAssertEqual(typed(c, "nihc"), "你好")
        // A background pack swap: the new engine is set up when it takes over.
        weak var before = shell.engine
        shell.setAcgPack(false)
        builder.complete()
        XCTAssertFalse(shell.engine === before, "the pack swap did not install a new engine")
        XCTAssertEqual(typed(c, "nihc"), "你好")
        XCTAssertNotEqual(typed(c, "nihk"), "你好")
    }

    func testImportSwitchBackAndReset() throws {
        let dir = temp.appendingPathComponent("shanjie-schemes")
        let files = DiskShuangpinFileStore(directory: dir)
        let store = MemoryShuangpinStore()
        let shell = makeShell(store: store, files: files)
        let c = Controller(shell)
        c.session.activate()
        let model = SettingsModel(shell: shell)
        let kai = typed(c, "kl")
        for (text, name) in [(Self.xiaoheYAML, "double_pinyin_flypy.schema.yaml"), (Self.xiaoheJSON, "xiaohe.json"), (Self.xiaoheINI, "/tmp/\u{202E}xiaohe.ini")] {
            let url = try write(text, (name as NSString).lastPathComponent)
            XCTAssertTrue(runImport(model, url), "\(name) was not imported")
            XCTAssertNil(model.shuangpinError)
            XCTAssertEqual(model.shuangpinScheme, .custom)
            XCTAssertTrue(model.hasCustomShuangpin)
            XCTAssertEqual(model.shuangpinCustomName, ShuangpinNameSanitizer.sanitize(url.lastPathComponent))
            XCTAssertEqual(typed(c, "kd"), kai, "\(name) is not live")
        }
        XCTAssertEqual(model.shuangpinCustomName, "xiaohe.ini", "the BiDi control was dropped")
        XCTAssertEqual(store.shuangpinScheme, "custom")
        XCTAssertEqual(store.shuangpinCustomName, "xiaohe.ini")
        XCTAssertFalse((store.raw.values.compactMap { $0 as? String }).contains { $0.contains("/") }, "a path was stored")

        // To a built-in and back: the file and the name stay.
        model.selectShuangpinScheme(.microsoft)
        XCTAssertEqual(typed(c, "kl"), kai)
        XCTAssertTrue(model.hasCustomShuangpin)
        XCTAssertEqual(model.shuangpinCustomName, "xiaohe.ini")
        XCTAssertNotNil(files.load())
        model.selectShuangpinScheme(.custom)
        XCTAssertEqual(model.shuangpinScheme, .custom)
        XCTAssertEqual(typed(c, "kd"), kai)

        // 恢復預設: the file and the name go, Microsoft is back.
        model.resetShuangpinScheme()
        XCTAssertNil(model.shuangpinError)
        XCTAssertEqual(model.shuangpinScheme, .microsoft)
        XCTAssertFalse(model.hasCustomShuangpin)
        XCTAssertNil(model.shuangpinCustomName)
        XCTAssertNil(store.shuangpinScheme)
        XCTAssertNil(store.shuangpinCustomName)
        XCTAssertNil(files.load())
        XCTAssertFalse(FileManager.default.fileExists(atPath: dir.appendingPathComponent(DiskShuangpinFileStore.fileName).path))
        XCTAssertEqual(typed(c, "kl"), kai)

        // A fresh shell over the same stores sees no custom scheme.
        let again = makeShell(store: store, files: files)
        XCTAssertFalse(again.hasCustomShuangpin)
    }

    func testImportWhileAnotherLayoutAppliesWhenSwitchingTo雙拼() throws {
        let files = MemoryShuangpinFileStore()
        let store = MemoryShuangpinStore()
        let shell = makeShell(layout: "standard", store: store, files: files)
        let model = SettingsModel(shell: shell)
        XCTAssertFalse(model.showsShuangpinScheme, "the scheme controls hide outside 雙拼")
        XCTAssertTrue(runImport(model, try write(Self.xiaoheINI, "xiaohe.ini")))
        XCTAssertEqual(store.shuangpinScheme, "custom")
        let c = Controller(shell)
        c.session.activate()
        c.session.perform(.layout(.flypy))
        XCTAssertTrue(model.showsShuangpinScheme)
        XCTAssertEqual(model.shuangpinScheme, .custom)
        XCTAssertEqual(typed(c, "nihc"), "你好")
        model.selectLayout(.pinyin)
        XCTAssertFalse(model.showsShuangpinScheme)
        model.selectLayout(.eten)
        XCTAssertFalse(model.showsShuangpinScheme)
    }

    func testSingleFlightImport() throws {
        let files = MemoryShuangpinFileStore()
        let shell = makeShell(files: files)
        let model = SettingsModel(shell: shell)
        let url = try write(Self.xiaoheINI, "xiaohe.ini")
        var results: [Bool] = []
        XCTAssertTrue(model.importShuangpinCustom(from: url) { results.append($0) })
        XCTAssertTrue(model.shuangpinImportBusy)
        XCTAssertFalse(model.importShuangpinCustom(from: url) { results.append($0) }, "a second import started while one ran")
        XCTAssertTrue(spin(timeout: 10) { !results.isEmpty })
        XCTAssertEqual(results, [true])
        // A cancelled read is dropped when it comes back.
        model.resetShuangpinScheme()
        XCTAssertTrue(model.importShuangpinCustom(from: url) { results.append($0) })
        model.cancelShuangpinImport()
        XCTAssertFalse(model.shuangpinImportBusy)
        _ = spin(timeout: 0.5)
        XCTAssertEqual(results, [true], "the cancelled import was applied")
        XCTAssertNil(files.stored)
        XCTAssertEqual(model.shuangpinScheme, .microsoft)
    }

    func testMissingOrCorruptFileFailsClosed() throws {
        // Startup with the custom scheme chosen and no file.
        let store = MemoryShuangpinStore(scheme: "custom", customName: "x.ini")
        let shell = makeShell(store: store, files: MemoryShuangpinFileStore())
        let model = SettingsModel(shell: shell)
        XCTAssertEqual(shell.shuangpinScheme, .microsoft)
        XCTAssertEqual(model.shuangpinScheme, .microsoft)
        XCTAssertFalse(model.hasCustomShuangpin)
        XCTAssertNil(model.shuangpinCustomName)
        let c = Controller(shell)
        c.session.activate()
        XCTAssertEqual(typed(c, "nihk"), "你好", "the engine is on Microsoft")

        // Startup with a corrupt file (right size, not a scheme).
        let corrupt = MemoryShuangpinFileStore(Self.data("[声母]\nnot a scheme\n"))
        let bad = makeShell(store: MemoryShuangpinStore(scheme: "custom"), files: corrupt)
        XCTAssertEqual(bad.shuangpinScheme, .microsoft)
        XCTAssertFalse(bad.hasCustomShuangpin)

        // Deleted before a pack swap: the new engine falls back, and the settings window hears of it.
        let dir = temp.appendingPathComponent("shanjie-schemes")
        let files = DiskShuangpinFileStore(directory: dir)
        XCTAssertTrue(files.save(Self.data(Self.xiaoheINI)))
        let builder = HeldPackBuilder()
        let swapping = makeShell(store: MemoryShuangpinStore(scheme: "custom", customName: "xiaohe.ini"), files: files, builder: builder)
        XCTAssertEqual(swapping.shuangpinScheme, .custom)
        XCTAssertTrue(swapping.hasCustomShuangpin)
        let swapModel = SettingsModel(shell: swapping)
        XCTAssertEqual(swapModel.shuangpinScheme, .custom)
        try FileManager.default.removeItem(at: dir.appendingPathComponent(DiskShuangpinFileStore.fileName))
        swapping.setAcgPack(false)
        builder.complete()
        XCTAssertEqual(swapping.shuangpinScheme, .microsoft)
        XCTAssertFalse(swapping.hasCustomShuangpin)
        XCTAssertTrue(spin(timeout: 2) { swapModel.shuangpinScheme == .microsoft && !swapModel.hasCustomShuangpin }, "the window kept showing 自訂")
        let sc = Controller(swapping)
        sc.session.activate()
        XCTAssertEqual(typed(sc, "nihk"), "你好")

        // Choosing 自訂 when the file went away meanwhile.
        XCTAssertTrue(files.save(Self.data(Self.xiaoheINI)))
        swapModel.selectShuangpinScheme(.custom)
        XCTAssertEqual(swapModel.shuangpinScheme, .custom)
        try FileManager.default.removeItem(at: dir.appendingPathComponent(DiskShuangpinFileStore.fileName))
        swapModel.selectShuangpinScheme(.gb)
        swapModel.selectShuangpinScheme(.custom)
        XCTAssertEqual(swapModel.shuangpinScheme, .microsoft)
        XCTAssertFalse(swapModel.hasCustomShuangpin)
        XCTAssertEqual(typed(sc, "nihk"), "你好")
    }

    func testTamperedPreferencesFailClosed() throws {
        // A number where the name should be, and the custom choice without a file.
        let store = MemoryShuangpinStore(scheme: "custom", customName: NSNumber(value: 7))
        let shell = makeShell(store: store, files: MemoryShuangpinFileStore())
        XCTAssertEqual(shell.shuangpinScheme, .microsoft)
        XCTAssertNil(shell.shuangpinCustomName)
        // A number for the scheme, and an unknown scheme.
        XCTAssertEqual(makeShell(store: MemoryShuangpinStore(scheme: NSNumber(value: 1))).shuangpinScheme, .microsoft)
        XCTAssertEqual(makeShell(store: MemoryShuangpinStore(scheme: "xiaohe")).shuangpinScheme, .microsoft)
        // A file with a tampered name: shown sanitized, never as a path.
        let files = MemoryShuangpinFileStore(Self.data(Self.xiaoheINI))
        let named = makeShell(store: MemoryShuangpinStore(scheme: "custom", customName: "/etc/\u{202E}passwd\n"), files: files)
        XCTAssertEqual(named.shuangpinScheme, .custom)
        XCTAssertEqual(named.shuangpinCustomName, "passwd")
        let numbered = makeShell(store: MemoryShuangpinStore(scheme: "custom", customName: NSNumber(value: 3)), files: files)
        XCTAssertEqual(numbered.shuangpinCustomName, ShuangpinNameSanitizer.fallback)
    }

    func testMidCompositionSwitchClearsAndDropsJobs() throws {
        let dir = try XCTUnwrap(TestData.resources())
        defer { try? FileManager.default.removeItem(at: dir) }
        let runner = HeldRerankRunner()
        let shell = Shell(resources: dir, panel: FakePanel(), isSecureInput: { false }, layoutStore: MemoryLayoutStore("flypy"), learningDirectory: nil,
                          dialogs: FakeDialogs(), demoteStore: MemoryDemoteStore(), predictionStore: MemoryPredictionStore(), abbreviationStore: MemoryAbbreviationStore(),
                          englishStore: MemoryEnglishStore(overwrite: true), acgPackStore: MemoryAcgPackStore(), quotePackStore: MemoryQuotePackStore(),
                          glassTintStore: MemoryGlassTintStore(), candidateOrientationStore: MemoryCandidateOrientationStore(), rerankStore: MemoryRerankStore(true),
                          rerankRunner: runner, profileModeStore: MemoryProfileModeStore(), appProfileStore: MemoryAppProfileStore(), spacingStore: MemorySpacingStore())
        let c = Controller(shell, bundle: "com.apple.MobileSMS")
        c.session.activate()
        let model = SettingsModel(shell: shell)
        c.type("wodgyixwzlgoqu")
        XCTAssertFalse(c.client.marked.isEmpty)
        XCTAssertTrue(c.panel.visible)
        XCTAssertFalse(runner.held.isEmpty, "no rerank job is running")
        XCTAssertTrue(shell.hasPendingRerank, "no rerank job waits")
        model.selectShuangpinScheme(.gb)
        XCTAssertEqual(c.client.marked, "", "the marked text stayed")
        XCTAssertFalse(c.panel.visible)
        XCTAssertFalse(shell.composing)
        XCTAssertFalse(shell.hasPendingRerank, "the waiting job was kept")
        XCTAssertFalse(shell.hasQueuedPred)
        // The job still running is stale in the core (5): finishing it shows nothing.
        runner.drain()
        XCTAssertEqual(c.client.marked, "")
        XCTAssertEqual(c.client.text, "")
        XCTAssertEqual(typed(c, "nihc"), "你好")
    }

    func testMenuAndSettingsSay雙拼() throws {
        let shell = makeShell(layout: "standard")
        let c = Controller(shell)
        let titles = c.session.menu.map(\.title)
        XCTAssertTrue(titles.contains("雙拼"))
        XCTAssertFalse(titles.contains { $0.contains("小鶴") })
        XCTAssertEqual(MenuEntry.Text.layoutShuangpin, "雙拼")
        XCTAssertFalse(MenuEntry.Text.halfPunctFlypyNote.contains("小鶴"))
        XCTAssertFalse(SettingsModel(shell: shell).showsShuangpinScheme)
    }
}
