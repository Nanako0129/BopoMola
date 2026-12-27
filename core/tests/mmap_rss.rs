//! End-to-end RSS hygiene integration tests (`RSS-PAGE-HYGIENE-1`).
//!
//! Runs in its own isolated integration test binary so process-wide measurements are free of parallel unit-test noise: on macOS
//! `proc_pid_rusage(RUSAGE_INFO_V4)`, on Windows `GetProcessMemoryInfo`. Other targets (iOS `cargo check --lib --tests` included) run the
//! same stages without figures.

use core::engine::{Engine, Key, KeyKind, Layout, LEXICON_BIN_FILE, PREDIDX_BIN_FILE};
use core::lm::Profile;
use core::tinylm::{RerankLevel, TinyLm};
use std::path::{Path, PathBuf};

/// (resident size, physical footprint) of this process.
#[cfg(target_os = "macos")]
fn mem_bytes() -> (u64, u64) {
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

/// (working set, private commit) of this process. The private commit counts memory from the moment it is committed, touched or not, which the
/// working set does not show.
#[cfg(windows)]
fn mem_bytes() -> (u64, u64) {
    use windows_sys::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
    // SAFETY: a struct of integers, for which all zeros is a value.
    let mut c: PROCESS_MEMORY_COUNTERS_EX = unsafe { std::mem::zeroed() };
    // SAFETY: `c` is a writable PROCESS_MEMORY_COUNTERS_EX and `cb` its size, which is how the function tells it from the shorter struct.
    let ok = unsafe { GetProcessMemoryInfo(GetCurrentProcess(), std::ptr::addr_of_mut!(c).cast(), cb) };
    assert_ne!(ok, 0, "GetProcessMemoryInfo failed");
    (c.WorkingSetSize as u64, c.PrivateUsage as u64)
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf()
}

fn mirror_assets_with_bins(root: &Path) -> (PathBuf, PathBuf, PathBuf) {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let base = std::env::temp_dir().join(format!("shanjie-mmap-rss-e2e-{}-{nanos}", std::process::id()));
    let lex_dir = base.join("lexicon");
    let lm_dir = base.join("lm");
    std::fs::create_dir_all(&lex_dir).unwrap();
    std::fs::create_dir_all(&lm_dir).unwrap();
    for entry in std::fs::read_dir(root.join("data/lm")).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name();
        if name == "bigram.sjli" {
            continue;
        }
        let dst = lm_dir.join(name);
        #[cfg(unix)]
        std::os::unix::fs::symlink(entry.path(), &dst).unwrap();
        #[cfg(not(unix))]
        std::fs::copy(entry.path(), &dst).unwrap();
    }
    let lm_path = lm_dir.join("bigram.sjlm");
    let mut magic = [0u8; 8];
    if let Ok(mut f) = std::fs::File::open(&lm_path) {
        let _ = std::io::Read::read_exact(&mut f, &mut magic);
    }
    if &magic != b"SJLM0002" {
        let sjli = core::lmidx::build_image(&lm_path).unwrap();
        core::lexbin::write_atomic(&lm_dir.join("bigram.sjli"), &sjli).unwrap();
    }
    for entry in std::fs::read_dir(root.join("data/lexicon")).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name();
        if name == LEXICON_BIN_FILE || name == PREDIDX_BIN_FILE {
            continue;
        }
        std::fs::copy(entry.path(), lex_dir.join(name)).unwrap();
    }
    let sjlx = core::lexbin::build_image(&lex_dir).unwrap();
    core::lexbin::write_atomic(&lex_dir.join(LEXICON_BIN_FILE), &sjlx).unwrap();
    let sjpi = core::predidx::build_image(&lex_dir, &lm_path).unwrap();
    core::lexbin::write_atomic(&lex_dir.join(PREDIDX_BIN_FILE), &sjpi).unwrap();
    (base, lex_dir, lm_dir)
}

/// Verifies full `Engine` startup with all shipping mapped assets (`lexicon-core.sjlx`, `predidx-core.sjpi`, `bigram.sjlm` (with embedded
/// `SJLM0002` index or `bigram.sjli`), `classes.sjc`, `kn.sjkn`, unified `trigram.sjt3`, `tinylm.sjtl`, and optional legacy `colloquial.sjlm`).
///
/// Runs the measurement phase inside a fresh isolated single-threaded child process on macOS so `ri_resident_size` starts from a
/// clean process baseline (free of `build_image` heap allocations). Skips cleanly when `data/lm/` is not downloaded.
#[test]
fn engine_startup_and_profile_switch_rss_hygiene() {
    let root = repo_root();
    let lm_path = root.join("data/lm/bigram.sjlm");
    let tl_path = root.join("data/lm/tinylm.sjtl");
    // Without its trigram table a profile loads fine and its stage below would measure nothing.
    if !lm_path.exists() || !tl_path.exists() || !root.join("data/lm/trigram.sjt3").exists() {
        return;
    }

    if let (Some(lex_dir_os), Some(lm_dir_os)) = (std::env::var_os("SHANJIE_E2E_RSS_LEXDIR"), std::env::var_os("SHANJIE_E2E_RSS_LMDIR")) {
        let lex_dir = PathBuf::from(lex_dir_os);
        let lm_dir = PathBuf::from(lm_dir_os);
        let lm_path = lm_dir.join("bigram.sjlm");
        let tl_path = lm_dir.join("tinylm.sjtl");
        let colloq_path = lm_dir.join("colloquial.sjlm");
        let has_sjli = lm_dir.join("bigram.sjli").exists();
        #[cfg(any(target_os = "macos", windows))]
        let (rss0, fp0) = mem_bytes();

        let mut eng = Engine::new(&lex_dir, Layout::Standard).expect("Engine::new");
        assert_eq!(eng.lexicon_source(), "mmap");
        assert_eq!(eng.digits_source(), "mmap");
        #[cfg(any(target_os = "macos", windows))]
        let (rss_lex, fp_lex) = mem_bytes();

        eng.load_lm(&lm_path).expect("Engine::load_lm");
        assert_eq!(eng.predidx_source(), "mmap");
        assert_eq!(eng.capped_source(), "mmap");
        if has_sjli {
            assert_eq!(eng.lmidx_source(), "mmap");
        }
        #[cfg(any(target_os = "macos", windows))]
        let (rss_lm, fp_lm) = mem_bytes();

        eng.load_tinylm(&tl_path).expect("Engine::load_tinylm");
        #[cfg(any(target_os = "macos", windows))]
        let (rss_tl, fp_tl) = mem_bytes();

        if colloq_path.is_file() {
            eng.load_colloquial(&colloq_path).expect("Engine::load_colloquial");
        }
        #[cfg(any(target_os = "macos", windows))]
        let (rss_colloq, fp_colloq) = mem_bytes();

        // Trigger `Lm::ensure_tri(Profile::Formal)` (reuses unified `trigram.sjt3` or seals deferred table).
        eng.set_profile(Profile::Formal).expect("Engine::set_profile(Formal)");
        assert!(eng.tri_loaded(Profile::Formal), "set_profile(Formal) did not load trigram.sjt3");
        #[cfg(any(target_os = "macos", windows))]
        let (rss_formal, fp_formal) = mem_bytes();

        // Actually run TinyLm rerank on an ambiguous sentence (Chat profile, Aggressive level so
        // TinyLm forward pass executes and populates Scratch + WeightScratchSlot).
        eng.set_profile(Profile::Chat).expect("Engine::set_profile(Chat)");
        let _ = eng.set_rerank(true).expect("Engine::set_rerank(true)");
        let _ = eng.set_rerank_level(RerankLevel::Aggressive).expect("Engine::set_rerank_level");
        // Type 執行這個城市 -> 執行這個程式 (`eval/dev/existing.txt` row 25): leaves a live rerank job
        // on SJ-SR-11-31M, not a confident no-op the core skips (docs/spec/semantic-rerank.md §6.1).
        for ch in "56vu/65k4ek7t/6g4".chars() {
            let _ = eng.key(Key::ch(ch, 0)).expect("Engine::key");
        }
        // Before the job runs: what the keys took. Most of it is the block cache, which a load leaves almost empty and the first keys fill.
        #[cfg(any(target_os = "macos", windows))]
        let (rss_typed, fp_typed) = mem_bytes();
        let job = eng.take_rerank_job().expect("expected RerankJob after typing sentence");
        let rr = job.run();
        let _ = eng.apply_rerank(rr).expect("Engine::apply_rerank");
        #[cfg(any(target_os = "macos", windows))]
        let (rss_rerank, fp_rerank) = mem_bytes();

        // Clear composition and trim_memory() to measure post-trim idle RSS & phys_footprint.
        let _ = eng.key(Key::new(KeyKind::Esc)).expect("Engine::key(Esc)");
        eng.trim_memory();
        #[cfg(any(target_os = "macos", windows))]
        let (rss_trim, fp_trim) = mem_bytes();

        #[cfg(any(target_os = "macos", windows))]
        {
            let mib = |b: u64| b as f64 / (1024.0 * 1024.0);
            let (resident, private) = if cfg!(windows) { ("e2e_working_set_mib", "e2e_private_usage_mib") } else { ("e2e_rss_mib", "e2e_phys_footprint_mib") };
            eprintln!(
                "{resident}: init={:.2} after_new={:.2} after_load_lm={:.2} after_tinylm={:.2} after_colloq={:.2} after_formal_tri={:.2} after_typing={:.2} after_rerank={:.2} after_trim={:.2}",
                mib(rss0),
                mib(rss_lex),
                mib(rss_lm),
                mib(rss_tl),
                mib(rss_colloq),
                mib(rss_formal),
                mib(rss_typed),
                mib(rss_rerank),
                mib(rss_trim),
            );
            eprintln!(
                "{private}: init={:.2} after_new={:.2} after_load_lm={:.2} after_tinylm={:.2} after_colloq={:.2} after_formal_tri={:.2} after_typing={:.2} after_rerank={:.2} after_trim={:.2}",
                mib(fp0),
                mib(fp_lex),
                mib(fp_lm),
                mib(fp_tl),
                mib(fp_colloq),
                mib(fp_formal),
                mib(fp_typed),
                mib(fp_rerank),
                mib(fp_trim),
            );
        }
        #[cfg(target_os = "macos")]
        {
            let mib = |b: u64| b as f64 / (1024.0 * 1024.0);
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
            // Deferred `trigram.sjt3` (49.4 MiB on disk): `ensure_tri` must seal immediately (<< 10 MiB delta).
            assert!(
                rss_formal.saturating_sub(rss_colloq) < (10 << 20),
                "deferred trigram.sjt3 leaked pages into RSS: before={:.2} MiB after={:.2} MiB",
                mib(rss_colloq),
                mib(rss_formal),
            );
            // Mode A streaming TinyLM rerank: bounded WeightScratch + Scratch (never +130 MiB VMA + slabs). The bound is below the
            // 29.5 MiB file, so a rerank that touched the whole file again fails it. The growth has the block
            // cache in it, which a load leaves empty and these keys fill.
            assert!(
                rss_rerank.saturating_sub(rss_formal) < (20 << 20),
                "TinyLM rerank leaked excessive RSS: before={:.2} MiB after={:.2} MiB",
                mib(rss_formal),
                mib(rss_rerank),
            );
            // `trim_memory()` gives the rerank's working memory back.
            assert!(
                fp_rerank.saturating_sub(fp_trim) >= (4 << 20),
                "trim_memory() freed too little: phys_footprint before={:.2} MiB after={:.2} MiB",
                mib(fp_rerank),
                mib(fp_trim),
            );
        }
        // The private commit, not the working set: a buffer committed whole and not yet touched shows only there. Each limit is the largest growth
        // of 20 runs (ten on a desktop PC, ten on the CI runner) plus 2 MiB or a quarter, whichever is more, rounded up to half a MiB, and less
        // than half of what it has to catch. Three are not such a figure: `Engine::new` and the keys, whose growth changed by the part of the block cache
        // that the first keys commit and no longer the load, and the total, which has 2 MiB on top of its largest growth so that nothing grows
        // in one stage unseen because another shrank. `colloquial.sjlm` (4.5 MiB on disk) and `trim_memory()`, which also gives back about 9 MiB
        // that is not the rerank's, have no limit of their own, as none would tell a fault from the noise. The total covers the first while it stays
        // above 28 MiB; with a total below that the whole file would fit under its limit, which then has to come down with it.
        #[cfg(windows)]
        for (what, before, after, limit_mib) in [
            ("Engine::new (lexicon-core.sjlx is 28.1 MiB on disk)", fp0, fp_lex, 10.0), // without the block cache
            ("load_lm (bigram.sjlm is 84.4 MiB on disk)", fp_lex, fp_lm, 15.0), // measured: at most 11.7
            ("load_tinylm (tinylm.sjtl is 29.5 MiB on disk)", fp_lm, fp_tl, 2.5), // at most 0.2
            ("the deferred trigram.sjt3 (49.4 MiB on disk)", fp_colloq, fp_formal, 3.0), // at most 0.5
            ("the first keys (the block cache is 8 MiB)", fp_formal, fp_typed, 12.0), // the cache and half as much again
            ("the first rerank (its scratch memory committed whole: at least 40.7 MiB)", fp_typed, fp_rerank, 8.0), // at most 5.7 with the keys
            ("everything up to the first rerank", fp0, fp_rerank, 32.5),
        ] {
            let grown = (after as f64 - before as f64) / (1024.0 * 1024.0);
            assert!(grown < limit_mib, "PrivateUsage grew {grown:.2} MiB in {what}, limit {limit_mib} MiB");
        }
        return;
    }

    let (base, lex_dir, lm_dir) = mirror_assets_with_bins(&root);
    let exe = std::env::current_exe().expect("current_exe");
    let out = std::process::Command::new(exe)
        .args(["--exact", "engine_startup_and_profile_switch_rss_hygiene", "--test-threads=1", "--nocapture"])
        .env("SHANJIE_E2E_RSS_LEXDIR", &lex_dir)
        .env("SHANJIE_E2E_RSS_LMDIR", &lm_dir)
        .output()
        .expect("spawn isolated e2e RSS child");
    let _ = std::fs::remove_dir_all(&base);
    // Past the test harness, which keeps the `eprint!` output of a test that passes: the figures belong in every CI log.
    std::io::Write::write_all(&mut std::io::stderr(), &out.stderr).unwrap();
    assert!(
        out.status.success(),
        "isolated e2e RSS child failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
}

/// `SEC-3B-09`: verifies `TinyLm::load(...).is_file_backed()` (0-VMA `BlockFile`) and that
/// externally truncating a loaded `tinylm.sjtl` causes `shanjie_rerank_run` to fail closed with
/// FFI code `4` (`SHANJIE_ERR_INTERNAL`) and leak zero partial output on `apply`.
#[test]
fn tinylm_file_backed_and_external_truncation_returns_ffi_code_4() {
    use core::ffi::*;
    use std::ffi::CString;
    use std::ptr;

    let root = repo_root();
    let lm_path = root.join("data/lm/bigram.sjlm");
    let tl_path = root.join("data/lm/tinylm.sjtl");
    if !lm_path.exists() || !tl_path.exists() {
        return;
    }

    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let tmp = std::env::temp_dir().join(format!("shanjie-tinylm-trunc-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&tmp).unwrap();
    let copy_tl = tmp.join("tinylm.sjtl");
    std::fs::copy(&tl_path, &copy_tl).unwrap();

    // 1. Direct `TinyLm::load` must report file-backed (0-VMA BlockFile).
    let loaded = TinyLm::load(&copy_tl).expect("TinyLm::load");
    assert!(loaded.is_file_backed(), "TinyLm::load must be file-backed");
    drop(loaded);

    // 2. Load via FFI, confirm normal rerank succeeds, then truncate the file externally on Unix
    //    and confirm `shanjie_rerank_run` fails closed with code `4` and `apply` leaks nothing.
    let lex_c = CString::new(root.join("data/lexicon").to_str().unwrap()).unwrap();
    let lm_c = CString::new(lm_path.to_str().unwrap()).unwrap();
    let tl_c = CString::new(copy_tl.to_str().unwrap()).unwrap();

    // This test is about the memory-first read path (docs/spec/c-abi.md §5.6): only core/tests/asset_mode_global.rs changes the
    // process-wide mode, so it must still be 0 here and on the engine.
    assert_eq!(shanjie_asset_mode(), 0, "only asset_mode_global.rs may change the process-wide load mode");
    let mut e: *mut ShanjieEngine = ptr::null_mut();
    assert_eq!(unsafe { shanjie_engine_new(lex_c.as_ptr(), 0, &mut e) }, 0);
    assert!(!e.is_null());
    assert_eq!(unsafe { shanjie_engine_asset_mode(e) }, 0, "the truncation test runs on a memory-first engine");
    assert_eq!(unsafe { shanjie_engine_load_lm(e, lm_c.as_ptr()) }, 0);
    assert_eq!(unsafe { shanjie_engine_load_tinylm(e, tl_c.as_ptr()) }, 0);

    let mut out: *mut ShanjieOutput = ptr::null_mut();
    assert_eq!(unsafe { shanjie_engine_set_rerank(e, 1, &mut out) }, 0);
    unsafe { shanjie_output_free(out) };
    out = ptr::null_mut();
    assert_eq!(unsafe { shanjie_engine_set_rerank_level(e, 2, &mut out) }, 0);
    unsafe { shanjie_output_free(out) };

    let c_key = |ch: char| ShanjieKey { kind: 1, ch: ch as u32, modifiers: 0 };
    // Type ㄨㄛˇ ㄗㄞˋ ㄐㄧㄚ (ji3y94ru8 ) -> triggers TinyLM forward pass.
    for ch in ['j', 'i', '3', 'y', '9', '4', 'r', 'u', '8', ' '] {
        let mut o: *mut ShanjieOutput = ptr::null_mut();
        assert_eq!(unsafe { shanjie_engine_key(e, c_key(ch), &mut o) }, 0);
        unsafe { shanjie_output_free(o) };
    }
    let mut job: *mut ShanjieRerankJob = ptr::null_mut();
    assert_eq!(unsafe { shanjie_engine_rerank_take(e, &mut job) }, 0);
    assert!(!job.is_null(), "expected RerankJob before truncation");

    // Normal run succeeds before truncation.
    assert_eq!(unsafe { shanjie_rerank_run(job) }, 0, "rerank before truncation must succeed");

    #[cfg(unix)]
    {
        // Truncate the backing file externally while the engine holds its BlockFile descriptor.
        std::fs::OpenOptions::new().write(true).open(&copy_tl).unwrap().set_len(128).unwrap();

        // The job may have the scores of its first run, and then reads nothing of the file (docs/spec/semantic-rerank.md §6.3). A trim takes them:
        // re-running the job (or running a fresh job) must hit positioned-I/O EOF -> IO_PANIC_MSG -> FFI code 4.
        assert_eq!(unsafe { shanjie_engine_trim_memory(e) }, 0);
        let rc = unsafe { shanjie_rerank_run(job) };
        assert_eq!(rc, 4, "externally truncated tinylm.sjtl must fail closed with FFI code 4 (got {rc})");

        // Fresh job after truncation must also fail closed with code 4 and leak zero result on apply.
        let mut reset_o: *mut ShanjieOutput = ptr::null_mut();
        assert_eq!(unsafe { shanjie_engine_reset(e, 1, &mut reset_o) }, 0);
        unsafe { shanjie_output_free(reset_o) };
        for ch in ['j', 'i', '3', 'y', '9', '4', 'r', 'u', '8', ' '] {
            let mut o: *mut ShanjieOutput = ptr::null_mut();
            assert_eq!(unsafe { shanjie_engine_key(e, c_key(ch), &mut o) }, 0);
            unsafe { shanjie_output_free(o) };
        }
        let mut job2: *mut ShanjieRerankJob = ptr::null_mut();
        assert_eq!(unsafe { shanjie_engine_rerank_take(e, &mut job2) }, 0);
        assert!(!job2.is_null(), "expected RerankJob after truncation");
        assert_eq!(unsafe { shanjie_rerank_run(job2) }, 4, "fresh job on truncated tinylm.sjtl must return 4");
        let mut apply_o: *mut ShanjieOutput = ptr::null_mut();
        let apply_rc = unsafe { shanjie_engine_rerank_apply(e, job2, &mut apply_o) };
        assert_ne!(apply_rc, 0, "apply after failed rerank must not produce a change");
        assert!(apply_o.is_null(), "apply after failed rerank must leave *out NULL (zero leak)");
        unsafe { shanjie_rerank_free(job2) };
    }

    unsafe {
        shanjie_rerank_free(job);
        shanjie_engine_free(e);
    }
    let _ = std::fs::remove_dir_all(&tmp);
}
