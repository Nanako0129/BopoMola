//! `bopomola-engine`, the Linux resident engine (docs/spec/linux.md; LINUX-C1 §2.2): one per user session, the only process that
//! loads the models, and itself the IBus engine (`ibus`). The state machine is the Windows resident host's (`windows/host/src`),
//! shared by path like windows/host shares the text service's modules: one copy, no Windows behaviour changed.
//! ponytail: #[path] sharing; extract a shared crate when a third user appears or Linux has to diverge (LINUX-C1 §2.2 item 2).
//! R2: no composition, commit, candidate or key reaches a log, a file or an error.

#[cfg(unix)]
#[allow(dead_code)]
#[path = "../../../windows/host/src/diag.rs"]
mod diag;
#[cfg(unix)]
#[allow(dead_code)]
#[path = "../../../windows/host/src/engine.rs"]
mod engine;
#[cfg(unix)]
#[allow(dead_code)]
#[path = "../../../windows/host/src/guard.rs"]
mod guard;
#[cfg(unix)]
#[allow(dead_code)]
#[path = "../../../windows/host/src/pred.rs"]
mod pred;
#[cfg(unix)]
#[allow(dead_code)]
#[path = "../../../windows/host/src/profile.rs"]
mod profile;
#[cfg(unix)]
#[allow(dead_code)]
#[path = "../../../windows/host/src/rerank.rs"]
mod rerank;
#[cfg(unix)]
#[allow(dead_code)]
#[path = "../../../windows/host/src/simplified.rs"]
mod simplified;
#[cfg(unix)]
#[allow(dead_code)]
#[path = "../../../windows/host/src/startup.rs"]
mod startup;
#[cfg(unix)]
#[allow(dead_code)]
#[path = "../../../windows/tip/src/timing.rs"]
mod timing;

#[cfg(unix)]
mod ibus;
#[cfg(unix)]
mod reloader;
/// `--socket`, the fcitx5 addon's engine (LINUX-C4): Linux; elsewhere only in a development build, for local tests.
#[cfg(any(target_os = "linux", all(unix, feature = "dev")))]
mod serve;

/// The file the supervisor executes the worker from (LINUX-C2S §2.4): the component's `@ENGINE@`, fixed at build time
/// (`BOPOMOLA_ENGINE_PATH` when building, else `/usr/libexec/bopomola-engine`), never from `PATH` or the environment at run time.
/// A development build (`--features dev`) executes `/proc/self/exe` instead; a package never does (after an upgrade it names
/// the old inode, and old code with new data could crash forever).
#[cfg(all(target_os = "linux", not(feature = "dev")))]
const WORKER_EXE: &str = match option_env!("BOPOMOLA_ENGINE_PATH") {
    Some(p) => p,
    None => "/usr/libexec/bopomola-engine",
};
#[cfg(all(target_os = "linux", feature = "dev"))]
const WORKER_EXE: &str = "/proc/self/exe";

/// Wrong arguments.
const EXIT_USAGE: i32 = 2;

/// The package version (LINUX-C9a §2.2 item 7): the packaging build passes it as `BOPOMOLA_VERSION`; any other build says `0~dev`.
/// The component's `<version>` and the package version carry the same string.
const VERSION: &str = match option_env!("BOPOMOLA_VERSION") {
    Some(v) => v,
    None => "0~dev",
};

fn main() {
    // `--version` prints the version and exits before anything else: no bus, no model.
    if std::env::args_os().nth(1).is_some_and(|a| a == "--version") {
        println!("{VERSION}");
        return;
    }
    // Cap glibc malloc arenas from `8 * ncpus` to `2` while single-threaded, before any `fork()`
    // or thread spawns (survives `supervisor::spawn`'s `env_clear()`, `SEC-3B-07`).
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        // SAFETY: `mallopt(M_ARENA_MAX, 2)` is called once at startup while single-threaded,
        // before any thread spawn or fork.
        unsafe {
            let _ = libc::mallopt(libc::M_ARENA_MAX, 2);
        }
    }
    // First: a silent panic hook (a panic message may hold typed text, R2; no log or tracing subscriber is ever installed),
    // then no core dump (LINUX-C2S §2.4).
    #[cfg(unix)]
    guard::install_hook();
    #[cfg(target_os = "linux")]
    bopomola_engine::supervisor::harden();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let code = match args.as_slice() {
        #[cfg(target_os = "linux")]
        ["--ibus"] => bopomola_engine::supervisor::run(std::path::Path::new(WORKER_EXE), cfg!(feature = "dev")),
        #[cfg(all(unix, not(target_os = "linux")))]
        ["--ibus"] => ibus::run(false),
        #[cfg(unix)]
        ["--ibus-worker"] => ibus::run(false),
        #[cfg(unix)]
        ["--ibus-worker", "--restarted"] => ibus::run(true),
        #[cfg(any(target_os = "linux", all(unix, feature = "dev")))]
        ["--socket"] => serve::run(),
        _ => {
            bopomola_engine::say!("usage: bopomola-engine --ibus | --socket");
            EXIT_USAGE
        }
    };
    std::process::exit(code);
}
