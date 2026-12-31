import AppKit
import CShanjie
import XCTest
@testable import ShanjieKit
@testable import ShanjieSettingsKit

/// The repository's data, laid out like the app's Resources (docs/spec/macos-shell.md §11):
/// a temporary directory of symlinks to data/lexicon/*, lexicon-core.sjlx, predidx-core.sjpi, packs-default.sjpk and load-derived.sjld (built from data/lexicon, data/packs and data/lm/bigram.sjlm by
/// target/release/shanjie-eval, `lexiconBin`, `predidxBin`, `packimgBin`, `loadDerivedBin`),
/// data/lm/bigram.sjlm, classes.sjc, kn.sjkn, trigram.sjt3, trigram-chat.sjt3, tinylm.sjtl and colloquial.sjlm. Missing files fail
/// the test with instructions; nothing is skipped for a missing file (the one opt-in benchmark, CandidateCellTests.testBenchmark, is skipped without SHANJIE_BENCH=1).
enum TestData {
    static let repo = URL(fileURLWithPath: #filePath)
        .deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
        .deletingLastPathComponent()

    static let files: [(name: String, source: String)] = [
        ("bopomola-data.txt", "data/lexicon/bopomola-data.txt"),
        ("overlay-add.tsv", "data/lexicon/overlay-add.tsv"),
        ("sandhi-add.tsv", "data/lexicon/sandhi-add.tsv"),
        ("names-add.tsv", "data/lexicon/names-add.tsv"),  // docs/spec/lexicon-and-packs.md §1.1, §3: the always-on names layer, required by the core
        // docs/spec/lexicon-binary.md §7: optional for the core like digits.tsv; not in git, built for the tests (`lexiconBin`), so the engines map it as the app's do
        (lexiconBinName, ""),
        // docs/spec/prediction-index-binary.md §5: the main lexicon's prediction index, optional for the core like lexicon-core.sjlx; built for the tests (`predidxBin`)
        (predidxBinName, ""),
        // docs/spec/pack-layer-binary.md §6: the default packs' layer, for the tests that give the engine the repository's packs; one with rows of its own builds the layer from them
        (packimgBinName, ""),
        // docs/spec/load-derived-binary.md §5: the reading table and the checks of the word-boost tables, optional for the core; built for the tests (`loadDerivedBin`)
        (loadDerivedBinName, ""),
        ("demote.tsv", "data/lexicon/demote.tsv"),
        ("variant-order.tsv", "data/lexicon/variant-order.tsv"),  // docs/spec/decoder.md §2.3: required by the core like demote.tsv (engine creation and load_lm fail with 3 without it)
        ("std-exempt.tsv", "data/lexicon/std-exempt.tsv"),  // reading-decode-2: load_lm reads it (the decoder's reading term); missing, the load fails
        ("rerank-protect.tsv", "data/lexicon/rerank-protect.tsv"),  // docs/spec/lexicon-and-packs.md §2.12: required by the core (engine creation fails with 3 without it)
        ("word-boost.tsv", "data/lexicon/word-boost.tsv"),  // docs/spec/decoder.md §4.8: optional for the core like digits.tsv (a broken one fails engine creation with 3); the app bundles it
        ("digits.tsv", "data/lexicon/digits.tsv"),  // docs/spec/english-mixed.md §7.2, §7.8: optional for the core, but the app bundles it
        ("english.tsv", "data/lexicon/english.tsv"),  // docs/spec/english-mixed.md §16.5: optional for the core like digits.tsv; the app bundles it
        (engautoBinName, ""),  // docs/spec/english-mixed.md §1.2: sorted binary image of english.tsv; built for the tests (`engautoBin`)
        ("mixed-words.tsv", "data/lexicon/mixed-words.tsv"),  // docs/spec/english-mixed.md §5.7: optional for the core like digits.tsv; the app bundles it
        ("chewing-symbols.dat", "data/lexicon/chewing-symbols.dat"),  // docs/spec/keys-and-composition.md §4.1.2: key scheme 2's symbol menu, optional for the core like digits.tsv; the app bundles it
        ("TSPhrases.txt", "data/opencc/TSPhrases.txt"),
        ("TSCharacters.txt", "data/opencc/TSCharacters.txt"),
        ("bigram.sjlm", "data/lm/bigram.sjlm"),
        // docs/spec/models.md §2.4: the model's word offsets and back-off weights, optional for the core like lexicon-core.sjlx (without it they are built on the heap); built for the tests (`lmidxBin`), so the engines map it as the app's do
        ("classes.sjc", "data/lm/classes.sjc"),
        ("kn.sjkn", "data/lm/kn.sjkn"),  // model-v6: the Kneser-Ney side file the shipped tinylm.sjtl records
        ("trigram.sjt3", "data/lm/trigram.sjt3"),  // unified trigram table for both formal and chat profiles
        ("tinylm.sjtl", "data/lm/tinylm.sjtl"),
    ]

    static let lexiconBinName = "lexicon-core.sjlx"
    static let predidxBinName = "predidx-core.sjpi"
    static let packimgBinName = "packs-default.sjpk"
    static let engautoBinName = "english-auto.sjea"
    static let loadDerivedBinName = "load-derived.sjld"
    private static let builtNames: Set<String> = [lexiconBinName, predidxBinName, packimgBinName, engautoBinName, loadDerivedBinName]

    /// The five files built from the repository's texts and model by the evaluation CLI (when missing or older than their inputs), as scripts/build-app.sh builds the
    /// app's (`shanjie-eval lexbin build`, `engauto build`, `predidx build` on that lexicon and data/lm/bigram.sjlm, then `packimg build` on both and data/packs, and `loadderived build` on the lexicon and data/packs; SJLM0002 embeds its own index so no bigram.sjli).
    private static let built: (lexicon: URL, predidx: URL, packimg: URL, engauto: URL, loadDerived: URL)? = {
        let fm = FileManager.default
        let cli = repo.appendingPathComponent("target/release/shanjie-eval")
        let dir = repo.appendingPathComponent("target/swift-tests/lexicon", isDirectory: true)
        let src = repo.appendingPathComponent("data/lexicon", isDirectory: true)
        guard fm.isExecutableFile(atPath: cli.path),
              (try? fm.createDirectory(at: dir, withIntermediateDirectories: true)) != nil,
              let names = try? fm.contentsOfDirectory(atPath: src.path) else { return nil }
        for n in names where !builtNames.contains(n) {
            try? fm.createSymbolicLink(at: dir.appendingPathComponent(n), withDestinationURL: src.appendingPathComponent(n))  // exists already: same link
        }
        func run(_ args: [String]) -> Bool {
            let p = Process()
            p.executableURL = cli
            p.arguments = args
            p.standardError = FileHandle.nullDevice
            guard (try? p.run()) != nil else { return false }
            p.waitUntilExit()
            return p.terminationStatus == 0
        }
        let lex = dir.appendingPathComponent(lexiconBinName)
        let pred = dir.appendingPathComponent(predidxBinName)
        let packimg = dir.appendingPathComponent(packimgBinName)
        let engauto = dir.appendingPathComponent(engautoBinName)
        let loadDerived = dir.appendingPathComponent(loadDerivedBinName)
        let packs = repo.appendingPathComponent("data/packs", isDirectory: true)
        let model = repo.appendingPathComponent("data/lm/bigram.sjlm").path
        // `predidx build` reads the model's two side files from the model's folder and binds the index to them.
        let sides = ["kn.sjkn", "classes.sjc"].map { repo.appendingPathComponent("data/lm/" + $0).path }
        // `swift test --parallel` starts one process per test, so a file is rebuilt only when it is older than the CLI or one of its inputs
        // (make's rule); rebuilding in every process made the suite slower on CI.
        func fresh(_ out: URL, _ inputs: [String]) -> Bool {
            guard let t = mtime(out.path) else { return false }
            return ([cli.path] + inputs).allSatisfy { mtime($0).map { $0 <= t } ?? false }
        }
        let texts = names.filter { !builtNames.contains($0) }.map { src.appendingPathComponent($0).path }
        let packTexts = ["acg", "it", "meme", "beauty"].map { packs.appendingPathComponent($0 + "-add.tsv").path }
        let boostTexts = ((try? fm.contentsOfDirectory(atPath: packs.path)) ?? []).filter { $0.hasSuffix(".tsv") }.map { packs.appendingPathComponent($0).path }
        let engTsv = src.appendingPathComponent("english.tsv").path
        guard fresh(lex, texts) || run(["lexbin", "build", "--lexicon", src.path, "--out", lex.path]),
              fresh(engauto, [engTsv]) || run(["engauto", "build", "--lexicon", src.path, "--out", engauto.path]),
              fresh(pred, texts + [lex.path, model] + sides) || run(["predidx", "build", "--lexicon", dir.path, "--lm", model, "--out", pred.path]),
              fresh(packimg, texts + packTexts + [lex.path, pred.path, model] + sides)
                || run(["packimg", "build", "--lexicon", dir.path, "--packs", packs.path, "--lm", model, "--out", packimg.path]),
              fresh(loadDerived, texts + boostTexts + [lex.path])
                || run(["loadderived", "build", "--lexicon", dir.path, "--packs", packs.path, "--out", loadDerived.path])
        else { return nil }
        return (lex, pred, packimg, engauto, loadDerived)
    }()
    static func mtime(_ p: String) -> Date? {
        let resolved = URL(fileURLWithPath: p).resolvingSymlinksInPath().path
        return (try? FileManager.default.attributesOfItem(atPath: resolved))?[.modificationDate] as? Date
    }
    static var lexiconBin: URL? { built?.lexicon }
    static var predidxBin: URL? { built?.predidx }
    static var packimgBin: URL? { built?.packimg }
    static var engautoBin: URL? { built?.engauto }
    static var loadDerivedBin: URL? { built?.loadDerived }
    static let lexiconBinProblem = "target/release/shanjie-eval is missing or could not build lexicon-core.sjlx, english-auto.sjea, predidx-core.sjpi, packs-default.sjpk or load-derived.sjld (the index and the packs need data/lm/bigram.sjlm): run `cargo build --release --locked -p cli --bin shanjie-eval`"

    static let itPackRow = "ㄧㄥˊ-ㄇㄨˋ-ㄅㄠˇ-ㄏㄨˋ-ㄑㄧˋ\t螢幕保護器\t-3.17843815\tit\n"
    /// The beauty pack's one row, a made-up word the base lexicon cannot spell (core/tests/engine_pack.rs `BEAUTY_PACK`: first candidate only with the pack, both profiles).
    /// A fixture row, so the tests do not depend on the generated data/packs/beauty-add.tsv. Typed as `beautyPackKeys` (a space is the first tone).
    static let beautyPackRow = "ㄅㄧˋ-ㄌㄧˇ-ㄐㄧㄥ-ㄏㄨㄚˊ\t碧莉菁華\t-6.60980192\tbeauty\n"
    /// The beauty selftest word's row, verbatim from data/packs/beauty-add.tsv (Selftest.beautyWord), so the selftest tests do not depend on the generated file.
    static let beautySelftestRow = "ㄧㄢˇ-ㄒㄧㄢˋ-ㄧˋ-ㄅㄧˇ\t眼線液筆\t-3.60980192\tbeauty\n"
    static let beautyPackKeys = "1u4xu3ru/ cj86"
    /// The meme pack's one row, a made-up word the base lexicon cannot spell (core/tests/engine_pack.rs `MEME_PACK`: first candidate only with the pack, both profiles).
    /// A fixture row, so the tests do not depend on the generated data/packs/meme-add.tsv. Typed as `memePackKeys` (a space is the first tone).
    static let memePackRow = "ㄇㄧˊ-ㄧㄣ-ㄍㄨㄥˇ-ㄕˋ\t迷因公式\t-6.60980192\tmeme\n"
    /// The meme selftest word's row, verbatim from data/packs/meme-add.tsv (Selftest.memeWord), so the selftest tests do not depend on the generated file.
    static let memeSelftestRow = "ㄊㄞˊ-ㄨㄢ-ㄋㄢˊ-ㄅㄛ-ㄨㄢˋ\t台灣難波萬\t-3.17843815\tmeme\n"
    static let memePackKeys = "au6up ej/3g4"
    /// The medical pack's one row, a made-up word the base lexicon cannot spell (same score as `memePackRow`, so it is the first candidate only with the pack). A fixture row, so the tests
    /// do not depend on the generated data/packs/medical-add.tsv (a file the app bundle has when the pack ships; the pack is off until chosen, so no test needs the real one). Typed as `medicalPackKeys`.
    static let medicalPackRow = "ㄆㄨˇ-ㄋㄚˋ-ㄧㄠˋ-ㄓㄣ\t普納藥針\t-6.60980192\tmedical\n"
    static let medicalPackKeys = "qj3s84ul45p "
    /// The medical pack's word-boost row for 百會, verbatim from data/packs/medical-boost.tsv (docs/spec/decoder.md §4.8: read only while the pack is loaded), so the test of the
    /// bundled boost table does not depend on the generated file. Without it the n-gram's first candidate for ㄅㄞˇ ㄏㄨㄟˋ is 百匯. Typed as `medicalBoostKeys`.
    static let medicalBoostRow = "百會\tㄅㄞˇ ㄏㄨㄟˋ\tbase\tdomain 18 vs 3; X=百匯\n"
    static let medicalBoostKeys = "193cjo4"
    /// The medical pack's protect row for the fixture word of `medicalPackRow` (fixture, so the tests do not depend on the generated data/packs/medical-protect.tsv;
    /// docs/spec/lexicon-and-packs.md §2.12: read only while the pack is loaded).
    static let medicalProtectRow = "普納藥針\tㄆㄨˇ ㄋㄚˋ ㄧㄠˋ ㄓㄣ\tpin\n"
    /// The legal pack's one row, a made-up word the base lexicon cannot spell (same arrangement as `medicalPackRow`). Typed as `legalPackKeys`.
    static let legalPackRow = "ㄆㄨˇ-ㄋㄚˋ-ㄙㄨˋ-ㄩㄢˋ\t普納訴願\t-6.60980192\tlegal\n"
    static let legalPackKeys = "qj3s84nj4m04"
    /// The legal pack's word-boost row for 公證 (a base-lexicon pair that loses to 公正 under the n-gram), written like `medicalBoostRow`. Typed as `legalBoostKeys`.
    static let legalBoostRow = "公證\tㄍㄨㄥ ㄓㄥˋ\tbase\tpin; X=公正\n"
    static let legalBoostKeys = "ej/ 5/4"
    /// The legal pack's protect row for `legalPackRow`'s word (same arrangement as `medicalProtectRow`).
    static let legalProtectRow = "普納訴願\tㄆㄨˇ ㄋㄚˋ ㄙㄨˋ ㄩㄢˋ\tpin\n"
    /// The astro pack's one row, a made-up word the base lexicon cannot spell (same arrangement as `legalPackRow`). Typed as `astroPackKeys`.
    static let astroPackRow = "ㄆㄨˇ-ㄋㄚˋ-ㄗˇ-ㄨㄟ\t普納紫微\t-6.60980192\tastro\n"
    static let astroPackKeys = "qj3s84y3jo "
    /// The astro pack's word-boost row for 天相 (a base-lexicon pair that loses to 天象 under the n-gram), written like `legalBoostRow`. Typed as `astroBoostKeys`.
    static let astroBoostRow = "天相\tㄊㄧㄢ ㄒㄧㄤˋ\tbase\tdomain 1428 vs 88; X=天象\n"
    static let astroBoostKeys = "wu0 vu;4"
    /// The astro pack's protect row for `astroPackRow`'s word (same arrangement as `legalProtectRow`).
    static let astroProtectRow = "普納紫微\tㄆㄨˇ ㄋㄚˋ ㄗˇ ㄨㄟ\tpin\n"
    /// The anime meme quote pack's one row, a made-up word the base lexicon cannot spell (same arrangement as `astroPackRow`; the pack has no boost or protect table). Typed as `acgmemePackKeys`.
    static let acgmemePackRow = "ㄆㄨˇ-ㄋㄚˋ-ㄇㄧˊ-ㄧㄣ\t普納迷因\t-6.60980192\tacgmeme\n"
    static let acgmemePackKeys = "qj3s84au6up "
    /// A line of eval/dev/acgmeme/examples.txt (row 3) that the shipped data/packs/acgmeme-add.tsv puts first and the App's default packs do not
    /// (shanjie-replay, App defaults, chat and formal: off wrong, on right). ㄌㄧㄡˊ ㄓㄜ˙ ㄖㄣˊ ㄌㄟˋ ㄉㄜ˙ ㄒㄧㄝˇ ㄇㄚ on the standard layout.
    static let acgmemeShippedQuote = "流著人類的血嗎"
    static let acgmemeShippedKeys = "xu.65k7bp6xo42k7vu,3a8 "

    /// Adds Resources/packs/acg-add.tsv (a symlink to the repo's pack) like the app bundle has it. Opt-in: tests
    /// that write their own pack file into `packs` must not get a link through which they would overwrite the repo's.
    static func addBundledPack(to dir: URL, itPack: Bool = true, beautyPack: Bool = true, memePack: Bool = true, medicalPack: Bool = false, legalPack: Bool = false, astroPack: Bool = false) throws {
        let packs = dir.appendingPathComponent("packs", isDirectory: true)
        try FileManager.default.createDirectory(at: packs, withIntermediateDirectories: true)
        // The IT+AI pack's one row (the selftest word, core/tests/engine_pack.rs): a real file, so the test does not depend on the generated data/packs/it-add.tsv.
        if itPack { try itPackRow.write(to: packs.appendingPathComponent("it-add.tsv"), atomically: true, encoding: .utf8) }
        if beautyPack { try beautySelftestRow.write(to: packs.appendingPathComponent("beauty-add.tsv"), atomically: true, encoding: .utf8) }
        if memePack { try memeSelftestRow.write(to: packs.appendingPathComponent("meme-add.tsv"), atomically: true, encoding: .utf8) }
        // The medical pack, as scripts/build-app.sh bundles it: the add table (a fixture row), the word-boost table (the real 心超 row) and the protect table (a fixture row).
        if medicalPack {
            try medicalPackRow.write(to: packs.appendingPathComponent("medical-add.tsv"), atomically: true, encoding: .utf8)
            try medicalBoostRow.write(to: packs.appendingPathComponent("medical-boost.tsv"), atomically: true, encoding: .utf8)
            try medicalProtectRow.write(to: packs.appendingPathComponent("medical-protect.tsv"), atomically: true, encoding: .utf8)
        }
        if legalPack {
            try legalPackRow.write(to: packs.appendingPathComponent("legal-add.tsv"), atomically: true, encoding: .utf8)
            try legalBoostRow.write(to: packs.appendingPathComponent("legal-boost.tsv"), atomically: true, encoding: .utf8)
            try legalProtectRow.write(to: packs.appendingPathComponent("legal-protect.tsv"), atomically: true, encoding: .utf8)
        }
        if astroPack {
            try astroPackRow.write(to: packs.appendingPathComponent("astro-add.tsv"), atomically: true, encoding: .utf8)
            try astroBoostRow.write(to: packs.appendingPathComponent("astro-boost.tsv"), atomically: true, encoding: .utf8)
            try astroProtectRow.write(to: packs.appendingPathComponent("astro-protect.tsv"), atomically: true, encoding: .utf8)
        }
        try FileManager.default.createSymbolicLink(at: packs.appendingPathComponent("acg-add.tsv"),
                                                   withDestinationURL: repo.appendingPathComponent("data/packs/acg-add.tsv"))
    }

    /// Builds a Resources-like directory with the given files; nil (after failing the test) when a
    /// source file is missing.
    static func resources(only names: Set<String>? = nil, file: StaticString = #filePath, line: UInt = #line) -> URL? {
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("shanjie-tests-\(UUID().uuidString)", isDirectory: true)
        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        for f in files where names?.contains(f.name) ?? true {
            let builtBin: URL?? = switch f.name {
            case lexiconBinName: .some(lexiconBin)
            case predidxBinName: .some(predidxBin)
            case packimgBinName: .some(packimgBin)
            case engautoBinName: .some(engautoBin)
            case loadDerivedBinName: .some(loadDerivedBin)
            default: .none
            }
            if let binOpt = builtBin {
                guard let bin = binOpt else {
                    XCTFail(lexiconBinProblem, file: file, line: line)
                    return nil
                }
                try? FileManager.default.createSymbolicLink(at: dir.appendingPathComponent(f.name), withDestinationURL: bin)
                continue
            }
            let src = repo.appendingPathComponent(f.source)
            guard FileManager.default.fileExists(atPath: src.path) else {
                XCTFail("""
                    \(f.source) is missing. The lexicon is in git; the models are the files data/*.sha256 record \
                    (bigram.sjlm, classes.sjc, kn.sjkn, trigram.sjt3, tinylm.sjtl), put in data/lm.
                    """, file: file, line: line)
                return nil
            }
            try? FileManager.default.createSymbolicLink(at: dir.appendingPathComponent(f.name), withDestinationURL: src)
        }
        return dir
    }
}

/// An IMKTextInput stand-in that behaves like a text view: insertText replaces the marked text.
@MainActor
final class FakeClient: TextClient {
    enum Call: Equatable {
        case insert(String)
        case mark(String, cursor: Int, underlined: Bool)
    }

    /// One stretch of the last marked text with the same underline style (`NSUnderlineStyle` raw value, 0 for none).
    struct UnderlineRun: Equatable {
        let range: NSRange
        let style: Int
    }
    private(set) var underlineRuns: [UnderlineRun] = []

    /// Settable in the middle of a test (docs/spec/keys-and-composition.md §9.5: a client that stops answering).
    var bundle: String?
    /// Every read of `bundleIdentifier` (a synchronous IPC in the app).
    private(set) var bundleReads = 0
    var bundleIdentifier: String? { bundleReads += 1; return bundle }
    private(set) var calls: [Call] = []
    private(set) var text = ""   // committed text
    private(set) var marked = ""
    /// S4: the document's text before anything this client received; the insertion point is
    /// after `before + text`.
    var before = ""
    /// Overrides for the left-context tests: no insertion point, or marked text left over.
    var selectedOverride: NSRange?
    var markedOverride: NSRange?
    /// `markedRange()` gives no answer, as when the client raises (docs/spec/macos-shell.md §2.4).
    var markedFails = false
    /// docs/spec/semantic-rerank.md §5.1: an app that answers attributedSubstring with this, whatever range was asked for.
    var replyOverride: String?
    /// s3b2: the line rectangle this client reports.
    var line: NSRect? = NSRect(x: 100, y: 200, width: 8, height: 18)
    private(set) var lineCursor: Int?
    private(set) var lineAsks = 0
    var appearance: NSAppearance?
    /// The client window's level; every read counts (a synchronous IPC in the app).
    var level: Int?
    private(set) var levelReads = 0
    var windowLevel: Int? { levelReads += 1; return level }

    /// Fired inside `lineRect`: a client that calls back into IMK before its answer returns.
    var onLineRect: (() -> Void)?
    func lineRect(cursor: Int) -> NSRect? {
        lineCursor = cursor
        lineAsks += 1
        onLineRect?()
        return line
    }
    /// docs/spec/keys-and-composition.md §9.4: the insertion point's rectangle when nothing is marked.
    var caret: NSRect? = NSRect(x: 300, y: 400, width: 2, height: 18)
    private(set) var caretAsks = 0
    func caretRect() -> NSRect? { caretAsks += 1; return caret }

    /// Every call of the three reading methods, and each range requested.
    private(set) var reads = 0
    private(set) var requested: [NSRange] = []

    init(bundle: String? = "com.apple.TextEdit") { self.bundle = bundle }

    private var document: NSString { (before + text + marked) as NSString }

    func selectedRange() -> NSRange {
        reads += 1
        return selectedOverride ?? NSRange(location: document.length, length: 0)
    }

    /// NSTextInputClient: {NSNotFound, 0} without marked text.
    func markedRange() -> NSRange? {
        reads += 1
        if markedFails { return nil }
        if let markedOverride { return markedOverride }
        let m = (marked as NSString).length
        return m == 0 ? NSRange(location: NSNotFound, length: 0) : NSRange(location: document.length - m, length: m)
    }

    func attributedSubstring(from range: NSRange) -> NSAttributedString? {
        reads += 1
        requested.append(range)
        if let replyOverride { return NSAttributedString(string: replyOverride) }
        guard range.location != NSNotFound, NSMaxRange(range) <= document.length else { return nil }
        return NSAttributedString(string: document.substring(with: range))
    }

    /// Optional hooks fired synchronously after `insertText` / `setMarkedText` to model apps (such as Apple Numbers)
    /// that synchronously re-enter IMK callbacks before client IPC returns.
    var onInsertText: ((String) -> Void)?
    var onSetMarkedText: ((String) -> Void)?

    func insertText(_ text: String, replacementRange: NSRange) {
        XCTAssertEqual(replacementRange.location, NSNotFound)
        calls.append(.insert(text))
        self.text += text
        marked = ""
        onInsertText?(text)
    }

    func setMarkedText(_ text: NSAttributedString, selectionRange: NSRange) {
        XCTAssertEqual(selectionRange.length, 0, "a caret, never a selection")
        let underline = text.length == 0
            ? false
            : (text.attribute(.underlineStyle, at: 0, effectiveRange: nil) as? Int) == NSUnderlineStyle.single.rawValue
        var runs: [UnderlineRun] = []
        text.enumerateAttribute(.underlineStyle, in: NSRange(location: 0, length: text.length)) { value, range, _ in
            runs.append(UnderlineRun(range: range, style: value as? Int ?? 0))
        }
        underlineRuns = runs
        calls.append(.mark(text.string, cursor: selectionRange.location, underlined: underline))
        marked = text.string
        onSetMarkedText?(text.string)
    }
}

/// Answers the clear's windows for the user (docs/spec/learning.md §10) and counts them.
@MainActor
final class FakeDialogs: LearningDialogs {
    var answer = true
    private(set) var asked = 0
    private(set) var failures = 0
    func confirmClear(_ reply: @escaping @MainActor (Bool) -> Void) { asked += 1; reply(answer) }
    func clearFailed() { failures += 1 }
}

@MainActor
final class FakePanel: CandidatePanel {
    private(set) var visible = false
    private(set) var items: [String] = []
    /// The text of the one-line hint on screen (docs/spec/english-mixed.md §4.6); `nil` when none. Any `show` or `hide` clears it.
    private(set) var hint: String?
    private(set) var notes: [String?] = []
    private(set) var selected = -1
    private(set) var lineRect: NSRect?
    private(set) var appearance: NSAppearance?
    /// The `level` of the last show.
    private(set) var level = 0
    private(set) var columns = 0
    private(set) var first = 0
    private(set) var total = 0
    /// The `vertical` of the last show: 0 horizontal, 1 vertical candidate window, 2 vertical prediction row.
    private(set) var vertical = 0
    /// The `keys` of the last show: 0 the cells are labelled 1-9, 1 with the letters.
    private(set) var keys = 0
    /// The glassTint of every show, in order.
    private(set) var glassTints: [Double] = []
    var onSelect: ((Int) -> Void)?
    /// The values `setGlassTint` was called with, in order.
    private(set) var retints: [Double] = []

    func setGlassTint(_ glassTint: Double) { retints.append(glassTint) }

    /// The rectangles `move` was called with, and how many times something was shown, a hint included.
    private(set) var moves: [NSRect] = []
    private(set) var shows = 0
    func move(lineRect: NSRect) {
        moves.append(lineRect)
        if visible { self.lineRect = lineRect }
    }

    func show(_ candidates: [String], notes: [String?], selected: Int, columns: Int, first: Int, total: Int, vertical: Int, keys: Int,
              lineRect: NSRect?, appearance: NSAppearance?, glassTint: Double, level: Int) {
        hint = nil
        shows += 1
        self.level = level
        glassTints.append(glassTint)
        self.lineRect = lineRect
        self.appearance = appearance
        self.columns = columns
        self.first = first
        self.total = total
        self.vertical = vertical
        self.keys = keys
        visible = true
        items = candidates
        self.notes = notes
        self.selected = selected
    }

    /// A mouse click on the cell at `i`, as the app's panel reports it.
    func click(_ i: Int) { onSelect?(i) }

    func showHint(_ text: String, vertical: Int, lineRect: NSRect?, appearance: NSAppearance?, glassTint: Double, level: Int) {
        show([], notes: [], selected: -1, columns: 0, first: 0, total: 0, vertical: vertical, keys: 0, lineRect: lineRect, appearance: appearance,
             glassTint: glassTint, level: level)
        hint = text
    }

    /// How many times the panel was hidden (the prediction row's wait must not hide it, docs/spec/macos-shell.md §14.3).
    private(set) var hides = 0

    func hide() {
        hides += 1
        visible = false
        hint = nil
        items = []
        selected = -1
    }
}

/// One fake IMK controller: a session with its own client and panel. Dropping it models IMK
/// releasing the controller (the session's deinit runs on the main actor, synchronously).
@MainActor
final class Controller {
    let client: FakeClient
    let session: Session
    /// The shell's one panel, shared by every controller.
    var panel: FakePanel { session.shell.panel as! FakePanel }

    init(_ shell: Shell, bundle: String? = "com.apple.TextEdit") {
        client = FakeClient(bundle: bundle)
        session = Session(shell: shell, client: client)
    }

    /// The session's left-context read with this client's bundle ID, as `send` passes it.
    func readLeft() -> (text: String?, last: Character?) {
        session.leftContext(bundle: client.bundleIdentifier)
    }

    /// Presses each ASCII key of `keys` (a space is the space bar); returns the handled flags.
    @discardableResult
    func type(_ keys: String, flags: NSEvent.ModifierFlags = []) -> [Bool] {
        keys.map { session.handle(Keys.event(Keys.code(for: $0), flags: flags)) }
    }

    @discardableResult
    func press(_ code: UInt16, flags: NSEvent.ModifierFlags = []) -> Bool {
        session.handle(Keys.event(code, flags: flags))
    }
}

enum Keys {
    static let enter: UInt16 = 36, space: UInt16 = 49, esc: UInt16 = 53, keypad0: UInt16 = 82

    static func code(for c: Character) -> UInt16 {
        if c == " " { return space }
        guard let code = KeyMap.ansi.first(where: { $0.value == c })?.key else {
            fatalError("no ANSI key for a test character")
        }
        return code
    }

    static func event(_ code: UInt16, flags: NSEvent.ModifierFlags = [], type: NSEvent.EventType = .keyDown, time: TimeInterval = 0,
                      characters: String = "", ignoring: String? = nil, repeated: Bool = false) -> NSEvent {
        if type == .flagsChanged {
            return NSEvent.keyEvent(with: type, location: .zero, modifierFlags: flags, timestamp: time, windowNumber: 0,
                                    context: nil, characters: "", charactersIgnoringModifiers: "", isARepeat: false,
                                    keyCode: code) ?? event(code, flags: flags)
        }
        return NSEvent.keyEvent(with: type, location: .zero, modifierFlags: flags, timestamp: time, windowNumber: 0,
                                context: nil, characters: characters, charactersIgnoringModifiers: ignoring ?? characters, isARepeat: repeated,
                                keyCode: code)!
    }
}

/// docs/spec/keys-and-composition.md §2.1, transcribed independently of the core: symbol to (standard, ETen) key.
enum Layouts {
    static let symbols: [(String, Character, Character)] = [
        ("ㄅ", "1", "b"), ("ㄆ", "q", "p"), ("ㄇ", "a", "m"), ("ㄈ", "z", "f"), ("ㄉ", "2", "d"),
        ("ㄊ", "w", "t"), ("ㄋ", "s", "n"), ("ㄌ", "x", "l"), ("ㄍ", "e", "v"), ("ㄎ", "d", "k"),
        ("ㄏ", "c", "h"), ("ㄐ", "r", "g"), ("ㄑ", "f", "7"), ("ㄒ", "v", "c"), ("ㄓ", "5", ","),
        ("ㄔ", "t", "."), ("ㄕ", "g", "/"), ("ㄖ", "b", "j"), ("ㄗ", "y", ";"), ("ㄘ", "h", "'"),
        ("ㄙ", "n", "s"), ("ㄧ", "u", "e"), ("ㄨ", "j", "x"), ("ㄩ", "m", "u"), ("ㄚ", "8", "a"),
        ("ㄛ", "i", "o"), ("ㄜ", "k", "r"), ("ㄝ", ",", "w"), ("ㄞ", "9", "i"), ("ㄟ", "o", "q"),
        ("ㄠ", "l", "z"), ("ㄡ", ".", "y"), ("ㄢ", "0", "8"), ("ㄣ", "p", "9"), ("ㄤ", ";", "0"),
        ("ㄥ", "/", "-"), ("ㄦ", "-", "="),
    ]
    /// Tones 2-5; the first tone is the space bar on both layouts.
    static let tones: [(String, Character, Character)] = [
        ("ˊ", "6", "2"), ("ˇ", "3", "3"), ("ˋ", "4", "4"), ("˙", "7", "1"),
    ]

    /// Keys for space-separated syllables; a syllable without a tone mark ends with a space.
    static func keys(_ zhuyin: String, eten: Bool) -> String {
        let table = Dictionary(uniqueKeysWithValues: (symbols + tones).map { ($0.0, eten ? $0.2 : $0.1) })
        return zhuyin.split(separator: " ").map { syl -> String in
            let ks = String(syl.map { table[String($0)]! })
            return tones.contains { syl.hasSuffix($0.0) } ? ks : ks + " "
        }.joined()
    }
}

/// dev302 row 31 (docs/spec/macos-shell.md §6; unified chat/formal trigram sentence in v1.4.0, see Selftest.swift).
enum Row131 {
    static let zhuyin = "ㄅㄧㄢ ㄐㄧㄥˋ ㄉㄜ˙ ㄓㄢˋ ㄕˋ ㄩㄝˋ ㄌㄞˊ ㄩㄝˋ ㄐㄧㄣˇ ㄓㄤ"
    static let standardKeys = Layouts.keys(zhuyin, eten: false)
    static let chat = "邊境的戰事越來越緊張"
    // Unified trigram.sjt3 in v1.4.0: both chat and formal give 邊境的戰事越來越緊張 with trigram.sjt3 and 邊境的戰士越來越緊張 without it.
    static let formal = "邊境的戰事越來越緊張"
}

/// A temporary learning directory (docs/spec/learning.md §10); never the real Application Support.
enum TestLearning {
    static func directory(create: Bool = true) -> URL {
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("shanjie-learning-\(UUID().uuidString)", isDirectory: true)
        if create { try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true) }
        return dir
    }

    /// The record lines of learning.tsv (header excluded); empty when there is no file.
    static func records(in dir: URL) -> [String] {
        guard let text = try? String(contentsOf: dir.appendingPathComponent("learning.tsv"), encoding: .utf8) else { return [] }
        return text.split(separator: "\n").dropFirst().map(String.init)
    }
}

/// The handle of one job of `HeldRerankRunner`.
@MainActor
final class HeldHandle: RerankHandle {}

/// docs/spec/semantic-rerank.md §8.1: a rerank runner that never completes on its own. It holds each job until the test completes it, so a
/// result never lands at a time the test did not choose.
///
/// Enter's bounded wait (docs/spec/keys-and-composition.md §7.3) is answered by hand too: `waitMode` `.timeout` (the default) reports the deadline as
/// passed at once, so a test that presses Enter with a job held sees the old behaviour; `.complete` runs the job of the handle on
/// this thread and returns its code, as the queue runner's semaphore would. The entry leaves `held` and its `done` goes to `late`,
/// for the test to call afterwards (the `DispatchQueue.main.async` call of `QueueRerankRunner`).
@MainActor
final class HeldRerankRunner: RerankRunner {
    enum WaitMode { case timeout, complete }

    private(set) var held: [(job: RerankJob, done: @MainActor @Sendable (Int32) -> Void, handle: HeldHandle)] = []
    /// Jobs handed over so far.
    private(set) var received = 0
    var waitMode = WaitMode.timeout
    /// The deadline of every `wait` call, in order; `waited` counts the calls.
    private(set) var deadlines: [DispatchTime] = []
    var waited: Int { deadlines.count }
    /// The `done` of jobs a wait finished, not yet called.
    private(set) var late: [@MainActor @Sendable (Int32) -> Void] = []

    func run(_ job: RerankJob, done: @escaping @MainActor @Sendable (Int32) -> Void) -> RerankHandle {
        received += 1
        let handle = HeldHandle()
        held.append((job, done, handle))
        return handle
    }

    func wait(_ handle: RerankHandle, until deadline: DispatchTime) -> Int32? {
        deadlines.append(deadline)
        guard waitMode == .complete, let i = held.firstIndex(where: { $0.handle === handle }) else { return nil }
        let (job, done, _) = held.remove(at: i)
        late.append(done)
        return job.run()
    }

    /// Calls the `done` of the oldest job a wait finished, with `code`.
    func fireLate(code: Int32 = 0, file: StaticString = #filePath, line: UInt = #line) {
        guard !late.isEmpty else { return XCTFail("no late callback", file: file, line: line) }
        late.removeFirst()(code)
    }

    /// Runs the oldest held job on this thread and hands back its code, as the app's runner does from its queue. `code`
    /// instead skips the run and hands back that code (run's 4, a caught panic, keeps no result).
    func complete(code: Int32? = nil, file: StaticString = #filePath, line: UInt = #line) {
        guard !held.isEmpty else { return XCTFail("no job is with the runner", file: file, line: line) }
        let (job, done, _) = held.removeFirst()
        let c = code ?? job.run()
        done(c)
    }

    /// Completes until nothing is held (a completion may start the job that waited).
    func drain() {
        while !held.isEmpty { complete() }
    }
}

/// The prediction runner of the tests (docs/spec/macos-shell.md §14.2): jobs are held until the test completes them, on this thread, as the app's queue would
/// finish them and hand the code back through the main queue.
@MainActor
final class HeldPredRunner: PredRunner {
    private(set) var held: [(job: PredJob, done: @MainActor @Sendable (Int32) -> Void)] = []
    /// Jobs handed over so far.
    private(set) var received = 0

    func run(_ job: PredJob, done: @escaping @MainActor @Sendable (Int32) -> Void) {
        received += 1
        held.append((job, done))
    }

    /// Runs the oldest held job and hands back its code.
    func complete(file: StaticString = #filePath, line: UInt = #line) {
        guard !held.isEmpty else { return XCTFail("no job is with the runner", file: file, line: line) }
        let (job, done) = held.removeFirst()
        done(job.run())
    }

    /// Completes until nothing is held (a completion starts the job that waited).
    func drain() {
        while !held.isEmpty { complete() }
    }
}

/// The wait timers the shell asked for (`Shell.predSchedule`), fired by hand.
@MainActor
final class HeldTimers {
    private(set) var pending: [(ms: Int, fire: @MainActor @Sendable () -> Void)] = []
    func schedule(_ ms: Int, _ fire: @escaping @MainActor @Sendable () -> Void) { pending.append((ms, fire)) }
    /// Fires the newest timer (the older ones belong to waits a later job restarted: they do nothing when fired).
    func fireLast(file: StaticString = #filePath, line: UInt = #line) {
        guard let last = pending.popLast() else { return XCTFail("no timer", file: file, line: line) }
        last.fire()
    }
    func fireAll() {
        let all = pending
        pending = []
        all.forEach { $0.fire() }
    }
}

/// Counts rerank frees at the shell's injectable free function (docs/spec/semantic-rerank.md §10). The jobs are not freed until
/// `release()`, so no address is reused while a test runs: a job freed twice is counted as such, never undefined behaviour.
/// Lock-protected: the app's runner may drop the last reference on its queue.
final class FreeCounter: @unchecked Sendable {
    private let lock = NSLock()
    private var freedJobs: [UInt] = []
    private var seen: Set<UInt> = []
    private var twice = 0

    var free: @Sendable (OpaquePointer) -> Void { { [self] in record($0) } }

    private func record(_ job: OpaquePointer) {
        let bits = UInt(bitPattern: Int(bitPattern: UnsafeRawPointer(job)))
        lock.lock()
        defer { lock.unlock() }
        if seen.insert(bits).inserted { freedJobs.append(bits) } else { twice += 1 }
    }

    var freed: Int { lock.lock(); defer { lock.unlock() }; return freedJobs.count }
    var doubleFrees: Int { lock.lock(); defer { lock.unlock() }; return twice }

    /// Frees every recorded job once, for real.
    func release() {
        lock.lock()
        let jobs = freedJobs
        freedJobs = []
        lock.unlock()
        for bits in jobs { shanjie_rerank_free(OpaquePointer(bitPattern: bits)) }
    }
}

/// dev302 row 10 (期中報告明天要交): in the chat profile the n-gram's first is right and the small model keeps it, with and without the pack and the
/// colloquial table (CLI, 2026-10-27), so a finished job changes nothing (RerankTests.testNoChangeMakesNoCall). Before 通語 SJ-LM-7-9.7M: dev302 row 65 (since
/// classes-v5, whose chat n-gram gave 我等一下再過去 already; the sentence of the docs/spec/semantic-rerank.md §8.4 selftest before that), which the 通語 SJ-LM-7-9.7M n-gram gets
/// wrong again (`RerankRow`).
enum NoChangeRow {
    static let standardKeys = Layouts.keys("ㄑㄧˊ ㄓㄨㄥ ㄅㄠˋ ㄍㄠˋ ㄇㄧㄥˊ ㄊㄧㄢ ㄧㄠˋ ㄐㄧㄠ", eten: false)
    static let text = "期中報告明天要交"
}

/// v1.4.0 (docs/spec/semantic-rerank.md §8.4): homophones.txt row 10: in the chat profile with or without the bundled packs,
/// the n-gram's first is 政府決定廢止這項就規定 and the small model picks 政府決定廢止這項舊規定.
enum RerankRow {
    static let zhuyin = "ㄓㄥˋ ㄈㄨˇ ㄐㄩㄝˊ ㄉㄧㄥˋ ㄈㄟˋ ㄓˇ ㄓㄜˋ ㄒㄧㄤˋ ㄐㄧㄡˋ ㄍㄨㄟ ㄉㄧㄥˋ"
    static let standardKeys = Layouts.keys(zhuyin, eten: false)
    static let etenKeys = Layouts.keys(zhuyin, eten: true)
    static let ngram = "政府決定廢止這項就規定"
    static let reranked = "政府決定廢止這項舊規定"
}

/// dev302 row 25, the device sentence of the chat rerank: in the chat profile with no left context and
/// the bundled pack (RerankTests adds it for this sentence), the n-gram's first is 城市; tinylm-v3's chat values pick 程式
/// (tinylm-v2's did not).
enum DeviceRow {
    static let zhuyin = "ㄓˊ ㄒㄧㄥˊ ㄓㄜˋ ㄍㄜ˙ ㄔㄥˊ ㄕˋ"
    static let standardKeys = Layouts.keys(zhuyin, eten: false)
    static let ngram = "執行這個城市"
    static let reranked = "執行這個程式"
}

/// Does the real work in the call, for the rigs that look at the folder right after.
@MainActor
final class ImmediateBackupFlag: BackupFlag {
    func read(_ directory: URL, done: @escaping @MainActor @Sendable (Bool?) -> Void) { done(BackupFlagFile.read(directory)) }
    func write(_ excluded: Bool, _ directory: URL, done: @escaping @MainActor @Sendable (Bool) -> Void) { done(BackupFlagFile.write(excluded, directory)) }
}

/// A count kept from any thread.
final class Counted: @unchecked Sendable {
    private let lock = NSLock()
    private var n = 0
    var count: Int { lock.withLock { n } }
    func add() { lock.withLock { n += 1 } }
}

/// docs/spec/learning.md §11.1: the system that has not answered yet: every question and every change waits until the test answers it.
@MainActor
final class HeldBackupFlag: BackupFlag {
    private var reads: [@MainActor @Sendable (Bool?) -> Void] = []
    private var writes: [(excluded: Bool, done: @MainActor @Sendable (Bool) -> Void)] = []
    /// Questions asked so far.
    private(set) var asked = 0
    var pendingReads: Int { reads.count }
    var pendingWrites: [Bool] { writes.map(\.excluded) }

    func read(_ directory: URL, done: @escaping @MainActor @Sendable (Bool?) -> Void) { asked += 1; reads.append(done) }
    func write(_ excluded: Bool, _ directory: URL, done: @escaping @MainActor @Sendable (Bool) -> Void) { writes.append((excluded, done)) }
    func answerRead(_ excluded: Bool?, file: StaticString = #filePath, line: UInt = #line) {
        guard !reads.isEmpty else { return XCTFail("nothing was asked", file: file, line: line) }
        reads.removeFirst()(excluded)
    }
    func answerWrite(_ ok: Bool, file: StaticString = #filePath, line: UInt = #line) {
        guard !writes.isEmpty else { return XCTFail("no change is waiting", file: file, line: line) }
        writes.removeFirst().done(ok)
    }
}

/// docs/spec/macos-shell.md §2.1: a pack builder that never runs on its own. It holds each build until the test runs its work (on the test's thread) and delivers its
/// result (the `DispatchQueue.main.async` hop of `QueuePackBuilder`), so a result never lands at a time the test did not choose, and the moment between the
/// work and the delivery is a place a test can stand in.
@MainActor
final class HeldPackBuilder: PackBuilder {
    private struct Held {
        let work: @Sendable () -> PackBuildResult
        let done: @MainActor @Sendable (PackBuildResult) -> Void
        var result: PackBuildResult?
    }
    private var held: [Held] = []
    /// Builds handed over so far.
    private(set) var received = 0
    /// Builds not yet delivered.
    var pending: Int { held.count }
    private var disposedEngines: [BuiltEngine] = []
    /// Engines handed over to be freed and not freed yet (`flushDisposed` plays the builder's queue).
    var disposed: Int { disposedEngines.count }

    func dispose(_ engine: consuming BuiltEngine) { disposedEngines.append(engine) }

    func flushDisposed() { disposedEngines.removeAll() }

    func run(_ work: @escaping @Sendable () -> PackBuildResult, done: @escaping @MainActor @Sendable (PackBuildResult) -> Void) {
        received += 1
        held.append(Held(work: work, done: done))
    }

    /// Runs the oldest build's work now, without delivering it.
    func runWork(file: StaticString = #filePath, line: UInt = #line) {
        guard let i = held.firstIndex(where: { $0.result == nil }) else { return XCTFail("no build is waiting to run", file: file, line: line) }
        held[i].result = held[i].work()
    }

    /// Delivers the oldest build's result (running its work first if that did not happen yet).
    func deliver(file: StaticString = #filePath, line: UInt = #line) {
        guard !held.isEmpty else { return XCTFail("no build is held", file: file, line: line) }
        if held[0].result == nil { runWork(file: file, line: line) }
        let h = held.removeFirst()
        h.done(h.result!)
    }

    func complete(file: StaticString = #filePath, line: UInt = #line) {
        runWork(file: file, line: line)
        deliver(file: file, line: line)
    }
}

/// Runs the main run loop until `condition` holds or `timeout` passes; returns whether it held. The queue builder's result and `Shell.scheduleInstall` arrive through it.
@MainActor
func spin(timeout: TimeInterval = 30, until condition: () -> Bool = { false }) -> Bool {
    let end = Date(timeIntervalSinceNow: timeout)
    while !condition() && Date() < end { RunLoop.current.run(until: Date(timeIntervalSinceNow: 0.005)) }
    return condition()
}

/// Deterministic xorshift64 for the randomized tests: a fixed seed gives the same run everywhere.
struct Xorshift64 {
    private var state: UInt64
    init(seed: UInt64) { state = seed }
    mutating func next() -> UInt64 {
        state ^= state << 13
        state ^= state >> 7
        state ^= state << 17
        return state
    }
    /// 0..<n
    mutating func below(_ n: Int) -> Int { Int(next() % UInt64(n)) }
    mutating func pick<T>(_ a: [T]) -> T { a[below(a.count)] }
}

final class TestDataMtimeTests: XCTestCase {
    func testMtimeFollowsSymlinkToUpdatedTarget() throws {
        let fm = FileManager.default
        let dir = fm.temporaryDirectory.appendingPathComponent("shanjie-mtime-test-\(UUID().uuidString)", isDirectory: true)
        try fm.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? fm.removeItem(at: dir) }

        let target = dir.appendingPathComponent("target.txt")
        let link = dir.appendingPathComponent("link.txt")
        let t0 = Date(timeIntervalSince1970: 1_700_000_000)
        let t1 = Date(timeIntervalSince1970: 1_700_001_000)

        try Data("v1".utf8).write(to: target)
        try fm.setAttributes([.modificationDate: t0], ofItemAtPath: target.path)
        try fm.createSymbolicLink(at: link, withDestinationURL: target)

        XCTAssertEqual(TestData.mtime(link.path), t0)

        try fm.setAttributes([.modificationDate: t1], ofItemAtPath: target.path)
        let linkLstatMtime = (try fm.attributesOfItem(atPath: link.path))[.modificationDate] as? Date
        XCTAssertNotEqual(linkLstatMtime, t1)
        XCTAssertEqual(TestData.mtime(link.path), t1)
    }
}
