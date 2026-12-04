//! What wgpu made, freed without ending the process if freeing it panics.

use std::fmt;
use std::mem::ManuallyDrop;
use std::ops::{Deref, DerefMut};
use std::panic::{self, AssertUnwindSafe};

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
        let freed = panic::catch_unwind(AssertUnwindSafe(|| {
            // SAFETY: this is the only place that drops it, and nothing reads it after.
            unsafe { ManuallyDrop::drop(&mut self.0) };
        }));
        if let Err(payload) = freed {
            // Freeing what the panic carried could panic again.
            std::mem::forget(payload);
        }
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
}
