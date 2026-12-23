import Foundation

/// Fixed strings of the input menu and the settings window (R2: no app name, path or count).
public enum MenuText {
    public static let pausedSecure = "學習已暫停（安全輸入）"
    public static let pausedApp = "學習已暫停（此 App）"
    public static let demote = "避免把敏感字詞排在前面"
    public static let prediction = "即時預測"
    public static let simplifiedOutput = "簡體中文輸出"
    /// The browser toggle under 即時預測 in the settings window and the line under it (docs/spec/prediction.md §9.4).
    public static let browserFirstSyllable = "在瀏覽器裡，第一個字不顯示預測"
    public static let browserFirstSyllableNote = "給 Chrome 156 以前（或同代的 Edge、Brave 等 Chromium 瀏覽器）的 Google 文件用：那些版本會把第一個字的預測列擺到視窗左上角。打開後，在這些瀏覽器裡第一個字一律不顯示預測列。Chrome 157 起不需要。"
    public static let english = "中英混打（實驗）"
    /// The line under that toggle in the settings window (docs/spec/english-mixed.md §1.1, §11).
    public static let englishDigitsNote = "打英文不用切換輸入法：打的字不可能是注音時直接變成英文，留在組字區；按空白才發現音節不存在（例如 so）也一樣，那一種要用 Backspace 修，不能按 Esc 變回注音；數字列的鍵也會打出數字（例如 2026年、3.14）。"
    /// The reversal-guard toggle and the line under it (docs/spec/english-mixed.md §1.1, §3.2).
    public static let englishReversalGuard = "快打時鍵序顛倒不當英文"
    public static let englishReversalGuardNote = "快打時，同一個字的注音鍵先後顛倒（例如 ㄍㄜˋ 打成 ㄜㄍˋ）照注音處理，不會變成英文。關掉而且「依按鍵順序判斷英文」開著時，ls、mv 這類字不用按 Shift，但快打容易誤觸。"
    /// The digit-row toggle after it and its line (docs/spec/english-mixed.md §1.1, §7.3, §11); the same words on Windows and Linux.
    public static let digitReorderZhuyinFirst = "數字鍵順序顛倒時優先當注音"
    public static let digitReorderZhuyinFirstNote = "快打時，注音都在數字列的字（例如 ㄅㄢˋ 打成 0 1 4）先後顛倒也優先當注音，不留成數字。開了之後，014、813，或 01 再按空白，這類開頭剛好能倒讀成注音的數字，常會先變成中文，馬上按 ↓ 可以選回數字；2026、3.14 這類照舊。「快打時鍵序顛倒不當英文」也要開著才有作用。"
    /// The key-order toggle and the line under it (docs/spec/english-mixed.md §11).
    public static let englishKeyOrder = "依按鍵順序判斷英文"
    public static let englishKeyOrderNote = "打了聲調鍵才發現音節不存在時，整段變成英文（馬上按 Esc 變回注音）；「快打時鍵序顛倒不當英文」關著時，注音鍵沒照順序也會變成英文。"
    /// The toggle after it and its line (docs/spec/english-mixed.md §11).
    public static let englishOverwrite = "重複打同一個位置算英文"
    public static let englishOverwriteNote = "ok、rust、gta6 這類字要靠它。開了之後，用重打同一個位置來改錯的注音也會變成英文（馬上按 Esc 變回注音）。"
    /// The Shift-toggle switch in the settings window and the line under it (docs/spec/keys-and-composition.md §9.1).
    public static let shiftToggle = "單按 Shift 切換中英"
    public static let shiftToggleNote = "單按一下 Shift 在中文和英文之間切換（用哪一側可以在下面選），游標旁會短暫顯示「英」或「中」，換 App 或停打一陣子後開始打字時也會顯示。每個 App 各自記住；組字區有字時，之後打的字母接在後面當英文；倚天鍵盤或開著可省略韻母時，會先送出組字區。中英混打關著，或用倚天鍵盤、開著可省略韻母時，還沒打完的注音會丟掉。"
    /// The picker under the switch (docs/spec/keys-and-composition.md §9.1) and its three choices.
    public static let shiftSide = "用哪一側的 Shift"
    public static let shiftSideBoth = "左右都可"
    public static let shiftSideRight = "只有右邊"
    public static let shiftSideLeft = "只有左邊"
    /// The punctuation layout picker of the 鍵盤 section (docs/spec/keys-and-composition.md §8.1) and its choices.
    public static let punctLayout = "標點排列"
    public static let punctLayoutApple = "macOS 注音"
    public static let punctLayoutMcbopomofo = "小麥注音"
    public static let punctLayoutPinyin = "拼音／雙拼"
    public static let punctLayoutPreservedNote = "已保留拼音／雙拼標點設定，切回雙拼或漢語拼音時自動恢復。"
    /// The 部分符號使用半形 switch and its customize disclosure group of the 鍵盤 section (docs/spec/keys-and-composition.md §8.1).
    public static let halfPunct = "部分符號使用半形"
    public static let halfPunctNote = "開啟後，下方勾選的符號鍵一律直接送出半形（中英混打關著也有效）；原本的全形仍可用 Option 組合鍵或按 ↓ 選取。"
    public static let halfPunctCustomize = "自訂半形符號"
    public static let halfPunctReset = "回復預設勾選"
    public static let halfPunctEtenNote = "倚天排列下 '、= 為注音鍵，維持注音。"
    public static let halfPunctFlypyNote = "雙拼下 = 用於候選翻頁（組字區空時直接送出半形）。"
    /// Layout 2's name in the menu and the settings window (the preference value stays `flypy`).
    public static let layoutShuangpin = "雙拼"
    /// The 雙拼方案 controls of the 鍵盤 section (docs/spec/macos-shell.md §9.3), shown only while the layout is 雙拼.
    public static let shuangpinScheme = "雙拼方案"
    public static let shuangpinMicrosoft = "微軟雙拼"
    public static let shuangpinGB = "國標雙拼"
    public static let shuangpinCustom = "自訂"
    public static let shuangpinImport = "匯入自訂方案…"
    public static let shuangpinReset = "恢復預設"
    /// The open panel's confirm button.
    public static let shuangpinImportPrompt = "匯入"
    public static let shuangpinNote = "可匯入 vChewing、Fcitx5、Rime 的雙拼方案檔或善解自己的 JSON（64 KB 以內）。切回內建方案時保留匯入的檔案；按「恢復預設」才刪除並改回微軟雙拼。"
    public static func shuangpinCustomFile(_ name: String) -> String { "自訂方案：\(name)" }
    /// One fixed message per failure (R2: no path, name, length or system error).
    public static func shuangpinError(_ f: ShuangpinImportFailure) -> String {
        switch f {
        case .unreadable: "無法讀取這個檔案。"
        case .size: "檔案必須在 64 KB 以內，而且不能是空的。"
        case .invalid: "這個檔案不是可用的雙拼方案。"
        case .save: "無法存取方案檔，請再試一次。"
        }
    }
    public static let halfPunctPinyinNote = "漢語拼音下 = 用於候選翻頁（組字區空時直接送出半形）。"
    /// The spacing toggle in the settings window and the line under it (docs/spec/english-mixed.md §9, §11).
    public static let spacing = "中英文之間自動加空格"
    public static let spacingNote = "在漢字和半形英文、數字之間自動加一個空格（俗稱「盤古之白」）。只改善解送出的文字。"
    public static let abbreviation = "可省略韻母"
    /// The line under the settings toggle (docs/spec/prediction.md §6; English mixing does not act while it is on: no shadow, ASCII
    /// is not sent to the core).
    public static let abbreviationNote = "只打聲母、不打聲調也能從預測列選詞，例如下面幾行。開著時中英混打不作用。"
    /// Fixed example lines under that note: the keys typed and the word the prediction row shows first. Each word ranks first at
    /// the start of a sentence with the macOS settings (length cap off), as the eval tool's `--abbr-mix-dump` of the public dev
    /// rows measured it (`--abbr A` for the first two, `--abbr C` for the third; ABBR-P CORE, public PR #126).
    public static let abbreviationExamples = ["ㄇ ㄊ → 明天", "ㄇ ㄅ ㄈ → 沒辦法", "ㄗㄨㄟ ㄐㄧㄣ → 最近"]
    /// The placeholder of the try field under the examples (docs/spec/prediction.md §6): a text field of the settings window itself.
    public static let abbreviationTry = "在這裡試打"
    public static let rerank = "語意校正"
    public static let acgPack = "動漫與遊戲詞"
    public static let quotePack = "經典台詞"
    public static let itPack = "資訊與 AI 詞"
    public static let beautyPack = "美妝與保養詞"
    public static let memePack = "迷因與實況用語"
    public static let medicalPack = "醫學與藥品詞"
    public static let legalPack = "法律與法規詞"
    public static let astroPack = "命理與占星詞"
    public static let acgmemePack = "動畫迷因台詞"
    public static func acgDataDate(_ date: String) -> String { "資料更新至 \(date)（維基百科）" }
    /// The section header over the menu's non-clickable pack lines, one line per pack (docs/spec/lexicon-and-packs.md §4.2, §4.3).
    public static let packsHeader = "已開啟的詞包"
    /// No app name in the title (docs/spec/macos-shell.md §5.3).
    public static let appChat = "這個 App 用聊天設定"
    public static let settings = "善解設定…"
    public static let clear = "清除選字記憶…"
    public static let excludeBackup = "不要備份選字記憶"
    public static let unavailable = "選字記憶無法存檔"
}
