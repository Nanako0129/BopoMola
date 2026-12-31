//! Hardened per-object composing-key buffer and bounded replay registry for the IBus worker's
//! post-restart `NotReady` window (LINUX-M6-ISSUE-348; docs/spec/linux.md §2.1, §5).
//!
//! Pure and platform-independent (zero `zbus` imports): tested on every platform via
//! `cargo test -p bopomola-engine --lib`. Neither [`NotReadyBuf`] nor [`ReplayBatch`] derives
//! `Debug` (R2); occupied inline slots are wiped with `ptr::write_volatile` +
//! `compiler_fence(Ordering::SeqCst)` so LLVM DSE cannot elide zeroing (`SEC-04`).

use crate::keys::{self, Key};
use std::sync::atomic::{compiler_fence, Ordering};
use std::time::{Duration, Instant};

/// Maximum composing keys buffered per engine object while `!engine::ready()`.
pub const BUF_MAX_KEYS: usize = 32;
/// Maximum age of a buffered sequence from its first key (`SEC-09`).
pub const BUF_TTL: Duration = Duration::from_secs(5);
/// Maximum distinct engine objects queued for post-load replay (`SEC-01`).
pub const MAX_PENDING_REPLAY: usize = 16;

const KIND_SPACE: u32 = 2;
const IBUS_MOD3_MASK: u32 = 1 << 5;
const IBUS_BUTTONS_MASK: u32 = 0x1f << 8;

/// IBus modifier bits disallowed when buffering during `NotReady` (`SEC-03`).
/// Ignores ONLY `IBUS_MOD2_MASK` (`1 << 4`, NumLock).
pub const DISALLOWED_MODS: u32 = keys::IBUS_SHIFT_MASK
    | keys::IBUS_LOCK_MASK
    | keys::IBUS_CONTROL_MASK
    | keys::IBUS_MOD1_MASK
    | IBUS_MOD3_MASK
    | keys::IBUS_MOD4_MASK
    | keys::IBUS_MOD5_MASK
    | keys::IBUS_SUPER_MASK
    | keys::IBUS_HYPER_MASK
    | keys::IBUS_META_MASK
    | IBUS_BUTTONS_MASK;

const ZERO_KEY: Key = Key { kind: 0, ch: 0, modifiers: 0 };

#[inline(never)]
fn zero_slots(slots: &mut [Key]) {
    for slot in slots {
        // SAFETY: `slot` is a valid, aligned, exclusively borrowed `&mut Key`.
        unsafe { std::ptr::write_volatile(slot, ZERO_KEY) };
    }
    compiler_fence(Ordering::SeqCst);
}

/// Strict allowlist for composing keys during `!engine::ready()` (`SEC-03`, `SEC-05`).
///
/// - Rejects key releases and any bit in [`DISALLOWED_MODS`] (ignores only `IBUS_MOD2_MASK`).
/// - Maps via `keys::map_key(keyval, keycode, state, false)`:
///   - `KIND_CHAR`: allowed, except ASCII digits `'0'..='9'` when `buf_empty && matches!(layout, 2 | 3)` and
///     unshifted `'-'` / `'='` when `buf_empty && layout == 3`.
///   - `KIND_SPACE` (`2`) and `KIND_ENTER` (`3`): allowed ONLY when `!buf_empty`.
///   - Everything else (`Escape`, `Backspace`, arrows, `Tab`, keypad, unknown): rejected (`None`).
pub fn allow_key(keyval: u32, keycode: u32, state: u32, buf_empty: bool, layout: u8) -> Option<Key> {
    if state & (DISALLOWED_MODS | keys::IBUS_RELEASE_MASK) != 0 {
        return None;
    }
    let k = keys::map_key(keyval, keycode, state, false)?;
    if k.modifiers != 0 {
        return None;
    }
    match k.kind {
        keys::KIND_CHAR => {
            if buf_empty && matches!(layout, 2 | 3) && matches!(k.ch, 0x30..=0x39) {
                None
            } else if buf_empty && layout == 3 && matches!(k.ch, 0x2D | 0x3D) {
                None
            } else {
                Some(k)
            }
        }
        KIND_SPACE | keys::KIND_ENTER => (!buf_empty).then_some(k),
        _ => None,
    }
}

/// Result of attempting to buffer one allowlisted key in [`NotReadyBuf`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PushOutcome {
    Buffered,
    OverflowOrExpired,
    Abandoned,
}

/// Owned inline batch of buffered keys returned by [`NotReadyBuf::take_for_replay`].
/// Zero heap allocations, no `Debug` implementation (R2), volatile-zeroed on drop (`SEC-04`).
pub struct ReplayBatch {
    keys: [Key; BUF_MAX_KEYS],
    len: usize,
}

impl ReplayBatch {
    pub fn as_slice(&self) -> &[Key] {
        &self.keys[..self.len]
    }
}

impl Drop for ReplayBatch {
    fn drop(&mut self) {
        let n = self.len.min(BUF_MAX_KEYS);
        zero_slots(&mut self.keys[..n]);
        self.len = 0;
    }
}

/// Per-object fixed inline composing-key buffer for the `!engine::ready()` window (`SEC-04`, `SEC-09`).
/// Zero heap allocations, no `Debug` implementation (R2), volatile-zeroed on every clear and drop.
pub struct NotReadyBuf {
    keys: [Key; BUF_MAX_KEYS],
    len: usize,
    first_at: Option<Instant>,
    abandoned: bool,
    ttl: Duration,
}

impl NotReadyBuf {
    pub const fn new() -> Self {
        Self::with_ttl(BUF_TTL)
    }

    /// Creates a buffer with an explicit TTL (production callers always use [`BUF_TTL`];
    /// dev-only CI E2E harnesses may raise it via `BOPOMOLA_TEST_BUF_TTL_MS`).
    pub const fn with_ttl(ttl: Duration) -> Self {
        Self {
            keys: [ZERO_KEY; BUF_MAX_KEYS],
            len: 0,
            first_at: None,
            abandoned: false,
            ttl,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_abandoned(&self) -> bool {
        self.abandoned
    }

    fn wipe_occupied(&mut self) {
        let n = self.len.min(BUF_MAX_KEYS);
        zero_slots(&mut self.keys[..n]);
        self.len = 0;
        self.first_at = None;
    }

    /// Lifecycle boundary clear: wipes keys and resets `abandoned = false`.
    pub fn clear(&mut self) {
        self.wipe_occupied();
        self.abandoned = false;
    }

    /// Overflow or TTL expiry: wipes keys and sets `abandoned = true` for the remainder of the `NotReady` window.
    pub fn abandon(&mut self) {
        self.wipe_occupied();
        self.abandoned = true;
    }

    /// Non-allowlisted key during `NotReady`: wipes pending keys while preserving `abandoned`.
    pub fn drop_pending(&mut self) {
        self.wipe_occupied();
    }

    /// Called once `engine::ready()` is observed `true`: wipes any residual keys and resets `abandoned = false`.
    pub fn reset_ready(&mut self) {
        self.wipe_occupied();
        self.abandoned = false;
    }

    /// Buffers one allowlisted key at `now`.
    pub fn push(&mut self, key: Key, now: Instant) -> PushOutcome {
        if self.abandoned {
            return PushOutcome::Abandoned;
        }
        if let Some(t0) = self.first_at {
            if now.saturating_duration_since(t0) > self.ttl {
                self.abandon();
                return PushOutcome::OverflowOrExpired;
            }
        }
        if self.len >= BUF_MAX_KEYS {
            self.abandon();
            return PushOutcome::OverflowOrExpired;
        }
        if self.len == 0 {
            self.first_at = Some(now);
        }
        self.keys[self.len] = key;
        self.len += 1;
        PushOutcome::Buffered
    }

    /// Takes buffered keys for FIFO replay if non-empty and within [`BUF_TTL`]; wipes `self` immediately.
    /// If expired (`now - first_at > BUF_TTL`), triggers [`Self::abandon`] and returns `None`.
    pub fn take_for_replay(&mut self, now: Instant) -> Option<ReplayBatch> {
        if self.abandoned {
            self.drop_pending();
            return None;
        }
        if self.len == 0 {
            return None;
        }
        if let Some(t0) = self.first_at {
            if now.saturating_duration_since(t0) > self.ttl {
                self.abandon();
                return None;
            }
        }
        let n = self.len.min(BUF_MAX_KEYS);
        let mut batch = ReplayBatch { keys: [ZERO_KEY; BUF_MAX_KEYS], len: n };
        batch.keys[..n].copy_from_slice(&self.keys[..n]);
        self.clear();
        Some(batch)
    }

    #[cfg(test)]
    fn raw_slots(&self) -> &[Key; BUF_MAX_KEYS] {
        &self.keys
    }
}

impl Default for NotReadyBuf {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for NotReadyBuf {
    fn drop(&mut self) {
        self.clear();
    }
}

/// Outcome of registering an engine object for post-load replay (`SEC-01`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegisterOutcome {
    Registered,
    AlreadyReady,
    Full,
}

/// Bounded registry of engine objects with buffered `NotReady` keys awaiting the single sequential
/// post-load drain thread (`SEC-01`). Generic over `(S, P)` so this module stays `zbus`-free.
pub struct ReplayRegistry<S, P> {
    ready: bool,
    pending: Vec<(S, P)>,
}

impl<S, P> ReplayRegistry<S, P> {
    pub const fn new() -> Self {
        Self { ready: false, pending: Vec::new() }
    }

    pub fn register(&mut self, server: S, path: P) -> RegisterOutcome
    where
        P: PartialEq,
    {
        if self.ready {
            return RegisterOutcome::AlreadyReady;
        }
        if self.pending.iter().any(|(_, p)| p == &path) {
            return RegisterOutcome::Registered;
        }
        if self.pending.len() >= MAX_PENDING_REPLAY {
            return RegisterOutcome::Full;
        }
        self.pending.push((server, path));
        RegisterOutcome::Registered
    }

    pub fn unregister(&mut self, path: &P)
    where
        P: PartialEq,
    {
        self.pending.retain(|(_, p)| p != path);
    }

    pub fn mark_ready_and_take(&mut self) -> Vec<(S, P)> {
        self.ready = true;
        std::mem::take(&mut self.pending)
    }
}

impl<S, P> Default for ReplayRegistry<S, P> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const IBUS_MOD2_MASK: u32 = 1 << 4;

    fn key_h() -> Key {
        allow_key(u32::from('h'), 35, 0, true, 0).expect("unmodified 'h'")
    }

    fn all_zero(slots: &[Key; BUF_MAX_KEYS]) -> bool {
        slots.iter().all(|k| k.kind == 0 && k.ch == 0 && k.modifiers == 0)
    }

    #[test]
    fn allowlist_accepts_unmodified_chars_and_gates_space_enter_digits_and_mods() {
        // Unmodified KIND_CHAR accepted on all layouts.
        for layout in 0..=3 {
            let k = allow_key(u32::from('h'), 35, 0, true, layout).expect("letter");
            assert_eq!((k.kind, k.ch, k.modifiers), (keys::KIND_CHAR, u32::from('h'), 0));
            // NumLock (IBUS_MOD2_MASK) is ignored.
            let kn = allow_key(u32::from('h'), 35, IBUS_MOD2_MASK, true, layout).expect("NumLock ignored");
            assert_eq!((kn.kind, kn.ch, kn.modifiers), (keys::KIND_CHAR, u32::from('h'), 0));
        }

        // KIND_SPACE and KIND_ENTER rejected on empty buffer, accepted when non-empty.
        assert!(allow_key(0x0020, 57, 0, true, 0).is_none());
        assert!(allow_key(0xff0d, 28, 0, true, 0).is_none());
        assert!(allow_key(0xff8d, 96, 0, true, 0).is_none());
        let sp = allow_key(0x0020, 57, 0, false, 0).expect("space when non-empty");
        assert_eq!((sp.kind, sp.ch, sp.modifiers), (KIND_SPACE, 0, 0));
        let ret = allow_key(0xff0d, 28, 0, false, 0).expect("Return when non-empty");
        assert_eq!((ret.kind, ret.ch, ret.modifiers), (keys::KIND_ENTER, 0, 0));
        let kp_ret = allow_key(0xff8d, 96, 0, false, 0).expect("KP_Enter when non-empty");
        assert_eq!((kp_ret.kind, kp_ret.ch, kp_ret.modifiers), (keys::KIND_ENTER, 0, 0));

        // ASCII '0'..='9' on empty buffer: allowed for Layout 0/1 (Zhuyin), rejected for Layout 2/3 (Shuangpin/Pinyin) (SEC-03).
        let digits = [
            ('1', 2), ('2', 3), ('3', 4), ('4', 5), ('5', 6),
            ('6', 7), ('7', 8), ('8', 9), ('9', 10), ('0', 11),
        ];
        for (ch, code) in digits {
            for layout in [0u8, 1] {
                let k = allow_key(u32::from(ch), code, 0, true, layout).expect("zhuyin digit on empty");
                assert_eq!((k.kind, k.ch), (keys::KIND_CHAR, u32::from(ch)));
            }
            for layout in [2u8, 3] {
                assert!(allow_key(u32::from(ch), code, 0, true, layout).is_none(), "layout {layout} digit {ch} on empty");
                let k = allow_key(u32::from(ch), code, 0, false, layout).expect("digit when non-empty");
                assert_eq!((k.kind, k.ch), (keys::KIND_CHAR, u32::from(ch)));
            }
        }

        // Layout 3 (Hanyu Pinyin): '-' (0x2D, keycode 12) and '=' (0x3D, keycode 13) pass through on empty buffer
        // (core's empty-composition Pinyin path does not handle them), but remain allowed mid-composition and in Zhuyin.
        for (sym, code) in [(u32::from('-'), 12), (u32::from('='), 13)] {
            assert!(allow_key(sym, code, 0, true, 3).is_none(), "layout 3 empty must pass through {sym:#x}");
            assert!(allow_key(sym, code, 0, false, 3).is_some(), "layout 3 non-empty must allow {sym:#x}");
            assert!(allow_key(sym, code, 0, true, 0).is_some(), "layout 0 empty must allow {sym:#x}");
            assert!(allow_key(sym, code, 0, true, 1).is_some(), "layout 1 empty must allow {sym:#x}");
        }

        // Disallowed modifiers and mouse buttons rejected (SEC-03).
        for bad_mod in [
            keys::IBUS_SHIFT_MASK,
            keys::IBUS_LOCK_MASK,
            keys::IBUS_CONTROL_MASK,
            keys::IBUS_MOD1_MASK,
            IBUS_MOD3_MASK,
            keys::IBUS_MOD4_MASK,
            keys::IBUS_MOD5_MASK,
            keys::IBUS_SUPER_MASK,
            keys::IBUS_HYPER_MASK,
            keys::IBUS_META_MASK,
            keys::IBUS_RELEASE_MASK,
            1 << 8,
            1 << 9,
            1 << 10,
            1 << 11,
            1 << 12,
        ] {
            assert!(allow_key(u32::from('h'), 35, bad_mod, true, 0).is_none(), "mod {bad_mod:#x}");
            assert!(allow_key(0x0020, 57, bad_mod, false, 0).is_none(), "space mod {bad_mod:#x}");
        }

        // Non-composing special keys and keypad rejected even when non-empty.
        for (sym, code) in [
            (0xff1b, 1),   // Escape
            (0xff08, 14),  // BackSpace
            (0xffff, 111), // Delete
            (0xff51, 105), // Left
            (0xff54, 108), // Down
            (0xff09, 15),  // Tab
            (0xff56, 109), // Page_Down
            (0xffb1, 79),  // KP_1
            (0xffbe, 59),  // F1
        ] {
            assert!(allow_key(sym, code, 0, false, 0).is_none(), "sym {sym:#x}");
        }
    }

    #[test]
    fn bounds_overflow_abandon_and_drop_pending_state_transitions() {
        let t0 = Instant::now();
        let mut buf = NotReadyBuf::new();
        let k = key_h();

        for i in 0..BUF_MAX_KEYS {
            assert_eq!(buf.push(k, t0 + Duration::from_millis(i as u64)), PushOutcome::Buffered);
        }
        assert_eq!(buf.len(), BUF_MAX_KEYS);
        assert!(!buf.is_abandoned());

        // 33rd key triggers abandon(): wipes buffer and sets abandoned = true (SEC-09).
        assert_eq!(buf.push(k, t0 + Duration::from_millis(40)), PushOutcome::OverflowOrExpired);
        assert!(buf.is_empty());
        assert!(buf.is_abandoned());
        assert!(all_zero(buf.raw_slots()));

        // Subsequent drop_pending() (e.g. Backspace) does NOT clear abandoned.
        buf.drop_pending();
        assert!(buf.is_abandoned());

        // 34th key stays rejected until reset_ready() or lifecycle clear().
        assert_eq!(buf.push(k, t0 + Duration::from_millis(50)), PushOutcome::Abandoned);
        assert!(buf.is_empty());

        // reset_ready() clears abandoned and accepts fresh keys.
        buf.reset_ready();
        assert!(!buf.is_abandoned());
        assert_eq!(buf.push(k, t0 + Duration::from_millis(60)), PushOutcome::Buffered);
        assert_eq!(buf.len(), 1);

        // Lifecycle clear() also wipes and clears abandoned.
        buf.abandon();
        assert!(buf.is_abandoned());
        buf.clear();
        assert!(!buf.is_abandoned());
        assert!(buf.is_empty());
        assert!(all_zero(buf.raw_slots()));
    }

    #[test]
    fn ttl_boundary_on_push_and_take_for_replay() {
        let t0 = Instant::now();
        let k = key_h();

        // Valid at t = 5000 ms on push and take_for_replay.
        let mut buf = NotReadyBuf::new();
        assert_eq!(buf.push(k, t0), PushOutcome::Buffered);
        assert_eq!(buf.push(k, t0 + Duration::from_millis(5000)), PushOutcome::Buffered);
        let batch = buf.take_for_replay(t0 + Duration::from_millis(5000)).expect("valid at 5000 ms");
        assert_eq!(batch.as_slice().len(), 2);
        assert!(buf.is_empty());
        assert!(!buf.is_abandoned());
        assert!(all_zero(buf.raw_slots()));
        drop(batch);

        // Expired at t = 5001 ms on push -> abandon().
        let mut buf = NotReadyBuf::new();
        assert_eq!(buf.push(k, t0), PushOutcome::Buffered);
        assert_eq!(buf.push(k, t0 + Duration::from_millis(5001)), PushOutcome::OverflowOrExpired);
        assert!(buf.is_empty());
        assert!(buf.is_abandoned());
        assert!(all_zero(buf.raw_slots()));

        // Expired at t = 5001 ms on take_for_replay -> abandon() + None.
        let mut buf = NotReadyBuf::new();
        assert_eq!(buf.push(k, t0), PushOutcome::Buffered);
        assert!(buf.take_for_replay(t0 + Duration::from_millis(5001)).is_none());
        assert!(buf.is_empty());
        assert!(buf.is_abandoned());
        assert!(all_zero(buf.raw_slots()));
    }

    #[test]
    fn custom_ttl_boundary_on_push_and_take_for_replay() {
        let t0 = Instant::now();
        let k = key_h();
        let ttl = Duration::from_secs(15);

        // Valid past prod BUF_TTL (5 s) up to custom 15 s boundary.
        let mut buf = NotReadyBuf::with_ttl(ttl);
        assert_eq!(buf.push(k, t0), PushOutcome::Buffered);
        assert_eq!(buf.push(k, t0 + Duration::from_millis(15_000)), PushOutcome::Buffered);
        let batch = buf.take_for_replay(t0 + Duration::from_millis(15_000)).expect("valid at 15000 ms");
        assert_eq!(batch.as_slice().len(), 2);
        assert!(buf.is_empty());
        assert!(!buf.is_abandoned());
        drop(batch);

        // Expired at 15001 ms on push -> abandon().
        let mut buf = NotReadyBuf::with_ttl(ttl);
        assert_eq!(buf.push(k, t0), PushOutcome::Buffered);
        assert_eq!(buf.push(k, t0 + Duration::from_millis(15_001)), PushOutcome::OverflowOrExpired);
        assert!(buf.is_empty());
        assert!(buf.is_abandoned());
        assert!(all_zero(buf.raw_slots()));

        // Expired at 15001 ms on take_for_replay -> abandon() + None.
        let mut buf = NotReadyBuf::with_ttl(ttl);
        assert_eq!(buf.push(k, t0), PushOutcome::Buffered);
        assert!(buf.take_for_replay(t0 + Duration::from_millis(15_001)).is_none());
        assert!(buf.is_empty());
        assert!(buf.is_abandoned());
        assert!(all_zero(buf.raw_slots()));
    }

    #[test]
    fn memory_hygiene_zeroes_inline_slots_on_every_wipe_path() {
        let t0 = Instant::now();
        let k = key_h();

        // clear()
        let mut buf = NotReadyBuf::new();
        buf.push(k, t0);
        assert!(!all_zero(buf.raw_slots()));
        buf.clear();
        assert!(all_zero(buf.raw_slots()));

        // drop_pending()
        buf.push(k, t0);
        assert!(!all_zero(buf.raw_slots()));
        buf.drop_pending();
        assert!(all_zero(buf.raw_slots()));

        // abandon()
        buf.push(k, t0);
        assert!(!all_zero(buf.raw_slots()));
        buf.abandon();
        assert!(all_zero(buf.raw_slots()));

        // take_for_replay() wipes source buffer and ReplayBatch drops cleanly.
        buf.clear();
        buf.push(k, t0);
        let batch = buf.take_for_replay(t0).expect("batch");
        assert!(all_zero(buf.raw_slots()));
        assert_eq!(batch.as_slice().len(), 1);
        assert_eq!(batch.as_slice()[0].ch, u32::from('h'));
        drop(batch);
    }

    #[test]
    fn replay_registry_dedup_cap_unregister_and_already_ready_toctou() {
        let mut reg: ReplayRegistry<u32, String> = ReplayRegistry::new();

        // Register 1..=16, including duplicate path dedup.
        for i in 1..=MAX_PENDING_REPLAY {
            let p = format!("/org/freedesktop/IBus/Engine/{i}");
            assert_eq!(reg.register(i as u32, p.clone()), RegisterOutcome::Registered);
            // Duplicate path deduplicates without consuming a slot.
            assert_eq!(reg.register(999, p), RegisterOutcome::Registered);
        }

        // 17th distinct path hits Full.
        assert_eq!(
            reg.register(17, "/org/freedesktop/IBus/Engine/17".to_string()),
            RegisterOutcome::Full
        );

        // Unregister frees a slot so 17th can register.
        let p4 = "/org/freedesktop/IBus/Engine/4".to_string();
        reg.unregister(&p4);
        assert_eq!(
            reg.register(17, "/org/freedesktop/IBus/Engine/17".to_string()),
            RegisterOutcome::Registered
        );
        // 18th hits Full again.
        assert_eq!(
            reg.register(18, "/org/freedesktop/IBus/Engine/18".to_string()),
            RegisterOutcome::Full
        );

        // mark_ready_and_take drains all 16 in registration order (excluding unregistered /4).
        let drained = reg.mark_ready_and_take();
        assert_eq!(drained.len(), MAX_PENDING_REPLAY);
        assert!(!drained.iter().any(|(_, p)| p == &p4));
        assert_eq!(drained.last().map(|(_, p)| p.as_str()), Some("/org/freedesktop/IBus/Engine/17"));

        // Any subsequent register returns AlreadyReady (closes !engine::ready() TOCTOU).
        assert_eq!(
            reg.register(19, "/org/freedesktop/IBus/Engine/19".to_string()),
            RegisterOutcome::AlreadyReady
        );
        assert!(reg.mark_ready_and_take().is_empty());
    }
}
