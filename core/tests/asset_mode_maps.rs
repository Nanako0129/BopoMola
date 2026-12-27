//! MEM-MODE-SWITCH-1 §2.3, SPEEDFIRST-FULLMAP §2.2 (docs/spec/c-abi.md §5.6): the load mode really changes how the large files are read. An
//! engine built speed first has `lexicon-core.sjlx`, `tinylm.sjtl` and every model file it loaded in the process's list of mapped files; one
//! built memory first has none of them, once loaded.
//! The mode is passed explicitly (`Engine::new_with_mode`); the process-wide value is never touched here.
use core::engine::AssetMode;
#[cfg(any(target_os = "macos", target_os = "linux"))]
use core::engine::{Engine, Layout, LEXICON_BIN_FILE};
use std::path::{Path, PathBuf};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf()
}

/// The paths of every file mapped into this process now.
#[cfg(target_os = "macos")]
fn mapped_files() -> Vec<String> {
    extern "C" {
        static mach_task_self_: u32;
        fn mach_vm_region(task: u32, addr: *mut u64, size: *mut u64, flavor: i32, info: *mut i32, count: *mut u32, object: *mut u32) -> i32;
        fn proc_regionfilename(pid: i32, address: u64, buffer: *mut u8, size: u32) -> i32;
        fn getpid() -> i32;
    }
    const VM_REGION_BASIC_INFO_64: i32 = 9;
    let mut out = Vec::new();
    let mut addr = 0u64;
    loop {
        let (mut size, mut info, mut count, mut object) = (0u64, [0i32; 9], 9u32, 0u32);
        // SAFETY: valid out pointers; `info` holds VM_REGION_BASIC_INFO_COUNT_64 (9) ints.
        let kr = unsafe { mach_vm_region(mach_task_self_, &mut addr, &mut size, VM_REGION_BASIC_INFO_64, info.as_mut_ptr(), &mut count, &mut object) };
        if kr != 0 || size == 0 {
            break;
        }
        let mut buf = [0u8; 4096];
        // SAFETY: `buf` is writable for its length; `addr` is the start of a region of this process.
        let n = unsafe { proc_regionfilename(getpid(), addr, buf.as_mut_ptr(), buf.len() as u32) };
        if n > 0 {
            out.push(String::from_utf8_lossy(&buf[..n as usize]).into_owned());
        }
        addr = addr.saturating_add(size);
    }
    out
}

#[cfg(target_os = "linux")]
fn mapped_files() -> Vec<String> {
    std::fs::read_to_string("/proc/self/maps").unwrap().lines().filter_map(|l| l.split_whitespace().nth(5).map(str::to_string)).collect()
}

/// A data folder with this checkout's lexicon files and a `lexicon-core.sjlx` built from them (the App ships one; the repo does not).
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn lexicon_with_bin(root: &Path) -> PathBuf {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let dir = std::env::temp_dir().join(format!("shanjie-asset-maps-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for entry in std::fs::read_dir(root.join("data/lexicon")).unwrap() {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_file() {
            std::fs::copy(entry.path(), dir.join(entry.file_name())).unwrap();
        }
    }
    let image = core::lexbin::build_image(&dir).unwrap();
    core::lexbin::write_atomic(&dir.join(LEXICON_BIN_FILE), &image).unwrap();
    dir
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn speed_first_maps_the_large_files_and_memory_first_maps_none() {
    let root = repo_root();
    let (lm, tl) = (root.join("data/lm/bigram.sjlm"), root.join("data/lm/tinylm.sjtl"));
    if !lm.exists() || !tl.exists() {
        return;
    }
    let dir = lexicon_with_bin(&root);
    let canon_name = |p: &Path| {
        std::fs::canonicalize(p)
            .ok()
            .and_then(|c| c.file_name().map(|n| format!("/{}", n.to_string_lossy())))
            .unwrap_or_else(|| format!("/{}", p.file_name().unwrap().to_string_lossy()))
    };
    let tl_name = canon_name(&tl);
    let lm_names: Vec<String> = ["bigram.sjlm", "classes.sjc", "kn.sjkn", "trigram.sjt3"]
        .into_iter()
        .map(|n| canon_name(&root.join("data/lm").join(n)))
        .collect();
    let tri_name = lm_names[3].clone();
    let has = |files: &[String], name: &str| files.iter().any(|f| f.ends_with(name));
    for mode in [AssetMode::MemoryFirst, AssetMode::SpeedFirst] {
        let mut e = Engine::new_with_mode(&dir, Layout::Standard, None, mode).unwrap();
        e.set_profile(core::lm::Profile::Chat).unwrap();
        e.load_lm(&lm).unwrap();
        e.load_tinylm(&tl).unwrap();
        assert_eq!(e.asset_mode(), mode);
        assert_eq!(e.lexicon_source(), "mmap", "premise: the lexicon comes from the binary file");
        let files = mapped_files();
        let speed = mode == AssetMode::SpeedFirst;
        assert_eq!(has(&files, LEXICON_BIN_FILE), speed, "{mode:?}: lexicon-core.sjlx mapped");
        assert_eq!(has(&files, &tl_name), speed, "{mode:?}: tinylm.sjtl ({tl_name}) mapped");
        for name in &lm_names {
            assert_eq!(has(&files, name), speed, "{mode:?}: {name} mapped");
        }
        // Switching to Formal reuses the unified `trigram.sjt3` without error or double-mapping.
        e.set_profile(core::lm::Profile::Formal).unwrap();
        assert_eq!(has(&mapped_files(), &tri_name), speed, "{mode:?}: trigram.sjt3 ({tri_name}) mapped after the switch");
        drop(e);
        let after = mapped_files();
        for name in std::iter::once(&tl_name).chain(lm_names.iter()) {
            assert!(!has(&after, name), "{mode:?}: freeing the engine unmaps {name}");
        }
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// MEM-MODE-SWITCH-1 §2.4 (docs/spec/models.md §2.2): speed first keeps `tinylm.sjtl` mapped. Truncating it under a loaded model, then reading
/// every weight again (the slabs emptied first, so the restore reads the mapping), either ends the process with a fault or still gives the
/// scores from before the truncation; never other scores. Linux faults (a page past the new end of a file mapping is a SIGBUS). macOS on
/// the development Macs keeps serving the pages it mapped (measured 2026-12-17), so there the test only holds the "never other scores" half.
/// Memory first instead fails closed with code 4 (`mmap_rss.rs`). Run in a child, which turns SIGBUS and SIGSEGV into exit codes 77 and 78
/// (no crash report), exits 0 with the same scores and 3 with other ones.
#[cfg(unix)]
#[test]
fn speed_first_truncation_faults_or_reads_the_old_bytes() {
    use core::lm::Lm;
    use core::tinylm::TinyLm;
    let root = repo_root();
    let (lm, tl) = (root.join("data/lm/bigram.sjlm"), root.join("data/lm/tinylm.sjtl"));
    if !lm.exists() || !tl.exists() {
        return;
    }
    if let Some(copy) = std::env::var_os("SHANJIE_ASSET_TRUNC_SJTL") {
        extern "C" {
            fn signal(sig: i32, handler: extern "C" fn(i32)) -> usize;
            fn _exit(code: i32) -> !;
        }
        extern "C" fn on_bus(_: i32) {
            // SAFETY: `_exit` is async-signal-safe.
            unsafe { _exit(77) }
        }
        extern "C" fn on_segv(_: i32) {
            // SAFETY: `_exit` is async-signal-safe.
            unsafe { _exit(78) }
        }
        #[cfg(target_os = "linux")]
        const SIGBUS: i32 = 7;
        #[cfg(not(target_os = "linux"))]
        const SIGBUS: i32 = 10;
        const SIGSEGV: i32 = 11;
        // SAFETY: plain handlers that only call `_exit`.
        unsafe {
            signal(SIGBUS, on_bus);
            signal(SIGSEGV, on_segv);
        }
        let lm = Lm::load(&lm).unwrap();
        let model = TinyLm::load_paired_mode(Path::new(&copy), &lm, AssetMode::SpeedFirst).unwrap();
        assert!(model.is_mapped());
        let score = || format!("{:?}", model.ll_pred(&["\u{4eca}\u{5929}", "\u{91d1}\u{5929}"], "\u{6211}").map(|r| r.map(|v| v.iter().map(|x| x.to_bits()).collect::<Vec<_>>())));
        let before = score();
        model.trim_memory(); // empty the slabs: the next restore reads the mapping again
        std::fs::OpenOptions::new().write(true).open(&copy).unwrap().set_len(4096).unwrap();
        let after = score();
        std::process::exit(if after == before { 0 } else { 3 });
    }
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let dir = std::env::temp_dir().join(format!("shanjie-asset-trunc-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let copy = dir.join("tinylm.sjtl");
    std::fs::copy(&tl, &copy).unwrap();
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "speed_first_truncation_faults_or_reads_the_old_bytes", "--test-threads=1"])
        .env("SHANJIE_ASSET_TRUNC_SJTL", &copy)
        .output()
        .unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    let code = out.status.code();
    eprintln!("speed-first truncation child exit code: {code:?}");
    #[cfg(target_os = "linux")]
    let ok = matches!(code, Some(77 | 78));
    #[cfg(not(target_os = "linux"))]
    let ok = matches!(code, Some(0 | 77 | 78));
    assert!(ok, "speed first after truncation must fault or read the old bytes: {:?}\n{}", out.status, String::from_utf8_lossy(&out.stderr));
}
