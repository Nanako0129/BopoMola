//! End-to-end RSS hygiene integration tests (`RSS-PAGE-HYGIENE-1`).
//!
//! Runs in its own isolated integration test binary so process-wide macOS `proc_pid_rusage(RUSAGE_INFO_V4)` `ri_resident_size`
//! measurements are free of parallel unit-test noise. On non-macOS targets (including iOS `cargo check --lib --tests`), all
//! macOS-only FFI is strictly gated with `#[cfg(target_os = "macos")]`.

use core::engine::{Engine, Layout, LEXICON_BIN_FILE, PREDIDX_BIN_FILE};
use core::lm::Profile;
use std::path::{Path, PathBuf};

#[cfg(target_os = "macos")]
fn macos_rusage_bytes() -> (u64, u64) {
    const RUSAGE_INFO_V4: i32 = 4;
    extern "C" {
        fn getpid() -> i32;
        fn proc_pid_rusage(pid: i32, flavor: i32, buffer: *mut u64) -> i32;
    }
    let mut buf = [0u64; 64];
    // SAFETY: `buf` is 8-byte aligned and 512 bytes (> sizeof(rusage_info_v4) = 296 bytes).
    let rc = unsafe { proc_pid_rusage(getpid(), RUSAGE_INFO_V4, buf.as_mut_ptr()) };
    assert_eq!(rc, 0, "proc_pid_rusage(RUSAGE_INFO_V4) failed");
    (buf[8], buf[9]) // (ri_resident_size, ri_phys_footprint)
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf()
}

fn mirror_lexicon_with_bins(root: &Path, lm_path: &Path) -> PathBuf {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let dir = std::env::temp_dir().join(format!("shanjie-mmap-rss-e2e-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for entry in std::fs::read_dir(root.join("data/lexicon")).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name();
        if name == LEXICON_BIN_FILE || name == PREDIDX_BIN_FILE {
            continue;
        }
        std::fs::copy(entry.path(), dir.join(name)).unwrap();
    }
    let sjlx = core::lexbin::build_image(&dir).unwrap();
    core::lexbin::write_atomic(&dir.join(LEXICON_BIN_FILE), &sjlx).unwrap();
    let sjpi = core::predidx::build_image(&dir, lm_path).unwrap();
    core::lexbin::write_atomic(&dir.join(PREDIDX_BIN_FILE), &sjpi).unwrap();
    dir
}

/// Verifies full `Engine` startup with all 8 mapped assets (`lexicon-core.sjlx`, `predidx-core.sjpi`, `bigram.sjlm`, `classes.sjc`,
/// `kn.sjkn`, `trigram-chat.sjt3`, `tinylm.sjtl`, `colloquial.sjlm`, and deferred `trigram.sjt3` via `set_profile(Formal)`).
///
/// Runs the measurement phase inside a fresh isolated single-threaded child process on macOS so `ri_resident_size` starts from a
/// clean process baseline (free of `build_image` heap allocations). Skips cleanly when `data/lm/` is not downloaded.
#[test]
fn engine_startup_and_profile_switch_rss_hygiene() {
    let root = repo_root();
    let lm_path = root.join("data/lm/bigram.sjlm");
    let tl_path = root.join("data/lm/tinylm.sjtl");
    let colloq_path = root.join("data/lm/colloquial.sjlm");
    if !lm_path.exists() || !tl_path.exists() || !colloq_path.exists() {
        return;
    }

    if let Some(lex_dir_os) = std::env::var_os("SHANJIE_E2E_RSS_LEXDIR") {
        let lex_dir = PathBuf::from(lex_dir_os);
        #[cfg(target_os = "macos")]
        let (rss0, fp0) = macos_rusage_bytes();

        let mut eng = Engine::new(&lex_dir, Layout::Standard).expect("Engine::new");
        assert_eq!(eng.lexicon_source(), "mmap");
        #[cfg(target_os = "macos")]
        let (rss_lex, fp_lex) = macos_rusage_bytes();

        eng.load_lm(&lm_path).expect("Engine::load_lm");
        assert_eq!(eng.predidx_source(), "mmap");
        assert_eq!(eng.capped_source(), "mmap");
        #[cfg(target_os = "macos")]
        let (rss_lm, fp_lm) = macos_rusage_bytes();

        eng.load_tinylm(&tl_path).expect("Engine::load_tinylm");
        #[cfg(target_os = "macos")]
        let (rss_tl, fp_tl) = macos_rusage_bytes();

        eng.load_colloquial(&colloq_path).expect("Engine::load_colloquial");
        #[cfg(target_os = "macos")]
        let (rss_colloq, fp_colloq) = macos_rusage_bytes();

        // Trigger deferred `Lm::ensure_tri(Profile::Formal)` (127.1 MiB `trigram.sjt3` on disk).
        eng.set_profile(Profile::Formal).expect("Engine::set_profile(Formal)");
        #[cfg(target_os = "macos")]
        let (rss_formal, fp_formal) = macos_rusage_bytes();

        #[cfg(target_os = "macos")]
        {
            let mib = |b: u64| b as f64 / (1024.0 * 1024.0);
            eprintln!(
                "e2e_rss_mib: init={:.2} after_new={:.2} after_load_lm={:.2} after_tinylm={:.2} after_colloq={:.2} after_formal_tri={:.2}",
                mib(rss0),
                mib(rss_lex),
                mib(rss_lm),
                mib(rss_tl),
                mib(rss_colloq),
                mib(rss_formal),
            );
            eprintln!(
                "e2e_phys_footprint_mib: init={:.2} after_new={:.2} after_load_lm={:.2} after_tinylm={:.2} after_colloq={:.2} after_formal_tri={:.2}",
                mib(fp0),
                mib(fp_lex),
                mib(fp_lm),
                mib(fp_tl),
                mib(fp_colloq),
                mib(fp_formal),
            );
            // `tinylm.sjtl` (29.5 MiB on disk): only ~0.8 MiB 1D/scale heap should stay resident, never 29.5 MiB.
            assert!(
                rss_tl.saturating_sub(rss_lm) < (10 << 20),
                "tinylm.sjtl leaked pages into RSS: before={:.2} MiB after={:.2} MiB",
                mib(rss_lm),
                mib(rss_tl),
            );
            // `colloquial.sjlm` (4.5 MiB on disk): sealed pages should stay ~0 MiB resident.
            assert!(
                rss_colloq.saturating_sub(rss_tl) < (4 << 20),
                "colloquial.sjlm leaked pages into RSS: before={:.2} MiB after={:.2} MiB",
                mib(rss_tl),
                mib(rss_colloq),
            );
            // Deferred `trigram.sjt3` (127.1 MiB on disk): `ensure_tri` must seal immediately (<< 10 MiB delta).
            assert!(
                rss_formal.saturating_sub(rss_colloq) < (10 << 20),
                "deferred trigram.sjt3 leaked pages into RSS: before={:.2} MiB after={:.2} MiB",
                mib(rss_colloq),
                mib(rss_formal),
            );
        }
        return;
    }

    let lex_dir = mirror_lexicon_with_bins(&root, &lm_path);
    let exe = std::env::current_exe().expect("current_exe");
    let out = std::process::Command::new(exe)
        .args(["--exact", "engine_startup_and_profile_switch_rss_hygiene", "--test-threads=1", "--nocapture"])
        .env("SHANJIE_E2E_RSS_LEXDIR", &lex_dir)
        .output()
        .expect("spawn isolated e2e RSS child");
    let _ = std::fs::remove_dir_all(&lex_dir);
    eprint!("{}", String::from_utf8_lossy(&out.stderr));
    assert!(
        out.status.success(),
        "isolated e2e RSS child failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
}
