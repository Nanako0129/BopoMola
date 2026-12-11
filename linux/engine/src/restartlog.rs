//! The restart diagnostics (LINUX-C2S-HEAL step 0, #348; docs/spec/linux.md §2.1, §5): three fixed-word lines that tell which
//! way a restarted worker loses keys to the app: models not loaded yet (`NotReady`), the engine lock taken (`Busy`), the core
//! not handling the key, or ibus-daemon not routing keys to our engine objects at all. The worker writes them through the same
//! path as the reselection line (stderr, and one non-blocking datagram to the journal, dropped on failure).
//!
//! Only fixed English and decimal numbers: no key value, keycode, modifier, preedit, candidate, privacy level, password-field
//! flag or per-key time. Counts are presence only (`0` or `1+`): a graded count would leak the length of what was typed in a
//! password field the gate does not recognise (an autofocused field sends only `(0, 0)`, docs/spec/linux.md §7). Keys the
//! password/PIN gate passes to the app and keys `map_key` drops (every release included) never reach the core, so they are
//! never counted and never make a `first=key` line. Pure: tested without a bus.

use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

/// Object lines and key answers are noted only this long after the restarted worker joined the bus; the `keys` line is written
/// once when it ends.
pub const WINDOW: Duration = Duration::from_secs(30);
/// At most this many engine objects get object lines.
pub const MAX_OBJECTS: usize = 8;

/// The first event of each kind an engine object gets. `FocusInId` counts as `FocusIn`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum First {
    FocusIn,
    Enable,
    /// A key that passed the gate and `map_key` and is sent into the core.
    Key,
}

impl First {
    fn token(self) -> &'static str {
        match self {
            First::FocusIn => "focus_in",
            First::Enable => "enable",
            First::Key => "key",
        }
    }
    fn bit(self) -> u8 {
        match self {
            First::FocusIn => 1,
            First::Enable => 2,
            First::Key => 4,
        }
    }
}

/// The core's answer to a call that went into it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Answered {
    Handled,
    NotReady,
    Busy,
    /// `Out` with `handled == false`: the key went to the app.
    Unhandled,
}

/// `ready` line: models loaded and warmed. `ms` from joining the bus (0 when ready before joining).
pub fn ready_line(ms: u128, restarted: bool) -> String {
    format!("bopomola-engine: ready ms={ms} restarted={}", u8::from(restarted))
}

fn presence(seen: bool) -> &'static str {
    if seen {
        "1+"
    } else {
        "0"
    }
}

/// One worker's diagnostics state. A first-start worker (`restarted == false`) notes nothing and writes no object or keys line.
pub struct Diag {
    restarted: bool,
    /// (object number, `First` bits already written); the first `n` entries are used.
    objects: [(u64, u8); MAX_OBJECTS],
    n: usize,
    notready: bool,
    busy: bool,
    unhandled: bool,
    keys_written: bool,
}

impl Diag {
    pub const fn new(restarted: bool) -> Diag {
        Diag { restarted, objects: [(0, 0); MAX_OBJECTS], n: 0, notready: false, busy: false, unhandled: false, keys_written: false }
    }

    /// The object line for `kind` on object `obj`, `since` joining the bus: only in a restarted worker, inside `WINDOW`, for the
    /// first `MAX_OBJECTS` objects, once per kind per object.
    pub fn first(&mut self, obj: u64, kind: First, since: Duration) -> Option<String> {
        if !self.restarted || since >= WINDOW {
            return None;
        }
        let i = match self.objects[..self.n].iter().position(|(o, _)| *o == obj) {
            Some(i) => i,
            None if self.n < MAX_OBJECTS => {
                self.objects[self.n] = (obj, 0);
                self.n += 1;
                self.n - 1
            }
            None => return None,
        };
        let bits = &mut self.objects[i].1;
        if *bits & kind.bit() != 0 {
            return None;
        }
        *bits |= kind.bit();
        Some(format!("bopomola-engine: obj={obj} first={} ms={}", kind.token(), since.as_millis()))
    }

    /// Notes one answer of a call into the core, `since` joining the bus (only in a restarted worker, inside `WINDOW`, before the
    /// keys line).
    pub fn answered(&mut self, a: Answered, since: Duration) {
        if !self.restarted || since >= WINDOW || self.keys_written {
            return;
        }
        match a {
            Answered::Handled => {}
            Answered::NotReady => self.notready = true,
            Answered::Busy => self.busy = true,
            Answered::Unhandled => self.unhandled = true,
        }
    }

    /// The `keys` line, once, in a restarted worker; `None` afterwards and in a first-start worker.
    pub fn keys_line(&mut self) -> Option<String> {
        if !self.restarted || self.keys_written {
            return None;
        }
        self.keys_written = true;
        Some(format!("bopomola-engine: keys notready={} busy={} unhandled={}", presence(self.notready), presence(self.busy), presence(self.unhandled)))
    }
}

pub fn lock(d: &Mutex<Diag>) -> MutexGuard<'_, Diag> {
    d.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One key on the way into `engine::key_with_context_and_auth` (`ProcessKeyEvent`, `CursorUp`, `CursorDown`). `passthrough`
/// (the password/PIN gate) and a `key` of `None` (`map_key`: releases, Alt, keys off the table) return `None` before anything
/// is noted or the core is called. Otherwise the object's `first=key` line goes to `record`, `core` runs, and its answer is
/// noted. The lock is not held while the core runs.
#[allow(clippy::too_many_arguments)]
pub fn send_key<K, A>(
    diag: &Mutex<Diag>,
    obj: u64,
    since: Duration,
    passthrough: bool,
    key: impl FnOnce() -> Option<K>,
    core: impl FnOnce(K) -> A,
    answered: impl FnOnce(&A) -> Answered,
    mut record: impl FnMut(String),
) -> Option<A> {
    if passthrough {
        return None;
    }
    let k = key()?;
    let line = lock(diag).first(obj, First::Key, since);
    if let Some(l) = line {
        record(l);
    }
    let a = core(k);
    lock(diag).answered(answered(&a), since);
    Some(a)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys;
    use crate::privacy::{Gate, PURPOSE_PASSWORD, PURPOSE_PIN};

    /// A piece of an anchored line pattern: the test-only stand-in for a regex (no regex dependency in this crate).
    enum P {
        Lit(&'static str),
        /// `[0-9]+`
        Digits,
        /// `(a|b|...)`
        Alt(&'static [&'static str]),
    }

    fn matches(line: &str, pat: &[P]) -> bool {
        let mut rest = line;
        for p in pat {
            rest = match p {
                P::Lit(s) => match rest.strip_prefix(s) {
                    Some(r) => r,
                    None => return false,
                },
                P::Digits => {
                    let n = rest.bytes().take_while(u8::is_ascii_digit).count();
                    if n == 0 {
                        return false;
                    }
                    &rest[n..]
                }
                // Longest alternative first, as a backtracking regex would find the full-line match.
                P::Alt(alts) => {
                    let mut hit = None;
                    for a in alts.iter() {
                        if let Some(r) = rest.strip_prefix(a) {
                            if hit.is_none_or(|h: &str| r.len() < h.len()) {
                                hit = Some(r);
                            }
                        }
                    }
                    match hit {
                        Some(r) => r,
                        None => return false,
                    }
                }
            };
        }
        rest.is_empty()
    }

    /// `^bopomola-engine: ready ms=[0-9]+ restarted=[01]$`
    const READY: &[P] = &[P::Lit("bopomola-engine: ready ms="), P::Digits, P::Lit(" restarted="), P::Alt(&["0", "1"])];
    /// `^bopomola-engine: obj=[0-9]+ first=(focus_in|enable|key) ms=[0-9]+$`
    const OBJ: &[P] = &[P::Lit("bopomola-engine: obj="), P::Digits, P::Lit(" first="), P::Alt(&["focus_in", "enable", "key"]), P::Lit(" ms="), P::Digits];
    /// `^bopomola-engine: keys notready=(0|1\+) busy=(0|1\+) unhandled=(0|1\+)$`
    const KEYS: &[P] = &[
        P::Lit("bopomola-engine: keys notready="),
        P::Alt(&["0", "1+"]),
        P::Lit(" busy="),
        P::Alt(&["0", "1+"]),
        P::Lit(" unhandled="),
        P::Alt(&["0", "1+"]),
    ];

    fn any_kind(line: &str) -> bool {
        matches(line, READY) || matches(line, OBJ) || matches(line, KEYS)
    }

    const S: Duration = Duration::from_secs(1);

    /// Sends one key through `send_key` with a core that answers `a`; returns whether the core was called.
    fn key(d: &Mutex<Diag>, obj: u64, gate: &Gate, mapped: Option<u32>, a: Answered, lines: &mut Vec<String>) -> bool {
        let mut called = false;
        send_key(
            d,
            obj,
            S,
            gate.passthrough(),
            || mapped,
            |_| {
                called = true;
                a
            },
            |a| *a,
            |l| lines.push(l),
        );
        called
    }

    #[test]
    fn the_patterns_reject_near_misses() {
        assert!(matches("bopomola-engine: ready ms=0 restarted=1", READY));
        for bad in ["bopomola-engine: ready ms= restarted=1", "bopomola-engine: ready ms=1 restarted=2", "bopomola-engine: ready ms=1 restarted=1 ", "x bopomola-engine: ready ms=1 restarted=1"] {
            assert!(!matches(bad, READY), "{bad}");
        }
        assert!(!matches("bopomola-engine: obj=1 first=focus ms=1", OBJ));
        assert!(!matches("bopomola-engine: obj=-1 first=key ms=1", OBJ));
        assert!(!matches("bopomola-engine: keys notready=2 busy=0 unhandled=0", KEYS));
        assert!(!matches("bopomola-engine: keys notready=1+ busy=0 unhandled=10+", KEYS));
    }

    #[test]
    fn every_line_matches_its_pattern() {
        assert!(matches(&ready_line(1234, true), READY));
        assert!(matches(&ready_line(0, false), READY));
        let mut d = Diag::new(true);
        for (kind, at) in [(First::FocusIn, 0), (First::Enable, 17), (First::Key, 29_999)] {
            let l = d.first(42, kind, Duration::from_millis(at)).unwrap();
            assert!(matches(&l, OBJ), "{l}");
        }
        assert_eq!(d.keys_line().as_deref(), Some("bopomola-engine: keys notready=0 busy=0 unhandled=0"));
        let mut d = Diag::new(true);
        d.answered(Answered::NotReady, S);
        d.answered(Answered::Busy, S);
        d.answered(Answered::Unhandled, S);
        let l = d.keys_line().unwrap();
        assert_eq!(l, "bopomola-engine: keys notready=1+ busy=1+ unhandled=1+");
        assert!(matches(&l, KEYS));
    }

    #[test]
    fn gate_and_unmapped_keys_are_never_counted() {
        let d = Mutex::new(Diag::new(true));
        let mut lines = Vec::new();
        for purpose in [PURPOSE_PASSWORD, PURPOSE_PIN] {
            let mut gate = Gate::default();
            gate.set_content_type(purpose, 0, false);
            for a in [Answered::NotReady, Answered::Busy, Answered::Unhandled] {
                assert!(!key(&d, 1, &gate, Some(35), a, &mut lines), "the core never sees a gated key");
            }
        }
        // map_key drops releases (and Alt, keys off the table): never counted either.
        let normal = Gate::default();
        let release = keys::map_key(u32::from('h'), 35, keys::IBUS_RELEASE_MASK, false).map(|k| k.kind);
        assert!(release.is_none());
        for a in [Answered::NotReady, Answered::Busy, Answered::Unhandled] {
            assert!(!key(&d, 2, &normal, release, a, &mut lines));
        }
        assert!(lines.is_empty(), "no first=key line: {lines:?}");
        assert_eq!(lock(&d).keys_line().as_deref(), Some("bopomola-engine: keys notready=0 busy=0 unhandled=0"));
    }

    #[test]
    fn twenty_keys_in_a_free_form_field_read_at_most_one_plus() {
        let d = Mutex::new(Diag::new(true));
        let mut gate = Gate::default();
        gate.set_content_type(0, 0, false);
        let mut lines = Vec::new();
        let kinds = [Answered::NotReady, Answered::Busy, Answered::Unhandled, Answered::Handled];
        for i in 0..20 {
            assert!(key(&d, 3, &gate, Some(35), kinds[i % kinds.len()], &mut lines));
        }
        assert_eq!(lines, ["bopomola-engine: obj=3 first=key ms=1000"], "one first=key for the object");
        let l = lock(&d).keys_line().unwrap();
        assert_eq!(l, "bopomola-engine: keys notready=1+ busy=1+ unhandled=1+");
        assert!(matches(&l, KEYS));
        assert_eq!(lock(&d).keys_line(), None, "written once");
    }

    #[test]
    fn at_most_eight_objects_three_lines_each() {
        let mut d = Diag::new(true);
        let mut lines = Vec::new();
        for _ in 0..3 {
            for obj in 1..=20u64 {
                for kind in [First::FocusIn, First::Enable, First::Key] {
                    lines.extend(d.first(obj, kind, S));
                }
            }
        }
        assert_eq!(lines.len(), MAX_OBJECTS * 3);
        assert!(lines.iter().all(|l| matches(l, OBJ)));
        assert!(lines.iter().all(|l| !l.contains("obj=9 ")), "the ninth object gets no line");
    }

    #[test]
    fn object_lines_and_counts_only_inside_the_window() {
        let mut d = Diag::new(true);
        assert_eq!(d.first(1, First::FocusIn, WINDOW), None);
        d.answered(Answered::Busy, WINDOW);
        assert_eq!(d.keys_line().as_deref(), Some("bopomola-engine: keys notready=0 busy=0 unhandled=0"));
        d.answered(Answered::Busy, S); // after the keys line: not noted
        assert_eq!(d.keys_line(), None);
    }

    #[test]
    fn a_first_start_worker_writes_no_object_or_keys_line() {
        let d = Mutex::new(Diag::new(false));
        let mut lines = Vec::new();
        for obj in 1..=3u64 {
            lines.extend(lock(&d).first(obj, First::FocusIn, S));
            lines.extend(lock(&d).first(obj, First::Enable, S));
            assert!(key(&d, obj, &Gate::default(), Some(35), Answered::NotReady, &mut lines), "keys still reach the core");
        }
        assert!(lines.is_empty());
        assert_eq!(lock(&d).keys_line(), None);
        assert!(any_kind(&ready_line(5, false)), "the ready line is written on the first start too");
    }
}
