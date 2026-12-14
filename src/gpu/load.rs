//! Loads: a file's bytes put into a buffer on a thread of the device's own, a chunk at a time, so
//! a model of gigabytes never passes through a script's memory and never stops a frame.
//!
//! A device has one loading thread, started by its first load, and runs its loads in the order
//! they were asked for. It holds [`STAGING`] staging buffers of [`CHUNK`] bytes and one chunk of
//! host memory, whatever it loads; the staging buffers go when no load waits.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::sync::{Arc, Condvar, Mutex, PoisonError, RwLock, RwLockReadGuard};
use std::thread::JoinHandle;
use std::time::Duration;

use super::buffer::check_range;
use super::contained::{Contained, contain};
use super::live::{Kind, Live, Token};
use super::{Buffer, Gpu, GpuError, checked_on, guarded, polled};

/// How many bytes of a file are read and submitted at once.
pub const CHUNK: u64 = 4 << 20;

/// How many chunks are on their way to the GPU at once.
pub const STAGING: usize = 2;

/// How many loads of a device wait at once: each holds its file open.
pub const WAITING: usize = 64;

/// Whether the process is exiting. A loading thread holds it to read for as long as it is inside the
/// driver, which frees its memory while a process exits, whoever is still writing to it.
static EXITING: RwLock<bool> = RwLock::new(false);

unsafe extern "C" {
    fn atexit(callback: extern "C" fn()) -> std::ffi::c_int;
}

/// Keeps loading threads out of the driver from here on, waiting for one that is inside to leave.
/// One that is reading a file is left to it, however long that takes.
extern "C" fn exiting() {
    *EXITING.write().unwrap_or_else(PoisonError::into_inner) = true;
}

/// Leave to be inside the driver until the guard goes. While the process exits there is none: the
/// thread stops here for good, holding what it holds, and the exit reclaims it.
fn inside_driver() -> RwLockReadGuard<'static, bool> {
    loop {
        let guard = EXITING.read().unwrap_or_else(PoisonError::into_inner);
        if !*guard {
            return guard;
        }
        drop(guard);
        std::thread::park();
    }
}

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
    waiting: Arc<AtomicUsize>,
}

impl Job {
    /// Ends the load, once: who waits for it may start another as soon as it is told.
    fn finish(&self, outcome: Result<(), GpuError>) {
        let mut ended = self.state.lock();
        if ended.is_none() {
            self.waiting.fetch_sub(1, Ordering::AcqRel);
            *ended = Some(outcome);
        }
        drop(ended);
        self.state.finished.notify_all();
    }
}

impl Drop for Job {
    /// However a load goes, whoever waits for it hears: one the thread never ended, because it
    /// panicked or stopped first, failed.
    fn drop(&mut self) {
        self.finish(Err(GpuError::Backend("the device's loading thread stopped".to_owned())));
    }
}

/// The device's loading thread, joined when the device goes.
#[derive(Debug)]
pub struct Loader {
    jobs: Option<Sender<Job>>,
    stopping: Arc<AtomicBool>,
    waiting: Arc<AtomicUsize>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Loader {
    fn drop(&mut self) {
        self.stopping.store(true, Ordering::Release);
        self.jobs = None;
        if let Some(thread) = self.thread.take() {
            // It reports through its loads, and contains what panics in it.
            drop(thread.join());
        }
    }
}

impl Gpu {
    /// How many more loads may start now.
    #[must_use]
    pub fn room_for_loads(&self) -> usize {
        let waiting = self
            .loader
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .map_or(0, |running| running.waiting.load(Ordering::Acquire));
        WAITING.saturating_sub(waiting)
    }

    /// Puts `size` bytes of `file` from `from` into `buffer` at `to`, on the device's loading
    /// thread. They land as they are read, outside the changes a commit applies: work submitted
    /// before the load finishes may see some of them, and one that fails leaves what it had given the
    /// GPU where it is.
    ///
    /// The file is read as it is when each chunk is, not copied first: one that is written to in
    /// place meanwhile loads as a mix of both, and nothing here can tell. That is the caller's to
    /// rule out.
    ///
    /// # Errors
    ///
    /// Bytes that aren't a multiple of 4 at a multiple of 4 inside the buffer, or that run past
    /// the end of the file; [`WAITING`] loads that haven't ended; or no thread to load on.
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
        let mut loader = self.loader.lock().unwrap_or_else(PoisonError::into_inner);
        let running = match &mut *loader {
            Some(running) => running,
            none => none.insert(self.start_loader()?),
        };
        // Only this, under the lock, adds to it.
        if running.waiting.load(Ordering::Acquire) >= WAITING {
            return Err(GpuError::Invalid(format!(
                "{WAITING} loads haven't ended: wait for one before starting another"
            )));
        }
        running.waiting.fetch_add(1, Ordering::AcqRel);
        let job = Job {
            file,
            from,
            buffer: Arc::clone(buffer),
            to,
            size,
            state,
            waiting: Arc::clone(&running.waiting),
        };
        let sent = running.jobs.as_ref().is_some_and(|jobs| jobs.send(job).is_ok());
        drop(loader);
        if !sent {
            return Err(GpuError::Backend("the device's loading thread is gone".to_owned()));
        }
        Ok(load)
    }

    fn start_loader(&self) -> Result<Loader, GpuError> {
        // SAFETY: the callback is a function of the program's own that takes a lock nothing holds
        // across an exit, and can't unwind. Asked for after the driver was loaded, it runs first.
        if unsafe { atexit(exiting) } != 0 {
            return Err(GpuError::Backend("no room for the loading thread's exit callback".to_owned()));
        }
        let (jobs, waiting) = channel();
        let stopping = Arc::new(AtomicBool::new(false));
        let worker = Worker {
            device: Contained::new((*self.device).clone()),
            queue: Contained::new((*self.queue).clone()),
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
            waiting: Arc::default(),
            thread: Some(thread),
        })
    }
}

/// A staging buffer, mapped for the next chunk once `ready` says so.
struct Staging {
    raw: Contained<wgpu::Buffer>,
    ready: Arc<Mutex<Option<Result<(), wgpu::BufferAsyncError>>>>,
    _live: Token,
}

/// The loading thread.
struct Worker {
    device: Contained<wgpu::Device>,
    queue: Contained<wgpu::Queue>,
    live: Arc<Live>,
    stopping: Arc<AtomicBool>,
    staging: Vec<Staging>,
    bytes: Vec<u8>,
}

impl Worker {
    /// Serves until there is nothing more to. What it and a job hold is the driver's, and goes
    /// inside it, after a panic too.
    fn run(mut self, waiting: &Receiver<Job>) {
        let mut job = None;
        drop(contain(|| self.serve(waiting, &mut job)));
        let _inside = inside_driver();
        drop(job);
        // Each waiting load may hold the last of its buffer too.
        while let Ok(waiting) = waiting.try_recv() {
            drop(waiting);
        }
        drop(self);
    }

    /// Runs loads, with the one that is running in `now`.
    fn serve(&mut self, waiting: &Receiver<Job>, now: &mut Option<Job>) {
        loop {
            let job = now.insert(match waiting.try_recv() {
                Ok(job) => job,
                Err(TryRecvError::Disconnected) => return,
                Err(TryRecvError::Empty) => {
                    self.clear();
                    self.bytes = Vec::new();
                    let Ok(job) = waiting.recv() else {
                        return;
                    };
                    job
                }
            });
            let outcome = self.load(job);
            if outcome.is_err() {
                // One of them may never be mapped again.
                self.clear();
            }
            job.finish(outcome);
            // It may hold the last of its buffer.
            let _inside = inside_driver();
            *now = None;
        }
    }

    fn clear(&mut self) {
        let _inside = inside_driver();
        self.staging.clear();
    }

    fn load(&mut self, job: &Job) -> Result<(), GpuError> {
        let reading = |error: std::io::Error| GpuError::Invalid(format!("the file couldn't be read: {error}"));
        let mut file = &job.file;
        file.seek(SeekFrom::Start(job.from)).map_err(reading)?;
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
            file.read_exact(&mut self.bytes).map_err(reading)?;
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
            let _inside = inside_driver();
            let raw = checked_on(&self.device, || {
                self.device.create_buffer(&wgpu::BufferDescriptor {
                    label: None,
                    size: CHUNK,
                    usage: wgpu::BufferUsages::MAP_WRITE | wgpu::BufferUsages::COPY_SRC,
                    mapped_at_creation: true,
                })
            })?;
            self.staging.push(Staging {
                raw: Contained::new(raw),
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
            let inside = inside_driver();
            polled(&self.device)?;
            drop(inside);
            std::thread::sleep(REST);
        }
    }

    /// Copies the chunk read last into `buffer` at `to`, through the staging buffer at `slot`.
    fn submit(&self, slot: usize, buffer: &Buffer, to: u64) -> Result<(), GpuError> {
        let _inside = inside_driver();
        let staging = &self.staging[slot];
        let length = self.bytes.len() as u64;
        guarded(&self.device, || {
            staging
                .raw
                .slice(..length)
                .get_mapped_range_mut()
                .map(|mut mapped| mapped.copy_from_slice(&self.bytes))
        })?
        .map_err(|error| GpuError::Backend(error.to_string()))?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gpu::BufferUsage;

    /// The machine's GPU and a job of one word into a buffer of it, if it has one.
    fn job(test: &str) -> Option<(Gpu, Job)> {
        let Ok(gpu) = Gpu::headless() else {
            eprintln!("SKIPPED {test}: no wgpu adapter on this machine");
            return None;
        };
        let buffer = Arc::new(gpu.buffer(16, BufferUsage::STORAGE).unwrap());
        let job = Job {
            file: File::open(std::env::current_exe().unwrap()).unwrap(),
            from: 0,
            buffer,
            to: 0,
            size: 16,
            state: Arc::default(),
            waiting: Arc::new(AtomicUsize::new(1)),
        };
        Some((gpu, job))
    }

    #[test]
    fn a_load_whose_thread_panics_fails_for_who_waits_for_it() {
        let Some((_gpu, job)) = job("a_load_whose_thread_panics") else {
            return;
        };
        let waiting = Arc::clone(&job.waiting);
        let load = FileLoad {
            state: Arc::clone(&job.state),
            size: 16,
        };
        let thread = std::thread::spawn(move || {
            let _job = job;
            panic!("a loading thread's panic");
        });
        assert_eq!(
            load.wait(),
            Err(GpuError::Backend("the device's loading thread stopped".to_owned()))
        );
        assert!(thread.join().is_err());
        assert_eq!(waiting.load(Ordering::Acquire), 0);
    }

    #[test]
    fn a_load_makes_room_for_another_before_it_ends() {
        let Some((_gpu, job)) = job("a_load_makes_room") else {
            return;
        };
        job.finish(Ok(()));
        assert_eq!(job.waiting.load(Ordering::Acquire), 0);
        let waiting = Arc::clone(&job.waiting);
        drop(job);
        assert_eq!(waiting.load(Ordering::Acquire), 0);
    }

    #[test]
    fn a_load_that_ended_keeps_its_outcome() {
        let Some((_gpu, job)) = job("a_load_that_ended") else {
            return;
        };
        let load = FileLoad {
            state: Arc::clone(&job.state),
            size: 16,
        };
        job.finish(Ok(()));
        drop(job);
        assert_eq!(load.wait(), Ok(()));
    }

    #[test]
    fn a_device_has_so_many_loads_waiting_and_no_more() {
        let Some((gpu, job)) = job("a_device_has_so_many_loads") else {
            return;
        };
        let running = gpu.start_loader().unwrap();
        running.waiting.store(WAITING, Ordering::Release);
        *gpu.loader.lock().unwrap() = Some(running);
        assert_eq!(gpu.room_for_loads(), 0);
        let file = || File::open(std::env::current_exe().unwrap()).unwrap();
        let refused = gpu.load_file(&job.buffer, 0, file(), 0, 16).unwrap_err();
        assert_eq!(
            refused.to_string(),
            "64 loads haven't ended: wait for one before starting another"
        );
        gpu.loader
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .waiting
            .store(0, Ordering::Release);
        gpu.load_file(&job.buffer, 0, file(), 0, 16).unwrap().wait().unwrap();
    }
}
