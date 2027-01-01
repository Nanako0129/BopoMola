//! WIN-PROTO-COMPAT §6.1, the key matrix: no key does less in an app that still runs an old DLL than it did before the upgrade.
//!
//! The baselines (`testdata/compat/baseline-<tag>.txt`) are what every key did in the released version, with the DLL and the host of one build; how to
//! make them is in `testdata/compat/make_baseline.rs`. Here the same DLL runs in its degraded mode in front of today's core, set up as for an old owner.
use crate::compat_matrix::{cases, fnv1a, matrices_where, presses, read_rows, row_name, sampled, shows_full_width, Case, Cell, Host, Outcome, Press, Rows, RELEASES, STATES};
use crate::compat_tests::{config_frame, old_owned, out_frame, ver_of};
use crate::testkit::{check, Direct, Need};
use shanjie_core::ffi as core_ffi;
use shanjie_win_proto::settings::Settings;
use std::collections::{BTreeMap, BTreeSet};

const BASELINES: [&str; 5] = [
    include_str!("../testdata/compat/baseline-v1.2.1.txt"),
    include_str!("../testdata/compat/baseline-v1.2.2.txt"),
    include_str!("../testdata/compat/baseline-v1.3.0.txt"),
    include_str!("../testdata/compat/baseline-v1.3.1.txt"),
    include_str!("../testdata/compat/baseline-v1.3.2.txt"),
];

fn settings(c: Case) -> Settings {
    Settings {
        key_scheme: c.scheme,
        layout: c.layout,
        punct_layout: c.punct_layout,
        half_punct: c.half_punct != 0,
        half_punct_mask: c.half_punct,
        english: c.english,
        abbreviation: c.abbreviation,
        ctrl_punct: c.ctrl_punct,
        ..Settings::default()
    }
}

fn set_full_width(core: &Direct, on: bool) {
    let mut o = std::ptr::null_mut();
    // SAFETY: a live engine of this thread; the output is freed at once.
    let rc = unsafe {
        let rc = core_ffi::shanjie_engine_set_full_width(core.0, u32::from(on), &mut o);
        core_ffi::shanjie_output_free(o);
        rc
    };
    check(rc == 0, "the full-width state is set");
}

/// The part `pick` takes of the matrices of all releases, with today's core.
fn today(pick: fn(Case, bool) -> bool) -> Vec<Rows> {
    let core = |c: Case, proto: u16| old_owned(&settings(c), ver_of(proto));
    let host = Host {
        core: &core,
        config: &|c, proto| config_frame(&settings(c), proto),
        out: &|s, proto| out_frame(s, proto),
        set_full_width: &set_full_width,
        degraded: true,
    };
    let all: Vec<usize> = (0..RELEASES.len()).collect();
    matrices_where(&host, &all, std::thread::available_parallelism().map_or(4, usize::from).clamp(1, 4), pick)
}

/// The names of the rows a release has in the part `pick` takes.
fn names(proto: u16, pick: fn(Case, bool) -> bool) -> BTreeSet<String> {
    let states = if shows_full_width(proto) { &[false, true][..] } else { &[false] };
    let rows = cases(proto).into_iter().flat_map(|c| states.iter().map(move |f| (c, *f))).filter(|(c, f)| pick(*c, *f));
    rows.flat_map(|(c, f)| [true, false].into_iter().flat_map(move |asked| (0..STATES.len()).map(move |state| row_name(c, f, asked, state)))).collect()
}

/// The file's rows, after its header: the tag it is for, and the hash of the rest.
fn baseline(release: usize) -> Rows {
    let text = BASELINES[release].replace('\r', "");
    let (head, body) = text.split_once('\n').need("a header");
    check(head.starts_with(&format!("# keys of {} ", RELEASES[release].tag)), "the baseline is of this release");
    check(head.ends_with(&format!("fnv1a={:016x}", fnv1a(body.as_bytes()))), "the baseline is what its header says");
    read_rows(body)
}

/// How one key compares.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Verdict {
    Same,
    /// It did nothing and now does something, or the app got it and now the core handles it.
    Better,
    /// The core handles it both times, but it sends text only one of the times (deliberate changes of the core).
    SentDiffers,
    /// It was the core's and now goes to the app or does nothing, for one of the features an app with an old DLL is without until it restarts, or for the one
    /// key the core itself now eats under every DLL (`eaten_in_the_window`).
    Named,
    Failure,
}

fn has(row: &str, part: &str) -> bool {
    row.split(' ').any(|f| f == part)
}

/// The features an old DLL gives up are these three, the first two with an empty composition and no window only. Nothing is added here without a decision.
/// The first: Shift and a letter starts English.
fn starts_english(row: &str, p: Press) -> bool {
    has(row, "empty") && has(row, "english=1") && p.shift && !p.ctrl && !p.caps && (0x41..=0x5A).contains(&p.vk)
}

/// The second, of 1.3.x: the Ctrl marks , . ; ' [ ] and the Ctrl+Shift marks 1 / ; [ ] of key scheme 0, a setting. These 11 keys and no other.
fn ctrl_mark(proto: u16, row: &str, p: Press) -> bool {
    let marks: &[u32] = if p.shift { &[0x31, 0xBF, 0xBA, 0xDB, 0xDD] } else { &[0xBC, 0xBE, 0xBA, 0xDE, 0xDB, 0xDD] };
    matches!(proto, 17 | 18 | 19) && ["empty", "scheme=0", "ctrl=1"].iter().all(|f| has(row, f)) && p.ctrl && !p.caps && marks.contains(&p.vk)
}

/// The third, of a window: Tab, and → under key scheme 1, opened it into three columns, which an old DLL cannot draw with a newer host's core
/// (`core_settings`). Double Pinyin has a window from the first key on, under both key schemes; the window of Pinyin has no columns, nor has the
/// one of the Zhuyin layouts under key scheme 0. The key is still taken, and changes nothing.
fn expands(row: &str, p: Press) -> bool {
    let double_pinyin = has(row, "layout=2");
    let columns = double_pinyin || (has(row, "scheme=1") && !has(row, "layout=3"));
    let window = has(row, "window") || (double_pinyin && !has(row, "empty"));
    columns && window && !p.ctrl && (p.vk == 0x09 || (p.vk == 0x27 && has(row, "scheme=1") && has(row, "window")))
}

/// Not a feature an old DLL gives up but a correction of the core, the same under every DLL: with key scheme 1's window open and English mixing on, Shift+letter
/// closed the window and opened an English run; rule 8m (docs/spec/keys-and-composition.md §4.1.1; K24 of the measured Microsoft keys) eats it. English runs are
/// the standard layout's with the abbreviation composer off. The DLL of 1.3.0 (protocol 17) clears Caps Lock before it sends the key, so Caps+Shift+letter is
/// Shift+letter there; the others keep it apart.
fn eaten_in_the_window(proto: u16, row: &str, p: Press) -> bool {
    ["window", "scheme=1", "layout=0", "english=1", "abbr=0"].iter().all(|f| has(row, f)) && p.shift && !p.ctrl && (!p.caps || proto == 17) && (0x41..=0x5A).contains(&p.vk)
}

fn verdict(proto: u16, row: &str, p: Press, was: Cell, now: Cell) -> Verdict {
    use Outcome::{App, Handled, Nothing, Swallowed};
    if ctrl_mark(proto, row, p) && was.outcome == Handled && now.outcome == App && !now.sent {
        // Before the rule on sent text: the Pinyin-like layouts sent the mark at once, the others put it in the composition. The app gets the key alike.
        return Verdict::Named;
    }
    if was.sent != now.sent && (!matches!(was.outcome, Handled | Nothing) || now.outcome != Handled) {
        return Verdict::Failure;
    }
    match (was.outcome, now.outcome) {
        (Handled | Nothing, Handled) if was.sent != now.sent => Verdict::SentDiffers,
        (Handled, Handled) | (App, App) | (Nothing, Nothing) | (Swallowed, Swallowed | Nothing) => Verdict::Same,
        (Swallowed, _) | (Nothing | App, Handled) => Verdict::Better,
        (Handled, App) if starts_english(row, p) => Verdict::Named,
        (Handled, Nothing) if !was.sent && (expands(row, p) || eaten_in_the_window(proto, row, p)) => Verdict::Named,
        // A key that was taken and did nothing was the core's all the same (→ at the end of a composition): the app would act on it.
        (Handled | Nothing, App) | (Handled | App, Swallowed | Nothing) | (Nothing, Swallowed) => Verdict::Failure,
    }
}

fn key_name(p: Press) -> String {
    format!("{}{}{}vk {:#04x}", if p.ctrl { "Ctrl+" } else { "" }, if p.shift { "Shift+" } else { "" }, if p.caps { "Caps+" } else { "" }, p.vk)
}

#[derive(Default)]
struct Report {
    counts: BTreeMap<Verdict, usize>,
    /// Every cell that is not `Same`: (verdict, state, was, now, key) and the settings it happens with.
    lines: BTreeMap<(Verdict, String, char, char, String), Vec<String>>,
}

/// `Err`: the two do not hold the same rows and keys.
fn compare(proto: u16, was: &Rows, now: &Rows) -> Result<Report, String> {
    if let Some(name) = now.keys().find(|n| !was.contains_key(*n)).or_else(|| was.keys().find(|n| !now.contains_key(*n))) {
        return Err(format!("only one side has the row {name}"));
    }
    let presses = presses();
    let mut r = Report::default();
    for (name, was) in was {
        let now = &now[name];
        if was.len() != presses.len() || now.len() != presses.len() {
            return Err(format!("not every key is in the row {name}"));
        }
        for ((p, a), b) in presses.iter().zip(was).zip(now) {
            let v = verdict(proto, name, *p, *a, *b);
            *r.counts.entry(v).or_default() += 1;
            if v != Verdict::Same {
                let (settings, state) = name.rsplit_once(' ').ok_or("a row name")?;
                r.lines.entry((v, state.to_string(), a.code(), b.code(), key_name(*p))).or_default().push(settings.to_string());
            }
        }
    }
    Ok(r)
}

impl Report {
    fn of(&self, v: Verdict) -> usize {
        self.counts.get(&v).copied().unwrap_or(0)
    }

    fn print(&self, tag: &str) {
        eprintln!(
            "{tag}: {} keys, {} same, {} better, {} sent text differs, {} named, {} failures",
            self.counts.values().sum::<usize>(),
            self.of(Verdict::Same),
            self.of(Verdict::Better),
            self.of(Verdict::SentDiffers),
            self.of(Verdict::Named),
            self.of(Verdict::Failure)
        );
        for ((v, state, was, now, key), rows) in &self.lines {
            eprintln!("  {tag} {v:?} {state} {was}->{now} {key}: {} settings, first {}", rows.len(), rows[0]);
        }
    }
}

/// The matrices of all releases whole: no failure. Run with `--nocapture` for the list of everything that is not the same. Too long for the Windows job, which runs
/// the sample below in its place; every other platform runs this one.
#[test]
#[cfg_attr(windows, ignore = "the_sampled_keys_do_no_less_under_an_old_dll runs a fixed part of it on Windows")]
fn no_key_does_less_under_an_old_dll() {
    no_key_does_less(|_, _| true);
}

/// The fixed part `sampled` takes of the matrices.
#[test]
#[cfg_attr(not(windows), ignore = "part of no_key_does_less_under_an_old_dll")]
fn the_sampled_keys_do_no_less_under_an_old_dll() {
    no_key_does_less(sampled);
}

fn no_key_does_less(pick: fn(Case, bool) -> bool) {
    let t = std::time::Instant::now();
    let now = today(pick);
    eprintln!("the matrices of today took {:?}", t.elapsed());
    let mut failures = 0;
    for (i, now) in now.iter().enumerate() {
        let r = &RELEASES[i];
        let was = baseline(i);
        check(was.len() == cases(r.proto).len() * 8 * if shows_full_width(r.proto) { 2 } else { 1 }, "the baseline has every setting and state");
        let picked = names(r.proto, pick);
        check(!picked.is_empty() && picked.iter().all(|n| was.contains_key(n)), "the part to compare is in the baseline");
        let was: Rows = was.into_iter().filter(|(n, _)| picked.contains(n)).collect();
        let report = compare(r.proto, &was, now).need("the same rows on both sides");
        report.print(r.tag);
        failures += report.of(Verdict::Failure);
        // Keys whose sent-text timing changed deliberately without degrading handling:
        // 1. backtick (`vk 0xc0`) of the Pinyin-like layouts (layout=2, 3);
        // 2. candidate key `6` (`vk 0x36` / numpad `vk 0x66`) on Shuangpin `nihk` (layout=2, composition/window), where the v1.4.0 S13 lexicon has fewer
        //    2-char `ni hao` entries so slot 6 picks a 1-char syllable (`H -> h`) instead of committing the whole 2-syllable word.
        let backtick = |key: &str, rows: &[String]| key == "vk 0xc0" && rows.iter().all(|r| has(r, "layout=2") || has(r, "layout=3"));
        let shuangpin_slot6 = |state: &str, was: char, now: char, key: &str, rows: &[String]| {
            matches!(key, "vk 0x36" | "vk 0x66" | "Caps+vk 0x36" | "Caps+vk 0x66")
                && matches!(state, "composition" | "window")
                && was == 'H'
                && now == 'h'
                && rows.iter().all(|r| has(r, "layout=2"))
        };
        check(
            report.lines.iter().all(|((v, state, was, now, key), rows)| *v != Verdict::SentDiffers || backtick(key, rows) || shuangpin_slot6(state, *was, *now, key, rows)),
            "no other key sends at another time",
        );
        // `Shift+Space` in an app that does not ask first: without `full_width_keys` the space was lost.
        let space = Press { vk: 0x20, shift: true, ctrl: false, caps: false };
        let at = presses().iter().position(|p| (p.vk, p.shift, p.ctrl, p.caps) == (space.vk, space.shift, space.ctrl, space.caps)).need("Shift+Space");
        for (name, cells) in now.iter().filter(|(n, _)| has(n, "scheme=1") && has(n, "full=0") && has(n, "asked=0") && has(n, "layout=0")) {
            let want = match (r.proto, name.rsplit_once(' ').need("a row name").1) {
                (18 | 19, "empty" | "composition") => 'n',
                (_, "empty") => 'a',
                (_, "composition") => 'h',
                _ => continue,
            };
            check(cells[at].code() == want, &format!("{}: Shift+Space, {name}", r.tag));
        }
        if r.proto == 12 {
            // The first control: a mark key the core has since given another meaning is listed, not failed.
            let row = "scheme=0 layout=2 punct=0 half=0000000 english=1 abbr=0 ctrl=0 full=0 asked=1".to_string();
            check(
                report.lines.iter().any(|((v, state, was, now, key), rows)| {
                    *v == Verdict::SentDiffers && state == "composition" && *was == 'H' && *now == 'h' && key == "vk 0xc0" && rows.contains(&row)
                }),
                "Shuangpin, a backtick while composing: handled both times, sent only then",
            );
        }
    }
    check(failures == 0, "no key does less than before the upgrade");
}

/// The sample Windows runs, checked everywhere: what it must hold of each release, and that it is a part of the whole.
#[test]
fn the_sample_of_the_matrix_holds_every_kind_of_row() {
    for (i, r) in RELEASES.iter().enumerate() {
        let (whole, sample, was) = (names(r.proto, |_, _| true), names(r.proto, sampled), baseline(i));
        check(whole.iter().eq(was.keys()), "the whole is the baseline");
        check(sample.is_subset(&whole) && sample.len() < whole.len(), "the sample is a part of it");
        let has = |parts: &[&str]| sample.iter().any(|n| parts.iter().all(|p| n.split(' ').any(|f| f == *p)));
        for state in STATES {
            for scheme in ["scheme=0", "scheme=1"] {
                for layout in ["layout=0", "layout=1", "layout=2", "layout=3"] {
                    check(has(&[scheme, layout, "full=0", state]), &format!("{}: {scheme} {layout} {state}", r.tag));
                }
                check(has(&[scheme, "full=1", state]) == shows_full_width(r.proto), "the full-width state, of 1.3.1 and later");
            }
            for layout in ["layout=0", "layout=2"] {
                check(has(&["ctrl=1", layout, "full=0", state]) == (r.proto >= 17), "the Ctrl marks, of 1.3.x only");
            }
            check(has(&["ctrl=1", "full=1", state]) == shows_full_width(r.proto), "the Ctrl marks in the full-width state");
            for setting in ["punct=1", "half=06099ff", "half=7ffffff", "english=0", "abbr=1"] {
                check(has(&[setting, state]), &format!("{}: {setting} {state}", r.tag));
            }
        }
        check(sample.iter().all(|n| was[n].len() == presses().len()), "every key of a row");
        eprintln!("{}: {} of {} rows", r.tag, sample.len(), whole.len());
    }
}

/// The second control: were the prediction row off for old connections, Tab while composing would send the composition; that has to fail.
#[test]
fn the_matrix_would_catch_a_missing_prediction_row() {
    let one = |c: &Case| c.scheme == 0 && c.layout == 0 && c.punct_layout == 0 && c.half_punct == 0 && c.english && !c.abbreviation && !c.ctrl_punct;
    let case = cases(12).into_iter().find(one).need("the plain settings");
    for off in [false, true] {
        let core = |c: Case, proto: u16| old_owned(&Settings { prediction: !off, ..settings(c) }, ver_of(proto));
        let host = Host {
            core: &core,
            config: &|c, proto| config_frame(&settings(c), proto),
            out: &|s, proto| out_frame(s, proto),
            set_full_width: &set_full_width,
            degraded: true,
        };
        for (i, r) in RELEASES.iter().enumerate() {
            let now = crate::compat_matrix::matrix_of(&host, i, case);
            let was: Rows = baseline(i).into_iter().filter(|(n, _)| now.contains_key(n)).collect();
            let report = compare(r.proto, &was, &now).need("the same rows on both sides");
            let tab = report.lines.keys().any(|(v, state, _, _, key)| *v == Verdict::Failure && state == "composition" && key == "vk 0x09");
            check(tab == off, "Tab fails exactly when the row is off");
        }
    }
}

/// docs/spec/keys-and-composition.md §4.1.5, §4.1.6: the key-habit details and the selection keys a released DLL does not know, set by the newer settings program while its app stays open.
/// Behind every one of them each key does what it did in the release: none is taken by the DLL and then passed on by the core.
/// What full-width Shift symbols type for it is in `the_ctrl_and_shift_marks_follow_the_key_scheme_for_an_old_owner`, and what the selection letters do in a window
/// in `the_selection_letters_pick_nothing_for_an_old_owner`: the matrix has no texts.
#[test]
fn the_newer_settings_take_no_key_from_an_old_dll() {
    // A layout where a mark joins the composition and one where it is sent at once, as in `sampled`.
    let one = |c: &Case| c.scheme == 1 && matches!(c.layout, 0 | 2) && c.punct_layout == 0 && c.half_punct == 0 && c.english && !c.abbreviation && !c.ctrl_punct;
    let newer = |c: Case| Settings { ctrl_punct_mode: Some(2), shift_punct: 1, selection_keys: 1, ..settings(c) };
    let core = |c: Case, proto: u16| old_owned(&newer(c), ver_of(proto));
    let host = Host {
        core: &core,
        config: &|c, proto| config_frame(&newer(c), proto),
        out: &|s, proto| out_frame(s, proto),
        set_full_width: &set_full_width,
        degraded: true,
    };
    for (i, r) in RELEASES.iter().enumerate() {
        let picked: Vec<Case> = cases(r.proto).into_iter().filter(one).collect();
        check(picked.len() == 2, "the plain settings of key scheme 1 in both layouts");
        for case in picked {
            let now = crate::compat_matrix::matrix_of(&host, i, case);
            let was: Rows = baseline(i).into_iter().filter(|(n, _)| now.contains_key(n)).collect();
            let report = compare(r.proto, &was, &now).need("the same rows on both sides");
            if report.of(Verdict::Failure) != 0 {
                report.print(r.tag);
            }
            check(report.of(Verdict::Failure) == 0, "no key does less than in the release");
        }
    }
}

/// A baseline that lost a row, or part of one, is not taken for one where nothing changed.
#[test]
fn a_missing_baseline_row_is_not_the_same() {
    for (i, r) in RELEASES.iter().enumerate() {
        let whole = baseline(i);
        check(compare(r.proto, &whole, &whole).is_ok_and(|c| c.of(Verdict::Same) == whole.len() * presses().len()), "a baseline equals itself");
        for name in whole.keys() {
            let mut cut = whole.clone();
            cut.remove(name);
            check(compare(r.proto, &cut, &whole).is_err(), "a missing row");
        }
        let mut short = whole.clone();
        short.values_mut().next().need("a row").pop();
        check(compare(r.proto, &short, &whole).is_err(), "a short row");
    }
}

/// The table of verdicts itself.
#[test]
fn the_rules_of_the_comparison() {
    let cell = |c: char| Cell::of(c).need("a cell");
    let empty = "scheme=0 layout=0 punct=0 half=0000000 english=1 abbr=0 ctrl=1 full=0 asked=1 empty";
    let composing = "scheme=0 layout=0 punct=0 half=0000000 english=1 abbr=0 ctrl=1 full=0 asked=1 composition";
    let plain = Press { vk: 0x41, shift: false, ctrl: false, caps: false };
    let shift_a = Press { shift: true, ..plain };
    let ctrl_comma = Press { vk: 0xBC, ctrl: true, ..plain };
    let v = |proto: u16, row: &str, p: Press, a: char, b: char| verdict(proto, row, p, cell(a), cell(b));
    for c in ['h', 'H', 'a', 'A', 'x', 'X', 'n'] {
        check(v(12, composing, plain, c, c) == Verdict::Same, "the same is the same");
    }
    for (a, b) in [('x', 'h'), ('x', 'a'), ('a', 'h'), ('X', 'H'), ('X', 'A'), ('A', 'H'), ('n', 'h')] {
        check(v(12, composing, plain, a, b) == Verdict::Better, "more than before");
    }
    check(v(12, composing, plain, 'h', 'H') == Verdict::SentDiffers && v(12, composing, plain, 'H', 'h') == Verdict::SentDiffers && v(12, composing, plain, 'n', 'H') == Verdict::SentDiffers, "both handled");
    for (a, b) in [('h', 'a'), ('H', 'A'), ('h', 'x'), ('H', 'X'), ('a', 'x'), ('A', 'X'), ('a', 'A'), ('x', 'H'), ('x', 'A'), ('a', 'H'), ('H', 'a'), ('X', 'x'), ('h', 'n'), ('H', 'n'), ('a', 'n'), ('A', 'n'), ('n', 'a'), ('n', 'A'), ('n', 'x'), ('n', 'X')] {
        check(v(18, composing, shift_a, a, b) == Verdict::Failure && v(18, composing, ctrl_comma, a, b) == Verdict::Failure, "less than before, or other text");
    }
    check(v(12, empty, shift_a, 'h', 'a') == Verdict::Named && v(12, empty, plain, 'h', 'a') == Verdict::Failure, "Shift and a letter");
    check(v(12, empty, ctrl_comma, 'h', 'a') == Verdict::Failure, "1.2.x has no such setting");
    check([17, 18, 19].iter().all(|p| v(*p, empty, ctrl_comma, 'h', 'a') == Verdict::Named), "the Ctrl marks of 1.3.x");
    let marks = [(0xBC, false), (0xBE, false), (0xBA, false), (0xDE, false), (0xDB, false), (0xDD, false)];
    let marks = marks.into_iter().chain([(0x31, true), (0xBF, true), (0xBA, true), (0xDB, true), (0xDD, true)]);
    let marks: Vec<Press> = marks.map(|(vk, shift)| Press { vk, shift, ..ctrl_comma }).collect();
    for p in presses() {
        let mark = marks.iter().any(|m| (m.vk, m.shift, m.ctrl, m.caps) == (p.vk, p.shift, p.ctrl, p.caps));
        for proto in [17, 18, 19] {
            check((v(proto, empty, p, 'H', 'a') == Verdict::Named) == mark, "a mark that was sent at once, and no other key");
            if !mark {
                check(v(proto, empty, p, 'H', 'a') == Verdict::Failure, "Shift and a letter too");
                continue;
            }
            check(v(proto, empty, p, 'h', 'a') == Verdict::Named, "a mark that went into the composition");
            for (a, b) in [('H', 'A'), ('h', 'A'), ('H', 'x'), ('h', 'x'), ('H', 'X'), ('a', 'x')] {
                check(v(proto, empty, p, a, b) == Verdict::Failure, "only when the app gets the key and nothing is sent");
            }
            for row in [empty.replace("ctrl=1", "ctrl=0"), empty.replace("scheme=0", "scheme=1"), composing.to_string(), composing.replace("composition", "window"), composing.replace("composition", "syllable")] {
                check(v(proto, &row, p, 'H', 'a') == Verdict::Failure && v(proto, &row, p, 'h', 'a') == Verdict::Failure, "only with the setting, key scheme 0 and nothing typed");
            }
        }
        check(v(12, empty, p, 'H', 'a') == Verdict::Failure, "1.2.x has no such setting");
    }
    check(v(18, &empty.replace("ctrl=1", "ctrl=0"), ctrl_comma, 'h', 'a') == Verdict::Failure, "only with the setting on");
    check(v(18, &empty.replace("english=1", "english=0"), shift_a, 'h', 'a') == Verdict::Failure, "only with English on");
    // The three columns: Tab and →, where there is a window; not when something was sent.
    let window = composing.replace("composition", "window");
    let window_1 = window.replace("scheme=0", "scheme=1");
    let (tab, right) = (Press { vk: 0x09, ..plain }, Press { vk: 0x27, ..plain });
    check(v(12, &window_1, tab, 'h', 'n') == Verdict::Named && v(12, &window_1, tab, 'H', 'n') == Verdict::Failure, "Tab in a window");
    check(v(12, &window, tab, 'h', 'n') == Verdict::Failure, "no columns under key scheme 0");
    check(v(12, &window_1, right, 'h', 'n') == Verdict::Named && v(12, &window, right, 'h', 'n') == Verdict::Failure, "→ under key scheme 1");
    check(v(12, composing, tab, 'h', 'n') == Verdict::Failure && v(12, &composing.replace("layout=0", "layout=2"), tab, 'h', 'n') == Verdict::Named, "no window, no columns");
    check(v(12, &window_1.replace("layout=0", "layout=3"), tab, 'h', 'n') == Verdict::Failure, "nor in the window of Pinyin");
    // Shift and a letter in the window of key scheme 1, with English mixing on: eaten (rule 8m, K24). Every key under every release: these 26, with Caps Lock too
    // for the DLL that clears it, and no other.
    for p in presses() {
        let columns = !p.ctrl && matches!(p.vk, 0x09 | 0x27);
        let letter = p.shift && !p.ctrl && (0x41..=0x5A).contains(&p.vk);
        for proto in [12, 17, 18, 19] {
            let eaten = letter && (!p.caps || proto == 17);
            check((v(proto, &window_1, p, 'h', 'n') == Verdict::Named) == (columns || eaten), "the letters, Tab and →, and no other key");
            if columns || !letter {
                continue;
            }
            // Only from taken to nothing with no text: not when it goes to the app, is lost, or sent something.
            for (a, b) in [('h', 'a'), ('h', 'x'), ('H', 'n'), ('H', 'a'), ('a', 'n'), ('n', 'a'), ('n', 'x'), ('h', 'A')] {
                check(v(proto, &window_1, p, a, b) == Verdict::Failure, "a letter that is not just eaten");
            }
            // Only there: no other state, layout or key scheme, nor where no English run opens.
            let elsewhere = ["empty", "composition", "syllable"].map(|state| window_1.replace(" window", &format!(" {state}")));
            let other = [("scheme=1", "scheme=0"), ("layout=0", "layout=1"), ("layout=0", "layout=2"), ("layout=0", "layout=3"), ("english=1", "english=0"), ("abbr=0", "abbr=1")];
            for row in elsewhere.into_iter().chain(other.map(|(a, b)| window_1.replace(a, b))) {
                check(row != window_1 && v(proto, &row, p, 'h', 'n') == Verdict::Failure, "a letter anywhere else");
            }
        }
    }
}
