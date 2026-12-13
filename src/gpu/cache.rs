//! The pipeline cache: a device compiles one pipeline per distinct lowered program and state, and
//! hands the same one to everyone who asks again while anyone still holds it.
//!
//! The key is the WGSL a program lowers to, which is deterministic and holds every binding and
//! attribute location the pipeline's layouts come from, plus which vertex buffer holds each
//! attribute, which the WGSL doesn't say, plus the render state. A cached pipeline is held
//! weakly: once nothing uses it, the next request compiles it again.
//!
//! The cache is locked to find a key's place and never to compile, so a pipeline one thread
//! compiles keeps no other from one the device has. Requests for the same pipeline wait at its
//! place, and it is compiled once for them all.

use std::collections::HashMap;
use std::hash::Hash;
use std::sync::{Arc, Mutex, PoisonError, TryLockError, Weak};

use super::compute::ComputePipeline;
use super::pipeline::invalid_program;
use super::{Gpu, GpuError, PipelineState, RenderPipeline};
use crate::shader::{Program, wgsl};

/// How often a device's pipeline cache compiled and how often it handed back one it had.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PipelineStats {
    /// Pipelines compiled.
    pub compiled: u64,
    /// Requests answered with a pipeline already compiled.
    pub reused: u64,
}

/// What tells one render pipeline from another: the WGSL, the locations each vertex buffer holds,
/// and the state.
type RenderKey = (String, Vec<Vec<u32>>, PipelineState);

/// A pipeline's place: locked by whoever compiles it, until it is there.
type Place<P> = Arc<Mutex<Weak<P>>>;

/// What a device's cache holds.
#[derive(Debug, Default)]
pub struct Cache {
    render: HashMap<RenderKey, Place<RenderPipeline>>,
    compute: HashMap<String, Place<ComputePipeline>>,
    stats: PipelineStats,
}

/// The place of `key` in `places`, made if there is none, forgetting those whose pipeline is gone and
/// that nobody is at.
fn place<K: Eq + Hash, P>(places: &mut HashMap<K, Place<P>>, key: K) -> Place<P> {
    if let Some(place) = places.get(&key) {
        return Arc::clone(place);
    }
    places.retain(|_, place| {
        // Whoever is at a place holds it too, and takes it only from here, under the cache's lock.
        Arc::strong_count(place) > 1
            || match place.try_lock() {
                Ok(held) => held.strong_count() > 0,
                Err(TryLockError::Poisoned(held)) => held.into_inner().strong_count() > 0,
                Err(TryLockError::WouldBlock) => true,
            }
    });
    Arc::clone(places.entry(key).or_default())
}

impl Gpu {
    /// The pipeline at the place `find` finds, or what `compile` makes, put there.
    fn cached<P>(
        &self,
        find: impl FnOnce(&mut Cache) -> Place<P>,
        compile: impl FnOnce() -> Result<P, GpuError>,
    ) -> Result<Arc<P>, GpuError> {
        let cache = || self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        let place = find(&mut cache());
        let mut held = place.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(pipeline) = held.upgrade() {
            cache().stats.reused += 1;
            return Ok(pipeline);
        }
        let pipeline = Arc::new(compile()?);
        *held = Arc::downgrade(&pipeline);
        drop(held);
        cache().stats.compiled += 1;
        Ok(pipeline)
    }

    /// [`render_pipeline`](Gpu::render_pipeline), shared: the pipeline compiled for a program
    /// that lowers to the same WGSL with the same state, while anything holds it.
    ///
    /// # Errors
    ///
    /// As [`render_pipeline`](Gpu::render_pipeline).
    pub fn cached_render_pipeline(&self, program: &Program, state: &PipelineState) -> Result<Arc<RenderPipeline>, GpuError> {
        if program.workgroup_size().is_some() {
            return self.render_pipeline(program, state).map(Arc::new);
        }
        let module = wgsl::lower(program).map_err(|errors| invalid_program(&errors))?;
        // Two programs that read the same attributes at the same locations lower alike whether
        // one buffer holds them or several: the locations each buffer holds tell them apart.
        let buffers = module
            .layout
            .buffers()
            .map(|buffer| buffer.attributes.iter().map(|attribute| attribute.location).collect())
            .collect();
        let key = (module.source.clone(), buffers, state.clone());
        self.cached(
            |cache| place(&mut cache.render, key),
            || self.render_pipeline_of(program, &module, state),
        )
    }

    /// [`compute_pipeline`](Gpu::compute_pipeline), shared as
    /// [`cached_render_pipeline`](Gpu::cached_render_pipeline) shares render pipelines.
    ///
    /// # Errors
    ///
    /// As [`compute_pipeline`](Gpu::compute_pipeline).
    pub fn cached_compute_pipeline(&self, program: &Program) -> Result<Arc<ComputePipeline>, GpuError> {
        let Some(workgroup_size) = program.workgroup_size() else {
            return self.compute_pipeline(program).map(Arc::new);
        };
        let module = wgsl::lower(program).map_err(|errors| invalid_program(&errors))?;
        self.cached(
            |cache| place(&mut cache.compute, module.source.clone()),
            || self.compute_pipeline_of(program, &module, workgroup_size),
        )
    }

    /// How often the cache compiled and reused pipelines since the device opened.
    #[must_use]
    pub fn pipeline_stats(&self) -> PipelineStats {
        self.cache.lock().unwrap_or_else(PoisonError::into_inner).stats
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::*;

    type Places = HashMap<u32, Place<u32>>;

    fn gone() -> GpuError {
        GpuError::Backend("not compiled".to_owned())
    }

    #[test]
    fn a_pipeline_being_compiled_keeps_no_other_waiting() {
        let Ok(gpu) = Gpu::headless() else {
            eprintln!("SKIPPED a_pipeline_being_compiled: no wgpu adapter on this machine");
            return;
        };
        let places: Mutex<Places> = Mutex::default();
        let at = |key| place(&mut places.lock().unwrap(), key);
        let made = gpu.cached(|_| at(1), || Ok(1)).unwrap();
        let (compiling, started) = mpsc::channel();
        let (finish, finished) = mpsc::channel::<()>();
        std::thread::scope(|scope| {
            let (gpu, at) = (&gpu, &at);
            let slow = scope.spawn(move || {
                gpu.cached(
                    |_| at(2),
                    || {
                        compiling.send(()).unwrap();
                        finished.recv().map_err(|_| gone())?;
                        Ok(2)
                    },
                )
            });
            started.recv().unwrap();
            // One it has, and one it hasn't, while the other is still compiling.
            let again = gpu.cached(|_| at(1), || Err(gone())).unwrap();
            assert!(Arc::ptr_eq(&made, &again));
            assert_eq!(*gpu.cached(|_| at(3), || Ok(3)).unwrap(), 3);
            finish.send(()).unwrap();
            assert_eq!(*slow.join().unwrap().unwrap(), 2);
        });
        assert_eq!(gpu.pipeline_stats(), PipelineStats { compiled: 3, reused: 1 });
    }

    #[test]
    fn requests_for_one_pipeline_at_once_compile_it_once() {
        let Ok(gpu) = Gpu::headless() else {
            eprintln!("SKIPPED requests_for_one_pipeline: no wgpu adapter on this machine");
            return;
        };
        let places: Mutex<Places> = Mutex::default();
        let threads = 8;
        let here = std::sync::Barrier::new(threads);
        let made: Vec<Arc<u32>> = std::thread::scope(|scope| {
            let asking: Vec<_> = (0..threads)
                .map(|_| {
                    scope.spawn(|| {
                        here.wait();
                        let found = gpu.cached(|_| place(&mut places.lock().unwrap(), 1), || Ok(1));
                        // Held until every other has it, so that nobody finds it gone.
                        here.wait();
                        found.unwrap()
                    })
                })
                .collect();
            asking.into_iter().map(|thread| thread.join().unwrap()).collect()
        });
        assert!(made.iter().all(|one| Arc::ptr_eq(one, &made[0])));
        assert_eq!(gpu.pipeline_stats(), PipelineStats { compiled: 1, reused: 7 });
    }

    #[test]
    fn a_pipeline_that_failed_or_is_gone_leaves_its_place_to_the_next() {
        let Ok(gpu) = Gpu::headless() else {
            eprintln!("SKIPPED a_pipeline_that_failed: no wgpu adapter on this machine");
            return;
        };
        let places: Mutex<Places> = Mutex::default();
        let at = |key| place(&mut places.lock().unwrap(), key);
        assert!(gpu.cached(|_| at(1), || Err(gone())).is_err());
        let kept = gpu.cached(|_| at(1), || Ok(1)).unwrap();
        for key in 2..100 {
            drop(gpu.cached(|_| at(key), || Ok(key)).unwrap());
        }
        assert_eq!(places.lock().unwrap().len(), 2, "the one held, and the last");
        assert!(Arc::ptr_eq(&kept, &gpu.cached(|_| at(1), || Err(gone())).unwrap()));
    }
}
