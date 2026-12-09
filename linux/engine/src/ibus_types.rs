//! IBus serialised objects as D-Bus values (LINUX-C1 §2.2 item 4). IBus sends every object as a variant holding a struct whose first
//! field is the type name and second an `a{sv}` of attachments: `IBusText` is `(sa{sv}sv)` with the attribute list in the last
//! variant, `IBusAttrList` is `(sa{sv}av)`, `IBusAttribute` is `(sa{sv}uuuu)`, `IBusLookupTable` is `(sa{sv}uubbiavav)`.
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
    Value::new(Value::from(t))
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

/// Whether to call `SetGlobalEngine(engine)`: only when nothing is selected or `engine` already is. Another source (the user
/// switched away before the crash) is left alone: re-selecting would type with this engine while GNOME's top bar shows the other.
pub fn should_reselect(g: &GlobalEngine, engine: &str) -> bool {
    match g {
        GlobalEngine::Unset => true,
        GlobalEngine::Named(n) => n == engine,
        GlobalEngine::Unknown => false,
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

    #[test]
    fn reselect_only_when_unset_or_ours() {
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
        assert!(should_reselect(&global_engine(Ok(&ours)), "bopomola"));
        assert!(!should_reselect(&global_engine(Ok(&other)), "bopomola"));
        assert!(should_reselect(&global_engine(Err(Some("No global engine."))), "bopomola"));
        assert!(!should_reselect(&global_engine(Err(Some("Connection closed"))), "bopomola"));
        assert!(!should_reselect(&global_engine(Err(None)), "bopomola"));
        assert!(!should_reselect(&global_engine(Ok(&Value::from(7u32))), "bopomola"));
    }
}
