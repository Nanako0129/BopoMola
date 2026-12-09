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
#[path = "../../../windows/host/src/startup.rs"]
mod startup;
#[cfg(unix)]
#[allow(dead_code)]
#[path = "../../../windows/tip/src/timing.rs"]
mod timing;

#[cfg(unix)]
mod ibus;

fn main() {
    #[cfg(unix)]
    ibus::run();
}
