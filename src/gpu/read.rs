//! Reads: bytes the GPU copies back for the CPU, asked for now and taken when they are there, so
//! a frame never waits on the GPU to finish what it is drawing to learn what it drew.

use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use super::contained::Contained;
use super::plan::Live;
use super::{Buffer, Gpu, GpuError, Plan, Texture, guarded, polled};

/// What a mapping callback reports, once the GPU has copied the bytes and the buffer is mapped.
type Mapped = Arc<Mutex<Option<Result<(), wgpu::BufferAsyncError>>>>;

/// How long a wait gives a callback that another thread's poll took to run, once the GPU has nothing
/// left to do. Only one that never does takes it all.
const TAKEN: Duration = Duration::from_secs(30);

/// How long a wait looks again at once, only letting other threads run: a small read is here sooner
/// than the shortest rest ends.
const EAGER: Duration = Duration::from_micros(100);

/// The least and the most a wait rests between looking at what the GPU has finished.
const SHORTEST: Duration = Duration::from_micros(50);
const LONGEST: Duration = Duration::from_micros(500);

/// How long a wait that has gone on for `waited` rests before it looks again: so little of that, that
/// resting past the end is under a hundredth of the wait, and a long one still costs the CPU little. A
/// sixteenth made a model of 8 ms a step 2% slower.
fn rest(waited: Duration) -> Duration {
    (waited / 128).clamp(SHORTEST, LONGEST)
}

/// Bytes on their way back from the GPU: a buffer's range, or a level of a layer of a texture,
/// as the copy saw it when it was submitted.
///
/// [`PendingRead::poll`] says whether they are there without waiting; [`PendingRead::wait`] waits
/// for them. Either gives the same bytes every time once they are.
#[derive(Debug)]
pub struct PendingRead {
    device: Contained<wgpu::Device>,
    /// Without its queue a device never says what finished, nor that all of it did.
    _queue: Contained<wgpu::Queue>,
    /// What the GPU copies into, until its bytes are here.
    staging: Option<Contained<wgpu::Buffer>>,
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
            polled(&self.device)?;
            self.take()?;
        }
        Ok(self.bytes.as_deref())
    }

    /// The bytes, waiting for the GPU to copy them if it hasn't. Other threads draw and submit
    /// meanwhile, and what they submit is not waited for.
    ///
    /// # Errors
    ///
    /// The device lost, or the copy failed.
    pub fn wait(&mut self) -> Result<&[u8], GpuError> {
        if self.bytes.is_none() {
            self.failed.clone().map_or(Ok(()), Err)?;
            self.reported()?;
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

    /// Waits until the mapping finished, whichever thread's poll hears of it.
    fn reported(&self) -> Result<(), GpuError> {
        let began = Instant::now();
        let mut finished: Option<Instant> = None;
        loop {
            let all = polled(&self.device)?;
            if self.heard() {
                return Ok(());
            }
            if all && finished.get_or_insert_with(Instant::now).elapsed() > TAKEN {
                return Ok(());
            }
            let waited = began.elapsed();
            if waited < EAGER {
                thread::yield_now();
            } else {
                // Not a condition variable's timeout, which Windows counts in whole milliseconds and
                // ends at a tick of its timer, up to 15.6 ms on. A sleep has a finer timer there.
                thread::sleep(rest(waited));
            }
        }
    }

    /// Whether the mapping finished.
    fn heard(&self) -> bool {
        self.mapped.lock().unwrap_or_else(PoisonError::into_inner).is_some()
    }

    /// The bytes out of the mapped staging buffer, if the mapping finished. However that went, the
    /// staging buffer is done with: a read kept for its bytes holds them once.
    fn take(&mut self) -> Result<(), GpuError> {
        let finished = self.mapped.lock().unwrap_or_else(PoisonError::into_inner).take();
        let Some(finished) = finished else {
            return Ok(());
        };
        let Some(staging) = self.staging.take() else {
            return Ok(());
        };
        let copied = finished
            .map_err(|error| GpuError::Backend(error.to_string()))
            .and_then(|()| self.copied(&staging));
        match copied {
            Ok(bytes) => {
                self.bytes = Some(bytes);
                Ok(())
            }
            Err(problem) => {
                self.failed = Some(problem.clone());
                Err(problem)
            }
        }
    }

    /// The bytes of `staging`, which is mapped, and then isn't.
    fn copied(&self, staging: &wgpu::Buffer) -> Result<Vec<u8>, GpuError> {
        let mapped = guarded(&self.device, || staging.slice(..).get_mapped_range())?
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
            staging.unmap();
        })?;
        Ok(bytes)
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
                *reported.lock().unwrap_or_else(PoisonError::into_inner) = Some(result);
            });
        })?;
        Ok(PendingRead {
            device: Contained::new((*self.device).clone()),
            _queue: Contained::new((*self.queue).clone()),
            staging: Some(Contained::new(staging)),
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

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;
    use crate::gpu::BufferUsage;

    /// The machine's GPU and a buffer of it that holds `bytes`, if it has one.
    fn holding(test: &str, bytes: &[u8]) -> Option<(Gpu, Buffer)> {
        let Ok(gpu) = Gpu::headless() else {
            eprintln!("SKIPPED {test}: no wgpu adapter on this machine");
            return None;
        };
        let buffer = gpu.buffer(bytes.len() as u64, BufferUsage::STORAGE).unwrap();
        gpu.write_buffer(&buffer, 0, bytes).unwrap();
        Some((gpu, buffer))
    }

    #[test]
    fn a_read_keeps_its_bytes_and_not_what_the_gpu_copied_them_into() {
        let Some((gpu, buffer)) = holding("a_read_keeps_its_bytes", &[7; 16]) else {
            return;
        };
        let mut waited = gpu.read_buffer_later(&buffer, 0, 16).unwrap();
        assert!(waited.staging.is_some());
        for _ in 0..3 {
            assert_eq!(waited.wait().unwrap(), [7; 16]);
            assert_eq!(waited.poll().unwrap(), Some(&[7; 16][..]));
            assert!(waited.staging.is_none());
        }
        assert_eq!(waited.into_bytes().unwrap(), [7; 16]);

        let mut failed = gpu.read_buffer_later(&buffer, 0, 16).unwrap();
        failed.wait().unwrap();
        failed.bytes = None;
        failed.staging = Some(Contained::new((*buffer.raw).clone()));
        *failed.mapped.lock().unwrap() = Some(Err(wgpu::BufferAsyncError));
        let problem = failed.wait().unwrap_err();
        assert!(failed.staging.is_none(), "a failed one is done with it too");
        assert_eq!(failed.poll().unwrap_err(), problem);
        assert_eq!(failed.wait().unwrap_err(), problem);
    }

    #[test]
    fn the_device_is_anyones_while_a_read_waits() {
        const MANY: usize = 100;
        let Some((gpu, buffer)) = holding("the_device_is_anyones", &[7; 16]) else {
            return;
        };
        let wide = 32 << 20;
        let from = gpu.buffer(wide, BufferUsage::STORAGE).unwrap();
        let into = gpu.buffer(wide, BufferUsage::STORAGE).unwrap();
        // wgpu destroys a buffer under the lock it presents a window's image under, which a wait of its
        // own holds until the GPU is done. Copies keep the GPU busy ahead of a read, more of them each
        // round until this thread has destroyed many before the wait heard of the read. A wait that
        // held the lock would let it only between letting go and hearing, however long the GPU took.
        let used = (0..9).any(|doubled| {
            let read = gpu
                .read_later(16, None, |encoder, staging| {
                    for _ in 0..4 << doubled {
                        encoder.copy_buffer_to_buffer(&from.raw, 0, &into.raw, 0, wide);
                    }
                    encoder.copy_buffer_to_buffer(&buffer.raw, 0, staging, 0, 16);
                })
                .unwrap();
            let mapped = Arc::clone(&read.mapped);
            let taken = AtomicBool::new(false);
            thread::scope(|scope| {
                let waiting = scope.spawn(|| {
                    let bytes = read.into_bytes();
                    taken.store(true, Ordering::Release);
                    bytes
                });
                // Let it begin to wait: were it late, this would only find the device free.
                thread::sleep(Duration::from_millis(5));
                let mut times = 0;
                while times < MANY && !taken.load(Ordering::Acquire) && mapped.lock().unwrap().is_none() {
                    let small = gpu.device.create_buffer(&wgpu::BufferDescriptor {
                        label: None,
                        size: 16,
                        usage: wgpu::BufferUsages::COPY_DST,
                        mapped_at_creation: false,
                    });
                    small.destroy();
                    times += 1;
                }
                assert_eq!(waiting.join().unwrap().unwrap(), [7; 16]);
                times == MANY
            })
        });
        assert!(used, "the lock was free only once each read had arrived");
    }

    #[test]
    fn a_read_outlives_its_device() {
        let Some((gpu, buffer)) = holding("a_read_outlives", &[7; 16]) else {
            return;
        };
        let read = gpu.read_buffer_later(&buffer, 0, 16).unwrap();
        drop(buffer);
        drop(gpu);
        assert_eq!(read.into_bytes().unwrap(), [7; 16]);

        let Some((gpu, buffer)) = holding("a_read_outlives", &[7; 16]) else {
            return;
        };
        let read = gpu.read_buffer_later(&buffer, 0, 16).unwrap();
        gpu.device.destroy();
        // The copy may have finished first. Either way it ends.
        drop(read.into_bytes());
    }

    #[test]
    fn a_wait_rests_longer_the_longer_it_has_gone_on() {
        assert_eq!(rest(Duration::ZERO), SHORTEST);
        assert_eq!(rest(Duration::from_micros(12800)), Duration::from_micros(100));
        assert_eq!(rest(Duration::from_secs(1)), LONGEST);
    }
}
