//! The released DLLs as the tests need them: their wire format and checks (`v12` to `v20`) and their key rules (`dll_*`).
//! Built into test binaries only (`shanjie-win-proto`, and `shanjie-host` by path). 1.2.0, 1.2.1 and 1.2.2 share one wire format; 1.2.0 and 1.2.1 share
//! their key rules.
#![allow(dead_code, unused_imports)]

pub mod dll_1_2_1;
pub mod dll_1_2_2;
pub mod dll_1_3_0;
pub mod dll_1_3_1;
pub mod dll_1_3_2;
pub mod v12;
pub mod v17;
pub mod v18;
pub mod v19;
pub mod v20;
