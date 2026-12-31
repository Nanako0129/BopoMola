import AppKit
import ShanjieSettingsKit
import XCTest

/// Fixed texts of the settings window (docs/spec/macos-shell.md §8.7, §9.2, §9.3) that no other test reads.
final class SettingsTextTests: XCTestCase {
    func testTheWindowIsTheSidebarAndTheForm() {
        XCTAssertEqual(SettingsLayout.sidebarWidth, 160)
        XCTAssertEqual(SettingsLayout.formWidth, 480)
    }

    /// Formats only: no other program is named.
    func testTheShuangpinNote() {
        XCTAssertEqual(MenuText.shuangpinNote,
                       "可匯入雙拼 JSON、INI、YAML 或善解 JSON 方案檔（64 KB 以內）。切回內建方案時保留匯入的檔案；按「恢復預設」才刪除並改回微軟雙拼。")
    }

    func testEveryInfoButtonHasANameOfItsOwn() {
        let topics = [UserWordsText.addTopic, UserWordsText.removeTopic, UserWordsText.importTitle, UserWordsText.marking, InspectText.title]
        XCTAssertEqual(topics.map(MenuText.infoLabel),
                       ["加入自訂詞的說明", "移除自訂詞的說明", "匯入自訂詞的說明", "圈選加詞的說明", "詞彙排序查詢的說明"])
    }

    func testRemoveAppProfileLabelDisambiguatesDuplicateNames() {
        XCTAssertEqual(
            MenuText.removeAppProfileLabel(name: "Safari", bundle: "com.apple.Safari", duplicateName: false),
            "移除 Safari"
        )
        XCTAssertEqual(
            MenuText.removeAppProfileLabel(name: "Terminal", bundle: "com.apple.Terminal", duplicateName: true),
            "移除 Terminal（com.apple.Terminal）"
        )
        XCTAssertEqual(
            MenuText.removeAppProfileLabel(name: "com.example.missing", bundle: "com.example.missing", duplicateName: true),
            "移除 com.example.missing"
        )
    }

    /// Drawn widths: a line wider than the preview's text area would end in an ellipsis, one that ends under the bar would leave it nothing to cover.
    func testThePreviewLinesFitAndReachPastTheBar() {
        /// The grouped form's own margins, 20 pt outside its card and 10 pt inside, measured on a rendering; then `PreviewMetrics.textInset`.
        let area = SettingsLayout.formWidth - 2 * (20 + 10) - 2 * 10
        /// The sample bar, 163 pt wide on the same rendering, is centred in the preview.
        let barEnd = (area + 163) / 2
        XCTAssertEqual(MenuText.tintPreviewLines.count, 5, "the middle one lies under the bar")
        for line in MenuText.tintPreviewLines {
            let width = (line as NSString).size(withAttributes: [.font: NSFont.systemFont(ofSize: 13)]).width
            XCTAssertLessThan(width, area, line)
            XCTAssertGreaterThan(width, barEnd, line)
        }
    }
}
