//! The doorbell of a connection (docs/spec/windows-tip.md §5.4): when a background job is done, the host posts one empty message to the hidden window of
//! the thread that holds the connection, so its text service asks at once instead of at its next timer tick. A bell that is not heard costs nothing:
//! the timer still asks.
//!
//! This part has no Windows code: which thread belongs to a connection, and the walk over the windows (`ring`) on a `Desk` that the tests fake.
//! A panic on a job's thread ends the host, so nothing here panics on anything a client or another program does.

use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

/// The most windows one walk looks at, those of other programs included: anyone can make windows of the same class name.
pub const MAX_LOOK: u32 = 256;

/// The process and the thread a connection belongs to. The process is the system's answer about the pipe; the thread is the client's own word
/// (`Hello.tid`), so it only narrows the choice within that process.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Target {
    pub pid: u32,
    pub tid: u32,
}

/// The last lock of the process: held for one look-up or one change, and nothing else is called meanwhile.
static OPEN: Mutex<BTreeMap<u64, Target>> = Mutex::new(BTreeMap::new());

fn table() -> MutexGuard<'static, BTreeMap<u64, Target>> {
    OPEN.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Takes its connection out of the table when dropped: on every way out of `serve`, a panic included.
pub struct Open(u64);

impl Drop for Open {
    fn drop(&mut self) {
        table().remove(&self.0);
    }
}

/// Notes whose connection `conn` is. `None` without a process or a thread: such a connection has the timer only.
pub fn open(conn: u64, pid: Option<u32>, tid: u32) -> Option<Open> {
    let pid = pid.filter(|&p| p != 0)?;
    if tid == 0 {
        return None;
    }
    table().insert(conn, Target { pid, tid });
    Some(Open(conn))
}

/// Whose connection `conn` is, while it is open.
pub fn target_of(conn: u64) -> Option<Target> {
    table().get(&conn).copied()
}

/// One step of the walk.
pub enum Next<W> {
    Win(W),
    End,
    /// The window the step started from is gone, so the system cannot say what follows it.
    Stale,
}

/// The message-only windows of the doorbell's class, one after the other.
pub trait Desk {
    type Win: Copy + PartialEq;
    fn next(&mut self, after: Option<Self::Win>) -> Next<Self::Win>;
    /// The process and thread of a window; zeros when it is gone.
    fn owner(&mut self, w: Self::Win) -> Target;
    /// Posts the empty message and does not wait. 0, or the system's error (never 0 for a failure).
    fn post(&mut self, w: Self::Win) -> u32;
    /// Whether the walk has taken its time (2 ms): the job's thread has other work.
    fn late(&mut self) -> bool;
}

/// What a walk came to (event 89).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Rang {
    pub found: u32,
    pub posted: u32,
    pub looked: u32,
    /// The last error of a post.
    pub err: u32,
}

/// Posts to every window of `target`, to none twice and to no other. A window that goes away in the middle of the walk ends the system's list early; the
/// walk then starts again, once.
pub fn ring<D: Desk>(desk: &mut D, target: Target) -> Rang {
    let mut rang = Rang::default();
    let (mut after, mut again, mut sent) = (None, false, Vec::new());
    while rang.looked < MAX_LOOK && !desk.late() {
        match desk.next(after) {
            Next::Win(w) => {
                rang.looked += 1;
                if desk.owner(w) == target && !sent.contains(&w) {
                    rang.found += 1;
                    match desk.post(w) {
                        0 => rang.posted += 1,
                        e => rang.err = e,
                    }
                    sent.push(w);
                }
                after = Some(w);
            }
            Next::Stale if !again && after.is_some() => (again, after) = (true, None),
            Next::Stale | Next::End => break,
        }
    }
    rang
}

#[cfg(windows)]
pub use win::{on_job_done, prepare};

#[cfg(windows)]
mod win {
    use super::{ring, target_of, Desk, Next, Target};
    use std::sync::OnceLock;
    use std::time::{Duration, Instant};

    use shanjie_win_proto::ids::IDS;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{SetLastError, ERROR_INVALID_WINDOW_HANDLE, ERROR_SUCCESS, HWND, LPARAM, WIN32_ERROR, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{FindWindowExW, GetWindowThreadProcessId, PostMessageW, RegisterWindowMessageW, HWND_MESSAGE};

    use crate::engine::{JobKind, Owner};
    use crate::{guard, timing};

    /// The longest a walk may take: the job's thread has the next job to do.
    const WALK: Duration = Duration::from_millis(2);

    /// The registered message and the class name (UTF-16, with its zero). Not set: the message could not be registered, and nothing is rung.
    static NAMES: OnceLock<(u32, Vec<u16>)> = OnceLock::new();

    pub fn prepare() {
        let name: Vec<u16> = IDS.doorbell.encode_utf16().chain([0]).collect();
        // SAFETY: `name` ends with a zero.
        let message = unsafe { RegisterWindowMessageW(PCWSTR(name.as_ptr())) };
        if message != 0 {
            let _ = NAMES.set((message, name));
        }
    }

    /// The windows of the system. Only these three calls are allowed here: nothing that waits for the window's thread (`SendMessage`) and nothing that reads
    /// a title, which is also why the title is never given to `FindWindowExW`.
    pub(super) struct Windows {
        pub message: u32,
        pub class: &'static [u16],
        pub until: Instant,
    }

    impl Desk for Windows {
        type Win = HWND;
        fn next(&mut self, after: Option<HWND>) -> Next<HWND> {
            // SAFETY: `class` ends with a zero; a stale `after` is an error of its own.
            let found = unsafe {
                SetLastError(ERROR_SUCCESS);
                FindWindowExW(Some(HWND_MESSAGE), after, PCWSTR(self.class.as_ptr()), PCWSTR::null())
            };
            match found {
                Ok(w) => Next::Win(w),
                Err(e) if e.code() == ERROR_INVALID_WINDOW_HANDLE.to_hresult() => Next::Stale,
                Err(_) => Next::End,
            }
        }
        fn owner(&mut self, w: HWND) -> Target {
            let mut pid = 0;
            // SAFETY: a valid out pointer; a window that is gone gives zeros.
            let tid = unsafe { GetWindowThreadProcessId(w, Some(&mut pid)) };
            Target { pid, tid }
        }
        fn post(&mut self, w: HWND) -> u32 {
            // SAFETY: a message without a pointer.
            match unsafe { PostMessageW(Some(w), self.message, WPARAM(0), LPARAM(0)) } {
                Ok(()) => 0,
                Err(e) => WIN32_ERROR::from_error(&e).map_or(u32::MAX, |c| if c.0 == 0 { u32::MAX } else { c.0 }),
            }
        }
        fn late(&mut self) -> bool {
            Instant::now() >= self.until
        }
    }

    /// The finished-job sink (`engine::set_job_done_sink`), on the job's thread with no lock held. It is no input and no activity, and takes no lock of the
    /// engine. Both jobs' threads may be here at once.
    pub fn on_job_done(kind: JobKind, owner: Owner) {
        let done = timing::now_us();
        // A panic would end the host.
        guard::run((), || {
            let rung = target_of(owner.conn).zip(NAMES.get()).map(|(target, (message, class))| {
                let t0 = timing::now_us();
                let rang = ring(&mut Windows { message: *message, class, until: Instant::now() + WALK }, target);
                (rang, t0, timing::now_us())
            });
            // Written after the ring: a file is slow.
            timing::record(if kind == JobKind::Pred { timing::EV_PRED_DONE } else { timing::EV_RERANK_DONE }, done, done);
            if let Some((rang, t0, t1)) = rung {
                timing::record(timing::EV_BELL_LOOK, t0, t1);
                timing::record(timing::EV_BELL_POSTED, u64::from(rang.found) | u64::from(rang.posted) << 16 | u64::from(rang.looked) << 32, u64::from(rang.err));
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ME: Target = Target { pid: 40, tid: 7 };

    /// A fake desk: the windows in the system's order, and what happens to them during the walk.
    #[derive(Default)]
    struct Fake {
        windows: Vec<(u32, Target)>,
        posts: Vec<u32>,
        /// Before step n (from 0), these windows go away.
        gone_at: Vec<(usize, u32)>,
        /// The walk's time is over before this step.
        late_at: Option<usize>,
        steps: usize,
        post_error: u32,
    }

    impl Desk for Fake {
        type Win = u32;
        fn next(&mut self, after: Option<u32>) -> Next<u32> {
            let step = self.steps;
            self.steps += 1;
            let gone: Vec<u32> = self.gone_at.iter().filter(|g| g.0 == step).map(|g| g.1).collect();
            self.windows.retain(|w| !gone.contains(&w.0));
            let at = match after {
                None => 0,
                Some(a) => match self.windows.iter().position(|w| w.0 == a) {
                    Some(i) => i + 1,
                    None => return Next::Stale,
                },
            };
            self.windows.get(at).map_or(Next::End, |w| Next::Win(w.0))
        }
        fn owner(&mut self, w: u32) -> Target {
            self.windows.iter().find(|x| x.0 == w).map_or(Target { pid: 0, tid: 0 }, |x| x.1)
        }
        fn post(&mut self, w: u32) -> u32 {
            self.posts.push(w);
            self.post_error
        }
        fn late(&mut self) -> bool {
            self.late_at.is_some_and(|n| self.steps >= n)
        }
    }

    fn desk(windows: &[(u32, u32, u32)]) -> Fake {
        Fake { windows: windows.iter().map(|&(w, pid, tid)| (w, Target { pid, tid })).collect(), ..Fake::default() }
    }

    #[test]
    fn a_ring_goes_only_to_the_thread_of_the_connection() {
        // Another program, another thread of the same process, a thread of the same number in another process.
        let mut d = desk(&[(1, 41, 9), (2, 40, 8), (3, 40, 7), (4, 41, 7), (5, 40, 7)]);
        assert_eq!(ring(&mut d, ME), Rang { found: 2, posted: 2, looked: 5, err: 0 });
        assert_eq!(d.posts, [3, 5]);
        let mut d = desk(&[(1, 41, 9)]);
        assert_eq!(ring(&mut d, ME), Rang { looked: 1, ..Rang::default() });
        assert!(d.posts.is_empty());
    }

    #[test]
    fn a_window_gone_between_two_steps_restarts_the_walk_once_and_posts_to_none_twice() {
        // Window 2 goes away after the walk stood on it: from the start again, 1 is not rung twice, 3 is still reached.
        let mut d = desk(&[(1, 40, 7), (2, 41, 9), (3, 40, 7)]);
        d.gone_at = vec![(2, 2)];
        assert_eq!(ring(&mut d, ME), Rang { found: 2, posted: 2, looked: 4, err: 0 });
        assert_eq!(d.posts, [1, 3]);
        // A second window goes away: the walk ends there.
        let mut d = desk(&[(1, 40, 7), (2, 41, 9), (3, 41, 9), (4, 40, 7)]);
        d.gone_at = vec![(2, 2), (5, 3)];
        assert_eq!(ring(&mut d, ME), Rang { found: 1, posted: 1, looked: 4, err: 0 });
        assert_eq!(d.posts, [1]);
    }

    #[test]
    fn at_most_256_windows_are_looked_at() {
        let mut many: Vec<(u32, u32, u32)> = (0..300).map(|w| (w, 41, 9)).collect();
        many[255] = (255, 40, 7);
        many[256] = (256, 40, 7);
        let mut d = desk(&many);
        assert_eq!(ring(&mut d, ME), Rang { found: 1, posted: 1, looked: 256, err: 0 });
        assert_eq!(d.posts, [255]);
        // What was looked at before the walk started again counts too.
        let mut d = desk(&many);
        d.gone_at = vec![(200, 199)];
        assert_eq!(ring(&mut d, ME).looked, 256);
        assert!(d.posts.is_empty());
    }

    #[test]
    fn a_walk_that_takes_too_long_stops() {
        let mut d = desk(&[(1, 40, 7), (2, 41, 9), (3, 40, 7)]);
        d.late_at = Some(2);
        assert_eq!(ring(&mut d, ME), Rang { found: 1, posted: 1, looked: 2, err: 0 });
        assert_eq!(d.posts, [1]);
    }

    #[test]
    fn a_post_that_fails_is_counted_as_found_and_its_error_kept() {
        let mut d = desk(&[(1, 40, 7)]);
        d.post_error = 5;
        assert_eq!(ring(&mut d, ME), Rang { found: 1, posted: 0, looked: 1, err: 5 });
    }

    #[cfg(windows)]
    mod real {
        use super::super::win::Windows;
        use super::*;
        use std::sync::mpsc;
        use std::time::{Duration, Instant};
        use windows::core::{w, PCWSTR};
        use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
        use windows::Win32::System::Threading::{GetCurrentProcessId, GetCurrentThreadId};
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DestroyWindow, PeekMessageW, RegisterClassW, HWND_MESSAGE, MSG, PM_REMOVE, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WNDCLASSW,
        };

        /// Not the doorbell's own class: a text service on this machine must not get in the way.
        const CLASS: PCWSTR = w!("ShanjieHostBellTest");
        const MESSAGE: u32 = WM_APP + 7;

        unsafe extern "system" fn plain(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
            // SAFETY: the parameters of this call.
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }

        fn window(title: PCWSTR) -> HWND {
            let class = WNDCLASSW { lpfnWndProc: Some(plain), lpszClassName: CLASS, ..Default::default() };
            // SAFETY: a class of this process; registering it again fails and changes nothing.
            unsafe {
                RegisterClassW(&class);
                CreateWindowExW(WINDOW_EX_STYLE(0), CLASS, title, WINDOW_STYLE(0), 0, 0, 0, 0, Some(HWND_MESSAGE), None, None, None).unwrap()
            }
        }

        fn desk() -> Windows {
            // SAFETY: a literal that ends with a zero.
            let class = unsafe { std::slice::from_raw_parts(CLASS.0, CLASS.len() + 1) };
            Windows { message: MESSAGE, class, until: Instant::now() + Duration::from_secs(5) }
        }

        /// How many of the bell's messages came to `w` within `ms`; each must be empty.
        fn heard(w: HWND, ms: u64) -> u32 {
            let until = Instant::now() + Duration::from_millis(ms);
            let mut n = 0;
            while n == 0 && Instant::now() < until {
                let mut msg = MSG::default();
                // SAFETY: a window of this thread.
                while unsafe { PeekMessageW(&mut msg, Some(w), MESSAGE, MESSAGE, PM_REMOVE) }.as_bool() {
                    assert!(msg.wParam.0 == 0 && msg.lParam.0 == 0);
                    n += 1;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            n
        }

        /// The one with a title is found like the other: the walk never asks for one.
        #[test]
        fn a_real_window_of_another_thread_gets_the_ring() {
            the_ring_reaches(PCWSTR::null());
        }

        #[test]
        fn the_title_is_never_asked_for() {
            the_ring_reaches(w!("a title"));
        }

        fn the_ring_reaches(title: PCWSTR) {
            let title = title.0 as usize;
            let (tell, told) = mpsc::channel();
            let there = std::thread::spawn(move || {
                let w = window(PCWSTR(title as *const u16));
                // SAFETY: plain query.
                tell.send(unsafe { GetCurrentThreadId() }).unwrap();
                let n = heard(w, 2_000);
                // SAFETY: a window of this thread.
                unsafe { DestroyWindow(w) }.unwrap();
                n
            });
            let tid = told.recv().unwrap();
            // SAFETY: plain query.
            let pid = unsafe { GetCurrentProcessId() };
            for other in [Target { pid: pid ^ 4, tid }, Target { pid, tid: tid ^ 4 }] {
                assert_eq!(ring(&mut desk(), other).found, 0, "another process, another thread");
            }
            let rang = ring(&mut desk(), Target { pid, tid });
            assert_eq!((rang.found, rang.posted, rang.err), (1, 1, 0));
            assert_eq!(there.join().unwrap(), 1);
        }

        /// What the walk takes for "start again".
        #[test]
        fn a_window_that_is_gone_gives_1400() {
            let w = window(PCWSTR::null());
            // SAFETY: a window of this thread.
            unsafe { DestroyWindow(w) }.unwrap();
            assert!(matches!(desk().next(Some(w)), Next::Stale));
            assert_eq!((desk().owner(w), desk().post(w)), (Target { pid: 0, tid: 0 }, 1400));
        }
    }

    // The table is the process's own: every test here has connection numbers of its own.
    #[test]
    fn a_connection_is_known_until_it_ends_also_by_a_panic() {
        let (a, b) = (u64::MAX - 1, u64::MAX - 2);
        let open_a = open(a, Some(40), 7);
        let open_b = open(b, Some(40), 8);
        assert_eq!((target_of(a), target_of(b)), (Some(ME), Some(Target { pid: 40, tid: 8 })));
        drop(open_a);
        assert_eq!((target_of(a), target_of(b).is_some()), (None, true));
        let ended = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _open = open_b;
            panic!("the connection's thread");
        }));
        assert!(ended.is_err());
        assert_eq!(target_of(b), None);
    }

    #[test]
    fn a_connection_without_a_pid_is_never_rung() {
        let conn = u64::MAX - 3;
        for (pid, tid) in [(None, 7), (Some(0), 7), (Some(40), 0)] {
            assert!(open(conn, pid, tid).is_none(), "{pid:?} {tid}");
            assert_eq!(target_of(conn), None);
        }
    }
}
