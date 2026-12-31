//! The pure parts of the Linux engine (LINUX-C1 §2.2, LINUX-C2S, LINUX-MT-2): key mapping, the settings file, the privacy gate,
//! the restart rules, the finished-job wake-up, the restart diagnostics, what one IBus call sends, the order of the engine setup and the Linux chat app list on every platform; the
//! settings watcher, the watchdog, the IBus value builders, the property calls in the order of arrival, the `--socket` transport (LINUX-C4) and its doorbell on Unix; the learning lock
//! and the supervisor on Linux.

/// One line on stderr, in fixed English with no typed text. `eprintln!` panics when the line cannot be written, which ends the thread that says it,
/// and the engine inherits the stderr of its fcitx5: after `fcitx5 -rd` and closing the terminal every write fails. Nothing here may depend on it.
#[macro_export]
macro_rules! say {
    ($($line:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stderr(), $($line)*);
    }};
}

pub mod chat_apps;
pub mod cjk_spacing;
pub mod config;
pub mod done;
pub mod keys;
pub mod marking;
pub mod notready_buf;
pub mod privacy;
pub mod reload_plan;
pub mod restart;
pub mod restartlog;
pub mod round;
pub mod startup;
#[cfg(unix)]
pub mod bell;
#[cfg(unix)]
pub mod ibus_types;
#[cfg(target_os = "linux")]
pub mod learnlock;
#[cfg(unix)]
pub mod ordered_props;
#[cfg(unix)]
pub mod reload;
#[cfg(unix)]
pub mod socket;
#[cfg(target_os = "linux")]
pub mod supervisor;
#[cfg(unix)]
pub mod watchdog;
#[cfg(unix)]
pub mod shift_keys;
/// The Windows text service's single-Shift state machine, shared by path (pure; its Win32 helpers are `cfg(windows)`).
#[cfg(unix)]
#[path = "../../../windows/tip/src/shift_tap.rs"]
pub mod shift_tap;
