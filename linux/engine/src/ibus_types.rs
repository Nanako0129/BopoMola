//! IBus serialised objects as D-Bus values (LINUX-C1 §2.2 item 4). IBus sends every object as a variant holding a struct whose first
//! field is the type name and second an `a{sv}` of attachments: `IBusText` is `(sa{sv}sv)` with the attribute list in the last
//! variant, `IBusAttrList` is `(sa{sv}av)`, `IBusAttribute` is `(sa{sv}uuuu)`, `IBusLookupTable` is `(sa{sv}uubbiavav)`, `IBusProperty` is
//! `(sa{sv}suvsvbbuvv)` (key, type, label, icon, tooltip, sensitive, visible, state, sub-properties, symbol) and `IBusPropList` is `(sa{sv}av)`.
//! Nothing here derives `Debug`: the values carry typed text (R2).

use shanjie_win_proto::Out;
use std::borrow::Cow;
use std::collections::HashMap;
use zbus::zvariant::{Structure, StructureBuilder, Value};

/// `IBUS_ATTR_TYPE_UNDERLINE`, `IBUS_ATTR_UNDERLINE_SINGLE` and `IBUS_ATTR_UNDERLINE_DOUBLE`.
pub const ATTR_TYPE_UNDERLINE: u32 = 1;
pub const ATTR_UNDERLINE_SINGLE: u32 = 1;
pub const ATTR_UNDERLINE_DOUBLE: u32 = 2;
/// `IBUS_ATTR_TYPE_HINT` (IBus 1.5.33 and later) and the `IBusAttrPreedit` values used with it.
pub const ATTR_TYPE_HINT: u32 = 4;
pub const ATTR_PREEDIT_WHOLE: u32 = 1;
pub const ATTR_PREEDIT_SELECTION: u32 = 2;
/// The first IBus version with `IBUS_ATTR_TYPE_HINT`; older daemons get the underline only (docs/spec/linux.md §2).
pub const TYPE_HINT_MIN_VERSION: (u32, u32, u32) = (1, 5, 33);
/// Keys of the engine properties (`IBusProperty.key`).
pub const PROP_INPUT_MODE: &str = "InputMode";
pub const PROP_FULL_WIDTH: &str = "FullWidth";
pub const PROP_SIMPLIFIED_OUTPUT: &str = "SimplifiedOutput";
/// `IBusPropType` NORMAL (clicking sends `PropertyActivate`) and TOGGLE.
pub const PROP_TYPE_NORMAL: u32 = 0;
pub const PROP_TYPE_TOGGLE: u32 = 1;
/// `IBusPropState` UNCHECKED and CHECKED.
pub const PROP_STATE_UNCHECKED: u32 = 0;
pub const PROP_STATE_CHECKED: u32 = 1;
/// The label of the first cell of the passive prediction row: the Tab key glyph (docs/spec/prediction.md §8).
pub const PASSIVE_FIRST_LABEL: &str = "\u{21e5}";
/// The label of a cell that no key picks. Not an empty text: GNOME Shell draws a label of its own for one (1-9, 0, a-f).
pub const NO_LABEL: &str = " ";
/// The cells of one row of the candidates (one column of an expanded vertical window), and the most cells one table has. GNOME Shell draws 16 at most: a
/// cursor on a later one makes its candidate window throw at every update from then on, until the Shell is restarted.
pub const ROW: usize = 9;
/// `IBusOrientation`.
pub const ORIENTATION_HORIZONTAL: i32 = 0;
pub const ORIENTATION_VERTICAL: i32 = 1;
/// `IBusPreeditFocusMode`: on focus out IBus commits the shown preedit itself (the core's reset mode 0: typed zhuyin never vanishes).
pub const PREEDIT_COMMIT: u32 = 1;

fn no_attachments() -> HashMap<String, Value<'static>> {
    HashMap::new()
}

fn attribute(kind: u32, value: u32, start: u32, end: u32) -> Value<'static> {
    let s = StructureBuilder::new()
        .add_field("IBusAttribute".to_string())
        .add_field(no_attachments())
        .add_field(kind)
        .add_field(value)
        .add_field(start)
        .add_field(end)
        .build()
        .expect("IBusAttribute has fields");
    Value::new(Value::from(s))
}

fn text_struct(s: &str, attrs: Vec<Value<'static>>) -> Structure<'static> {
    let list = StructureBuilder::new()
        .add_field("IBusAttrList".to_string())
        .add_field(no_attachments())
        .add_field(attrs)
        .build()
        .expect("IBusAttrList has fields");
    StructureBuilder::new()
        .add_field("IBusText".to_string())
        .add_field(no_attachments())
        .add_field(s.to_string())
        // add_field already wraps a Value in one variant: wrapping here too made it v(v(...)), which ibus-daemon rejects.
        .add_field(Value::from(list))
        .build()
        .expect("IBusText has fields")
}

fn variant(s: Structure<'static>) -> Value<'static> {
    Value::new(Value::from(s))
}

/// An `IBusText` variant. `underline_chars`: underline the whole text (`[0, len)` in characters) when true.
pub fn text(s: &str, underline_chars: bool) -> Value<'static> {
    let attrs: Vec<Value<'static>> = if underline_chars && !s.is_empty() {
        vec![attribute(ATTR_TYPE_UNDERLINE, ATTR_UNDERLINE_SINGLE, 0, s.chars().count() as u32)]
    } else {
        Vec::new()
    };
    variant(text_struct(s, attrs))
}

/// An `IBusProperty` variant: a visible, sensitive toggle without icon or sub-properties. `symbol` is the short text GNOME's panel may show.
pub fn toggle_property(key: &str, label: &str, tooltip: &str, symbol: &str, checked: bool) -> Value<'static> {
    let empty_list = StructureBuilder::new()
        .add_field("IBusPropList".to_string())
        .add_field(no_attachments())
        .add_field(Vec::<Value<'static>>::new())
        .build()
        .expect("IBusPropList has fields");
    let p = StructureBuilder::new()
        .add_field("IBusProperty".to_string())
        .add_field(no_attachments())
        .add_field(key.to_string())
        .add_field(PROP_TYPE_TOGGLE)
        .add_field(Value::from(text_struct(label, Vec::new())))
        .add_field(String::new()) // icon
        .add_field(Value::from(text_struct(tooltip, Vec::new())))
        .add_field(true) // sensitive
        .add_field(true) // visible
        .add_field(if checked { PROP_STATE_CHECKED } else { PROP_STATE_UNCHECKED })
        .add_field(Value::from(empty_list))
        .add_field(Value::from(text_struct(symbol, Vec::new())))
        .build()
        .expect("IBusProperty has fields");
    variant(p)
}

/// An `IBusPropList` variant of `props`.
pub fn prop_list(props: Vec<Value<'static>>) -> Value<'static> {
    let l = StructureBuilder::new()
        .add_field("IBusPropList".to_string())
        .add_field(no_attachments())
        .add_field(props)
        .build()
        .expect("IBusPropList has fields");
    variant(l)
}

/// The `(value, start, end)` hint attributes (character offsets) of a composition: the active word segment is `SELECTION`, the
/// rest `WHOLE`. `active` is the core's `(start, len)` in UTF-16 units; an empty or out-of-range one makes the whole text `WHOLE`.
pub fn hint_spans(units: &[u16], active: (u32, u32)) -> Vec<(u32, u32, u32)> {
    let n = cursor_chars(units, units.len() as u32);
    let (start, len) = (active.0 as usize, active.1 as usize);
    let (s, e) = (cursor_chars(units, active.0), cursor_chars(units, active.0.saturating_add(active.1)));
    if n == 0 {
        return Vec::new();
    }
    if len == 0 || start >= units.len() || e <= s {
        return vec![(ATTR_PREEDIT_WHOLE, 0, n)];
    }
    let mut v = Vec::new();
    if s > 0 {
        v.push((ATTR_PREEDIT_WHOLE, 0, s));
    }
    v.push((ATTR_PREEDIT_SELECTION, s, e));
    if e < n {
        v.push((ATTR_PREEDIT_WHOLE, e, n));
    }
    v
}

/// The composition as an `IBusText`: underlined whole, plus (`type_hint`, daemon 1.5.33 or later) the hint attributes of `hint_spans`. An older daemon shows
/// nothing of the active word, and nor does GNOME Shell before 51 with a newer one, which nobody here can tell. So while `active` is what the user marked
/// (`marking`), that part gets a double underline, whatever the daemon.
pub fn preedit_text(units: &[u16], active: (u32, u32), type_hint: bool, marking: bool) -> Value<'static> {
    let s = utf16(units);
    if s.is_empty() {
        return text("", false);
    }
    let underline = |value, start, end| attribute(ATTR_TYPE_UNDERLINE, value, start, end);
    let mut attrs = if marking {
        hint_spans(units, active).into_iter().map(|(v, a, b)| underline(if v == ATTR_PREEDIT_SELECTION { ATTR_UNDERLINE_DOUBLE } else { ATTR_UNDERLINE_SINGLE }, a, b)).collect()
    } else {
        vec![underline(ATTR_UNDERLINE_SINGLE, 0, s.chars().count() as u32)]
    };
    if type_hint {
        attrs.extend(hint_spans(units, active).into_iter().map(|(v, a, b)| attribute(ATTR_TYPE_HINT, v, a, b)));
    }
    variant(text_struct(&s, attrs))
}

/// An `IBusLookupTable` variant holding all of `candidates` as one page (`table_of` hands it one row). With a `cursor` it is a candidate window (or the entered
/// prediction row): the cursor is shown on that item, and the row it is in has the keys that pick there as its labels, nine cells to a row
/// (a column of an expanded vertical window; docs/spec/keys-and-composition.md §4.1, §4.3): 1-9 or the letters, as `Out.candidate_keys`
/// says (§4.1.6). Without one it is the passive prediction row (docs/spec/prediction.md §8): the first label is the Tab glyph, the others
/// are blank (the digits and the letters are still zhuyin keys then), and the cursor is not visible.
pub fn lookup_table(candidates: &[String], cursor: Option<u32>, vertical: bool, keys: u8) -> Value<'static> {
    let cands: Vec<Value<'static>> = candidates.iter().map(|c| text(c, false)).collect();
    let row = if keys == 1 { "ASDFGHJKL" } else { "123456789" };
    let labels: Vec<Value<'static>> = (0..candidates.len())
        .map(|i| match (cursor, i) {
            (Some(c), _) => text(i.checked_sub(c as usize / 9 * 9).and_then(|k| row.get(k..=k)).unwrap_or(NO_LABEL), false),
            (None, 0) => text(PASSIVE_FIRST_LABEL, false),
            (None, _) => text(NO_LABEL, false),
        })
        .collect();
    let t = StructureBuilder::new()
        .add_field("IBusLookupTable".to_string())
        .add_field(no_attachments())
        .add_field(candidates.len().max(1) as u32) // page size: the whole page we send
        .add_field(cursor.unwrap_or(0))
        .add_field(cursor.is_some())
        .add_field(false) // round
        .add_field(if vertical { ORIENTATION_VERTICAL } else { ORIENTATION_HORIZONTAL })
        .add_field(cands)
        .add_field(labels)
        .build()
        .expect("IBusLookupTable has fields");
    variant(t)
}

/// The cells of `Out.candidates` that are in the table on screen. The default, no cells: no table is.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct Shown {
    pub start: usize,
    pub len: usize,
}

/// Which of `n` candidates go into the table: the row that the selection is in, the first one without a selection (the passive prediction row, which is
/// never longer than one).
pub fn shown_row(n: usize, selected: i32) -> Shown {
    let start = usize::try_from(selected).map_or(0, |s| s.min(n.saturating_sub(1)) / ROW * ROW);
    Shown { start, len: ROW.min(n - start) }
}

/// The place in `Out.candidates`, which is what the core picks by, of the cell of the table that was clicked. `None`: the table has no such cell, or none is
/// on screen.
pub fn clicked(index: u32, shown: Shown) -> Option<u32> {
    let i = usize::try_from(index).ok().filter(|i| *i < shown.len)?;
    u32::try_from(shown.start.checked_add(i)?).ok()
}

/// Which row of the whole list an expanded window shows, as the auxiliary text says it: the other rows are not on screen. `None` when it is not expanded, or
/// when there is no other row. R2: two numbers in a fixed text.
pub fn row_note(o: &Out, shown: Shown) -> Option<String> {
    let total = o.candidate_total as usize;
    if o.candidate_columns == 0 || total <= ROW {
        return None;
    }
    let row = (o.candidate_first as usize + shown.start) / ROW + 1;
    let unit = if o.candidate_vertical == 0 { "排" } else { "欄" };
    Some(format!("第 {row}／{} {unit}", total.div_ceil(ROW)))
}

/// The auxiliary text: the hint about a marked word before the note of the row; empty: none.
pub fn aux_text(hint: &'static str, note: Option<&str>) -> Cow<'static, str> {
    match note {
        Some(n) if hint.is_empty() => Cow::Owned(n.to_string()),
        _ => Cow::Borrowed(hint),
    }
}

/// The table of an answer that has candidates, and which of them are in it.
pub fn table_of(o: &Out) -> (Value<'static>, Shown) {
    let shown = shown_row(o.candidates.len(), o.candidate_selected);
    let cands: Vec<String> = o.candidates[shown.start..shown.start + shown.len].iter().map(|c| utf16(c)).collect();
    // A candidate window or the entered prediction row has a cursor; the passive prediction row (`candidate_selected < 0`) has none.
    let cursor = usize::try_from(o.candidate_selected).ok().map(|s| (s - shown.start).min(shown.len.saturating_sub(1)) as u32);
    (lookup_table(&cands, cursor, o.candidate_vertical != 0, o.candidate_keys), shown)
}

/// The `InputMode` property: symbol and label are the current mode (docs/spec/linux.md §2.4). Without a symbol GNOME's top bar has
/// nothing to show; the label is what a panel lists.
fn input_mode_property(english: bool) -> Value<'static> {
    let (symbol, label) = if english { ("英", "英文") } else { ("中", "中文") };
    let no_props = StructureBuilder::new()
        .add_field("IBusPropList".to_string())
        .add_field(no_attachments())
        .add_field(Vec::<Value<'static>>::new())
        .build()
        .expect("IBusPropList has fields");
    let p = StructureBuilder::new()
        .add_field("IBusProperty".to_string())
        .add_field(no_attachments())
        .add_field(PROP_INPUT_MODE.to_string())
        .add_field(PROP_TYPE_NORMAL)
        .add_field(Value::from(text_struct(label, Vec::new())))
        .add_field(String::new()) // icon
        .add_field(Value::from(text_struct("", Vec::new()))) // tooltip
        .add_field(true) // sensitive
        .add_field(true) // visible
        .add_field(PROP_STATE_UNCHECKED)
        .add_field(Value::from(no_props))
        .add_field(Value::from(text_struct(symbol, Vec::new())))
        .build()
        .expect("IBusProperty has fields");
    variant(p)
}

/// `UpdateProperty`'s argument for `InputMode`: an `IBusProperty` variant.
pub fn input_mode(english: bool) -> Value<'static> {
    input_mode_property(english)
}

/// `UpdateProperty`'s argument for `FullWidth` (key scheme 2 only): an `IBusProperty` variant.
pub fn full_width_property(full_width: bool) -> Value<'static> {
    toggle_property(
        PROP_FULL_WIDTH,
        "全形",
        "切換全形與半形（Shift+空白）",
        if full_width { "全" } else { "半" },
        full_width,
    )
}

/// `UpdateProperty`'s argument for `SimplifiedOutput` (always registered): an `IBusProperty` variant.
pub fn simplified_output_property(simplified: bool) -> Value<'static> {
    toggle_property(
        PROP_SIMPLIFIED_OUTPUT,
        "簡體中文輸出",
        "送出文字時轉成簡體中文",
        if simplified { "簡" } else { "繁" },
        simplified,
    )
}

/// `RegisterProperties`' argument: `[InputMode, FullWidth, SimplifiedOutput]` under key scheme 2 (`full_width = Some(_)`),
/// `[InputMode, SimplifiedOutput]` otherwise.
pub fn engine_properties(english: bool, full_width: Option<bool>, simplified: bool) -> Value<'static> {
    let mut props = vec![input_mode_property(english)];
    if let Some(fw) = full_width {
        props.push(full_width_property(fw));
    }
    props.push(simplified_output_property(simplified));
    prop_list(props)
}

/// `RegisterProperties`' argument holding `InputMode` and `SimplifiedOutput` (scheme != 2, simplified = false).
pub fn input_mode_list(english: bool) -> Value<'static> {
    engine_properties(english, None, false)
}

/// What a `PropertyActivate(name, state)` call targets under the current `scheme2` state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PropertyActivate {
    InputMode,
    FullWidth(bool),
    SimplifiedOutput(bool),
}

pub fn property_activate(name: &str, state: u32, scheme2: bool) -> Option<PropertyActivate> {
    match name {
        PROP_INPUT_MODE => Some(PropertyActivate::InputMode),
        PROP_FULL_WIDTH if scheme2 => match state {
            PROP_STATE_CHECKED => Some(PropertyActivate::FullWidth(true)),
            PROP_STATE_UNCHECKED => Some(PropertyActivate::FullWidth(false)),
            _ => None,
        },
        PROP_SIMPLIFIED_OUTPUT => match state {
            PROP_STATE_CHECKED => Some(PropertyActivate::SimplifiedOutput(true)),
            PROP_STATE_UNCHECKED => Some(PropertyActivate::SimplifiedOutput(false)),
            _ => None,
        },
        _ => None,
    }
}

/// `(major, minor, micro)` from the output of `ibus version` ("IBus 1.5.29"): the first word that starts with `N.N.N`, a suffix after
/// the last number ("1.5.33-beta") ignored. `None` when no word does.
pub fn parse_version(s: &str) -> Option<(u32, u32, u32)> {
    s.split_whitespace().find_map(|w| {
        let mut it = w.split('.');
        let num = |p: Option<&str>| {
            let p = p?;
            let digits: &str = &p[..p.find(|c: char| !c.is_ascii_digit()).unwrap_or(p.len())];
            digits.parse::<u32>().ok()
        };
        Some((num(it.next())?, num(it.next())?, num(it.next())?))
    })
}

/// Whether a daemon of this version (`None`: unknown) understands `IBUS_ATTR_TYPE_HINT`.
pub fn supports_type_hint(v: Option<(u32, u32, u32)>) -> bool {
    v.is_some_and(|v| v >= TYPE_HINT_MIN_VERSION)
}

/// UTF-16 from the wire to a `String`; invalid sequences become U+FFFD (the core never produces them).
pub fn utf16(units: &[u16]) -> String {
    String::from_utf16_lossy(units)
}

/// A UTF-16 cursor to a character cursor (IBus counts characters).
pub fn cursor_chars(units: &[u16], cursor_utf16: u32) -> u32 {
    let end = (cursor_utf16 as usize).min(units.len());
    char::decode_utf16(units[..end].iter().copied()).count() as u32
}

/// The `name` of an `IBusEngineDesc` (`(sa{sv}ss...)`: type name, attachments, name, ...), unwrapping any variants around it,
/// as ibus-daemon returns it for the `GlobalEngine` property. `None` for anything else.
pub fn engine_desc_name(v: &Value<'_>) -> Option<String> {
    match v {
        Value::Value(inner) => engine_desc_name(inner),
        Value::Structure(s) => match (s.fields().first(), s.fields().get(2)) {
            (Some(Value::Str(ty)), Some(Value::Str(name))) if ty.as_str() == "IBusEngineDesc" => Some(name.as_str().to_string()),
            _ => None,
        },
        _ => None,
    }
}

/// IBus's `GlobalEngine` as a restarted worker reads it (LINUX-C2S §2.4 item 1, as revised after probe P1).
#[derive(Debug, PartialEq, Eq)]
pub enum GlobalEngine {
    /// The `Get` failed with IBus's "No global engine" error: what ibus-daemon reports after the engine process died.
    Unset,
    /// An engine is selected: this one's name.
    Named(String),
    /// Any other failure or an unreadable value.
    Unknown,
}

/// The global engine from the `Properties.Get` reply: the value, or the error message of a failed call.
pub fn global_engine(reply: Result<&Value<'_>, Option<&str>>) -> GlobalEngine {
    match reply {
        Ok(v) => engine_desc_name(v).map_or(GlobalEngine::Unknown, GlobalEngine::Named),
        Err(Some(msg)) if msg.contains("No global engine") => GlobalEngine::Unset,
        Err(_) => GlobalEngine::Unknown,
    }
}

/// What one reselection round read (LINUX-C2S §2.4 item 1, revised 2026-12-10): the global engine as a token, no name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Seen {
    Unset,
    Ours,
    Other,
    Unknown,
}

impl Seen {
    pub fn of(g: &GlobalEngine, engine: &str) -> Seen {
        match g {
            GlobalEngine::Unset => Seen::Unset,
            GlobalEngine::Named(n) if n == engine => Seen::Ours,
            GlobalEngine::Named(_) => Seen::Other,
            GlobalEngine::Unknown => Seen::Unknown,
        }
    }
    fn token(self) -> &'static str {
        match self {
            Seen::Unset => "unset",
            Seen::Ours => "ours",
            Seen::Other => "other",
            Seen::Unknown => "unknown",
        }
    }
}

/// Milliseconds after joining the bus at which a restarted worker checks (elapsed time); nothing runs after the last one.
pub const RESELECT_AT_MS: [u64; 8] = [0, 250, 500, 1000, 2000, 3000, 4000, 5000];
pub const RESELECT_CAP: std::time::Duration = std::time::Duration::from_secs(5);
/// Grace period after the first `CreateEngine` before a 1-shot no-`FocusIn` reconnect may run (LINUX-M6-ISSUE-348; `SEC-07`).
pub const FOCUS_RECONNECT_GRACE_MS: u64 = 1000;
/// Sentinel value meaning no `CreateEngine` has been observed yet (`SEC-07`).
pub const CREATED_UNSET: u64 = u64::MAX;

/// Records the first `CreateEngine` timestamp (ms since bus join), clamped to `CREATED_UNSET - 1`
/// so a saturated value can never collide with the unset sentinel (`SEC-07`). Subsequent calls are
/// no-ops so a second `CreateEngine` never resets the grace clock.
pub fn note_first_created_ms(slot: &std::sync::atomic::AtomicU64, elapsed_ms: u64) {
    let clamped = elapsed_ms.min(CREATED_UNSET - 1);
    let _ = slot.compare_exchange(
        CREATED_UNSET,
        clamped,
        std::sync::atomic::Ordering::AcqRel,
        std::sync::atomic::Ordering::Relaxed,
    );
}

/// Returns `Some(first_created_ms)` once `CreateEngine` has occurred, or `None` before it.
pub fn first_created_ms(slot: &std::sync::atomic::AtomicU64) -> Option<u64> {
    let v = slot.load(std::sync::atomic::Ordering::Acquire);
    (v != CREATED_UNSET).then_some(v)
}

/// How long to sleep before the round scheduled at `at`, `elapsed` after joining the bus; `None` once past the 5 s cap (a slow
/// D-Bus call delayed the rounds). An overdue round runs at once.
pub fn reselect_wait(at: std::time::Duration, elapsed: std::time::Duration) -> Option<std::time::Duration> {
    (elapsed <= RESELECT_CAP).then(|| at.saturating_sub(elapsed))
}

/// The outcome of a round's `SetGlobalEngine` call. `Err` holds a D-Bus error name, or `timeout` / `failed` for local errors.
pub enum CallOutcome {
    None,
    Ok,
    Err(String),
}

/// The per-round line (stderr and the journal): fixed English and tokens only (R2). `seen` is `None` when the round stopped on a
/// received `CreateEngine` before reading (`global=none`). An error name that is not a plain D-Bus name becomes `failed`.
pub fn reselect_line(round: usize, seen: Option<Seen>, call: &CallOutcome, created: bool) -> String {
    let global = seen.map_or("none", Seen::token);
    let call = match call {
        CallOutcome::None => "none",
        CallOutcome::Ok => "ok",
        CallOutcome::Err(e) if !e.is_empty() && e.len() <= 255 && e.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'.') => e,
        CallOutcome::Err(_) => "failed",
    };
    format!("bopomola-engine: reselect round {round} global={global} call={call} created={created}")
}

/// One datagram in journald's native protocol for `line` (which never holds a newline: `reselect_line` and the `restartlog`
/// lines are fixed words and numbers only).
pub fn journal_datagram(line: &str) -> String {
    format!("MESSAGE={line}\nSYSLOG_IDENTIFIER=bopomola-engine\nPRIORITY=6\n")
}

/// Unified reselection after a restart with bounded 1-shot no-`FocusIn` reconnect (LINUX-C2S §2.4 item 1,
/// LINUX-M6-ISSUE-348, `SEC-07`).
///
/// Round by round at `RESELECT_AT_MS`: `wait(at)` sleeps until then and returns `Some(elapsed_ms)` (or `None`
/// once past the 5 s cap):
/// 1. `created_ms().is_some() && focused()`: stops immediately without calling `SetGlobalEngine`.
/// 2. `created_ms().is_none()`: reads `GlobalEngine` and calls `SetGlobalEngine` only on `Seen::Unset`; stops permanently on `Seen::Other`.
/// 3. `created_ms() == Some(c_ms) && !focused()`: waits while `elapsed_ms < c_ms + FOCUS_RECONNECT_GRACE_MS`; once past grace,
///    reads `GlobalEngine`, rechecks `focused()` post-`read()` (`SEC-07`), stops permanently on `Seen::Other`, fires at most one
///    `SetGlobalEngine` on `Seen::Ours | Seen::Unset` and returns immediately, or retries on `Seen::Unknown` within the 5 s cap.
pub fn reselect_rounds_with_focus(
    mut wait: impl FnMut(std::time::Duration) -> Option<u64>,
    now_ms: impl Fn() -> u64,
    created_ms: impl Fn() -> Option<u64>,
    focused: impl Fn() -> bool,
    mut read: impl FnMut() -> Seen,
    mut call: impl FnMut() -> CallOutcome,
    mut record: impl FnMut(String),
) {
    let cap_ms = RESELECT_CAP.as_millis() as u64;
    for (i, ms) in RESELECT_AT_MS.iter().enumerate() {
        let round = i + 1;
        let Some(elapsed_ms) = wait(std::time::Duration::from_millis(*ms)) else {
            return;
        };
        if elapsed_ms > cap_ms {
            return;
        }
        match created_ms() {
            Some(_) if focused() => {
                record(reselect_line(round, None, &CallOutcome::None, true));
                return;
            }
            None => {
                let seen = read();
                let outcome = if seen == Seen::Unset && now_ms() <= cap_ms { call() } else { CallOutcome::None };
                record(reselect_line(round, Some(seen), &outcome, created_ms().is_some()));
                if seen == Seen::Other {
                    return;
                }
            }
            Some(c_ms) => {
                if elapsed_ms < c_ms.saturating_add(FOCUS_RECONNECT_GRACE_MS) {
                    record(reselect_line(round, None, &CallOutcome::None, true));
                    continue;
                }
                let seen = read();
                if focused() || now_ms() > cap_ms {
                    record(reselect_line(round, Some(seen), &CallOutcome::None, true));
                    return;
                }
                if seen == Seen::Other {
                    record(reselect_line(round, Some(seen), &CallOutcome::None, true));
                    return;
                }
                if matches!(seen, Seen::Ours | Seen::Unset) {
                    let outcome = call();
                    record(reselect_line(round, Some(seen), &outcome, true));
                    return;
                }
                record(reselect_line(round, Some(seen), &CallOutcome::None, true));
            }
        }
    }
}

/// Legacy wrapper over [`reselect_rounds_with_focus`] with `focused = || true` (keeps existing callers and tests intact).
pub fn reselect_rounds(
    mut wait: impl FnMut(std::time::Duration) -> bool,
    created: impl Fn() -> bool,
    read: impl FnMut() -> Seen,
    call: impl FnMut() -> CallOutcome,
    record: impl FnMut(String),
) {
    reselect_rounds_with_focus(
        |at| wait(at).then_some(at.as_millis() as u64),
        || 0,
        || created().then_some(0),
        || true,
        read,
        call,
        record,
    );
}

/// Whether a click on the lookup table may go to the core. Not while a passive row is only kept on screen until its replacement comes
/// (`hold_until`, docs/spec/prediction.md §12.6): the core would pick from the new row, a word the user does not see at that place. Also
/// not between the end of the hold and the tick that hides the row, so the time itself is not looked at.
pub fn takes_clicks(hold_until: Option<std::time::Instant>) -> bool {
    hold_until.is_none()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_kept_row_takes_no_clicks_even_after_its_time_ran_out() {
        use std::time::{Duration, Instant};
        assert!(takes_clicks(None));
        assert!(!takes_clicks(Some(Instant::now() + Duration::from_secs(1))));
        assert!(!takes_clicks(Some(Instant::now())), "still on screen until the next tick hides it");
    }

    fn inner_sig(v: &Value<'_>) -> String {
        match v {
            Value::Value(inner) => inner.value_signature().to_string(),
            other => panic!("not a variant: {}", other.value_signature()),
        }
    }

    #[test]
    fn text_has_the_ibus_layout() {
        assert_eq!(inner_sig(&text("測試", true)), "(sa{sv}sv)");
        assert_eq!(inner_sig(&text("", false)), "(sa{sv}sv)");
    }

    #[test]
    fn the_attribute_list_sits_in_exactly_one_variant() {
        let Value::Value(t) = text("測試", true) else { panic!("text is not a variant") };
        let Value::Structure(st) = t.as_ref() else { panic!("text is not a struct") };
        let Value::Value(attrs) = &st.fields()[3] else { panic!("field 3 is not a variant") };
        assert_eq!(attrs.value_signature().to_string(), "(sa{sv}av)");
    }

    #[test]
    fn lookup_table_has_the_ibus_layout() {
        let t = lookup_table(&["測試".to_string(), "側室".to_string()], Some(1), false, 0);
        assert_eq!(inner_sig(&t), "(sa{sv}uubbiavav)");
    }

    /// The fields of the `IBusXxx` struct inside a variant.
    fn fields<'a>(v: &'a Value<'static>) -> &'a [Value<'static>] {
        match v {
            Value::Value(inner) => fields(inner),
            Value::Structure(st) => st.fields(),
            other => panic!("not a struct: {}", other.value_signature()),
        }
    }

    fn texts(v: &Value<'static>) -> Vec<String> {
        let Value::Array(a) = v else { panic!("not an array") };
        a.iter().map(|e| fields(e)[2].downcast_ref::<String>().expect("IBusText string")).collect()
    }

    #[test]
    fn a_window_has_labels_one_to_nine_and_a_visible_cursor() {
        let c: Vec<String> = (0..9).map(|i| format!("字{i}")).collect();
        let f = fields(&lookup_table(&c, Some(2), true, 0)).to_vec();
        assert_eq!(texts(&f[8]), ["1", "2", "3", "4", "5", "6", "7", "8", "9"]);
        assert_eq!((f[3].downcast_ref::<u32>().ok(), f[4].downcast_ref::<bool>().ok()), (Some(2), Some(true)));
        assert_eq!(f[6].downcast_ref::<i32>().ok(), Some(ORIENTATION_VERTICAL));
    }

    /// docs/spec/keys-and-composition.md §4.1, §4.3: in an expanded list (rows of nine, or columns of nine in a vertical window) the keys pick in the row
    /// the selection is in, so that row has the labels and the other cells have none.
    #[test]
    fn an_expanded_list_labels_the_row_the_keys_pick_in() {
        // The cells, the selected one, the first one of its row.
        for (n, selected, first) in [
            (27, 0, 0), (27, 8, 0), (27, 9, 9), (27, 17, 9), (27, 26, 18),
            (45, 0, 0), (45, 8, 0), (45, 9, 9), (45, 17, 9), (45, 26, 18), (45, 44, 36),
            (40, 38, 36), (20, 19, 18),
        ] {
            let c: Vec<String> = (0..n).map(|i| format!("字{i}")).collect();
            for (vertical, keys, row) in [(false, 0, "123456789"), (true, 0, "123456789"), (false, 1, "ASDFGHJKL"), (true, 1, "ASDFGHJKL")] {
                let f = fields(&lookup_table(&c, Some(selected), vertical, keys)).to_vec();
                let mut want = vec![NO_LABEL.to_string(); n];
                for (cell, key) in want[first..].iter_mut().zip(row.chars()) {
                    *cell = key.to_string();
                }
                assert_eq!(texts(&f[8]), want, "{n} cells, {selected} selected");
            }
        }
    }

    /// docs/spec/keys-and-composition.md §4.1.6: with `candidate_keys` 1 the labels are the letters; nothing else in the table differs.
    #[test]
    fn a_window_picked_by_letters_has_the_letters_as_labels() {
        let c: Vec<String> = (0..11).map(|i| format!("字{i}")).collect();
        let [digits, letters] = [0, 1].map(|keys| fields(&lookup_table(&c, Some(2), true, keys)).to_vec());
        assert_eq!(texts(&digits[8]), ["1", "2", "3", "4", "5", "6", "7", "8", "9", NO_LABEL, NO_LABEL]);
        assert_eq!(texts(&letters[8]), ["A", "S", "D", "F", "G", "H", "J", "K", "L", NO_LABEL, NO_LABEL]);
        assert_eq!(digits[..8], letters[..8]);
    }

    /// An answer's candidates, cursor, direction and labels are the ones in its table.
    #[test]
    fn the_table_of_an_answer_has_the_labels_it_names() {
        let table = |candidate_selected, candidate_vertical, candidate_keys| {
            let o = Out {
                config_gen: 1,
                ran: true,
                core_error: false,
                took_over: false,
                handled: true,
                pending: false,
                pred_pending: false,
                full_width: false,
                commit: vec![],
                preedit: vec![],
                cursor_utf16: 0,
                candidate_selected,
                candidate_first: 0,
                candidate_total: 3,
                candidate_vertical,
                candidate_columns: 0,
                english_run_utf16_start: 0,
                english_run_utf16_len: 0,
                active_span_utf16_start: 0,
                active_span_utf16_len: 0,
                unfinished_span_utf16_start: 0,
                unfinished_span_utf16_len: 0,
                candidate_keys,
                user_word_marking: false,
                user_word_result: 0,
                candidates: ["後", "候", "厚"].iter().map(|s| s.encode_utf16().collect()).collect(),
            };
            let f = fields(&table_of(&o).0).to_vec();
            let cursor = f[4].downcast_ref::<bool>().unwrap().then(|| f[3].downcast_ref::<u32>().unwrap());
            (texts(&f[7]).concat(), cursor, f[6].downcast_ref::<i32>().unwrap(), texts(&f[8]).concat())
        };
        for (keys, labels) in [(0, "123"), (1, "ASD")] {
            for (vertical, orientation) in [(0, ORIENTATION_HORIZONTAL), (1, ORIENTATION_VERTICAL), (2, ORIENTATION_VERTICAL)] {
                assert_eq!(table(2, vertical, keys), ("後候厚".into(), Some(2), orientation, labels.into()), "keys {keys} vertical {vertical}");
                assert_eq!(table(-1, vertical, keys), ("後候厚".into(), None, orientation, "\u{21e5}  ".into()), "keys {keys} vertical {vertical}");
            }
        }
    }

    /// An answer with `n` candidates, "0" to "n-1", from place `first` of a list of `total`.
    fn window(n: usize, selected: i32, first: u32, total: u32, columns: u8, vertical: u8) -> Out {
        Out {
            config_gen: 1,
            ran: true,
            core_error: false,
            took_over: false,
            handled: true,
            pending: false,
            pred_pending: false,
            full_width: false,
            commit: vec![],
            preedit: vec![],
            cursor_utf16: 0,
            candidate_selected: selected,
            candidate_first: first,
            candidate_total: total,
            candidate_vertical: vertical,
            candidate_columns: columns,
            english_run_utf16_start: 0,
            english_run_utf16_len: 0,
            active_span_utf16_start: 0,
            active_span_utf16_len: 0,
            unfinished_span_utf16_start: 0,
            unfinished_span_utf16_len: 0,
            candidate_keys: 0,
            user_word_marking: false,
            user_word_result: 0,
            candidates: (0..n).map(|i| i.to_string().encode_utf16().collect()).collect(),
        }
    }

    #[test]
    fn only_the_row_of_the_cursor_is_sent() {
        for (selected, start) in [(0, 0), (8, 0), (9, 9), (44, 36)] {
            assert_eq!(shown_row(45, selected), Shown { start, len: 9 }, "{selected} selected");
            let (table, shown) = table_of(&window(45, selected, 0, 45, 9, 0));
            assert_eq!(shown, Shown { start, len: 9 });
            let f = fields(&table).to_vec();
            assert_eq!(texts(&f[7]), (start..start + 9).map(|i| i.to_string()).collect::<Vec<_>>());
            assert_eq!(texts(&f[8]).concat(), "123456789");
            assert_eq!(f[3].downcast_ref::<u32>().ok(), Some(selected as u32 - start as u32));
        }
    }

    #[test]
    fn a_short_last_row_is_sent_as_it_is() {
        assert_eq!(shown_row(20, 19), Shown { start: 18, len: 2 });
        let f = fields(&table_of(&window(20, 19, 0, 20, 9, 0)).0).to_vec();
        assert_eq!((texts(&f[7]), texts(&f[8])), (vec!["18".to_string(), "19".into()], vec!["1".to_string(), "2".into()]));
        assert_eq!((f[2].downcast_ref::<u32>().ok(), f[3].downcast_ref::<u32>().ok()), (Some(2), Some(1)), "page size, cursor");
    }

    #[test]
    fn one_row_and_the_passive_row_are_untouched() {
        for n in 0..=ROW {
            for selected in -1..n as i32 {
                assert_eq!(shown_row(n, selected), Shown { start: 0, len: n }, "{n} cells, {selected} selected");
            }
        }
    }

    /// GNOME Shell has 16 cells, and a cursor past them breaks its candidate window for good.
    #[test]
    fn no_table_has_more_cells_than_gnome_draws() {
        for n in 0..=45usize {
            for selected in -1..n as i32 {
                let (table, shown) = table_of(&window(n, selected, 0, n as u32, 9, 0));
                let f = fields(&table).to_vec();
                let (cands, labels, what) = (texts(&f[7]), texts(&f[8]), format!("{n} cells, {selected} selected"));
                assert!(cands.len() <= 9 && cands.len() == shown.len && labels.len() == shown.len, "{what}");
                assert_eq!(f[2].downcast_ref::<u32>().ok(), Some(shown.len.max(1) as u32), "{what}: one page");
                assert_eq!(f[4].downcast_ref::<bool>().ok(), Some(selected >= 0), "{what}");
                if selected >= 0 {
                    let cursor = f[3].downcast_ref::<u32>().unwrap();
                    assert_eq!(cands.get(cursor as usize), Some(&selected.to_string()), "{what}: the cursor is on the selection");
                    assert_eq!(clicked(cursor, shown), Some(selected as u32), "{what}: a click there picks it");
                    assert!(!labels.contains(&NO_LABEL.to_string()), "{what}: every cell has its key");
                }
            }
        }
        // Not from the core: a selection past the end, and a passive row that is too long.
        assert_eq!(table_of(&window(20, 99, 0, 20, 9, 0)).1, Shown { start: 18, len: 2 });
        assert_eq!(fields(&table_of(&window(20, 99, 0, 20, 9, 0)).0)[3].downcast_ref::<u32>().ok(), Some(1));
        assert_eq!([shown_row(18, 18), shown_row(18, i32::MAX)], [Shown { start: 9, len: 9 }; 2]);
        assert_eq!(shown_row(20, -1), Shown { start: 0, len: 9 });
    }

    #[test]
    fn a_click_past_the_row_picks_nothing() {
        let row = Shown { start: 9, len: 9 };
        assert_eq!([0, 3, 8, 9, u32::MAX].map(|i| clicked(i, row)), [Some(9), Some(12), Some(17), None, None]);
        assert_eq!([0, 1, 2].map(|i| clicked(i, Shown { start: 18, len: 2 })), [Some(18), Some(19), None]);
        // No table on screen.
        assert_eq!(clicked(0, Shown::default()), None);
    }

    #[test]
    fn the_note_counts_the_whole_list() {
        let note = |o: &Out| row_note(o, table_of(o).1);
        // `n` cells from place `first` of `total`, `selected` among them.
        let grid = |n, first, selected, total| note(&window(n, selected, first, total, 9, 0));
        assert_eq!(grid(41, 9, 9, 50).as_deref(), Some("第 3／6 排"));
        assert_eq!(grid(45, 0, 0, 54).as_deref(), Some("第 1／6 排"));
        assert_eq!(grid(45, 9, 44, 55).as_deref(), Some("第 6／7 排"));
        assert_eq!(note(&window(27, 9, 27, 60, 3, 1)).as_deref(), Some("第 5／7 欄"));
        // Not expanded: horizontal, vertical, the entered and the passive prediction row.
        for (selected, vertical) in [(0, 0), (8, 1), (0, 2), (-1, 0), (-1, 2)] {
            assert_eq!(note(&window(9, selected, 9, 50, 0, vertical)), None);
        }
        // Expanded, but there is no other row.
        assert_eq!((grid(9, 0, 0, 9), grid(10, 0, 0, 10).as_deref()), (None, Some("第 1／2 排")));
    }

    #[test]
    fn the_hint_of_a_marked_word_goes_before_the_note() {
        assert_eq!(aux_text("加入", Some("第 1／2 排")), "加入");
        assert_eq!(aux_text("加入", None), "加入");
        assert_eq!(aux_text("", Some("第 1／2 排")), "第 1／2 排");
        assert_eq!(aux_text("", None), "");
    }

    #[test]
    fn the_passive_row_has_the_tab_glyph_then_blank_labels_and_no_cursor() {
        let c: Vec<String> = ["後", "候", "厚"].iter().map(|s| s.to_string()).collect();
        for keys in [0, 1] {
            let f = fields(&lookup_table(&c, None, false, keys)).to_vec();
            assert_eq!(texts(&f[8]), ["\u{21e5}", " ", " "]);
            assert_eq!(texts(&f[7]), ["後", "候", "厚"]);
            assert_eq!(f[4].downcast_ref::<bool>().ok(), Some(false), "cursor not visible");
            assert_eq!(f[6].downcast_ref::<i32>().ok(), Some(ORIENTATION_HORIZONTAL));
        }
    }

    #[test]
    fn the_input_mode_property_carries_the_symbol_and_label() {
        for (english, symbol, label) in [(false, "中", "中文"), (true, "英", "英文")] {
            let p = input_mode(english);
            assert_eq!(inner_sig(&p), "(sa{sv}suvsvbbuvv)");
            let f = fields(&p);
            assert_eq!(f[2].downcast_ref::<String>().ok().as_deref(), Some(PROP_INPUT_MODE));
            let text_of = |v: &Value<'static>| {
                let Value::Value(inner) = v else { panic!("not a variant") };
                let Value::Structure(st) = inner.as_ref() else { panic!("not a struct") };
                st.fields()[2].downcast_ref::<String>().expect("IBusText string")
            };
            assert_eq!(text_of(&f[4]), label);
            assert_eq!(text_of(&f[11]), symbol);
            let l = input_mode_list(english);
            assert_eq!(inner_sig(&l), "(sa{sv}av)");
            let Value::Array(a) = &fields(&l)[2] else { panic!("no property array") };
            assert_eq!(a.len(), 2);
        }
    }

    #[test]
    fn hint_spans_split_the_text_around_the_active_word() {
        let u = |s: &str| s.encode_utf16().collect::<Vec<u16>>();
        let t = u("ㄘㄜˋ 測試");
        assert_eq!(hint_spans(&t, (0, 0)), [(ATTR_PREEDIT_WHOLE, 0, 6)]);
        assert_eq!(hint_spans(&t, (4, 2)), [(ATTR_PREEDIT_WHOLE, 0, 4), (ATTR_PREEDIT_SELECTION, 4, 6)]);
        assert_eq!(hint_spans(&t, (0, 4)), [(ATTR_PREEDIT_SELECTION, 0, 4), (ATTR_PREEDIT_WHOLE, 4, 6)]);
        assert_eq!(hint_spans(&t, (2, 2)), [(ATTR_PREEDIT_WHOLE, 0, 2), (ATTR_PREEDIT_SELECTION, 2, 4), (ATTR_PREEDIT_WHOLE, 4, 6)]);
        assert_eq!(hint_spans(&t, (99, 3)), [(ATTR_PREEDIT_WHOLE, 0, 6)]);
        assert!(hint_spans(&[], (0, 0)).is_empty());
        // Astral characters count once: 𠮷 is two UTF-16 units.
        assert_eq!(hint_spans(&u("𠮷a測"), (3, 1)), [(ATTR_PREEDIT_WHOLE, 0, 2), (ATTR_PREEDIT_SELECTION, 2, 3)]);
    }

    #[test]
    fn the_preedit_carries_hint_attributes_only_when_asked() {
        let u: Vec<u16> = "測試".encode_utf16().collect();
        let attrs = |v: &Value<'static>| {
            let Value::Value(list) = &fields(v)[3] else { panic!("no attr list") };
            let Value::Structure(st) = list.as_ref() else { panic!("attr list is not a struct") };
            let Value::Array(a) = &st.fields()[2] else { panic!("no attr array") };
            a.iter().map(|e| fields(e)[2].downcast_ref::<u32>().expect("attr type")).collect::<Vec<u32>>()
        };
        assert_eq!(attrs(&preedit_text(&u, (1, 1), false, false)), [ATTR_TYPE_UNDERLINE]);
        assert_eq!(attrs(&preedit_text(&u, (1, 1), true, false)), [ATTR_TYPE_UNDERLINE, ATTR_TYPE_HINT, ATTR_TYPE_HINT]);
        assert_eq!(inner_sig(&preedit_text(&[], (0, 0), true, false)), "(sa{sv}sv)");
        assert_eq!(inner_sig(&preedit_text(&[], (0, 0), false, true)), "(sa{sv}sv)");
    }

    /// (type, value, from, to) of each attribute.
    fn all_attrs(v: &Value<'static>) -> Vec<(u32, u32, u32, u32)> {
        let Value::Value(list) = &fields(v)[3] else { panic!("no attr list") };
        let Value::Structure(st) = list.as_ref() else { panic!("attr list is not a struct") };
        let Value::Array(a) = &st.fields()[2] else { panic!("no attr array") };
        let n = |f: &Value<'static>| f.downcast_ref::<u32>().expect("a number");
        a.iter().map(|e| fields(e)).map(|f| (n(&f[2]), n(&f[3]), n(&f[4]), n(&f[5]))).collect()
    }

    #[test]
    fn what_is_marked_has_a_double_underline() {
        let units = |s: &str| s.encode_utf16().collect::<Vec<u16>>();
        let u = units("\u{20BB7}在測試字");
        const LINE: u32 = ATTR_TYPE_UNDERLINE;
        let (one, two) = (ATTR_UNDERLINE_SINGLE, ATTR_UNDERLINE_DOUBLE);
        // In UTF-16 units; the attributes count characters, and no two of them overlap.
        assert_eq!(all_attrs(&preedit_text(&u, (3, 2), false, true)), [(LINE, one, 0, 2), (LINE, two, 2, 4), (LINE, one, 4, 5)]);
        assert_eq!(all_attrs(&preedit_text(&u, (0, 3), false, true)), [(LINE, two, 0, 2), (LINE, one, 2, 5)]);
        assert_eq!(all_attrs(&preedit_text(&u, (0, 6), false, true)), [(LINE, two, 0, 5)]);
        // Not marked: one line under all of it, wherever the active word is.
        assert_eq!(all_attrs(&preedit_text(&u, (3, 2), false, false)), [(LINE, one, 0, 5)]);
        // To a daemon that knows the hints they go as well: a desktop that does not pass them on shows the lines.
        let hints = |marking| all_attrs(&preedit_text(&u, (3, 2), true, marking)).into_iter().filter(|a| a.0 == ATTR_TYPE_HINT).collect::<Vec<_>>();
        assert!(hints(true) == hints(false) && hints(true).contains(&(ATTR_TYPE_HINT, ATTR_PREEDIT_SELECTION, 2, 4)));
        assert_eq!(all_attrs(&preedit_text(&u, (3, 2), true, true))[..3], [(LINE, one, 0, 2), (LINE, two, 2, 4), (LINE, one, 4, 5)]);
    }

    #[test]
    fn version_strings_parse_and_gate_the_hint() {
        assert_eq!(parse_version("IBus 1.5.26"), Some((1, 5, 26)));
        assert_eq!(parse_version("IBus 1.5.29\n"), Some((1, 5, 29)));
        assert_eq!(parse_version("IBus 1.5.33"), Some((1, 5, 33)));
        assert_eq!(parse_version("1.5.35"), Some((1, 5, 35)));
        assert_eq!(parse_version("IBus 1.5.33-beta1"), Some((1, 5, 33)));
        assert_eq!(parse_version("IBus 2.0.0"), Some((2, 0, 0)));
        for bad in ["", "IBus", "ibus: command not found", "IBus 1.5", "IBus x.y.z", "1..3"] {
            assert_eq!(parse_version(bad), None, "{bad:?}");
        }
        assert!(!supports_type_hint(parse_version("IBus 1.5.26")));
        assert!(!supports_type_hint(parse_version("IBus 1.5.29")));
        assert!(supports_type_hint(parse_version("IBus 1.5.33")));
        assert!(supports_type_hint(parse_version("IBus 1.5.35")));
        assert!(supports_type_hint(parse_version("IBus 1.6.0")));
        assert!(!supports_type_hint(parse_version("garbage")));
        assert!(!supports_type_hint(None));
    }

    #[test]
    fn engine_properties_combine_input_mode_and_full_width_by_scheme() {
        let text_of = |v: &Value<'static>| {
            let Value::Value(inner) = v else { panic!("not a variant") };
            let Value::Structure(st) = inner.as_ref() else { panic!("not a struct") };
            st.fields()[2].downcast_ref::<String>().expect("IBusText string")
        };
        let prop_info = |v: &Value<'static>| {
            let f = fields(v);
            (
                f[2].downcast_ref::<String>().expect("key"),
                f[3].downcast_ref::<u32>().expect("type"),
                text_of(&f[4]),
                f[9].downcast_ref::<u32>().expect("state"),
                text_of(&f[11]),
            )
        };

        // Scheme 2: PropList carries [InputMode, FullWidth, SimplifiedOutput] in one list.
        for (english, fw, simp, mode_sym, fw_sym, fw_state, simp_sym, simp_state) in [
            (false, false, false, "中", "半", PROP_STATE_UNCHECKED, "繁", PROP_STATE_UNCHECKED),
            (true, true, true, "英", "全", PROP_STATE_CHECKED, "簡", PROP_STATE_CHECKED),
        ] {
            let list = engine_properties(english, Some(fw), simp);
            assert_eq!(inner_sig(&list), "(sa{sv}av)");
            let Value::Array(arr) = &fields(&list)[2] else { panic!("no property array") };
            assert_eq!(arr.len(), 3);
            let props: Vec<_> = arr.iter().map(prop_info).collect();
            assert_eq!(props[0], (PROP_INPUT_MODE.into(), PROP_TYPE_NORMAL, if english { "英文" } else { "中文" }.into(), PROP_STATE_UNCHECKED, mode_sym.into()));
            assert_eq!(props[1], (PROP_FULL_WIDTH.into(), PROP_TYPE_TOGGLE, "全形".into(), fw_state, fw_sym.into()));
            assert_eq!(props[2], (PROP_SIMPLIFIED_OUTPUT.into(), PROP_TYPE_TOGGLE, "簡體中文輸出".into(), simp_state, simp_sym.into()));
        }

        // Scheme 0/1: PropList carries [InputMode, SimplifiedOutput] (SimplifiedOutput always visible).
        for (simp, simp_sym, simp_state) in [(false, "繁", PROP_STATE_UNCHECKED), (true, "簡", PROP_STATE_CHECKED)] {
            let list = engine_properties(false, None, simp);
            assert_eq!(inner_sig(&list), "(sa{sv}av)");
            let Value::Array(arr) = &fields(&list)[2] else { panic!("no property array") };
            assert_eq!(arr.len(), 2);
            assert_eq!(prop_info(&arr[0]).0, PROP_INPUT_MODE);
            assert_eq!(
                prop_info(&arr[1]),
                (PROP_SIMPLIFIED_OUTPUT.into(), PROP_TYPE_TOGGLE, "簡體中文輸出".into(), simp_state, simp_sym.into())
            );
            let simp_prop = simplified_output_property(simp);
            assert_eq!(inner_sig(&simp_prop), "(sa{sv}suvsvbbuvv)");
            assert_eq!(text_of(&fields(&simp_prop)[6]), "送出文字時轉成簡體中文");
        }
    }

    #[test]
    fn property_activate_dispatches_all_properties_and_validates_state() {
        assert_eq!(property_activate(PROP_INPUT_MODE, PROP_STATE_UNCHECKED, false), Some(PropertyActivate::InputMode));
        assert_eq!(property_activate(PROP_INPUT_MODE, PROP_STATE_CHECKED, true), Some(PropertyActivate::InputMode));
        assert_eq!(property_activate(PROP_FULL_WIDTH, PROP_STATE_CHECKED, true), Some(PropertyActivate::FullWidth(true)));
        assert_eq!(property_activate(PROP_FULL_WIDTH, PROP_STATE_UNCHECKED, true), Some(PropertyActivate::FullWidth(false)));
        assert_eq!(property_activate(PROP_FULL_WIDTH, PROP_STATE_CHECKED, false), None);
        for bad in [2, 3, u32::MAX] {
            assert_eq!(property_activate(PROP_FULL_WIDTH, bad, true), None, "{bad}");
        }
        // SimplifiedOutput is active regardless of scheme2 and rejects PROP_STATE_INCONSISTENT (2) / invalid u32 (SEC-07).
        for s2 in [false, true] {
            assert_eq!(property_activate(PROP_SIMPLIFIED_OUTPUT, PROP_STATE_CHECKED, s2), Some(PropertyActivate::SimplifiedOutput(true)));
            assert_eq!(property_activate(PROP_SIMPLIFIED_OUTPUT, PROP_STATE_UNCHECKED, s2), Some(PropertyActivate::SimplifiedOutput(false)));
            assert_eq!(property_activate(PROP_SIMPLIFIED_OUTPUT, 2, s2), None);
            assert_eq!(property_activate(PROP_SIMPLIFIED_OUTPUT, 3, s2), None);
            assert_eq!(property_activate(PROP_SIMPLIFIED_OUTPUT, u32::MAX, s2), None);
        }
        assert_eq!(property_activate("Unknown", PROP_STATE_UNCHECKED, true), None);
    }

    #[test]
    fn property_and_list_have_the_ibus_layout() {
        let p = toggle_property("FullWidth", "全形", "切換全形與半形", "全", true);
        assert_eq!(inner_sig(&p), "(sa{sv}suvsvbbuvv)");
        assert_eq!(inner_sig(&prop_list(vec![p])), "(sa{sv}av)");
        assert_eq!(inner_sig(&prop_list(Vec::new())), "(sa{sv}av)");
    }

    #[test]
    fn the_property_fields_sit_in_exactly_one_variant_each() {
        let Value::Value(p) = toggle_property("FullWidth", "全形", "t", "全", false) else { panic!("property is not a variant") };
        let Value::Structure(st) = p.as_ref() else { panic!("property is not a struct") };
        for i in [4usize, 6, 10, 11] {
            let Value::Value(inner) = &st.fields()[i] else { panic!("field {i} is not a variant") };
            assert!(!matches!(inner.as_ref(), Value::Value(_)), "field {i} is wrapped twice");
        }
        assert_eq!(st.fields().len(), 12);
    }

    #[test]
    fn cursor_counts_characters_not_utf16_units() {
        let s: Vec<u16> = "𠮷a測".encode_utf16().collect(); // 𠮷 is two UTF-16 units
        assert_eq!(cursor_chars(&s, 0), 0);
        assert_eq!(cursor_chars(&s, 2), 1);
        assert_eq!(cursor_chars(&s, 4), 3);
        assert_eq!(cursor_chars(&s, 99), 3);
    }

    #[test]
    fn engine_desc_name_reads_the_third_field() {
        let desc = StructureBuilder::new()
            .add_field("IBusEngineDesc".to_string())
            .add_field(no_attachments())
            .add_field("bopomola".to_string())
            .add_field("善解輸入法".to_string())
            .build()
            .unwrap();
        let v = Value::new(Value::new(Value::from(desc)));
        assert_eq!(engine_desc_name(&v).as_deref(), Some("bopomola"));
        assert_eq!(engine_desc_name(&text("bopomola", false)), None);
        assert_eq!(engine_desc_name(&Value::from("bopomola")), None);
    }

    /// Runs the rounds over scripted observations: `reads[i]` is what round i+1 reads, `created_from` the round from whose check
    /// on a `CreateEngine` has been received, `rounds_allowed` how many waits succeed. Returns (rounds in which a call was made,
    /// recorded lines).
    fn script(reads: &[Seen], created_from: Option<usize>, rounds_allowed: usize) -> (Vec<usize>, Vec<String>) {
        use std::cell::{Cell, RefCell};
        let round = Cell::new(0usize);
        let calls = RefCell::new(Vec::new());
        let lines = RefCell::new(Vec::new());
        reselect_rounds(
            |_| {
                round.set(round.get() + 1);
                round.get() <= rounds_allowed
            },
            || created_from.is_some_and(|r| round.get() >= r),
            || reads[round.get() - 1],
            || {
                calls.borrow_mut().push(round.get());
                CallOutcome::Ok
            },
            |l| lines.borrow_mut().push(l),
        );
        (calls.into_inner(), lines.into_inner())
    }

    #[test]
    fn reselect_created_before_the_first_check_calls_nothing() {
        let (calls, lines) = script(&[], Some(1), 8);
        assert!(calls.is_empty());
        assert_eq!(lines, ["bopomola-engine: reselect round 1 global=none call=none created=true"]);
    }

    #[test]
    fn reselect_calls_once_when_ours_turns_unset() {
        use Seen::*;
        let (calls, lines) = script(&[Ours, Ours, Unset, Unset, Unset, Unset, Unset, Unset], Some(4), 8);
        assert_eq!(calls, [3]);
        assert_eq!(lines.len(), 4);
        assert_eq!(lines[2], "bopomola-engine: reselect round 3 global=unset call=ok created=false");
        assert_eq!(lines[3], "bopomola-engine: reselect round 4 global=none call=none created=true");
    }

    #[test]
    fn reselect_stops_for_good_on_another_engine() {
        use Seen::*;
        let (calls, lines) = script(&[Ours, Other, Unset, Unset, Unset, Unset, Unset, Unset], None, 8);
        assert!(calls.is_empty());
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[1], "bopomola-engine: reselect round 2 global=other call=none created=false");
    }

    #[test]
    fn reselect_skips_unknown_then_calls_on_unset() {
        use Seen::*;
        let (calls, _) = script(&[Unknown, Unset, Ours, Ours, Ours, Ours, Ours, Ours], Some(3), 8);
        assert_eq!(calls, [2]);
    }

    #[test]
    fn reselect_never_unset_calls_nothing_and_stops_after_the_last_round() {
        let (calls, lines) = script(&[Seen::Ours; 8], None, 99);
        assert!(calls.is_empty());
        assert_eq!(lines.len(), RESELECT_AT_MS.len());
        // Unset every round but the cap reached after round 3: three calls, nothing after.
        let (calls, lines) = script(&[Seen::Unset; 8], None, 3);
        assert_eq!(calls, [1, 2, 3]);
        assert_eq!(lines.len(), 3);
    }

    #[test]
    fn reselect_schedule_and_cap() {
        use std::time::Duration as D;
        assert_eq!(RESELECT_AT_MS, [0, 250, 500, 1000, 2000, 3000, 4000, 5000]);
        assert_eq!(reselect_wait(D::from_millis(1000), D::from_millis(300)), Some(D::from_millis(700)));
        assert_eq!(reselect_wait(D::from_millis(1000), D::from_millis(1800)), Some(D::ZERO)); // overdue: at once
        assert_eq!(reselect_wait(D::from_millis(5000), D::from_millis(5000)), Some(D::ZERO));
        assert_eq!(reselect_wait(D::from_millis(5000), D::from_millis(5001)), None);
    }

    #[test]
    fn reselect_line_has_tokens_only() {
        let e = |s: &str| CallOutcome::Err(s.to_string());
        assert_eq!(
            reselect_line(2, Some(Seen::Unknown), &e("org.freedesktop.DBus.Error.NoReply"), false),
            "bopomola-engine: reselect round 2 global=unknown call=org.freedesktop.DBus.Error.NoReply created=false"
        );
        assert_eq!(reselect_line(1, Some(Seen::Unset), &e("timeout"), false), "bopomola-engine: reselect round 1 global=unset call=timeout created=false");
        // Anything that is not a plain D-Bus name never reaches the line.
        for bad in ["", "a b", "x\nMESSAGE=y", "測試", &"a".repeat(256)] {
            assert!(reselect_line(1, Some(Seen::Unset), &e(bad), false).ends_with(" call=failed created=false"));
        }
        let line = reselect_line(5, Some(Seen::Ours), &CallOutcome::None, true);
        assert_eq!(line, "bopomola-engine: reselect round 5 global=ours call=none created=true");
        assert_eq!(journal_datagram(&line), format!("MESSAGE={line}\nSYSLOG_IDENTIFIER=bopomola-engine\nPRIORITY=6\n"));
    }

    #[test]
    fn global_engine_tokens() {
        let desc = |name: &str| {
            let st = StructureBuilder::new()
                .add_field("IBusEngineDesc".to_string())
                .add_field(no_attachments())
                .add_field(name.to_string())
                .build()
                .unwrap();
            Value::new(Value::new(Value::from(st)))
        };
        let ours = desc("bopomola");
        let other = desc("xkb:us::eng");
        assert_eq!(global_engine(Ok(&ours)), GlobalEngine::Named("bopomola".into()));
        let seen = |r| Seen::of(&global_engine(r), "bopomola");
        assert_eq!(seen(Ok(&ours)), Seen::Ours);
        assert_eq!(seen(Ok(&other)), Seen::Other);
        assert_eq!(seen(Err(Some("No global engine."))), Seen::Unset);
        assert_eq!(seen(Err(Some("Connection closed"))), Seen::Unknown);
        assert_eq!(seen(Err(None)), Seen::Unknown);
        assert_eq!(seen(Ok(&Value::from(7u32))), Seen::Unknown);
    }

    fn is_valid_reselect_line(line: &str) -> bool {
        let Some(rest) = line.strip_prefix("bopomola-engine: reselect round ") else { return false };
        let parts: Vec<&str> = rest.split(' ').collect();
        if parts.len() != 4 {
            return false;
        }
        let round_ok = !parts[0].is_empty() && parts[0].bytes().all(|b| b.is_ascii_digit());
        let global_ok = matches!(
            parts[1],
            "global=none" | "global=unset" | "global=ours" | "global=other" | "global=unknown"
        );
        let call_ok = match parts[2].strip_prefix("call=") {
            Some("none" | "ok") => true,
            Some(err) => !err.is_empty() && err.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'.'),
            None => false,
        };
        let created_ok = matches!(parts[3], "created=true" | "created=false");
        round_ok && global_ok && call_ok && created_ok
    }

    #[test]
    fn focus_reconnect_stops_when_created_and_focused_before_round_2() {
        use std::cell::{Cell, RefCell};
        let calls = Cell::new(0usize);
        let lines = RefCell::new(Vec::new());
        reselect_rounds_with_focus(
            |at| Some(at.as_millis() as u64),
            || 0,
            || Some(5),
            || true,
            || panic!("must not read when already created and focused"),
            || {
                calls.set(calls.get() + 1);
                CallOutcome::Ok
            },
            |l| lines.borrow_mut().push(l),
        );
        assert_eq!(calls.get(), 0);
        let lines = lines.into_inner();
        assert_eq!(lines, ["bopomola-engine: reselect round 1 global=none call=none created=true"]);
        assert!(lines.iter().all(|l| is_valid_reselect_line(l)));
    }

    #[test]
    fn focus_reconnect_waits_through_grace_then_calls_once_at_round_5_and_returns() {
        use std::cell::{Cell, RefCell};
        let reads = Cell::new(0usize);
        let calls = RefCell::new(Vec::new());
        let lines = RefCell::new(Vec::new());
        let cur_round = Cell::new(0usize);
        let clock = Cell::new(0u64);
        reselect_rounds_with_focus(
            |at| {
                cur_round.set(cur_round.get() + 1);
                let ms = at.as_millis() as u64;
                clock.set(ms);
                Some(ms)
            },
            || clock.get(),
            || Some(5), // c_ms = 5 -> Round 4 (1000 < 1005) waits; Round 5 (2000 >= 1005) fires
            || false,
            || {
                reads.set(reads.get() + 1);
                Seen::Ours
            },
            || {
                calls.borrow_mut().push(cur_round.get());
                CallOutcome::Ok
            },
            |l| lines.borrow_mut().push(l),
        );
        assert_eq!(reads.get(), 1);
        assert_eq!(calls.into_inner(), [5]);
        let lines = lines.into_inner();
        assert_eq!(lines.len(), 5, "must return immediately after 1-shot call with no trailing round");
        assert_eq!(lines[3], "bopomola-engine: reselect round 4 global=none call=none created=true");
        assert_eq!(lines[4], "bopomola-engine: reselect round 5 global=ours call=ok created=true");
        assert!(lines.iter().all(|l| is_valid_reselect_line(l)));
    }

    #[test]
    fn focus_reconnect_post_read_focused_recheck_aborts_without_calling() {
        use std::cell::{Cell, RefCell};
        let focused = Cell::new(false);
        let calls = Cell::new(0usize);
        let lines = RefCell::new(Vec::new());
        let clock = Cell::new(0u64);
        reselect_rounds_with_focus(
            |at| {
                let ms = at.as_millis() as u64;
                clock.set(ms);
                Some(ms)
            },
            || clock.get(),
            || Some(5),
            || focused.get(),
            || {
                // FocusIn arrives while `Properties.Get("GlobalEngine")` is in flight (`SEC-07`).
                focused.set(true);
                Seen::Ours
            },
            || {
                calls.set(calls.get() + 1);
                CallOutcome::Ok
            },
            |l| lines.borrow_mut().push(l),
        );
        assert_eq!(calls.get(), 0);
        let lines = lines.into_inner();
        assert_eq!(lines.len(), 5);
        assert_eq!(lines[4], "bopomola-engine: reselect round 5 global=ours call=none created=true");
        assert!(lines.iter().all(|l| is_valid_reselect_line(l)));
    }

    #[test]
    fn focus_reconnect_stops_permanently_on_other_engine() {
        use std::cell::{Cell, RefCell};
        let calls = Cell::new(0usize);
        let lines = RefCell::new(Vec::new());
        let clock = Cell::new(0u64);
        reselect_rounds_with_focus(
            |at| {
                let ms = at.as_millis() as u64;
                clock.set(ms);
                Some(ms)
            },
            || clock.get(),
            || Some(5),
            || false,
            || Seen::Other,
            || {
                calls.set(calls.get() + 1);
                CallOutcome::Ok
            },
            |l| lines.borrow_mut().push(l),
        );
        assert_eq!(calls.get(), 0);
        let lines = lines.into_inner();
        assert_eq!(lines.len(), 5);
        assert_eq!(lines[4], "bopomola-engine: reselect round 5 global=other call=none created=true");
        assert!(lines.iter().all(|l| is_valid_reselect_line(l)));
    }

    #[test]
    fn focus_reconnect_past_5s_cap_makes_zero_calls() {
        use std::cell::{Cell, RefCell};
        let calls = Cell::new(0usize);
        let lines = RefCell::new(Vec::new());
        // Created at 4500 ms -> grace expires at 5500 ms, past the 5 s cap.
        let clock = Cell::new(0u64);
        reselect_rounds_with_focus(
            |at| {
                let ms = at.as_millis() as u64;
                clock.set(ms);
                Some(ms)
            },
            || clock.get(),
            || Some(4500),
            || false,
            || panic!("grace never expired before 5 s cap"),
            || {
                calls.set(calls.get() + 1);
                CallOutcome::Ok
            },
            |l| lines.borrow_mut().push(l),
        );
        assert_eq!(calls.get(), 0);
        let lines = lines.into_inner();
        assert_eq!(lines.len(), RESELECT_AT_MS.len());
        assert!(lines.iter().all(|l| is_valid_reselect_line(l)));
    }

    #[test]
    fn focus_reconnect_focus_in_before_grace_expires_makes_zero_calls() {
        use std::cell::{Cell, RefCell};
        let round = Cell::new(0usize);
        let calls = Cell::new(0usize);
        let lines = RefCell::new(Vec::new());
        let clock = Cell::new(0u64);
        reselect_rounds_with_focus(
            |at| {
                round.set(round.get() + 1);
                let ms = at.as_millis() as u64;
                clock.set(ms);
                Some(ms)
            },
            || clock.get(),
            || Some(5),
            || round.get() >= 3, // FocusIn arrives at round 3 (500 ms), before grace (1005 ms)
            || panic!("focused before grace expired; must not read"),
            || {
                calls.set(calls.get() + 1);
                CallOutcome::Ok
            },
            |l| lines.borrow_mut().push(l),
        );
        assert_eq!(calls.get(), 0);
        let lines = lines.into_inner();
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[2], "bopomola-engine: reselect round 3 global=none call=none created=true");
        assert!(lines.iter().all(|l| is_valid_reselect_line(l)));
    }

    #[test]
    fn first_created_ms_ignores_second_create_engine_and_clamps_sentinel() {
        use std::sync::atomic::AtomicU64;
        let slot = AtomicU64::new(CREATED_UNSET);
        assert_eq!(first_created_ms(&slot), None);
        note_first_created_ms(&slot, 12);
        assert_eq!(first_created_ms(&slot), Some(12));
        // Second CreateEngine does not reset first_created_ms.
        note_first_created_ms(&slot, 999);
        assert_eq!(first_created_ms(&slot), Some(12));

        // Saturated u64::MAX clamps to u64::MAX - 1 so it is never mistaken for CREATED_UNSET (`SEC-07`).
        let sat = AtomicU64::new(CREATED_UNSET);
        note_first_created_ms(&sat, u64::MAX);
        assert_eq!(first_created_ms(&sat), Some(CREATED_UNSET - 1));
    }

    #[test]
    fn focus_reconnect_retries_unknown_then_calls_once_and_emits_valid_lines() {
        use std::cell::{Cell, RefCell};
        let seen_seq = [Seen::Unknown, Seen::Unset, Seen::Ours];
        let idx = Cell::new(0usize);
        let calls = RefCell::new(Vec::new());
        let cur_round = Cell::new(0usize);
        let lines = RefCell::new(Vec::new());
        let clock = Cell::new(0u64);
        reselect_rounds_with_focus(
            |at| {
                cur_round.set(cur_round.get() + 1);
                let ms = at.as_millis() as u64;
                clock.set(ms);
                Some(ms)
            },
            || clock.get(),
            || Some(5),
            || false,
            || {
                let s = seen_seq[idx.get()];
                idx.set(idx.get() + 1);
                s
            },
            || {
                calls.borrow_mut().push(cur_round.get());
                CallOutcome::Err("org.freedesktop.DBus.Error.NoReply".into())
            },
            |l| lines.borrow_mut().push(l),
        );
        // Round 5 reads Unknown (continues), Round 6 reads Unset -> 1 call and returns immediately.
        assert_eq!(calls.into_inner(), [6]);
        let lines = lines.into_inner();
        assert_eq!(lines.len(), 6);
        assert_eq!(lines[4], "bopomola-engine: reselect round 5 global=unknown call=none created=true");
        assert_eq!(
            lines[5],
            "bopomola-engine: reselect round 6 global=unset call=org.freedesktop.DBus.Error.NoReply created=true"
        );
        assert!(lines.iter().all(|l| is_valid_reselect_line(l)));
    }

    #[test]
    fn focus_reconnect_post_read_past_5s_cap_aborts_without_calling() {
        use std::cell::{Cell, RefCell};
        let clock = Cell::new(0u64);
        let calls = Cell::new(0usize);
        let lines = RefCell::new(Vec::new());
        // Created at 3900 ms -> grace expires at 4900 ms; Round 8 (5000 ms) reads GlobalEngine,
        // which takes 500 ms (clock advances to 5500 ms > 5000 ms cap) -> must NOT call SetGlobalEngine.
        reselect_rounds_with_focus(
            |at| {
                let ms = at.as_millis() as u64;
                clock.set(ms);
                Some(ms)
            },
            || clock.get(),
            || Some(3900),
            || false,
            || {
                clock.set(clock.get() + 500);
                Seen::Ours
            },
            || {
                calls.set(calls.get() + 1);
                CallOutcome::Ok
            },
            |l| lines.borrow_mut().push(l),
        );
        assert_eq!(calls.get(), 0);
        let lines = lines.into_inner();
        assert_eq!(lines.len(), RESELECT_AT_MS.len());
        assert_eq!(lines[7], "bopomola-engine: reselect round 8 global=ours call=none created=true");
        assert!(lines.iter().all(|l| is_valid_reselect_line(l)));
    }
}

#[cfg(test)]
mod hostile_tests {
    use super::*;

    /// SplitMix64: the same numbers on every run.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        }
        fn below(&mut self, n: usize) -> usize {
            (self.next() % n as u64) as usize
        }
    }

    #[test]
    fn odd_engine_descriptions_have_no_name() {
        let desc = |ty: &str, third: Option<Value<'static>>| {
            let b = StructureBuilder::new().add_field(ty.to_string()).add_field(no_attachments());
            let b = match third {
                Some(Value::Str(s)) => b.add_field(s.as_str().to_string()),
                Some(Value::U32(n)) => b.add_field(n),
                _ => b,
            };
            Value::from(b.build().unwrap())
        };
        let good = || desc("IBusEngineDesc", Some(Value::from("bopomola")));
        let mut deep = good();
        for _ in 0..60 {
            deep = Value::new(deep);
        }
        assert_eq!(global_engine(Ok(&deep)), GlobalEngine::Named("bopomola".into()));
        for bad in [
            desc("IBusEngineDesc", None),
            desc("IBusEngineDesc", Some(Value::from(7u32))),
            desc("IBusText", Some(Value::from("bopomola"))),
            Value::from(vec![1u32, 2]),
            Value::from(7i32),
        ] {
            assert_eq!(engine_desc_name(&bad), None);
            assert_eq!(global_engine(Ok(&bad)), GlobalEngine::Unknown);
        }
    }

    #[test]
    fn random_version_strings_never_panic() {
        for bad in ["4294967296.1.1", ".1.2", "１.５.２９"] {
            assert_eq!(parse_version(bad), None, "{bad:?}");
        }
        assert_eq!(parse_version("IBus 1.5.29.1"), Some((1, 5, 29)));
        assert_eq!(parse_version(&"1".repeat(100_000)), None);
        const SEED: u64 = 0x7E25;
        const CHARS: [char; 10] = ['1', '5', '2', '9', '.', '.', ' ', '-', '字', '\n'];
        let mut rng = Rng(SEED);
        let mut parsed = 0;
        for _ in 0..20_000 {
            let s: String = (0..rng.below(16)).map(|_| CHARS[rng.below(CHARS.len())]).collect();
            parsed += usize::from(parse_version(&s).is_some());
        }
        assert!(parsed > 200, "{parsed}");
    }

    #[test]
    fn random_text_gives_adjoining_spans_and_a_cursor_inside() {
        const SEED: u64 = 0x59A5;
        let mut rng = Rng(SEED);
        let (mut split, mut surrogates) = (0, 0);
        for round in 0..50_000 {
            let units: Vec<u16> = (0..rng.below(12))
                .map(|_| match rng.below(4) {
                    0 => 0xD800 + (rng.next() % 0x800) as u16,
                    1 => rng.next() as u16,
                    _ => 0x4E00 + (rng.next() % 0x100) as u16,
                })
                .collect();
            surrogates += usize::from(units.iter().any(|u| (0xD800..0xE000).contains(u)));
            let mut at = || [rng.below(14) as u32, rng.below(14) as u32, u32::MAX][rng.below(3)];
            let active = (at(), at());
            let info = || format!("seed {SEED:#x} round {round} {units:04x?} {active:?}");
            let n = utf16(&units).chars().count() as u32;
            let spans = hint_spans(&units, active);
            let mut end = 0;
            for &(_, a, b) in &spans {
                assert!(a == end && b > a, "{} {spans:?}", info());
                end = b;
            }
            assert_eq!(end, n, "{} {spans:?}", info());
            split += usize::from(spans.len() > 1);
            let cursors: Vec<u32> = (0..=units.len() as u32 + 1).chain([u32::MAX]).map(|c| cursor_chars(&units, c)).collect();
            assert!(cursors.is_sorted() && cursors.last() == Some(&n), "{} {cursors:?}", info());
        }
        assert!(split > 5_000 && surrogates > 10_000, "{split} {surrogates}");
    }

    #[test]
    fn random_error_names_stay_on_one_journal_line() {
        const SEED: u64 = 0x10C;
        const PARTS: [&str; 9] = ["org.freedesktop", ".DBus", "Error", "\n", "MESSAGE=", "\r", " ", "字", "\0"];
        let mut rng = Rng(SEED);
        let (mut named, mut hidden) = (0, 0);
        for round in 0..20_000 {
            let name: String = (0..rng.below(5)).map(|_| PARTS[rng.below(if round % 2 == 0 { 3 } else { PARTS.len() })]).collect();
            let line = reselect_line(3, Some(Seen::Unset), &CallOutcome::Err(name.clone()), false);
            let plain = !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '.');
            assert!(line.contains(&format!(" call={} ", if plain { &name } else { "failed" })), "seed {SEED:#x} round {round} {name:?}");
            let d = journal_datagram(&line);
            assert!(!line.contains('\n') && d.ends_with('\n') && d.lines().count() == 3, "seed {SEED:#x} round {round} {name:?}");
            if plain { named += 1 } else { hidden += 1 }
        }
        assert!(named > 5_000 && hidden > 5_000, "{named} {hidden}");
    }
}
