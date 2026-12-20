//! One thread at a time inside an OpenGL device.
//!
//! wgpu's OpenGL backend reaches the driver through one lock, and a thread that waits too long for
//! it panics: 6 seconds on Linux, 1 on Windows. A compile or a wait for the GPU on one thread holds
//! it that long, while another thread of Jess's (a frame, a load) asks for it. From before the first
//! instance that reaches OpenGL is made, every call into wgpu, and every object freed, waits its turn
//! here first, where waiting has no limit, so the lock is never waited for at all. A thread inside may
//! enter again.
//!
//! The gate is one for the process. An instance made for other backends alone never keeps it; once
//! one that reaches OpenGL does, as `WGPU_BACKEND=vulkan,gl` asks for, devices on every backend take
//! turns, and a compile on one thread holds up a frame on another.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex, PoisonError};
use std::thread::{self, ThreadId};

/// Whether an instance that reaches OpenGL was made, or is about to be: the gate is kept from then on.
static KEPT: AtomicBool = AtomicBool::new(false);

/// The thread inside, and how many times it entered.
static INSIDE: Mutex<Option<(ThreadId, usize)>> = Mutex::new(None);

/// Told when the gate is free.
static FREE: Condvar = Condvar::new();

/// Keeps the gate from now on.
pub fn keep() {
    KEPT.store(true, Ordering::Release);
}

/// Whether the gate is kept.
#[cfg(test)]
pub fn kept() -> bool {
    KEPT.load(Ordering::Acquire)
}

/// Waits for this thread's turn, if the gate is kept, until what is returned goes.
pub fn enter() -> Option<Entered> {
    if !KEPT.load(Ordering::Acquire) {
        return None;
    }
    let me = thread::current().id();
    let mut inside = INSIDE.lock().unwrap_or_else(PoisonError::into_inner);
    loop {
        match &mut *inside {
            None => {
                *inside = Some((me, 1));
                return Some(Entered);
            }
            Some((thread, depth)) if *thread == me => {
                *depth += 1;
                return Some(Entered);
            }
            Some(_) => inside = FREE.wait(inside).unwrap_or_else(PoisonError::into_inner),
        }
    }
}

/// A turn inside the gate.
pub struct Entered;

impl Drop for Entered {
    fn drop(&mut self) {
        let mut inside = INSIDE.lock().unwrap_or_else(PoisonError::into_inner);
        match &mut *inside {
            Some((_, depth)) if *depth > 1 => *depth -= 1,
            _ => {
                *inside = None;
                drop(inside);
                FREE.notify_one();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;

    use super::*;

    #[test]
    fn one_thread_is_inside_at_a_time_and_may_enter_again() {
        const NAME: &str = "one_thread_is_inside_at_a_time_and_may_enter_again";
        if !super::super::tests::alone(module_path!(), NAME, &[]) {
            return;
        }
        keep();
        let most = Arc::new(AtomicUsize::new(0));
        let now = Arc::new(AtomicUsize::new(0));
        let threads: Vec<_> = (0..4)
            .map(|_| {
                let (most, now) = (Arc::clone(&most), Arc::clone(&now));
                thread::spawn(move || {
                    for _ in 0..200 {
                        let _outer = enter();
                        let _inner = enter();
                        let inside = now.fetch_add(1, Ordering::SeqCst) + 1;
                        most.fetch_max(inside, Ordering::SeqCst);
                        thread::yield_now();
                        now.fetch_sub(1, Ordering::SeqCst);
                    }
                })
            })
            .collect();
        for thread in threads {
            thread.join().unwrap();
        }
        assert_eq!(most.load(Ordering::SeqCst), 1);
    }
}
