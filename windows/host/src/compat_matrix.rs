//! Released DLLs in front of a real core, for the tests of WIN-PROTO-COMPAT §6.1: what one makes of an answer, which keys it takes, and the matrix of every key
//! in every state under every setting. Built into the test binary, and by `testdata/compat/make_baseline.rs` into the released versions themselves, so
//! it uses only what all of them have.
use crate::frozen::{dll_1_2_1, dll_1_2_2, dll_1_3_0, dll_1_3_1, dll_1_3_2, v12, v17, v18, v19};
use crate::testkit::{check, chr, kind, Direct, Need, Snap};
use shanjie_win_proto::Key;
use std::collections::{BTreeMap, HashMap};

/// `Key::kind` of the keypad; 1.2.1 has no name for it.
const KIND_KEYPAD: u32 = 16;

/// What the DLL knows between two keys.
#[derive(Clone, Copy, Default)]
pub struct State {
    pub composing: bool,
    /// `candidate_selected >= 0`: a candidate window, or an entered prediction row.
    pub open: bool,
    pub page_keys: bool,
}

/// What is on the screen: the composition and the numbered candidates, `selected` highlighted (`-1`: none is shown).
#[derive(Clone, PartialEq)]
pub struct Shown {
    pub preedit: Vec<u16>,
    pub candidates: Vec<Vec<u16>>,
    pub selected: i32,
}

/// Where a key ends up. Upper case: the answer also sent text (`commit`).
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// The DLL takes it and the core handles it.
    Handled,
    /// As `Handled`, but nothing is sent and the screen stays as it was: to the user the key is dead.
    Nothing,
    /// The app gets it: the DLL lets it through, or types it itself.
    App,
    /// The DLL takes it, the core does not handle it, and nobody types it.
    Swallowed,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Cell {
    pub outcome: Outcome,
    pub sent: bool,
}

impl Cell {
    pub fn code(self) -> char {
        let c = match self.outcome {
            Outcome::Handled => 'h',
            Outcome::Nothing => 'n',
            Outcome::App => 'a',
            Outcome::Swallowed => 'x',
        };
        if self.sent {
            c.to_ascii_uppercase()
        } else {
            c
        }
    }

    pub fn of(c: char) -> Option<Cell> {
        let outcome = match c.to_ascii_lowercase() {
            'h' => Outcome::Handled,
            'n' => Outcome::Nothing,
            'a' => Outcome::App,
            'x' => Outcome::Swallowed,
            _ => return None,
        };
        Some(Cell { outcome, sent: c.is_ascii_uppercase() })
    }
}

#[derive(Clone, Copy)]
pub struct Press {
    pub vk: u32,
    pub shift: bool,
    pub ctrl: bool,
    pub caps: bool,
}

/// One released DLL holding one config. `degraded`: the host is of another build, so it runs `sanitize_mismatched_config` and `sanitize_mismatched_out`.
pub trait Dll: Send {
    /// The state after an answer; the frame is one the DLL accepts.
    fn state(&self, frame: &[u8]) -> State;
    fn shown(&self, frame: &[u8]) -> Shown;
    /// `OnTestKeyDown` in Chinese mode: the key for the host, or `None` when it goes to the app.
    fn key(&self, st: State, full_width: bool, p: Press) -> Option<Key>;
    /// `OnKeyDown` in an app that did not call `OnTestKeyDown` first, or does not mind its answer (Notepad of Windows 11): every key the DLL has a name for
    /// goes to the host.
    fn unasked_key(&self, st: State, p: Press) -> Option<Key>;
    /// What becomes of `p` once the host answered `frame`.
    fn outcome(&self, before: State, frame: &[u8], p: Press) -> Cell;
}

macro_rules! dll {
    ($name:ident, $dll:ident, $v:ident, $keypad:literal, |$vk:ident, $m:ident, $cfg:ident, $idle:ident| $route:expr, |$c:ident, $st:ident, $fw:ident, $k:ident| $eat:expr) => {
        struct $name {
            cfg: $v::ClientConfig,
            degraded: bool,
        }

        impl $name {
            fn open(config: &[u8], degraded: bool) -> Box<dyn Dll> {
                let Some((_, $v::ServerMsg::Config(cfg))) = $v::decode_server(config) else {
                    crate::testkit::fail("the released DLL reads the config")
                };
                Box::new($name { cfg: if degraded { $dll::sanitize_mismatched_config(cfg) } else { cfg }, degraded })
            }

            fn read(&self, frame: &[u8]) -> $v::Out {
                let Some((_, $v::ServerMsg::Out(mut o))) = $v::decode_server(frame) else {
                    crate::testkit::fail("the released DLL reads the answer")
                };
                check($v::out_ok(&o), "the released DLL accepts the answer");
                if self.degraded {
                    $dll::sanitize_mismatched_out(&mut o);
                    check($v::out_ok(&o), "the degraded answer is still valid");
                }
                o
            }

            fn mods(p: Press) -> $dll::Mods {
                $dll::Mods { shift: p.shift, ctrl: p.ctrl, caps: p.caps, ..$dll::Mods::default() }
            }
        }

        impl Dll for $name {
            fn state(&self, frame: &[u8]) -> State {
                let o = self.read(frame);
                State { composing: !o.preedit.is_empty(), open: o.candidate_selected >= 0, page_keys: $dll::page_keys_open(&o) }
            }

            fn shown(&self, frame: &[u8]) -> Shown {
                let o = self.read(frame);
                Shown { preedit: o.preedit, candidates: if o.candidate_selected >= 0 { o.candidates } else { vec![] }, selected: o.candidate_selected }
            }

            fn key(&self, $st: State, $fw: bool, p: Press) -> Option<Key> {
                let ($vk, $m, $cfg, $idle) = (p.vk, Self::mods(p), &self.cfg, !$st.composing && !$st.open);
                let $k = $dll::map_key($vk, $route, $st.page_keys)?;
                let $c = &self.cfg;
                $eat.then(|| Key { kind: $k.kind, ch: $k.ch, modifiers: $k.modifiers })
            }

            fn unasked_key(&self, $st: State, p: Press) -> Option<Key> {
                let ($vk, $m, $cfg, $idle) = (p.vk, Self::mods(p), &self.cfg, !$st.composing && !$st.open);
                // `$keypad`: with nothing typed `OnKeyDown` leaves the keypad to the app by itself.
                let k = $dll::map_key($vk, $route, $st.page_keys).filter(|k| !($keypad && $idle && k.kind == KIND_KEYPAD))?;
                Some(Key { kind: k.kind, ch: k.ch, modifiers: k.modifiers })
            }

            fn outcome(&self, before: State, frame: &[u8], p: Press) -> Cell {
                let o = self.read(frame);
                let outcome = if o.handled {
                    Outcome::Handled
                } else if $dll::passthrough_commit_char(before.composing || before.open, &o, p.vk, Self::mods(p)).is_some() {
                    Outcome::App
                } else {
                    Outcome::Swallowed
                };
                Cell { outcome, sent: !o.commit.is_empty() }
            }
        }
    };
}

// `decide_test_key_down` of each version's `tip.rs`, in Chinese mode with a live connection. Up to 1.3.0 a key while composing is judged by the default
// config. 1.3.1 and later settle a composition themselves on Ctrl+A, before any of this; they do so with any host, so the matrix leaves it out. 1.3.2 routes its
// keys as 1.3.1 does; its keypad takes keys only while it is open, or on Ctrl+Alt+`,`, which is not in the matrix.
dll!(Dll121, dll_1_2_1, v12, false, |_vk, m, _cfg, _idle| m, |c, st, _fw, k| if st.composing || st.open {
    dll_1_2_1::may_eat(&v12_default(), true, st.open, k)
} else {
    dll_1_2_1::may_eat(c, false, false, k)
});
dll!(Dll122, dll_1_2_2, v12, true, |_vk, m, _cfg, _idle| m, |c, st, _fw, k| if st.composing || st.open {
    dll_1_2_2::may_eat(&v12_default(), true, st.open, k)
} else {
    dll_1_2_2::may_eat(c, false, false, k)
});
dll!(Dll130, dll_1_3_0, v17, true, |vk, m, cfg, idle| dll_1_3_0::route_caps(vk, m, Some(cfg.key_scheme), false, idle), |c, st, _fw, k| if st.composing || st.open {
    dll_1_3_0::may_eat(&v17_default(), true, st.open, k)
} else {
    dll_1_3_0::may_eat(c, false, false, k)
});
dll!(Dll131, dll_1_3_1, v18, true, |vk, m, cfg, idle| dll_1_3_1::route_caps(vk, m, Some(cfg.key_scheme), false, idle), |c, st, fw, k| dll_1_3_1::may_eat_in_mode(
    c,
    st.composing || st.open,
    st.open,
    fw,
    false,
    k
));
dll!(Dll132, dll_1_3_2, v19, true, |vk, m, cfg, idle| dll_1_3_2::route_caps(vk, m, Some(cfg.key_scheme), false, idle), |c, st, fw, k| dll_1_3_2::may_eat_in_mode(
    c,
    st.composing || st.open,
    st.open,
    fw,
    false,
    k
));

/// `ClientConfig::default()` of 1.2.x.
fn v12_default() -> v12::ClientConfig {
    v12::ClientConfig {
        config_gen: 0,
        key_scheme: 1,
        layout: 0,
        punct_layout: 0,
        half_punct_mask: 0,
        english: true,
        shift_toggle: true,
        shift_side: 0,
        cjk_spacing: false,
        prediction: true,
        browser_first_syllable: false,
        abbreviation: false,
        candidate_vertical: true,
        profile_mode: 0,
        diag_log: true,
        rerank_levels_mask: 0,
        learning_status_flags: 1,
        demote_sensitive: true,
        rerank: true,
        loaded_packs_mask: 0,
        app_chat_state: 0,
        update_avail: (0, 0, 0),
        candidate_size: 0,
    }
}

/// `ClientConfig::default()` of 1.3.0.
fn v17_default() -> v17::ClientConfig {
    v17::ClientConfig {
        config_gen: 0,
        key_scheme: 1,
        layout: 0,
        punct_layout: 0,
        half_punct_mask: 0,
        english: true,
        shift_toggle: true,
        shift_side: 0,
        cjk_spacing: false,
        prediction: true,
        browser_first_syllable: false,
        abbreviation: false,
        candidate_vertical: true,
        profile_mode: 0,
        diag_log: true,
        rerank_levels_mask: 0,
        learning_status_flags: 1,
        demote_sensitive: true,
        rerank: true,
        loaded_packs_mask: 0,
        app_chat_state: 0,
        update_avail: (0, 0, 0),
        candidate_size: 0,
        ctrl_punct: false,
        space_behavior: 0,
        simplified_output: false,
    }
}

/// A released DLL with its own baseline (1.2.0 has the source of 1.2.1).
pub struct Release {
    pub tag: &'static str,
    pub proto: u16,
    pub open: fn(config: &[u8], degraded: bool) -> Box<dyn Dll>,
}

pub const RELEASES: [Release; 5] = [
    Release { tag: "v1.2.1", proto: 12, open: Dll121::open },
    Release { tag: "v1.2.2", proto: 12, open: Dll122::open },
    Release { tag: "v1.3.0", proto: 17, open: Dll130::open },
    Release { tag: "v1.3.1", proto: 18, open: Dll131::open },
    Release { tag: "v1.3.2", proto: 19, open: Dll132::open },
];

// ---- the matrix ----

/// One set of settings: those of `may_eat_matches_the_core_in_both_schemes` (`tests.rs`) that the released version also has. The rest is `Settings::default()`.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Case {
    pub scheme: u8,
    pub layout: u8,
    pub punct_layout: u8,
    /// `HalfPunctMask`; `HalfPunct` is on when it is not 0.
    pub half_punct: u32,
    pub english: bool,
    pub abbreviation: bool,
    pub ctrl_punct: bool,
}

/// The DLLs of 1.3.1 and later know the full-width state (`compat::WireVer::knows_full_width`, which the released versions do not have).
pub const fn shows_full_width(proto: u16) -> bool {
    proto >= 18
}

pub fn cases(proto: u16) -> Vec<Case> {
    let mut v = Vec::new();
    for scheme in [0u8, 1] {
        for layout in 0u8..4 {
            let base = Case { scheme, layout, punct_layout: 0, half_punct: 0, english: true, abbreviation: false, ctrl_punct: false };
            for punct_layout in [0u8, 1, 3] {
                for half_punct in [0u32, 0x0060_99FF, 0x07FF_FFFF] {
                    v.push(Case { punct_layout, half_punct, ..base });
                }
            }
            for english in [false, true] {
                for abbreviation in [false, true] {
                    v.push(Case { english, abbreviation, ..base });
                }
            }
            v.push(Case { ctrl_punct: scheme == 0, ..base });
        }
    }
    v.retain(|c| proto >= 17 || (c.punct_layout != 3 && !c.ctrl_punct));
    v.sort();
    v.dedup();
    v
}

/// The part of the matrix Windows runs, where the host's tests take several times as long: a case, with the full-width state on or off. All states and
/// all keys of it run. Every key scheme and layout with a setting that all versions have, the Ctrl marks on two layouts (one where a mark joins the
/// composition, one where it is sent at once), and the full-width state (1.3.1 and later) under both key schemes.
pub fn sampled(c: Case, full_width: bool) -> bool {
    let base = Case { scheme: c.scheme, layout: c.layout, punct_layout: 0, half_punct: 0, english: true, abbreviation: false, ctrl_punct: false };
    let common = match (c.scheme, c.layout) {
        (0, 1) => Case { punct_layout: 1, half_punct: 0x0060_99FF, ..base },
        (0, 3) => Case { punct_layout: 1, half_punct: 0x07FF_FFFF, ..base },
        (1, 0) => Case { english: false, abbreviation: true, ..base },
        (1, 1) => Case { half_punct: 0x07FF_FFFF, ..base },
        (1, 2) => Case { abbreviation: true, ..base },
        (1, 3) => Case { english: false, ..base },
        _ => base,
    };
    let marks = c.scheme == 0 && matches!(c.layout, 0 | 2) && c == Case { ctrl_punct: true, ..base };
    if full_width {
        (marks && c.layout == 2) || (c.scheme == 1 && c.layout == 0 && c == common)
    } else {
        marks || c == common
    }
}

pub const STATES: [&str; 4] = ["empty", "syllable", "composition", "window"];

/// The keys that lead to a state: ㄋ, 你 (你好 on the Pinyin-like layouts), and its candidate window.
fn state_keys(layout: u8, state: usize) -> Vec<Key> {
    let word = ["su3", "ne3", "nihk", "nihao"][layout as usize];
    match state {
        0 => vec![],
        1 => word.chars().take(1).map(chr).collect(),
        2 => word.chars().map(chr).collect(),
        _ => word.chars().map(chr).chain([kind(10)]).collect(),
    }
}

/// Every virtual key of the existing key tests, and the whole keypad, with every Shift, Ctrl and Caps Lock combination.
pub fn presses() -> Vec<Press> {
    let mut vks: Vec<u32> = vec![0x20, 0x0D, 0x08, 0x2E, 0x1B, 0x25, 0x27, 0x26, 0x28, 0x24, 0x23, 0x09, 0x21, 0x22, 0x70, 0x10, 0x11, 0x12, 0xE5];
    vks.extend(0x60..=0x6F);
    vks.extend(0x30..=0x39);
    vks.extend(0x41..=0x5A);
    vks.extend([0xBA, 0xBF, 0xC0, 0xDB, 0xDC, 0xDD, 0xDE, 0xBB, 0xBD, 0xBC, 0xBE]);
    vks.into_iter().flat_map(|vk| (0..8u32).map(move |b| Press { vk, shift: b & 1 != 0, ctrl: b & 2 != 0, caps: b & 4 != 0 })).collect()
}

/// `asked`: the app calls `OnTestKeyDown` first and minds its answer (`Dll::key`); without it, `Dll::unasked_key`.
pub fn row_name(c: Case, full_width: bool, asked: bool, state: usize) -> String {
    format!(
        "scheme={} layout={} punct={} half={:07x} english={} abbr={} ctrl={} full={} asked={} {}",
        c.scheme,
        c.layout,
        c.punct_layout,
        c.half_punct,
        u8::from(c.english),
        u8::from(c.abbreviation),
        u8::from(c.ctrl_punct),
        u8::from(full_width),
        u8::from(asked),
        STATES[state]
    )
}

/// The host side of a matrix: which core, and what it puts on the wire.
pub struct Host<'a> {
    /// The core with the settings of a case, as a DLL of this protocol has it.
    pub core: &'a (dyn Fn(Case, u16) -> Direct + Sync),
    /// The `Config` frame for a DLL of this protocol.
    pub config: &'a (dyn Fn(Case, u16) -> Vec<u8> + Sync),
    /// The `Out` frame of an answer of the core.
    pub out: &'a (dyn Fn(&Snap, u16) -> Vec<u8> + Sync),
    pub set_full_width: &'a (dyn Fn(&Direct, bool) + Sync),
    pub degraded: bool,
}

pub type Rows = BTreeMap<String, Vec<Cell>>;

/// The matrices of `releases` (indexes into `RELEASES`) with `host`, one per release.
#[allow(dead_code)] // called by make_baseline.rs only
pub fn matrices(host: &Host, releases: &[usize], threads: usize) -> Vec<Rows> {
    matrices_where(host, releases, threads, |_, _| true)
}

/// The part of the matrices with a case and full-width state that `pick` takes. The core runs a key once for all releases it treats alike.
pub fn matrices_where(host: &Host, releases: &[usize], threads: usize, pick: fn(Case, bool) -> bool) -> Vec<Rows> {
    let all: Vec<Case> = {
        let mut v: Vec<Case> = releases.iter().flat_map(|r| cases(RELEASES[*r].proto)).collect();
        v.sort();
        v.dedup();
        v.retain(|c| pick(*c, false) || pick(*c, true));
        v
    };
    let presses = presses();
    let next = std::sync::atomic::AtomicUsize::new(0);
    let out = std::sync::Mutex::new(releases.iter().map(|_| Rows::new()).collect::<Vec<_>>());
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| loop {
                let Some(case) = all.get(next.fetch_add(1, std::sync::atomic::Ordering::SeqCst)).copied() else { return };
                // The full-width state is all the core treats two old protocols differently for.
                for shows in [false, true] {
                    let alike: Vec<(usize, usize)> = releases.iter().copied().enumerate().filter(|(_, r)| shows_full_width(RELEASES[*r].proto) == shows).collect();
                    let rows = case_rows(host, &alike, case, &presses, pick);
                    let mut out = out.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                    for (r, name, cells) in rows {
                        out[r].insert(name, cells);
                    }
                }
            });
        }
    });
    out.into_inner().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The rows of one case for one release.
pub fn matrix_of(host: &Host, release: usize, case: Case) -> Rows {
    case_rows(host, &[(0, release)], case, &presses(), |_, _| true).into_iter().map(|(_, name, cells)| (name, cells)).collect()
}

/// Whether the answer to a key leaves the user with what there was before it: nothing sent, the same composition, cursor and window. `before` is `None` for
/// nothing at all. A prediction row that is only shown (`selected < 0`) does not count.
fn nothing_happened(before: Option<&Snap>, after: &Snap) -> bool {
    let window = |s: &Snap| (s.selected >= 0).then(|| (s.selected, s.first, s.columns, s.candidates.clone()));
    after.commit.is_empty()
        && match before {
            None => after.preedit.is_empty() && window(after).is_none(),
            Some(b) => (&b.preedit, b.cursor, window(b)) == (&after.preedit, after.cursor, window(after)),
        }
}

/// `releases`: where the caller wants the rows, and the index into `RELEASES`.
fn case_rows(host: &Host, releases: &[(usize, usize)], case: Case, presses: &[Press], pick: fn(Case, bool) -> bool) -> Vec<(usize, String, Vec<Cell>)> {
    let has: Vec<(usize, usize)> = releases.iter().copied().filter(|(_, r)| cases(RELEASES[*r].proto).contains(&case)).collect();
    let Some((_, first)) = has.first() else { return Vec::new() };
    let core = (host.core)(case, RELEASES[*first].proto);
    let dlls: Vec<(usize, u16, Box<dyn Dll>)> = has
        .iter()
        .map(|(i, r)| {
            let r = &RELEASES[*r];
            (*i, r.proto, (r.open)(&(host.config)(case, r.proto), host.degraded))
        })
        .collect();
    let mut rows = Vec::new();
    for full_width in [false, true].into_iter().filter(|f| pick(case, *f)) {
        for state in 0..STATES.len() {
            let keys = state_keys(case.layout, state);
            let prepare = || {
                core.reset();
                (host.set_full_width)(&core, false);
                let last = keys.iter().map(|k| core.key(*k)).last();
                if full_width {
                    (host.set_full_width)(&core, true);
                }
                last
            };
            let ready = prepare();
            // The Pinyin-like layouts show their candidate bar from the first key on, so only the last state says whether a window is open.
            check(ready.as_ref().is_none_or(|s| !s.preedit.is_empty() && (state != 3 || s.selected >= 0)), "the keys lead to the state");
            // One answer per key the core is asked: the DLLs differ in which keys they ask, not in what the core says.
            let mut answers: HashMap<(u32, u32, u32), Snap> = HashMap::new();
            for (i, proto, dll) in &dlls {
                if full_width && !shows_full_width(*proto) {
                    continue;
                }
                let before = ready.as_ref().map_or_else(State::default, |s| dll.state(&(host.out)(s, *proto)));
                for asked in [true, false] {
                    let cells = presses
                        .iter()
                        .map(|p| match if asked { dll.key(before, full_width, *p) } else { dll.unasked_key(before, *p) } {
                            None => Cell { outcome: Outcome::App, sent: false },
                            Some(k) => {
                                let snap = answers.entry((k.kind, k.ch, k.modifiers)).or_insert_with(|| {
                                    prepare();
                                    core.key(k)
                                });
                                let mut cell = dll.outcome(before, &(host.out)(snap, *proto), *p);
                                match cell.outcome {
                                    Outcome::Handled if nothing_happened(ready.as_ref(), snap) => cell.outcome = Outcome::Nothing,
                                    // The app never heard that the DLL wanted the key, so what `OnKeyDown` does not take it types.
                                    Outcome::Swallowed if !asked => cell.outcome = Outcome::App,
                                    _ => {}
                                }
                                cell
                            }
                        })
                        .collect();
                    rows.push((*i, row_name(case, full_width, asked, state), cells));
                }
            }
        }
    }
    rows
}

// ---- the baseline files ----

pub fn fnv1a(b: &[u8]) -> u64 {
    b.iter().fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3))
}

/// A row is its name, a tab, and its cells in the order of `presses`, each letter followed by how often it repeats (nothing for once).
#[allow(dead_code)] // called by make_baseline.rs only
pub fn write_rows(rows: &Rows) -> String {
    let mut s = String::new();
    for (name, cells) in rows {
        s.push_str(name);
        s.push('\t');
        let mut i = 0;
        while i < cells.len() {
            let n = cells[i..].iter().take_while(|c| **c == cells[i]).count();
            s.push(cells[i].code());
            if n > 1 {
                s.push_str(&n.to_string());
            }
            i += n;
        }
        s.push('\n');
    }
    s
}

pub fn read_rows(body: &str) -> Rows {
    let mut rows = Rows::new();
    for line in body.lines() {
        let (name, code) = line.split_once('\t').need("a row has a name and cells");
        let mut cells = Vec::new();
        let mut it = code.chars().peekable();
        while let Some(c) = it.next() {
            let cell = Cell::of(c).need("a cell letter");
            let mut n = 0usize;
            while let Some(d) = it.peek().and_then(|d| d.to_digit(10)) {
                n = n * 10 + d as usize;
                it.next();
            }
            cells.extend(std::iter::repeat_n(cell, n.max(1)));
        }
        check(rows.insert(name.to_string(), cells).is_none(), "a row is there once");
    }
    rows
}
