//! Changes deferred to a commit: what one frame of a script changes about what a device draws,
//! applied together, so whatever draws on another thread never sees half of it.
//!
//! [`Gpu::defer`] queues a change, and [`Gpu::write_buffer_later`] and
//! [`Gpu::write_texture_later`] queue writes; [`Gpu::commit`] applies every queued change, in
//! order, under the device's frame lock, which whoever records a frame on another thread holds
//! while it records, and uploads the writes together (see [`upload`](super::upload)). The queue is
//! bounded: a frame that changes more than [`CHANGES`] things, or carries more than [`BYTES`] bytes
//! of data, is refused the change that doesn't fit, and [`Gpu::room`] says how much fits.

use std::sync::atomic::Ordering;
use std::sync::{Arc, MutexGuard, PoisonError};

use super::buffer::Buffer;
use super::texture::Texture;
use super::upload::Upload;
use super::{Gpu, GpuError};

/// The most changes a device holds between commits.
pub const CHANGES: usize = 65_536;

/// The most bytes of data the changes a device holds between commits carry.
pub const BYTES: usize = 256 << 20;

/// A change, applied at the next commit. It changes what Jess holds, never writes through the
/// device's queue: a write is deferred as one, so that a commit uploads it with the rest.
pub type Change = Box<dyn FnOnce(&Gpu) -> Result<(), GpuError> + Send>;

/// Something deferred to the next commit.
pub enum Deferred {
    /// Bytes for a buffer, from an offset, checked when they were deferred.
    Buffer {
        buffer: Arc<Buffer>,
        offset: u64,
        bytes: Vec<u8>,
    },
    /// A level of a texture's layer, checked when it was deferred.
    Texture {
        texture: Arc<Texture>,
        level: u32,
        layer: u32,
        bytes: Vec<u8>,
    },
    /// Anything else.
    Change(Change),
}

/// The changes waiting for the next commit, and the bytes they carry.
#[derive(Default)]
pub struct Pending {
    changes: Vec<Deferred>,
    bytes: usize,
}

impl std::fmt::Debug for Pending {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Pending")
            .field("changes", &self.changes.len())
            .field("bytes", &self.bytes)
            .finish()
    }
}

/// How much more the changes before the next commit can hold.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Room {
    /// Changes.
    pub changes: usize,
    /// Bytes of the data they carry.
    pub bytes: usize,
}

impl Gpu {
    /// Defers `change`, carrying `bytes` bytes of data, to the next [`Gpu::commit`].
    ///
    /// # Errors
    ///
    /// No room for it: the queue holds [`CHANGES`] changes, or the data would pass [`BYTES`].
    pub fn defer(
        &self,
        bytes: usize,
        change: impl FnOnce(&Gpu) -> Result<(), GpuError> + Send + 'static,
    ) -> Result<(), GpuError> {
        self.deferred(bytes, Deferred::Change(Box::new(change)))
    }

    /// Defers `deferred`, carrying `bytes` bytes of data, as [`Gpu::defer`] does.
    pub(super) fn deferred(&self, bytes: usize, deferred: Deferred) -> Result<(), GpuError> {
        let mut pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
        if pending.changes.len() == CHANGES || pending.bytes.saturating_add(bytes) > BYTES {
            return Err(GpuError::Invalid(format!(
                "no room for another change before the next commit: {} changes carrying {} bytes wait, and a frame \
                 holds {CHANGES} changes and {BYTES} bytes",
                pending.changes.len(),
                pending.bytes
            )));
        }
        pending.changes.push(deferred);
        pending.bytes += bytes;
        drop(pending);
        Ok(())
    }

    /// How much more fits before the next commit.
    #[must_use]
    pub fn room(&self) -> Room {
        let pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
        Room {
            changes: CHANGES - pending.changes.len(),
            bytes: BYTES.saturating_sub(pending.bytes),
        }
    }

    /// Applies every deferred change, in the order they were deferred, while nothing records a
    /// frame; whether there were any.
    ///
    /// A commit is whole in what a frame sees, not a transaction: a change that fails is reported,
    /// not undone, the changes after it still apply, and none before it is rolled back, so a
    /// frame drawn after it sees every other change in full. The writes are uploaded together,
    /// and one the GPU refuses loses them all.
    ///
    /// # Errors
    ///
    /// The first change that failed; the rest were applied.
    pub fn commit(&self) -> Result<bool, GpuError> {
        let _frame = self.frame();
        let changes = std::mem::take(&mut *self.pending.lock().unwrap_or_else(PoisonError::into_inner));
        if changes.changes.is_empty() {
            return Ok(false);
        }
        let mut failed = None;
        let mut upload = Upload::default();
        for change in changes.changes {
            let applied = match change {
                Deferred::Buffer { buffer, offset, bytes } => upload.buffer(self, buffer, offset, &bytes),
                Deferred::Texture {
                    texture,
                    level,
                    layer,
                    bytes,
                } => upload.texture(self, texture, level, layer, &bytes),
                Deferred::Change(change) => change(self),
            };
            if let Err(problem) = applied {
                failed.get_or_insert(problem);
            }
        }
        if let Err(problem) = upload.finish(self) {
            failed.get_or_insert(problem);
        }
        self.commits.fetch_add(1, Ordering::Release);
        failed.map_or(Ok(true), Err)
    }

    /// How many commits have applied anything: whoever draws what they change draws again when
    /// it moves.
    #[must_use]
    pub fn commits(&self) -> u64 {
        self.commits.load(Ordering::Acquire)
    }

    /// The frame lock: held by a commit, and by whoever records a frame on another thread.
    pub(crate) fn frame(&self) -> MutexGuard<'_, ()> {
        self.frame.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
