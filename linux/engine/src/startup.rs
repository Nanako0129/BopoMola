//! LINUX-MT-2 (docs/spec/linux.md §2; docs/spec/semantic-rerank.md §2.4): the order of the shell's engine setup, as a function of four steps
//! passed in, so the lib's tests cover both warm-up paths without a bus or models. Warm-up may free the engine and load a new one (when
//! its reset fails), so the rerank threads are set on the engine warm-up returns, read back from it, and that engine is handed on: setting
//! them right after loading would miss the reloaded engine and leave the shell on one thread without a sign.

/// How `prepare` ended.
#[derive(Debug, PartialEq, Eq)]
pub enum Prepared<E> {
    LoadFailed,
    WarmFailed,
    /// The engine to install (the one warm-up returned) and the rerank threads read back from it.
    Ready { engine: E, threads: u32 },
}

/// From this many CPUs (`std::thread::available_parallelism`) the shell asks for 4 rerank threads; below it, or when the count cannot be
/// read, it asks for nothing and the engine stays at its default, 1 (LINUX-MT-2 §1: the pool's 3 workers plus the rerank thread).
pub const MIN_CPUS_FOR_4: usize = 4;

/// Loads, warms up, sets 4 rerank threads on the warmed engine when `cpus` (0: unknown) is at least `MIN_CPUS_FOR_4`, and reads the value
/// back whether it was set or not. A failed set (the pool's threads could not start) leaves the engine at 1; the read-back shows it.
pub fn prepare<E: Copy>(
    cpus: usize,
    load: impl FnOnce() -> Option<E>,
    warm: impl FnOnce(E) -> Option<E>,
    set4: impl FnOnce(E),
    read_back: impl FnOnce(E) -> u32,
) -> Prepared<E> {
    let Some(e) = load() else { return Prepared::LoadFailed };
    let Some(e) = warm(e) else { return Prepared::WarmFailed };
    if cpus >= MIN_CPUS_FOR_4 {
        set4(e);
    }
    Prepared::Ready { engine: e, threads: read_back(e) }
}

#[cfg(test)]
mod tests {
    use super::{prepare, Prepared};
    use std::cell::RefCell;

    /// A fake engine is an id; `threads` holds each id's setting (default 1), `log` the steps in order.
    struct World {
        log: RefCell<Vec<String>>,
        threads: RefCell<Vec<u32>>,
    }

    impl World {
        fn new() -> World {
            World { log: RefCell::new(Vec::new()), threads: RefCell::new(vec![1; 4]) }
        }
        /// `reload`: warm-up frees engine 1 and returns a new engine 2 (the path of a failed reset).
        fn run(&self, cpus: usize, reload: bool) -> Prepared<usize> {
            prepare(
                cpus,
                || {
                    self.log.borrow_mut().push("load 1".into());
                    Some(1)
                },
                |e| {
                    let out = if reload { 2 } else { e };
                    self.log.borrow_mut().push(format!("warm {e} -> {out}"));
                    Some(out)
                },
                |e| {
                    self.log.borrow_mut().push(format!("set4 {e}"));
                    self.threads.borrow_mut()[e] = 4;
                },
                |e| {
                    self.log.borrow_mut().push(format!("read {e}"));
                    self.threads.borrow()[e]
                },
            )
        }
    }

    #[test]
    fn four_or_more_cpus_set_4_on_the_engine_warm_up_returned() {
        for (reload, installed) in [(false, 1usize), (true, 2)] {
            let w = World::new();
            assert_eq!(w.run(8, reload), Prepared::Ready { engine: installed, threads: 4 }, "reload {reload}");
            let warm = format!("warm 1 -> {installed}");
            let want = vec!["load 1".to_string(), warm, format!("set4 {installed}"), format!("read {installed}")];
            assert_eq!(*w.log.borrow(), want, "set after warm-up, on its engine, before it is handed on (reload {reload})");
            if reload {
                assert_eq!(w.threads.borrow()[1], 1, "the freed engine was not the one set");
            }
        }
    }

    #[test]
    fn fewer_cpus_or_an_unknown_count_set_nothing() {
        for cpus in [0, 1, 2, 3] {
            for reload in [false, true] {
                let w = World::new();
                let installed = if reload { 2 } else { 1 };
                assert_eq!(w.run(cpus, reload), Prepared::Ready { engine: installed, threads: 1 }, "cpus {cpus}");
                assert!(!w.log.borrow().iter().any(|s| s.starts_with("set4")), "cpus {cpus}: no set");
                assert_eq!(w.log.borrow().last().unwrap(), &format!("read {installed}"), "read back all the same");
            }
        }
    }

    #[test]
    fn a_set_that_fails_reads_back_1() {
        let r = prepare(8, || Some(1usize), Some, |_| {}, |_| 1);
        assert_eq!(r, Prepared::Ready { engine: 1, threads: 1 });
    }

    #[test]
    fn load_or_warm_failures_stop_before_any_setting() {
        let no_set = |_: usize| panic!("no set after a failure");
        let no_read = |_: usize| -> u32 { panic!("no read after a failure") };
        assert_eq!(prepare(8, || None, Some, no_set, no_read), Prepared::LoadFailed);
        assert_eq!(prepare(8, || Some(1usize), |_| None, no_set, no_read), Prepared::WarmFailed);
    }
}
