//! The pure parts of the Linux engine (LINUX-C1 §2.2, LINUX-C2S, LINUX-MT-2): key mapping, the settings file, the privacy gate,
//! the restart rules and the order of the engine setup on every platform; the settings watcher, the watchdog and the IBus value
//! builders on Unix; the learning lock and the supervisor on Linux.
pub mod config;
pub mod keys;
pub mod privacy;
pub mod restart;
pub mod startup;
#[cfg(unix)]
pub mod ibus_types;
#[cfg(target_os = "linux")]
pub mod learnlock;
#[cfg(unix)]
pub mod reload;
#[cfg(target_os = "linux")]
pub mod supervisor;
#[cfg(unix)]
pub mod watchdog;
