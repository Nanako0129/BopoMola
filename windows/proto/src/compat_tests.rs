//! WIN-PROTO-COMPAT §6.1: the codecs of old DLLs against the bytes and the decoders of the released versions (`frozen`, `testdata/golden-*.txt`).
use crate::compat::{decode_client_as, to_wire, OldWire, WireVer, OLD_WIRES};
use crate::frozen::{v12, v17, v18, v19, v20};
use crate::inspect::{InspectCandidate, InspectGroup, InspectReadingResult};
use crate::tests::Round;
use crate::user_words::{ImportUserWordsResult, Status, UserWord, UserWords};
use crate::*;

const OLD: [WireVer; 5] = [WireVer::V12, WireVer::V17, WireVer::V18, WireVer::V19, WireVer::V20];
const ALL: [WireVer; 6] = [WireVer::V12, WireVer::V17, WireVer::V18, WireVer::V19, WireVer::V20, WireVer::V21];

fn w(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

// ---- the golden messages ----
//
// `testdata/golden-v<PROTO>.txt` holds what the encoders of each released version wrote for the messages between the two marks below. `golden-v19.txt` is
// from 295a0e43, before 1.3.2 was released; the encoders of 1.3.2 (168b645e) write the same. `golden-v20.txt` is from the commit that added
// `Out.user_word_marking` and `Out.user_word_result`, the last change to the bytes of PROTO 20 before its first release; the encoders of 1.4.0 (fe5ddf80)
// write the same. `golden-v21.txt` is from the commit that added the messages of PROTO 21.
// To make one again: check the commit of its first line out in a worktree, paste the block between the marks into `mod tests` of
// `windows/proto/src/lib.rs` without the lines marked for a later protocol (`//17`, `//18`, `//19`, `//20`, `//21`), add
//     #[test]
//     fn dump() {
//         let hex = |f: Vec<u8>| f.iter().map(|b| format!("{b:02x}")).collect::<String>();
//         for (i, m) in golden_server().iter().enumerate() { println!("GOLDEN S {i} {}", hex(encode_server(0x0102_0304_0506_0700 + i as u64, m).unwrap())); }
//         for (i, m) in golden_client().iter().enumerate() { println!("GOLDEN C {i} {}", hex(encode_client(0x0102_0304_0506_0700 + i as u64, m).unwrap())); }
//     }
// and keep the lines `cargo test -p shanjie-win-proto dump -- --nocapture` prints after `GOLDEN `.

// GOLDEN-BEGIN
#[rustfmt::skip]
fn golden_config() -> ClientConfig {
    ClientConfig {
        config_gen: 0x1112_1314_1516_1718,
        key_scheme: 1,
        layout: 2,
        punct_layout: 1,
        half_punct_mask: 0x0060_99FF,
        english: true,
        shift_toggle: false,
        shift_side: 2,
        cjk_spacing: true,
        prediction: false,
        browser_first_syllable: true,
        abbreviation: false,
        candidate_vertical: true,
        profile_mode: 2,
        diag_log: false,
        rerank_levels_mask: 5,
        learning_status_flags: 3,
        demote_sensitive: false,
        rerank: true,
        loaded_packs_mask: 0x5D,
        app_chat_state: 2,
        update_avail: (0x2122, 0x2324, 0x2526),
        candidate_size: 2,
        ctrl_punct: true, //17
        space_behavior: 2, //17
        simplified_output: false, //17
        shift_punct: 1, //20
        ctrl_punct_mode: 2, //20
    }
}

#[rustfmt::skip]
fn golden_out() -> Out {
    Out {
        config_gen: 0x3132_3334_3536_3738,
        ran: true,
        core_error: false,
        took_over: true,
        handled: true,
        pending: false,
        pred_pending: true,
        full_width: true, //18
        commit: "你好😀".encode_utf16().collect(),
        preedit: "我等一下ㄋㄧ".encode_utf16().collect(),
        cursor_utf16: 5,
        candidate_selected: 2,
        candidate_first: 9,
        candidate_total: 0x0102_0304,
        candidate_vertical: 1,
        candidate_columns: 3,
        english_run_utf16_start: 1,
        english_run_utf16_len: 2,
        active_span_utf16_start: 2,
        active_span_utf16_len: 3,
        unfinished_span_utf16_start: 4,
        unfinished_span_utf16_len: 2,
        candidate_keys: 1, //20
        user_word_marking: false, //20
        user_word_result: 6, //20
        candidates: ["你", "尼泊爾", "妳"].iter().map(|c| c.encode_utf16().collect()).collect(),
    }
}

#[rustfmt::skip]
fn golden_server() -> Vec<ServerMsg> {
    let closed = Out { candidates: vec![], candidate_selected: -1, candidate_first: 0, candidate_total: 0, candidate_vertical: 0, candidate_columns: 0, ..golden_out() };
    let closed = Out { user_word_marking: true, user_word_result: 0, ..closed }; //20
    let snapshot = Out { took_over: false, commit: vec![], ..closed.clone() };
    let row = Out { candidates: vec!["明天".encode_utf16().collect()], candidate_total: 1, candidate_vertical: 2, ..snapshot.clone() };
    vec![
        ServerMsg::Welcome { build_hash: 0x4142_4344_4546_4748, config: golden_config() },
        ServerMsg::Config(ClientConfig { key_scheme: 0, layout: 0, punct_layout: 0, loaded_packs_mask: 0x7F, english: false, ..golden_config() }),
        ServerMsg::Config(ClientConfig { punct_layout: 3, loaded_packs_mask: 0x1A5, simplified_output: true, ..golden_config() }), //17
        ServerMsg::Refuse { reason: REFUSE_PROTO },
        ServerMsg::Refuse { reason: REFUSE_LIMIT },
        ServerMsg::Refuse { reason: REFUSE_CLIENT },
        ServerMsg::NotReady,
        ServerMsg::Busy,
        ServerMsg::Out(golden_out()),
        ServerMsg::Out(Out { full_width: false, ..golden_out() }), //18
        ServerMsg::Out(closed),
        ServerMsg::Polled(Polled { config_gen: 0x5152_5354_5556_5758, pending: false, pred_pending: false, what: PollResult::Idle }),
        ServerMsg::Polled(Polled { config_gen: 2, pending: true, pred_pending: false, what: PollResult::Running }),
        ServerMsg::Polled(Polled { config_gen: 3, pending: false, pred_pending: true, what: PollResult::Snapshot { snap: 0x6162_6364_6566_6768, out: snapshot } }),
        ServerMsg::Polled(Polled { config_gen: 4, pending: false, pred_pending: false, what: PollResult::Snapshot { snap: 1, out: row } }),
        ServerMsg::Diag { clear_gen: 7, empty: false, text: "a\nb".encode_utf16().collect() },
        ServerMsg::Cleared { ok: true },
        ServerMsg::UserWords(golden_words()), //20
        ServerMsg::UserWordsDone { code: 8 }, //20
        ServerMsg::ImportUserWordsResult(ImportUserWordsResult { code: 0, valid_new: 0x0102_0304, duplicate: 0x0506_0708, invalid: 0x090A_0B0C, over_cap: 0x0001_0203, applied: false, errors: vec![(0x1112_1314, 5), (2, 1)] }), //21
        ServerMsg::ImportUserWordsResult(ImportUserWordsResult { code: 5, ..ImportUserWordsResult::default() }), //21
        ServerMsg::InspectReadingResult(golden_inspect()), //21
    ]
}

#[rustfmt::skip] //21
fn golden_inspect() -> InspectReadingResult { //21
    let utf16 = |s: &str| s.encode_utf16().collect::<Vec<u16>>(); //21
    let word = |word: &str, rank, source, rule_flags, context_match| InspectCandidate { word: utf16(word), rank, source, rule_flags, context_match, base_score: -7.25, effective_score: -1.5, learned_weight: 0.75, last_used_day: 0x0102_0304_0506_0708 }; //21
    let groups = vec![ //21
        InspectGroup { reading: utf16("ㄧˋ ㄧˋ"), candidates: vec![word("意義", 1, 3, 0x48, 1), word("𠮷義", 0x0203_0405, 0, 0x37, 4)] }, //21
        InspectGroup { reading: utf16("ㄧˋ"), candidates: vec![] }, //21
    ]; //21
    InspectReadingResult { code: 0, learning_read: true, learning_unavailable: false, truncated: true, groups } //21
} //21

#[rustfmt::skip] //20
fn golden_words() -> UserWords { //20
    let word = |unfinished: bool, reading: &str, word: &str| UserWord { unfinished, reading: reading.encode_utf16().collect(), word: word.encode_utf16().collect() }; //20
    UserWords { //20
        status: Status { version: 0xA1A2_A3A4_A5A6_A7A8, state: 2, reason: 6, total: 0x0304_0506, unreadable: 0x0708_090A, has_corrupt: true }, //20
        items: vec![word(false, "ㄩㄝˋ ㄒㄧㄣ", "閱心"), word(true, "ㄐㄧˊ ㄍㄜ˙", "𠮷個")], //20
    } //20
} //20

#[rustfmt::skip]
fn golden_client() -> Vec<ClientMsg> {
    let mut v = vec![
        ClientMsg::Hello { build_hash: 0x7172_7374_7576_7778, pid: 0x0102_0304, tid: 0x0506_0708, app_id: "notepad.exe".encode_utf16().collect() },
        ClientMsg::Key { ctx: 0x8182_8384_8586_8788, key: Key { kind: 1, ch: 0x73, modifiers: 19 }, allow_learning: true, left_context: "前面".encode_utf16().collect() },
        ClientMsg::Key { ctx: 1, key: Key { kind: 3, ch: 0, modifiers: 0 }, allow_learning: false, left_context: vec![] },
        ClientMsg::Release { ctx: 7 },
        ClientMsg::Reset { ctx: 8 },
        ClientMsg::Poll { ctx: 9, snap: 0x9192_9394_9596_9798 },
        ClientMsg::GetConfig,
        ClientMsg::Pick { ctx: 10, index: 0x0A0B_0C0D, allow_learning: true },
        ClientMsg::SetAscii { ctx: 11, on: true, allow_learning: false },
        ClientMsg::Page { ctx: 12, delta: -1 },
        ClientMsg::Page { ctx: 12, delta: 1 },
        ClientMsg::GetDiag,
        ClientMsg::ClearLearning,
        ClientMsg::SetApp { ctx: 13, app_id: "a.b".encode_utf16().collect() },
        ClientMsg::MenuAction { action: 13 }, //17
        ClientMsg::SetFullWidth { ctx: 14, on: true }, //18
        ClientMsg::InsertSymbol { ctx: 15, symbol_utf16: "，".encode_utf16().collect(), allow_learning: true }, //19
    ];
    v.extend((0..=12).map(|action| ClientMsg::MenuAction { action }));
    v.push(ClientMsg::ListUserWords { offset: 0x0102_0304, limit: 256 }); //20
    v.push(ClientMsg::RemoveUserWord { version: 0xB1B2_B3B4_B5B6_B7B8, index: 0x0506_0708 }); //20
    v.push(ClientMsg::DiscardUnreadable { version: 0xC1C2_C3C4_C5C6_C7C8, what: 2 }); //20
    v.push(ClientMsg::ClearUserWords); //20
    v.push(ClientMsg::ImportUserWords { format: 2, col_order: 1, dry_run: true, data: "ㄧˋ ㄧˋ,意義\n".as_bytes().to_vec().into() }); //21
    v.push(ClientMsg::InspectReading { query: "意義".as_bytes().to_vec(), left_ctx: "有".as_bytes().to_vec() }); //21
    v
}
// GOLDEN-END

/// The same list for an older version: what it could not say is left out, in the same order (see the marks).
fn golden_server_of(ver: WireVer) -> Vec<ServerMsg> {
    let p = ver.proto();
    let mut v = golden_server();
    let mut drop_if = |old: bool, at: usize| {
        if old {
            v.remove(at);
        }
    };
    drop_if(p < 21, 21);
    drop_if(p < 21, 20);
    drop_if(p < 21, 19);
    drop_if(p < 20, 18);
    drop_if(p < 20, 17);
    drop_if(p < 18, 9);
    drop_if(p < 17, 2);
    v
}

fn golden_client_of(ver: WireVer) -> Vec<ClientMsg> {
    golden_client()
        .into_iter()
        .filter(|m| match m {
            ClientMsg::MenuAction { action: 13 } => ver.proto() >= 17,
            ClientMsg::SetFullWidth { .. } => ver.proto() >= 18,
            ClientMsg::InsertSymbol { .. } => ver.proto() >= 19,
            ClientMsg::ImportUserWords { .. } | ClientMsg::InspectReading { .. } => ver.proto() >= 21,
            m => !is_about_words(m) || ver.proto() >= 20,
        })
        .collect()
}

const GOLDEN_SEQ: u64 = 0x0102_0304_0506_0700;

/// `(server frames, client frames)` of one fixture. Its header names the commit and the FNV-1a of the lines after it.
fn golden(ver: WireVer) -> (Vec<Vec<u8>>, Vec<Vec<u8>>) {
    let text = match ver {
        WireVer::V12 => include_str!("../testdata/golden-v12.txt"),
        WireVer::V17 => include_str!("../testdata/golden-v17.txt"),
        WireVer::V18 => include_str!("../testdata/golden-v18.txt"),
        WireVer::V19 => include_str!("../testdata/golden-v19.txt"),
        WireVer::V20 => include_str!("../testdata/golden-v20.txt"),
        WireVer::V21 => include_str!("../testdata/golden-v21.txt"),
    };
    let text = text.replace('\r', "");
    let (head, body) = text.split_once('\n').expect("a header line");
    let want = head.rsplit_once("fnv1a=").expect("a hash in the header").1;
    assert_eq!(format!("{:016x}", crate::fnv1a(body.as_bytes())), want, "{ver:?}: the fixture is what its header says");
    let (mut s, mut c) = (vec![], vec![]);
    for line in body.lines() {
        let mut f = line.split(' ');
        let (side, i, hex) = (f.next().unwrap(), f.next().unwrap(), f.next().unwrap());
        let bytes: Vec<u8> = (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap()).collect();
        let list = if side == "S" { &mut s } else { &mut c };
        assert_eq!(i, list.len().to_string());
        list.push(bytes);
    }
    (s, c)
}

fn is_about_words(m: &ClientMsg) -> bool {
    use ClientMsg::{ClearUserWords, DiscardUnreadable, ImportUserWords, InspectReading, ListUserWords, RemoveUserWord};
    matches!(m, ListUserWords { .. } | RemoveUserWord { .. } | DiscardUnreadable { .. } | ClearUserWords | ImportUserWords { .. } | InspectReading { .. })
}

/// Whether a DLL never sends `m`: the settings app does, or Linux.
fn is_not_of_a_dll(m: &ClientMsg) -> bool {
    is_about_words(m) || matches!(m, ClientMsg::GetDiag | ClientMsg::ClearLearning | ClientMsg::SetApp { .. })
}

fn is_settings_answer(m: &ServerMsg) -> bool {
    use ServerMsg::{Cleared, Diag, ImportUserWordsResult, InspectReadingResult, UserWords, UserWordsDone};
    matches!(m, Diag { .. } | Cleared { .. } | UserWords(_) | UserWordsDone { .. } | ImportUserWordsResult(_) | InspectReadingResult(_))
}

/// The wire of every version, this one included, is byte for byte what its release wrote.
#[test]
fn every_version_writes_the_bytes_of_its_release() {
    for ver in ALL {
        let (frames, _) = golden(ver);
        let msgs = golden_server_of(ver);
        assert_eq!(frames.len(), msgs.len(), "{ver:?}");
        for (i, (m, f)) in msgs.iter().zip(&frames).enumerate() {
            let got = to_wire(ver, GOLDEN_SEQ + i as u64, m);
            if ver.is_old() && is_settings_answer(m) {
                assert!(got.is_none(), "{ver:?} {i}: an old DLL never asks for this");
            } else {
                assert!(got.as_ref() == Some(f), "{ver:?} server message {i} differs from the release");
            }
        }
    }
}

#[test]
fn every_version_reads_the_bytes_of_its_release() {
    for ver in ALL {
        let (_, frames) = golden(ver);
        let msgs = golden_client_of(ver);
        assert_eq!(frames.len(), msgs.len(), "{ver:?}");
        for (i, (m, f)) in msgs.into_iter().zip(&frames).enumerate() {
            let got = decode_client_as(ver, f);
            if ver.is_old() && is_not_of_a_dll(&m) {
                assert!(got.is_none(), "{ver:?} {i}: not for an old connection");
            } else {
                assert!(got == Some((GOLDEN_SEQ + i as u64, m)), "{ver:?} client message {i}");
            }
        }
    }
}

// ---- the released decoders ----

/// What a released DLL makes of one frame, in today's types.
enum Read {
    Refused,
    /// Decoded; `ok` is the DLL's own check of the `Out` (`out_ok`) or of the snapshot (`snapshot_ok`), true for the rest.
    Msg { seq: u64, msg: ServerMsg, ok: bool },
}

macro_rules! read_as {
    // `$other`: the answers of the release that only its settings app asks for.
    ($name:ident, $v:ident, $cfg_new:expr, $out_new:expr $(, $other:pat)?) => {
        fn $name(frame: &[u8]) -> Read {
            fn cfg(c: $v::ClientConfig) -> ClientConfig {
                let (ctrl_punct, space_behavior, simplified_output, shift_punct, ctrl_punct_mode) = $cfg_new(&c);
                ClientConfig {
                    config_gen: c.config_gen,
                    key_scheme: c.key_scheme,
                    layout: c.layout,
                    punct_layout: c.punct_layout,
                    half_punct_mask: c.half_punct_mask,
                    english: c.english,
                    shift_toggle: c.shift_toggle,
                    shift_side: c.shift_side,
                    cjk_spacing: c.cjk_spacing,
                    prediction: c.prediction,
                    browser_first_syllable: c.browser_first_syllable,
                    abbreviation: c.abbreviation,
                    candidate_vertical: c.candidate_vertical,
                    profile_mode: c.profile_mode,
                    diag_log: c.diag_log,
                    rerank_levels_mask: c.rerank_levels_mask,
                    learning_status_flags: c.learning_status_flags,
                    demote_sensitive: c.demote_sensitive,
                    rerank: c.rerank,
                    loaded_packs_mask: u32::from(c.loaded_packs_mask),
                    app_chat_state: c.app_chat_state,
                    update_avail: c.update_avail,
                    candidate_size: c.candidate_size,
                    ctrl_punct,
                    space_behavior,
                    simplified_output,
                    shift_punct,
                    ctrl_punct_mode,
                }
            }
            fn out(o: $v::Out) -> Out {
                let (full_width, candidate_keys, user_word_marking, user_word_result) = $out_new(&o);
                Out {
                    full_width,
                    config_gen: o.config_gen,
                    ran: o.ran,
                    core_error: o.core_error,
                    took_over: o.took_over,
                    handled: o.handled,
                    pending: o.pending,
                    pred_pending: o.pred_pending,
                    commit: o.commit,
                    preedit: o.preedit,
                    cursor_utf16: o.cursor_utf16,
                    candidate_selected: o.candidate_selected,
                    candidate_first: o.candidate_first,
                    candidate_total: o.candidate_total,
                    candidate_vertical: o.candidate_vertical,
                    candidate_columns: o.candidate_columns,
                    english_run_utf16_start: o.english_run_utf16_start,
                    english_run_utf16_len: o.english_run_utf16_len,
                    active_span_utf16_start: o.active_span_utf16_start,
                    active_span_utf16_len: o.active_span_utf16_len,
                    unfinished_span_utf16_start: o.unfinished_span_utf16_start,
                    unfinished_span_utf16_len: o.unfinished_span_utf16_len,
                    candidate_keys,
                    user_word_marking,
                    user_word_result,
                    candidates: o.candidates,
                }
            }
            let Some((seq, m)) = $v::decode_server(frame) else { return Read::Refused };
            let mut ok = true;
            let msg = match m {
                $v::ServerMsg::Welcome { build_hash, config } => ServerMsg::Welcome { build_hash, config: cfg(config) },
                $v::ServerMsg::Refuse { reason } => ServerMsg::Refuse { reason },
                $v::ServerMsg::NotReady => ServerMsg::NotReady,
                $v::ServerMsg::Busy => ServerMsg::Busy,
                $v::ServerMsg::Out(o) => {
                    ok = $v::out_ok(&o);
                    ServerMsg::Out(out(o))
                }
                $v::ServerMsg::Polled(p) => ServerMsg::Polled(Polled {
                    config_gen: p.config_gen,
                    pending: p.pending,
                    pred_pending: p.pred_pending,
                    what: match p.what {
                        $v::PollResult::Idle => PollResult::Idle,
                        $v::PollResult::Running => PollResult::Running,
                        $v::PollResult::Snapshot { snap, out: o } => {
                            ok = $v::snapshot_ok(&o);
                            PollResult::Snapshot { snap, out: out(o) }
                        }
                    },
                }),
                $v::ServerMsg::Config(c) => ServerMsg::Config(cfg(c)),
                $v::ServerMsg::Diag { clear_gen, empty, text } => ServerMsg::Diag { clear_gen, empty, text },
                $v::ServerMsg::Cleared { ok } => ServerMsg::Cleared { ok },
                $($other => return Read::Refused,)?
            };
            Read::Msg { seq, msg, ok }
        }
    };
}

read_as!(read_v12, v12, |_: &v12::ClientConfig| (false, 0, false, 0, 0), |_: &v12::Out| (false, 0, false, 0));
read_as!(read_v17, v17, |c: &v17::ClientConfig| (c.ctrl_punct, c.space_behavior, c.simplified_output, 0, 0), |_: &v17::Out| (false, 0, false, 0));
read_as!(read_v18, v18, |c: &v18::ClientConfig| (c.ctrl_punct, c.space_behavior, c.simplified_output, 0, 0), |o: &v18::Out| (o.full_width, 0, false, 0));
read_as!(read_v19, v19, |c: &v19::ClientConfig| (c.ctrl_punct, c.space_behavior, c.simplified_output, 0, 0), |o: &v19::Out| (o.full_width, 0, false, 0));
read_as!(
    read_v20,
    v20,
    |c: &v20::ClientConfig| (c.ctrl_punct, c.space_behavior, c.simplified_output, c.shift_punct, c.ctrl_punct_mode),
    |o: &v20::Out| (o.full_width, o.candidate_keys, o.user_word_marking, o.user_word_result),
    v20::ServerMsg::UserWords(_) | v20::ServerMsg::UserWordsDone { .. }
);

fn read_old(ver: WireVer, frame: &[u8]) -> Read {
    match ver {
        WireVer::V12 => read_v12(frame),
        WireVer::V17 => read_v17(frame),
        WireVer::V18 => read_v18(frame),
        WireVer::V19 => read_v19(frame),
        WireVer::V20 => read_v20(frame),
        WireVer::V21 => unreachable!("not an old version"),
    }
}

/// `msg` as a DLL of `ver` should see it: the fields it does not know are gone, the values it does not know are clamped (§4.3).
fn seen_by(ver: WireVer, msg: &ServerMsg) -> ServerMsg {
    let cfg = |c: &ClientConfig| match ver {
        WireVer::V12 => ClientConfig {
            loaded_packs_mask: c.loaded_packs_mask & 0x7F,
            punct_layout: if c.punct_layout == 3 { 0 } else { c.punct_layout },
            ctrl_punct: false,
            space_behavior: 0,
            simplified_output: false,
            shift_punct: 0,
            ctrl_punct_mode: 0,
            ..*c
        },
        WireVer::V20 => *c,
        _ => ClientConfig { shift_punct: 0, ctrl_punct_mode: 0, ..*c },
    };
    let out = |o: &Out| match ver {
        WireVer::V20 => o.clone(),
        _ => Out { full_width: o.full_width && matches!(ver, WireVer::V18 | WireVer::V19), candidate_keys: 0, user_word_marking: false, user_word_result: 0, ..o.clone() },
    };
    match msg {
        ServerMsg::Welcome { build_hash, config } => ServerMsg::Welcome { build_hash: *build_hash, config: cfg(config) },
        ServerMsg::Config(c) => ServerMsg::Config(cfg(c)),
        ServerMsg::Out(o) => ServerMsg::Out(out(o)),
        ServerMsg::Polled(p) => ServerMsg::Polled(Polled {
            config_gen: p.config_gen,
            pending: p.pending,
            pred_pending: p.pred_pending,
            what: match &p.what {
                PollResult::Idle => PollResult::Idle,
                PollResult::Running => PollResult::Running,
                PollResult::Snapshot { snap, out: o } => PollResult::Snapshot { snap: *snap, out: out(o) },
            },
        }),
        ServerMsg::Refuse { reason } => ServerMsg::Refuse { reason: *reason },
        ServerMsg::NotReady => ServerMsg::NotReady,
        ServerMsg::Busy => ServerMsg::Busy,
        ServerMsg::Diag { .. }
        | ServerMsg::Cleared { .. }
        | ServerMsg::UserWords(_)
        | ServerMsg::UserWordsDone { .. }
        | ServerMsg::ImportUserWordsResult(_)
        | ServerMsg::InspectReadingResult(_) => unreachable!("never sent to an old DLL"),
    }
}

fn read_ok(ver: WireVer, frame: &[u8], seq: u64, msg: &ServerMsg, what: &str) {
    match read_old(ver, frame) {
        Read::Refused => panic!("{ver:?} {what}: the released decoder refuses the frame"),
        Read::Msg { seq: s, msg: got, ok } => assert!(s == seq && ok && got == seen_by(ver, msg), "{ver:?} {what}: the released DLL reads something else"),
    }
}

/// The frozen decoders are the released ones: they read the released bytes, and what they read is what was written.
#[test]
fn the_frozen_decoders_read_the_released_bytes() {
    for ver in OLD {
        let (frames, _) = golden(ver);
        for (i, (m, f)) in golden_server_of(ver).iter().zip(&frames).enumerate() {
            if !is_settings_answer(m) {
                read_ok(ver, f, GOLDEN_SEQ + i as u64, m, &format!("golden {i}"));
            }
        }
    }
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    fn flag(&mut self) -> bool {
        self.below(2) == 1
    }
    fn text(&mut self, max: u64) -> Vec<u16> {
        const UNITS: [&str; 9] = ["ㄋ", "你", "好", "a", " ", "😀", "，", "\u{3000}", "ˇ"];
        (0..self.below(max + 1)).flat_map(|_| UNITS[self.below(UNITS.len() as u64) as usize].encode_utf16().collect::<Vec<_>>()).collect()
    }
    /// `(start, len)` inside `n`; `(0, 0)` when empty.
    fn span(&mut self, n: usize) -> (u32, u32) {
        let start = self.below(n as u64 + 1);
        let len = self.below(n as u64 - start + 1);
        if len == 0 {
            (0, 0)
        } else {
            (start as u32, len as u32)
        }
    }
    fn config(&mut self) -> ClientConfig {
        ClientConfig {
            config_gen: self.next(),
            key_scheme: self.below(2) as u8,
            layout: self.below(4) as u8,
            punct_layout: [0, 1, 3][self.below(3) as usize],
            half_punct_mask: self.next() as u32 & settings::HALF_PUNCT_ALL_MASK,
            english: self.flag(),
            shift_toggle: self.flag(),
            shift_side: self.below(3) as u8,
            cjk_spacing: self.flag(),
            prediction: self.flag(),
            browser_first_syllable: self.flag(),
            abbreviation: self.flag(),
            candidate_vertical: self.flag(),
            profile_mode: self.below(3) as u8,
            diag_log: self.flag(),
            rerank_levels_mask: self.below(8) as u8,
            learning_status_flags: self.below(4) as u8,
            demote_sensitive: self.flag(),
            rerank: self.flag(),
            loaded_packs_mask: self.next() as u32 & LOADED_PACKS_MAX_MASK,
            app_chat_state: self.below(3) as u8,
            update_avail: (self.next() as u16, self.next() as u16, self.next() as u16),
            candidate_size: self.below(u64::from(settings::CANDIDATE_SIZE_MAX) + 1) as u8,
            ctrl_punct: self.flag(),
            space_behavior: self.below(u64::from(settings::SPACE_BEHAVIOR_MAX) + 1) as u8,
            simplified_output: self.flag(),
            shift_punct: self.below(u64::from(settings::SHIFT_PUNCT_MAX) + 1) as u8,
            ctrl_punct_mode: self.below(u64::from(settings::CTRL_PUNCT_MODE_MAX) + 1) as u8,
        }
    }
    /// An `Out` today's rules accept: no window, a passive prediction row, or an open window (with or without a composition: the symbol menu).
    fn out(&mut self) -> Out {
        let preedit = if self.below(4) == 0 { vec![] } else { self.text(20) };
        let n = preedit.len();
        let (english_run_utf16_start, english_run_utf16_len) = self.span(n);
        let (active_span_utf16_start, active_span_utf16_len) = self.span(n);
        let (unfinished_span_utf16_start, unfinished_span_utf16_len) = self.span(n);
        let mut o = Out {
            config_gen: self.next(),
            ran: self.flag(),
            core_error: self.flag(),
            took_over: self.flag(),
            handled: self.flag(),
            pending: self.flag(),
            pred_pending: self.flag(),
            full_width: self.flag(),
            commit: self.text(12),
            cursor_utf16: self.below(n as u64 + 1) as u32,
            candidate_selected: -1,
            candidate_first: 0,
            candidate_total: 0,
            candidate_vertical: self.below(3) as u8,
            candidate_columns: 0,
            english_run_utf16_start,
            english_run_utf16_len,
            active_span_utf16_start,
            active_span_utf16_len,
            unfinished_span_utf16_start,
            unfinished_span_utf16_len,
            candidate_keys: self.below(u64::from(settings::SELECTION_KEYS_MAX) + 1) as u8,
            user_word_marking: false,
            user_word_result: 0,
            candidates: vec![],
            preedit,
        };
        let kind = self.below(3);
        if kind == 1 && n > 0 {
            o.candidates = (0..1 + self.below(9)).map(|_| [w("候"), self.text(5)].concat()).collect();
            o.candidate_total = o.candidates.len() as u32;
            o.candidate_vertical = [0, 2][self.below(2) as usize];
        } else if kind == 2 {
            o.candidates = (0..1 + self.below(CAND_MAX as u64)).map(|_| [w("候"), self.text(5)].concat()).collect();
            let len = o.candidates.len() as u32;
            o.candidate_selected = self.below(u64::from(len)) as i32;
            o.candidate_first = self.below(100) as u32;
            o.candidate_total = o.candidate_first + len + self.below(100) as u32;
            o.candidate_columns = [0, 3, 9][self.below(3) as usize];
        }
        match self.below(4) {
            0 => o.user_word_marking = o.candidate_selected < 0 && o.active_span_utf16_len > 0,
            1 => o.user_word_result = self.below(u64::from(user_words::RESULT_MAX) + 1) as u8,
            _ => {}
        }
        o
    }
    fn server(&mut self) -> ServerMsg {
        match self.below(8) {
            0 => ServerMsg::Welcome { build_hash: self.next(), config: self.config() },
            1 => ServerMsg::Config(self.config()),
            2 => ServerMsg::Refuse { reason: self.next() as u32 },
            3 => [ServerMsg::Busy, ServerMsg::NotReady].into_iter().nth(self.below(2) as usize).unwrap(),
            4 => {
                let mut out = self.out();
                if self.below(4) != 0 {
                    // What `snapshot_ok` asks for on top of `out_ok`.
                    out = Out { ran: true, core_error: false, took_over: false, commit: vec![], candidate_columns: 0, user_word_result: 0, ..out };
                    if out.candidate_selected >= 0 {
                        out.candidate_selected = 0;
                        out.candidate_first = 0;
                    }
                }
                let what = match self.below(4) {
                    0 => PollResult::Idle,
                    1 => PollResult::Running,
                    _ => PollResult::Snapshot { snap: self.next(), out },
                };
                ServerMsg::Polled(Polled { config_gen: self.next(), pending: self.flag(), pred_pending: self.flag(), what })
            }
            _ => ServerMsg::Out(self.out()),
        }
    }
}

/// Any answer today's rules allow either reaches the released decoder of an old DLL and passes its checks, field for field, or is not sent at all; and the
/// only ones not sent are those with a candidate window over an empty composition, which 1.3.1 and older refuse and §4.3.1 keeps the core from making.
#[test]
fn the_released_decoders_accept_every_answer_that_is_sent() {
    let mut r = Rng(0x9E37_79B9_7F4A_7C15);
    let (mut sent, mut held) = (0u32, 0u32);
    for i in 0..60_000u64 {
        let m = r.server();
        for ver in OLD {
            let (valid, no_comp) = match &m {
                ServerMsg::Out(o) => {
                    assert!(out_ok(o), "the generator makes valid answers");
                    (true, !matches!(ver, WireVer::V19 | WireVer::V20) && o.candidate_selected >= 0 && o.preedit.is_empty())
                }
                ServerMsg::Polled(Polled { what: PollResult::Snapshot { out, .. }, .. }) => {
                    // Only 1.4.0 reads the result.
                    let user_word_result = if ver == WireVer::V20 { out.user_word_result } else { 0 };
                    (snapshot_ok(&Out { user_word_result, ..out.clone() }), false)
                }
                _ => (true, false),
            };
            match to_wire(ver, i, &m) {
                Some(f) => {
                    assert!(valid && !no_comp, "{ver:?} {i}: sent although the old DLL refuses it");
                    read_ok(ver, &f, i, &m, &format!("random {i}"));
                    sent += 1;
                }
                None => {
                    assert!(!valid || no_comp, "{ver:?} {i}: held back although the old DLL accepts it");
                    held += 1;
                }
            }
        }
    }
    assert!(sent > 100_000 && held > 1_000, "the generator reaches both: {sent} sent, {held} held back");
}

/// §4.3 step 1: the two values 1.2.x lacks are clamped in `Welcome` and in `Config`, and nothing else moves.
#[test]
fn the_values_1_2_lacks_are_clamped_in_welcome_and_config() {
    for punct in [0u8, 1, 3] {
        for packs in [0u32, 0x7F, 0x80, 0x100, 0x1FF] {
            let c = ClientConfig { punct_layout: punct, loaded_packs_mask: packs, ..golden_config() };
            for ver in OLD {
                for m in [ServerMsg::Welcome { build_hash: 5, config: c }, ServerMsg::Config(c)] {
                    let f = to_wire(ver, 3, &m).expect("a valid config is always sent");
                    let Read::Msg { msg: ServerMsg::Welcome { config: got, .. } | ServerMsg::Config(got), ok: true, .. } = read_old(ver, &f) else {
                        panic!("{ver:?}: the released DLL refuses the config");
                    };
                    let v12 = ver == WireVer::V12;
                    assert_eq!(got.punct_layout, if v12 && punct == 3 { 0 } else { punct }, "{ver:?}");
                    assert_eq!(got.loaded_packs_mask, if v12 { packs & 0x7F } else { packs }, "{ver:?}");
                    assert!(got.half_punct_mask == c.half_punct_mask && got.layout == c.layout && got.key_scheme == c.key_scheme);
                }
            }
        }
    }
}

/// §4.1: every answer carries the protocol of its connection, the ones before `Welcome` included.
#[test]
fn every_answer_carries_the_version_of_its_connection() {
    let snap = Out { took_over: false, commit: vec![], candidate_selected: 0, candidate_first: 0, candidate_columns: 0, user_word_result: 0, ..golden_out() };
    for ver in ALL {
        let msgs = [
            ServerMsg::Welcome { build_hash: 1, config: golden_config() },
            ServerMsg::Config(golden_config()),
            ServerMsg::Out(golden_out()),
            ServerMsg::Polled(Polled { config_gen: 1, pending: false, pred_pending: false, what: PollResult::Idle }),
            ServerMsg::Polled(Polled { config_gen: 1, pending: true, pred_pending: false, what: PollResult::Running }),
            ServerMsg::Polled(Polled { config_gen: 1, pending: false, pred_pending: false, what: PollResult::Snapshot { snap: 1, out: snap.clone() } }),
            ServerMsg::Busy,
            ServerMsg::NotReady,
            ServerMsg::Refuse { reason: REFUSE_LIMIT },
            ServerMsg::Refuse { reason: REFUSE_CLIENT },
        ];
        for (i, m) in msgs.iter().enumerate() {
            let f = to_wire(ver, 77, m).expect("a valid answer");
            let h = header(&f).unwrap();
            assert!(h.proto == ver.proto() && h.seq == 77, "{ver:?} answer {i} carries PROTO {}", h.proto);
        }
    }
    // `Refuse { 1 }` answers a `Hello` whose version nobody pinned: this build's own number, as before.
    let s = HostSession::accepting(&OLD_WIRES);
    let f = to_wire(s.version(), 1, &ServerMsg::Refuse { reason: REFUSE_PROTO }).unwrap();
    assert_eq!(header(&f).unwrap().proto, PROTO);
}

// ---- what comes in (S2, S3) ----

fn set_proto(frame: &mut [u8], p: u16) {
    frame[4..6].copy_from_slice(&p.to_le_bytes());
}

fn set_len(frame: &mut [u8]) {
    let n = frame.len() as u32;
    frame[..4].copy_from_slice(&n.to_le_bytes());
}

/// `m` as a client of protocol `p` sends it (the client bodies never changed between versions, `every_version_reads_the_bytes_of_its_release`).
fn client_frame(p: u16, m: &ClientMsg) -> Vec<u8> {
    let mut f = encode_client(9, m).unwrap();
    set_proto(&mut f, p);
    f
}

fn hello(p: u16) -> Vec<u8> {
    client_frame(p, &ClientMsg::Hello { build_hash: 1, pid: 2, tid: 3, app_id: w("notepad.exe") })
}

#[test]
fn the_first_hello_pins_the_version_of_the_connection() {
    for ver in ALL {
        let mut s = HostSession::accepting(&OLD_WIRES);
        assert_eq!(s.version(), WireVer::V21, "before the Hello: this build's own");
        assert!(matches!(s.accept(&hello(ver.proto())), Accept::Msg(9, ClientMsg::Hello { .. })), "{ver:?}");
        assert_eq!(s.version(), ver);
        assert!(matches!(s.accept(&client_frame(ver.proto(), &ClientMsg::GetConfig)), Accept::Msg(9, ClientMsg::GetConfig)));
        for other in (0u16..=22).filter(|p| *p != ver.proto()) {
            let mut s = HostSession::accepting(&OLD_WIRES);
            assert!(matches!(s.accept(&hello(ver.proto())), Accept::Msg(..)));
            assert!(matches!(s.accept(&client_frame(other, &ClientMsg::GetConfig)), Accept::Drop), "{ver:?}: a message of PROTO {other} ends the connection");
            assert!(matches!(s.accept(&hello(other)), Accept::Drop), "{ver:?}: a second Hello of PROTO {other} ends the connection");
            assert_eq!(s.version(), ver, "the version never moves");
        }
        assert!(matches!(s.accept(&hello(ver.proto())), Accept::Drop), "{ver:?}: a second Hello ends the connection");
    }
    for p in (0u16..=30).chain([u16::MAX]).filter(|p| ![12, 17, 18, 19, 20, 21].contains(p)) {
        let mut s = HostSession::accepting(&OLD_WIRES);
        assert!(matches!(s.accept(&hello(p)), Accept::VersionMismatch(9)), "PROTO {p} is refused");
        assert_eq!(s.version(), WireVer::V21);
    }
    // A row taken out of the list is a version refused.
    let mut s = HostSession::accepting(&OLD_WIRES[1..]);
    assert!(matches!(s.accept(&hello(12)), Accept::VersionMismatch(9)));
}

/// Until a host passes the list, old versions are refused as before; Linux never passes it.
#[test]
fn the_default_session_takes_only_this_version() {
    for p in (0u16..=30).filter(|p| *p != PROTO) {
        assert!(matches!(HostSession::default().accept(&hello(p)), Accept::VersionMismatch(9)), "PROTO {p}");
    }
    assert!(matches!(HostSession::default().accept(&hello(PROTO)), Accept::Msg(..)));
}

/// One valid message of each kind and value a DLL of `ver` sends.
fn valid_clients(ver: WireVer) -> Vec<ClientMsg> {
    golden_client_of(ver).into_iter().filter(|m| !is_not_of_a_dll(m)).collect()
}

/// S3: a body one byte or more short, or with a byte more, is refused whatever its type; so is every value outside its range.
#[test]
fn old_bodies_are_exact_and_in_range() {
    for ver in OLD {
        let p = ver.proto();
        for m in valid_clients(ver) {
            let f = client_frame(p, &m);
            assert!(decode_client_as(ver, &f).is_some_and(|(seq, got)| seq == 9 && got == m));
            for cut in 0..f.len() {
                let mut g = f[..cut].to_vec();
                assert!(decode_client_as(ver, &g).is_none());
                if cut >= HEADER_LEN {
                    set_len(&mut g);
                    assert!(decode_client_as(ver, &g).is_none(), "{ver:?}: a short body");
                }
            }
            let mut g = f.clone();
            g.push(0);
            assert!(decode_client_as(ver, &g).is_none());
            set_len(&mut g);
            assert!(decode_client_as(ver, &g).is_none(), "{ver:?}: a byte left over");
        }
        // The types an old DLL may not send, and those that do not exist, with every body length that any message has.
        let allowed: &[u16] = match ver {
            WireVer::V19 | WireVer::V20 => &[1, 2, 3, 4, 5, 6, 7, 8, 11, 12, 14, 15],
            WireVer::V18 => &[1, 2, 3, 4, 5, 6, 7, 8, 11, 12, 14],
            _ => &[1, 2, 3, 4, 5, 6, 7, 8, 11, 12],
        };
        for ty in (0u16..=40).chain(0x80..=0x90).chain([u16::MAX]) {
            let mut taken = false;
            for m in golden_client() {
                let mut f = client_frame(p, &m);
                f[6..8].copy_from_slice(&ty.to_le_bytes());
                taken |= decode_client_as(ver, &f).is_some();
            }
            assert_eq!(taken, allowed.contains(&ty), "{ver:?} type {ty}");
        }
        let refused = |m: ClientMsg, what: &str| assert!(decode_client_as(ver, &client_frame(p, &m)).is_none(), "{ver:?}: {what}");
        let max_action = if ver == WireVer::V12 { 12 } else { 13 };
        for action in 0..=u8::MAX {
            let got = decode_client_as(ver, &client_frame(p, &ClientMsg::MenuAction { action }));
            assert_eq!(got.is_some(), action <= max_action, "{ver:?} menu action {action}");
        }
        for delta in (i8::MIN..=i8::MAX).filter(|d| !matches!(d, -1 | 1)) {
            refused(ClientMsg::Page { ctx: 1, delta }, "a page delta");
        }
        let key = Key { kind: 1, ch: 0x61, modifiers: 0 };
        for bad in [vec![0u16], vec![0xD800], w("a\nb"), w("\u{85}"), w("a\u{2028}b"), w("a\u{2029}b"), vec![0x4e00; 257]] {
            refused(ClientMsg::Key { ctx: 1, key, allow_learning: false, left_context: bad.clone() }, "a left context");
            refused(ClientMsg::Hello { build_hash: 1, pid: 1, tid: 1, app_id: bad }, "an app id");
        }
        assert!(decode_client_as(ver, &client_frame(p, &ClientMsg::Key { ctx: 1, key, allow_learning: false, left_context: vec![0x4e00; 256] })).is_some());
        // A string that announces more than the frame holds is refused before anything is allocated.
        let mut f = client_frame(p, &ClientMsg::Key { ctx: 1, key, allow_learning: false, left_context: vec![] });
        let at = f.len() - 4;
        for n in [1u32, 256, u32::MAX] {
            f[at..].copy_from_slice(&n.to_le_bytes());
            assert!(decode_client_as(ver, &f).is_none());
        }
        let mut flags = vec![
            (ClientMsg::Key { ctx: 1, key, allow_learning: false, left_context: vec![] }, HEADER_LEN + 20),
            (ClientMsg::Pick { ctx: 1, index: 0, allow_learning: false }, HEADER_LEN + 12),
            (ClientMsg::SetAscii { ctx: 1, on: false, allow_learning: false }, HEADER_LEN + 8),
            (ClientMsg::SetAscii { ctx: 1, on: false, allow_learning: false }, HEADER_LEN + 9),
        ];
        if matches!(ver, WireVer::V18 | WireVer::V19 | WireVer::V20) {
            flags.push((ClientMsg::SetFullWidth { ctx: 1, on: false }, HEADER_LEN + 8));
        }
        if matches!(ver, WireVer::V19 | WireVer::V20) {
            flags.push((ClientMsg::InsertSymbol { ctx: 1, symbol_utf16: w("，"), allow_learning: false }, HEADER_LEN + 14));
        }
        for (m, at) in flags {
            let mut f = client_frame(p, &m);
            for v in 0..=u8::MAX {
                f[at] = v;
                assert_eq!(decode_client_as(ver, &f).is_some(), v <= 1, "{ver:?}: a flag byte {v}");
            }
        }
    }
}

/// The words the user added are asked about, and changed, by the settings app alone, which is always of the host's own version.
#[test]
fn an_old_connection_cannot_ask_about_the_words_of_the_user() {
    let about: Vec<ClientMsg> = golden_client().into_iter().filter(is_about_words).collect();
    assert_eq!(about.len(), 6);
    for m in about {
        for ver in OLD {
            let f = client_frame(ver.proto(), &m);
            assert!(decode_client_as(ver, &f).is_none(), "{ver:?}");
            let mut s = HostSession::accepting(&OLD_WIRES);
            assert!(matches!(s.accept(&hello(ver.proto())), Accept::Msg(..)));
            assert!(matches!(s.accept(&f), Accept::Drop), "{ver:?}: the connection ends");
        }
        let mut s = HostSession::accepting(&OLD_WIRES);
        assert!(matches!(s.accept(&hello(PROTO)), Accept::Msg(..)));
        assert!(matches!(s.accept(&client_frame(PROTO, &m)), Accept::Msg(9, got) if got == m), "this version may");
    }
}

/// S3: the symbol of a 1.3.2 DLL is taken exactly when the released check takes it, and today's rule takes no symbol that one refused.
#[test]
fn the_symbols_of_1_3_2_are_the_released_ones() {
    let taken = |s: &[u16]| decode_client_as(WireVer::V19, &client_frame(19, &ClientMsg::InsertSymbol { ctx: 1, symbol_utf16: s.to_vec(), allow_learning: true })).is_some();
    let table: [(Vec<u16>, bool); 18] = [
        (w("，"), true),
        (w("😀"), true),
        (w("😀😀😀😀😀😀😀😀"), true),
        (w("12345678"), true),
        (w("，，，，，，，，"), true),
        (vec![], false),
        (w("123456789"), false),
        (w("😀😀😀😀😀😀😀😀a"), false),
        (vec![0xD800], false),
        (vec![0xD83D, 0x41], false),
        (w("a\nb"), false),
        (vec![0], false),
        (vec![0x7F], false),
        (vec![0x85], false),
        (vec![0x2028], false),
        (vec![0x2029], false),
        (vec![0x202E], false),
        (vec![0x2066], false),
    ];
    for (i, (s, ok)) in table.iter().enumerate() {
        assert_eq!((v19::symbol_utf16_ok(s), symbol_utf16_ok(s), taken(s)), (*ok, *ok, *ok), "symbol {i}");
    }
    let mut r = Rng(0xA24B_AED4_963E_E407);
    let mut ok = 0;
    for _ in 0..60_000 {
        // Few enough units, from the edges of what the rule tells apart, that both answers are common.
        let s: Vec<u16> = (0..r.below(18)).map(|_| [0x20, 0x41, 0x4E00, 0xFF0C, 0xD83D, 0xDE00, 0x9F, 0x2028, 0x202A, 0x2069][if r.below(4) == 0 { r.below(10) } else { r.below(4) } as usize]).collect();
        let released = v19::symbol_utf16_ok(&s);
        assert!(!symbol_utf16_ok(&s) || released, "today's rule is no wider");
        assert_eq!(taken(&s), released && symbol_utf16_ok(&s));
        ok += u32::from(released);
    }
    assert!((5_000..55_000).contains(&ok), "both answers: {ok}");
}

/// S2, S3: whatever arrives, a session never panics, never takes a message whose header is not its version's or whose type that version may not send, and
/// what it takes is exactly one released encoding of that message.
#[test]
fn random_frames_never_mix_versions() {
    let mut r = Rng(0xD1B5_4A32_D192_ED03);
    let protos = [12u16, 17, 18, 19, 20, 21, 13, 0, 22];
    let clients = golden_client();
    let (mut taken, mut opened) = (0u32, 0u32);
    for _ in 0..60_000 {
        let mut s = HostSession::accepting(&OLD_WIRES);
        let mut pinned: Option<WireVer> = None;
        for step in 0..4 {
            let p = match pinned {
                Some(v) if r.below(3) != 0 => v.proto(),
                _ => protos[r.below(protos.len() as u64) as usize],
            };
            let mut f = if step == 0 && r.below(4) != 0 { hello(p) } else { client_frame(p, &clients[r.below(clients.len() as u64) as usize]) };
            if r.below(3) == 0 {
                for _ in 0..=r.below(3) {
                    let i = r.below(f.len() as u64) as usize;
                    f[i] = r.next() as u8;
                }
            }
            if r.below(6) == 0 {
                f.truncate(r.below(f.len() as u64 + 1) as usize);
            }
            if r.below(2) == 0 && f.len() >= 4 {
                set_len(&mut f);
            }
            match s.accept(&f) {
                Accept::Msg(seq, m) => {
                    let h = header(&f).expect("a taken frame has a header");
                    let ver = s.version();
                    assert!(h.proto == ver.proto() && h.seq == seq, "the header is the connection's version");
                    match pinned {
                        None => assert!(matches!(m, ClientMsg::Hello { .. }), "the first message is a Hello"),
                        Some(v) => assert!(v == ver && !matches!(m, ClientMsg::Hello { .. }), "one Hello, one version"),
                    }
                    assert!(!ver.is_old() || !is_not_of_a_dll(&m));
                    assert!(matches!(ver, WireVer::V19 | WireVer::V20 | WireVer::V21) || !matches!(m, ClientMsg::InsertSymbol { .. }));
                    assert!(!matches!(ver, WireVer::V12 | WireVer::V17) || !matches!(m, ClientMsg::SetFullWidth { .. }));
                    let mut back = encode_client(seq, &m).unwrap();
                    set_proto(&mut back, ver.proto());
                    assert!(back == f, "one encoding per message");
                    opened += u32::from(pinned.is_none());
                    taken += 1;
                    pinned = Some(ver);
                }
                Accept::VersionMismatch(_) => {
                    assert!(pinned.is_none(), "only a first Hello can be of another version");
                    break;
                }
                Accept::Drop => break,
            }
        }
    }
    assert!(opened > 10_000 && taken > opened * 3 / 2, "the generator gets past the Hello: {opened} opened, {taken} taken");
}

// ---- retirement (§4.5) ----

/// Raising `PROTO` without deciding about the version before it fails here: freeze it as a named `WireVer` with its own codec, then add or drop rows.
#[test]
fn the_table_of_old_versions_follows_proto() {
    assert_eq!(WireVer::V21.proto(), PROTO, "PROTO moved: `V21` needs a frozen codec in compat.rs, the new version a name, and OLD_WIRES a decision");
    assert!(!WireVer::V21.is_old());
    let mut last = 0;
    for r in &OLD_WIRES {
        assert_eq!(r.proto, r.ver.proto());
        assert!(r.ver.is_old() && r.proto > last && r.proto < PROTO, "rows are old versions, in order, once each");
        assert!(!r.releases.is_empty() && !r.retire_when.is_empty());
        last = r.proto;
    }
    // What the DLL of 1.4.0 learned to do it still does in front of this host.
    for ver in ALL {
        assert_eq!(ver.knows_v20_habits(), ver.proto() >= 20, "{ver:?}");
        assert_eq!(ver.knows_full_width(), ver.proto() >= 18, "{ver:?}");
        assert_eq!(ver.is_old(), ver != WireVer::V21, "{ver:?}");
    }
}

/// Every place where a rule could be relaxed without a new `PROTO`, one value past the released limit. The columns are what today's rules, and the released
/// 1.4.0, 1.3.2, 1.3.1, 1.3.0 and 1.2.x, say of it. When a rule changes, the first column changes and this fails: the values it lets in now are ones an old DLL refuses,
/// so the core must not make them while an old connection owns it (§4.3.1), or `to_wire` must clamp them. Then write the new column down.
/// The switch of a row only narrows: this build's version never needs one, an old one has what its row says, and nothing without a row.
#[test]
fn the_learning_switch_of_a_row_reaches_only_its_version() {
    const fn row(ver: WireVer, learn_write: bool) -> OldWire {
        OldWire { ver, proto: ver.proto(), releases: "", learn_write, retire_when: "" }
    }
    static ONE_OFF: [OldWire; 5] = [row(WireVer::V12, true), row(WireVer::V17, false), row(WireVer::V18, true), row(WireVer::V19, false), row(WireVer::V20, false)];
    for (list, want) in [(&OLD_WIRES, [true; 6]), (&ONE_OFF, [true, false, true, false, false, true])] {
        for (ver, want) in ALL.iter().zip(want) {
            let mut s = HostSession::accepting(list);
            assert!(matches!(s.accept(&hello(ver.proto())), Accept::Msg(..)));
            assert_eq!((s.version(), s.learn_write()), (*ver, want));
        }
    }
}

#[test]
fn todays_rules_are_no_wider_than_the_table_says() {
    // A snapshot has no result, and the old versions know nothing of one.
    let golden_out = || Out { user_word_result: 0, ..golden_out() };
    let base = Out { candidate_columns: 0, ..golden_out() };
    let cands = |n: usize| vec![w("候"); n];
    let row = |n: usize| Out { candidates: cands(n), candidate_selected: -1, candidate_first: 0, candidate_total: n as u32, candidate_vertical: 2, ..golden_out() };
    let closed = Out { candidates: vec![], candidate_selected: -1, candidate_first: 0, candidate_total: 0, candidate_vertical: 0, candidate_columns: 0, ..golden_out() };
    let menu = Out {
        preedit: vec![],
        cursor_utf16: 0,
        english_run_utf16_start: 0,
        english_run_utf16_len: 0,
        active_span_utf16_start: 0,
        active_span_utf16_len: 0,
        unfinished_span_utf16_start: 0,
        unfinished_span_utf16_len: 0,
        ..base.clone()
    };
    let one = |f: &dyn Fn(&mut Out)| {
        let mut o = base.clone();
        f(&mut o);
        o
    };
    let past = base.preedit.len() as u32 + 1;
    // (what, the answer, today, 1.3.2 and 1.4.0, the releases before them: all of those have the same rule)
    let outs: Vec<(&str, Out, bool, bool, bool)> = vec![
        ("an open window", base.clone(), true, true, true),
        ("no window", closed.clone(), true, true, true),
        ("a passive row of 9", Out { candidate_columns: 0, ..row(9) }, true, true, true),
        // Known, G4: the symbol menu of 1.3.2 and later opens over an empty composition. An old connection's core has it off, that of 1.3.2 too: its DLL
        // takes the answer and then drops the window, because the host is of another build.
        ("a window over an empty composition", menu, true, true, false),
        ("a row over an empty composition", Out { preedit: vec![], cursor_utf16: 0, english_run_utf16_start: 0, english_run_utf16_len: 0, active_span_utf16_start: 0, active_span_utf16_len: 0, unfinished_span_utf16_start: 0, unfinished_span_utf16_len: 0, candidate_columns: 0, ..row(3) }, false, false, false),
        ("a passive row of 10", Out { candidate_columns: 0, ..row(10) }, false, false, false),
        ("a passive row that is not the whole", Out { candidate_columns: 0, candidate_total: 9, ..row(3) }, false, false, false),
        ("a passive row off its first", Out { candidate_columns: 0, candidate_first: 1, ..row(3) }, false, false, false),
        ("a passive row with columns", Out { candidate_columns: 3, ..row(3) }, false, false, false),
        ("a passive vertical row", Out { candidate_columns: 0, candidate_vertical: 1, ..row(3) }, false, false, false),
        ("45 candidates", one(&|o| o.candidates = cands(45)), true, true, true),
        ("46 candidates", one(&|o| o.candidates = cands(46)), false, false, false),
        ("a selection past the page", one(&|o| o.candidate_selected = 3), false, false, false),
        ("a selection of -2", one(&|o| o.candidate_selected = -2), false, false, false),
        ("a page past the total", one(&|o| o.candidate_total = 11), false, false, false),
        ("no window but a total", Out { candidate_total: 1, ..closed.clone() }, false, false, false),
        ("no window but a first", Out { candidate_first: 1, ..closed.clone() }, false, false, false),
        ("no window but columns", Out { candidate_columns: 3, ..closed.clone() }, false, false, false),
        ("no window but a selection", Out { candidate_selected: 0, ..closed.clone() }, false, false, false),
        ("3 columns", one(&|o| o.candidate_columns = 3), true, true, true),
        ("9 columns", one(&|o| o.candidate_columns = 9), true, true, true),
        ("1 column", one(&|o| o.candidate_columns = 1), false, false, false),
        ("5 columns", one(&|o| o.candidate_columns = 5), false, false, false),
        ("10 columns", one(&|o| o.candidate_columns = 10), false, false, false),
        ("orientation 3", one(&|o| o.candidate_vertical = 3), false, false, false),
        ("a caret past the composition", one(&|o| o.cursor_utf16 = past), false, false, false),
        ("an English run past the composition", one(&|o| o.english_run_utf16_len = past), false, false, false),
        ("an active span past the composition", one(&|o| o.active_span_utf16_len = past), false, false, false),
        ("an unfinished span past the composition", one(&|o| o.unfinished_span_utf16_len = past), false, false, false),
        ("an empty unfinished span off 0", one(&|o| o.unfinished_span_utf16_len = 0), false, false, false),
        ("a line break in the commit", one(&|o| o.commit = w("a\nb")), false, false, false),
        ("a tab in the commit", one(&|o| o.commit = w("\t")), false, false, false),
        ("a C1 control in the composition", one(&|o| o.preedit[0] = 0x85), false, false, false),
        ("a lone surrogate in the composition", one(&|o| o.preedit[0] = 0xD800), false, false, false),
        ("an empty candidate", one(&|o| o.candidates[0] = vec![]), false, false, false),
        ("a candidate of 64", one(&|o| o.candidates[0] = vec![0x4e00; 64]), true, true, true),
        ("a candidate of 65", one(&|o| o.candidates[0] = vec![0x4e00; 65]), false, false, false),
        ("a line separator in a candidate", one(&|o| o.candidates[0] = w("\u{2028}")), false, false, false),
        ("a direction override in a candidate", one(&|o| o.candidates[0] = w("\u{202E}")), false, false, false),
        ("a direction isolate in a candidate", one(&|o| o.candidates[0] = w("\u{2066}")), false, false, false),
    ];
    for (what, o, today, v1_3_2, before) in &outs {
        assert_eq!(out_ok(o), *today, "today's out_ok on {what}");
        for ver in OLD {
            // The released decoder on the bytes as they would be, without the last check.
            let ok = released_out_ok(ver, o);
            let released = if matches!(ver, WireVer::V19 | WireVer::V20) { *v1_3_2 } else { *before };
            assert_eq!(ok, released, "{ver:?}: the released out_ok on {what}");
            assert_eq!(to_wire(ver, 1, &ServerMsg::Out(o.clone())).is_some(), released, "{ver:?}: to_wire on {what}");
        }
    }

    let snap = Out { took_over: false, commit: vec![], candidate_selected: 0, candidate_first: 0, ..base.clone() };
    let snaps: Vec<(&str, Out, bool)> = vec![
        ("the first page", snap.clone(), true),
        ("a passive row", Out { took_over: false, commit: vec![], candidate_columns: 0, ..row(3) }, true),
        ("no window", Out { took_over: false, commit: vec![], ..closed.clone() }, true),
        ("a commit", Out { commit: w("字"), ..snap.clone() }, false),
        ("a takeover", Out { took_over: true, ..snap.clone() }, false),
        ("a core error", Out { core_error: true, ..snap.clone() }, false),
        ("not run", Out { ran: false, ..snap.clone() }, false),
        ("no composition", Out { took_over: false, commit: vec![], preedit: vec![], cursor_utf16: 0, english_run_utf16_start: 0, english_run_utf16_len: 0, active_span_utf16_start: 0, active_span_utf16_len: 0, unfinished_span_utf16_start: 0, unfinished_span_utf16_len: 0, ..closed.clone() }, false),
        ("the second candidate", Out { candidate_selected: 1, ..snap.clone() }, false),
        ("the second page", Out { candidate_first: 3, ..snap.clone() }, false),
        ("columns", Out { candidate_columns: 3, ..snap.clone() }, false),
    ];
    for (what, o, ok) in &snaps {
        assert_eq!(snapshot_ok(o), *ok, "today's snapshot_ok on {what}");
        for ver in OLD {
            assert_eq!(released_snapshot_ok(ver, o), *ok, "{ver:?}: the released snapshot_ok on {what}");
            let m = ServerMsg::Polled(Polled { config_gen: 1, pending: false, pred_pending: false, what: PollResult::Snapshot { snap: 1, out: o.clone() } });
            assert_eq!(to_wire(ver, 1, &m).is_some(), *ok, "{ver:?}: to_wire on {what}");
        }
    }

    // One past each range of `ClientConfig`: today, 1.3.x and 1.4.0, 1.2.x.
    let configs: [(&str, fn(&mut ClientConfig), bool, bool, bool); 14] = [
        ("key_scheme 2", |c| c.key_scheme = 2, false, false, false),
        ("layout 4", |c| c.layout = 4, false, false, false),
        ("punct_layout 2", |c| c.punct_layout = 2, false, false, false),
        ("punct_layout 3", |c| c.punct_layout = 3, true, true, false),
        ("punct_layout 4", |c| c.punct_layout = 4, false, false, false),
        ("half_punct_mask", |c| c.half_punct_mask = 0x0800_0000, false, false, false),
        ("shift_side 3", |c| c.shift_side = 3, false, false, false),
        ("profile_mode 3", |c| c.profile_mode = 3, false, false, false),
        ("rerank_levels_mask 8", |c| c.rerank_levels_mask = 8, false, false, false),
        ("learning_status_flags 4", |c| c.learning_status_flags = 4, false, false, false),
        ("app_chat_state 3", |c| c.app_chat_state = 3, false, false, false),
        ("candidate_size 3", |c| c.candidate_size = 3, false, false, false),
        ("the 8th word pack", |c| c.loaded_packs_mask = 0x80, true, true, false),
        ("the 10th word pack", |c| c.loaded_packs_mask = 0x200, false, false, false),
    ];
    for (what, set, today, v1_3, v1_2) in configs {
        let mut c = golden_config();
        set(&mut c);
        let f = encode_server(1, &ServerMsg::Config(c)).unwrap();
        assert_eq!(decode_server(&f).is_some(), today, "today's range of {what}");
        for (ver, ok) in [(WireVer::V20, v1_3), (WireVer::V19, v1_3), (WireVer::V18, v1_3), (WireVer::V17, v1_3), (WireVer::V12, v1_2)] {
            assert_eq!(released_config_ok(ver, &c), ok, "{ver:?}: the released range of {what}");
            // Clamped where §4.3 says so, else held back.
            let clamped = ver == WireVer::V12 && (c.punct_layout == 3 || c.loaded_packs_mask > 0x7F);
            assert_eq!(to_wire(ver, 1, &ServerMsg::Config(c)).is_some(), ok || clamped, "{ver:?}: to_wire on {what}");
        }
    }
    let mut c = golden_config();
    c.space_behavior = 3;
    let f = encode_server(1, &ServerMsg::Config(c)).unwrap();
    assert!(decode_server(&f).is_none(), "today's range of space_behavior");
    for ver in [WireVer::V17, WireVer::V18, WireVer::V19, WireVer::V20] {
        assert!(!released_config_ok(ver, &c) && to_wire(ver, 1, &ServerMsg::Config(c)).is_none());
    }
    // The two fields 1.4.0 added: out of range they are refused today and by 1.4.0, which never gets them so, and whatever they are, an older DLL gets the
    // same bytes.
    for (shift_punct, ctrl_punct_mode, today) in [(1, 0, true), (0, 1, true), (1, 2, true), (2, 0, false), (0, 3, false), (0xFF, 0xFF, false)] {
        let (without, c) = (ClientConfig { shift_punct: 0, ctrl_punct_mode: 0, ..golden_config() }, ClientConfig { shift_punct, ctrl_punct_mode, ..golden_config() });
        assert_eq!(decode_server(&encode_server(1, &ServerMsg::Config(c)).unwrap()).is_some(), today, "today's range of {shift_punct}, {ctrl_punct_mode}");
        assert_eq!(released_config_ok(WireVer::V20, &c), today, "1.4.0 on {shift_punct}, {ctrl_punct_mode}");
        assert_eq!(to_wire(WireVer::V20, 1, &ServerMsg::Config(c)).is_some(), today, "to 1.4.0: {shift_punct}, {ctrl_punct_mode}");
        for ver in OLD.into_iter().filter(|v| !v.knows_v20_habits()) {
            let wire = |c| to_wire(ver, 1, &ServerMsg::Config(c));
            assert!(wire(c).is_some() && wire(c) == wire(without), "{ver:?}: a field it does not have");
        }
    }

    // The three fields 1.4.0 added to `Out`, alone and together: today's rule, that of 1.4.0, and what is sent to it are one.
    for candidate_keys in 0..=3 {
        for user_word_marking in [false, true] {
            for user_word_result in 0..=9 {
                for (what, o) in [("no window", &closed), ("an open window", &base), ("no span", &Out { active_span_utf16_start: 0, active_span_utf16_len: 0, ..closed.clone() })] {
                    let o = Out { candidate_keys, user_word_marking, user_word_result, ..o.clone() };
                    let ok = out_ok(&o);
                    let said = format!("{what}: keys {candidate_keys}, marking {user_word_marking}, result {user_word_result}");
                    assert_eq!(released_out_ok(WireVer::V20, &o), ok, "1.4.0 on {said}");
                    assert_eq!(to_wire(WireVer::V20, 1, &ServerMsg::Out(o.clone())).is_some(), ok, "to 1.4.0: {said}");
                    let snap = Out { took_over: false, commit: vec![], candidate_selected: o.candidate_selected.min(0), candidate_first: 0, ..o };
                    let ok = snapshot_ok(&snap);
                    assert_eq!(released_snapshot_ok(WireVer::V20, &snap), ok, "a snapshot, 1.4.0 on {said}");
                    let m = ServerMsg::Polled(Polled { config_gen: 1, pending: false, pred_pending: false, what: PollResult::Snapshot { snap: 1, out: snap } });
                    assert_eq!(to_wire(WireVer::V20, 1, &m).is_some(), ok, "a snapshot, to 1.4.0: {said}");
                }
            }
        }
    }

    assert_eq!(MenuAction::MAX, 13, "a new menu action is not one an old menu can send: `menu_action_max` in compat.rs stays");
    assert!(CAND_MAX <= v12::CAND_MAX && CAND_MAX_UTF16 <= v12::CAND_MAX_UTF16 && MAX_LEN <= v12::MAX_LEN, "longer answers than an old DLL takes");
}

/// The frozen `out_ok` of a release, on today's `Out` without the fields it does not know.
macro_rules! released_out {
    ($v:ident, $o:expr $(, $extra:ident)*) => {
        $v::Out {
            config_gen: $o.config_gen,
            ran: $o.ran,
            core_error: $o.core_error,
            took_over: $o.took_over,
            handled: $o.handled,
            pending: $o.pending,
            pred_pending: $o.pred_pending,
            $($extra: $o.$extra,)*
            commit: $o.commit.clone(),
            preedit: $o.preedit.clone(),
            cursor_utf16: $o.cursor_utf16,
            candidate_selected: $o.candidate_selected,
            candidate_first: $o.candidate_first,
            candidate_total: $o.candidate_total,
            candidate_vertical: $o.candidate_vertical,
            candidate_columns: $o.candidate_columns,
            english_run_utf16_start: $o.english_run_utf16_start,
            english_run_utf16_len: $o.english_run_utf16_len,
            active_span_utf16_start: $o.active_span_utf16_start,
            active_span_utf16_len: $o.active_span_utf16_len,
            unfinished_span_utf16_start: $o.unfinished_span_utf16_start,
            unfinished_span_utf16_len: $o.unfinished_span_utf16_len,
            candidates: $o.candidates.clone(),
        }
    };
}

fn released_out_ok(ver: WireVer, o: &Out) -> bool {
    match ver {
        WireVer::V12 => v12::out_ok(&released_out!(v12, o)),
        WireVer::V17 => v17::out_ok(&released_out!(v17, o)),
        WireVer::V18 => v18::out_ok(&released_out!(v18, o, full_width)),
        WireVer::V19 => v19::out_ok(&released_out!(v19, o, full_width)),
        WireVer::V20 => v20::out_ok(&released_out!(v20, o, full_width, candidate_keys, user_word_marking, user_word_result)),
        WireVer::V21 => unreachable!("not an old version"),
    }
}

fn released_snapshot_ok(ver: WireVer, o: &Out) -> bool {
    match ver {
        WireVer::V12 => v12::snapshot_ok(&released_out!(v12, o)),
        WireVer::V17 => v17::snapshot_ok(&released_out!(v17, o)),
        WireVer::V18 => v18::snapshot_ok(&released_out!(v18, o, full_width)),
        WireVer::V19 => v19::snapshot_ok(&released_out!(v19, o, full_width)),
        WireVer::V20 => v20::snapshot_ok(&released_out!(v20, o, full_width, candidate_keys, user_word_marking, user_word_result)),
        WireVer::V21 => unreachable!("not an old version"),
    }
}

/// Whether the released decoder takes `c`, written by the released encoder of the same version (a mask 1.2.x cannot even write is out of its range).
fn released_config_ok(ver: WireVer, c: &ClientConfig) -> bool {
    macro_rules! ok {
        ($v:ident, $mask:expr $(, $extra:ident)*) => {
            $v::encode_server(1, &$v::ServerMsg::Config($v::ClientConfig {
                config_gen: c.config_gen,
                key_scheme: c.key_scheme,
                layout: c.layout,
                punct_layout: c.punct_layout,
                half_punct_mask: c.half_punct_mask,
                english: c.english,
                shift_toggle: c.shift_toggle,
                shift_side: c.shift_side,
                cjk_spacing: c.cjk_spacing,
                prediction: c.prediction,
                browser_first_syllable: c.browser_first_syllable,
                abbreviation: c.abbreviation,
                candidate_vertical: c.candidate_vertical,
                profile_mode: c.profile_mode,
                diag_log: c.diag_log,
                rerank_levels_mask: c.rerank_levels_mask,
                learning_status_flags: c.learning_status_flags,
                demote_sensitive: c.demote_sensitive,
                rerank: c.rerank,
                loaded_packs_mask: $mask,
                app_chat_state: c.app_chat_state,
                update_avail: c.update_avail,
                candidate_size: c.candidate_size,
                $($extra: c.$extra,)*
            }))
            .is_some_and(|f| $v::decode_server(&f).is_some())
        };
    }
    match ver {
        WireVer::V12 => u8::try_from(c.loaded_packs_mask).is_ok_and(|mask| ok!(v12, mask)),
        WireVer::V17 => ok!(v17, c.loaded_packs_mask, ctrl_punct, space_behavior, simplified_output),
        WireVer::V18 => ok!(v18, c.loaded_packs_mask, ctrl_punct, space_behavior, simplified_output),
        WireVer::V19 => ok!(v19, c.loaded_packs_mask, ctrl_punct, space_behavior, simplified_output),
        WireVer::V20 => ok!(v20, c.loaded_packs_mask, ctrl_punct, space_behavior, simplified_output, shift_punct, ctrl_punct_mode),
        WireVer::V21 => unreachable!("not an old version"),
    }
}

// ---- random input (fixed seeds) ----

const WILD: [u32; 14] = [0, 1, 2, 3, 4, 9, 10, 45, 46, 0x0800_0000, 0x7FFF_FFFF, 0x8000_0000, u32::MAX - 1, u32::MAX];

impl Rng {
    /// A value at or past some limit, or any at all.
    fn wild(&mut self) -> u32 {
        match self.below(4) {
            0 => self.next() as u32,
            _ => WILD[self.below(WILD.len() as u64) as usize],
        }
    }
    fn wild_text(&mut self, v: &mut Vec<u16>) {
        const BAD: [u16; 9] = [0, 0x0A, 0x7F, 0x85, 0x2028, 0x202E, 0x2066, 0xD800, 0xDC00];
        match self.below(3) {
            0 => v.clear(),
            1 => v.push(BAD[self.below(BAD.len() as u64) as usize]),
            _ => v.resize(self.below(70) as usize, 0x4E00),
        }
    }
    /// An `Out` of today's rules with up to four fields changed to anything.
    fn wild_out(&mut self) -> Out {
        let mut o = self.out();
        if self.flag() {
            // Within reach of `snapshot_ok`.
            o = Out { ran: true, core_error: false, took_over: false, commit: vec![], candidate_first: 0, candidate_columns: 0, ..o };
            o.candidate_selected = o.candidate_selected.min(0);
        }
        for _ in 0..self.below(5) {
            let n = self.wild();
            match self.below(18) {
                0 => o.cursor_utf16 = n,
                1 => o.candidate_selected = n as i32,
                2 => o.candidate_first = n,
                3 => o.candidate_total = n,
                4 => o.candidate_vertical = n as u8,
                5 => o.candidate_columns = n as u8,
                6 => o.english_run_utf16_start = n,
                7 => o.english_run_utf16_len = n,
                8 => o.active_span_utf16_start = n,
                9 => o.active_span_utf16_len = n,
                10 => o.unfinished_span_utf16_start = n,
                11 => o.unfinished_span_utf16_len = n,
                12 => o.candidates.resize(n as usize % 50, w("候")),
                13 => {
                    let mut c = w("候");
                    self.wild_text(&mut c);
                    o.candidates.push(c);
                }
                14 => self.wild_text(&mut o.commit),
                15 => self.wild_text(&mut o.preedit),
                16 => (o.ran, o.core_error, o.took_over) = (self.flag(), self.flag(), self.flag()),
                _ => (o.pending, o.pred_pending, o.full_width) = (self.flag(), self.flag(), self.flag()),
            }
        }
        o
    }
    fn wild_config(&mut self) -> ClientConfig {
        let mut c = self.config();
        for _ in 0..self.below(4) {
            let n = self.wild();
            match self.below(14) {
                0 => c.key_scheme = n as u8,
                1 => c.layout = n as u8,
                2 => c.punct_layout = n as u8,
                3 => c.half_punct_mask = n,
                4 => c.shift_side = n as u8,
                5 => c.profile_mode = n as u8,
                6 => c.rerank_levels_mask = n as u8,
                7 => c.learning_status_flags = n as u8,
                8 => c.loaded_packs_mask = n,
                9 => c.app_chat_state = n as u8,
                10 => c.candidate_size = n as u8,
                11 => c.space_behavior = n as u8,
                12 => c.shift_punct = n as u8,
                _ => c.ctrl_punct_mode = n as u8,
            }
        }
        c
    }
    /// A page the core could give.
    fn user_words(&mut self) -> UserWords {
        let state = self.below(3) as u8;
        let status = Status {
            version: self.next(),
            state,
            reason: if state == 2 { 1 + self.below(6) as u8 } else { 0 },
            total: self.below(5_001) as u32,
            unreadable: self.below(9) as u32,
            has_corrupt: self.flag(),
        };
        let mut items = Vec::new();
        for _ in 0..self.below(6) {
            let n = 2 + self.below(7) as usize;
            items.push(UserWord { unfinished: self.flag(), reading: w(&vec!["ㄓㄨㄤˋ"; n].join(" ")), word: vec![0x4E00 + self.below(0x5000) as u16; n] });
        }
        UserWords { status, items }
    }
    /// What the core could say of a file.
    fn import_result(&mut self) -> ImportUserWordsResult {
        if self.below(3) == 0 {
            return ImportUserWordsResult::failed([2, 3, 4, 5, 6, 7][self.below(6) as usize]);
        }
        let (valid_new, invalid) = (self.below(5_001) as u32, self.below(200) as u32);
        let errors = (0..self.below(u64::from(invalid.min(64)) + 1)).map(|i| (1 + i as u32, 1 + self.below(5) as u32)).collect();
        ImportUserWordsResult { code: 0, valid_new, duplicate: self.below(99) as u32, invalid, over_cap: self.below(u64::from(valid_new) + 1) as u32, applied: self.flag(), errors }
    }
    /// What the host could say of a reading.
    fn inspect_result(&mut self) -> InspectReadingResult {
        if self.below(6) == 0 {
            return InspectReadingResult::failed([2, 3, 4][self.below(3) as usize], self.flag());
        }
        let mut groups = Vec::new();
        for _ in 0..self.below(4) {
            let candidates = (0..self.below(5) as u32)
                .map(|i| InspectCandidate {
                    word: vec![0x4E00 + self.below(0x5000) as u16; 1 + self.below(8) as usize],
                    rank: i + 1,
                    source: self.below(5) as u8,
                    rule_flags: self.below(128) as u32,
                    context_match: self.below(5) as u8,
                    base_score: -(self.below(9_000) as f64) / 64.0,
                    effective_score: -(self.below(9_000) as f64) / 64.0,
                    learned_weight: self.below(64) as f64 / 8.0,
                    last_used_day: self.below(30_000) as i64,
                })
                .collect();
            groups.push(InspectGroup { reading: w("ㄓㄨㄤˋ"), candidates });
        }
        {
            let (learning_read, learning_unavailable) = InspectReadingResult::learned_of(self.below(3) as u8).unwrap();
            InspectReadingResult { code: 0, learning_read, learning_unavailable, truncated: self.flag(), groups }
        }
    }
    /// Random bytes behind a plausible header, or `f` with one to four bits flipped, or `f` shorter or longer with its length put right.
    fn hostile(&mut self, f: &[u8], types: &[u16]) -> Vec<u8> {
        let mut g = f.to_vec();
        match self.below(4) {
            0 => {
                g = (0..HEADER_LEN as u64 + self.below(80)).map(|_| self.next() as u8).collect();
                set_proto(&mut g, PROTO);
                let ty = types[self.below(types.len() as u64) as usize];
                g[6..8].copy_from_slice(&ty.to_le_bytes());
                set_len(&mut g);
            }
            1 | 2 => {
                for _ in 0..1 + self.below(4) {
                    let bit = self.below(g.len() as u64 * 8) as usize;
                    g[bit / 8] ^= 1 << (bit % 8);
                }
            }
            _ => {
                g.resize(HEADER_LEN + self.below(g.len() as u64) as usize, self.next() as u8);
                set_len(&mut g);
            }
        }
        g
    }
}

/// A valid answer comes back the same, and any other bytes are refused or are exactly the one encoding of what is read out of them.
#[test]
fn random_answers_have_one_encoding() {
    const SEED: u64 = 0x243F_6A88_85A3_08D3;
    let types: Vec<u16> = (T_WELCOME..=T_INSPECT_READING_RESULT + 1).collect();
    let (mut r, mut at) = (Rng(SEED), Round(SEED, 0));
    let (mut taken, mut refused, mut words, mut imports, mut found) = (0u32, 0u32, 0u32, 0u32, 0u32);
    for i in 0..60_000u32 {
        at.1 = i;
        let m = match r.below(16) {
            0 => ServerMsg::Diag { clear_gen: r.next(), empty: false, text: w("t=1 event=ascii tag=ascii_on\n") },
            1 => ServerMsg::Diag { clear_gen: r.next(), empty: true, text: vec![] },
            2 => ServerMsg::Cleared { ok: r.flag() },
            3 => ServerMsg::UserWordsDone { code: [0, 3, 7, 8][r.below(4) as usize] },
            4 | 5 => ServerMsg::UserWords(r.user_words()),
            6 | 7 => ServerMsg::ImportUserWordsResult(r.import_result()),
            8 | 9 => ServerMsg::InspectReadingResult(r.inspect_result()),
            _ => r.server(),
        };
        let seq = r.next();
        let f = encode_server(seq, &m).expect("a valid answer fits");
        assert!(decode_server(&f).is_some_and(|(s, got)| s == seq && got == m), "a valid answer comes back the same");
        let g = r.hostile(&f, &types);
        match decode_server(&g) {
            Some((s, got)) => {
                let mut back = encode_server(s, &got).expect("what was read fits");
                if matches!(got, ServerMsg::Refuse { .. }) {
                    set_proto(&mut back, header(&g).unwrap().proto);
                }
                assert!(back == g, "one encoding per message");
                taken += 1;
                words += u32::from(matches!(got, ServerMsg::UserWords(_)));
                imports += u32::from(matches!(got, ServerMsg::ImportUserWordsResult(_)));
                found += u32::from(matches!(got, ServerMsg::InspectReadingResult(_)));
            }
            None => refused += 1,
        }
    }
    let some = words > 500 && imports > 500 && found > 500;
    assert!(taken > 5_000 && refused > 5_000 && some, "{taken} taken ({words} with words, {imports} of files, {found} of readings), {refused} refused");
}

/// The same for what a client of this version sends, with two messages that carry text of their own weighted up; a session says what `decode_client` says.
#[test]
fn random_client_messages_have_one_encoding() {
    const SEED: u64 = 0x1319_8A2E_0370_7344;
    let types: Vec<u16> = (T_HELLO..=T_INSPECT_READING + 1).collect();
    let (mut r, mut at) = (Rng(SEED), Round(SEED, 0));
    let clients = golden_client();
    let (mut taken, mut refused, mut symbols, mut apps) = (0u32, 0u32, 0u32, 0u32);
    for i in 0..60_000u32 {
        at.1 = i;
        let golden = &clients[r.below(clients.len() as u64) as usize];
        let f = match r.below(3) {
            0 => encode_client(9, &ClientMsg::InsertSymbol { ctx: r.next(), symbol_utf16: r.text(10), allow_learning: r.flag() }),
            1 => encode_client(9, &ClientMsg::SetApp { ctx: r.next(), app_id: r.text(20) }),
            _ => encode_client(9, golden),
        }
        .unwrap();
        let g = r.hostile(&f, &types);
        let mut s = HostSession::accepting(&OLD_WIRES);
        assert!(matches!(s.accept(&hello(PROTO)), Accept::Msg(..)));
        let by_session = match s.accept(&g) {
            Accept::Msg(seq, m) => Some((seq, m)),
            Accept::Drop => None,
            Accept::VersionMismatch(_) => panic!("only a first Hello is answered so"),
        };
        match decode_client(&g) {
            Some((seq, m)) => {
                assert!(encode_client(seq, &m).unwrap() == g, "one encoding per message");
                symbols += u32::from(matches!(m, ClientMsg::InsertSymbol { .. }));
                apps += u32::from(matches!(m, ClientMsg::SetApp { .. }));
                assert!(if matches!(m, ClientMsg::Hello { .. }) { by_session.is_none() } else { by_session == Some((seq, m)) });
                taken += 1;
            }
            None => {
                assert!(by_session.is_none());
                refused += 1;
            }
        }
    }
    assert!(taken > 5_000 && refused > 5_000 && symbols > 1_000 && apps > 1_000, "{taken} taken ({symbols} symbols, {apps} apps), {refused} refused");
}

/// Answers with several fields out of range at once: what `to_wire` lets through is still taken, and read the same, by the released DLL it is for.
#[test]
fn answers_with_any_fields_out_of_range_are_held_back_or_taken() {
    const SEED: u64 = 0x4528_21E6_38D0_1377;
    let (mut r, mut at) = (Rng(SEED), Round(SEED, 0));
    let (mut sent, mut held) = (0u32, 0u32);
    for i in 0..60_000u32 {
        at.1 = i;
        let m = match r.below(6) {
            0 => ServerMsg::Welcome { build_hash: r.next(), config: r.wild_config() },
            1 => ServerMsg::Config(r.wild_config()),
            2 | 3 => {
                let out = r.wild_out();
                ServerMsg::Polled(Polled { config_gen: 1, pending: r.flag(), pred_pending: r.flag(), what: PollResult::Snapshot { snap: r.next(), out } })
            }
            _ => ServerMsg::Out(r.wild_out()),
        };
        for ver in OLD {
            match to_wire(ver, 3, &m) {
                Some(f) => {
                    read_ok(ver, &f, 3, &m, "with fields out of range");
                    sent += 1;
                }
                None => held += 1,
            }
        }
    }
    assert!(sent > 20_000 && held > 20_000, "{sent} sent, {held} held back");
}

/// The client's checks never panic or overflow, and a snapshot is never held to less than any other answer.
#[test]
fn the_checks_of_an_out_hold_for_any_fields() {
    const SEED: u64 = 0xBE54_66CF_34E9_0C6C;
    let (mut r, mut at) = (Rng(SEED), Round(SEED, 0));
    let (mut outs, mut snapshots, mut refused) = (0u32, 0u32, 0u32);
    for i in 0..100_000u32 {
        at.1 = i;
        let o = r.wild_out();
        let (out, snapshot) = (out_ok(&o), snapshot_ok(&o));
        assert!(out || !snapshot, "a snapshot passes what every answer passes");
        outs += u32::from(out);
        snapshots += u32::from(snapshot);
        refused += u32::from(!out);
    }
    assert!(outs > 20_000 && snapshots > 5_000 && refused > 20_000, "{outs} pass, {snapshots} as a snapshot, {refused} do not");
}

/// The answers to messages an old DLL may not send, and one longer than a message may be, are never written.
#[test]
fn to_wire_never_writes_what_an_old_dll_did_not_ask_for() {
    let long = ServerMsg::Out(Out { commit: vec![0x4E00; 33 * 1024], ..golden_out() });
    for ver in OLD {
        assert!(to_wire(ver, 1, &ServerMsg::Diag { clear_gen: 1, empty: true, text: vec![] }).is_none(), "{ver:?}: Diag");
        for ok in [false, true] {
            assert!(to_wire(ver, 1, &ServerMsg::Cleared { ok }).is_none(), "{ver:?}: Cleared");
        }
        assert!(to_wire(ver, 1, &ServerMsg::UserWords(golden_words())).is_none(), "{ver:?}: UserWords");
        assert!(to_wire(ver, 1, &ServerMsg::UserWordsDone { code: 0 }).is_none(), "{ver:?}: UserWordsDone");
        assert!(to_wire(ver, 1, &ServerMsg::ImportUserWordsResult(ImportUserWordsResult::default())).is_none(), "{ver:?}: ImportUserWordsResult");
        assert!(to_wire(ver, 1, &ServerMsg::InspectReadingResult(golden_inspect())).is_none(), "{ver:?}: InspectReadingResult");
        assert!(to_wire(ver, 1, &long).is_none(), "{ver:?}: too long");
    }
}
