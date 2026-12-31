import Foundation

/// Fixed strings of the input menu and the settings window (R2: no app name, path or count).
public enum MenuText {
    public static let pausedSecure = "學習已暫停（安全輸入）"
    public static let pausedApp = "學習已暫停（此 App）"
    public static let modeChinese = "目前：中文"
    public static let modeEnglish = "目前：英文"
    public static let demote = "避免把敏感字詞排在前面"
    public static let prediction = "即時預測"
    public static let simplifiedOutput = "簡體中文輸出"
    /// The browser toggle under 即時預測 in the settings window and the line under it (docs/spec/prediction.md §9.4).
    public static let browserFirstSyllable = "在瀏覽器裡，第一個字不顯示預測"
    public static let browserFirstSyllableNote = "給 Chrome 156 以前（或同代的 Edge、Brave 等 Chromium 瀏覽器）的 Google 文件用：那些版本會把第一個字的預測列擺到視窗左上角。打開後，在這些瀏覽器裡第一個字一律不顯示預測列。Chrome 157 起不需要。"
    public static let english = "中英混打（實驗）"
    /// The line under that toggle in the settings window (docs/spec/english-mixed.md §1.1, §11).
    public static let englishDigitsNote = "打英文不用切換輸入法：打的字不可能是注音時直接變成英文，留在組字區；按空白才發現音節不存在（例如 or）也一樣，那一種要用 Backspace 修，不能按 Esc 變回注音；數字列的鍵也會打出數字（例如 2026年、3.14）。"
    /// The reversal-guard toggle and the line under it (docs/spec/english-mixed.md §1.1, §3.2).
    public static let englishReversalGuard = "快打時鍵序顛倒不當英文"
    public static let englishReversalGuardNote = "快打時，同一個字的注音鍵先後顛倒（例如 ㄍㄜˋ 打成 ㄜㄍˋ）照注音處理，不會變成英文。關掉而且「依按鍵順序判斷英文」開著時，ls、mv 這類字不用按 Shift，但快打容易誤觸。"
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
    public static let shuangpinNote = "可匯入雙拼 JSON、INI、YAML 或善解 JSON 方案檔（64 KB 以內）。切回內建方案時保留匯入的檔案；按「恢復預設」才刪除並改回微軟雙拼。"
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
    /// The label of the try field under the examples (docs/spec/prediction.md §6): a text field of the settings window itself.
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
    public static let userWords = "自訂詞…"
    public static let clear = "清除選字記憶…"
    /// The flag is on the folder, and both files are in it.
    public static let excludeBackup = "不要備份選字記憶與自訂詞"
    public static let unavailable = "選字記憶無法存檔"
    /// The name of an ⓘ for VoiceOver: a page has several, so each says what it is about.
    public static func infoLabel(_ topic: String) -> String { "\(topic)的說明" }
    /// VoiceOver label for an app-profile remove button; appends the bundle ID when another listed app shares the same display name.
    public static func removeAppProfileLabel(name: String, bundle: String, duplicateName: Bool) -> String {
        duplicateName && name != bundle ? "移除 \(name)（\(bundle)）" : "移除 \(name)"
    }
    /// The page of text behind the sample bar of the tint preview (docs/spec/macos-shell.md §8.7). Every line ends inside the preview, so none
    /// is cut through a character, and reaches past the bar in the middle on both sides.
    public static let tintPreviewLines = [
        "週末想去山上走走，早上七點在車站集合，記得帶水和外套。",
        "The trail is about 6 km long and takes about three hours to walk.",
        "下雨的話改去看展覽，票可以當天買，最後入場是下午四點半。",
        "Bring a light jacket: it is much colder at the top than in the city.",
        "回程會經過老街，想買伴手禮可以停半小時，大約六點回到車站。",
    ]
}

/// The strings of 自訂詞 in the settings window (docs/spec/user-words.md; which one shows when is `UserWordsDisplay` and `UserWordsModel`).
/// None has a word or a reading in it but `remove`, which only VoiceOver reads. The numbers in them are of rows and words.
public enum UserWordsText {
    public static let title = "自訂詞"
    public static let manage = "管理…"
    /// The toggle under it (docs/spec/keys-and-composition.md §4.1.7), what its ⓘ says, and what stands under it while it is greyed.
    public static let marking = "圈選加詞"
    public static let markingNote = "組字時按住 Shift 用 ← → 圈選 2 到 8 個字，再按 Return 加進自訂詞。適用標準與倚天排列。"
    public static let markingGreyed = "雙拼與漢語拼音不使用此設定。"
    public static let loading = "讀取中…"

    // What stands beside the name.
    public static func count(_ n: UInt32) -> String { "\(n) 個" }
    public static func countWithCorrupt(_ n: UInt32) -> String { "\(n) 個，有檔案壞了" }
    public static func countWithTrouble(_ n: UInt32) -> String { "\(n) 個，檔案有問題" }
    public static let unavailable = "無法使用"
    public static let unreachable = "讀不到"

    // The list.
    public static let search = "搜尋詞或注音"
    public static func remove(_ word: String) -> String { "移除 \(word)" }
    public static let unfinished = "還沒移除完，請再按一次移除"
    /// With how to add one after it.
    public static func none(_ marking: UserWordsModel.Marking) -> String {
        switch marking {
        case .on: "還沒有自訂詞。請在上面輸入詞和注音，或匯入檔案；組字時也能按住 Shift 用 ← → 圈選，再按 Return 加入。"
        case .off: "還沒有自訂詞。請在上面輸入詞和注音，或匯入檔案。\n打開「\(self.marking)」後，組字時也能圈選加入。"
        case .notInThisLayout: "還沒有自訂詞。請在上面輸入詞和注音，或匯入檔案。"
        }
    }
    public static let empty = "清單是空的。"
    public static let noMatch = "找不到符合的詞。"
    /// What the ⓘ beside 清除自訂詞… is about: taking one word away, and what stays in the learned choices.
    public static let removeTopic = "移除自訂詞"
    public static let removeInfo = "移除一個詞，也會忘掉選字記憶裡學到的這個詞。選字記憶還記著你改選的字前面一兩個字，那裡可能留著它；要全部清掉，請再清除選字記憶。"
    public static let clear = "清除自訂詞…"
    public static let close = "完成"

    // What needs doing, above the list.
    public static func unusedLines(_ m: UInt32) -> String { "有 \(m) 行沒有使用。" }
    public static let oldFile = "之前的檔案壞了，已改名成 userwords.tsv.corrupt 留著，裡面的詞沒有載入。"
    public static let closed = "自訂詞現在無法使用。"
    public static let notAFile = "自訂詞的檔案不是一般檔案，善解不讀也不寫。"
    public static let otherAccount = "自訂詞的檔案屬於另一個帳號，善解不讀也不寫，也刪不掉。要先把那個檔案移走。"
    public static let newer = "自訂詞是較新版本的善解存的，這個版本讀不了。更新善解後就能用。"
    public static let brokenTwice = "自訂詞的檔案壞了，而且還留著一份更早壞掉的檔案。刪除更早的那份，就能重新開始。"
    public static let io = "讀寫自訂詞的檔案時失敗。請檢查磁碟空間與資料夾權限。"
    public static let brokeInUse = "自訂詞的檔案在使用中壞了。"
    public static let brokeInUseWords = "下面的詞現在還能用，但不能移除。善解重新啟動，或換鍵盤排列、詞包之後，壞掉的檔案會改名留著，清單會是空的；需要的詞請先記下來。"
    public static let brokeInUseWordsTwice = "下面的詞現在還能用，但不能移除。善解重新啟動，或換鍵盤排列、詞包之後，自訂詞會無法使用，要刪除更早壞掉的那份才能重新開始；需要的詞請先記下來。"
    public static let unreachableNotice = "讀不到自訂詞。"
    public static let retry = "重試"
    public static let deleteLines = "刪除這些行…"
    public static let deleteOldFile = "刪除舊檔案…"
    public static let deleteEarlierFile = "刪除更早的那份…"

    // The confirmations.
    public static let clearTitle = "要清除自訂詞嗎？"
    public static let clearMessage = "會刪除這個帳號的全部自訂詞，無法復原。選字記憶會留著。已經進 Time Machine 備份或本機快照的副本不受影響。"
    public static let clearNewer = "這份是較新版本的善解存的。"
    public static let clearButton = "清除"
    public static func linesTitle(_ m: UInt32) -> String { "要刪除沒有使用的 \(m) 行嗎？" }
    public static let linesMessage = "它們可能是較新版本的善解寫的，也可能是超過 5,000 個上限的詞。刪除後無法復原。"
    public static let oldFileTitle = "要刪除壞掉的舊檔案嗎？"
    public static let earlierFileTitle = "要刪除更早壞掉的那份嗎？"
    public static let oldFileMessage = "裡面可能還有以前加的詞，刪除後無法復原。"
    public static let deleteButton = "刪除"
    public static let cancel = "取消"

    // What came of it.
    public static let removeFailed = "沒有移除，請再試一次。"
    public static let removeUnavailable = "沒有移除，自訂詞的檔案現在不能用。"
    public static let removeChanged = "清單剛剛變了，已重新讀取，請再按一次。"
    public static let cleared = "已清除自訂詞。"
    public static let clearFailed = "有檔案沒有刪掉，請再試一次。"
    public static let clearUnsure = "不確定有沒有清掉，請再試一次。"
    public static let deleted = "已刪除。"
    public static let deletedEarlier = "已刪除更早的那份。後來壞掉的那份也改名留著，自訂詞可以用了。"
    public static let deleteFailed = "沒有刪掉，請再試一次。"
    public static let deleteUnavailable = "沒有刪掉，自訂詞的檔案現在不能用。"
    public static let deleteChanged = "清單剛剛變了，已重新讀取，請再確認一次。"
    public static let deleteUnsure = "不確定有沒有刪掉，已重新讀取清單。"
    public static let stillUnavailable = "還是不能用。"

    // Adding one word.
    public static let word = "詞"
    public static let reading = "注音，用空格隔開"
    public static let add = "加入"
    public static let addTopic = "加入自訂詞"
    public static let addInfo = "詞是 2 到 8 個中文字，填好會自動帶出注音，讀音不對可以直接改。注音每個字一個音節，中間空一格，聲調也要打，一聲不用標，輕聲標在後面，例如「ㄩㄝˋ ㄒㄧㄣ」「ㄋㄧˇ ㄇㄣ˙」。\n\n標準與倚天排列時，在注音欄按鍵就是注音符號，不會變成字。聲調後面會自動空格，一聲請按空白鍵。"
    public static let addInvalid = "沒有加入。詞要是 2 到 8 個中文字，注音每個字一個音節，中間空一格。"

    // Adding those of a file.
    public static let importFile = "匯入…"
    public static let picking = "選擇檔案中…"
    public static let importTitle = "匯入自訂詞"
    public static let importInfo = "可以匯入 UTF-8 的 CSV 或 TSV 檔，每行一個詞和它的注音，1 MiB 以內。以 # 開頭的行、空行與標題列會略過。"
    public static let importFormat = "分隔方式"
    public static func formatLabel(_ f: UserWordsImportFormat) -> String {
        switch f {
        case .auto: "自動"
        case .tsv: "TSV"
        case .csv: "CSV"
        }
    }
    public static let importColumns = "欄位順序"
    public static func columnsLabel(_ c: UserWordsImportColumns) -> String {
        switch c {
        case .auto: "自動"
        case .readingFirst: "讀音在前"
        case .wordFirst: "詞在前"
        }
    }
    public static let countNew = "新增"
    public static let countDuplicate = "重複"
    public static let countInvalid = "無效"
    public static let countOverCap = "超出上限"
    public static let confirmImport = "確認匯入"
    /// Why 確認匯入 cannot be pressed.
    public static func importBlocked(_ r: UserWordsImportResult) -> String? {
        r.overCap > 0 ? "放不下全部的詞，最多 5,000 個。請先移除一些，或把檔案分小。" : r.validNew == 0 ? "沒有可以新增的詞。" : nil
    }
    public static func rowError(_ e: UserWordsImportError) -> String { "第 \(e.line) 行：\(reason(e.reason))" }
    public static func reason(_ r: UserWordsImportReason) -> String {
        switch r {
        case .tooLong: "太長"
        case .quotes: "引號不成對"
        case .columns: "不是兩欄"
        case .word: "詞不是 2 到 8 個中文字"
        case .reading: "注音不對，或和字數不同"
        }
    }
    /// After the rows that are listed, when there are more.
    public static func moreErrors(_ n: UInt32) -> String { "還有 \(n) 行沒有列出。" }

    // What came of it. `isDone`: the words are in the list.
    public typealias Outcome = (text: String, isDone: Bool)
    /// `nil`: no answer came.
    public static func added(_ r: UserWordsImportResult?) -> Outcome {
        guard let r else { return ("不確定有沒有加入，請看清單。", false) }
        guard r.code == .done else { return (r.code == .invalid ? addInvalid : notAdded(r.code), false) }
        if r.applied { return ("已加入。", true) }
        if r.duplicate > 0 { return ("這個詞已經在清單裡。", true) }
        // The core passes over a row that looks like a comment or a heading, and counts nothing.
        return (r.errors.first.map { "沒有加入：\(reason($0.reason))。" } ?? addInvalid, false)
    }
    public static func imported(_ r: UserWordsImportResult?) -> Outcome {
        guard let r else { return ("不確定有沒有匯入，請看清單。", false) }
        guard r.code == .done else { return (notImported(r.code), false) }
        return r.applied ? ("已匯入 \(r.validNew) 個詞。", true) : ("沒有可以新增的詞。", false)
    }
    public static let importNoAnswer = "輸入法沒有回應，沒有匯入。請再試一次。"
    public static func notImported(_ c: UserWordsImportCode) -> String {
        switch c {
        case .invalid: "沒有匯入。檔案要是 UTF-8 的 CSV 或 TSV。"
        case .busy: "已經有一個檔案在選或在讀，請先完成那一個。"
        case .tooLarge: "沒有匯入。檔案超過 1 MiB。"
        case .unreadableFile: "讀不了這個檔案。請選原本的檔案，不要選替身或連結，也不能是空的。"
        case .stale: "這個檔案已經放掉了，請重新選一次。"
        default: notAdded(c)
        }
    }
    private static func notAdded(_ c: UserWordsImportCode) -> String {
        switch c {
        case .failed: "沒有加入，寫檔失敗。請再試一次。"
        case .notNow: "現在不能加入自訂詞。請先把正在打的字送出，再試一次。"
        case .full: "沒有加入，放不下了。自訂詞最多 5,000 個，檔案最多 1 MiB。"
        case .unavailable: "沒有加入，自訂詞的檔案現在不能用。"
        default: "沒有加入，發生內部錯誤。"
        }
    }
}

/// The strings of 詞彙排序查詢 in the settings window (docs/spec/macos-shell.md §9.3). None has a word or a reading in it.
public enum InspectText {
    public static let open = "詞彙排序查詢…"
    public static let title = "詞彙排序查詢"
    public static let query = "注音或詞"
    public static let left = "前文（可不填）"
    public static let ask = "查詢"
    /// The switch that makes the keys type Zhuyin into the first field.
    public static let bopomofoKeys = "注音鍵"
    public static let asking = "查詢中…"
    public static let close = "完成"
    public static let scoreHint = "同一讀音中，分數越高排越前（負數越接近 0 越高）。"
    public static let info = "列出同一個讀音的詞現在怎麼排，只供查看，不會改動任何設定。注音的音節之間空一格；填詞會列出它的讀音，多音字的其他讀音請直接填注音。標準與倚天排列時，打開「注音鍵」，按鍵就是注音符號，不會變成字；要打詞請關掉。前文填游標前的一兩個字，選字記憶會看它。\n\n排序分數越大排越前面；分數通常是負的，越接近 0 越前面，例如 -2.00 排在 -5.00 前面。原始分數是詞庫給的，加上前文、詞的調整與選字記憶才是排序分數。記憶強度會隨時間變小，大約兩週減半。"

    public static let invalid = "查不了。注音或詞要在 128 位元組以內，前文在 64 位元組以內。"
    public static let noAnswer = "輸入法沒有回應，請再試一次。"
    public static func nothing(_ c: InspectCode) -> String {
        switch c {
        case .done: "找不到這個讀音或詞。"
        case .invalid: invalid
        case .notLoaded: "詞庫還沒載入，請稍後再試。"
        case .internalError: "查詢時發生內部錯誤。"
        }
    }
    /// True also when the core stopped at its own limit, which is the same.
    public static let truncated = "只列出排在前面的詞（最多 \(SettingsWire.maxInspectGroups) 個讀音、共 \(SettingsWire.maxInspectTotalCandidates) 個）。"

    public static func source(_ s: InspectSource) -> String {
        switch s {
        case .base: "詞庫"
        case .overlay: "補充詞庫"
        case .pack: "詞包"
        case .userWord: "自訂詞"
        case .newWord: "學到的新詞"
        }
    }
    /// In the order of `InspectRules.each` (aligned with Windows and Linux).
    public static func rules(_ r: InspectRules) -> [String] {
        zip(InspectRules.each, ["自訂詞", "照前文記得", "選過就記得", "記憶已變淡", "常用詞加分", "敏感詞排後面", "異體字排後面"]).filter { r.contains($0.0) }.map(\.1)
    }
    public static func context(_ c: InspectContext) -> String {
        switch c {
        case .none: "沒有"
        case .exact: "前文相同"
        case .lastChar: "前一個字相同"
        case .global: "不分前文"
        case .newWord: "新詞記錄"
        }
    }

    public static let effective = "排序分數"
    public static let base = "原始分數"
    public static let learnedFrom = "選字記憶"
    public static let learned = "記憶強度"
    public static let lastUsed = "上次使用"
    public static let rulesTitle = "調整"

    public static func score(_ v: Double) -> String { String(format: "%.2f", v) }
    /// The day the core counts, which is one of the local calendar, so no time zone moves it. `nil` when nothing was learned, or for a day no
    /// calendar shows sensibly (a damaged file).
    public static func day(_ d: Int64) -> String? {
        guard (1...100_000).contains(d) else { return nil }
        var f = Date.FormatStyle(date: .numeric, time: .omitted, locale: Locale(identifier: "zh_TW"))
        f.timeZone = .gmt
        return Date(timeIntervalSince1970: Double(d) * 86_400).formatted(f)
    }
}
