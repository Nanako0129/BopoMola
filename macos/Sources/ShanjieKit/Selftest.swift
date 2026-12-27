import CShanjie
import Foundation

/// `shanjie --selftest` (docs/spec/macos-shell.md §6): build the engine from Resources, load
/// the LM, type dev302 row 31 with the standard layout and require the unified trigram answer in both chat and formal profiles,
/// then build with the bundled packs (Resources/packs), require the same sentence and one word from each default-on pack, then load the
/// small model (Resources/tinylm.sjtl) and require the rerank to change a chat sentence, and the switch off not to (docs/spec/semantic-rerank.md §8.4), then switch English mixing on and require `rust` Space to revert to the English token `rust`
/// (docs/spec/english-mixed.md §13.1). Returns the exit status. Writes nothing but a fixed message and a return code to stderr; touches no file, UserDefaults, TIS, NSApplication or IMK server.
@MainActor
public enum Selftest {
    /// dev302 / homophones.txt row 31 `ㄅㄧㄢ ㄐㄧㄥˋ ㄉㄜ˙ ㄓㄢˋ ㄕˋ ㄩㄝˋ ㄌㄞˊ ㄩㄝˋ ㄐㄧㄣˇ ㄓㄤ` on the standard layout (docs/spec/keys-and-composition.md §2.1);
    /// a space is the first tone. Both chat and formal profiles share the unified `trigram.sjt3` table in v1.4.0 (trigram-chat.sjt3 retired):
    /// both give `邊境的戰事越來越緊張` with `trigram.sjt3` beside the model and `邊境的戰士越來越緊張` without it, so this catches a missing trigram table.
    static let row31Standard = "1u0 ru/42k7504g4m,4x96m,4rup35; "
    static let expected: [(profile: UInt32, keys: String, text: String)] = [
        (0, row31Standard, "邊境的戰事越來越緊張"), (1, row31Standard, "邊境的戰事越來越緊張"),
    ]

    /// The bundled word pack (docs/spec/lexicon-and-packs.md §4.1): 混沌之治 `ㄏㄨㄣˋ ㄉㄨㄣˋ ㄓ ㄓˋ` on the standard layout. The chat
    /// profile spells it 混沌之至 without the pack, so the sentence is the pack word only if the pack loaded.
    static let packWordStandard = "cjp42jp45 54"
    static let packWord = "混沌之治"
    /// The bundled IT+AI pack (docs/spec/lexicon-and-packs.md §4.2, §4.3): 螢幕保護器 `ㄧㄥˊ ㄇㄨˋ ㄅㄠˇ ㄏㄨˋ ㄑㄧˋ` on the standard layout, chat profile. It is a row of the pack, and
    /// both profiles spell it 螢幕保護氣 without the pack and 螢幕保護器 with it, so the sentence is the word only if the pack loaded.
    static let itWordStandard = "u/6aj41l3cj4fu4"
    static let itWord = "螢幕保護器"
    /// The bundled beauty pack (docs/spec/lexicon-and-packs.md §4.2, §8.3): 眼線液筆 `ㄧㄢˇ ㄒㄧㄢˋ ㄧˋ ㄅㄧˇ` on the standard layout,
    /// chat profile, small model not yet loaded. Without the beauty bit the first is 眼線液比, with it 眼線液筆, so the sentence is the word only if the beauty pack loaded.
    static let beautyWordStandard = "u03vu04u41u3"
    static let beautyWord = "眼線液筆"
    /// The bundled meme pack (docs/spec/lexicon-and-packs.md §4.4, §9.3): 台灣難波萬 `ㄊㄞˊ ㄨㄢ ㄋㄢˊ ㄅㄛ ㄨㄢˋ` on the standard layout,
    /// chat profile. Without the meme bit the chat engine's first is 台灣南波萬, with it 台灣難波萬, so the sentence is the word only if the meme pack loaded.
    static let memeWordStandard = "w96j0 s061i j04"
    static let memeWord = "台灣難波萬"

    /// v1.4.0 (docs/spec/semantic-rerank.md §8.4): homophones.txt row 10 `ㄓㄥˋ ㄈㄨˇ ㄐㄩㄝˊ ㄉㄧㄥˋ ㄈㄟˋ ㄓˇ ㄓㄜˋ ㄒㄧㄤˋ ㄐㄧㄡˋ ㄍㄨㄟ ㄉㄧㄥˋ`
    /// on the standard layout, chat profile, no left context, with or without the bundled packs: the n-gram's first is 政府決定廢止這項就規定 and the rerank picks 政府決定廢止這項舊規定.
    /// A space is the first tone. The tests derive the same keys from the zhuyin independently.
    static let rerankRowStandard = "5/4zj3rm,62u/4zo4535k4vu;4ru.4ejo 2u/4"
    static let rerankedText = "政府決定廢止這項舊規定"
    static let ngramText = "政府決定廢止這項就規定"

    /// zhen-revert: `rust` then Space on the standard layout reverts to the raw keys at the third key (`s` over `r`'s column) and Space
    /// ends the run as one English token: the preedit is the word, no candidate window, no run left open.
    static let englishKeys = "rust "
    static let englishToken = "rust"

    /// The message and code of the last failure `run` returned, `nil` after a pass: the same text `run` writes to stderr, kept so the tests can tell
    /// which check failed (a load refused with code 3 is not a wrong sentence).
    public private(set) static var lastFailure: String?

    public static func run(resources: URL) -> Int32 {
        lastFailure = nil
        let lmPath = resources.appendingPathComponent("bigram.sjlm").path
        // The pack off: the engine the app had before the pack existed. Scoped so it is freed before the
        // second engine exists (only one at a time, like the shell).
        do {
            let (made, code) = CoreEngine.make(dataDir: resources.path, layout: 0)
            guard let engine = made else { return fail("selftest: shanjie_engine_new failed, code", code) }
            let lm = engine.loadLM(path: lmPath)
            guard lm == 0 else { return fail("selftest: shanjie_engine_load_lm failed, code", lm) }
            if let bad = checkSentences(engine) { return bad }
        }
        // The pack on, as the shell ships it (default on): a missing or corrupt bundled pack must fail here,
        // and the ordinary sentence must still come out the same.
        let (packed, packCode) = CoreEngine.make(dataDir: resources.path, layout: 0,
                                                  packsDir: resources.appendingPathComponent("packs").path,
                                                  packs: UInt32(SHANJIE_PACK_ACG) | UInt32(SHANJIE_PACK_IT) | UInt32(SHANJIE_PACK_MEME) | UInt32(SHANJIE_PACK_BEAUTY))
        guard let withPack = packed else { return fail("selftest: shanjie_engine_new_packs failed, code", packCode) }
        let packLM = withPack.loadLM(path: lmPath)
        guard packLM == 0 else { return fail("selftest: shanjie_engine_load_lm (pack) failed, code", packLM) }
        if let bad = checkSentences(withPack) { return bad }
        if case .failed(let c) = withPack.setProfile(0) { return fail("selftest: shanjie_engine_set_profile (pack) failed, code", c) }
        let (word, c) = type(packWordStandard, withPack)
        guard c == 0 else { return fail("selftest: shanjie_engine_key (pack) failed, code", c) }
        guard word == packWord else { return fail("selftest: the bundled word pack is not in effect, code", 0) }
        let (itShown, itCode) = type(itWordStandard, withPack)
        guard itCode == 0 else { return fail("selftest: shanjie_engine_key (it pack) failed, code", itCode) }
        guard itShown == itWord else { return fail("selftest: the bundled IT+AI word pack is not in effect, code", 0) }
        let (beautyShown, beautyCode) = type(beautyWordStandard, withPack)
        guard beautyCode == 0 else { return fail("selftest: shanjie_engine_key (beauty pack) failed, code", beautyCode) }
        guard beautyShown == beautyWord else { return fail("selftest: the bundled beauty word pack is not in effect, code", 0) }
        let (memeShown, memeCode) = type(memeWordStandard, withPack)
        guard memeCode == 0 else { return fail("selftest: shanjie_engine_key (meme pack) failed, code", memeCode) }
        guard memeShown == memeWord else { return fail("selftest: the bundled meme word pack is not in effect, code", 0) }
        // The small model, as the shell loads it: a bundle without it (or with one for another n-gram model) fails here, so
        // 語意校正 cannot ship silently doing nothing.
        let tiny = withPack.loadTinyLM(path: resources.appendingPathComponent(Shell.tinyLMFile).path)
        guard tiny == 0 else { return fail("selftest: shanjie_engine_load_tinylm failed, code", tiny) }
        for (on, text) in [(true, rerankedText), (false, ngramText)] {
            if case .failed(let c) = withPack.setRerank(on) { return fail("selftest: shanjie_engine_set_rerank failed, code", c) }
            let (shown, c) = typeReranked(rerankRowStandard, withPack)
            guard c == 0 else { return fail("selftest: rerank typing failed, code", c) }
            guard shown == text else { return fail("selftest: unexpected rerank composition with the switch", on ? 1 : 0) }
        }
        // English mixing: a core that does not revert the raw keys fails here, so 中英混打 cannot ship silently doing nothing. The switch
        // goes back off afterwards, as it starts.
        if case .failed(let c) = withPack.setEnglish(true) { return fail("selftest: shanjie_engine_set_english failed, code", c) }
        var token: CoreOutput?
        for k in keyEvents(englishKeys) {
            switch withPack.key(k) {
            case .ok(let o): token = o
            case .failed(let c): return fail("selftest: English typing failed, code", c)
            }
        }
        if case .failed(let c) = withPack.reset(mode: 1) { return fail("selftest: shanjie_engine_reset failed, code", c) }
        if case .failed(let c) = withPack.setEnglish(false) { return fail("selftest: shanjie_engine_set_english (off) failed, code", c) }
        guard let token, token.preedit == englishToken, token.candidates.isEmpty, token.englishRunLength == 0 else {
            return fail("selftest: the English token did not come out of the raw keys, code", 0)
        }
        return 0
    }

    /// The keys of a layout string: a space is the first tone, everything else a character key. The one mapping `type` and
    /// `typeReranked` share.
    private static func keyEvents(_ keys: String) -> [ShanjieKey] {
        keys.unicodeScalars.map {
            $0 == " " ? ShanjieKey(kind: KeyMap.space, ch: 0, modifiers: 0)
                      : ShanjieKey(kind: KeyMap.char, ch: $0.value, modifiers: 0)
        }
    }

    /// Types `keys` and after every key takes the job, runs it and applies it, all on this thread (the shell runs it on a queue);
    /// returns the composition shown at the end and discards it, or a nonzero code.
    private static func typeReranked(_ keys: String, _ engine: CoreEngine) -> (String, Int32) {
        var shown = ""
        for k in keyEvents(keys) {
            switch engine.key(k) {
            case .ok(let o): shown = o.preedit
            case .failed(let c): return ("", c)
            }
            let (job, c) = engine.rerankTake(free: { shanjie_rerank_free($0) })
            guard c == 0 else { return ("", c) }
            guard let job else { continue }
            let r = job.run()
            guard r == 0 else { return ("", r) }
            switch job.apply(on: engine) {
            case .ok(let o): shown = o.preedit
            case .failed(let c) where c == SHANJIE_NO_CHANGE: break
            case .failed(let c): return ("", c)
            }
        }
        if case .failed(let c) = engine.reset(mode: 1) { return ("", c) }
        return (shown, 0)
    }

    /// The `expected` rows in their profiles; nil when all match, else the exit status.
    private static func checkSentences(_ engine: CoreEngine) -> Int32? {
        for (profile, keys, text) in expected {
            if case .failed(let c) = engine.setProfile(profile) {
                return fail("selftest: shanjie_engine_set_profile failed, code", c)
            }
            let (committed, c) = type(keys, engine)
            if c != 0 { return fail("selftest: shanjie_engine_key failed, code", c) }
            if committed != text { return fail("selftest: unexpected sentence for profile", Int32(profile)) }
        }
        return nil
    }

    /// Types `keys` (a space is the first tone) and Enter; returns the committed text, or a nonzero code.
    private static func type(_ keys: String, _ engine: CoreEngine) -> (String, Int32) {
        var all = keyEvents(keys)
        all.append(ShanjieKey(kind: KeyMap.enter, ch: 0, modifiers: 0))
        var committed = ""
        for k in all {
            switch engine.key(k) {
            case .ok(let o): committed += o.commit
            case .failed(let c): return ("", c)
            }
        }
        return (committed, 0)
    }

    /// Only the fixed message and a number; never input or output text.
    private static func fail(_ message: StaticString, _ code: Int32) -> Int32 {
        lastFailure = "\(message) \(code)"
        FileHandle.standardError.write(Data("\(message) \(code)\n".utf8))
        return 1
    }
}
