//! The pure parts of the Linux engine (LINUX-C1 §2.2): key mapping, the settings file and (on Unix) the IBus value builders.
pub mod config;
pub mod keys;
#[cfg(unix)]
pub mod ibus_types;
