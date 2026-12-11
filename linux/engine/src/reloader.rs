//! Applying a reloaded settings file (LINUX-C2S §2.3 item 3; docs/spec/linux.md §4.1), the same decisions as the Windows host's
//! `ReloadDriver::apply` (windows/host/src/settings_reg.rs): nothing when `affects_anything` is false; a rebuild from the
//! process's sole `SharedHandle` when `affects_rebuild` (500 ms cooldown between rebuilds; a failed rebuild keeps the live
//! engine with its packs and layout and applies the rest); otherwise `apply_settings_in_place`. Rebuilding runs on the watcher
//! thread, outside `SHARED`. A rebuilt engine gets the rerank threads the start-up engine got (LINUX-MT-2: an engine starts at 1).
//! ponytail: a copy of the Windows decisions without the registry and update parts; extract a shared driver when a third user
//! appears (the Windows one reads the registry, so it cannot be shared by #[path]).

use crate::diag;
use crate::engine::{self, SharedHandle};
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
        if !engine::affects_anything(&self.current, &next) {
            self.current = next;
            return false;
        }
        if self.current.diag_log != next.diag_log {
            diag::set_enabled(next.diag_log);
        }
        if engine::affects_rebuild(&self.current, &next) {
            if let Some(prev) = self.last_rebuild {
                let elapsed = prev.elapsed();
                if elapsed < REBUILD_COOLDOWN {
                    std::thread::sleep(REBUILD_COOLDOWN - elapsed);
                }
            }
            self.last_rebuild = Some(Instant::now());
            if let Some(new_eng) = self.shared.as_ref().and_then(|s| engine::rebuild_from_shared(s, &self.dir, &next)) {
                if self.rerank_threads == 4 {
                    // SAFETY: `new_eng` is a fresh, uniquely owned engine, not installed yet. The process's pool already exists (the
                    // start-up engine built it), so this does not fail; were it to, the engine would stay at 1.
                    let _ = unsafe { shanjie_core::ffi::shanjie_engine_set_rerank_threads(new_eng.as_ptr(), 4) };
                }
                let gen = engine::install_rebuilt(new_eng, &next);
                diag::record_settings_reload(gen, next.key_scheme, next.rerank, engine::active_packs_mask(&next), true);
                self.current = next;
                return true;
            }
            // Rebuild failed: the live engine stays with its packs and layout; everything else still applies.
            let mut kept = next;
            kept.pack_acg = self.current.pack_acg;
            kept.pack_quotes = self.current.pack_quotes;
            kept.pack_it = self.current.pack_it;
            kept.pack_meme = self.current.pack_meme;
            kept.pack_beauty = self.current.pack_beauty;
            kept.pack_medical = self.current.pack_medical;
            kept.pack_legal = self.current.pack_legal;
            kept.layout = self.current.layout;
            // The punctuation table goes with the engine that was built, so the key habits stay with it too.
            if engine::chewing_lists(&self.current) != engine::chewing_lists(&kept) {
                kept.key_scheme = self.current.key_scheme;
                kept.punct_layout = self.current.punct_layout;
            }
            let gen = engine::apply_settings_in_place(&kept);
            diag::record_settings_reload(gen, kept.key_scheme, kept.rerank, engine::active_packs_mask(&kept), false);
            self.current = kept;
            return true;
        }
        let gen = engine::apply_settings_in_place(&next);
        diag::record_settings_reload(gen, next.key_scheme, next.rerank, engine::active_packs_mask(&next), true);
        self.current = next;
        true
    }

    /// The key scheme the live engine runs with (a failed rebuild keeps the old one).
    pub fn key_scheme(&self) -> u8 {
        self.current.key_scheme
    }
}
