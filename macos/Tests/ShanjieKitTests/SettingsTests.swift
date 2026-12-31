import AppKit
import CShanjie
import XCTest
@testable import ShanjieKit
@testable import ShanjieSettingsKit

/// docs/spec/macos-shell.md §9.3: the settings window's model drives the same Shell
/// setters and stores as the menu, follows the menu through the Shell's notification, and the glass
/// tint is stored, converted and handed to the panel on every show.
@MainActor
final class SettingsTests: XCTestCase {
    private var resources: URL!

    override func setUp() async throws {
        resources = try XCTUnwrap(TestData.resources())
    }

    private struct Rig {
        var shell: Shell
        var model: SettingsModel
        var controller: Controller
        var layout: MemoryLayoutStore, demote: MemoryDemoteStore, prediction: MemoryPredictionStore, abbreviation: MemoryAbbreviationStore, english: MemoryEnglishStore
        var acg: MemoryAcgPackStore, quote: MemoryQuotePackStore, tint: MemoryGlassTintStore, beauty: MemoryBeautyPackStore, meme: MemoryMemePackStore, medical: MemoryMedicalPackStore, legal: MemoryLegalPackStore, astro: MemoryAstroPackStore, acgmeme: MemoryAcgmemePackStore
        var dialogs: FakeDialogs
        var shift: MemoryShiftToggleStore
    }

    private func rig(secure: Bool = false, learning: URL? = nil, savedQuote: Bool? = nil) -> Rig {
        let shift = MemoryShiftToggleStore()
        let layout = MemoryLayoutStore(), demote = MemoryDemoteStore(), prediction = MemoryPredictionStore(), abbreviation = MemoryAbbreviationStore()
        let acg = MemoryAcgPackStore(), quote = MemoryQuotePackStore(savedQuote), beauty = MemoryBeautyPackStore(), meme = MemoryMemePackStore(), medical = MemoryMedicalPackStore(), legal = MemoryLegalPackStore(), astro = MemoryAstroPackStore(), acgmeme = MemoryAcgmemePackStore(), tint = MemoryGlassTintStore(), dialogs = FakeDialogs(), english = MemoryEnglishStore(false)  // saved off: the default is on (docs/spec/english-mixed.md §1.1, §11), the tests below start from off
        let shell = Shell(resources: resources, panel: FakePanel(), isSecureInput: { secure }, layoutStore: layout,
                          learningDirectory: learning, dialogs: dialogs, demoteStore: demote, predictionStore: prediction, abbreviationStore: abbreviation, englishStore: english,
                          acgPackStore: acg, quotePackStore: quote, glassTintStore: tint, candidateOrientationStore: MemoryCandidateOrientationStore(), rerankStore: MemoryRerankStore(), rerankRunner: HeldRerankRunner(), profileModeStore: MemoryProfileModeStore(), appProfileStore: MemoryAppProfileStore(), spacingStore: MemorySpacingStore(), beautyPackStore: beauty, memePackStore: meme, medicalPackStore: medical, legalPackStore: legal, astroPackStore: astro, acgmemePackStore: acgmeme, shiftToggleStore: shift, backupFlag: ImmediateBackupFlag())
        XCTAssertNotNil(shell.engine)
        return Rig(shell: shell, model: SettingsModel(shell: shell), controller: Controller(shell),
                   layout: layout, demote: demote, prediction: prediction, abbreviation: abbreviation, english: english, acg: acg, quote: quote, tint: tint, beauty: beauty, meme: meme, medical: medical, legal: legal, astro: astro, acgmeme: acgmeme, dialogs: dialogs, shift: shift)
    }

    private func item(_ r: Rig, _ a: MenuEntry.Action) -> MenuEntry? { r.controller.session.menu.first { $0.action == a } }

    // MARK: same setters and stores as the menu, both directions

    func testPredictionFromTheWindowReachesStoreAndMenu() {
        let r = rig()
        XCTAssertTrue(r.model.prediction)
        r.model.setPrediction(false)
        XCTAssertEqual(r.prediction.prediction, false)
        XCTAssertEqual(item(r, .togglePrediction)?.checked, false)
        XCTAssertFalse(r.model.prediction)
        r.controller.session.perform(.togglePrediction)  // the menu, then the model follows
        XCTAssertTrue(r.model.prediction, "the model did not follow the menu")
    }

    /// docs/spec/prediction.md §6: the window's "可省略韻母" goes through the same setter and store as the menu item, the two stay in sync,
    /// and the menu item is greyed (checkmark kept) while the prediction row is off, which is what the window's toggle follows.
    func testAbbreviationFromTheWindowReachesStoreAndMenuAndFollowsPrediction() {
        let r = rig()
        XCTAssertFalse(r.model.abbreviation)
        r.model.setAbbreviation(true)
        XCTAssertEqual(r.abbreviation.abbreviation, true)
        XCTAssertEqual(item(r, .toggleAbbreviation)?.checked, true)
        r.controller.session.perform(.toggleAbbreviation)
        XCTAssertFalse(r.model.abbreviation, "the model did not follow the menu")
        r.model.setAbbreviation(true)
        r.model.setPrediction(false)
        XCTAssertEqual(item(r, .toggleAbbreviation)?.enabled, false)
        XCTAssertEqual(item(r, .toggleAbbreviation)?.checked, true, "greyed, still showing the setting")
        XCTAssertFalse(r.model.prediction)
        XCTAssertTrue(r.model.abbreviation)
        r.model.setPrediction(true)
        XCTAssertEqual(item(r, .toggleAbbreviation)?.enabled, true)
    }

    /// docs/spec/english-mixed.md §1.1: nothing saved is on; a saved off stays off; the line under the toggle is the spec's. (Its place in the window,
    /// right under the toggle, is in the app target's form, which has no tests: the shipping layout cannot be observed here.)
    func testEnglishMixingDefaultsOnAndTheNoteIsTheSpecsLine() throws {
        let shell = Shell(resources: resources, panel: FakePanel(), isSecureInput: { false }, layoutStore: MemoryLayoutStore(),
                          learningDirectory: nil, dialogs: FakeDialogs(), demoteStore: MemoryDemoteStore(), predictionStore: MemoryPredictionStore(), abbreviationStore: MemoryAbbreviationStore(), englishStore: MemoryEnglishStore(overwrite: true),
                          acgPackStore: MemoryAcgPackStore(), quotePackStore: MemoryQuotePackStore(), glassTintStore: MemoryGlassTintStore(), candidateOrientationStore: MemoryCandidateOrientationStore(), rerankStore: MemoryRerankStore(), rerankRunner: HeldRerankRunner(), profileModeStore: MemoryProfileModeStore(), appProfileStore: MemoryAppProfileStore(), spacingStore: MemorySpacingStore())
        XCTAssertTrue(SettingsModel(shell: shell).english, "nothing saved is on")
        XCTAssertFalse(rig().model.english, "a saved off stays off")
        XCTAssertEqual(MenuEntry.Text.englishDigitsNote, "打英文不用切換輸入法：打的字不可能是注音時直接變成英文，留在組字區；按空白才發現音節不存在（例如 or）也一樣，那一種要用 Backspace 修，不能按 Esc 變回注音；數字列的鍵也會打出數字（例如 2026年、3.14）。")
    }

    /// docs/spec/english-mixed.md §1.1, §11 / 5.3: the window's 中英混打（實驗） goes through the same setter and store as the menu item, the two stay in
    /// sync, and its enabled state is the menu item's. The toggle's
    /// place in the window (right after 即時預測, as in the menu) is in the app target's form, which has no tests.
    func testEnglishFromTheWindowReachesStoreAndMenu() {
        let r = rig()
        XCTAssertFalse(r.model.english, "saved off")
        XCTAssertTrue(r.model.englishEnabled)
        r.model.setEnglish(true)
        XCTAssertEqual(r.english.english, true)
        XCTAssertEqual(item(r, .toggleEnglish)?.checked, true)
        r.controller.session.perform(.toggleEnglish)
        XCTAssertFalse(r.model.english, "the model did not follow the menu")
        XCTAssertEqual(r.english.english, false)
    }

    /// docs/spec/english-mixed.md §1.2: the Eten layout records no shadow, so the menu item and the window's toggle are
    /// greyed there too (setting kept), and enabled again back in the standard layout. Both directions of the layout change: the
    /// window's picker and the menu's item.
    func testEnglishIsGreyedInTheEtenLayout() {
        let r = rig()
        r.model.setEnglish(true)
        XCTAssertEqual(item(r, .toggleEnglish)?.enabled, true)
        XCTAssertTrue(r.model.englishEnabled)
        r.model.selectLayout(.eten)
        XCTAssertEqual(item(r, .toggleEnglish)?.enabled, false, "the menu item in Eten")
        XCTAssertEqual(item(r, .toggleEnglish)?.checked, true, "greyed, still showing the setting")
        XCTAssertFalse(r.model.englishEnabled, "the window's toggle in Eten")
        XCTAssertTrue(r.model.english)
        r.controller.session.perform(.layout(.standard))
        XCTAssertEqual(item(r, .toggleEnglish)?.enabled, true)
        XCTAssertTrue(r.model.englishEnabled, "the window followed the menu's layout change")
    }

    /// docs/spec/english-mixed.md §11 / 5.2 with docs/spec/english-mixed.md §10.1: the window's 重複打同一個位置算英文 choice has no value false (the store stays nil until chosen), goes to the
    /// store, and is greyed with the 中英混打 switch off, and with the switch greyed (Eten); the setting is kept. The
    /// notes under the two choices are the spec's lines, and the "英文的顯示" choice is gone.
    func testEnglishOverwriteChoiceStoresAndFollowsTheSwitch() {
        let r = rig()
        XCTAssertFalse(r.model.englishOverwrite, "default false")
        XCTAssertNil(r.english.englishOverwrite, "never chosen")
        XCTAssertFalse(r.model.englishOverwriteEnabled, "the switch is off")
        r.model.setEnglish(true)
        XCTAssertTrue(r.model.englishOverwriteEnabled)
        r.model.setEnglishOverwrite(true)
        XCTAssertEqual(r.english.englishOverwrite, true)
        XCTAssertTrue(r.model.englishOverwrite)
        XCTAssertTrue(r.model.englishOverwriteEnabled, "the choice itself does not grey it")
        r.model.selectLayout(.eten)
        XCTAssertFalse(r.model.englishOverwriteEnabled, "Eten greys the switch and so the choice")
        XCTAssertTrue(r.model.englishOverwrite, "the setting is kept")
        r.controller.session.perform(.layout(.standard))
        XCTAssertTrue(r.model.englishOverwriteEnabled)
        r.controller.session.perform(.toggleEnglish)
        XCTAssertFalse(r.model.englishOverwriteEnabled, "the menu's switch off greys it too")
        XCTAssertEqual(MenuEntry.Text.englishOverwrite, "重複打同一個位置算英文")
        XCTAssertEqual(MenuEntry.Text.englishOverwriteNote, "ok、rust、gta6 這類字要靠它。開了之後，用重打同一個位置來改錯的注音也會變成英文（馬上按 Esc 變回注音）。")
        XCTAssertEqual(MenuEntry.Text.englishKeyOrderNote, "打了聲調鍵才發現音節不存在時，整段變成英文（馬上按 Esc 變回注音）；「快打時鍵序顛倒不當英文」關著時，注音鍵沒照順序也會變成英文。")
        XCTAssertEqual(MenuEntry.Text.englishReversalGuard, "快打時鍵序顛倒不當英文")
        XCTAssertEqual(MenuEntry.Text.englishReversalGuardNote, "快打時，同一個字的注音鍵先後顛倒（例如 ㄍㄜˋ 打成 ㄜㄍˋ）照注音處理，不會變成英文。關掉而且「依按鍵順序判斷英文」開著時，ls、mv 這類字不用按 Shift，但快打容易誤觸。")
    }

    /// docs/spec/english-mixed.md §1.1, §3.2 / 3.4: the window's 快打時鍵序顛倒不當英文 choice has no value true (the store stays nil until chosen), goes to
    /// the store as false when turned off, and is greyed on the key-order choice's conditions (switch off, Eten); the setting is kept.
    func testEnglishReversalGuardChoiceStoresAndFollowsTheSwitch() {
        let r = rig()
        XCTAssertTrue(r.model.englishReversalGuard, "default true")
        XCTAssertNil(r.english.englishReversalGuard, "never chosen")
        XCTAssertFalse(r.model.englishReversalGuardEnabled, "the switch is off")
        r.model.setEnglish(true)
        XCTAssertTrue(r.model.englishReversalGuardEnabled)
        r.model.setEnglishReversalGuard(false)
        XCTAssertEqual(r.english.englishReversalGuard, false)
        XCTAssertFalse(r.model.englishReversalGuard)
        XCTAssertTrue(r.model.englishReversalGuardEnabled, "the choice itself does not grey it")
        r.model.setEnglishKeyOrder(false)
        XCTAssertFalse(r.model.englishReversalGuardEnabled, "key order off greys it: trigger (b) cannot fire")
        XCTAssertFalse(r.model.englishReversalGuard, "the setting is kept")
        r.model.setEnglishKeyOrder(true)
        XCTAssertTrue(r.model.englishReversalGuardEnabled)
        r.model.selectLayout(.eten)
        XCTAssertFalse(r.model.englishReversalGuardEnabled, "Eten greys it")
        XCTAssertFalse(r.model.englishReversalGuard, "the setting is kept")
        r.controller.session.perform(.layout(.standard))
        XCTAssertTrue(r.model.englishReversalGuardEnabled)
        r.controller.session.perform(.toggleEnglish)
        XCTAssertFalse(r.model.englishReversalGuardEnabled, "the menu's switch off greys it too")
    }

    /// docs/spec/english-mixed.md §11 / 5.3 with zhen-revert's default: the window's 依按鍵順序判斷英文 choice has no value true (the store stays nil
    /// until chosen; a saved false stays false), goes to the store, and is greyed on the overwrite choice's conditions: the 中英混打 switch
    /// off, the Eten layout; the setting is kept.
    func testEnglishKeyOrderChoiceStoresAndFollowsTheSwitch() {
        let r = rig()
        XCTAssertTrue(r.model.englishKeyOrder, "default true")
        XCTAssertNil(r.english.englishKeyOrder, "never chosen")
        XCTAssertFalse(r.model.englishKeyOrderEnabled, "the switch is off")
        r.model.setEnglish(true)
        XCTAssertTrue(r.model.englishKeyOrderEnabled)
        r.model.setEnglishKeyOrder(false)
        XCTAssertEqual(r.english.englishKeyOrder, false)
        XCTAssertFalse(r.model.englishKeyOrder)
        XCTAssertTrue(r.model.englishKeyOrderEnabled, "the choice itself does not grey it")
        r.model.selectLayout(.eten)
        XCTAssertFalse(r.model.englishKeyOrderEnabled, "Eten greys it")
        XCTAssertFalse(r.model.englishKeyOrder, "the setting is kept")
        r.controller.session.perform(.layout(.standard))
        XCTAssertTrue(r.model.englishKeyOrderEnabled)
        r.controller.session.perform(.toggleEnglish)
        XCTAssertFalse(r.model.englishKeyOrderEnabled, "the menu's switch off greys it too")
    }

    /// docs/spec/semantic-rerank.md §8.2: the window's 語意校正 goes through the same setter as the menu item, the two stay in sync, and with the
    /// demotion table off the menu item is greyed (checkmark kept), which the window's toggle follows through `demote` (F11).
    func testRerankFromTheWindowReachesMenuAndFollowsDemote() {
        let r = rig()
        XCTAssertTrue(r.model.rerank, "never chosen: on (docs/spec/semantic-rerank.md §1.2, §8.2)")
        XCTAssertEqual(item(r, .toggleRerank)?.checked, true)
        r.model.setRerank(false)
        XCTAssertFalse(r.shell.rerankOn)
        XCTAssertEqual(item(r, .toggleRerank)?.checked, false)
        XCTAssertFalse(r.model.rerank)
        r.controller.session.perform(.toggleRerank)
        XCTAssertTrue(r.model.rerank, "the model did not follow the menu")
        r.model.setDemote(false)
        XCTAssertFalse(r.model.demote, "the window greys 語意校正 on this")
        XCTAssertEqual(item(r, .toggleRerank)?.enabled, false)
        XCTAssertEqual(item(r, .toggleRerank)?.checked, true, "greyed, still showing the setting")
        r.model.setDemote(true)
        XCTAssertEqual(item(r, .toggleRerank)?.enabled, true)
    }

    func testDemoteFromTheWindowReachesStoreAndMenu() {
        let r = rig()
        r.model.setDemote(false)
        XCTAssertEqual(r.demote.demote, false)
        XCTAssertEqual(item(r, .toggleDemote)?.checked, false)
        r.controller.session.perform(.toggleDemote)
        XCTAssertTrue(r.model.demote, "the model did not follow the menu")
    }

    /// 用哪一側的 Shift (docs/spec/keys-and-composition.md §9.1): both when nothing is stored, stored by raw value, greyed while the toggle is off.
    func testShiftSidePickerDefaultsStoresAndFollowsTheToggle() {
        let r = rig()
        XCTAssertEqual(r.model.shiftSide, .both, "nothing stored")
        XCTAssertNil(r.shift.shiftSide)
        XCTAssertFalse(r.model.shiftSideEnabled, "greyed: the toggle is off")
        r.model.setShiftToggle(true)
        XCTAssertTrue(r.model.shiftSideEnabled)
        for side in [ShiftTap.Side.right, .left, .both] {
            r.model.setShiftSide(side)
            XCTAssertEqual(r.shift.shiftSide, side.rawValue)
            XCTAssertEqual(r.model.shiftSide, side)
            XCTAssertEqual(r.shell.shiftSide, side)
        }
        r.model.setShiftToggle(false)
        XCTAssertFalse(r.model.shiftSideEnabled)
    }

    /// 標點排列 (docs/spec/keys-and-composition.md §8.1): macOS 注音 when nothing is stored or the value is unknown, stored by raw value.
    func testPunctLayoutPickerDefaultsAndStores() {
        let r = rig()
        XCTAssertEqual(r.model.punctLayout, .apple, "nothing stored")
        XCTAssertNil(r.layout.punctLayout)
        r.model.setPunctLayout(.mcbopomofo)
        XCTAssertEqual(r.layout.punctLayout, "mcbopomofo")
        XCTAssertEqual(r.model.punctLayout, .mcbopomofo)
        r.model.setPunctLayout(.apple)
        XCTAssertEqual(r.layout.punctLayout, "apple")
        XCTAssertEqual(r.model.punctLayout, .apple)
        XCTAssertEqual(PunctLayout(stored: "vchewing"), .apple, "an unknown value")
        XCTAssertEqual(PunctLayout(stored: nil), .apple)
        XCTAssertEqual(PunctLayout(stored: "mcbopomofo"), .mcbopomofo)
        XCTAssertEqual(PunctLayout(stored: "pinyin"), .pinyin)
        XCTAssertEqual(PunctLayout.pinyin.code, 3)

        // Layout-aware picker preserves .pinyin when switching to Zhuyin and shows fallback + note.
        XCTAssertFalse(r.model.punctLayoutSupportsPinyin)
        r.model.selectLayout(.flypy)
        XCTAssertTrue(r.model.punctLayoutSupportsPinyin)
        r.model.setPunctLayout(.pinyin)
        XCTAssertEqual(r.layout.punctLayout, "pinyin")
        XCTAssertEqual(r.model.punctLayout, .pinyin)
        XCTAssertEqual(r.model.displayedPunctLayout, .pinyin)
        XCTAssertNil(r.model.punctLayoutPreservedNote)

        for zhuyin in [InputMode.standard, InputMode.eten] {
            r.model.selectLayout(zhuyin)
            XCTAssertFalse(r.model.punctLayoutSupportsPinyin)
            XCTAssertEqual(r.layout.punctLayout, "pinyin", "stored value preserved on switch to Zhuyin")
            XCTAssertEqual(r.model.punctLayout, .pinyin)
            XCTAssertEqual(r.model.displayedPunctLayout, .apple)
            XCTAssertEqual(r.model.punctLayoutPreservedNote, MenuEntry.Text.punctLayoutPreservedNote)
        }

        r.model.selectLayout(.pinyin)
        XCTAssertTrue(r.model.punctLayoutSupportsPinyin)
        XCTAssertEqual(r.model.displayedPunctLayout, .pinyin)
        XCTAssertNil(r.model.punctLayoutPreservedNote)

        // Actively picking another layout in Zhuyin updates the stored setting and clears the note.
        r.model.selectLayout(.standard)
        r.model.setPunctLayout(.mcbopomofo)
        XCTAssertEqual(r.layout.punctLayout, "mcbopomofo")
        XCTAssertEqual(r.model.displayedPunctLayout, .mcbopomofo)
        XCTAssertNil(r.model.punctLayoutPreservedNote)
    }

    func testLayoutPickerCallsSelectLayout() {
        let r = rig()
        r.model.selectLayout(.eten)
        XCTAssertEqual(r.layout.layout, "eten")
        XCTAssertEqual(r.controller.session.layout, .eten)
        XCTAssertEqual(r.model.layout, .eten)
        r.controller.session.perform(.layout(.standard))
        XCTAssertEqual(r.model.layout, .standard, "the model did not follow the menu")
    }

    func testAcgPackSwitchRebuildsTheEngineLikeTheMenu() {
        let r = rig()
        let before = r.shell.engine
        r.model.setAcgPack(false)
        XCTAssertEqual(r.acg.acgPack, false)
        XCTAssertFalse(r.model.acgPack)
        XCTAssertTrue(r.shell.engine !== before, "no rebuild")
        r.controller.session.perform(.toggleAcgPack)
        XCTAssertTrue(r.model.acgPack, "the model did not follow the menu")
    }

    /// docs/spec/lexicon-and-packs.md §7.2, §4.1, §4.2, §7.3: an unset `quotePack` is off, so the mask handed to `shanjie_engine_new_packs` is the ACG, IT, meme and beauty bits (1 | 4 | 8 | 16 = 29);
    /// the toggle stores `true`, rebuilds the engine, and adds bit1 (31). The switches are independent bits of one mask.
    func testQuotePackIsOffUntilChosenAndTheMaskFollowsTheSwitches() {
        let r = rig()
        XCTAssertNil(r.quote.quotePack)
        XCTAssertFalse(r.model.quotePack)
        XCTAssertEqual(r.shell.packMask, 29, "an unset quotePack must leave the mask at the ACG, IT, meme and beauty bits")
        XCTAssertEqual(r.shell.packMask, UInt32(SHANJIE_PACK_DEFAULT), "the first settings are the packs packs-default.sjpk holds (docs/spec/pack-layer-binary.md §1)")
        let before = r.shell.engine
        r.model.setQuotePack(true)
        XCTAssertEqual(r.quote.quotePack, true)
        XCTAssertTrue(r.model.quotePack)
        XCTAssertTrue(r.shell.engine !== before, "no rebuild")
        XCTAssertEqual(r.shell.packMask, 31)
        r.model.setAcgPack(false)
        XCTAssertEqual(r.shell.packMask, 30, "the ACG switch must not take the quote bit with it")
        let again = r.shell.engine
        r.model.setQuotePack(true)
        XCTAssertTrue(r.shell.engine === again, "the same value must not rebuild")
        r.model.setQuotePack(false)
        XCTAssertEqual(r.quote.quotePack, false)
        XCTAssertEqual(r.shell.packMask, 28, "the IT, meme and beauty bits stay")
    }

    /// docs/spec/lexicon-and-packs.md §7.3, through the shipping path (Shell, then `shanjie_engine_new_packs`): a synthetic row in `packs/quotes-add.tsv`
    /// (倪好 at score 0.0, which beats the n-gram's 你好 for ㄋㄧˇ ㄏㄠˇ; the 通語 SJ-LM-7 files already spell the original fixture 不要迷戀哥 without the pack) is the decode only while the switch is on, and a stored `true` is read at startup.
    func testQuotePackSwitchChangesTheTypedResult() throws {
        let packs = resources.appendingPathComponent("packs")
        try FileManager.default.createDirectory(at: packs, withIntermediateDirectories: true)
        try "ㄋㄧˇ-ㄏㄠˇ\t倪好\t0.0\tquotes\n".write(to: packs.appendingPathComponent("quotes-add.tsv"), atomically: true, encoding: .utf8)
        let typed = { (r: Rig) -> String in
            r.controller.session.activate()
            r.controller.type("su3cl3")
            let marked = r.controller.client.marked
            r.controller.press(Keys.esc)
            return marked
        }
        let r = rig()
        XCTAssertEqual(typed(r), "你好", "off: the n-gram alone")
        r.model.setQuotePack(true)
        XCTAssertEqual(typed(r), "倪好", "on: the rebuilt engine got the pack")
        r.model.setQuotePack(false)
        XCTAssertEqual(typed(r), "你好", "off again")
        let saved = rig(savedQuote: true)
        XCTAssertTrue(saved.model.quotePack)
        XCTAssertEqual(typed(saved), "倪好", "a saved true is in effect at startup")
    }

    func testItPackSwitchFromTheWindowReachesStoreAndMenuLine() throws {
        let packs = resources.appendingPathComponent("packs")
        try FileManager.default.createDirectory(at: packs, withIntermediateDirectories: true)
        try TestData.itPackRow.write(to: packs.appendingPathComponent("it-add.tsv"), atomically: true, encoding: .utf8)
        let r = rig()
        let before = r.shell.engine
        let line = { r.controller.session.menu.packLines }
        XCTAssertTrue(r.model.itPack, "default on")
        XCTAssertEqual(line(), ["資訊與 AI 詞"])
        r.model.setItPack(false)
        XCTAssertFalse(r.model.itPack)
        XCTAssertNil(line(), "the menu line follows the switch")
        XCTAssertTrue(r.shell.engine !== before, "no rebuild")
        r.controller.session.perform(.toggleItPack)
        XCTAssertTrue(r.model.itPack, "the model did not follow the menu")
    }

    /// docs/spec/lexicon-and-packs.md §4.2, §8.3: `beautyPack` never set is on (the mask has SHANJIE_PACK_BEAUTY, 16), the window switch stores the choice, rebuilds the engine and takes only its own bit,
    /// the menu line follows (the fixture has no other pack file), and the typed result changes: the fixture row is the first candidate only while the switch is on.
    func testBeautyPackSwitchFromTheWindowReachesStoreMaskAndTypedResult() throws {
        let packs = resources.appendingPathComponent("packs")
        try FileManager.default.createDirectory(at: packs, withIntermediateDirectories: true)
        try TestData.beautyPackRow.write(to: packs.appendingPathComponent("beauty-add.tsv"), atomically: true, encoding: .utf8)
        let typed = { (r: Rig) -> String in
            r.controller.session.activate()
            r.controller.type(TestData.beautyPackKeys)
            let marked = r.controller.client.marked
            r.controller.press(Keys.esc)
            return marked
        }
        let r = rig()
        let before = r.shell.engine
        let line = { r.controller.session.menu.packLines }
        XCTAssertNil(r.beauty.beautyPack)
        XCTAssertTrue(r.model.beautyPack, "default on")
        XCTAssertEqual(r.shell.packMask & CoreEngine.packBeauty, CoreEngine.packBeauty, "an unset beautyPack is in the mask")
        XCTAssertEqual(line(), ["美妝與保養詞"])
        XCTAssertEqual(typed(r), "碧莉菁華")
        r.model.setBeautyPack(false)
        XCTAssertEqual(r.beauty.beautyPack, false)
        XCTAssertFalse(r.model.beautyPack)
        XCTAssertTrue(r.shell.engine !== before, "no rebuild")
        XCTAssertEqual(r.shell.packMask & CoreEngine.packBeauty, 0, "off: the bit is gone")
        XCTAssertEqual(r.shell.packMask, 13, "the ACG, IT and meme bits stay")
        XCTAssertNil(line(), "the menu line follows the switch")
        XCTAssertNotEqual(typed(r), "碧莉菁華", "off: the base lexicon cannot spell the word")
        let again = r.shell.engine
        r.model.setBeautyPack(false)
        XCTAssertTrue(r.shell.engine === again, "the same value must not rebuild")
        r.model.setBeautyPack(true)
        XCTAssertEqual(r.beauty.beautyPack, true)
        XCTAssertEqual(typed(r), "碧莉菁華", "on again")
    }

    /// docs/spec/lexicon-and-packs.md §4.2, §9.3: `memePack` never set is on (the mask has SHANJIE_PACK_MEME, 8), the window switch stores the choice, rebuilds the engine and takes only its own bit,
    /// the menu line follows (the fixture has no other pack file), and the typed result changes: the fixture row is the first candidate only while the switch is on.
    func testMemePackSwitchFromTheWindowReachesStoreMaskAndTypedResult() throws {
        let packs = resources.appendingPathComponent("packs")
        try FileManager.default.createDirectory(at: packs, withIntermediateDirectories: true)
        try TestData.memePackRow.write(to: packs.appendingPathComponent("meme-add.tsv"), atomically: true, encoding: .utf8)
        let typed = { (r: Rig) -> String in
            r.controller.session.activate()
            r.controller.type(TestData.memePackKeys)
            let marked = r.controller.client.marked
            r.controller.press(Keys.esc)
            return marked
        }
        let r = rig()
        let before = r.shell.engine
        let line = { r.controller.session.menu.packLines }
        XCTAssertNil(r.meme.memePack)
        XCTAssertTrue(r.model.memePack, "default on")
        XCTAssertEqual(r.shell.packMask & CoreEngine.packMeme, CoreEngine.packMeme, "an unset memePack is in the mask")
        XCTAssertEqual(line(), ["迷因與實況用語"])
        XCTAssertEqual(typed(r), "迷因公式")
        r.model.setMemePack(false)
        XCTAssertEqual(r.meme.memePack, false)
        XCTAssertFalse(r.model.memePack)
        XCTAssertTrue(r.shell.engine !== before, "no rebuild")
        XCTAssertEqual(r.shell.packMask & CoreEngine.packMeme, 0, "off: the bit is gone")
        XCTAssertEqual(r.shell.packMask, 21, "the ACG, IT and beauty bits stay")
        XCTAssertNil(line(), "the menu line follows the switch")
        XCTAssertNotEqual(typed(r), "迷因公式", "off: the base lexicon cannot spell the word")
        let again = r.shell.engine
        r.model.setMemePack(false)
        XCTAssertTrue(r.shell.engine === again, "the same value must not rebuild")
        r.model.setMemePack(true)
        XCTAssertEqual(r.meme.memePack, true)
        XCTAssertEqual(typed(r), "迷因公式", "on again")
    }

    /// docs/spec/lexicon-and-packs.md §4.2: `medicalPack` never set is off (the mask stays 29, no SHANJIE_PACK_MEDICAL, 32), the window switch stores the choice, rebuilds the engine and takes only its own bit,
    /// the menu line follows (the fixture has no other pack file), and the typed result changes: the fixture row is the first candidate only while the switch is on.
    func testMedicalPackSwitchFromTheWindowReachesStoreMaskAndTypedResult() throws {
        let packs = resources.appendingPathComponent("packs")
        try FileManager.default.createDirectory(at: packs, withIntermediateDirectories: true)
        try TestData.medicalPackRow.write(to: packs.appendingPathComponent("medical-add.tsv"), atomically: true, encoding: .utf8)
        let typed = { (r: Rig) -> String in
            r.controller.session.activate()
            r.controller.type(TestData.medicalPackKeys)
            let marked = r.controller.client.marked
            r.controller.press(Keys.esc)
            return marked
        }
        let r = rig()
        let before = r.shell.engine
        let line = { r.controller.session.menu.packLines }
        XCTAssertNil(r.medical.medicalPack)
        XCTAssertFalse(r.model.medicalPack, "default off")
        XCTAssertEqual(r.shell.packMask, 29, "an unset medicalPack is not in the mask")
        XCTAssertNil(line())
        XCTAssertNotEqual(typed(r), "普納藥針", "off: the base lexicon cannot spell the word")
        r.model.setMedicalPack(true)
        XCTAssertEqual(r.medical.medicalPack, true)
        XCTAssertTrue(r.model.medicalPack)
        XCTAssertTrue(r.shell.engine !== before, "no rebuild")
        XCTAssertEqual(r.shell.packMask, 29 | CoreEngine.packMedical, "only its own bit is added")
        XCTAssertEqual(line(), ["醫學與藥品詞"], "the menu line follows the switch")
        XCTAssertEqual(typed(r), "普納藥針", "on: the rebuilt engine got the pack")
        let again = r.shell.engine
        r.model.setMedicalPack(true)
        XCTAssertTrue(r.shell.engine === again, "the same value must not rebuild")
        r.model.setMedicalPack(false)
        XCTAssertEqual(r.medical.medicalPack, false)
        XCTAssertFalse(r.model.medicalPack)
        XCTAssertEqual(r.shell.packMask, 29)
        XCTAssertNil(line())
        XCTAssertNotEqual(typed(r), "普納藥針", "off again")
    }

    /// docs/spec/lexicon-and-packs.md §4.2: the same for `legalPack`: off when never set, the window switch stores the choice and takes only its own bit (64), the menu line and the typed result follow.
    func testLegalPackSwitchFromTheWindowReachesStoreMaskAndTypedResult() throws {
        let packs = resources.appendingPathComponent("packs")
        try FileManager.default.createDirectory(at: packs, withIntermediateDirectories: true)
        try TestData.legalPackRow.write(to: packs.appendingPathComponent("legal-add.tsv"), atomically: true, encoding: .utf8)
        let typed = { (r: Rig) -> String in
            r.controller.session.activate()
            r.controller.type(TestData.legalPackKeys)
            let marked = r.controller.client.marked
            r.controller.press(Keys.esc)
            return marked
        }
        let r = rig()
        let before = r.shell.engine
        let line = { r.controller.session.menu.packLines }
        XCTAssertNil(r.legal.legalPack)
        XCTAssertFalse(r.model.legalPack, "default off")
        XCTAssertEqual(r.shell.packMask, 29, "an unset legalPack is not in the mask")
        XCTAssertNil(line())
        XCTAssertNotEqual(typed(r), "普納訴願", "off: the base lexicon cannot spell the word")
        r.model.setLegalPack(true)
        XCTAssertEqual(r.legal.legalPack, true)
        XCTAssertTrue(r.model.legalPack)
        XCTAssertTrue(r.shell.engine !== before, "no rebuild")
        XCTAssertEqual(r.shell.packMask, 29 | CoreEngine.packLegal, "only its own bit is added")
        XCTAssertEqual(line(), ["法律與法規詞"], "the menu line follows the switch")
        XCTAssertEqual(typed(r), "普納訴願", "on: the rebuilt engine got the pack")
        let again = r.shell.engine
        r.model.setLegalPack(true)
        XCTAssertTrue(r.shell.engine === again, "the same value must not rebuild")
        r.model.setLegalPack(false)
        XCTAssertEqual(r.legal.legalPack, false)
        XCTAssertFalse(r.model.legalPack)
        XCTAssertEqual(r.shell.packMask, 29)
        XCTAssertNil(line())
        XCTAssertNotEqual(typed(r), "普納訴願", "off again")
    }

    /// docs/spec/lexicon-and-packs.md §4.2: the same for `astroPack`: off when never set, the window switch stores the choice and takes only its own bit (128), the menu line and the typed result follow.
    func testAstroPackSwitchFromTheWindowReachesStoreMaskAndTypedResult() throws {
        let packs = resources.appendingPathComponent("packs")
        try FileManager.default.createDirectory(at: packs, withIntermediateDirectories: true)
        try TestData.astroPackRow.write(to: packs.appendingPathComponent("astro-add.tsv"), atomically: true, encoding: .utf8)
        let typed = { (r: Rig) -> String in
            r.controller.session.activate()
            r.controller.type(TestData.astroPackKeys)
            let marked = r.controller.client.marked
            r.controller.press(Keys.esc)
            return marked
        }
        let r = rig()
        let before = r.shell.engine
        let line = { r.controller.session.menu.packLines }
        XCTAssertNil(r.astro.astroPack)
        XCTAssertFalse(r.model.astroPack, "default off")
        XCTAssertEqual(r.shell.packMask, 29, "an unset astroPack is not in the mask")
        XCTAssertNil(line())
        XCTAssertNotEqual(typed(r), "普納紫微", "off: the base lexicon cannot spell the word")
        r.model.setAstroPack(true)
        XCTAssertEqual(r.astro.astroPack, true)
        XCTAssertTrue(r.model.astroPack)
        XCTAssertTrue(r.shell.engine !== before, "no rebuild")
        XCTAssertEqual(r.shell.packMask, 29 | CoreEngine.packAstro, "only its own bit is added")
        XCTAssertEqual(line(), ["命理與占星詞"], "the menu line follows the switch")
        XCTAssertEqual(typed(r), "普納紫微", "on: the rebuilt engine got the pack")
        let again = r.shell.engine
        r.model.setAstroPack(true)
        XCTAssertTrue(r.shell.engine === again, "the same value must not rebuild")
        r.model.setAstroPack(false)
        XCTAssertEqual(r.astro.astroPack, false)
        XCTAssertFalse(r.model.astroPack)
        XCTAssertEqual(r.shell.packMask, 29)
        XCTAssertNil(line())
        XCTAssertNotEqual(typed(r), "普納紫微", "off again")
    }

    /// docs/spec/lexicon-and-packs.md §4.2: the same for `acgmemePack`: off when never set, the window switch stores the choice and takes only its own bit (256), the menu line and the typed result follow.
    func testAcgmemePackSwitchFromTheWindowReachesStoreMaskAndTypedResult() throws {
        let packs = resources.appendingPathComponent("packs")
        try FileManager.default.createDirectory(at: packs, withIntermediateDirectories: true)
        try TestData.acgmemePackRow.write(to: packs.appendingPathComponent("acgmeme-add.tsv"), atomically: true, encoding: .utf8)
        let typed = { (r: Rig) -> String in
            r.controller.session.activate()
            r.controller.type(TestData.acgmemePackKeys)
            let marked = r.controller.client.marked
            r.controller.press(Keys.esc)
            return marked
        }
        let r = rig()
        let before = r.shell.engine
        let line = { r.controller.session.menu.packLines }
        XCTAssertNil(r.acgmeme.acgmemePack)
        XCTAssertFalse(r.model.acgmemePack, "default off")
        XCTAssertEqual(r.shell.packMask, 29, "an unset acgmemePack is not in the mask")
        XCTAssertNil(line())
        XCTAssertNotEqual(typed(r), "普納迷因", "off: the base lexicon cannot spell the word")
        r.model.setAcgmemePack(true)
        XCTAssertEqual(r.acgmeme.acgmemePack, true)
        XCTAssertTrue(r.model.acgmemePack)
        XCTAssertTrue(r.shell.engine !== before, "no rebuild")
        XCTAssertEqual(CoreEngine.packAcgmeme, 256)
        XCTAssertEqual(r.shell.packMask, 29 | CoreEngine.packAcgmeme, "only its own bit is added")
        XCTAssertEqual(line(), ["動畫迷因台詞"], "the menu line follows the switch")
        XCTAssertEqual(typed(r), "普納迷因", "on: the rebuilt engine got the pack")
        let again = r.shell.engine
        r.model.setAcgmemePack(true)
        XCTAssertTrue(r.shell.engine === again, "the same value must not rebuild")
        r.model.setAcgmemePack(false)
        XCTAssertEqual(r.acgmeme.acgmemePack, false)
        XCTAssertFalse(r.model.acgmemePack)
        XCTAssertEqual(r.shell.packMask, 29)
        XCTAssertNil(line())
        XCTAssertNotEqual(typed(r), "普納迷因", "off again")
    }

    /// docs/spec/lexicon-and-packs.md §4.2: the window shows the grey data-date line under the switch, also with the pack off; the menu does not.
    func testAcgDataDateLineIsTheMenusLine() throws {
        let packs = resources.appendingPathComponent("packs")
        try FileManager.default.createDirectory(at: packs, withIntermediateDirectories: true)
        let manifest = packs.appendingPathComponent("acg.json")
        let make = { (acg: Bool?) -> Rig in
            let r = self.rig()
            r.model.setAcgPack(acg ?? true)
            return r
        }
        XCTAssertNil(make(nil).model.acgDataLine, "no manifest, no line")
        try #"{"latest_source_revision": "2026-10-06T23:59:59Z"}"#.write(to: manifest, atomically: true, encoding: .utf8)
        let on = make(nil)
        XCTAssertEqual(on.model.acgDataLine, "資料更新至 2026-10-06（維基百科）")
        XCTAssertFalse(on.controller.session.menu.contains { $0.title.hasPrefix("資料更新至") }, "docs/spec/lexicon-and-packs.md §4.2: the date is shown here, not in the menu")
        XCTAssertEqual(make(false).model.acgDataLine, "資料更新至 2026-10-06（維基百科）", "shown with the pack off too")
    }

    func testBackupSwitchAndClear() throws {
        let dir = TestLearning.directory()
        let r = rig(learning: dir)
        r.model.setBackupExcluded(true)
        XCTAssertEqual(try dir.resourceValues(forKeys: [.isExcludedFromBackupKey]).isExcludedFromBackup, true)
        XCTAssertEqual(item(r, .excludeBackup(false))?.checked, true)
        XCTAssertTrue(r.model.backupExcluded)
        r.model.clear()
        XCTAssertEqual(r.dialogs.asked, 1, "the clear did not go through the menu's confirmation")
    }

    /// docs/spec/learning.md §11.1: the window hears at once what is known, and again when the system's answer differs.
    func testTheWindowHearsOfTheBackupFlagWhenItIsAnswered() {
        let flag = HeldBackupFlag()
        let shell = Shell(resources: resources, panel: FakePanel(), isSecureInput: { false }, layoutStore: MemoryLayoutStore(), learningDirectory: TestLearning.directory(), dialogs: FakeDialogs(), demoteStore: MemoryDemoteStore(), predictionStore: MemoryPredictionStore(), abbreviationStore: MemoryAbbreviationStore(), englishStore: MemoryEnglishStore(false), acgPackStore: MemoryAcgPackStore(), quotePackStore: MemoryQuotePackStore(), glassTintStore: MemoryGlassTintStore(), candidateOrientationStore: MemoryCandidateOrientationStore(), rerankStore: MemoryRerankStore(), rerankRunner: HeldRerankRunner(), profileModeStore: MemoryProfileModeStore(), appProfileStore: MemoryAppProfileStore(), spacingStore: MemorySpacingStore(), backupFlag: flag)
        let host = SettingsHost(shell: shell)  // the shell's own question is still open
        var heard: [Bool] = []
        host.onEvent = { if case .status(let s) = $0 { heard.append(s.backupExcluded) } }
        host.apply(.refreshExternal)
        host.apply(.refreshExternal)
        XCTAssertEqual(heard, [false, false])
        XCTAssertEqual(flag.pendingReads, 1, "one question at a time")
        flag.answerRead(true)  // the one from before the window opened
        XCTAssertEqual(heard, [false, false, true])
        host.apply(.refreshExternal)
        flag.answerRead(true)
        XCTAssertEqual(heard, [false, false, true, true], "the same answer is not sent again")
        host.apply(.setBackupExcluded(false))
        XCTAssertEqual(heard, [false, false, true, true], "not set yet")
        flag.answerWrite(false)
        XCTAssertEqual(heard, [false, false, true, true, true], "a failure is heard too")
        host.apply(.setBackupExcluded(false))
        flag.answerWrite(true)
        XCTAssertEqual(heard.last, false)
    }

    func testMenuHasTheSettingsItemBeforeClear() {
        let r = rig()
        XCTAssertEqual(r.controller.session.menu.map(\.title), ["標準鍵盤", "倚天鍵盤", "雙拼", "漢語拼音", "簡體中文輸出", "避免把敏感字詞排在前面", "即時預測", "可省略韻母", "中英混打（實驗）", "語意校正", "這個 App 用聊天設定", "善解設定…", "自訂詞…", "清除選字記憶…", "不要備份選字記憶與自訂詞"])
        var opened = 0
        r.shell.onOpenSettings = { opened += 1 }
        r.controller.session.perform(.openSettings)
        XCTAssertEqual(opened, 1)
    }

    // MARK: status rows

    func testStatusRows() {
        let secure = rig(secure: true)
        XCTAssertTrue(secure.model.pausedSecure)
        XCTAssertFalse(rig().model.pausedSecure)
        // a file where the learning directory should be: the core cannot open it
        let file = TestLearning.directory(create: false)
        try? Data("x".utf8).write(to: file)
        XCTAssertTrue(rig(learning: file).model.unavailable)
        XCTAssertFalse(rig().model.unavailable)
    }

    // MARK: glass tint

    func testGlassTintDefaultsToZeroAndIsHandedToEveryShow() {
        let r = rig()
        XCTAssertEqual(r.shell.glassTint, 0)
        XCTAssertEqual(r.model.glassTint, 0)
        let c = r.controller
        c.session.activate()
        c.type("s")
        XCTAssertEqual(c.panel.glassTints.last, 0)
        r.model.setGlassTint(0.6)
        XCTAssertEqual(r.tint.glassTint, 0.6)
        XCTAssertEqual(r.model.glassTint, 0.6)
        c.type("3")
        XCTAssertEqual(c.panel.glassTints.last, 0.6)
        r.model.setGlassTint(0)
        c.press(Keys.esc)
        c.type("s")
        XCTAssertEqual(c.panel.glassTints.last, 0, "back to 0 must reach the panel")
    }

    func testTintConversion() {
        typealias G = GlassTint
        XCTAssertEqual(G.GLASS_TINT_MAX, 0.5)
        XCTAssertNil(G.tint(value: 0, dark: true))
        XCTAssertNil(G.tint(value: .nan, dark: false))
        XCTAssertNil(G.tint(value: -3, dark: true), "negative clamps to 0")
        XCTAssertEqual(G.tint(value: 1, dark: true), G.Tint(black: true, opacity: 0.5))
        XCTAssertEqual(G.tint(value: 7, dark: false), G.Tint(black: false, opacity: 0.5), "above 1 clamps to 1")
        XCTAssertEqual(G.tint(value: 0.5, dark: false)?.opacity, 0.25)
        // the panel is told the same thing each time, so 0.6 then 0 removes the tint
        XCTAssertNotNil(G.tint(value: 0.6, dark: true))
        XCTAssertNil(G.tint(value: 0, dark: true))
    }

    /// The panel and the settings window's sample bar both pick black or white through this.
    func testIsDarkFollowsTheAppearance() throws {
        XCTAssertTrue(GlassTint.isDark(try XCTUnwrap(NSAppearance(named: .darkAqua))))
        XCTAssertTrue(GlassTint.isDark(try XCTUnwrap(NSAppearance(named: .vibrantDark))))
        XCTAssertFalse(GlassTint.isDark(try XCTUnwrap(NSAppearance(named: .aqua))))
        // the sample bar's tint for a slider value is exactly the panel's: one function, one Applier
        var a = GlassTint.Applier()
        XCTAssertEqual(a.update(value: 0.6, dark: GlassTint.isDark(try XCTUnwrap(NSAppearance(named: .darkAqua)))),
                       .set(try XCTUnwrap(GlassTint.tint(value: 0.6, dark: true))))
    }

    /// docs/spec/macos-shell.md §8.3: a candidate panel that is up changes when the slider moves, with no key pressed.
    func testSliderReachesAVisiblePanelAtOnce() {
        let r = rig()
        let c = r.controller
        c.session.activate()
        c.type("s")
        XCTAssertTrue(c.panel.visible)
        XCTAssertTrue(c.panel.retints.isEmpty)
        r.model.setGlassTint(0.6)
        XCTAssertEqual(c.panel.retints, [0.6])
        r.model.setGlassTint(0)
        XCTAssertEqual(c.panel.retints, [0.6, 0], "0 must reach the panel too")
    }

    /// The adapter assigns exactly what the Applier returns, so these are its decisions.
    func testApplierSetsClearsAndSkipsUnchanged() {
        var a = GlassTint.Applier()
        XCTAssertNil(a.update(value: 0, dark: true), "never tinted and 0: assign nothing")
        XCTAssertEqual(a.update(value: 0.6, dark: true), .set(GlassTint.Tint(black: true, opacity: 0.3)))
        XCTAssertNil(a.update(value: 0.6, dark: true), "unchanged: no assignment")
        XCTAssertEqual(a.update(value: 0.6, dark: false), .set(GlassTint.Tint(black: false, opacity: 0.3)), "appearance flipped")
        XCTAssertEqual(a.update(value: 0, dark: false), .clear, "0.6 to 0 removes the tint")
        XCTAssertNil(a.update(value: 0, dark: false))
    }

    /// The cached value is what shows read: no store read per key, and the store is written through.
    func testGlassTintIsCachedFromTheStoreAtStart() {
        let tint = MemoryGlassTintStore(0.4)
        let shell = Shell(resources: resources, panel: FakePanel(), isSecureInput: { false }, layoutStore: MemoryLayoutStore(),
                          learningDirectory: nil, dialogs: FakeDialogs(), demoteStore: MemoryDemoteStore(),
                          predictionStore: MemoryPredictionStore(), abbreviationStore: MemoryAbbreviationStore(), englishStore: MemoryEnglishStore(overwrite: true), acgPackStore: MemoryAcgPackStore(), quotePackStore: MemoryQuotePackStore(), glassTintStore: tint, candidateOrientationStore: MemoryCandidateOrientationStore(), rerankStore: MemoryRerankStore(), rerankRunner: HeldRerankRunner(), profileModeStore: MemoryProfileModeStore(), appProfileStore: MemoryAppProfileStore(), spacingStore: MemorySpacingStore())
        XCTAssertEqual(shell.glassTint, 0.4)
        tint.glassTint = 0.9
        XCTAssertEqual(shell.glassTint, 0.4, "the Shell reads the store only at start and on set")
    }

    /// Status rows follow the external state when asked, not on the change notification.
    func testExternalStateIsReadOnRequest() {
        var secure = false
        let shell = Shell(resources: resources, panel: FakePanel(), isSecureInput: { secure }, layoutStore: MemoryLayoutStore(),
                          learningDirectory: nil, dialogs: FakeDialogs(), demoteStore: MemoryDemoteStore(),
                          predictionStore: MemoryPredictionStore(), abbreviationStore: MemoryAbbreviationStore(), englishStore: MemoryEnglishStore(overwrite: true), acgPackStore: MemoryAcgPackStore(), quotePackStore: MemoryQuotePackStore(), glassTintStore: MemoryGlassTintStore(), candidateOrientationStore: MemoryCandidateOrientationStore(), rerankStore: MemoryRerankStore(), rerankRunner: HeldRerankRunner(), profileModeStore: MemoryProfileModeStore(), appProfileStore: MemoryAppProfileStore(), spacingStore: MemorySpacingStore())
        let model = SettingsModel(shell: shell)
        secure = true
        shell.changed()
        XCTAssertFalse(model.pausedSecure, "a settings change does not re-read secure input")
        model.refreshExternal()
        XCTAssertTrue(model.pausedSecure)
    }

    // MARK: docs/spec/macos-shell.md §9.2

    func testFrameIsClampedIntoTheUsableArea() {
        let area = CGRect(x: 0, y: 80, width: 1470, height: 860)  // Dock below y 80, menu bar above y 940
        let inside = CGRect(x: 100, y: 200, width: 580, height: 500)
        XCTAssertEqual(settingsFrame(inside, clampedInto: area), inside)
        // Grew downward past the Dock: moved up so the bottom edge sits on the area's.
        XCTAssertEqual(settingsFrame(CGRect(x: 100, y: 30, width: 580, height: 500), clampedInto: area), CGRect(x: 100, y: 80, width: 580, height: 500))
        // Sticks out above the menu bar: moved down so the top edge sits on the area's.
        XCTAssertEqual(settingsFrame(CGRect(x: 100, y: 600, width: 580, height: 500), clampedInto: area), CGRect(x: 100, y: 440, width: 580, height: 500))
    }

    // docs/spec/macos-shell.md §9.2 acceptance 1: the preferred height on a tall screen, the visible height on a short one.
    func testSettingsHeightIsThePreferredOneClampedIntoTheScreen() {
        let h = SettingsLayout.preferredHeight
        XCTAssertEqual(SettingsLayout.frameHeight(visibleHeight: h + 280), h)
        XCTAssertEqual(SettingsLayout.frameHeight(visibleHeight: h - 120), h - 120)
        XCTAssertEqual(SettingsLayout.frameHeight(visibleHeight: h), h)
    }

    // docs/spec/macos-shell.md §9.1: ⌘W (Command alone) closes the window; ⌘Q and other combinations do not.
    func testOnlyCommandWClosesTheSettingsWindow() {
        XCTAssertTrue(isCloseWindowShortcut(flags: .command, charactersIgnoringModifiers: "w"))
        XCTAssertTrue(isCloseWindowShortcut(flags: [.command, .capsLock], charactersIgnoringModifiers: "W"))
        for flags: NSEvent.ModifierFlags in [[.command, .shift], [.command, .option], [.command, .control], []] {
            XCTAssertFalse(isCloseWindowShortcut(flags: flags, charactersIgnoringModifiers: "w"), "\(flags)")
        }
        XCTAssertFalse(isCloseWindowShortcut(flags: .command, charactersIgnoringModifiers: "q"))
        XCTAssertFalse(isCloseWindowShortcut(flags: .command, charactersIgnoringModifiers: "e"))
        XCTAssertFalse(isCloseWindowShortcut(flags: .command, charactersIgnoringModifiers: nil))
    }

    // MARK: damaged preferences and the window's commands (docs/spec/macos-shell.md §9.4)

    private func shell(layout: String? = nil, apps: AppProfileStore = MemoryAppProfileStore(), fuzzy: MemoryFuzzyStore = MemoryFuzzyStore(),
                       half: MemoryHalfPunctStore = MemoryHalfPunctStore(), shuangpin: MemoryShuangpinStore = MemoryShuangpinStore(),
                       files: ShuangpinFileStore? = nil) -> Shell {
        let shell = Shell(resources: resources, panel: FakePanel(), isSecureInput: { false }, layoutStore: MemoryLayoutStore(layout),
                          learningDirectory: nil, dialogs: FakeDialogs(), demoteStore: MemoryDemoteStore(), predictionStore: MemoryPredictionStore(),
                          abbreviationStore: MemoryAbbreviationStore(), englishStore: MemoryEnglishStore(overwrite: true), acgPackStore: MemoryAcgPackStore(),
                          quotePackStore: MemoryQuotePackStore(), glassTintStore: MemoryGlassTintStore(), candidateOrientationStore: MemoryCandidateOrientationStore(),
                          rerankStore: MemoryRerankStore(), rerankRunner: HeldRerankRunner(), profileModeStore: MemoryProfileModeStore(), appProfileStore: apps,
                          fuzzyStore: fuzzy, spacingStore: MemorySpacingStore(), halfPunctStore: half, shuangpinStore: shuangpin, shuangpinFileStore: files)
        XCTAssertNotNil(shell.engine)
        return shell
    }

    /// The bytes of one event's line, `nil` when it cannot be encoded.
    private func size(_ e: SettingsEvent) -> Int? { e.encoded()?.count }

    func testStoredMasksWithUnknownBitsAreCutToTheKnownOnes() {
        let s = shell(fuzzy: MemoryFuzzyStore(0xFFFF_FFFF), half: MemoryHalfPunctStore(halfPunctMask: 0xFFFF_FFFF))
        XCTAssertEqual(s.fuzzyFlags, CoreEngine.fuzzyAllMask)
        XCTAssertEqual(s.halfPunctMask, CoreEngine.halfPunctAllMask)
    }

    /// The snapshots the host sends for `s`.
    private func sent(_ s: Shell) -> (SettingsHost, [SettingsSnapshot]) {
        let host = SettingsHost(shell: s)
        var sent: [SettingsSnapshot] = []
        host.onEvent = { if case .snapshot(let s) = $0 { sent.append(s) } }
        host.sendAll()
        return (host, sent)
    }

    /// More apps than a line can carry: the window gets the rows that fit, with every other setting as it is, and no choice is lost.
    func testTheWindowListsAsManyAppsAsTheLineCarriesAndNoChoiceIsLost() throws {
        let long = String(repeating: "\u{1}", count: SettingsCommand.maxBundleLength - 5)  // JSON writes six bytes for each
        let cap = SettingsWire.maxLineToSettings
        // A row is about 45 bytes, or 1,530 with the long name.
        for (name, count, atLeast) in [("com.example.app", cap / 30, cap / 60), (long, cap / 1_000, cap / 1_800)] {
            let stored = Dictionary(uniqueKeysWithValues: (0..<count).map { (name + String(format: "%05d", $0), "chat") })
            let store = MemoryAppProfileStore(stored)
            let s = shell(apps: store)
            s.setGlassTint(0.4)
            let (host, snapshots) = sent(s)
            let got = try XCTUnwrap(snapshots.first)
            var expected = host.snapshot()
            XCTAssertEqual(expected.appProfiles.count, count)
            XCTAssertGreaterThan(got.appProfiles.count, atLeast)
            expected.appProfiles = Array(expected.appProfiles.prefix(got.appProfiles.count))
            XCTAssertEqual(snapshots, [expected])
            let e = SettingsEvent.snapshot(got)
            XCTAssertLessThanOrEqual(try XCTUnwrap(size(e)), SettingsWire.maxLineToSettings)
            XCTAssertEqual(try SettingsEvent.decode(XCTUnwrap(e.encoded())), e)
            // One more row would not have fitted.
            var more = got
            more.appProfiles = Array(host.snapshot().appProfiles.prefix(got.appProfiles.count + 1))
            XCTAssertGreaterThan(try XCTUnwrap(size(.snapshot(more))), SettingsWire.maxLineToSettings)
            // Removing one row writes all the others back.
            host.apply(.removeAppProfile(got.appProfiles[0].bundle))
            XCTAssertEqual(AppProfiles.parse(store.appProfiles).count, count - 1)
        }
    }

    /// At the very edge: a snapshot of exactly the cap goes out whole, one byte more costs one row, whatever the number of rows.
    func testTheAppListIsCutByNoMoreThanItMustBe() throws {
        for rows in 1...9 {
            var s = SettingsSnapshot()
            s.appProfiles = (0..<rows).map { AppProfileRow(bundle: "com.example.app\($0)", chat: true) }
            s.versionText = ""
            let spare = SettingsWire.maxLineToSettings - (try XCTUnwrap(size(.snapshot(s))))
            s.versionText = String(repeating: "9", count: spare)
            XCTAssertEqual(size(.snapshot(s)), SettingsWire.maxLineToSettings)
            XCTAssertEqual(SettingsHost.fitted(s), s)
            s.versionText += "9"
            var expected = s
            expected.appProfiles.removeLast()
            XCTAssertEqual(SettingsHost.fitted(s), expected, "\(rows) rows")
        }
    }

    func testDamagedUpdateRecordsFitTheLine() throws {
        let s = shell()
        for available in [String(repeating: "9", count: SettingsWire.maxLineToSettings + 1), "1.4.0\n", "1.4.0\u{202E}"] {
            let store = MemoryUpdateStore()
            store.status = ["by": "0.4.7", "result": "available", "available": available]
            store.lastCheck = Date(timeIntervalSinceReferenceDate: .nan)
            s.updates = Updates(store: store, version: "0.4.7")
            let state = try XCTUnwrap(SettingsHost(shell: s).updatesState())
            XCTAssertNil(state.available)
            XCTAssertNil(state.lastCheck)
            let e = SettingsEvent.updates(state)
            XCTAssertLessThanOrEqual(try XCTUnwrap(size(e)), SettingsWire.maxLineToSettings)
            XCTAssertEqual(try SettingsEvent.decode(XCTUnwrap(e.encoded())), e)
        }
    }

    func testRemovingAnAppThatIsNotListedWritesNothing() {
        final class CountingStore: AppProfileStore {
            var appProfiles: Any? = ["com.example.a": "chat", "com.example.bad": 7] as [String: Any]
            var writes = 0
            func setAppProfiles(_ profiles: [String: String]) { writes += 1; appProfiles = profiles }
        }
        let store = CountingStore()
        let host = SettingsHost(shell: shell(apps: store))
        host.apply(.removeAppProfile("com.not.there"))
        host.apply(.removeAppProfile("com.example.bad"))
        XCTAssertEqual(store.writes, 0)
        host.apply(.removeAppProfile("com.example.a"))
        XCTAssertEqual(store.writes, 1, "a listed one is written")
    }

    func testACopyNamingAnotherPreviewSpendsThePreview() throws {
        let host = SettingsHost(shell: shell())
        let pasteboard = FakePasteboard()
        host.pasteboard = pasteboard
        var ids: [Int] = []
        host.onEvent = { if case .diagPreview(let id, _) = $0 { ids.append(id) } }
        host.apply(.diagPreview)
        let first = try XCTUnwrap(ids.last)
        host.apply(.copyDiag(id: first - 1))
        host.apply(.copyDiag(id: first))
        XCTAssertEqual(pasteboard.calls, [], "the wrong id spent it, so the right one copies nothing either")
        host.apply(.diagPreview)
        host.apply(.copyDiag(id: try XCTUnwrap(ids.last)))
        XCTAssertFalse(pasteboard.calls.isEmpty, "a fresh preview copies")
    }

    func testInstallWithoutAnUpdateOnOfferDoesNothing() {
        let s = shell()
        let updates = Updates(store: MemoryUpdateStore(), version: "0.4.7")
        var events: [String] = []
        updates.probe = { events.append("probe"); return .started }
        updates.closeSettings = { then in events.append("close"); then() }
        updates.launchHelper = { events.append("launch") }
        s.updates = updates
        SettingsHost(shell: s).apply(.install)
        XCTAssertEqual(events, [])
        XCTAssertFalse(updates.checking)
    }

    func testChoosingTheCustomSchemeWithoutAFileFallsBackAndStoresNothing() {
        let store = MemoryShuangpinStore()
        let s = shell(layout: "flypy", shuangpin: store, files: MemoryShuangpinFileStore())
        SettingsHost(shell: s).apply(.set(.shuangpinScheme(.custom)))
        XCTAssertEqual(s.shuangpinScheme, .microsoft)
        XCTAssertFalse(s.hasCustomShuangpin)
        XCTAssertNil(store.shuangpinScheme)
    }
}
