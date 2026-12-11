//! IBus serialised objects as D-Bus values (LINUX-C1 §2.2 item 4). IBus sends every object as a variant holding a struct whose first
//! field is the type name and second an `a{sv}` of attachments: `IBusText` is `(sa{sv}sv)` with the attribute list in the last
//! variant, `IBusAttrList` is `(sa{sv}av)`, `IBusAttribute` is `(sa{sv}uuuu)`, `IBusLookupTable` is `(sa{sv}uubbiavav)`, `IBusProperty` is
//! `(sa{sv}suvsvbbuvv)` (key, type, label, icon, tooltip, sensitive, visible, state, sub-properties, symbol) and `IBusPropList` is `(sa{sv}av)`.
//! Nothing here derives `Debug`: the values carry typed text (R2).

use std::collections::HashMap;
use zbus::zvariant::{StructureBuilder, Value};

/// `IBUS_ATTR_TYPE_UNDERLINE` and `IBUS_ATTR_UNDERLINE_SINGLE`.
pub const ATTR_TYPE_UNDERLINE: u32 = 1;
pub const ATTR_UNDERLINE_SINGLE: u32 = 1;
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

/// An `IBusText` variant. `underline_chars`: underline the whole text (`[0, len)` in characters) when true.
pub fn text(s: &str, underline_chars: bool) -> Value<'static> {
    Value::new(text_struct(s, underline_chars))
}

/// The `IBusText` structure itself, for a field of another object (`StructureBuilder::add_field` makes the one variant such a field needs).
fn text_struct(s: &str, underline_chars: bool) -> Value<'static> {
    let attrs: Vec<Value<'static>> = if underline_chars && !s.is_empty() {
        vec![attribute(ATTR_TYPE_UNDERLINE, ATTR_UNDERLINE_SINGLE, 0, s.chars().count() as u32)]
    } else {
        Vec::new()
    };
    let list = StructureBuilder::new()
        .add_field("IBusAttrList".to_string())
        .add_field(no_attachments())
        .add_field(attrs)
        .build()
        .expect("IBusAttrList has fields");
    let t = StructureBuilder::new()
        .add_field("IBusText".to_string())
        .add_field(no_attachments())
        .add_field(s.to_string())
        // add_field already wraps a Value in one variant: wrapping here too made it v(v(...)), which ibus-daemon rejects.
        .add_field(Value::from(list))
        .build()
        .expect("IBusText has fields");
    Value::from(t)
}

/// `IBusPropType` toggle and `IBusPropState` unchecked / checked.
pub const PROP_TYPE_TOGGLE: u32 = 1;
pub const PROP_STATE_UNCHECKED: u32 = 0;
pub const PROP_STATE_CHECKED: u32 = 1;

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
        .add_field(text_struct(label, false))
        .add_field(String::new()) // icon
        .add_field(text_struct(tooltip, false))
        .add_field(true) // sensitive
        .add_field(true) // visible
        .add_field(if checked { PROP_STATE_CHECKED } else { PROP_STATE_UNCHECKED })
        .add_field(Value::from(empty_list))
        .add_field(text_struct(symbol, false))
        .build()
        .expect("IBusProperty has fields");
    Value::new(Value::from(p))
}

/// An `IBusPropList` variant of `props` (each from `toggle_property`).
pub fn prop_list(props: Vec<Value<'static>>) -> Value<'static> {
    let l = StructureBuilder::new()
        .add_field("IBusPropList".to_string())
        .add_field(no_attachments())
        .add_field(props)
        .build()
        .expect("IBusPropList has fields");
    Value::new(Value::from(l))
}

/// An `IBusLookupTable` variant holding exactly one page: `candidates` with labels 1..n, the cursor on `cursor` (or hidden).
pub fn lookup_table(candidates: &[String], cursor: Option<u32>, vertical: bool) -> Value<'static> {
    let cands: Vec<Value<'static>> = candidates.iter().map(|c| text(c, false)).collect();
    let labels: Vec<Value<'static>> = (1..=candidates.len()).map(|i| text(&(i % 10).to_string(), false)).collect();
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
    Value::new(Value::from(t))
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
const RESELECT_CAP: std::time::Duration = std::time::Duration::from_secs(5);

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

/// The reselection after a restart (LINUX-C2S §2.4 item 1, revised 2026-12-10: one call is missed on IBus 1.5.35 when it lands
/// before ibus-daemon has dropped the dead engine). Round by round at `RESELECT_AT_MS`: `wait(at)` sleeps until then (false: past
/// the cap, stop); a received `CreateEngine` (`created`) stops; otherwise `read` the global engine and call `SetGlobalEngine` only
/// when it is unset. `ours` (only the dead engine can still be attached: a new one always goes through our Factory) and unknown
/// skip the round; another name stops for good (the user switched away; never switch them back). `SetGlobalEngine` cancels any
/// pending engine change on the focused context, GNOME Shell's included, hence the call on unset only. One `record` per round.
pub fn reselect_rounds(
    mut wait: impl FnMut(std::time::Duration) -> bool,
    created: impl Fn() -> bool,
    mut read: impl FnMut() -> Seen,
    mut call: impl FnMut() -> CallOutcome,
    mut record: impl FnMut(String),
) {
    for (i, ms) in RESELECT_AT_MS.iter().enumerate() {
        let round = i + 1;
        if !wait(std::time::Duration::from_millis(*ms)) {
            return;
        }
        if created() {
            record(reselect_line(round, None, &CallOutcome::None, true));
            return;
        }
        let seen = read();
        let outcome = if seen == Seen::Unset { call() } else { CallOutcome::None };
        record(reselect_line(round, Some(seen), &outcome, created()));
        if seen == Seen::Other {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let t = lookup_table(&["測試".to_string(), "側室".to_string()], Some(1), false);
        assert_eq!(inner_sig(&t), "(sa{sv}uubbiavav)");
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
}
