//! What wgpu does and frees, without ending the process if it panics.

use std::any::Any;
use std::fmt;
use std::mem::ManuallyDrop;
use std::ops::{Deref, DerefMut};
use std::panic::{self, AssertUnwindSafe};

/// Runs `work`, and gives what a panic in it said. Every call into wgpu that could panic goes through
/// here, whichever thread it is on.
///
/// What the panic carried is leaked: it is small, and freeing it could panic again.
///
/// # Errors
///
/// What the panic said.
pub fn contain<T>(work: impl FnOnce() -> T) -> Result<T, String> {
    panic::catch_unwind(AssertUnwindSafe(work)).map_err(|payload| {
        let told = said(&*payload).to_owned();
        std::mem::forget(payload);
        told
    })
}

/// What a panic said.
fn said(payload: &(dyn Any + Send)) -> &str {
    payload
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| payload.downcast_ref::<&str>().copied())
        .unwrap_or("it gave no reason")
}

/// Something of wgpu's. A panic while it is freed goes no further: a script's objects are freed by
/// Luau's collector, which a panic would end the process from. What it had left to free is leaked.
/// It is freed inside the [gate](super::gate), as every call into wgpu is.
pub struct Contained<T>(ManuallyDrop<T>);

impl<T> Contained<T> {
    pub fn new(value: T) -> Contained<T> {
        Contained(ManuallyDrop::new(value))
    }

    /// What it holds, which whoever takes it now frees.
    pub fn into_inner(self) -> T {
        let mut this = ManuallyDrop::new(self);
        // SAFETY: `this` is never dropped, so the value is taken once and nothing reads it after.
        unsafe { ManuallyDrop::take(&mut this.0) }
    }
}

impl<T> Deref for Contained<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T> DerefMut for Contained<T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.0
    }
}

impl<T: fmt::Debug> fmt::Debug for Contained<T> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        (**self).fmt(formatter)
    }
}

impl<T> Drop for Contained<T> {
    fn drop(&mut self) {
        let _entered = super::gate::enter();
        // What it said has nobody to hear it.
        drop(contain(|| {
            // SAFETY: this is the only place that drops it, and nothing reads it after.
            unsafe { ManuallyDrop::drop(&mut self.0) };
        }));
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    static FREED: AtomicUsize = AtomicUsize::new(0);

    struct Fragile(bool);

    impl Drop for Fragile {
        fn drop(&mut self) {
            FREED.fetch_add(1, Ordering::Relaxed);
            assert!(!self.0, "freeing this fails");
        }
    }

    #[test]
    fn freeing_is_done_once_and_a_panic_in_it_goes_no_further() {
        drop(Contained::new(Fragile(false)));
        drop(Contained::new(Fragile(true)));
        assert_eq!(FREED.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn a_panic_says_what_it_said_and_is_never_freed() {
        struct Carried;

        impl Drop for Carried {
            fn drop(&mut self) {
                panic!("freeing what the panic carried");
            }
        }

        assert_eq!(contain(|| 1), Ok(1));
        assert_eq!(contain(|| panic!("in words")), Err::<(), _>("in words".to_owned()));
        assert_eq!(
            contain(|| panic!("in {}", "a string")),
            Err::<(), _>("in a string".to_owned())
        );
        assert_eq!(
            contain(|| panic::panic_any(Carried)),
            Err::<(), _>("it gave no reason".to_owned())
        );
    }
}
