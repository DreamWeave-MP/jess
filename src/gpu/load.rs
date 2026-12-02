//! Loads: a file's bytes put into a buffer on a thread of the device's own, a chunk at a time, so
//! a model of gigabytes never passes through a script's memory and never stops a frame.
//!
//! A device has one loading thread, started by its first load, and runs its loads in the order
//! they were asked for. It holds [`STAGING`] staging buffers of [`CHUNK`] bytes and one chunk of
//! host memory, whatever it loads; the staging buffers go when no load waits.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use super::buffer::check_range;
use super::live::{Kind, Live, Token};
use super::{Buffer, Gpu, GpuError, checked_on};

/// How many bytes of a file are read and submitted at once.
pub const CHUNK: u64 = 4 << 20;

/// How many chunks are on their way to the GPU at once.
pub const STAGING: usize = 2;

/// How long the loading thread rests between looking at whether the GPU has taken a chunk. It
/// never waits inside the device, which would hold up the frames other threads submit.
const REST: Duration = Duration::from_micros(200);

/// A file's bytes on their way into a buffer. Dropped before it finishes, it stops at a chunk.
#[derive(Debug)]
pub struct FileLoad {
    state: Arc<State>,
    size: u64,
}

impl FileLoad {
    /// How many bytes it loads.
    #[must_use]
    pub fn size(&self) -> u64 {
        self.size
    }

    /// How many bytes the GPU has been given so far.
    #[must_use]
    pub fn loaded(&self) -> u64 {
        self.state.loaded.load(Ordering::Acquire)
    }

    /// Whether every byte is there for work submitted from now on. Never waits.
    ///
    /// # Errors
    ///
    /// The file couldn't be read, or ended early; the device lost.
    pub fn poll(&self) -> Result<bool, GpuError> {
        let outcome = self.state.lock().clone();
        outcome.map_or(Ok(false), |outcome| outcome.map(|()| true))
    }

    /// Waits until every byte is there.
    ///
    /// # Errors
    ///
    /// As [`FileLoad::poll`].
    pub fn wait(&self) -> Result<(), GpuError> {
        let mut outcome = self.state.lock();
        loop {
            if let Some(outcome) = &*outcome {
                return outcome.clone();
            }
            outcome = self.state.finished.wait(outcome).unwrap_or_else(PoisonError::into_inner);
        }
    }
}

impl Drop for FileLoad {
    fn drop(&mut self) {
        self.state.abandoned.store(true, Ordering::Release);
    }
}

/// What a load and the thread that runs it share.
#[derive(Debug, Default)]
struct State {
    loaded: AtomicU64,
    abandoned: AtomicBool,
    outcome: Mutex<Option<Result<(), GpuError>>>,
    finished: Condvar,
}

impl State {
    fn lock(&self) -> std::sync::MutexGuard<'_, Option<Result<(), GpuError>>> {
        self.outcome.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// One load, as the thread takes it.
struct Job {
    file: File,
    from: u64,
    buffer: Arc<Buffer>,
    to: u64,
    size: u64,
    state: Arc<State>,
}

/// The device's loading thread, joined when the device goes.
#[derive(Debug)]
pub struct Loader {
    jobs: Option<Sender<Job>>,
    stopping: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Loader {
    fn drop(&mut self) {
        self.stopping.store(true, Ordering::Release);
        self.jobs = None;
        if let Some(thread) = self.thread.take() {
            // It reports through its loads; a panic has nobody else to tell.
            drop(thread.join());
        }
    }
}

impl Gpu {
    /// Puts `size` bytes of `file` from `from` into `buffer` at `to`, on the device's loading
    /// thread. They land as they are read, outside the changes a commit applies: work submitted
    /// before the load finishes may see some of them.
    ///
    /// # Errors
    ///
    /// Bytes that aren't a multiple of 4 at a multiple of 4 inside the buffer, or that run past
    /// the end of the file; or no thread to load on.
    pub fn load_file(&self, buffer: &Arc<Buffer>, to: u64, file: File, from: u64, size: u64) -> Result<FileLoad, GpuError> {
        check_range(buffer, to, size)?;
        let held = file.metadata().map_err(|error| GpuError::Invalid(error.to_string()))?.len();
        if from.checked_add(size).is_none_or(|end| end > held) {
            return Err(GpuError::Invalid(format!(
                "{size} bytes at {from} run past the end of a file of {held} bytes"
            )));
        }
        let state = Arc::new(State::default());
        let load = FileLoad {
            state: Arc::clone(&state),
            size,
        };
        let job = Job {
            file,
            from,
            buffer: Arc::clone(buffer),
            to,
            size,
            state,
        };
        let mut loader = self.loader.lock().unwrap_or_else(PoisonError::into_inner);
        let running = match &mut *loader {
            Some(running) => running,
            none => none.insert(self.start_loader()?),
        };
        let sent = running.jobs.as_ref().is_some_and(|jobs| jobs.send(job).is_ok());
        drop(loader);
        if !sent {
            return Err(GpuError::Backend("the device's loading thread is gone".to_owned()));
        }
        Ok(load)
    }

    fn start_loader(&self) -> Result<Loader, GpuError> {
        let (jobs, waiting) = channel();
        let stopping = Arc::new(AtomicBool::new(false));
        let worker = Worker {
            device: self.device.clone(),
            queue: self.queue.clone(),
            live: Arc::clone(&self.live),
            stopping: Arc::clone(&stopping),
            staging: Vec::new(),
            bytes: Vec::new(),
        };
        let thread = std::thread::Builder::new()
            .name("jess-gpu-load".to_owned())
            .spawn(move || worker.run(&waiting))
            .map_err(|error| GpuError::Backend(format!("no thread to load on: {error}")))?;
        Ok(Loader {
            jobs: Some(jobs),
            stopping,
            thread: Some(thread),
        })
    }
}

/// A staging buffer, mapped for the next chunk once `ready` says so.
struct Staging {
    raw: wgpu::Buffer,
    ready: Arc<Mutex<Option<Result<(), wgpu::BufferAsyncError>>>>,
    _live: Token,
}

/// The loading thread.
struct Worker {
    device: wgpu::Device,
    queue: wgpu::Queue,
    live: Arc<Live>,
    stopping: Arc<AtomicBool>,
    staging: Vec<Staging>,
    bytes: Vec<u8>,
}

impl Worker {
    fn run(mut self, waiting: &Receiver<Job>) {
        loop {
            let job = match waiting.try_recv() {
                Ok(job) => job,
                Err(TryRecvError::Disconnected) => return,
                Err(TryRecvError::Empty) => {
                    self.staging.clear();
                    self.bytes = Vec::new();
                    let Ok(job) = waiting.recv() else {
                        return;
                    };
                    job
                }
            };
            let state = Arc::clone(&job.state);
            let outcome = self.load(job);
            if outcome.is_err() {
                // One of them may never be mapped again.
                self.staging.clear();
            }
            *state.lock() = Some(outcome);
            state.finished.notify_all();
        }
    }

    fn load(&mut self, mut job: Job) -> Result<(), GpuError> {
        let reading = |error: std::io::Error| GpuError::Invalid(format!("the file couldn't be read: {error}"));
        job.file.seek(SeekFrom::Start(job.from)).map_err(reading)?;
        job.buffer.gpu_wrote();
        let mut done = 0;
        let mut turn = 0;
        while done < job.size {
            let length = CHUNK.min(job.size - done);
            let slot = turn % STAGING;
            self.ready(slot, &job.state)?;
            self.bytes.clear();
            // A chunk is 4 MiB at most, so it fits a usize everywhere.
            #[allow(clippy::cast_possible_truncation)]
            self.bytes.resize(length as usize, 0);
            job.file.read_exact(&mut self.bytes).map_err(reading)?;
            self.submit(slot, &job.buffer, job.to + done)?;
            done += length;
            turn += 1;
            job.state.loaded.store(done, Ordering::Release);
        }
        Ok(())
    }

    /// Makes the staging buffer at `slot` ready to write, making it if there is none.
    fn ready(&mut self, slot: usize, state: &State) -> Result<(), GpuError> {
        if slot == self.staging.len() {
            let raw = checked_on(&self.device, || {
                self.device.create_buffer(&wgpu::BufferDescriptor {
                    label: None,
                    size: CHUNK,
                    usage: wgpu::BufferUsages::MAP_WRITE | wgpu::BufferUsages::COPY_SRC,
                    mapped_at_creation: true,
                })
            })?;
            self.staging.push(Staging {
                raw,
                ready: Arc::new(Mutex::new(Some(Ok(())))),
                _live: self.live.sized(Kind::Buffer, CHUNK),
            });
        }
        loop {
            if self.stopping.load(Ordering::Acquire) || state.abandoned.load(Ordering::Acquire) {
                return Err(GpuError::Invalid("the load was abandoned".to_owned()));
            }
            let mapped = self.staging[slot].ready.lock().unwrap_or_else(PoisonError::into_inner).take();
            match mapped {
                Some(Ok(())) => return Ok(()),
                Some(Err(error)) => return Err(GpuError::Backend(error.to_string())),
                None => {}
            }
            self.device
                .poll(wgpu::PollType::Poll)
                .map_err(|error| GpuError::Backend(error.to_string()))?;
            std::thread::sleep(REST);
        }
    }

    /// Copies the chunk read last into `buffer` at `to`, through the staging buffer at `slot`.
    fn submit(&self, slot: usize, buffer: &Buffer, to: u64) -> Result<(), GpuError> {
        let staging = &self.staging[slot];
        let length = self.bytes.len() as u64;
        staging
            .raw
            .slice(..length)
            .get_mapped_range_mut()
            .map_err(|error| GpuError::Backend(error.to_string()))?
            .copy_from_slice(&self.bytes);
        checked_on(&self.device, || {
            staging.raw.unmap();
            let mut encoder = self
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
            encoder.copy_buffer_to_buffer(&staging.raw, 0, &buffer.raw, to, length);
            self.queue.submit([encoder.finish()]);
            let ready = Arc::clone(&staging.ready);
            staging.raw.slice(..).map_async(wgpu::MapMode::Write, move |mapped| {
                *ready.lock().unwrap_or_else(PoisonError::into_inner) = Some(mapped);
            });
        })
    }
}
