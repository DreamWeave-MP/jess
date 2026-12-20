//! One test at a time on a GPU device, on Windows.
//!
//! A Windows machine with no GPU draws on WARP, Microsoft's software Direct3D driver, and WARP
//! sometimes crashes the whole process while several threads use devices of their own. A test takes
//! the turn as it opens its first device and keeps it until its thread ends. Tests that open no
//! device never wait.
//!
//! A test that has a device must not wait for another thread to open one: that thread would wait
//! for the test.

use std::cell::RefCell;
use std::sync::{Mutex, MutexGuard, PoisonError};

static TURN: Mutex<()> = Mutex::new(());

thread_local! {
    static HELD: RefCell<Option<MutexGuard<'static, ()>>> = const { RefCell::new(None) };
}

/// Waits for the turn, unless this thread has it, and keeps it until the thread ends.
pub fn take() {
    HELD.with_borrow_mut(|held| {
        if held.is_none() {
            *held = Some(TURN.lock().unwrap_or_else(PoisonError::into_inner));
        }
    });
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::thread;

    use super::*;

    #[test]
    fn a_thread_keeps_the_turn_until_it_ends() {
        let now = AtomicUsize::new(0);
        let most = AtomicUsize::new(0);
        thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    take();
                    most.fetch_max(now.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
                    for _ in 0..200 {
                        take();
                        thread::yield_now();
                    }
                    now.fetch_sub(1, Ordering::SeqCst);
                });
            }
        });
        assert_eq!(most.load(Ordering::SeqCst), 1);
    }
}
