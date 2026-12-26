// Makes `baseline-<tag>.txt`: what every key did, asked for first or not (`row_name`), in a released version, DLL and host of the same build (WIN-PROTO-COMPAT §6.1). Not part of any build here.
//
// In a detached worktree of the tag, with its models in data/lm (scripts/fetch-models.sh):
//   1. copy `windows/host/src/compat_matrix.rs`, `windows/proto/src/frozen/` and this file into its `windows/host/src/`;
//   2. add to its `windows/host/src/main.rs`:
//          #[cfg(test)] mod compat_matrix;
//          #[cfg(test)] mod frozen;
//          #[cfg(test)] mod make_baseline;
//      From v1.3.2 on the first two modules are there: copy over `windows/host/src/compat_matrix.rs` and `windows/proto/src/frozen/`, and add the third;
//   3. run `BASELINE_TAG=<tag> BASELINE_COMMIT=<commit> BASELINE_OUT=<file> cargo test --release -p shanjie-host make_baseline -- --nocapture`.
//      For v1.3.1 and later, which have the full-width state, add `--cfg baseline_full_width` to RUSTFLAGS. For v1.2.1 and v1.2.2, add `--cfg baseline_v12`.
use crate::compat_matrix::{fnv1a, matrices, write_rows, Case, Host, RELEASES};
use crate::testkit::{Direct, Need, Snap};
use shanjie_win_proto::settings::Settings;
use shanjie_win_proto::{encode_server, Out, ServerMsg, LEARNING_STATUS_UNAVAILABLE};

fn settings(c: Case) -> Settings {
    let mut s = Settings::default();
    s.key_scheme = c.scheme;
    s.layout = c.layout;
    s.punct_layout = c.punct_layout;
    s.half_punct = c.half_punct != 0;
    s.half_punct_mask = c.half_punct;
    s.english = c.english;
    s.abbreviation = c.abbreviation;
    #[cfg(not(baseline_v12))]
    {
        s.ctrl_punct = c.ctrl_punct;
    }
    s
}

fn out(s: &Snap) -> Out {
    let open = !s.candidates.is_empty();
    Out {
        config_gen: 1,
        ran: true,
        core_error: false,
        took_over: false,
        handled: s.handled,
        pending: false,
        pred_pending: false,
        #[cfg(baseline_full_width)]
        full_width: false,
        commit: s.commit.clone(),
        preedit: s.preedit.clone(),
        cursor_utf16: s.cursor,
        candidate_selected: if open { s.selected } else { -1 },
        candidate_first: if open { s.first } else { 0 },
        candidate_total: if open { s.total } else { 0 },
        candidate_vertical: if open { s.vertical } else { 0 },
        candidate_columns: if open { s.columns } else { 0 },
        english_run_utf16_start: s.english_run_utf16_start,
        english_run_utf16_len: s.english_run_utf16_len,
        active_span_utf16_start: s.active_span_start,
        active_span_utf16_len: s.active_span_len,
        unfinished_span_utf16_start: 0,
        unfinished_span_utf16_len: 0,
        candidates: s.candidates.clone(),
    }
}

#[cfg(baseline_full_width)]
fn set_full_width(core: &Direct, on: bool) {
    let mut o = std::ptr::null_mut();
    // SAFETY: a live engine of this thread; the output is freed at once.
    let rc = unsafe {
        let rc = shanjie_core::ffi::shanjie_engine_set_full_width(core.0, u32::from(on), &mut o);
        shanjie_core::ffi::shanjie_output_free(o);
        rc
    };
    assert_eq!(rc, 0);
}

#[cfg(not(baseline_full_width))]
fn set_full_width(_: &Direct, _: bool) {}

#[test]
fn make_baseline() {
    let var = |n: &str| std::env::var(n).need(n);
    let (tag, commit, file) = (var("BASELINE_TAG"), var("BASELINE_COMMIT"), var("BASELINE_OUT"));
    let r = RELEASES.iter().position(|r| r.tag == tag).need("a released version");
    let host = Host {
        core: &|c, _| Direct::with_settings(&settings(c)),
        config: &|c, _| encode_server(1, &ServerMsg::Config(settings(c).to_client_config(1, 0, LEARNING_STATUS_UNAVAILABLE))).need("a config"),
        out: &|s, _| encode_server(1, &ServerMsg::Out(out(s))).need("an answer"),
        set_full_width: &set_full_width,
        degraded: false,
    };
    let t = std::time::Instant::now();
    let rows = matrices(&host, &[r], 4).pop().need("one matrix");
    let body = write_rows(&rows);
    let cells: usize = rows.values().map(Vec::len).sum();
    let head = format!(
        "# keys of {tag} {commit}, DLL and host of one build; made by windows/host/testdata/compat/make_baseline.rs; rows={} cells={cells} fnv1a={:016x}\n",
        rows.len(),
        fnv1a(body.as_bytes())
    );
    std::fs::write(&file, head + &body).need("the file is written");
    eprintln!("{tag}: {} rows, {cells} cells in {:?}", rows.len(), t.elapsed());
}
