//! Folders for the tests that make many (engine_user_words*.rs, user_store*.rs): each goes with the thread of the test that asked for it, whether
//! that passed or not. It is only then that nothing uses them any more: many tests open an engine on a folder they have no name for.
use std::cell::RefCell;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

struct Made(RefCell<Vec<PathBuf>>);

impl Drop for Made {
    fn drop(&mut self) {
        for d in self.0.take() {
            let _ = fs::remove_dir_all(d); // a test may have removed it itself
        }
    }
}

thread_local!(static MADE: Made = const { Made(RefCell::new(Vec::new())) });

/// A new name in the temporary folder. Nothing is there yet.
pub fn scratch(name: &str) -> PathBuf {
    static N: AtomicUsize = AtomicUsize::new(0);
    let d = std::env::temp_dir().join(format!("shanjie-{name}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
    let _ = fs::remove_dir_all(&d); // of a process that had this number before and was killed
    MADE.with(|m| m.0.borrow_mut().push(d.clone()));
    d
}
