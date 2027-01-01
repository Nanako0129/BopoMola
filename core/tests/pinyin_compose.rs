//! The engine's pinyin mode (docs/spec/pinyin.md) key by key, against the real lexicon and models in `data/lm/`.
use core::engine::{
    Engine, Key, KeyKind, Layout, Output, ResetMode, Shared, GRID_ROWS, HALF_PUNCT_ALL_MASK, HALF_PUNCT_DEFAULT_MASK, MOD_CAPSLOCK, MOD_COMMAND,
    MOD_CONTROL, MOD_OPTION, MOD_SHIFT, PAGE_SIZE,
};
use core::lm::Profile;
use core::tinylm::RerankLevel;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

const DEFAULT_PACKS: u32 = core::engine::PACK_DEFAULT;

/// The checkout; or `SHANJIE_TEST_ROOT` (scripts/test-predidx-mapped.sh): a mirror of it whose data/lexicon also holds the three precompiled files.
fn root() -> PathBuf {
    std::env::var_os("SHANJIE_TEST_ROOT").map_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf(), PathBuf::from)
}

/// The real lexicon and models, loaded once per test binary; fails loudly when `data/lm/bigram.sjlm` is missing (CONTRIBUTING.md:50-71, 77).
fn shared() -> &'static Shared {
    static S: OnceLock<Shared> = OnceLock::new();
    S.get_or_init(|| {
        let r = root();
        let lm = r.join("data/lm/bigram.sjlm");
        assert!(
            lm.exists(),
            "missing {}: download models first (see CONTRIBUTING.md lines 50-71, e.g. `GITHUB_REPOSITORY=Nanako0129/BopoMola bash scripts/fetch-models.sh`)",
            lm.display()
        );
        let packs = r.join("data/packs");
        let mut e = Engine::new_with_packs(&r.join("data/lexicon"), Layout::Standard, Some((&packs, DEFAULT_PACKS))).expect("build engine");
        e.load_lm(&lm).expect("load_lm");
        let tinylm = r.join("data/lm/tinylm.sjtl");
        if tinylm.exists() {
            e.load_tinylm(&tinylm).expect("load_tinylm");
            let colloquial = r.join("data/lm/colloquial.sjlm");
            if colloquial.exists() {
                e.load_colloquial(&colloquial).expect("load_colloquial");
            }
        }
        e.share().expect("share engine")
    })
}

/// An engine set up as the macOS shell sets one up (rerank on, chat), in pinyin mode.
fn engine() -> Engine {
    let s = shared();
    let packs = root().join("data/packs");
    let mut e = Engine::new_shared(s, Layout::Pinyin, Some((&packs, DEFAULT_PACKS))).expect("new_shared");
    e.set_demote(true).unwrap();
    e.set_profile(Profile::Chat).unwrap();
    e.set_rerank(true).unwrap();
    e.set_rerank_level(RerankLevel::Standard).unwrap();
    e
}

/// With `SHANJIE_TEST_ROOT` (the mapped run) the default packs' layer of this file's engines is read from `packs-default.sjpk`, and their reading
/// table and word-boost tables from `load-derived.sjld`: a run that built them would prove nothing.
#[test]
fn the_mapped_run_reads_the_packs_and_the_derived_tables_from_their_files() {
    if std::env::var_os("SHANJIE_TEST_ROOT").is_some() {
        let e = engine();
        assert_eq!((e.packimg_source(), e.reading_source(), e.word_boost_source()), ("mmap", "file", "file"));
    }
}

fn ch(e: &mut Engine, c: char) -> Output {
    e.key(Key::ch(c, 0)).unwrap()
}

fn typ(e: &mut Engine, s: &str) -> Output {
    let mut last = None;
    for c in s.chars() {
        last = Some(ch(e, c));
    }
    last.expect("something typed")
}

fn special(e: &mut Engine, kind: KeyKind) -> Output {
    e.key(Key::new(kind)).unwrap()
}

#[test]
fn a_sentence_and_space() {
    let mut e = engine();
    let o = typ(&mut e, "womenmingtian");
    assert!(o.handled && o.commit.is_empty());
    assert_eq!(o.preedit, "womenmingtian");
    assert_eq!(o.cursor_utf16, 13);
    assert_eq!((o.active_span_utf16_start, o.active_span_utf16_len), (0, 13));
    assert_eq!(o.candidates[0], "我們明天");
    assert_eq!((o.selected, o.first, o.columns), (Some(0), 0, 0));
    assert!(o.candidates.len() <= PAGE_SIZE && o.total as usize >= o.candidates.len());
    let o = special(&mut e, KeyKind::Space);
    assert!(o.handled);
    assert_eq!(o.commit, "我們明天");
    assert!(o.preedit.is_empty() && o.candidates.is_empty() && o.total == 0);
    // The next key on the empty composition passes through.
    let o = special(&mut e, KeyKind::Space);
    assert!(!o.handled && o.commit.is_empty());
}

#[test]
fn an_abbreviation_lists_the_word() {
    let mut e = engine();
    let o = typ(&mut e, "xq");
    assert!(o.candidates.iter().any(|c| c == "需求"), "{:?}", o.candidates);
}

#[test]
fn a_word_then_the_rest() {
    let mut e = engine();
    let o = typ(&mut e, "womenmingtian");
    // 我們 is listed as a word for the start (after the sentences).
    let i = o.candidates.iter().position(|c| c == "我們").expect("我們 among the candidates");
    assert!(i >= 1);
    let o = ch(&mut e, char::from(b'1' + i as u8));
    assert!(o.handled && o.commit.is_empty());
    assert_eq!(o.preedit, "我們mingtian");
    assert_eq!((o.active_span_utf16_start, o.active_span_utf16_len), (2, 8));
    assert_eq!(o.candidates[0], "明天");
    let o = ch(&mut e, '1');
    assert_eq!(o.commit, "我們明天");
    assert!(o.preedit.is_empty());

    // A word that covers every letter sends everything.
    let o = typ(&mut e, "women");
    let i = o.candidates.iter().position(|c| c == "我們").expect("我們");
    let o = e.pick(i).unwrap().expect("a click on the page");
    assert_eq!(o.commit, "我們");
    assert!(o.preedit.is_empty());
}

#[test]
fn option_backspace_deletes_pinyin_spelling_and_picked_words() {
    let mut e = engine();
    let delete = Key { modifiers: MOD_OPTION, ..Key::new(KeyKind::Backspace) };
    assert!(!e.key(delete).unwrap().handled);
    let o = typ(&mut e, "womenmingtian");
    assert_eq!(o.candidates[0], "我們明天");
    let o = e.key(delete).unwrap();
    assert!(o.handled && o.commit.is_empty());
    assert_eq!(o.preedit, "women");
    assert!(e.key(delete).unwrap().preedit.is_empty());

    let o = typ(&mut e, "womenmingtian");
    let index = o.candidates.iter().position(|c| c == "我們").unwrap();
    assert_eq!(e.pick(index).unwrap().unwrap().preedit, "我們mingtian");
    assert_eq!(e.key(delete).unwrap().preedit, "我們");
    assert_eq!(special(&mut e, KeyKind::Backspace).preedit, "我");
    let empty = e.key(delete).unwrap();
    assert!(empty.handled && empty.commit.is_empty() && empty.preedit.is_empty() && empty.candidates.is_empty());
    assert!(!e.key(delete).unwrap().handled);
}

#[test]
fn backspace_esc_enter() {
    let mut e = engine();
    // Backspace takes letters, then picked characters; on the empty composition it passes through.
    typ(&mut e, "wo");
    let o = special(&mut e, KeyKind::Backspace);
    assert!(o.handled && o.preedit == "w" && !o.candidates.is_empty());
    let o = special(&mut e, KeyKind::Backspace);
    assert!(o.handled && o.preedit.is_empty() && o.candidates.is_empty() && o.commit.is_empty());
    let o = special(&mut e, KeyKind::Backspace);
    assert!(!o.handled && o.commit.is_empty());

    let o = typ(&mut e, "womenmingtian");
    let i = o.candidates.iter().position(|c| c == "我們").expect("我們");
    e.pick(i).unwrap().unwrap();
    let mut o = special(&mut e, KeyKind::Backspace);
    for _ in 1.."mingtian".len() {
        o = special(&mut e, KeyKind::Backspace);
    }
    assert_eq!(o.preedit, "我們");
    assert!(o.candidates.is_empty());
    let o = special(&mut e, KeyKind::Backspace);
    assert_eq!(o.preedit, "我");
    // Enter sends the picked text and the raw letters.
    typ(&mut e, "hao");
    let o = special(&mut e, KeyKind::Enter);
    assert!(o.handled);
    assert_eq!(o.commit, "我hao");
    assert!(o.preedit.is_empty());

    // Esc drops everything.
    typ(&mut e, "nihao");
    let o = special(&mut e, KeyKind::Esc);
    assert!(o.handled && o.commit.is_empty() && o.preedit.is_empty() && o.candidates.is_empty());
}

#[test]
fn the_empty_composition_passes_keys_on() {
    let mut e = engine();
    for k in [Key::new(KeyKind::Space), Key::new(KeyKind::Enter), Key::new(KeyKind::Backspace), Key::new(KeyKind::Left), Key::ch('1', 0), Key::ch('-', 0), Key::ch('a', MOD_SHIFT), Key::ch('c', MOD_COMMAND)] {
        let o = e.key(k).unwrap();
        assert!(!o.handled && o.commit.is_empty() && o.preedit.is_empty());
    }
    // A key with Command while composing passes through and changes nothing.
    let before = typ(&mut e, "ni");
    let o = e.key(Key::ch('c', MOD_COMMAND)).unwrap();
    assert!(!o.handled && o.preedit == before.preedit && o.candidates == before.candidates);
    // Shift+letter while composing is eaten.
    let o = e.key(Key::ch('a', MOD_SHIFT)).unwrap();
    assert!(o.handled && o.preedit == "ni");
}

#[test]
fn punctuation() {
    let mut e = engine();
    // Empty: sent at once.
    for (k, want) in [(Key::ch(',', 0), "，"), (Key::ch('.', 0), "。"), (Key::ch('/', MOD_SHIFT), "？"), (Key::ch('[', 0), "「"), (Key::ch('1', MOD_SHIFT), "！")] {
        let o = e.key(k).unwrap();
        assert!(o.handled && o.preedit.is_empty());
        assert_eq!(o.commit, want);
    }
    // Composing: the first sentence, then the mark.
    typ(&mut e, "nihao");
    let o = ch(&mut e, ',');
    assert_eq!(o.commit, "你好，");
    assert!(o.preedit.is_empty());
    // `'` separates syllables while composing.
    let o = typ(&mut e, "xi'an");
    assert_eq!(o.preedit, "xi'an");
    assert_eq!(o.candidates[0], "西安");
    special(&mut e, KeyKind::Esc);
}

#[test]
fn pages_and_highlight() {
    let mut e = engine();
    let o = typ(&mut e, "shi");
    assert!(o.total as usize > PAGE_SIZE, "more than a page for shi: {}", o.total);
    assert_eq!(o.candidates.len(), PAGE_SIZE);
    let page1 = o.candidates.clone();
    let o = ch(&mut e, '=');
    assert!(o.handled && o.first as usize == PAGE_SIZE && o.selected == Some(0));
    assert_ne!(o.candidates, page1);
    let second = o.candidates[1].clone();
    // A digit picks on the page shown.
    let o = ch(&mut e, '2');
    assert_eq!(o.commit, second);
    typ(&mut e, "shi");
    let o = e.page(1).unwrap().unwrap();
    assert_eq!(o.first as usize, PAGE_SIZE);
    let o = ch(&mut e, '-');
    assert_eq!((o.first, o.selected), (0, Some(0)));
    let o = special(&mut e, KeyKind::Right);
    assert_eq!(o.selected, Some(1));
    let want = o.candidates[1].clone();
    let o = special(&mut e, KeyKind::Space);
    assert_eq!(o.commit, want);
}

#[test]
fn the_ascii_state() {
    let mut e = engine();
    let o = e.set_ascii(true).unwrap();
    assert!(o.handled && o.preedit.is_empty());
    let o = ch(&mut e, 'a');
    assert!(!o.handled && o.commit.is_empty() && o.preedit.is_empty());
    let o = ch(&mut e, ',');
    assert!(!o.handled && o.commit.is_empty());
    e.set_ascii(false).unwrap();
    // Switched on while composing: the composition stays, and the next printable character sends it raw and passes on.
    typ(&mut e, "ni");
    let o = e.set_ascii(true).unwrap();
    assert_eq!(o.preedit, "ni");
    let o = ch(&mut e, 'x');
    assert!(!o.handled);
    assert_eq!(o.commit, "ni");
    assert!(o.preedit.is_empty());
}

/// `Ctrl+\` passes on in the ASCII state with the composition left as it is, like the other Ctrl keys; in Chinese mode key schemes 0 and 2 send the `、`.
#[test]
fn ctrl_backslash_passes_on_in_the_ascii_state() {
    for scheme in 0..3 {
        for typed in ["", "ni"] {
            let mut e = engine();
            e.set_key_scheme(scheme).unwrap().unwrap();
            if !typed.is_empty() {
                typ(&mut e, typed);
            }
            let before = e.set_ascii(true).unwrap();
            for key in [Key::ch('\\', MOD_CONTROL), Key::ch(',', MOD_CONTROL)] {
                let o = e.key(key).unwrap();
                assert!(!o.handled && o == Output { handled: false, ..before.clone() } && o.preedit == typed, "scheme {scheme}, {typed:?}, {}", key.ch);
            }
            e.set_ascii(false).unwrap();
            let o = e.key(Key::ch('\\', MOD_CONTROL)).unwrap();
            assert!(o.handled == (scheme != 1) && o.commit.ends_with('、') == (scheme != 1), "scheme {scheme}, {typed:?}, Chinese mode");
        }
    }
}

#[test]
fn async_rerank_job_no_pred_and_reset() {
    let mut e = engine();
    e.set_pred_async(true);
    // 我們明天: the n-gram margin is over the shipped tau, a confident no-op: no job (PROP-3AB-RERANK-PRED, docs/spec/semantic-rerank.md §6.1).
    typ(&mut e, "womenmingtian");
    assert!(e.take_rerank_job().is_none(), "a confident pinyin sentence makes no RerankJob");
    e.reset(ResetMode::Discard);
    typ(&mut e, "wodengyixiazaiguoqu");
    assert!(e.take_pred_job().is_none() && !e.pred_pending());
    // With tinylm + rerank + demote on and >= 2 candidate sentences under tau apart, Pinyin emits an async rerank job.
    let job = e.take_rerank_job();
    assert!(job.is_some(), "expected async RerankJob for multi-candidate pinyin sentence");
    if let Some(j) = job {
        let res = j.run();
        let _ = e.apply_rerank(res).unwrap();
    }
    let o = e.reset(ResetMode::Commit);
    assert_eq!(o.commit, "wodengyixiazaiguoqu");
    typ(&mut e, "ni");
    let o = e.reset(ResetMode::Discard);
    assert!(o.commit.is_empty() && o.preedit.is_empty());
    // Settings snapshots show the pinyin composition, keeping the open window's latched orientation until reopen.
    typ(&mut e, "ni");
    let o = e.set_candidate_vertical(true).unwrap();
    assert_eq!(o.preedit, "ni");
    assert_eq!(o.vertical, 0, "open window retains latched horizontal orientation");
    let o = ch(&mut e, 'h');
    assert_eq!(o.vertical, 0, "still inside same open window");
    special(&mut e, KeyKind::Esc);
    let o = typ(&mut e, "ni");
    assert_eq!(o.vertical, 1, "reopened window adopts vertical=1");
}

#[test]
fn mac_and_ms_punctuation_and_composing_precedence() {
    let mut e = engine();
    // Empty composition in scheme 0 (Mac): `=` always passes through (matches bit 22 greyed out).
    let o = ch(&mut e, '=');
    assert!(!o.handled && o.commit.is_empty() && o.preedit.is_empty());
    // Empty composition in scheme 0: `, . ; /` and `` ` [ ] \ ' `` commit punctuation.
    for (k, want) in [
        (Key::ch(',', 0), "，"),
        (Key::ch('.', 0), "。"),
        (Key::ch(';', 0), "；"),
        (Key::ch('/', 0), "／"),
        (Key::ch('[', 0), "「"),
        (Key::ch('\'', 0), "‘"),
    ] {
        let o = e.key(k).unwrap();
        assert!(o.handled && o.commit == want, "scheme 0 empty {:?} got {:?}", k.ch, o.commit);
    }
    // Half-punct bit 23 (`[`) works in scheme 0.
    e.set_half_punct(1 << 23).unwrap();
    let o = ch(&mut e, '[');
    assert!(o.handled && o.commit == "[");
    e.set_half_punct(0).unwrap();

    // PageUp/PageDown: pass through in horizontal mode, page in vertical mode after reopening.
    e.set_candidate_vertical(false).unwrap();
    typ(&mut e, "shi");
    let o = special(&mut e, KeyKind::PageDown);
    assert!(!o.handled, "horizontal PageDown must pass through");
    e.set_candidate_vertical(true).unwrap();
    special(&mut e, KeyKind::Esc);
    typ(&mut e, "shi");
    let o = special(&mut e, KeyKind::PageDown);
    assert!(o.handled && o.first as usize == PAGE_SIZE, "vertical PageDown must page");
    let o = special(&mut e, KeyKind::PageUp);
    assert!(o.handled && o.first == 0, "vertical PageUp must return to page 0");
    special(&mut e, KeyKind::Esc);
    e.set_candidate_vertical(false).unwrap();

    // Scheme 1 (Windows MS): empty `=`, `'`, `[`, `Shift+1` pass through; `, . ; /` commit full-width.
    e.set_key_scheme(1).unwrap();
    for k in [Key::ch('=', 0), Key::ch('\'', 0), Key::ch('[', 0), Key::ch('1', MOD_SHIFT)] {
        let o = e.key(k).unwrap();
        assert!(!o.handled && o.commit.is_empty(), "scheme 1 empty {:?} must pass through", k.ch);
    }
    for (c, want) in [(',', "，"), ('.', "。"), (';', "；"), ('/', "／")] {
        let o = ch(&mut e, c);
        assert!(o.handled && o.commit == want, "scheme 1 empty {c}");
    }
    // Scheme 1 while composing: `'` is syllable separator (`xi'an` -> 西安), `-`/`=` page candidates without committing ASCII.
    let o = typ(&mut e, "xi'an");
    assert_eq!(o.preedit, "xi'an");
    assert_eq!(o.candidates[0], "西安");
    special(&mut e, KeyKind::Esc);
    typ(&mut e, "shi");
    let o = ch(&mut e, '=');
    assert!(o.handled && o.commit.is_empty() && o.first as usize == PAGE_SIZE, "scheme 1 composing `=` pages");
    let o = ch(&mut e, '-');
    assert!(o.handled && o.commit.is_empty() && o.first == 0, "scheme 1 composing `-` pages back");
    // Scheme 1 while composing: `Shift+1` commits via `ms_punct_of` with `handled == true`;
    // horizontal plain `[` is eaten (stays collapsed, no punctuation); vertical plain `[` still commits;
    // plain `` ` `` opens the backtick leader.
    let o = e.key(Key::ch('1', MOD_SHIFT)).unwrap();
    assert!(o.handled && o.commit.ends_with('!') && o.preedit.is_empty(), "scheme 1 Shift+1 commits with handled=true: {:?}", o.commit);
    typ(&mut e, "nihao");
    let o = ch(&mut e, '[');
    assert!(o.handled && o.commit.is_empty() && o.preedit == "nihao" && o.columns == 0, "scheme 1 horizontal plain `[` eaten: commit={:?} cols={}", o.commit, o.columns);
    special(&mut e, KeyKind::Esc);
    e.set_candidate_vertical(true).unwrap();
    typ(&mut e, "nihao");
    let o = ch(&mut e, '[');
    assert!(o.handled && o.commit == "你好[" && o.preedit.is_empty(), "scheme 1 vertical plain `[` commits with handled=true: {:?}", o.commit);
    e.set_candidate_vertical(false).unwrap();
    typ(&mut e, "nihao");
    let o_bt = ch(&mut e, '`');
    assert!(o_bt.handled && o_bt.commit.is_empty() && o_bt.preedit == "nihao`" && o_bt.candidates.is_empty(), "scheme 1 plain backtick opens leader while composing: {:?}", o_bt.preedit);
    let o_esc = special(&mut e, KeyKind::Esc);
    assert!(o_esc.handled && o_esc.commit.is_empty() && o_esc.preedit == "nihao" && !o_esc.candidates.is_empty(), "Esc cancels leader and restores composition");
    let o_esc2 = special(&mut e, KeyKind::Esc);
    assert!(o_esc2.handled && o_esc2.preedit.is_empty());
}

#[test]
fn prefix_cache_invalidates_on_backspace_to_empty_and_set_left_context() {
    let mut e = engine();
    e.set_learning(true);
    e.set_today(Some(20_000));
    // Teach a non-first candidate of "shi" (index 5) under "我們" and "誓言" under "我的" for "shiyan".
    e.set_left_context("我們");
    let o = typ(&mut e, "shi");
    assert!(o.candidates.len() > 5, "shi should have >5 candidates");
    e.pick(5).unwrap().unwrap();
    e.set_left_context("我的");
    let o = typ(&mut e, "shiyan");
    let idx = o.candidates.iter().position(|c| c == "誓言").expect("誓言 in candidates");
    e.pick(idx).unwrap().unwrap();

    // Path A: Backspace-to-empty ends composition and must not leak cached prefix words into the next composition's context.
    e.set_left_context("我們");
    let _ = ch(&mut e, 's');
    let bs = special(&mut e, KeyKind::Backspace);
    assert!(bs.preedit.is_empty());
    e.set_left_context("這個");
    let after_bs = ch(&mut e, 's');
    special(&mut e, KeyKind::Esc);
    e.set_left_context("這個");
    let fresh = ch(&mut e, 's');
    assert_eq!(after_bs.candidates, fresh.candidates, "prefix_cache leaked across Backspace-to-empty");
    special(&mut e, KeyKind::Esc);

    // Path B: `set_left_context` mid-composition at >= 7 syllables must invalidate `prefix_cache`.
    e.set_left_context("我的");
    let _ = typ(&mut e, "shiyanzhegewentima");
    e.set_left_context("這個");
    let after_ctx = ch(&mut e, 'b');
    special(&mut e, KeyKind::Esc);
    e.set_left_context("這個");
    let fresh_ctx = typ(&mut e, "shiyanzhegewentimab");
    assert_eq!(after_ctx.candidates, fresh_ctx.candidates, "prefix_cache leaked across mid-composition set_left_context");
}

#[test]
fn space_with_empty_cands_never_passes_through_while_composing() {
    // Lexicon-only engine (no LM loaded): letters compose with empty candidates; Space eats (`handled == true`), Enter commits raw.
    let mut e = Engine::new(&root().join("data/lexicon"), Layout::Pinyin).expect("lexicon-only pinyin engine");
    let o = typ(&mut e, "ni");
    assert!(o.handled && o.preedit == "ni" && o.candidates.is_empty());
    let o = special(&mut e, KeyKind::Space);
    assert!(o.handled && o.commit.is_empty() && o.preedit == "ni", "Space with empty cands must be eaten");
    let o = special(&mut e, KeyKind::Enter);
    assert!(o.handled && o.commit == "ni" && o.preedit.is_empty());
    // Lexicon-only (no LM): ResetMode::CommitFinished segments continuous letters and drops only the trailing unfinished syllable.
    typ(&mut e, "nihao");
    let r = e.reset(ResetMode::CommitFinished);
    assert!(r.handled && r.commit == "nihao" && r.preedit.is_empty(), "no-LM mode 2 keeps complete `nihao`: {:?}", r.commit);
    typ(&mut e, "nihaozhon");
    let r = e.reset(ResetMode::CommitFinished);
    assert!(r.handled && r.commit == "nihao" && r.preedit.is_empty(), "no-LM mode 2 drops trailing `zhon`: {:?}", r.commit);
    typ(&mut e, "zhon");
    let r = e.reset(ResetMode::CommitFinished);
    assert!(r.handled && r.commit.is_empty() && r.preedit.is_empty(), "no-LM mode 2 drops lone `zhon`: {:?}", r.commit);

    // Real LM engine: picked prefix with backspaced-empty letters commits picked on Space with `handled == true`.
    let mut e = engine();
    let o = typ(&mut e, "womenmingtian");
    let i = o.candidates.iter().position(|c| c == "我們").expect("我們");
    e.pick(i).unwrap().unwrap();
    for _ in 0.."mingtian".len() {
        special(&mut e, KeyKind::Backspace);
    }
    let o = special(&mut e, KeyKind::Space);
    assert!(o.handled && o.commit == "我們" && o.preedit.is_empty());
}

#[test]
fn reset_mode_2_drops_trailing_unfinished_syllable_and_window_latches_settings() {
    let mut e = engine();

    // ResetMode::CommitFinished (mode 2): drops trailing unfinished pinyin syllable (`zhon`).
    typ(&mut e, "zhon");
    let r = e.reset(ResetMode::CommitFinished);
    assert!(r.handled && r.commit.is_empty() && r.preedit.is_empty(), "mode 2 on lone unfinished `zhon` commits empty: {:?}", r.commit);

    typ(&mut e, "nihaozhon");
    let r = e.reset(ResetMode::CommitFinished);
    assert!(r.handled && r.commit == "nihao" && r.preedit.is_empty(), "mode 2 drops trailing `zhon` from `nihaozhon`: {:?}", r.commit);

    // Picked prefix + unfinished tail -> commits picked prefix only.
    let o = typ(&mut e, "nihaozhon");
    let i = o.candidates.iter().position(|c| c == "你好").expect("你好");
    e.pick(i).unwrap().unwrap();
    let r = e.reset(ResetMode::CommitFinished);
    assert!(r.handled && r.commit == "你好" && r.preedit.is_empty(), "mode 2 keeps picked prefix and drops `zhon`: {:?}", r.commit);

    // Complete syllable stays intact on mode 2; mode 0 still commits full raw string; mode 1 discards.
    typ(&mut e, "nihao");
    let r = e.reset(ResetMode::CommitFinished);
    assert_eq!(r.commit, "nihao");
    typ(&mut e, "zhon");
    let r = e.reset(ResetMode::Commit);
    assert_eq!(r.commit, "zhon");
    typ(&mut e, "nihao");
    let r = e.reset(ResetMode::Discard);
    assert!(r.commit.is_empty());

    // Latched cand_vertical: horizontal open window stays vertical=0 and ignores PageDown after set_candidate_vertical(true).
    e.set_candidate_vertical(false).unwrap();
    let o = typ(&mut e, "shi");
    assert_eq!(o.vertical, 0);
    let snap = e.set_candidate_vertical(true).unwrap();
    assert_eq!(snap.vertical, 0, "open horizontal window keeps vertical=0");
    let pd = special(&mut e, KeyKind::PageDown);
    assert!(!pd.handled && pd.first == 0, "PageDown must not page an open horizontal window");
    special(&mut e, KeyKind::Esc);
    // Next open window picks up vertical=1 and accepts PageDown.
    let o2 = typ(&mut e, "shi");
    assert_eq!(o2.vertical, 1);
    let pd2 = special(&mut e, KeyKind::PageDown);
    assert!(pd2.handled && pd2.first as usize == PAGE_SIZE);
    special(&mut e, KeyKind::Esc);

    // Latched key_scheme: vertical Mac-opened window keeps Mac scheme through closing key `[` even after set_key_scheme(1).
    e.set_key_scheme(0).unwrap();
    e.set_candidate_vertical(true).unwrap();
    let _ = typ(&mut e, "nihao");
    e.set_key_scheme(1).unwrap();
    let closed = ch(&mut e, '[');
    assert!(closed.handled && closed.commit == "你好「", "closing key `[` must use opening Mac scheme: {:?}", closed.commit);
    // Next vertical composition opens under scheme 1 (`[` commits ASCII `[`).
    let _ = typ(&mut e, "nihao");
    let closed2 = ch(&mut e, '[');
    assert!(closed2.handled && closed2.commit == "你好[", "subsequent window uses scheme 1: {:?}", closed2.commit);
    e.set_candidate_vertical(false).unwrap();
}

#[test]
fn page_rejects_invalid_deltas_in_pinyin() {
    let mut e = engine();
    typ(&mut e, "shi");
    assert!(e.page(0).unwrap().is_none(), "delta 0 must return None (C ABI code 2)");
    assert!(e.page(2).unwrap().is_none(), "delta 2 must return None (C ABI code 2)");
    assert!(e.page(-2).unwrap().is_none(), "delta -2 must return None (C ABI code 2)");
}

#[test]
fn mid_composition_prediction_and_cap_do_not_panic() {
    let mut e = engine();
    let before = typ(&mut e, "womenmingtian");
    let o1 = e.set_prediction(true).unwrap();
    assert_eq!(o1.preedit, before.preedit);
    assert_eq!(o1.candidates, before.candidates);
    assert!(e.take_pred_job().is_none());
    let o2 = e.set_candidate_length_cap(true).unwrap();
    assert_eq!(o2.preedit, before.preedit);
    assert_eq!(o2.candidates, before.candidates);
    assert!(e.take_pred_job().is_none());
}

#[test]
fn mid_composition_rerank_profile_demote_refresh() {
    let mut e = engine();
    // A sentence whose n-gram margin is under tau in both profiles (我們明天 is a confident no-op: no job, docs/spec/semantic-rerank.md §6.1).
    let o0 = typ(&mut e, "wodengyixiazaiguoqu");
    let ngram_top = o0.candidates[0].clone();
    assert!(e.take_rerank_job().is_some());
    // Turning demote off mid-composition re-decodes and suppresses RerankJob.
    e.set_demote(false).unwrap();
    assert!(e.take_rerank_job().is_none(), "demote=false must suppress Pinyin RerankJob");
    // Turning demote back on mid-composition creates a fresh RerankJob.
    e.set_demote(true).unwrap();
    assert!(e.take_rerank_job().is_some(), "demote=true mid-composition must rebuild RerankJob");
    // Switching profile mid-composition refreshes candidates and creates a fresh RerankJob.
    e.set_profile(Profile::Formal).unwrap();
    assert!(e.take_rerank_job().is_some(), "set_profile mid-composition must rebuild RerankJob");
    // Turning rerank off mid-composition reverts to n-gram top-1 and drops RerankJob.
    e.set_profile(Profile::Chat).unwrap();
    let o_off = e.set_rerank(false).unwrap();
    assert_eq!(o_off.candidates[0], ngram_top);
    assert!(e.take_rerank_job().is_none());
    // Turning rerank back on mid-composition enqueues a fresh RerankJob.
    e.set_rerank(true).unwrap();
    assert!(e.take_rerank_job().is_some());
}

#[test]
fn left_context_and_paused_preserved_across_pinyin_keystrokes() {
    let mut e = engine();
    e.set_learning(true);
    e.set_today(Some(20_000));
    e.set_left_context("這個");
    assert_eq!(e.left_full_chars(), 2);
    ch(&mut e, 's');
    // Second keystroke during active composition must NOT clear left context (`composition_empty()` is false).
    ch(&mut e, 'h');
    assert_eq!(e.left_full_chars(), 2, "left context must persist across consecutive Pinyin keystrokes");
    // Turning learning off mid-composition pauses learning for this composition even if re-enabled before commit.
    e.set_learning(false);
    e.set_learning(true);
    let o = typ(&mut e, "iyan");
    let idx = o.candidates.iter().position(|c| c == "誓言").unwrap_or(1);
    e.pick(idx).unwrap().unwrap();
    assert!(e.learner().is_empty(), "paused mark set mid-composition must prevent learning on commit");
}

#[test]
fn cached_decode_matches_uncached_across_typing_and_backspace() {
    let mut e_cached = engine();
    let mut e_uncached = engine();
    let idx = e_uncached.pattern_index().unwrap();
    let front = core::pinyin::decode::Frontend::new(&idx, 16, false);
    let line = "zhegefanganxuyaozaitaolun";
    let mut typed = String::new();
    for c in line.chars() {
        typed.push(c);
        let o_cached = ch(&mut e_cached, c);
        let uncached = front.decode(&mut e_uncached, &typed);
        let top4_uncached: Vec<String> = uncached.into_iter().map(|d| d.text).filter(|t| !t.is_empty()).take(4).collect();
        let top4_cached: Vec<String> = o_cached.candidates.iter().take(top4_uncached.len()).cloned().collect();
        assert_eq!(top4_cached, top4_uncached, "cached vs uncached mismatch at {typed}");
    }
    // Backspace steps must also match uncached decode of the shorter prefix.
    for _ in 0..6 {
        typed.pop();
        let o_cached = special(&mut e_cached, KeyKind::Backspace);
        let uncached = front.decode(&mut e_uncached, &typed);
        let top4_uncached: Vec<String> = uncached.into_iter().map(|d| d.text).filter(|t| !t.is_empty()).take(4).collect();
        let top4_cached: Vec<String> = o_cached.candidates.iter().take(top4_uncached.len()).cloned().collect();
        assert_eq!(top4_cached, top4_uncached, "backspace cached vs uncached mismatch at {typed}");
    }
}

/// Optional accuracy harness reading `<bucket>\t<pinyin>\t<expected>` from `SHANJIE_PINYIN_EVAL_TSV`.
#[test]
#[ignore]
fn eval_tsv() {
    let Ok(path) = std::env::var("SHANJIE_PINYIN_EVAL_TSV") else { return };
    let mut e = engine();
    let text = std::fs::read_to_string(&path).expect("read SHANJIE_PINYIN_EVAL_TSV");
    let (mut total, mut top1, mut top4) = (0usize, 0usize, 0usize);
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let mut parts = line.split('\t');
        let _bucket = parts.next().unwrap();
        let py = parts.next().unwrap();
        let want = parts.next().unwrap();
        let o = typ(&mut e, py);
        total += 1;
        if o.candidates.first().map(String::as_str) == Some(want) {
            top1 += 1;
        }
        if o.candidates.iter().take(4).any(|c| c == want) {
            top4 += 1;
        }
        special(&mut e, KeyKind::Esc);
    }
    println!("eval_tsv: top1={top1}/{total}, top4={top4}/{total}");
}

/// Per-key pure n-gram timing while typing 29 sample sentences letter by letter (each line then Esc). Measurement only:
/// `cargo test --release -p core --test pinyin_compose timing_per_key -- --ignored --nocapture`.
#[test]
#[ignore]
fn timing_per_key() {
    let mut e = engine();
    const SAMPLES: &[&str] = &[
        "nihao",
        "xiexie",
        "womenmingtianjian",
        "jintiantianqihenhao",
        "zhegewentimingtianzaixiu",
        "woxianghuijiashuijiao",
        "nichifanlema",
        "qingwenhuochezhanzainali",
        "zheshiwodiyicilaitaiwan",
        "xi'anshiyigegucheng",
        "womenxiawusandiankaihui",
        "zhegefanganxuyaozaitaolun",
        "diannaohuaile",
        "woyaomaiyibeikafei",
        "tamenzhengzaikaihui",
        "qingbangwokanyixia",
        "zhejianshiqingbijiaofuza",
        "wojuedezhegezhuyibucuo",
        "xiayutianjidedaisan",
        "dajiaxinkule",
        "zhoumoyaobuyaoyiqiqukandianying",
        "zhegeruantidegongnenghenqiangda",
        "wodeshoujimeidianle",
        "qingzaiwanshangshidianqianhuifu",
        "zhejiacantingdeniuroumianhenhaochi",
        "mingtianshizhouwu",
        "xuexiaodetushuguanhenda",
        "wozaigongsishangban",
        "xiwangnimenyiqieshunli",
    ];
    let mut ms: Vec<f64> = Vec::new();
    for py in SAMPLES {
        for c in py.chars() {
            let t = std::time::Instant::now();
            ch(&mut e, c);
            ms.push(t.elapsed().as_secs_f64() * 1000.0);
        }
        special(&mut e, KeyKind::Esc);
    }
    let first = ms[0];
    let mut steady = ms[1..].to_vec();
    ms.sort_by(|a, b| a.partial_cmp(b).unwrap());
    steady.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let avg = ms.iter().sum::<f64>() / ms.len() as f64;
    let p95 = ms[ms.len() * 95 / 100];
    let savg = steady.iter().sum::<f64>() / steady.len() as f64;
    let sp95 = steady[steady.len() * 95 / 100];
    println!(
        "pinyin keys {}: avg {avg:.2} ms, p95 {p95:.2} ms, max {:.2} ms (key#1 {first:.2} ms; steady: avg {savg:.2} ms, p95 {sp95:.2} ms, max {:.2} ms)",
        ms.len(),
        ms[ms.len() - 1],
        steady[steady.len() - 1]
    );
}

/// Apples-to-apples per-key pure n-gram timing for `Layout::Flypy` on the exact same 29 sentences (converted to canonical 2-key Flypy).
/// Measurement only: `cargo test --release -p core --test pinyin_compose timing_per_key_flypy -- --ignored --nocapture`.
#[test]
#[ignore]
fn timing_per_key_flypy() {
    let s = shared();
    let packs = root().join("data/packs");
    let mut e = Engine::new_shared(s, Layout::Flypy, Some((&packs, DEFAULT_PACKS))).expect("new_shared flypy");
    e.set_demote(true).unwrap();
    e.set_profile(Profile::Chat).unwrap();
    e.set_rerank(true).unwrap();
    e.set_rerank_level(RerankLevel::Standard).unwrap();

    // Reverse map toneless Bopomofo body -> canonical 2-key Microsoft Double Pinyin pair.
    let scheme = core::flypy::ShuangpinScheme::builtin_microsoft();
    let mut bopo_to_flypy: std::collections::HashMap<&'static str, (char, char)> = std::collections::HashMap::new();
    for ((a, b), bodies) in scheme.iter_pairs() {
        for &body in bodies {
            bopo_to_flypy.entry(body).or_insert((a, b));
        }
    }
    let is_syl = |p: &str| core::pinyin::zhuyin::to_zhuyin(p).is_some_and(|z| bopo_to_flypy.contains_key(z.as_str()));

    const SAMPLES: &[&str] = &[
        "nihao",
        "xiexie",
        "womenmingtianjian",
        "jintiantianqihenhao",
        "zhegewentimingtianzaixiu",
        "woxianghuijiashuijiao",
        "nichifanlema",
        "qingwenhuochezhanzainali",
        "zheshiwodiyicilaitaiwan",
        "xi'anshiyigegucheng",
        "womenxiawusandiankaihui",
        "zhegefanganxuyaozaitaolun",
        "diannaohuaile",
        "woyaomaiyibeikafei",
        "tamenzhengzaikaihui",
        "qingbangwokanyixia",
        "zhejianshiqingbijiaofuza",
        "wojuedezhegezhuyibucuo",
        "xiayutianjidedaisan",
        "dajiaxinkule",
        "zhoumoyaobuyaoyiqiqukandianying",
        "zhegeruantidegongnenghenqiangda",
        "wodeshoujimeidianle",
        "qingzaiwanshangshidianqianhuifu",
        "zhejiacantingdeniuroumianhenhaochi",
        "mingtianshizhouwu",
        "xuexiaodetushuguanhenda",
        "wozaigongsishangban",
        "xiwangnimenyiqieshunli",
    ];
    let flypy_lines: Vec<String> = SAMPLES
        .iter()
        .map(|py| {
            let segs = core::pinyin::segment::segmentations(py, &is_syl, 1);
            let seg = segs.first().unwrap_or_else(|| panic!("segment {py}"));
            let mut out = String::new();
            for piece in seg {
                let z = core::pinyin::zhuyin::to_zhuyin(piece).unwrap();
                let (a, b) = bopo_to_flypy[z.as_str()];
                out.push(a);
                out.push(b);
            }
            out
        })
        .collect();

    let mut ms: Vec<f64> = Vec::new();
    for line in &flypy_lines {
        for c in line.chars() {
            let t = std::time::Instant::now();
            ch(&mut e, c);
            ms.push(t.elapsed().as_secs_f64() * 1000.0);
        }
        special(&mut e, KeyKind::Esc);
    }
    let first = ms[0];
    let mut steady = ms[1..].to_vec();
    ms.sort_by(|a, b| a.partial_cmp(b).unwrap());
    steady.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let avg = ms.iter().sum::<f64>() / ms.len() as f64;
    let p95 = ms[ms.len() * 95 / 100];
    let savg = steady.iter().sum::<f64>() / steady.len() as f64;
    let sp95 = steady[steady.len() * 95 / 100];
    println!(
        "flypy  keys {}: avg {avg:.2} ms, p95 {p95:.2} ms, max {:.2} ms (key#1 {first:.2} ms; steady: avg {savg:.2} ms, p95 {sp95:.2} ms, max {:.2} ms)",
        ms.len(),
        ms[ms.len() - 1],
        steady[steady.len() - 1]
    );
}

/// docs/spec/keys-and-composition.md §6.1: `set_candidate_forward` is a zhuyin-composition option; pinyin mode keeps its own candidate row
/// (docs/spec/pinyin.md), as it does under key scheme 1's rule 15d. Output by output, on equals off.
#[test]
fn candidate_forward_does_not_change_pinyin_mode() {
    for (i, keys) in [
        &[KeyKind::Space][..],
        &[KeyKind::Down, KeyKind::Down, KeyKind::Space],
        &[KeyKind::Left, KeyKind::Left, KeyKind::Down, KeyKind::Space],
        &[KeyKind::Left, KeyKind::Space, KeyKind::Enter],
    ]
    .into_iter()
    .enumerate()
    {
        let mut off = engine();
        let mut on = engine();
        on.set_candidate_forward(true).unwrap();
        for c in "nihaoshijie".chars() {
            assert!(ch(&mut off, c) == ch(&mut on, c), "typing {c}");
        }
        for &kind in keys {
            assert!(off.key(Key::new(kind)).unwrap() == on.key(Key::new(kind)).unwrap(), "sequence {i}");
        }
    }
}

/// docs/spec/keys-and-composition.md §4.1.1: under key scheme 0, `set_ctrl_punct` gives pinyin mode rule 1m's 11 keys as key scheme 1 does (the same code
/// in `pinyin_empty_key` and `pinyin_composing_key`): on an empty composition the mark is sent, while composing the best sentence is sent with the mark after it.
#[test]
fn ctrl_punct_does_in_pinyin_mode_what_key_scheme_1_does() {
    let marks = [
        (',', MOD_CONTROL, '，'),
        ('.', MOD_CONTROL, '。'),
        (';', MOD_CONTROL, '；'),
        ('\'', MOD_CONTROL, '、'),
        ('[', MOD_CONTROL, '【'),
        (']', MOD_CONTROL, '】'),
        ('1', MOD_CONTROL | MOD_SHIFT, '！'),
        ('/', MOD_CONTROL | MOD_SHIFT, '？'),
        (';', MOD_CONTROL | MOD_SHIFT, '：'),
        ('[', MOD_CONTROL | MOD_SHIFT, '｛'),
        (']', MOD_CONTROL | MOD_SHIFT, '｝'),
    ];
    for (sym, m, mark) in marks {
        for typed in ["", "nihao"] {
            let mut ms = engine();
            ms.set_key_scheme(1).unwrap();
            let mut on = engine();
            on.set_ctrl_punct(true).unwrap();
            let mut off = engine();
            for c in typed.chars() {
                ch(&mut ms, c);
                ch(&mut on, c);
                ch(&mut off, c);
            }
            let want = ms.key(Key::ch(sym, m)).unwrap();
            let got = on.key(Key::ch(sym, m)).unwrap();
            assert!(got.handled == want.handled && got.commit == want.commit && got.preedit == want.preedit, "{sym} mod {m} after {typed:?}");
            assert!(got.handled && got.commit.ends_with(mark) && got.preedit.is_empty(), "{sym} mod {m} after {typed:?}");
            assert!(typed.is_empty() == (got.commit == mark.to_string()), "{sym} mod {m} after {typed:?}: the sentence goes first");
            assert!(!off.key(Key::ch(sym, m)).unwrap().handled, "{sym} mod {m} after {typed:?}: off, the key passes on");
        }
    }
}

#[test]
fn punct_layout_3_keys_separator_half_punct_and_schemes_in_pinyin() {
    const SHIFT_KEYS: [(char, &str); 21] = [
        ('`', "～"), ('1', "！"), ('2', "＠"), ('3', "＃"), ('4', "＄"), ('5', "％"), ('6', "\u{2026}\u{2026}"),
        ('7', "＆"), ('8', "＊"), ('9', "（"), ('0', "）"), ('-', "\u{2014}\u{2014}"), ('=', "＋"), ('[', "『"),
        (']', "』"), ('\\', "｜"), (';', "："), ('\'', "\u{FF02}"), (',', "《"), ('.', "》"), ('/', "？"),
    ];
    const PLAIN_KEYS: [(char, &str); 8] = [
        (',', "，"), ('.', "。"), (';', "；"), ('/', "／"),
        ('[', "「"), (']', "」"), ('\\', "、"), ('\'', "、"),
    ];

    for scheme in [0u32, 2] {
        for (c, want) in SHIFT_KEYS {
            let mut e = engine();
            e.set_key_scheme(scheme).unwrap();
            e.set_punct_layout(3).unwrap();
            let o = e.key(Key::ch(c, MOD_SHIFT)).unwrap();
            assert!(o.handled && o.commit == want && o.preedit.is_empty(), "scheme {scheme} empty Shift+{c}");

            let best = typ(&mut e, "nihao").candidates[0].clone();
            let o = e.key(Key::ch(c, MOD_SHIFT)).unwrap();
            assert!(o.handled && o.commit == format!("{best}{want}") && o.preedit.is_empty(), "scheme {scheme} comp Shift+{c}");
        }
        for (c, want) in PLAIN_KEYS {
            let mut e = engine();
            e.set_key_scheme(scheme).unwrap();
            e.set_punct_layout(3).unwrap();
            let o = ch(&mut e, c);
            assert!(o.handled && o.commit == want && o.preedit.is_empty(), "scheme {scheme} empty {c}");

            if c != '\'' {
                let best = typ(&mut e, "nihao").candidates[0].clone();
                let o = ch(&mut e, c);
                if matches!(c, '[' | ']') {
                    let want_cols = if c == ']' { PAGE_SIZE as u32 } else { 0 };
                    assert!(
                        o.handled && o.commit.is_empty() && o.preedit == "nihao" && o.columns == want_cols,
                        "scheme {scheme} horizontal comp {c}: handled={} commit={:?} cols={}", o.handled, o.commit, o.columns
                    );
                    let _ = special(&mut e, KeyKind::Esc);
                    let _ = special(&mut e, KeyKind::Esc);
                    e.set_candidate_vertical(true).unwrap();
                    let best_v = typ(&mut e, "nihao").candidates[0].clone();
                    let ov = ch(&mut e, c);
                    assert!(ov.handled && ov.commit == format!("{best_v}{want}") && ov.preedit.is_empty(), "scheme {scheme} vertical comp {c}");
                    e.set_candidate_vertical(false).unwrap();
                } else {
                    assert!(o.handled && o.commit == format!("{best}{want}") && o.preedit.is_empty(), "scheme {scheme} comp {c}");
                }
            }
        }
        // Plain '`' opens the punctuation leader when half_punct bit 21 is off, then '`' + '`' commits '·'.
        let mut e = engine();
        e.set_key_scheme(scheme).unwrap();
        e.set_punct_layout(3).unwrap();
        let lead = ch(&mut e, '`');
        assert!(lead.handled && lead.commit.is_empty() && lead.preedit == "`");
        let o = ch(&mut e, '`');
        assert!(o.handled && o.commit == "·" && o.preedit.is_empty(), "scheme {scheme} empty ` + `");

        let best = typ(&mut e, "nihao").candidates[0].clone();
        let lead = ch(&mut e, '`');
        assert!(lead.handled && lead.commit.is_empty() && lead.preedit == "nihao`");
        let o = ch(&mut e, '`');
        assert!(o.handled && o.commit == format!("{best}·") && o.preedit.is_empty(), "scheme {scheme} comp ` + `");
        // Plain '-' / '=' pass through on empty and page candidates while composing; Ctrl+\ gives 、.
        let mut e = engine();
        e.set_key_scheme(scheme).unwrap();
        e.set_punct_layout(3).unwrap();
        assert!(!ch(&mut e, '-').handled);
        assert!(!ch(&mut e, '=').handled);
        assert_eq!(e.key(Key::ch('\\', MOD_CONTROL)).unwrap().commit, "、");
        let o = typ(&mut e, "shi");
        assert!(o.total as usize > PAGE_SIZE, "scheme {scheme} total={}", o.total);
        let paged = ch(&mut e, '=');
        assert!(paged.handled && paged.commit.is_empty() && paged.first as usize == PAGE_SIZE && paged.selected == Some(0), "scheme {scheme} '='");
        let back = ch(&mut e, '-');
        assert!(back.handled && back.commit.is_empty() && back.first == 0 && back.selected == Some(0), "scheme {scheme} '-'");
        let _ = special(&mut e, KeyKind::Esc);
    }

    // `'` remains syllable separator while composing in Pinyin even with punct_layout = 3 and half_punct bit 26.
    for mask in [0u32, HALF_PUNCT_ALL_MASK] {
        let mut e = engine();
        e.set_punct_layout(3).unwrap();
        e.set_half_punct(mask).unwrap();
        let o = typ(&mut e, "xi'an");
        assert!(o.handled && o.commit.is_empty() && o.preedit == "xi'an", "mask {mask:#x}");
        let sp = special(&mut e, KeyKind::Space);
        assert_eq!(sp.commit, "西安", "mask {mask:#x}");
        let empty_apos = ch(&mut e, '\'');
        assert_eq!(empty_apos.commit, if mask == 0 { "、" } else { "'" });
    }

    // key_scheme == 1 keeps MS behavior even when punct_layout == 3 is stored.
    let mut ms = engine();
    ms.set_key_scheme(1).unwrap();
    ms.set_punct_layout(3).unwrap();
    assert!(!ms.key(Key::ch(',', MOD_SHIFT)).unwrap().handled);
    assert!(!ms.key(Key::ch('6', MOD_SHIFT)).unwrap().handled);
    let best = typ(&mut ms, "nihao").candidates[0].clone();
    assert_eq!(ms.key(Key::ch('6', MOD_SHIFT)).unwrap().commit, format!("{best}^"));

    // half_punct_mask overrides layout 3 with single ASCII chars (and bit 22 `=` stays inactive; Rule 1o stays full-width).
    let mut hp = engine();
    hp.set_punct_layout(3).unwrap();
    hp.set_half_punct(HALF_PUNCT_DEFAULT_MASK).unwrap();
    assert_eq!(hp.key(Key::ch('6', MOD_SHIFT)).unwrap().commit, "^");
    assert_eq!(hp.key(Key::ch('-', MOD_SHIFT)).unwrap().commit, "_");
    assert_eq!(hp.key(Key::ch(',', MOD_SHIFT)).unwrap().commit, "《");
    assert_eq!(hp.key(Key::ch('.', MOD_SHIFT)).unwrap().commit, "》");
    assert_eq!(hp.key(Key::ch('\'', MOD_SHIFT)).unwrap().commit, "\u{FF02}");
    assert_eq!(hp.key(Key::ch('6', MOD_OPTION | MOD_SHIFT)).unwrap().commit, "＾");
    assert!(!ch(&mut hp, '=').handled);
}

#[test]
fn pinyin_backtick_leader_and_punctuation_candidates_all_schemes() {
    // 1. Key scheme 1 backtick leader on empty, full composing, and partial picked + letters states.
    let mut e = engine();
    e.set_key_scheme(1).unwrap();
    let lead = ch(&mut e, '`');
    assert!(lead.handled && lead.commit.is_empty() && lead.preedit == "`" && lead.candidates.is_empty());
    assert_eq!((lead.active_span_utf16_start, lead.active_span_utf16_len), (0, 1));
    assert_eq!(ch(&mut e, '1').commit, "１");

    // Empty + Esc / Backspace restores empty.
    for cancel in [KeyKind::Esc, KeyKind::Backspace] {
        let _ = ch(&mut e, '`');
        let out = special(&mut e, cancel);
        assert!(out.handled && out.preedit.is_empty() && out.commit.is_empty() && out.candidates.is_empty());
    }

    // Partial picked + letters: Cancel preserves picked, letters, candidates, and selection.
    let o_wm = typ(&mut e, "womenmingtian");
    let wm_idx = o_wm.candidates.iter().position(|c| c == "我們").expect("我們 among candidates");
    let picked = e.pick(wm_idx).unwrap().unwrap();
    assert_eq!(picked.preedit, "我們mingtian");
    let moved = special(&mut e, KeyKind::Right);
    assert!(moved.selected == Some(1) && !moved.candidates.is_empty());
    let lead = ch(&mut e, '`');
    let base_u16 = moved.preedit.encode_utf16().count() as u32;
    assert_eq!(lead.preedit, format!("{}`", moved.preedit));
    assert_eq!((lead.active_span_utf16_start, lead.active_span_utf16_len), (base_u16, 1));
    assert!(lead.candidates.is_empty());
    let back = special(&mut e, KeyKind::Backspace);
    assert_eq!(back.preedit, moved.preedit);
    assert_eq!(back.candidates, moved.candidates);
    assert_eq!(back.selected, moved.selected);
    let _ = special(&mut e, KeyKind::Esc);

    // Full composing: Enter/Shift+Enter commits "{best}`", ` + 1 commits "{best}１", ` + [ opens MS_DEFAULT_PUNCT and picks "【".
    for m in [0u32, MOD_SHIFT] {
        let best = typ(&mut e, "nihao").candidates[0].clone();
        let _ = ch(&mut e, '`');
        let o = e.key(Key { modifiers: m, ..Key::new(KeyKind::Enter) }).unwrap();
        assert!(o.handled && o.commit == format!("{best}`") && o.preedit.is_empty());
    }
    let best = typ(&mut e, "nihao").candidates[0].clone();
    let _ = ch(&mut e, '`');
    assert_eq!(ch(&mut e, '1').commit, format!("{best}１"));

    let best = typ(&mut e, "nihao").candidates[0].clone();
    let _ = ch(&mut e, '`');
    let win = ch(&mut e, '[');
    assert_eq!(win.preedit, "nihao［");
    assert_eq!(win.candidates[0], "［");
    assert_eq!(win.candidates[3], "【");
    assert_eq!(ch(&mut e, '4').commit, format!("{best}【"));

    // Rule 1m, Rule 1o, Rule 1, set_ascii(true), set_key_scheme, and ResetMode in Pinyin.
    let best = typ(&mut e, "nihao").candidates[0].clone();
    let _ = ch(&mut e, '`');
    assert!(e.key(Key::ch('1', MOD_OPTION)).unwrap().handled);
    assert!(!e.key(Key::ch('a', MOD_CAPSLOCK)).unwrap().handled);
    assert_eq!(e.key(Key::ch(',', MOD_CONTROL)).unwrap().commit, format!("{best}，"));

    let _ = ch(&mut e, '`');
    assert!(e.set_ascii(true).unwrap().preedit.is_empty());
    e.set_ascii(false).unwrap();
    let _ = typ(&mut e, "nihao");
    let _ = ch(&mut e, '`');
    assert_eq!(e.set_ascii(true).unwrap().preedit, "nihao");
    let passthrough_x = ch(&mut e, 'x');
    assert!(!passthrough_x.handled && passthrough_x.commit == "nihao" && passthrough_x.preedit.is_empty());
    e.set_ascii(false).unwrap();

    let _ = typ(&mut e, "nihao");
    let _ = ch(&mut e, '`');
    e.set_key_scheme(0).unwrap();
    assert!(special(&mut e, KeyKind::Esc).preedit.is_empty(), "scheme switch dropped Leader so Esc cleared nihao");

    e.set_key_scheme(1).unwrap();
    let _ = typ(&mut e, "nihao");
    let _ = ch(&mut e, '`');
    assert_eq!(e.reset(ResetMode::Commit).commit, "nihao`");
    let _ = typ(&mut e, "nihao");
    let _ = ch(&mut e, '`');
    let _ = ch(&mut e, '[');
    assert_eq!(e.reset(ResetMode::Commit).commit, "nihao［");
    let _ = typ(&mut e, "ni");
    let finished_ni = e.reset(ResetMode::CommitFinished).commit;
    assert_eq!(finished_ni, "ni");
    let _ = typ(&mut e, "nihao");
    let _ = ch(&mut e, '`');
    assert_eq!(e.reset(ResetMode::CommitFinished).commit, "nihao");
    let _ = typ(&mut e, "nihao");
    let _ = ch(&mut e, '`');
    let _ = ch(&mut e, '[');
    assert!(e.reset(ResetMode::Discard).commit.is_empty());

    // 2. Pending RerankJob must not overwrite open PunctPopup.
    let mut re = engine();
    re.set_key_scheme(1).unwrap();
    let _ = typ(&mut re, "womenmingtianqugongyuan");
    let job = re.take_rerank_job().expect("pending Pinyin rerank job");
    let _ = ch(&mut re, '`');
    let _ = ch(&mut re, '[');
    let res = job.run();
    assert!(re.apply_rerank(res).unwrap().is_none());
    let _ = re.reset(ResetMode::Discard);

    // 3. Key scheme 0 DEFAULT_PUNCT, Ctrl+\, custom set_punctuation (……, ——, 《》, 【】 and >9 items) + nav/page/pick.
    let mut mac = engine();
    mac.set_key_scheme(0).unwrap();
    let _ = ch(&mut mac, '`');
    assert_eq!(ch(&mut mac, '[').candidates, ["「", "『", "《", "〔", "｛", "〈", "【", "〖"]);
    let _ = special(&mut mac, KeyKind::Esc);
    let _ = ch(&mut mac, '`');
    let cbs_leader = mac.key(Key::ch('\\', MOD_CONTROL)).unwrap();
    assert!(cbs_leader.handled && cbs_leader.commit == "、" && cbs_leader.preedit.is_empty());
    let _ = ch(&mut mac, '`');
    let _ = ch(&mut mac, ',');
    let cbs_win = mac.key(Key::ch('\\', MOD_CONTROL)).unwrap();
    assert!(cbs_win.handled && cbs_win.commit == "、" && cbs_win.preedit.is_empty());
    let _ = ch(&mut mac, '`');
    assert_eq!(ch(&mut mac, '\\').candidates, ["、", "＼", "／"]);
    let _ = special(&mut mac, KeyKind::Esc);

    let custom = "，\t、\t《\t︿\t︽\t¹\t²\t³\t⁴\t⁵\t⁶\t⁷\n\
                  。\t．\t……\t⋯⋯\n\
                  、\t——\t—\n\
                  「\t『\t【\t】\t《\t》\n";
    assert!(mac.set_punctuation(custom));
    mac.set_candidate_vertical(true).unwrap();
    let best = typ(&mut mac, "nihao").candidates[0].clone();
    let _ = ch(&mut mac, '`');
    let dot = ch(&mut mac, '.');
    assert!(dot.candidates.contains(&"\u{2026}\u{2026}".to_string()));
    let _ = special(&mut mac, KeyKind::Down);
    let _ = special(&mut mac, KeyKind::Esc);
    let _ = ch(&mut mac, '`');
    let w = ch(&mut mac, ',');
    assert_eq!(w.total as usize, 12);
    assert_eq!(special(&mut mac, KeyKind::PageDown).first, 3);
    assert_eq!(special(&mut mac, KeyKind::PageUp).first, 0);
    assert_eq!(ch(&mut mac, '=').first, 3);
    assert_eq!(ch(&mut mac, '-').first, 0);
    assert_eq!(mac.page(1).unwrap().unwrap().first, 3);
    assert_eq!(mac.pick(0).unwrap().unwrap().commit, format!("{best}︿"));

    // 4. half_punct bit 21 + half_punct_full under punct_layout = 3, and scheme 2 CHEWING_DOWN_ROWS.
    mac.set_half_punct(1 << 21).unwrap();
    assert_eq!(ch(&mut mac, '`').commit, "`");
    mac.set_half_punct(HALF_PUNCT_ALL_MASK & !(1 << 21)).unwrap();
    mac.set_punct_layout(3).unwrap();
    let _ = ch(&mut mac, '`');
    assert_eq!(mac.key(Key::ch('6', MOD_SHIFT)).unwrap().candidates, ["^", "\u{2026}\u{2026}", "＾"]);
    let _ = special(&mut mac, KeyKind::Esc);
    let _ = ch(&mut mac, '`');
    assert_eq!(mac.key(Key::ch('-', MOD_SHIFT)).unwrap().candidates, ["_", "\u{2014}\u{2014}", "＿"]);
    let _ = special(&mut mac, KeyKind::Esc);

    let mut s2 = engine();
    s2.set_key_scheme(2).unwrap();
    s2.set_punct_layout(2).unwrap();
    let _ = ch(&mut s2, '`');
    assert_eq!(ch(&mut s2, '[').candidates, ["「", "『", "《", "〈", "【", "〔"]);
    let _ = special(&mut s2, KeyKind::Esc);
}

#[test]
fn horizontal_5x9_grid_expand_collapse_navigation_pick_and_page() {
    let grid_page = GRID_ROWS * PAGE_SIZE;

    // 1. Expand via `]` and `↓`; collapse via `[`, `↑` on row 0, and `Esc` (then 2nd `Esc` clears).
    let mut e = engine();
    e.set_candidate_vertical(false).unwrap();
    let grid_input = ["shijian", "shishi", "woshi", "zhongguo", "womenmingtian", "nihaoma", "shi"]
        .into_iter()
        .find(|s| {
            let o = typ(&mut e, s);
            let ok = o.total as usize > grid_page;
            special(&mut e, KeyKind::Esc);
            ok
        })
        .expect("need a pinyin input with >45 candidates");
    let o = typ(&mut e, grid_input);
    let total = o.total as usize;
    assert!(total > grid_page, "expected >{grid_page} candidates for `{grid_input}`, got {total}");
    assert_eq!(o.columns, 0);
    assert_eq!(o.candidates.len(), PAGE_SIZE);
    assert_eq!(o.first, 0);
    assert_eq!(o.selected, Some(0));

    // Collapsed `[` is eaten without committing punctuation or opening grid.
    let lb = ch(&mut e, '[');
    assert!(lb.handled && lb.commit.is_empty() && lb.preedit == grid_input && lb.columns == 0 && lb.first == 0 && lb.selected == Some(0));

    // `]` expands into 5x9 grid (45 items on page 0).
    let exp = ch(&mut e, ']');
    assert!(exp.handled && exp.commit.is_empty() && exp.preedit == grid_input);
    assert_eq!(exp.columns, PAGE_SIZE as u32);
    assert_eq!(exp.first, 0);
    assert_eq!(exp.selected, Some(0));
    assert_eq!(exp.candidates.len(), grid_page);

    // Move right to index 2, collapse with `[`, verify sel stays at 2.
    let _ = special(&mut e, KeyKind::Right);
    let r2 = special(&mut e, KeyKind::Right);
    assert_eq!(r2.selected, Some(2));
    let col = ch(&mut e, '[');
    assert!(col.handled && col.commit.is_empty() && col.columns == 0 && col.first == 0 && col.selected == Some(2));

    // `↓` expands keeping sel at 2 and cand_top = 0.
    let exp2 = special(&mut e, KeyKind::Down);
    assert!(exp2.handled && exp2.columns == PAGE_SIZE as u32 && exp2.first == 0 && exp2.selected == Some(2));

    // `↑` on row 0 collapses keeping sel at 2.
    let col2 = special(&mut e, KeyKind::Up);
    assert!(col2.handled && col2.columns == 0 && col2.first == 0 && col2.selected == Some(2));

    // Expand again, first `Esc` collapses keeping composition & sel; second `Esc` clears composition.
    let exp3 = ch(&mut e, ']');
    assert_eq!(exp3.columns, PAGE_SIZE as u32);
    let esc1 = special(&mut e, KeyKind::Esc);
    assert!(esc1.handled && esc1.commit.is_empty() && esc1.preedit == grid_input && esc1.columns == 0 && esc1.selected == Some(2));
    let esc2 = special(&mut e, KeyKind::Esc);
    assert!(esc2.handled && esc2.commit.is_empty() && esc2.preedit.is_empty() && esc2.candidates.is_empty());

    // 2. Repeated `]`, `page(+1/-1)`, `-`/`=` across 2 grid pages (first = 0 <-> 45), staying expanded at end.
    let o = typ(&mut e, grid_input);
    let total = o.total as usize;
    let e0 = ch(&mut e, ']');
    assert_eq!((e0.columns, e0.first, e0.selected), (PAGE_SIZE as u32, 0, Some(0)));
    let p2 = ch(&mut e, ']');
    assert_eq!(p2.columns, PAGE_SIZE as u32);
    assert_eq!(p2.first as usize, grid_page);
    assert_eq!(p2.selected, Some(0));
    assert_eq!(p2.candidates.len(), total - grid_page);
    // Repeated `]` at end stays expanded and unchanged.
    let p2_again = ch(&mut e, ']');
    assert_eq!((p2_again.columns, p2_again.first, p2_again.selected), (PAGE_SIZE as u32, grid_page as u32, Some(0)));

    // `-` and `=` move between grid pages.
    let back = ch(&mut e, '-');
    assert_eq!((back.columns, back.first, back.selected), (PAGE_SIZE as u32, 0, Some(0)));
    let fwd = ch(&mut e, '=');
    assert_eq!((fwd.columns, fwd.first, fwd.selected), (PAGE_SIZE as u32, grid_page as u32, Some(0)));
    let fwd_noop = ch(&mut e, '=');
    assert_eq!((fwd_noop.columns, fwd_noop.first, fwd_noop.selected), (PAGE_SIZE as u32, grid_page as u32, Some(0)));

    // Engine::page(-1/+1) moves between grid pages.
    let pg_back = e.page(-1).unwrap().unwrap();
    assert!(pg_back.handled && pg_back.columns == PAGE_SIZE as u32 && pg_back.first == 0 && pg_back.selected == Some(0));
    let pg_fwd = e.page(1).unwrap().unwrap();
    assert!(pg_fwd.handled && pg_fwd.columns == PAGE_SIZE as u32 && pg_fwd.first as usize == grid_page && pg_fwd.selected == Some(0));

    // Short last row out-of-bounds digit is eaten without committing.
    if total - grid_page < PAGE_SIZE {
        let oob_d = ch(&mut e, '9');
        assert!(oob_d.handled && oob_d.commit.is_empty() && oob_d.columns == PAGE_SIZE as u32 && oob_d.first as usize == grid_page);
    }

    // 3. Arrow navigation across rows, scrolling cand_top without underflow, strict clamping on short last row & staying on last_row.
    let _ = e.page(-1).unwrap();
    for _ in 0..8 {
        let _ = special(&mut e, KeyKind::Right);
    }
    let d1 = special(&mut e, KeyKind::Down); // row 1 col 8 -> sel 17
    assert_eq!((d1.first, d1.selected), (0, Some(PAGE_SIZE + 8)));
    let u1 = special(&mut e, KeyKind::Up); // row 0 col 8 -> sel 8
    assert_eq!((u1.first, u1.selected), (0, Some(8)));
    let _ = special(&mut e, KeyKind::Left);
    let _ = special(&mut e, KeyKind::Right);
    // Step down to row 4 (index 4*9 + 8 = 44), then row 5 (short row: col 8 strictly exceeds last item, clamping to total - 1).
    let mut cur = special(&mut e, KeyKind::Down); // row 1
    for _ in 0..3 {
        cur = special(&mut e, KeyKind::Down);
    }
    assert_eq!((cur.first, cur.selected), (0, Some(4 * PAGE_SIZE + 8)));
    assert!(5 * PAGE_SIZE + 8 >= total, "col 8 must strictly exercise .min(len - 1) clamp on short last row");
    let cur = special(&mut e, KeyKind::Down); // row 5: scrolls cand_top to 1 (first = 9), strictly clamps 53 -> total - 1
    let expected_first = PAGE_SIZE as u32;
    assert_eq!(cur.first, expected_first);
    let want_sel = (total - 1) - expected_first as usize;
    assert_eq!(cur.selected, Some(want_sel));
    // Down on last_row stays put.
    let stay = special(&mut e, KeyKind::Down);
    assert_eq!((stay.first, stay.selected), (expected_first, Some(want_sel)));
    // Left/Right at boundary keep invariant first <= sel < first + vis_len.
    let right_end = special(&mut e, KeyKind::Right);
    assert_eq!((right_end.first, right_end.selected), (expected_first, Some(want_sel)));
    let left_one = special(&mut e, KeyKind::Left);
    assert_eq!((left_one.first, left_one.selected), (expected_first, Some(want_sel - 1)));
    // Move Up from row 5 to row 0: scrolls cand_top back to 0 without underflow.
    let mut back_up = left_one;
    for _ in 0..5 {
        back_up = special(&mut e, KeyKind::Up);
        let sel = back_up.selected.unwrap();
        assert!(sel < back_up.candidates.len(), "sel {sel} out of window len={} first={}", back_up.candidates.len(), back_up.first);
    }
    assert_eq!((back_up.columns, back_up.first), (PAGE_SIZE as u32, 0));

    // Expanded `Tab` is eaten without state change; `PageDown`/`PageUp` pass through in horizontal mode.
    let before_tab = back_up;
    let tab = special(&mut e, KeyKind::Tab);
    assert!(tab.handled && tab.commit.is_empty() && tab.columns == PAGE_SIZE as u32 && tab.first == before_tab.first && tab.selected == before_tab.selected);
    assert!(!special(&mut e, KeyKind::PageDown).handled);
    assert!(!special(&mut e, KeyKind::PageUp).handled);

    // 4. `1`-`9` and Keypad `1`-`9` pick on highlighted row `row * 9 + d`.
    let want_row1_col1 = before_tab.candidates[PAGE_SIZE + 1].clone();
    let _ = special(&mut e, KeyKind::Down); // row 1
    let row1_char = ch(&mut e, '2');
    assert!(
        row1_char.commit == want_row1_col1 || (row1_char.commit.is_empty() && row1_char.preedit.starts_with(&want_row1_col1)),
        "row1 char picked {want_row1_col1}: commit={:?} preedit={:?}", row1_char.commit, row1_char.preedit
    );
    assert_eq!(row1_char.columns, 0);
    if !row1_char.preedit.is_empty() {
        let _ = special(&mut e, KeyKind::Esc);
    }

    typ(&mut e, grid_input);
    let exp = ch(&mut e, ']');
    let want_row1_col2 = exp.candidates[PAGE_SIZE + 2].clone();
    let _ = special(&mut e, KeyKind::Down); // row 1
    let row1_kp = e.key(Key::keypad('3', 0)).unwrap();
    assert!(
        row1_kp.commit == want_row1_col2 || (row1_kp.commit.is_empty() && row1_kp.preedit.starts_with(&want_row1_col2)),
        "row1 keypad picked {want_row1_col2}: commit={:?} preedit={:?}", row1_kp.commit, row1_kp.preedit
    );
    assert_eq!(row1_kp.columns, 0);
    if !row1_kp.preedit.is_empty() {
        let _ = special(&mut e, KeyKind::Esc);
    }

    // 5. `Engine::pick(index)` on rows 2-5 (`index` in 9..45) and grid page 2 (`first == 45`); OOB returns None.
    typ(&mut e, grid_input);
    let exp = ch(&mut e, ']');
    assert!(e.pick(grid_page).unwrap().is_none(), "pick(45) on page 0 must return None");
    let want_row3 = exp.candidates[27].clone();
    let picked_row3 = e.pick(27).unwrap().expect("pick(27) on row 4");
    assert!(
        picked_row3.commit == want_row3 || (picked_row3.commit.is_empty() && picked_row3.preedit.starts_with(&want_row3)),
        "pick(27) picked {want_row3}: commit={:?} preedit={:?}", picked_row3.commit, picked_row3.preedit
    );
    assert_eq!(picked_row3.columns, 0);
    if !picked_row3.preedit.is_empty() {
        let _ = special(&mut e, KeyKind::Esc);
    }

    typ(&mut e, grid_input);
    let _ = ch(&mut e, ']');
    let p2 = ch(&mut e, ']');
    assert_eq!(p2.first as usize, grid_page);
    let vis_p2 = p2.candidates.len();
    assert!(e.pick(vis_p2).unwrap().is_none(), "pick(vis_len) on page 2 must return None");
    let want_p2_last = p2.candidates[vis_p2 - 1].clone();
    let picked_p2 = e.pick(vis_p2 - 1).unwrap().expect("pick last on page 2");
    assert!(
        picked_p2.commit == want_p2_last || (picked_p2.commit.is_empty() && picked_p2.preedit.starts_with(&want_p2_last)),
        "pick last on page 2 picked {want_p2_last}: commit={:?} preedit={:?}", picked_p2.commit, picked_p2.preedit
    );
    assert_eq!(picked_p2.columns, 0);
    if !picked_p2.preedit.is_empty() {
        let _ = special(&mut e, KeyKind::Esc);
    }

    // 6. Expanding from collapsed page 2 sets cand_top = 1 (first = 9), keeping sel inside window.
    typ(&mut e, grid_input);
    let _ = ch(&mut e, '='); // collapsed page 2: first = 9, sel = 9
    let _ = special(&mut e, KeyKind::Right); // sel = 10
    let exp_p2 = ch(&mut e, ']');
    assert_eq!((exp_p2.columns, exp_p2.first, exp_p2.selected), (PAGE_SIZE as u32, PAGE_SIZE as u32, Some(1)));
    assert_eq!(exp_p2.candidates.len(), total - PAGE_SIZE);
    // Typing a letter while expanded re-decodes and resets to collapsed.
    let typed = ch(&mut e, 'a');
    assert_eq!(typed.columns, 0);
    let _ = special(&mut e, KeyKind::Esc);

    // 7. `` ` `` + `]` coexistence while expanded: opens PunctPopup and commits punctuation mid-composition;
    // cancelling the backtick leader restores the expanded 5x9 grid.
    typ(&mut e, "nihao");
    let best = ch(&mut e, ']');
    assert_eq!(best.columns, PAGE_SIZE as u32);
    let want = best.candidates[0].clone();
    let lead = ch(&mut e, '`');
    assert!(lead.handled && lead.preedit == "nihao`");
    let back = special(&mut e, KeyKind::Backspace);
    assert!(back.handled && back.preedit == "nihao" && back.columns == PAGE_SIZE as u32 && back.selected == Some(0));
    let lead2 = ch(&mut e, '`');
    assert!(lead2.handled && lead2.preedit == "nihao`");
    let rb = ch(&mut e, ']');
    assert!(rb.handled && rb.commit.is_empty() && rb.candidates.first().map(String::as_str) == Some("」"));
    let sp = special(&mut e, KeyKind::Space);
    assert!(sp.handled && sp.commit == format!("{want}」") && sp.preedit.is_empty());

    // 8. Empty-composition `[` / `]` punctuation unchanged in horizontal mode.
    assert_eq!(ch(&mut e, '[').commit, "「");
    assert_eq!(ch(&mut e, ']').commit, "」");

    // 8b. Mid-composition `set_ascii(true)` while expanded at index 44 -> `Down` must never panic or emit OOB `selected`,
    //     and `Down`/`Up` stay symmetric in collapsed mode.
    typ(&mut e, grid_input);
    let exp_asc = ch(&mut e, ']');
    assert_eq!((exp_asc.columns, exp_asc.first, exp_asc.selected), (PAGE_SIZE as u32, 0, Some(0)));
    for _ in 0..4 {
        let _ = special(&mut e, KeyKind::Down);
    }
    for _ in 0..8 {
        let _ = special(&mut e, KeyKind::Right);
    }
    let at_44 = e.set_ascii(true).unwrap();
    assert_eq!(at_44.columns, 0, "set_ascii(true) collapses expanded horizontal grid");
    assert_eq!((at_44.first as usize, at_44.selected), (4 * PAGE_SIZE, Some(8)));
    let after_down = special(&mut e, KeyKind::Down);
    let sel_after_down = after_down.selected.expect("candidate remains selected");
    assert!(sel_after_down < after_down.candidates.len(), "selected {sel_after_down} must stay within window len {}", after_down.candidates.len());
    assert_eq!((after_down.first as usize, sel_after_down), (5 * PAGE_SIZE, 0));
    let back_up_asc = special(&mut e, KeyKind::Up);
    assert_eq!((back_up_asc.first as usize, back_up_asc.selected), (4 * PAGE_SIZE, Some(8)));
    let _ = special(&mut e, KeyKind::Esc);
    let _ = e.set_ascii(false).unwrap();

    // 9. Vertical mode (`cand_vertical == true`) composing `[` / `]` and `↓` unchanged (never expands).
    e.set_candidate_vertical(true).unwrap();
    let ov = typ(&mut e, "shi");
    assert_eq!((ov.vertical, ov.columns), (1, 0));
    let dv = special(&mut e, KeyKind::Down);
    assert_eq!((dv.vertical, dv.columns, dv.selected), (1, 0, Some(1)));
    let best_v = dv.candidates[0].clone();
    let rbv = ch(&mut e, ']');
    assert!(rbv.handled && rbv.commit == format!("{best_v}」") && rbv.preedit.is_empty());
    let ov2 = typ(&mut e, "shi");
    let best_v2 = ov2.candidates[0].clone();
    let lbv = ch(&mut e, '[');
    assert!(lbv.handled && lbv.commit == format!("{best_v2}「") && lbv.preedit.is_empty());
}

fn temp_store(tag: &str) -> PathBuf {
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let p = std::env::temp_dir().join(format!(
        "shanjie-pinyin-uw-{tag}-{}-{}",
        std::process::id(),
        N.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
    ));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).unwrap();
    p
}

#[test]
fn pinyin_user_words_oov_and_prefix_with_empty_learner() {
    let dir = temp_store("oov");
    let mut e = engine();
    e.set_learning(true);
    assert_eq!(e.user_words_open(&dir), None);
    // 2-char OOV word and 3-char OOV word whose toned reading is absent from Lexicon.
    e.user_word_add("ㄩㄝˋ ㄒㄧㄣ", "閱心").unwrap();
    e.user_word_add("ㄆㄨˋ ㄆㄞˋ ㄒㄧㄣ", "瀑派心").unwrap();

    let out2 = typ(&mut e, "woyuexinhenhao");
    assert!(
        out2.candidates.iter().any(|c| c.contains("閱心")),
        "2-char OOV user word must surface in Pinyin sentences: {:?}",
        out2.candidates
    );
    let _ = special(&mut e, KeyKind::Esc);

    let out_pref = typ(&mut e, "yuexin");
    assert!(
        out_pref.candidates.iter().any(|c| c == "閱心"),
        "2-char OOV user word must surface in Pinyin prefix words: {:?}",
        out_pref.candidates
    );
    let _ = special(&mut e, KeyKind::Esc);

    let out3 = typ(&mut e, "pupaixin");
    assert_eq!(
        out3.candidates.first().map(String::as_str),
        Some("瀑派心"),
        "3-char OOV user word (zero lexicon entries on toneless span) must decode as sentence top-1: {:?}",
        out3.candidates
    );
    let _ = special(&mut e, KeyKind::Esc);

    // Mid-sentence OOV user word where `prefix_words` does not apply and `base_readings` is empty for `ㄆㄨ-ㄆㄞ-ㄒㄧㄣ`.
    let out3_sent = typ(&mut e, "wopupaixinhenhao");
    assert!(
        out3_sent.candidates.first().is_some_and(|c| c.contains("瀑派心")),
        "3-char OOV user word with empty base_readings must decode inside sentences: {:?}",
        out3_sent.candidates
    );
    let _ = special(&mut e, KeyKind::Esc);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn pinyin_user_words_cache_invalidation_and_privacy() {
    let dir = temp_store("cache");
    let mut e = engine();
    e.set_learning(true);
    assert_eq!(e.user_words_open(&dir), None);
    e.user_word_add("ㄩㄝˋ ㄒㄧㄣ", "閱心").unwrap();

    // Warm decode_cache and prefix_cache with user word visible.
    let warm_on = typ(&mut e, "yuexin");
    assert!(warm_on.candidates.iter().any(|c| c == "閱心"));

    // Toggle learning_read off mid-session WITHOUT calling `set_demote`:
    // active Pinyin candidates must refresh immediately so Space / pick(0) cannot commit the hidden user word.
    e.set_learning_read(false);
    let space_hidden = special(&mut e, KeyKind::Space);
    assert!(!space_hidden.commit.is_empty(), "Space after set_learning_read(false) must commit refreshed top candidate");
    assert_ne!(space_hidden.commit, "閱心", "Space after set_learning_read(false) must not commit stale user word");

    // Also verify pick(0) right after toggling learning_read(false) mid-composition (without set_demote).
    e.set_learning_read(true);
    let warm_on2 = typ(&mut e, "yuexin");
    assert_eq!(warm_on2.candidates.first().map(String::as_str), Some("閱心"));
    e.set_learning_read(false);
    let pick_hidden = e.pick(0).unwrap().expect("pick(0) after set_learning_read(false) must return Output");
    assert_ne!(pick_hidden.commit, "閱心", "pick(0) after set_learning_read(false) must not commit stale user word");
    let _ = special(&mut e, KeyKind::Esc);
    let off_out = typ(&mut e, "yuexin");
    assert!(!off_out.candidates.iter().any(|c| c == "閱心"), "learning_read=0 must hide user word");

    // Toggle back to 1 -> reappears.
    e.set_learning_read(true);
    let _ = special(&mut e, KeyKind::Esc);
    let on_again = typ(&mut e, "yuexin");
    assert!(on_again.candidates.iter().any(|c| c == "閱心"), "learning_read=1 must restore user word");

    // Remove / import / clear with warm caches match fresh uncached engine.
    e.user_word_remove("ㄩㄝˋ ㄒㄧㄣ", "閱心").unwrap();
    let _ = special(&mut e, KeyKind::Esc);
    let after_rm = typ(&mut e, "yuexin");
    assert!(!after_rm.candidates.iter().any(|c| c == "閱心"));

    let sum = e.user_words_import("ㄩㄝˋ ㄒㄧㄣ\t閱心\n".as_bytes(), 1, 1, false).unwrap();
    assert!(sum.applied && sum.valid_new == 1);
    let _ = special(&mut e, KeyKind::Esc);
    let after_imp = typ(&mut e, "yuexin");
    assert!(after_imp.candidates.iter().any(|c| c == "閱心"));

    e.user_words_clear().unwrap();
    let _ = special(&mut e, KeyKind::Esc);
    let after_clr = typ(&mut e, "yuexin");
    let mut fresh = engine();
    let fresh_out = typ(&mut fresh, "yuexin");
    assert_eq!(after_clr.candidates, fresh_out.candidates);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn pinyin_user_words_rerank_protect_and_learn_guard() {
    let dir = temp_store("rerank");
    let mut e = engine();
    e.set_learning(true);
    assert_eq!(e.user_words_open(&dir), None);
    e.set_learn_guard(true);
    e.user_word_add("ㄩㄝˋ ㄒㄧㄣ", "閱心").unwrap();

    // (i-a) When the user word covers the whole span (`yuexin`), only 1 path keeps `"閱心"` (`< 2` kept paths):
    // no RerankJob may be emitted even though multiple candidates exist.
    let single_kept = typ(&mut e, "yuexin");
    assert_eq!(
        single_kept.candidates.first().map(String::as_str),
        Some("閱心"),
        "user word must rank first on full span: {:?}",
        single_kept.candidates
    );
    assert!(single_kept.candidates.len() >= 2, "expected multiple candidates on yuexin");
    assert!(
        e.take_rerank_job().is_none(),
        "must emit no RerankJob when fewer than 2 paths satisfy keeps(&own, ...)"
    );
    let _ = special(&mut e, KeyKind::Esc);

    // (i-b) Mid-sentence user word: unconditionally ranks in candidates[0] and TinyLM rerank runs & never displaces it.
    let shown = typ(&mut e, "woyuexinhenhao");
    assert!(
        shown.candidates.first().is_some_and(|s| s.contains("閱心")),
        "expected user word in rerank_pool[0], got {:?}",
        shown.candidates
    );
    if root().join("data/lm/tinylm.sjtl").exists() {
        let job = e.take_rerank_job().expect("multi-path sentence with mid-sentence user word must emit RerankJob");
        let res = job.run();
        if let Ok(Some(after)) = e.apply_rerank(res) {
            assert!(
                after.candidates[0].contains("閱心"),
                "TinyLM rerank must never displace user word on rerank_pool[0]"
            );
        }
    }
    let _ = e.reset(ResetMode::Commit);

    // (iii) Untaught lexicon user word in rerank_pool[0] must NOT trip learn_guard (guard_skips stays 0)
    // and surrounding words remain eligible for reranking.
    e.user_words_clear().unwrap();
    e.user_word_add("ㄐㄧㄣ ㄊㄧㄢ", "今天").unwrap();
    let skips_before = e.guard_skips();
    let sent = typ(&mut e, "jintianyoushishiqing");
    assert!(sent.candidates.first().is_some_and(|s| s.contains("今天")));
    assert_eq!(
        e.guard_skips(),
        skips_before,
        "untaught lexicon user word must not trip learn_guard"
    );
    if root().join("data/lm/tinylm.sjtl").exists() {
        // When TinyLM is loaded, a sentence with >= 2 kept surrounding paths (non-confident-noop) must produce a RerankJob
        // (proving learn_guard did not suppress reranking) and rerank completes without displacing `"今天"`.
        let job = e.take_rerank_job().expect("surrounding paths beside untaught lexicon user word must emit RerankJob");
        let res = job.run();
        if let Ok(Some(after)) = e.apply_rerank(res) {
            assert!(after.candidates[0].contains("今天"));
        }
        assert_eq!(e.guard_skips(), skips_before, "guard_skips must stay 0 after rerank check");
    }
    let _ = special(&mut e, KeyKind::Esc);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn pinyin_user_words_picked_lexicon_beats_user_word_and_primary_first() {
    let dir = temp_store("cr1-fixes");
    let mut e = engine();
    e.set_learning(true);
    assert_eq!(e.user_words_open(&dir), None);

    // 1. Same-reading 1x-picked lexicon word must beat an unlearned user word on that reading (`docs/spec/user-words.md:115`)
    //    in `Engine::pattern_words_with_readings` (prefix candidates, NOT shadowed by `rerank_pool`), even when `reading_best = -10.0`
    //    (where `-10.0 + LEARN_EPS * 0.5 = -5.0` would otherwise lose to `-1.5`).
    //    Also verify per-reading scoping: another reading under the same toneless pattern (`ㄆㄚ ㄆㄚˋ`) with no user word is NOT inflated,
    //    so its 1x-picked `-10.0` word stays at `-5.0` and remains below `"閱心"` (`-1.5`): strict order `"爬爬" < "閱心" < "怕怕"`.
    let today = core::learn::local_day();
    let learn_dir = temp_store("cr1-learn");
    let synth_dir = temp_store("cr1-synth-user");
    let synth_lex = std::sync::Arc::new(
        core::Lexicon::parse("ㄆㄚ-ㄆㄚ\t爬爬\t-10.0\nㄆㄚ-ㄆㄚˋ\t怕怕\t-10.0\nㄏㄠˇ\t好\t-1.0\n").unwrap(),
    );
    let synth_lm = std::sync::Arc::new(core::lm::Lm::load(&root().join("data/lm/bigram.sjlm")).unwrap());
    let synth_capped = std::sync::Arc::new(core::lm::CappedLexicon::new(synth_lex.clone(), "", &synth_lm, None).unwrap());
    let mut es = Engine::with_lexicon(synth_lex, Layout::Pinyin);
    es.set_lm(synth_lm, synth_capped);
    es.set_learning(true);
    es.set_today(Some(today));
    let tsv = format!(
        "#shanjie-learning v1\n^>$\tㄆㄚ-ㄆㄚ\t爬爬\t1.0\t{today}\n^>$\tㄆㄚ-ㄆㄚˋ\t怕怕\t1.0\t{today}\n"
    );
    std::fs::write(learn_dir.join("learning.tsv"), tsv).unwrap();
    es.learning_open(&learn_dir).unwrap();
    assert_eq!(es.user_words_open(&synth_dir), None);
    es.user_word_add("ㄆㄚ ㄆㄚ", "閱心").unwrap();
    // 3-syllable input puts 3-char sentences (`*好`) in `rerank_pool`, so 2-char prefix words come strictly from `pattern_words_with_readings`.
    let out_pick = typ(&mut es, "papahao");
    let pos_same = out_pick.candidates.iter().position(|c| c == "爬爬").expect("爬爬 prefix present");
    let pos_user = out_pick.candidates.iter().position(|c| c == "閱心").expect("閱心 prefix present");
    let pos_other = out_pick.candidates.iter().position(|c| c == "怕怕").expect("怕怕 prefix present");
    assert!(
        pos_same < pos_user,
        "1x-picked lexicon word (-10.0 base) on same reading must beat unlearned user word (-1.5) in pattern_words_with_readings: {:?}",
        out_pick.candidates
    );
    assert!(
        pos_user < pos_other,
        "1x-picked lexicon word (-10.0 base) on a DIFFERENT reading without a user word must NOT be inflated above -1.5: {:?}",
        out_pick.candidates
    );
    let _ = special(&mut es, KeyKind::Esc);
    let _ = std::fs::remove_dir_all(&synth_dir);

    // 2. Primary-first key enumeration: 6-syllable exact reading `si'si'si'si'si'e` has >= 128 tolerant first-symbol keys
    //    (`ㄕ` < `ㄙ`), yet exact 6-char OOV user word on `ㄙ ㄙ ㄙ ㄙ ㄙ ㄜ` must still be found.
    e.user_words_clear().unwrap();
    e.user_word_add("ㄙ ㄙ ㄙ ㄙ ㄙ ㄜ", "閱心閱心閱心").unwrap();
    let out_six = typ(&mut e, "si'si'si'si'si'e");
    assert!(
        out_six.candidates.iter().any(|c| c == "閱心閱心閱心"),
        "exact 6-syllable OOV user word must not be crowded out by tolerant keys: {:?}",
        out_six.candidates
    );
    let _ = special(&mut e, KeyKind::Esc);
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&learn_dir);
}

#[test]
fn pinyin_user_words_dos_cap_5000_shared_initial() {
    let dir = temp_store("dos");
    let mut e = engine();
    assert_eq!(e.user_words_open(&dir), None);
    let mut batch = String::new();
    for i in 0..5_000 {
        let c1 = char::from_u32(0x4E00 + (i / 100) as u32).unwrap();
        let c2 = char::from_u32(0x4F00 + (i % 100) as u32).unwrap();
        batch.push_str(&format!("ㄕㄚ ㄕㄨ\t{c1}{c2}\n"));
    }
    let sum = e.user_words_import(batch.as_bytes(), 1, 1, false).unwrap();
    assert!(sum.applied && sum.valid_new == 5_000 && sum.over_cap == 0);
    let t0 = std::time::Instant::now();
    let out = typ(&mut e, "shshshsh");
    let elapsed = t0.elapsed();
    assert!(!out.candidates.is_empty());
    assert!(elapsed.as_secs_f64() < 5.0, "5,000 shared-initial user words took too long: {elapsed:?}");
    let _ = special(&mut e, KeyKind::Esc);
    let _ = std::fs::remove_dir_all(&dir);
}
