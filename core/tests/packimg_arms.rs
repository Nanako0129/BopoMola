//! docs/spec/pack-layer-binary.md §7: the engine that reads the layer of its default packs from `packs-default.sjpk` against the engine that builds it from
//! the packs' files. Two folders with the same files but that one; every key's whole `Output` must be the same: decode, candidate window, prediction row
//! (at once and asynchronous), digits, abbreviations, double pinyin, pinyin, with the rerank on and off, in both profiles and both load modes, and through
//! switches of the packs. Real lexicon, models and packs (data/); fails without them, never skips.
#![cfg(unix)]
use core::engine::*;
use core::flypy::{strip_tone, ShuangpinScheme};
use core::lm::Profile;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf()
}
fn packs() -> PathBuf {
    root().join("data/packs")
}
fn lm_dir() -> PathBuf {
    root().join("data/lm")
}

/// The two lexicon folders, made once: links to data/lexicon's files, the two files of the always-on part, and in the first the packs' file.
struct Arms {
    image: PathBuf,
    text: PathBuf,
}

/// Removes the folders of `arms` when the process ends: a static is never dropped, and no test knows that it is the last.
extern "C" fn remove_arms() {
    let _ = std::fs::remove_dir_all(arms_folder());
}

fn arms_folder() -> PathBuf {
    std::env::temp_dir().join(format!("shanjie-packimg-arms-{}", std::process::id()))
}

fn arms() -> &'static Arms {
    static A: OnceLock<Arms> = OnceLock::new();
    A.get_or_init(|| {
        extern "C" {
            fn atexit(f: extern "C" fn()) -> std::ffi::c_int;
        }
        // SAFETY: C's `atexit` with a function of the type it wants; the function unwinds nowhere (its one call returns its error, which is dropped).
        unsafe { atexit(remove_arms) };
        let base = arms_folder();
        let _ = std::fs::remove_dir_all(&base);
        let (image, text) = (base.join("image"), base.join("text"));
        for d in [&image, &text] {
            std::fs::create_dir_all(d).unwrap();
            for f in std::fs::read_dir(root().join("data/lexicon")).unwrap() {
                let f = f.unwrap();
                if !["sjlx", "sjpi", "sjpk", "sjld"].iter().any(|x| f.path().extension().is_some_and(|e| e == *x)) {
                    std::os::unix::fs::symlink(f.path(), d.join(f.file_name())).unwrap();
                }
            }
        }
        let lm = lm_dir().join("bigram.sjlm");
        let write = |d: &Path, name: &str, b: &[u8]| core::lexbin::write_atomic(&d.join(name), b).unwrap();
        let lex = core::lexbin::build_image(&image).unwrap();
        [&image, &text].into_iter().for_each(|d| write(d, LEXICON_BIN_FILE, &lex));
        let idx = core::predidx::build_image(&image, &lm).expect("data/lm/bigram.sjlm is required");
        [&image, &text].into_iter().for_each(|d| write(d, PREDIDX_BIN_FILE, &idx));
        write(&image, PACKIMG_BIN_FILE, &core::packimg::build_image(&image, &packs(), &lm).unwrap());
        Arms { image, text }
    })
}

fn engine(dir: &Path, layout: Layout, mask: u32, mode: AssetMode) -> Engine {
    let mut e = Engine::new_with_mode(dir, layout, Some((&packs(), mask)), mode).unwrap();
    e.load_lm(&lm_dir().join("bigram.sjlm")).unwrap();
    e.load_tinylm(&lm_dir().join("tinylm.sjtl")).unwrap();
    e
}

/// The engine that reads the file and the one that builds, each asserted to be what it says.
fn pair(layout: Layout, mode: AssetMode) -> [Engine; 2] {
    let e = [engine(&arms().image, layout, PACK_DEFAULT, mode), engine(&arms().text, layout, PACK_DEFAULT, mode)];
    assert_sources(&e);
    e
}

fn assert_sources(e: &[Engine; 2]) {
    let of = |e: &Engine| (e.packimg_source(), e.packimg_error());
    assert_eq!((of(&e[0]), of(&e[1])), (("mmap", None), ("text", Some(core::packimg::PackImgError::Missing))), "premise: the two arms");
}

/// (left context, syllables).
type Row = (String, Vec<String>);

fn dev_rows(stride: usize) -> Vec<Row> {
    let mut files: Vec<_> = std::fs::read_dir(root().join("eval/dev")).unwrap().map(|e| e.unwrap().path()).filter(|p| p.extension().is_some_and(|x| x == "txt")).collect();
    files.sort();
    let text: String = files.iter().map(|f| std::fs::read_to_string(f).unwrap()).collect();
    let rows = text.lines().filter_map(|l| {
        let p: Vec<&str> = l.split('|').collect();
        (p.len() == 3).then(|| (p[0].to_string(), p[2].split_whitespace().map(String::from).collect()))
    });
    rows.step_by(stride).take(60).collect()
}

/// Words of the default packs, `per` of each: typed after nothing, and after another word of the pack, which is then the left context.
fn pack_rows(per: usize) -> Vec<Row> {
    let mut rows = Vec::new();
    for (_, f) in PACK_FILES.iter().filter(|p| p.0 & PACK_DEFAULT != 0) {
        let text = std::fs::read_to_string(packs().join(f)).unwrap();
        let of: Vec<(&str, &str)> = text.lines().filter_map(|l| l.split_once('\t').map(|(r, x)| (r, x.split('\t').next().unwrap()))).collect();
        for i in (0..of.len()).step_by(of.len() / per).take(per) {
            let syls: Vec<String> = of[i].0.split('-').map(String::from).collect();
            rows.push((String::new(), syls.clone()));
            rows.push((of[(i + 7) % of.len()].1.to_string(), syls));
        }
    }
    rows
}

fn syl_keys(syl: &str) -> Vec<Key> {
    const L: Layout = Layout::Standard;
    let mut v: Vec<Key> = syl.chars().map(|c| Key::ch(L.key_of_tone(c).or_else(|| L.key_of_symbol(c)).expect("a key"), 0)).collect();
    if !syl.contains(['ˊ', 'ˇ', 'ˋ', '˙']) {
        v.push(Key::new(KeyKind::Space));
    }
    v
}

/// The two keys of a syllable in the built-in double-pinyin scheme.
fn double_keys(scheme: &ShuangpinScheme, syl: &str) -> Option<Vec<Key>> {
    let body = strip_tone(syl);
    let mut pairs: Vec<(char, char)> = scheme.iter_pairs().filter(|(_, b)| b.contains(&body)).map(|x| x.0).collect();
    pairs.sort_unstable();
    pairs.first().map(|&(a, b)| vec![Key::ch(a, 0), Key::ch(b, 0)])
}

/// A prediction is shown: cells to pick with no window open, or (double pinyin and pinyin, whose window is open while typing) a word longer than what
/// was typed among them.
fn shows_row(o: &Output) -> bool {
    let typed = o.preedit.chars().count();
    !o.candidates.is_empty() && (o.selected.is_none() || typed > 0 && o.candidates.iter().any(|w| w.chars().count() > typed))
}

/// Both engines take the same steps; what each gives after every one is compared whole.
struct Two {
    e: [Engine; 2],
    what: String,
    outputs: usize,
    rows_shown: usize,
}

impl Two {
    fn new(e: [Engine; 2], what: String) -> Two {
        Two { e, what, outputs: 0, rows_shown: 0 }
    }
    fn each<T: PartialEq>(&mut self, what: &str, f: impl Fn(&mut Engine) -> T) -> T {
        let [a, b] = &mut self.e;
        let (x, y) = (f(a), f(b));
        assert!(x == y, "{}: {what}: step {} differs", self.what, self.outputs);
        self.outputs += 1;
        x
    }
    /// A key, then the rerank's and the prediction's jobs, run and applied as the shell does.
    fn key(&mut self, k: Key) {
        let o = self.each("key", |e| e.key(k).unwrap());
        self.rows_shown += shows_row(&o) as usize;
        self.each("rerank", |e| e.take_rerank_job().and_then(|j| e.apply_rerank(j.run()).unwrap()));
        let o = self.each("prediction", |e| e.take_pred_job().and_then(|j| e.apply_pred_job(j.run()).unwrap()));
        self.rows_shown += o.is_some_and(|o| shows_row(&o)) as usize;
    }
    fn begin(&mut self, left: &str) {
        self.each("reset", |e| e.reset(ResetMode::Discard));
        self.each("left context", |e| e.set_left_context(left));
    }
    /// The keys one by one, the candidate window opened over them, the sentence sent, and what the row then offers next; its first is taken.
    fn row(&mut self, left: &str, keys: &[Key]) {
        self.begin(left);
        keys.iter().for_each(|&k| self.key(k));
        for k in [KeyKind::Down, KeyKind::Down, KeyKind::Esc, KeyKind::Enter, KeyKind::Down, KeyKind::Enter] {
            self.key(Key::new(k));
        }
    }
}

#[derive(Clone, Copy)]
struct Setting {
    layout: Layout,
    profile: Profile,
    rerank: bool,
    abbreviation: bool,
    pred_async: bool,
    mode: AssetMode,
}

impl Setting {
    fn name(&self) -> String {
        let layout = if self.layout == Layout::Flypy { "double pinyin" } else { "zhuyin" };
        format!("{layout} {:?} rerank {} abbreviation {} async {} {:?}", self.profile, self.rerank, self.abbreviation, self.pred_async, self.mode)
    }
}

const PLAIN: Setting = Setting { layout: Layout::Standard, profile: Profile::Chat, rerank: false, abbreviation: false, pred_async: false, mode: AssetMode::MemoryFirst };

fn setup(t: &mut Two, s: Setting) {
    t.each("profile", |e| e.set_profile(s.profile).unwrap());
    t.each("rerank", |e| e.set_rerank(s.rerank).unwrap());
    t.each("abbreviation", |e| e.set_abbreviation(s.abbreviation).unwrap());
    t.each("prediction", |e| e.set_prediction(true).unwrap());
    t.each("asynchronous", |e| e.set_pred_async(s.pred_async));
}

fn keys_of(rows: Vec<Row>, layout: Layout) -> Vec<(String, Vec<Key>)> {
    let scheme = ShuangpinScheme::builtin_microsoft();
    let keys = |syls: &[String]| -> Option<Vec<Key>> {
        match layout {
            Layout::Flypy => syls.iter().map(|s| double_keys(&scheme, s)).collect::<Option<Vec<_>>>().map(|v| v.concat()),
            _ => Some(syls.iter().flat_map(|s| syl_keys(s)).collect()),
        }
    };
    let known = |s: &str| s.chars().all(|c| Layout::Standard.key_of_symbol(c).is_some() || Layout::Standard.key_of_tone(c).is_some());
    rows.into_iter().filter(|r| r.1.iter().all(|s| known(s))).filter_map(|(left, syls)| Some((left, keys(&syls)?))).collect()
}

fn compare(s: Setting) {
    let mut t = Two::new(pair(s.layout, s.mode), s.name());
    setup(&mut t, s);
    let rows = keys_of(pack_rows(4).into_iter().chain(dev_rows(11)).collect(), s.layout);
    assert!(rows.len() > 60, "{}: premise: rows to type: {}", s.name(), rows.len());
    for (left, keys) in &rows {
        t.row(left, keys);
    }
    if s.abbreviation {
        // The first symbol of every syllable.
        for (left, syls) in pack_rows(4).into_iter().chain(dev_rows(17)) {
            let keys: Vec<Key> = syls.iter().filter_map(|y| Layout::Standard.key_of_symbol(y.chars().next()?)).map(|c| Key::ch(c, 0)).collect();
            t.row(&left, &keys);
        }
    }
    if s.layout == Layout::Standard {
        // Digits: at the start of a sentence, after a digit, after English, and a word on them.
        t.each("english", |e| e.set_english(true).unwrap());
        for left in ["", "我有", "第3", "iPhone "] {
            for keys in ["1", "12", "2027", "35"] {
                let word = syl_keys("ㄍㄜˋ").into_iter().chain(syl_keys("ㄖㄣˊ"));
                t.row(left, &keys.chars().map(|c| Key::ch(c, 0)).chain(word).collect::<Vec<_>>());
            }
        }
        t.each("english", |e| e.set_english(false).unwrap());
    }
    assert!(t.rows_shown > 50, "{}: premise: prediction rows were shown: {}", s.name(), t.rows_shown);
    println!("{}: {} steps, {} prediction rows", s.name(), t.outputs, t.rows_shown);
}

#[test]
#[cfg_attr(debug_assertions, ignore = "builds the shipped files and four engines: the release core job and make test-rust run it")]
fn zhuyin_with_the_rerank() {
    compare(Setting { rerank: true, ..PLAIN });
}

#[test]
#[cfg_attr(debug_assertions, ignore = "as above")]
fn zhuyin_formal_with_the_asynchronous_row_and_abbreviations() {
    compare(Setting { profile: Profile::Formal, abbreviation: true, pred_async: true, ..PLAIN });
}

#[test]
#[cfg_attr(debug_assertions, ignore = "as above")]
fn speed_first() {
    compare(Setting { mode: AssetMode::SpeedFirst, abbreviation: true, ..PLAIN });
}

#[test]
#[cfg_attr(debug_assertions, ignore = "as above")]
fn double_pinyin() {
    compare(Setting { layout: Layout::Flypy, rerank: true, pred_async: true, ..PLAIN });
}

#[test]
#[cfg_attr(debug_assertions, ignore = "as above")]
fn pinyin() {
    let mut t = Two::new(pair(Layout::Pinyin, AssetMode::MemoryFirst), "pinyin".into());
    setup(&mut t, Setting { layout: Layout::Pinyin, rerank: true, ..PLAIN });
    for (left, s) in [("", "women"), ("我們", "jintianqichifan"), ("", "nihaoshijie"), ("", "rengongzhihui"), ("", "shenduxuexi"), ("", "caihong"), ("", "xishua"), ("", "wmjtqcf"), ("", "chuyinweilai"), ("", "xianxiazhuangrong")] {
        t.row(left, &s.chars().map(|c| Key::ch(c, 0)).collect::<Vec<_>>());
    }
}

/// The parts of a loaded engine shared with the next one: other packs in between, and the default ones again read from the file again.
#[test]
#[cfg_attr(debug_assertions, ignore = "as above")]
fn switches_of_the_packs() {
    let rows = keys_of(pack_rows(4).into_iter().chain(dev_rows(29)).collect(), Layout::Standard);
    let mut cur = pair(Layout::Standard, AssetMode::MemoryFirst);
    for mask in [PACK_DEFAULT & !PACK_ACG, PACK_DEFAULT, PACK_ALL, PACK_DEFAULT] {
        cur = cur.map(|e| {
            let shared = e.share().unwrap();
            std::thread::scope(|s| s.spawn(|| Engine::new_shared(&shared, Layout::Standard, Some((&packs(), mask))).unwrap()).join().unwrap())
        });
        if mask == PACK_DEFAULT {
            assert_sources(&cur);
        } else {
            assert_eq!(cur.each_ref().map(|e| (e.packimg_source(), e.packimg_error())), [("text", None); 2], "{mask}: other packs look for no file");
        }
        let mut t = Two::new(cur, format!("packs {mask}"));
        setup(&mut t, Setting { rerank: true, ..PLAIN });
        rows.iter().for_each(|(left, keys)| t.row(left, keys));
        cur = t.e;
    }
}

/// What keeps the file from being used changes where the layer comes from and nothing that is typed.
#[test]
#[cfg_attr(debug_assertions, ignore = "as above")]
fn a_file_that_does_not_fit_is_built_around() {
    use core::packimg::PackImgError as E;
    let tmp = std::env::temp_dir().join(format!("shanjie-packimg-around-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let copy = |name: &str| {
        let d = tmp.join(name);
        std::fs::create_dir_all(&d).unwrap();
        for f in std::fs::read_dir(&arms().image).unwrap() {
            let f = f.unwrap();
            std::os::unix::fs::symlink(f.path(), d.join(f.file_name())).unwrap();
        }
        d
    };
    let rewrite = |p: PathBuf, f: &dyn Fn(Vec<u8>) -> Vec<u8>| {
        let b = f(std::fs::read(&p).unwrap());
        std::fs::remove_file(&p).unwrap();
        std::fs::write(&p, b).unwrap();
    };
    let rows = keys_of(pack_rows(3), Layout::Standard);
    let load = |dir: &Path, packs: &Path| {
        let mut e = Engine::new_with_packs(dir, Layout::Standard, Some((packs, PACK_DEFAULT))).unwrap();
        e.load_lm(&lm_dir().join("bigram.sjlm")).unwrap();
        e
    };
    let same = |name: &str, e: Engine, text: Engine, source: &str, why: E| {
        assert_eq!((e.packimg_source(), e.packimg_error()), (source, Some(why)), "{name}");
        let mut t = Two::new([e, text], name.to_string());
        t.each("prediction", |e| e.set_prediction(true).unwrap());
        rows.iter().for_each(|(left, keys)| t.row(left, keys));
    };
    // A damaged file.
    let d = copy("damaged");
    rewrite(d.join(PACKIMG_BIN_FILE), &|mut b| { let n = b.len() / 2; b[n] ^= 1; b });
    same("damaged", load(&d, &packs()), load(&arms().text, &packs()), "text", E::Hash);
    // Another demotion table: only the model's part is bound to it.
    let d = copy("demote");
    rewrite(d.join("demote.tsv"), &|mut b| { b.extend_from_slice(b"# a remark\n"); b });
    same("demote", load(&d, &packs()), load(&arms().text, &packs()), "mixed", E::DemoteHash);
    // A lexicon made from text: the file is not even looked at, so one that is no pack file is not said to be bad.
    let (d, t) = (copy("text-lexicon"), copy("text-lexicon-alone"));
    for f in [LEXICON_BIN_FILE, PREDIDX_BIN_FILE, PACKIMG_BIN_FILE] {
        [&d, &t].into_iter().for_each(|x| std::fs::remove_file(x.join(f)).unwrap());
    }
    std::fs::write(d.join(PACKIMG_BIN_FILE), b"no pack file").unwrap();
    same("a lexicon from text", load(&d, &packs()), load(&t, &packs()), "text", E::LexiconNotMapped);
    // One byte of a pack; the other arm has the same packs.
    let p = tmp.join("packs");
    std::fs::create_dir_all(&p).unwrap();
    for f in std::fs::read_dir(packs()).unwrap() {
        let f = f.unwrap();
        std::os::unix::fs::symlink(f.path(), p.join(f.file_name())).unwrap();
    }
    rewrite(p.join("acg-add.tsv"), &|b| { let mut t = String::from_utf8(b).unwrap(); let at = t.find('\n').unwrap(); t.replace_range(..at + 1, ""); t.into_bytes() });
    same("a pack", load(&arms().image, &p), load(&arms().text, &p), "text", E::PackFile);
    // A pack that is not there.
    std::fs::remove_file(p.join("beauty-add.tsv")).unwrap();
    same("no pack", load(&arms().image, &p), load(&arms().text, &p), "text", E::PackFile);
    std::fs::remove_dir_all(&tmp).unwrap();
}

/// A file cut short under a loaded engine: the key that needs what is gone answers 4 and gives nothing, and neither a word nor a path is printed. The first
/// cut takes the whole file (the lexicon reads it), the second leaves the lexicon's part and the capped scores (only the prediction row misses its own).
#[test]
#[cfg_attr(debug_assertions, ignore = "as above")]
fn a_file_cut_short_after_the_load_answers_with_an_error() {
    const CHILD: &str = "SHANJIE_PACKIMG_CUT";
    if let Ok(dir) = std::env::var(CHILD) {
        return cut_short(Path::new(&dir));
    }
    for part in ["whole", "row"] {
        let dir = std::env::temp_dir().join(format!("shanjie-packimg-cut-secret-{part}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for f in std::fs::read_dir(&arms().image).unwrap() {
            let f = f.unwrap();
            if f.file_name() == PACKIMG_BIN_FILE {
                std::fs::copy(f.path(), dir.join(f.file_name())).unwrap();
            } else {
                std::os::unix::fs::symlink(f.path(), dir.join(f.file_name())).unwrap();
            }
        }
        let args = ["--exact", "a_file_cut_short_after_the_load_answers_with_an_error", "--include-ignored", "--test-threads=1", "--nocapture"];
        let out = std::process::Command::new(std::env::current_exe().unwrap()).args(args).env(CHILD, &dir).output().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        let (o, e) = (String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        assert!(out.status.success() && o.contains("1 passed"), "{part}: {:?}\n{o}\n{e}", out.status);
        assert!(e.trim().is_empty(), "{part}: nothing is printed: {e}");
        for secret in ["secret", PACKIMG_BIN_FILE, "貝魯", "ㄅㄟ"] {
            assert!(!o.contains(secret), "{part}: {secret} is printed");
        }
    }
}

fn cut_short(dir: &Path) {
    use core::ffi::*;
    use std::ffi::CString;
    let c = |p: &Path| CString::new(p.to_str().unwrap()).unwrap();
    let row = dir.to_str().unwrap().contains("-row-");
    let file = dir.join(PACKIMG_BIN_FILE);
    // Section 16 (`idx_ents`), the first the prediction row alone reads: its offset in the table of sections (docs/spec/pack-layer-binary.md §2, §3).
    let b = std::fs::read(&file).unwrap();
    let keep = if row { u64::from_le_bytes(b[696 + 16 * 16..][..8].try_into().unwrap()) } else { 0 };
    // SAFETY: the handle and the outputs are made, used and freed once, here, on this thread.
    unsafe {
        let (mut e, mut o) = (std::ptr::null_mut(), std::ptr::null_mut());
        assert_eq!(shanjie_engine_new_packs(c(dir).as_ptr(), 0, c(&packs()).as_ptr(), PACK_DEFAULT, &mut e), 0);
        assert_eq!(shanjie_engine_load_lm(e, c(&lm_dir().join("bigram.sjlm")).as_ptr()), 0);
        assert_eq!(shanjie_engine_set_prediction(e, u32::from(row), &mut o), 0);
        shanjie_output_free(o);
        std::fs::OpenOptions::new().write(true).open(&file).unwrap().set_len(keep).unwrap();
        let mut codes = Vec::new();
        for k in "1o4xj3ao61i6".chars() {
            let mut o = std::ptr::dangling_mut();
            let rc = shanjie_engine_key(e, ShanjieKey { kind: 1, ch: k as u32, modifiers: 0 }, &mut o);
            codes.push(rc);
            if rc != 0 {
                assert!(rc == 4 && o.is_null(), "an error is 4 and has no output");
                break;
            }
            shanjie_output_free(o);
        }
        assert_eq!(codes.last(), Some(&4), "the cut is met");
        shanjie_engine_free(e);
    }
}
