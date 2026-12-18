//! Applying a reloaded settings file (LINUX-C2S §2.3 item 3; docs/spec/linux.md §4.1), the same decisions as the Windows host's
//! `ReloadDriver::apply` (windows/host/src/settings_reg.rs): nothing when `affects_anything` is false; a rebuild from the
//! process's sole `SharedHandle` when `affects_rebuild` (500 ms cooldown between rebuilds; a failed rebuild keeps the live
//! engine with its packs and layout and applies the rest); otherwise `apply_settings_in_place`. Rebuilding runs on the watcher
//! thread, outside `SHARED`. A rebuilt engine gets the rerank threads the start-up engine got (LINUX-MT-2: an engine starts at 1).
//! ponytail: a copy of the Windows decisions without the registry and update parts; extract a shared driver when a third user
//! appears (the Windows one reads the registry, so it cannot be shared by #[path]).

use crate::diag;
use crate::engine::{self, SharedHandle};
use crate::ibus::shuangpin_payload;
use bopomola_engine::reload_plan::{self, Applied};
use shanjie_win_proto::settings::Settings;
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// The Windows host's `REBUILD_COOLDOWN`.
const REBUILD_COOLDOWN: Duration = Duration::from_millis(500);

pub struct Reloader {
    dir: PathBuf,
    shared: Option<SharedHandle>,
    current: Settings,
    last_rebuild: Option<Instant>,
    /// The start-up engine's rerank threads as read back (1 or 4; 0 when the read failed): a rebuilt engine is set to 4 when this is 4.
    rerank_threads: u32,
}

impl Reloader {
    pub fn new(dir: PathBuf, shared: Option<SharedHandle>, initial: Settings, rerank_threads: u32) -> Self {
        Reloader { dir, shared, current: initial, last_rebuild: None, rerank_threads }
    }

    /// Applies a freshly read snapshot; true when anything active changed.
    pub fn apply(&mut self, next: Settings) -> bool {
        // SEC-07: lazily load bundled OpenCC tables strictly outside `SHARED` before `reload_plan::apply`. OPENCC-PIN-1: the pin is
        // held until this function returns, after the commit, so the idle trim cannot unload the converter in between.
        let _pin = engine::preload_simplified(next.simplified_output);
        let dir = &self.dir;
        let shared = &mut self.shared;
        let last_rebuild = &mut self.last_rebuild;
        let rerank_threads = self.rerank_threads;
        match reload_plan::apply(
            &mut self.current,
            next,
            engine::affects_anything,
            engine::affects_rebuild,
            engine::chewing_lists,
            diag::set_enabled,
            shuangpin_payload,
            || {
                if let Some(prev) = *last_rebuild {
                    let elapsed = prev.elapsed();
                    if elapsed < REBUILD_COOLDOWN {
                        std::thread::sleep(REBUILD_COOLDOWN - elapsed);
                    }
                }
                *last_rebuild = Some(Instant::now());
            },
            |next_s, payload| shared.as_mut().and_then(|s| engine::rebuild_for_settings(s, dir, next_s, payload)),
            |new_eng, next_s, payload| {
                if rerank_threads == 4 {
                    // SAFETY: `new_eng` is a fresh, uniquely owned engine, not installed yet. The process's pool already exists (the
                    // start-up engine built it), so this does not fail; were it to, the engine would stay at 1.
                    let _ = unsafe { shanjie_core::ffi::shanjie_engine_set_rerank_threads(new_eng.as_ptr(), 4) };
                }
                engine::install_rebuilt_with_payload(new_eng, next_s, payload)
            },
            engine::apply_settings_in_place_with_payload,
        ) {
            Applied::Unchanged => false,
            Applied::Rebuilt { gen } | Applied::InPlace { gen } => {
                diag::record_settings_reload(gen, self.current.key_scheme, self.current.rerank, engine::active_packs_mask(&self.current), true);
                true
            }
            Applied::FallbackInPlace { gen } => {
                diag::record_settings_reload(gen, self.current.key_scheme, self.current.rerank, engine::active_packs_mask(&self.current), false);
                true
            }
        }
    }

    /// The key scheme the live engine runs with (a failed rebuild keeps the old one).
    pub fn key_scheme(&self) -> u8 {
        self.current.key_scheme
    }

    /// Whether Simplified Chinese output is enabled on the live engine.
    pub fn simplified_output(&self) -> bool {
        self.current.simplified_output
    }
}
