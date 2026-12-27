import AppKit
import XCTest
@testable import ShanjieKit
@testable import ShanjieSettingsKit

/// docs/spec/prediction.md acceptance 1: the shell through the real core.
@MainActor
final class BrowserFirstSyllableTests: XCTestCase {
    private var resources: URL!
    private let chrome = "com.google.Chrome"

    override func setUp() async throws {
        resources = try XCTUnwrap(TestData.resources())
    }

    /// The switch on, unless a test passes its own store: the rule's tests are about it on (never chosen is off since Chrome 157).
    private func makeShell(_ store: MemoryPredictionStore = MemoryPredictionStore(browserFirstSyllable: true), abbreviation: Bool = false, rawPreedit: Bool = false) -> Shell {
        let shell = Shell(resources: resources, panel: FakePanel(), isSecureInput: { false }, layoutStore: MemoryLayoutStore(), learningDirectory: nil, dialogs: FakeDialogs(), demoteStore: MemoryDemoteStore(), predictionStore: store, abbreviationStore: MemoryAbbreviationStore(abbreviation), englishStore: MemoryEnglishStore(overwrite: true), acgPackStore: MemoryAcgPackStore(), quotePackStore: MemoryQuotePackStore(), glassTintStore: MemoryGlassTintStore(), candidateOrientationStore: MemoryCandidateOrientationStore(), rerankStore: MemoryRerankStore(), rerankRunner: HeldRerankRunner(), profileModeStore: MemoryProfileModeStore(), appProfileStore: MemoryAppProfileStore(), spacingStore: MemorySpacingStore())
        if rawPreedit { SettingsModel(shell: shell).setEnglishRawPreedit(true) }
        XCTAssertNotNil(shell.engine)
        return shell
    }

    /// Whether the panel is visible after each key of ㄋ ㄧ ˇ (你), then ㄏ (the second syllable's first key).
    private func visibility(bundle: String, shell: Shell? = nil) -> [Bool] {
        let c = Controller(shell ?? makeShell(), bundle: bundle)
        c.session.activate()
        return "su3c".map { k in
            c.type(String(k))
            return c.panel.visible
        }
    }

    /// (a) In a browser the first syllable shows no row, the second syllable's first key does.
    func testABrowserHidesTheRowForTheFirstSyllableOnly() {
        XCTAssertEqual(visibility(bundle: chrome), [false, false, false, true])
    }

    /// Crest and Aside (bundle IDs read off a machine) behave like Chrome.
    func testCrestAndAsideHideTheRowForTheFirstSyllable() {
        for bundle in ["com.pauldavis.crest", "at.studio.AsideBrowser"] {
            XCTAssertEqual(visibility(bundle: bundle), visibility(bundle: chrome), bundle)
        }
    }

    /// (b) Outside the list nothing changes; (c) the switch off is the same.
    func testOtherAppsAndTheSwitchOffKeepTheRow() {
        let textEdit = visibility(bundle: "com.apple.TextEdit")
        XCTAssertEqual(textEdit, [true, true, true, true], "every key has a row in a text view")
        XCTAssertEqual(visibility(bundle: chrome, shell: makeShell(MemoryPredictionStore(browserFirstSyllable: false))), textEdit)
    }

    /// (d) Tab enters the hidden row, which then shows; (e) ↓ opens the candidate window, which shows.
    func testTabAndDownStillShow() {
        let c = Controller(makeShell(), bundle: chrome)
        c.session.activate()
        c.type("s")
        XCTAssertFalse(c.panel.visible)
        XCTAssertTrue(c.press(48))  // Tab
        XCTAssertTrue(c.panel.visible)
        XCTAssertEqual(c.panel.selected, 0)
        c.press(Keys.esc)
        c.press(Keys.esc)
        let d = Controller(makeShell(), bundle: chrome)
        d.session.activate()
        d.type("su3")
        XCTAssertFalse(d.panel.visible)
        XCTAssertTrue(d.press(125))  // ↓
        XCTAssertTrue(d.panel.visible)
        XCTAssertGreaterThanOrEqual(d.panel.selected, 0)
    }

    /// (f) The one-syllable rule on the preedit.
    func testSingleSyllable() {
        for s in ["", "ㄘ", "ㄘㄜ", "ㄘㄜˋ", "測", "1"] { XCTAssertTrue(Shell.singleSyllable(s), s) }
        for s in ["測ㄕ", "測試", "ㄘ測"] { XCTAssertFalse(Shell.singleSyllable(s), s) }
        XCTAssertTrue(Shell.singleSyllable("su", unfinished: NSRange(location: 0, length: 2)))
        XCTAssertFalse(Shell.singleSyllable("你cl", unfinished: NSRange(location: 1, length: 2)))
        XCTAssertFalse(Shell.singleSyllable("😀cl", unfinished: NSRange(location: 2, length: 2)))
        XCTAssertFalse(Shell.singleSyllable("su", unfinished: NSRange(location: 9, length: 2)), "invalid ranges fall back to the original rule")
    }

    func testRawPreeditHidesOnlyTheFirstSyllableAndKeepsExplicitSelection() {
        XCTAssertEqual(visibility(bundle: chrome, shell: makeShell(rawPreedit: true)), [false, false, false, true])
        XCTAssertEqual(visibility(bundle: "com.apple.TextEdit", shell: makeShell(rawPreedit: true)), [true, true, true, true])
        XCTAssertEqual(visibility(bundle: chrome, shell: makeShell(MemoryPredictionStore(browserFirstSyllable: false), rawPreedit: true)), [true, true, true, true])
        let c = Controller(makeShell(rawPreedit: true), bundle: chrome)
        c.session.activate()
        c.type("su")
        XCTAssertEqual(c.client.marked, "su")
        XCTAssertFalse(c.panel.visible)
        c.press(48) // Tab enters the hidden row.
        XCTAssertTrue(c.panel.visible)
        XCTAssertEqual(c.panel.selected, 0)
        c.press(Keys.esc)
        c.press(125) // Down explicitly opens candidates over the unfinished unit.
        XCTAssertTrue(c.panel.visible)
        XCTAssertGreaterThanOrEqual(c.panel.selected, 0)
    }

    /// (g) The rule reads no bundle ID of its own: after `activate` no key reads it, in the list or not.
    func testNoBundleReadPerKeyAfterActivate() {
        for bundle in [chrome, "com.apple.TextEdit"] {
            let c = Controller(makeShell(), bundle: bundle)
            c.session.activate()
            for k in "su3c" {
                let before = c.client.bundleReads
                c.type(String(k))
                XCTAssertEqual(c.client.bundleReads - before, 0, "\(bundle) \(k)")
            }
        }
    }

    /// (h) Never chosen is off; the settings model turns it on and off, the store keeps each, a new shell reads it.
    func testTheSwitchIsStored() {
        let store = MemoryPredictionStore()
        let model = SettingsModel(shell: makeShell(store))
        XCTAssertFalse(model.browserFirstSyllable)
        XCTAssertFalse(makeShell(store).browserFirstSyllableOn)
        model.setBrowserFirstSyllable(true)
        XCTAssertEqual(store.browserFirstSyllable, true)
        XCTAssertTrue(makeShell(store).browserFirstSyllableOn)
        model.setBrowserFirstSyllable(false)
        XCTAssertEqual(store.browserFirstSyllable, false)
        XCTAssertFalse(makeShell(store).browserFirstSyllableOn)
    }

    /// Never chosen (the default since Chrome 157 places the first syllable right): a browser shows the row on every key, as a text view does.
    func testNeverChosenShowsTheRowInABrowser() {
        XCTAssertEqual(visibility(bundle: chrome, shell: makeShell(MemoryPredictionStore())), [true, true, true, true])
    }

    /// (i) An output that is not a key (the prediction switch's snapshot) follows the same rule.
    func testANonKeyOutputFollowsTheRule() {
        let c = Controller(makeShell(), bundle: chrome)
        c.session.activate()
        c.type("s")
        c.session.perform(.togglePrediction)
        c.session.perform(.togglePrediction)  // on again: the snapshot recomputes the row
        XCTAssertFalse(c.panel.visible)
        let t = Controller(makeShell(), bundle: "com.apple.TextEdit")
        t.session.activate()
        t.type("s")
        t.session.perform(.togglePrediction)
        t.session.perform(.togglePrediction)
        XCTAssertTrue(t.panel.visible, "outside the list the same snapshot shows the row")
    }

    /// (j) With 可省略韻母 on, ㄋ ㄔ are two units the row alone resolves, so it shows.
    func testAbbreviationOnKeepsTheRow() {
        let c = Controller(makeShell(abbreviation: true), bundle: chrome)
        c.session.activate()
        c.type("st")
        XCTAssertEqual(c.client.marked, "ㄋㄔ")
        XCTAssertTrue(c.panel.visible)
    }
}
