//! Reads: bytes the GPU copies back for the CPU, asked for now and taken when they are there, so
//! a frame never waits on the GPU to finish what it is drawing to learn what it drew.

use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;

use super::contained::Contained;
use super::plan::Live;
use super::{Buffer, Gpu, GpuError, Plan, Texture, guarded, polled};

/// What a mapping callback reports, once the GPU has copied the bytes and the buffer is mapped.
type Mapped = Arc<(Mutex<Option<Result<(), wgpu::BufferAsyncError>>>, Condvar)>;

/// How long a wait gives a callback that another thread's poll took to run. Only one that never
/// does takes it all.
const TAKEN: Duration = Duration::from_secs(30);

/// Bytes on their way back from the GPU: a buffer's range, or a level of a layer of a texture,
/// as the copy saw it when it was submitted.
///
/// [`PendingRead::poll`] says whether they are there without waiting; [`PendingRead::wait`] waits
/// for them. Either gives the same bytes every time once they are.
#[derive(Debug)]
pub struct PendingRead {
    device: Contained<wgpu::Device>,
    staging: Contained<wgpu::Buffer>,
    mapped: Mapped,
    /// A texture's rows: their bytes, and how far apart the copy laid them.
    rows: Option<(usize, usize)>,
    bytes: Option<Vec<u8>>,
    /// Why there will be no bytes, once that is known.
    failed: Option<GpuError>,
}

impl PendingRead {
    /// The bytes, if the GPU has copied them; `None` while it hasn't. Never waits.
    ///
    /// # Errors
    ///
    /// The device lost, or the copy failed.
    pub fn poll(&mut self) -> Result<Option<&[u8]>, GpuError> {
        if self.bytes.is_none() {
            self.failed.clone().map_or(Ok(()), Err)?;
            polled(&self.device, wgpu::PollType::Poll)?;
            self.take()?;
        }
        Ok(self.bytes.as_deref())
    }

    /// The bytes, waiting for the GPU to finish everything submitted so far if it hasn't.
    ///
    /// # Errors
    ///
    /// The device lost, or the copy failed.
    pub fn wait(&mut self) -> Result<&[u8], GpuError> {
        if self.bytes.is_none() {
            self.failed.clone().map_or(Ok(()), Err)?;
            polled(&self.device, wgpu::PollType::wait_indefinitely())?;
            // The GPU has finished, and the loading thread's poll may be what hears of it.
            let (mapped, reported) = &*self.mapped;
            drop(
                reported.wait_timeout_while(mapped.lock().unwrap_or_else(PoisonError::into_inner), TAKEN, |mapped| {
                    mapped.is_none()
                }),
            );
            self.take()?;
        }
        self.bytes
            .as_deref()
            .ok_or_else(|| GpuError::Backend("the GPU finished without mapping the read".to_owned()))
    }

    /// The bytes, as [`PendingRead::wait`] gives them, moved out rather than copied.
    ///
    /// # Errors
    ///
    /// As [`PendingRead::wait`].
    pub fn into_bytes(mut self) -> Result<Vec<u8>, GpuError> {
        self.wait()?;
        self.bytes
            .take()
            .ok_or_else(|| GpuError::Backend("the GPU finished without mapping the read".to_owned()))
    }

    /// Whether the bytes are here, as of the last poll or wait.
    #[must_use]
    pub fn is_ready(&self) -> bool {
        self.bytes.is_some()
    }

    /// The bytes out of the mapped staging buffer, if the mapping finished.
    fn take(&mut self) -> Result<(), GpuError> {
        let taken = self.copied();
        self.failed = taken.as_ref().err().cloned();
        taken
    }

    fn copied(&mut self) -> Result<(), GpuError> {
        let finished = self.mapped.0.lock().unwrap_or_else(PoisonError::into_inner).take();
        let Some(finished) = finished else {
            return Ok(());
        };
        finished.map_err(|error| GpuError::Backend(error.to_string()))?;
        let mapped = guarded(&self.device, || self.staging.slice(..).get_mapped_range())?
            .map_err(|error| GpuError::Backend(error.to_string()))?;
        // A row at a time, or all at once where rows aren't padded: copied byte by byte, a frame's
        // worth of pixels took longer to come back than to draw.
        let bytes = match self.rows {
            Some((row, padded)) if row != padded => {
                let mut bytes = Vec::with_capacity(mapped.len() / padded.max(1) * row);
                for line in mapped.chunks(padded) {
                    bytes.extend_from_slice(&line[..row.min(line.len())]);
                }
                bytes
            }
            Some(_) | None => mapped.to_vec(),
        };
        guarded(&self.device, || {
            drop(mapped);
            self.staging.unmap();
        })?;
        self.bytes = Some(bytes);
        Ok(())
    }
}

impl Gpu {
    /// Copies `size` bytes into a buffer the CPU can read with `copy`, submits it, and asks for it
    /// mapped; `rows` unpads a texture's.
    pub(crate) fn read_later(
        &self,
        size: u64,
        rows: Option<(usize, usize)>,
        copy: impl FnOnce(&mut wgpu::CommandEncoder, &wgpu::Buffer),
    ) -> Result<PendingRead, GpuError> {
        let staging = self.checked(|| {
            let staging = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("jess readback"),
                size,
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            });
            let mut encoder = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("jess readback"),
            });
            copy(&mut encoder, &staging);
            self.queue.submit([encoder.finish()]);
            staging
        })?;
        let mapped: Mapped = Arc::default();
        let reported = Arc::clone(&mapped);
        guarded(&self.device, || {
            staging.slice(..).map_async(wgpu::MapMode::Read, move |result| {
                *reported.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(result);
                reported.1.notify_all();
            });
        })?;
        Ok(PendingRead {
            device: Contained::new((*self.device).clone()),
            staging: Contained::new(staging),
            mapped,
            rows,
            bytes: None,
            failed: None,
        })
    }

    /// `length` bytes of `buffer` from `offset`, as [`Gpu::read_buffer`] reads them, without
    /// waiting for them.
    ///
    /// # Errors
    ///
    /// As [`Gpu::read_buffer`].
    pub fn read_buffer_later(&self, buffer: &Buffer, offset: u64, length: u64) -> Result<PendingRead, GpuError> {
        super::buffer::check_range(buffer, offset, length)?;
        // A mapping of no bytes is no mapping: copy a word nobody reads instead.
        let size = length.max(super::buffer::COPY_ALIGNMENT);
        let mut read = self.read_later(size, None, |encoder, staging| {
            if length > 0 {
                encoder.copy_buffer_to_buffer(&buffer.raw, offset, staging, 0, length);
            }
        })?;
        if length == 0 {
            read.rows = Some((0, usize::try_from(size).unwrap_or(usize::MAX)));
        }
        Ok(read)
    }

    /// Mip `level` of `layer` of `texture`, as [`Gpu::read_texture`] reads it, without waiting for
    /// it.
    ///
    /// # Errors
    ///
    /// As [`Gpu::read_texture`].
    pub fn read_texture_later(&self, texture: &Texture, level: u32, layer: u32) -> Result<PendingRead, GpuError> {
        super::texture::read_later(self, texture, level, layer)
    }
}

impl Gpu {
    /// What the kept resource `name` of `plan` held when the last run before this call finished:
    /// a buffer whole, or `level` of `layer` of a target. Without waiting.
    ///
    /// # Errors
    ///
    /// A name the plan has no kept resource by, a level or layer of a buffer, or what reading a
    /// texture refuses.
    pub fn read_kept_later(&self, plan: &Plan, name: &str, level: u32, layer: u32) -> Result<PendingRead, GpuError> {
        match plan.kept(name)? {
            Live::Buffer(buffer) if level == 0 && layer == 0 => self.read_buffer_later(buffer, 0, buffer.size()),
            Live::Buffer(_) => Err(GpuError::Invalid(format!(
                "{name} is a buffer, read whole: it has no level {level} of layer {layer}"
            ))),
            Live::Texture(texture) => self.read_texture_later(texture, level, layer),
        }
    }

    /// As [`Gpu::read_kept_later`], waiting for the bytes.
    ///
    /// # Errors
    ///
    /// As [`Gpu::read_kept_later`].
    pub fn read_kept(&self, plan: &Plan, name: &str, level: u32, layer: u32) -> Result<Vec<u8>, GpuError> {
        self.read_kept_later(plan, name, level, layer)?.into_bytes()
    }
}
