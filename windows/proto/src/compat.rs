//! The wire formats of released DLLs that a newer host still speaks (WIN-PROTO-COMPAT §4.1–§4.5).
//!
//! An app that was open during an upgrade keeps the old DLL until it is closed. The host pins a connection to the protocol of its first
//! `Hello` (`HostSession::accepting`), reads its messages with `decode_client_as` and answers through `to_wire`, the only way out to an old
//! DLL. Everything a released DLL checks is frozen here: its layouts, its limits, its value ranges and its text rules. A later change to
//! `lib.rs` must not move them.
//!
//! - To an old DLL: the frozen limits and checks, so a rule relaxed later never sends it something it takes for a malformed message.
//! - From an old DLL: the stricter of the frozen and the current rule, so a rule tightened later holds for old connections too.
//!
//! R2: messages carry typed text, so nothing here derives `Debug` but the version itself.

use crate::wipe::Zeroed;
use crate::{
    decode_client, decode_hello, encode_server, header, out_room, polled_room, ClientConfig, ClientMsg, Dec, Enc, Key, MenuAction, Out, PollResult, ServerMsg, T_BUSY,
    T_CONFIG, T_GET_CONFIG, T_HELLO, T_INSERT_SYMBOL, T_KEY, T_MENU_ACTION, T_NOT_READY, T_OUT, T_PAGE, T_PICK, T_POLL, T_POLLED, T_REFUSE, T_RELEASE,
    T_RESET, T_SET_ASCII, T_SET_FULL_WIDTH, T_WELCOME, NO_TEXT,
};

/// The protocol of one connection. Every version has a name of its own, the newest included: when `PROTO` moves on, `V21` stays what it is
/// and gets its own frozen codec here.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum WireVer {
    /// 1.2.0, 1.2.1, 1.2.2.
    V12,
    /// 1.3.0.
    V17,
    /// 1.3.1.
    V18,
    /// 1.3.2.
    V19,
    /// 1.4.0.
    V20,
    /// This build: the codec of `lib.rs`.
    V21,
}

impl WireVer {
    /// The number in the header of every message of the connection.
    pub const fn proto(self) -> u16 {
        match self {
            Self::V12 => 12,
            Self::V17 => 17,
            Self::V18 => 18,
            Self::V19 => 19,
            Self::V20 => 20,
            Self::V21 => 21,
        }
    }

    /// Whether the DLL at the other end is older than this host. It then runs in its degraded mode (`build_hash` differs), which draws less than
    /// the core can offer (§4.3.1).
    pub const fn is_old(self) -> bool {
        !matches!(self, Self::V21)
    }

    /// Whether its `Out` says if the document is in full-width mode. The older DLLs never see that state, so the host does not keep it for them (§4.3b).
    pub const fn knows_full_width(self) -> bool {
        matches!(self, Self::V18 | Self::V19 | Self::V20 | Self::V21)
    }

    /// Whether its `ClientConfig` has `shift_punct` and `ctrl_punct_mode` and its `Out` says which keys pick the cells (`candidate_keys`). It then takes and
    /// labels the keys as the user set them, so the core may too; the older DLLs go by the key scheme and number the cells 1-9 whatever is set (§4.3.1).
    pub const fn knows_v20_habits(self) -> bool {
        matches!(self, Self::V20 | Self::V21)
    }

    /// The message types an old DLL may send. What is not listed is refused: `GetDiag`, `ClearLearning` and those about the words the user added belong
    /// to the settings app, which is always of the host's own version, `SetApp` to Linux, and later types did not exist.
    const fn may_send(self, ty: u16) -> bool {
        match ty {
            T_HELLO | T_KEY | T_RELEASE | T_RESET | T_POLL | T_GET_CONFIG | T_PICK | T_SET_ASCII | T_PAGE | T_MENU_ACTION => true,
            T_SET_FULL_WIDTH => matches!(self, Self::V18 | Self::V19 | Self::V20),
            T_INSERT_SYMBOL => matches!(self, Self::V19 | Self::V20),
            _ => false,
        }
    }

    /// The highest `MenuAction` its taskbar menu knows.
    const fn menu_action_max(self) -> u8 {
        match self {
            Self::V12 => 12,
            Self::V17 | Self::V18 | Self::V19 | Self::V20 | Self::V21 => 13,
        }
    }

    /// The word packs its `ClientConfig` can name.
    const fn packs_mask(self) -> u32 {
        match self {
            Self::V12 => 0x7F,
            Self::V17 | Self::V18 | Self::V19 | Self::V20 | Self::V21 => 0x1FF,
        }
    }
}

/// One old protocol the host speaks. Refusing a version altogether is taking its row out of the list the host passes to
/// `HostSession::accepting`.
pub struct OldWire {
    pub ver: WireVer,
    pub proto: u16,
    /// The released versions that speak it.
    pub releases: &'static str,
    /// Whether a connection of this version may write learned choices, on top of every other condition. It only ever narrows.
    pub learn_write: bool,
    /// When the row and its frozen codec go away.
    pub retire_when: &'static str,
}

/// The old protocols the Windows host speaks (§4.5). A PR that raises `PROTO` freezes the version before it as a named `WireVer` with its own codec,
/// and decides which rows stay.
pub const OLD_WIRES: [OldWire; 5] = [
    OldWire {
        ver: WireVer::V12,
        proto: 12,
        releases: "1.2.0, 1.2.1, 1.2.2",
        learn_write: true,
        retire_when: "upgrading straight from 1.2.x is no longer supported",
    },
    OldWire {
        ver: WireVer::V17,
        proto: 17,
        releases: "1.3.0",
        learn_write: true,
        retire_when: "upgrading straight from 1.3.0 is no longer supported",
    },
    OldWire {
        ver: WireVer::V18,
        proto: 18,
        releases: "1.3.1",
        learn_write: true,
        retire_when: "upgrading straight from 1.3.1 is no longer supported",
    },
    OldWire {
        ver: WireVer::V19,
        proto: 19,
        releases: "1.3.2",
        learn_write: true,
        retire_when: "upgrading straight from 1.3.2 is no longer supported",
    },
    OldWire {
        ver: WireVer::V20,
        proto: 20,
        releases: "1.4.0",
        learn_write: true,
        retire_when: "upgrading straight from 1.4.0 is no longer supported",
    },
];

/// The limits of `lib.rs` and `settings.rs` in 1.2.0 to 1.4.0. All of those releases have the same values; where they differ, `WireVer` says so.
mod old {
    pub const MAX_LEN: usize = 64 * 1024;
    pub const APP_ID_MAX_UTF16: usize = 256;
    pub const LEFT_MAX_UTF16: usize = 256;
    pub const CAND_MAX: usize = 45;
    pub const CAND_MAX_UTF16: usize = 64;
    pub const HALF_PUNCT_ALL_MASK: u32 = 0x07FF_FFFF;
    pub const CANDIDATE_SIZE_MAX: u8 = 2;
    pub const SPACE_BEHAVIOR_MAX: u8 = 2;
    /// Of 1.3.2, the first with `InsertSymbol`.
    pub const SYMBOL_MAX_UTF16: usize = 16;
    pub const SYMBOL_MAX_SCALARS: usize = 8;
    /// Of 1.4.0, the first with these fields.
    pub const SHIFT_PUNCT_MAX: u8 = 1;
    pub const CTRL_PUNCT_MODE_MAX: u8 = 2;
    pub const SELECTION_KEYS_MAX: u8 = 1;
    pub const USER_WORD_RESULT_MAX: u8 = 7;
}

const fn stricter(a: usize, b: usize) -> usize {
    if a < b {
        a
    } else {
        b
    }
}

/// `text_ok` of 1.2.0 to 1.4.0.
fn old_text_ok(s: &[u16]) -> bool {
    char::decode_utf16(s.iter().copied()).all(|c| c.is_ok_and(|c| !c.is_control()))
}

/// `line_text_ok` of 1.2.0 to 1.4.0.
fn old_line_text_ok(s: &[u16]) -> bool {
    char::decode_utf16(s.iter().copied()).all(|c| c.is_ok_and(|c| !c.is_control() && !matches!(c, '\u{2028}' | '\u{2029}')))
}

/// `cand_ok` of 1.2.0 to 1.4.0.
fn old_cand_ok(c: &[u16]) -> bool {
    !c.is_empty()
        && c.len() <= old::CAND_MAX_UTF16
        && old_text_ok(c)
        && char::decode_utf16(c.iter().copied())
            .all(|c| c.is_ok_and(|c| !matches!(c, '\u{2028}' | '\u{2029}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')))
}

/// `symbol_utf16_ok` of 1.3.2 and 1.4.0: a text as in `old_cand_ok`, of at most 16 units and 8 characters. (Its 32 bytes of UTF-8 are no limit of
/// their own: 8 characters take no more.)
fn old_symbol_ok(s: &[u16]) -> bool {
    s.len() <= old::SYMBOL_MAX_UTF16 && old_cand_ok(s) && char::decode_utf16(s.iter().copied()).count() <= old::SYMBOL_MAX_SCALARS
}

/// `out_ok` of 1.2.0 to 1.4.0. Up to 1.3.1 an open candidate window needs a composition; from 1.3.2 on one without is taken (the symbol menu). The DLL then
/// shows nothing of it while the host is of another build (`sanitize_mismatched_out`), so the core of an old owner does not make one (§4.3.1). 1.4.0 also
/// checks the three fields it added.
fn old_out_ok(ver: WireVer, o: &Out) -> bool {
    let pre_len = o.preedit.len() as u64;
    let span_ok = |start: u32, len: u32| u64::from(start) + u64::from(len) <= pre_len;
    if u64::from(o.cursor_utf16) > pre_len
        || !old_text_ok(&o.commit)
        || !old_text_ok(&o.preedit)
        || o.candidate_vertical > 2
        || !matches!(o.candidate_columns, 0 | 3 | 9)
        || !span_ok(o.english_run_utf16_start, o.english_run_utf16_len)
        || !span_ok(o.active_span_utf16_start, o.active_span_utf16_len)
        || !span_ok(o.unfinished_span_utf16_start, o.unfinished_span_utf16_len)
        || (o.unfinished_span_utf16_len == 0 && o.unfinished_span_utf16_start != 0)
        || o.candidates.len() > old::CAND_MAX
    {
        return false;
    }
    let marking_ok = !o.user_word_marking || (o.user_word_result == 0 && o.active_span_utf16_len != 0 && o.candidate_selected == -1);
    if ver == WireVer::V20 && (o.candidate_keys > old::SELECTION_KEYS_MAX || o.user_word_result > old::USER_WORD_RESULT_MAX || !marking_ok) {
        return false;
    }
    let n = o.candidates.len();
    if n == 0 {
        return o.candidate_selected == -1 && o.candidate_first == 0 && o.candidate_total == 0 && o.candidate_columns == 0;
    }
    if !o.candidates.iter().all(|c| old_cand_ok(c)) || (o.preedit.is_empty() && !matches!(ver, WireVer::V19 | WireVer::V20)) {
        return false;
    }
    if o.candidate_selected == -1 {
        return !o.preedit.is_empty() && n <= 9 && o.candidate_first == 0 && o.candidate_total == n as u32 && o.candidate_columns == 0 && o.candidate_vertical != 1;
    }
    usize::try_from(o.candidate_selected).is_ok_and(|sel| sel < n) && u64::from(o.candidate_first) + n as u64 <= u64::from(o.candidate_total)
}

/// `snapshot_ok` of 1.2.0 to 1.4.0.
fn old_snapshot_ok(ver: WireVer, o: &Out) -> bool {
    old_out_ok(ver, o)
        && o.ran
        && !o.core_error
        && !o.took_over
        && o.commit.is_empty()
        && !o.preedit.is_empty()
        && (ver != WireVer::V20 || o.user_word_result == 0)
        && (o.candidate_selected == -1 || (o.candidate_selected == 0 && o.candidate_first == 0 && o.candidate_columns == 0))
}

/// The config as `ver` can take it (§4.3 step 1). Only 1.2.x lacks values: the later word packs are left out of the mask, and the
/// Pinyin–Shuangpin punctuation layout (3) becomes 0. Not 1: the old DLL would then eat Shift+2 to Shift+8, which the core passes on.
fn clamp_config(ver: WireVer, mut c: ClientConfig) -> ClientConfig {
    if ver == WireVer::V12 {
        c.loaded_packs_mask &= ver.packs_mask();
        if c.punct_layout == 3 {
            c.punct_layout = 0;
        }
    }
    c
}

/// The value ranges `ver` checks when it decodes a `ClientConfig`.
fn old_config_ok(ver: WireVer, c: &ClientConfig) -> bool {
    let punct_ok = match ver {
        WireVer::V12 => c.punct_layout <= 1,
        WireVer::V17 | WireVer::V18 | WireVer::V19 | WireVer::V20 | WireVer::V21 => matches!(c.punct_layout, 0 | 1 | 3),
    };
    punct_ok
        && c.key_scheme <= 1
        && c.layout <= 3
        && c.half_punct_mask <= old::HALF_PUNCT_ALL_MASK
        && c.shift_side <= 2
        && c.profile_mode <= 2
        && c.rerank_levels_mask <= 7
        && c.learning_status_flags <= 3
        && c.loaded_packs_mask <= ver.packs_mask()
        && c.app_chat_state <= 2
        && c.candidate_size <= old::CANDIDATE_SIZE_MAX
        && (ver == WireVer::V12 || c.space_behavior <= old::SPACE_BEHAVIOR_MAX)
        && (ver != WireVer::V20 || (c.shift_punct <= old::SHIFT_PUNCT_MAX && c.ctrl_punct_mode <= old::CTRL_PUNCT_MODE_MAX))
}

/// `ClientConfig`: 38 bytes in 1.2.x, 44 in 1.3.0 to 1.3.2, 46 in 1.4.0 (`shift_punct` and `ctrl_punct_mode`).
fn enc_old_config(e: &mut Enc, ver: WireVer, c: &ClientConfig) {
    e.u64(c.config_gen);
    e.u8(c.key_scheme);
    e.u8(c.layout);
    e.u8(c.punct_layout);
    e.u32(c.half_punct_mask);
    e.flag(c.english);
    e.flag(c.shift_toggle);
    e.u8(c.shift_side);
    e.flag(c.cjk_spacing);
    e.flag(c.prediction);
    e.flag(c.browser_first_syllable);
    e.flag(c.abbreviation);
    e.flag(c.candidate_vertical);
    e.u8(c.profile_mode);
    e.flag(c.diag_log);
    e.u8(c.rerank_levels_mask);
    e.u8(c.learning_status_flags);
    e.flag(c.demote_sensitive);
    e.flag(c.rerank);
    if ver == WireVer::V12 {
        e.u8(c.loaded_packs_mask as u8);
    } else {
        e.u32(c.loaded_packs_mask);
    }
    e.u8(c.app_chat_state);
    e.u16(c.update_avail.0);
    e.u16(c.update_avail.1);
    e.u16(c.update_avail.2);
    e.u8(c.candidate_size);
    if ver != WireVer::V12 {
        e.flag(c.ctrl_punct);
        e.u8(c.space_behavior);
        e.flag(c.simplified_output);
    }
    if ver == WireVer::V20 {
        e.u8(c.shift_punct);
        e.u8(c.ctrl_punct_mode);
    }
}

/// `Out`: a fixed part of 56 bytes up to 1.3.0, 57 in 1.3.1 and 1.3.2 (`full_width`) and 60 in 1.4.0 (the keys that pick, and the marked word), then the
/// texts.
fn enc_old_out(e: &mut Enc, ver: WireVer, o: &Out) {
    e.u64(o.config_gen);
    e.flag(o.ran);
    e.flag(o.core_error);
    e.flag(o.took_over);
    e.flag(o.handled);
    e.flag(o.pending);
    e.flag(o.pred_pending);
    if ver.knows_full_width() {
        e.flag(o.full_width);
    }
    e.u32(o.cursor_utf16);
    e.u32(o.candidate_selected as u32);
    e.u32(o.candidate_first);
    e.u32(o.candidate_total);
    e.u8(o.candidate_vertical);
    e.u8(o.candidate_columns);
    e.u32(o.english_run_utf16_start);
    e.u32(o.english_run_utf16_len);
    e.u32(o.active_span_utf16_start);
    e.u32(o.active_span_utf16_len);
    e.u32(o.unfinished_span_utf16_start);
    e.u32(o.unfinished_span_utf16_len);
    if ver == WireVer::V20 {
        e.u8(o.candidate_keys);
        e.flag(o.user_word_marking);
        e.u8(o.user_word_result);
    }
    e.text(&o.commit);
    e.text(&o.preedit);
    e.u32(o.candidates.len() as u32);
    for c in &o.candidates {
        e.text(c);
    }
}

/// The bytes of `msg` for a connection of `ver`: the single exit to every client (§4.3). For this build's own version it is
/// `encode_server`, unchanged. For an old one it clamps the config to the values that version knows, then applies that version's own checks.
///
/// `None`: the message does not pass, or is longer than a message may be. The caller drops the connection and counts it, without the text; it
/// sends nothing in its place, because a made-up answer could insert or delete text the user did not type. Reaching this is a defect.
pub fn to_wire(ver: WireVer, seq: u64, msg: &ServerMsg) -> Option<Vec<u8>> {
    if !ver.is_old() {
        return encode_server(seq, msg);
    }
    let start = |ty: u16| Enc::new(ver.proto(), ty, seq, NO_TEXT);
    let start_text = |ty: u16, room: usize| Enc::new(ver.proto(), ty, seq, room);
    let config = |c: &ClientConfig| Some(clamp_config(ver, *c)).filter(|c| old_config_ok(ver, c));
    let e = match msg {
        ServerMsg::Welcome { build_hash, config: c } => {
            let c = config(c)?;
            let mut e = start(T_WELCOME);
            e.u64(*build_hash);
            enc_old_config(&mut e, ver, &c);
            e
        }
        ServerMsg::Config(c) => {
            let c = config(c)?;
            let mut e = start(T_CONFIG);
            enc_old_config(&mut e, ver, &c);
            e
        }
        ServerMsg::Refuse { reason } => {
            let mut e = start(T_REFUSE);
            e.u32(*reason);
            e
        }
        ServerMsg::NotReady => start(T_NOT_READY),
        ServerMsg::Busy => start(T_BUSY),
        ServerMsg::Out(o) => {
            if !old_out_ok(ver, o) {
                return None;
            }
            let mut e = start_text(T_OUT, out_room(o));
            enc_old_out(&mut e, ver, o);
            e
        }
        ServerMsg::Polled(p) => {
            let mut e = start_text(T_POLLED, polled_room(p));
            e.u8(match p.what {
                PollResult::Idle => 0,
                PollResult::Running => 1,
                PollResult::Snapshot { .. } => 2,
            });
            e.u64(p.config_gen);
            e.flag(p.pending);
            e.flag(p.pred_pending);
            if let PollResult::Snapshot { snap, out } = &p.what {
                if !old_snapshot_ok(ver, out) {
                    return None;
                }
                e.u64(*snap);
                enc_old_out(&mut e, ver, out);
            }
            e
        }
        // Answers to messages an old DLL may not send.
        ServerMsg::Diag { .. }
        | ServerMsg::Cleared { .. }
        | ServerMsg::UserWords(_)
        | ServerMsg::UserWordsDone { .. }
        | ServerMsg::ImportUserWordsResult(_)
        | ServerMsg::InspectReadingResult(_) => return None,
    };
    let f = Zeroed::new(e.finish()?);
    (f.len() <= old::MAX_LEN).then(|| f.into_inner())
}

/// A message to the host on a connection of `ver`: only the types that version may send, only its protocol number. For this build's own version
/// it is `decode_client`, unchanged.
pub fn decode_client_as(ver: WireVer, frame: &[u8]) -> Option<(u64, ClientMsg)> {
    if !ver.is_old() {
        return decode_client(frame);
    }
    let h = header(frame)?;
    if h.proto != ver.proto() || !ver.may_send(h.ty) || frame.len() > old::MAX_LEN {
        return None;
    }
    let mut d = Dec(&frame[crate::HEADER_LEN..]);
    let m = match h.ty {
        T_HELLO => {
            let hello = decode_hello(&mut d)?;
            let ClientMsg::Hello { app_id, .. } = &hello else { return None };
            if app_id.len() > old::APP_ID_MAX_UTF16 || !old_line_text_ok(app_id) {
                drop(Zeroed::new(hello));
                return None;
            }
            hello
        }
        T_KEY => {
            let ctx = d.u64()?;
            let key = Key { kind: d.u32()?, ch: d.u32()?, modifiers: d.u32()? };
            let allow_learning = d.flag()?;
            let left_context = d.checked_text(stricter(old::LEFT_MAX_UTF16, crate::LEFT_MAX_UTF16), |s| old_line_text_ok(s) && crate::line_text_ok(s))?;
            ClientMsg::Key { ctx, key, allow_learning, left_context: left_context.into_inner() }
        }
        T_RELEASE => ClientMsg::Release { ctx: d.u64()? },
        T_RESET => ClientMsg::Reset { ctx: d.u64()? },
        T_POLL => ClientMsg::Poll { ctx: d.u64()?, snap: d.u64()? },
        T_GET_CONFIG => ClientMsg::GetConfig,
        T_PICK => ClientMsg::Pick { ctx: d.u64()?, index: d.u32()?, allow_learning: d.flag()? },
        T_SET_ASCII => ClientMsg::SetAscii { ctx: d.u64()?, on: d.flag()?, allow_learning: d.flag()? },
        T_PAGE => {
            let ctx = d.u64()?;
            let delta = d.u8()? as i8;
            if delta != -1 && delta != 1 {
                return None;
            }
            ClientMsg::Page { ctx, delta }
        }
        T_MENU_ACTION => {
            let action = d.u8()?;
            if action > ver.menu_action_max() {
                return None;
            }
            MenuAction::from_u8(action)?;
            ClientMsg::MenuAction { action }
        }
        T_SET_FULL_WIDTH => ClientMsg::SetFullWidth { ctx: d.u64()?, on: d.flag()? },
        T_INSERT_SYMBOL => {
            let ctx = d.u64()?;
            let symbol = d.checked_text(stricter(old::SYMBOL_MAX_UTF16, crate::SYMBOL_MAX_UTF16), |s| old_symbol_ok(s) && crate::symbol_utf16_ok(s))?;
            let allow_learning = d.flag()?;
            ClientMsg::InsertSymbol { ctx, symbol_utf16: symbol.into_inner(), allow_learning }
        }
        _ => return None,
    };
    d.end(h.seq, m)
}
