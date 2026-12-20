//! The GPU, through wgpu: a device, the buffers, textures, and samplers on it, and the pipelines
//! and passes that draw with them.
//!
//! Everything here is generic. It knows bytes, formats, and sizes, never what they mean: what a
//! buffer holds and why is the caller's. No public type names a wgpu type; formats are
//! [`TextureFormat`](crate::render::TextureFormat), jess's own list.
//!
//! A [`Gpu`] is one adapter and the device opened on it. [`Gpu::headless`] takes whatever adapter
//! the machine has, a software one included, which is what offscreen rendering and tests want.
//! Every call that can fail checks its arguments in Jess terms first, then runs inside a wgpu
//! error scope, so a mistake wgpu catches is a [`GpuError`] too, never a panic. A panic inside wgpu
//! is caught as one as well: a shader the compiler panics on is refused, and any other panic loses
//! the device and not the process.

#![warn(missing_docs)]

mod bind;
mod buffer;
mod cache;
mod commit;
mod compute;
mod contained;
mod display;
mod draw_set;
mod gate;
mod live;
mod load;
mod pass;
mod pipeline;
mod plan;
mod read;
mod sampler;
mod select;
#[cfg(feature = "window")]
mod surface;
mod texture;
#[cfg(test)]
mod turn;
mod upload;

use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, mpsc};

pub use bind::{BindGroup, Binding, BufferRange};
pub use buffer::{Buffer, BufferUsage};
pub use cache::PipelineStats;
pub use commit::{BYTES, CHANGES, Room};
pub use compute::ComputePipeline;
use contained::{Contained, contain};
pub use draw_set::{DrawRange, DrawSet, DrawSetDesc, DrawSets};
pub use live::{LiveBytes, LiveCounts};
pub use load::{CHUNK as LOAD_CHUNK, FileLoad, STAGING as LOAD_STAGING, WAITING as LOAD_WAITING};
pub use pass::{Draw, IndexFormat, Resolve, Target};
pub use pipeline::{Blend, ColorState, Cull, DepthBias, DepthState, PipelineState, RenderPipeline, Topology};
pub(crate) use pipeline::{Group, Slot};
pub use plan::{Import, PassStats, PassTiming, Plan, PlanBinding, PlanGroup, SharedPlan, Work};
pub use read::PendingRead;
pub use sampler::{AddressMode, Compare, Filter, Sampler, SamplerDesc};
#[cfg(feature = "window")]
pub use surface::{PresentMode, Surface, SurfaceFrame};
pub use texture::{Texture, TextureDesc, TextureShape, TextureUsage};

/// What went wrong on the GPU.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GpuError {
    /// The machine has no adapter wgpu can use, not even a software one.
    NoAdapter,
    /// The adapter refused to open a device.
    Device(String),
    /// A call's arguments don't fit what it acts on: an offset past a buffer's end, a texture
    /// level it doesn't have, bytes of the wrong length.
    Invalid(String),
    /// wgpu refused the work; its message, which names what it refused.
    Backend(String),
}

impl fmt::Display for GpuError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            GpuError::NoAdapter => formatter.write_str("no GPU adapter, not even a software one"),
            GpuError::Device(message) => write!(formatter, "the GPU adapter opened no device: {message}"),
            GpuError::Invalid(message) => formatter.write_str(message),
            GpuError::Backend(message) => write!(formatter, "the GPU refused it: {message}"),
        }
    }
}

impl std::error::Error for GpuError {}

/// What kind of device an adapter is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DeviceKind {
    /// A GPU of its own.
    Discrete,
    /// A GPU sharing the CPU's memory.
    Integrated,
    /// A virtual machine's.
    Virtual,
    /// Software rendering on the CPU.
    Cpu,
    /// Something else.
    Other,
}

impl DeviceKind {
    /// The kind's name, as `jess.gpu` reports it.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            DeviceKind::Discrete => "discrete",
            DeviceKind::Integrated => "integrated",
            DeviceKind::Virtual => "virtual",
            DeviceKind::Cpu => "cpu",
            DeviceKind::Other => "other",
        }
    }
}

/// Which adapter a device asks for, on a machine with more than one: an integrated GPU beside a
/// discrete one, say. Where there is one adapter, both get it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Power {
    /// The adapter that draws the least power, usually an integrated GPU: what jess asks for
    /// unless told otherwise.
    #[default]
    Low,
    /// The adapter that draws the fastest, usually a discrete GPU.
    High,
}

impl Power {
    /// The preference's name, as `jess.gpu` takes and reports it.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Power::Low => "low",
            Power::High => "high",
        }
    }

    /// The preference a name gives, if it names one.
    #[must_use]
    pub fn named(name: &str) -> Option<Power> {
        match name {
            "low" => Some(Power::Low),
            "high" => Some(Power::High),
            _ => None,
        }
    }
}

/// The adapter a [`Gpu`] runs on, and what it allows.
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)] // Capabilities, each independent of the others.
pub struct GpuInfo {
    /// The adapter's name, as its driver gives it.
    pub name: String,
    /// The API wgpu reaches it through: `vulkan`, `metal`, `dx12`, or `gl`.
    pub backend: &'static str,
    /// What kind of device it is.
    pub kind: DeviceKind,
    /// The preference it answers to: asking for a device of this power again gets this one, and
    /// asking for the other is refused. Where it was asked for one, that one. `None` only for a
    /// device [`Gpu::for_windows`] moved to the GPU an X server renders on that neither
    /// preference chooses here, since wgpu's preferences only sort adapters, and for one on
    /// another adapter because the low-power one opened no device.
    pub power: Option<Power>,
    /// Whether [`Gpu::for_windows`] moved it off the adapter [`Gpu::headless`] would have opened,
    /// onto the GPU the X server renders on.
    pub display: bool,
    /// The widest or tallest a 2D texture may be.
    pub max_texture_size: u32,
    /// The most layers an array texture may have.
    pub max_texture_layers: u32,
    /// The largest buffer, in bytes.
    pub max_buffer_size: u64,
    /// The most bytes of a buffer a program binds as one storage buffer: often less than the
    /// largest buffer.
    pub max_storage_binding: u64,
    /// The most storage buffers one stage of a program binds.
    pub max_storage_buffers: u32,
    /// What the offset of a range bound as a storage buffer is a multiple of, in bytes.
    pub storage_offset_alignment: u32,
    /// The most workgroups a dispatch may have on one axis.
    pub max_workgroups: u32,
    /// The most bytes a workgroup of a compute program shares.
    pub workgroup_memory: u32,
    /// Whether it times passes: a plan's [`Gpu::timings`] say how long each took.
    pub timestamps: bool,
    /// Whether an indirect draw may start at an instance other than 0. Where it can't (OpenGL
    /// before 4.2, OpenGL ES), such a draw is refused when the CPU wrote its arguments, and
    /// draws nothing when the GPU did.
    pub indirect_first_instance: bool,
    /// Whether an indexed draw may add a base vertex to its indices: everything but OpenGL ES
    /// before 3.2. Where it can't, a draw that gives one is refused.
    pub base_vertex: bool,
    /// Whether a pipeline's depth bias may be clamped: nearly every Vulkan, Metal, and Direct3D
    /// 12 device, and no OpenGL one. Where it can't, a pipeline whose bias has a clamp is refused.
    pub depth_bias_clamp: bool,
    /// Whether a program may pack and unpack halves (`pack2x16float`, `unpack2x16float`): every
    /// device but a Mesa Vulkan one without 16-bit floats. Where it can't, a pipeline whose
    /// program does is refused.
    pub packed_halves: bool,
    /// Whether a program may multiply matrices and share halves: only where it was asked for, on an
    /// adapter that multiplies 16×16 matrices of halves into floats.
    pub matrices: bool,
    /// Whether that was asked for.
    pub matrices_asked: bool,
    /// Whether a program may work over subgroups together (`subgroupAdd`, `subgroupMax`,
    /// `subgroupShuffleXor`, and their sizes and indices): most devices but OpenGL ones. Where it
    /// can't, a pipeline whose program does is refused.
    pub subgroups: bool,
    /// The fewest and the most invocations a subgroup may have, as the adapter says.
    pub subgroup_sizes: [u32; 2],
}

/// The process's wgpu instances: one of the primary backends (Vulkan, Metal, Direct3D 12), and one
/// of OpenGL for a machine with none. The Vulkan loader isn't safe against instances made and
/// dropped on several threads at once (it crashed jess's tests in
/// `vkEnumerateInstanceExtensionProperties`), so every device opens through these.
static PRIMARY: OnceLock<wgpu::Instance> = OnceLock::new();
static FALLBACK: OnceLock<wgpu::Instance> = OnceLock::new();

/// Held while a device opens: OpenGL's contexts belong to a thread, and enumerating its adapters
/// from two threads at once fails in EGL with `BadAccess`.
static OPENING: Mutex<()> = Mutex::new(());

/// A device on OpenGL, and whether it was lost.
type SharedDevice = (Contained<wgpu::Device>, Contained<wgpu::Queue>, Arc<AtomicBool>);

/// The device every [`Gpu`] on OpenGL shares, plain and not. wgpu keeps a device's state in its
/// context, and every adapter on OpenGL shares the instance's one context, so two devices of their
/// own would draw with each other's state. One that was lost is replaced by the next to open.
static SHARED: Mutex<[Option<SharedDevice>; 2]> = Mutex::new([None, None]);

/// Runs `work`, which calls into wgpu before there is a device to lose, and makes an error of a panic
/// in it, as [`guarded`] does once there is one.
fn opening<T>(work: impl FnOnce() -> T) -> Result<T, GpuError> {
    let _entered = gate::enter();
    contain(work).map_err(|said| GpuError::Device(format!("the GPU library failed: {said}")))
}

/// The device `adapter` opens with `descriptor`: on OpenGL, the one every device shares.
fn request_device(
    adapter: &wgpu::Adapter,
    descriptor: &wgpu::DeviceDescriptor<'_>,
    plain: bool,
) -> Result<(Contained<wgpu::Device>, Contained<wgpu::Queue>), GpuError> {
    let request = || {
        block_on(adapter.request_device(descriptor))
            .map(|(device, queue)| (Contained::new(device), Contained::new(queue)))
            .map_err(|error| GpuError::Device(error.to_string()))
    };
    if adapter.get_info().backend != wgpu::Backend::Gl {
        return request();
    }
    let mut shared = SHARED.lock().unwrap_or_else(PoisonError::into_inner);
    let slot = &mut shared[usize::from(plain)];
    if let Some((device, queue, lost)) = slot.as_ref()
        && !lost.load(Ordering::Acquire)
    {
        let found = (Contained::new((**device).clone()), Contained::new((**queue).clone()));
        drop(shared);
        return Ok(found);
    }
    let (device, queue) = request()?;
    let lost = Arc::new(AtomicBool::new(false));
    let told = Arc::clone(&lost);
    device.set_device_lost_callback(move |_, _| told.store(true, Ordering::Release));
    *slot = Some((Contained::new((*device).clone()), Contained::new((*queue).clone()), lost));
    drop(shared);
    Ok((device, queue))
}

/// The process's instance in `held`, made of `backends` by whoever asks first.
///
/// Every adapter wgpu finds on OpenGL shares the instance's one context, which only one thread at a
/// time may make current, so one that may reach OpenGL keeps the [gate] from before it exists.
fn instance(held: &'static OnceLock<wgpu::Instance>, backends: wgpu::Backends) -> Result<&'static wgpu::Instance, GpuError> {
    if backends.contains(wgpu::Backends::GL) {
        gate::keep();
    }
    opening(|| {
        held.get_or_init(|| {
            let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle().with_env();
            descriptor.backends = backends;
            wgpu::Instance::new(descriptor)
        })
    })
}

/// The instances a device opens through, in turn, and the backends each reaches: the primary ones,
/// then OpenGL; or, where `named` says which (`WGPU_BACKEND` does), those alone.
fn instances(named: Option<wgpu::Backends>) -> Vec<(&'static OnceLock<wgpu::Instance>, wgpu::Backends)> {
    named.map_or_else(
        || vec![(&PRIMARY, wgpu::Backends::PRIMARY), (&FALLBACK, wgpu::Backends::GL)],
        |named| vec![(&PRIMARY, named)],
    )
}

/// Whether `adapter` multiplies 16×16 matrices of halves into floats, over subgroups no larger than
/// the 32 invocations such a program has.
fn multiplies_matrices(adapter: &wgpu::Adapter) -> bool {
    let needed = wgpu::Features::SHADER_F16 | wgpu::Features::EXPERIMENTAL_COOPERATIVE_MATRIX;
    let half = wgpu::CooperativeScalarType::F16;
    adapter.features().contains(needed)
        && adapter.get_info().subgroup_max_size <= 32
        && adapter.cooperative_matrix_properties().iter().any(|each| {
            (each.m_size, each.n_size, each.k_size) == (16, 16, 16)
                && each.ab_type == half
                && each.cr_type == wgpu::CooperativeScalarType::F32
        })
}

/// Whether this process has opened a device.
static OPENED: AtomicBool = AtomicBool::new(false);

/// Whether this process has opened a device.
///
/// One that leaves its objects to the process's exit frees them first if it has: a driver may still
/// be at work on threads of its own, and a process that exits with a device alive takes the driver
/// down under them (NVIDIA's compiler crashes).
#[must_use]
pub fn opened() -> bool {
    OPENED.load(Ordering::Acquire)
}

/// One adapter and the device opened on it.
pub struct Gpu {
    /// The process-wide instance the adapter was found through, which surfaces are made on.
    #[cfg_attr(not(feature = "window"), allow(dead_code))]
    instance: &'static wgpu::Instance,
    #[cfg_attr(not(feature = "window"), allow(dead_code))]
    adapter: Contained<wgpu::Adapter>,
    device: Contained<wgpu::Device>,
    queue: Contained<wgpu::Queue>,
    info: GpuInfo,
    /// The API wgpu reaches the device through, whose shader writer [`pipeline::compiles`] runs.
    backend: wgpu::Backend,
    /// Every bind group layout the device has made, by its entries.
    layouts: Mutex<HashMap<Vec<wgpu::BindGroupLayoutEntry>, Arc<pipeline::Layout>>>,
    /// The pipelines it compiled, by what they were compiled from.
    cache: Mutex<cache::Cache>,
    /// How many of each object it has alive.
    live: Arc<live::Live>,
    /// The changes waiting for the next commit.
    pending: Mutex<commit::Pending>,
    /// Held by a commit, and by whoever records a frame on another thread.
    frame: Mutex<()>,
    /// How many commits applied anything.
    commits: AtomicU64,
    /// The thread that loads files, once one is loaded.
    loader: Mutex<Option<load::Loader>>,
    /// The thread that compiles programs, once one is compiled.
    compiler: Mutex<Option<mpsc::Sender<Job>>>,
}

impl fmt::Debug for Gpu {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Gpu")
            .field("info", &self.info)
            .finish_non_exhaustive()
    }
}

impl Gpu {
    /// Opens a device on whatever adapter the machine has: a hardware one if there is one, else
    /// a software one, and of several hardware ones the one that draws the least power. Where that
    /// one opens no device, it is the next that does: the other hardware, then software, then
    /// OpenGL. Nothing is drawn to a window; everything is offscreen.
    ///
    /// # Errors
    ///
    /// No adapter at all, or none that opens a device.
    pub fn headless() -> Result<Gpu, GpuError> {
        Gpu::open(false, None, false, None)
    }

    /// As [`Gpu::headless`], on the adapter `power` prefers. One asked for by its power is that one
    /// or an error: where it opens no device, no other is tried, as [`Gpu::headless`] tries the rest.
    /// `None` asks for nothing.
    ///
    /// # Errors
    ///
    /// No adapter at all, or the preferred one opens no device.
    pub fn headless_with(power: impl Into<Option<Power>>) -> Result<Gpu, GpuError> {
        Gpu::open(false, power.into(), false, None)
    }

    /// As [`Gpu::headless_with`], with matrix multiplication where the adapter has it. wgpu calls
    /// that experimental: a program that reads or writes a matrix outside a buffer may do anything.
    ///
    /// # Errors
    ///
    /// As [`Gpu::headless_with`].
    pub fn headless_with_matrices(power: impl Into<Option<Power>>) -> Result<Gpu, GpuError> {
        Gpu::open(false, power.into(), true, None)
    }

    /// As [`Gpu::headless`], on the same adapter, with everything a device may lack left off: it
    /// times no pass, starts no indirect draw past instance 0, adds no base vertex to an index,
    /// clamps no depth bias, packs no halves, and keeps to WebGPU's default limits. Tests open it to meet, on any
    /// machine, what a script meets on a device that can't.
    ///
    /// # Errors
    ///
    /// As [`Gpu::headless`].
    #[doc(hidden)]
    pub fn headless_plain() -> Result<Gpu, GpuError> {
        Gpu::open(true, None, false, None)
    }

    /// As [`Gpu::headless`], for a device that will present to windows: where they would open on
    /// an X server that renders on another GPU than the low-power one, the device opens on that
    /// GPU instead. An X server presents a window through its own GPU, and a driver on another may
    /// fail to present to it at all: Mesa's Vulkan driver on an integrated GPU, beside an X server
    /// rendering on a discrete one, fails with `Surface::configure: Invalid surface`.
    ///
    /// Only an X server on Linux, with the `window` feature, reached by its local socket, and no
    /// Wayland compositor beside it, is asked; asking takes at most two seconds, all of it, and
    /// any GPU nothing else opens on is never touched. Where the answer is unknown, late, or names
    /// a GPU whose device won't open, this opens what [`Gpu::headless`] does. Wayland, Windows, and
    /// macOS present from any GPU, so nothing changes there.
    ///
    /// # Errors
    ///
    /// As [`Gpu::headless`].
    pub fn for_windows() -> Result<Gpu, GpuError> {
        // Asked before OPENING is taken, so an X server that is slow to answer stalls no one else.
        let display = display::x11_render_device();
        Gpu::open(false, None, false, display.as_ref())
    }

    /// As [`Gpu::for_windows`], with matrix multiplication where the adapter has it, as
    /// [`Gpu::headless_with_matrices`] says.
    ///
    /// # Errors
    ///
    /// As [`Gpu::headless`].
    pub fn for_windows_with_matrices() -> Result<Gpu, GpuError> {
        let display = display::x11_render_device();
        Gpu::open(false, None, true, display.as_ref())
    }

    /// A device on whatever adapter the machine has that `asked` prefers, with what it offers of
    /// what jess uses, or none of it for a `plain` one. Where no power is asked for it is the
    /// low-power one, moved to the hardware adapter at `display` if it opens there, or any other that
    /// opens a device where that one doesn't. `display` is given only then. `matrices` asks for
    /// matrix multiplication where the adapter it opens on has it.
    #[allow(clippy::too_many_lines)] // One device, opened in order.
    fn open(
        plain: bool,
        asked: Option<Power>,
        matrices: bool,
        display: Option<&select::PciAddress>,
    ) -> Result<Gpu, GpuError> {
        #[cfg(test)]
        if cfg!(windows) {
            turn::take();
        }
        let power = asked.unwrap_or_default();
        let wanted = if plain {
            wgpu::Features::empty()
        } else {
            wgpu::Features::TIMESTAMP_QUERY | wgpu::Features::INDIRECT_FIRST_INSTANCE | wgpu::Features::SUBGROUP
        };
        let _opening = OPENING.lock().unwrap_or_else(PoisonError::into_inner);
        let mut candidates = candidates(power);
        let found = candidates.next().ok_or(GpuError::NoAdapter)?;
        // Only a primary backend's hardware adapter has an address; OpenGL's and a software one don't.
        let (preferred, reported) = match display {
            Some(display) if found.hardware => opening(|| at_display(&found, display)).unwrap_or_default(),
            _ => (None, None),
        };
        let others = candidates.take(if asked.is_none() { usize::MAX } else { 0 });
        let select::Chosen {
            adapter: Found { instance, adapter, .. },
            device: opened,
            place,
        } = select::open_preferred(found, preferred, others, |found| {
            opening(|| open_device(&found.adapter, wanted, plain, matrices))?
        })?;
        let OpenedDevice {
            device,
            queue,
            features,
            matrices: has_matrices,
        } = opened;
        let (adapter_info, limits, downlevel) = opening(|| {
            // An error no scope catches would panic in wgpu's default handler; every call here opens a
            // scope, so this only ever sees what slips past one, and drops it rather than abort.
            device.on_uncaptured_error(Arc::new(|_| {}));
            (
                adapter.get_info(),
                device.limits(),
                adapter.get_downlevel_capabilities().flags,
            )
        })?;
        let subgroup_sizes = [adapter_info.subgroup_min_size, adapter_info.subgroup_max_size];
        let info = GpuInfo {
            name: adapter_info.name,
            backend: backend_name(adapter_info.backend),
            kind: device_kind(adapter_info.device_type),
            power: match place {
                select::Place::Preferred => reported,
                select::Place::Original => Some(power),
                select::Place::Other => None,
            },
            display: place == select::Place::Preferred,
            max_texture_size: limits.max_texture_dimension_2d,
            max_texture_layers: limits.max_texture_array_layers,
            max_buffer_size: limits.max_buffer_size,
            max_storage_binding: limits.max_storage_buffer_binding_size,
            max_storage_buffers: limits
                .max_storage_buffers_per_shader_stage
                // Each frequency may have a uniform buffer too.
                .min(
                    limits
                        .max_buffers_and_acceleration_structures_per_shader_stage
                        .saturating_sub(3),
                )
                // And a group holds so many bindings, its uniform buffer among them.
                .min(limits.max_bindings_per_bind_group.saturating_sub(1)),
            storage_offset_alignment: limits.min_storage_buffer_offset_alignment,
            max_workgroups: limits.max_compute_workgroups_per_dimension,
            workgroup_memory: limits.max_compute_workgroup_storage_size,
            timestamps: features.contains(wgpu::Features::TIMESTAMP_QUERY),
            indirect_first_instance: features.contains(wgpu::Features::INDIRECT_FIRST_INSTANCE),
            base_vertex: !plain && downlevel.contains(wgpu::DownlevelFlags::BASE_VERTEX),
            depth_bias_clamp: !plain && downlevel.contains(wgpu::DownlevelFlags::DEPTH_BIAS_CLAMP),
            packed_halves: !plain && downlevel.contains(wgpu::DownlevelFlags::SHADER_F16_IN_F32),
            matrices: has_matrices,
            matrices_asked: matrices,
            subgroups: features.contains(wgpu::Features::SUBGROUP),
            subgroup_sizes,
        };
        OPENED.store(true, Ordering::Release);
        Ok(Gpu {
            instance,
            adapter,
            device,
            queue,
            info,
            backend: adapter_info.backend,
            layouts: Mutex::default(),
            cache: Mutex::default(),
            live: Arc::default(),
            pending: Mutex::default(),
            frame: Mutex::default(),
            commits: AtomicU64::new(0),
            loader: Mutex::default(),
            compiler: Mutex::default(),
        })
    }

    /// How many bytes its live buffers and textures hold: what was asked of the GPU, not what a
    /// driver spends on it.
    #[must_use]
    pub fn memory(&self) -> LiveBytes {
        self.live.bytes()
    }

    /// How many buffers, textures, samplers, bind groups, and pipelines it has alive: what was
    /// made on it and not yet dropped.
    #[must_use]
    pub fn live(&self) -> LiveCounts {
        self.live.counts()
    }

    /// How many buffers, textures, samplers, bind groups, and pipelines were ever made on it,
    /// dropped or not. What grows every frame of a scene that doesn't change is churn.
    #[must_use]
    pub fn made(&self) -> LiveCounts {
        self.live.made()
    }

    /// The adapter this runs on, and what it allows.
    #[must_use]
    pub fn info(&self) -> &GpuInfo {
        &self.info
    }

    /// Runs `work` inside error scopes for validation, memory and the driver's own failures,
    /// turning what they catch into a [`GpuError::Backend`].
    fn checked<T>(&self, work: impl FnOnce() -> T) -> Result<T, GpuError> {
        checked_on(&self.device, work)
    }

    /// Copies `size` bytes of `source` from `offset` into a buffer the CPU can read, and reads it.
    pub(crate) fn read_back(
        &self,
        size: u64,
        copy: impl FnOnce(&mut wgpu::CommandEncoder, &wgpu::Buffer),
    ) -> Result<Vec<u8>, GpuError> {
        self.read_later(size, None, copy)?.into_bytes()
    }
}

/// Runs `work` as [`Gpu::checked`] does, on `device`.
fn checked_on<T>(device: &wgpu::Device, work: impl FnOnce() -> T) -> Result<T, GpuError> {
    let (value, caught) = guarded(device, || {
        let memory = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);
        // A driver that can't compile what wgpu wrote for it says so as an internal error.
        let internal = device.push_error_scope(wgpu::ErrorFilter::Internal);
        let value = work();
        let internal = block_on(internal.pop());
        let validation = block_on(validation.pop());
        let memory = block_on(memory.pop());
        (value, validation.or(internal).or(memory))
    })?;
    if let Some(error) = caught {
        return Err(GpuError::Backend(error.to_string()));
    }
    Ok(value)
}

/// Runs `work`, which calls into wgpu, and makes an error of a panic in it: one that got as far as
/// Luau would end the process. What wgpu was in the middle of is unknown then, so the device is
/// given up, and what is asked of it afterwards fails.
fn guarded<T>(device: &wgpu::Device, work: impl FnOnce() -> T) -> Result<T, GpuError> {
    let _entered = gate::enter();
    contain(work).map_err(|said| {
        // A second panic says nothing the first didn't.
        drop(contain(|| device.destroy()));
        GpuError::Backend(format!("the GPU library failed, and the device is lost: {said}"))
    })
}

/// The stack a program is compiled on. naga and drivers go down a call or more per block inside a
/// block, and a thread a script runs on may have far less than the main one.
const STACK: usize = 16 * 1024 * 1024;

/// Work for a device's compile thread.
type Job = Box<dyn FnOnce() + Send>;

impl Gpu {
    /// Runs `work` on the device's compile thread, which has a stack of [`STACK`] bytes, and waits
    /// for it: a stack that overflows ends the process, and nothing catches it. The thread is made
    /// once and kept, since wgpu and drivers keep things for every thread that compiles, and ends
    /// once the device is dropped.
    fn compiled<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> Result<T, GpuError> + Send + 'static,
    ) -> Result<T, GpuError> {
        let (answer, answered) = mpsc::sync_channel(1);
        let job: Job = Box::new(move || {
            let result = contain(work).unwrap_or_else(|said| Err(GpuError::Backend(format!("compiling failed: {said}"))));
            drop(answer.send(result));
        });
        let mut compiler = self.compiler.lock().unwrap_or_else(PoisonError::into_inner);
        let thread = match &*compiler {
            Some(thread) => thread.clone(),
            None => compiler.insert(compile_thread()?).clone(),
        };
        drop(compiler);
        thread
            .send(job)
            .map_err(|_| GpuError::Backend("compiling failed: the thread that compiles has ended".to_owned()))?;
        answered
            .recv()
            .unwrap_or_else(|_| Err(GpuError::Backend("compiling failed: it gave no answer".to_owned())))
    }
}

/// A thread of [`STACK`] bytes that runs each job sent to it, until nothing can send another.
fn compile_thread() -> Result<mpsc::Sender<Job>, GpuError> {
    let (sender, jobs) = mpsc::channel::<Job>();
    std::thread::Builder::new()
        .name("jess-gpu-compile".to_owned())
        .stack_size(STACK)
        .spawn(move || {
            for job in jobs {
                job();
            }
        })
        .map_err(|error| GpuError::Backend(format!("no thread to compile on: {error}")))?;
    Ok(sender)
}

/// Asks `device` what the GPU has finished, and runs what waited for it: whether that is everything.
///
/// Nothing here ever asks wgpu to wait. It waits holding a lock, for all that was ever submitted,
/// and whoever submits or frees anything meanwhile waits with it.
fn polled(device: &wgpu::Device) -> Result<bool, GpuError> {
    guarded(device, || device.poll(wgpu::PollType::Poll))?
        .map(|status| status.is_queue_empty())
        .map_err(|error| GpuError::Backend(error.to_string()))
}

/// What `jess.gpu` calls the API wgpu reaches an adapter through.
fn backend_name(backend: wgpu::Backend) -> &'static str {
    match backend {
        wgpu::Backend::Vulkan => "vulkan",
        wgpu::Backend::Metal => "metal",
        wgpu::Backend::Dx12 => "dx12",
        wgpu::Backend::Gl => "gl",
        wgpu::Backend::BrowserWebGpu => "webgpu",
        wgpu::Backend::Noop => "none",
    }
}

fn device_kind(device_type: wgpu::DeviceType) -> DeviceKind {
    match device_type {
        wgpu::DeviceType::DiscreteGpu => DeviceKind::Discrete,
        wgpu::DeviceType::IntegratedGpu => DeviceKind::Integrated,
        wgpu::DeviceType::VirtualGpu => DeviceKind::Virtual,
        wgpu::DeviceType::Cpu => DeviceKind::Cpu,
        wgpu::DeviceType::Other => DeviceKind::Other,
    }
}

/// A device opened on an adapter, and what it was opened with.
struct OpenedDevice {
    device: Contained<wgpu::Device>,
    queue: Contained<wgpu::Queue>,
    features: wgpu::Features,
    /// Whether it multiplies matrices: it was asked to, and its adapter does.
    matrices: bool,
}

/// Opens a device on `adapter` with what it offers of `wanted`, of matrices where `matrices` asks
/// for them, and of the limits jess uses, or with WebGPU's defaults alone for a `plain` one.
fn open_device(
    adapter: &wgpu::Adapter,
    wanted: wgpu::Features,
    plain: bool,
    matrices: bool,
) -> Result<OpenedDevice, GpuError> {
    let matrices = matrices && multiplies_matrices(adapter);
    let wanted = if matrices {
        wanted | wgpu::Features::SHADER_F16 | wgpu::Features::EXPERIMENTAL_COOPERATIVE_MATRIX
    } else {
        wanted
    };
    let features = adapter.features() & wanted;
    // Named limits rather than everything the adapter offers: only what holds a large tensor, and
    // what a workgroup shares, grows, and nothing about drawing changes from one machine to the
    // next.
    let mut required_limits = wgpu::Limits::default();
    if !plain {
        let offered = adapter.limits();
        let wanted = &mut required_limits;
        wanted.max_buffer_size = wanted.max_buffer_size.max(offered.max_buffer_size);
        wanted.max_storage_buffer_binding_size = wanted
            .max_storage_buffer_binding_size
            .max(offered.max_storage_buffer_binding_size);
        wanted.max_storage_buffers_per_shader_stage = wanted
            .max_storage_buffers_per_shader_stage
            .max(offered.max_storage_buffers_per_shader_stage);
        wanted.max_compute_workgroup_storage_size = wanted
            .max_compute_workgroup_storage_size
            .max(offered.max_compute_workgroup_storage_size);
        // wgpu counts a stage's buffers of every kind against this too.
        wanted.max_buffers_and_acceleration_structures_per_shader_stage = wanted
            .max_buffers_and_acceleration_structures_per_shader_stage
            .max(offered.max_buffers_and_acceleration_structures_per_shader_stage);
    }
    let descriptor = wgpu::DeviceDescriptor {
        required_features: features,
        required_limits,
        experimental_features: if matrices {
            // SAFETY: wgpu asks only that whoever enables these knows they may have bugs. A
            // script asks for them by name, and the documentation says what it accepts.
            unsafe { wgpu::ExperimentalFeatures::enabled() }
        } else {
            wgpu::ExperimentalFeatures::disabled()
        },
        ..wgpu::DeviceDescriptor::default()
    };
    let (device, queue) = request_device(adapter, &descriptor, plain)?;
    Ok(OpenedDevice {
        device,
        queue,
        features,
        matrices,
    })
}

/// An adapter a device may open on.
struct Found {
    instance: &'static wgpu::Instance,
    adapter: Contained<wgpu::Adapter>,
    key: select::AdapterKey,
    /// Whether it is hardware a primary backend reaches.
    hardware: bool,
}

impl Found {
    fn new(instance: &'static wgpu::Instance, adapter: wgpu::Adapter) -> Found {
        let info = adapter.get_info();
        Found {
            instance,
            adapter: Contained::new(adapter),
            key: key(&info),
            hardware: info.backend != wgpu::Backend::Gl && info.device_type != wgpu::DeviceType::Cpu,
        }
    }
}

/// Every adapter once, the one `power` prefers first: of each instance in turn, the one wgpu chooses,
/// and the rest, software last. Each is looked for only when it is asked for.
fn candidates(power: Power) -> impl Iterator<Item = Found> {
    let chosen = move |instance: &'static wgpu::Instance| {
        let options = wgpu::RequestAdapterOptions {
            power_preference: match power {
                Power::Low => wgpu::PowerPreference::LowPower,
                Power::High => wgpu::PowerPreference::HighPerformance,
            },
            force_fallback_adapter: false,
            compatible_surface: None,
            ..Default::default()
        };
        opening(|| {
            let adapter = block_on(instance.request_adapter(&options)).ok()?;
            Some(Found::new(instance, adapter))
        })
        .ok()
        .flatten()
    };
    let rest = move |instance: &'static wgpu::Instance| {
        opening(|| {
            let mut adapters = block_on(instance.enumerate_adapters(wgpu::Backends::all()));
            adapters.sort_by_key(|adapter| select::rank(power, device_kind(adapter.get_info().device_type)));
            let found = adapters.into_iter().map(|adapter| Found::new(instance, adapter));
            found.collect::<Vec<_>>()
        })
        .unwrap_or_default()
    };
    let mut seen = Vec::new();
    instances(wgpu::Backends::from_env())
        .into_iter()
        .filter_map(|(held, backends)| instance(held, backends).ok())
        .flat_map(move |instance| {
            let chosen = std::iter::once_with(move || chosen(instance)).flatten();
            chosen.chain(std::iter::once_with(move || rest(instance)).flatten())
        })
        .filter(move |found| {
            let new = !seen.contains(&found.key);
            if new {
                seen.push(found.key.clone());
            }
            new
        })
}

/// What tells `info`'s adapter from another.
fn key(info: &wgpu::AdapterInfo) -> select::AdapterKey {
    let backend = backend_name(info.backend);
    select::PciAddress::parse(&info.device_pci_bus_id).map_or_else(
        || select::AdapterKey::Described {
            backend,
            vendor: info.vendor,
            device: info.device,
            name: info.name.clone(),
            kind: device_kind(info.device_type),
        },
        |address| select::AdapterKey::Pci { backend, address },
    )
}

/// The adapter at `display`, where it isn't `low`, the low-power one, and the preference that
/// chooses it here, if either does.
fn at_display(low: &Found, display: &select::PciAddress) -> (Option<Found>, Option<Power>) {
    let instance = low.instance;
    let mut adapters = block_on(instance.enumerate_adapters(wgpu::Backends::all()));
    let keys: Vec<_> = adapters.iter().map(|adapter| key(&adapter.get_info())).collect();
    let Some(index) = select::display_candidate(display, &low.key, &keys) else {
        return (None, None);
    };
    let options = wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        force_fallback_adapter: false,
        compatible_surface: None,
        ..Default::default()
    };
    let high = block_on(instance.request_adapter(&options))
        .ok()
        .map(|high| key(&high.get_info()));
    let reported = select::reported(&keys[index], &low.key, high.as_ref());
    (Some(Found::new(instance, adapters.swap_remove(index))), reported)
}

fn block_on<T>(future: impl Future<Output = T>) -> T {
    pollster::block_on(future)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs the test `name` of `module` again in a process of its own, with `variables` set, so that
    /// what it changes for a whole process changes nothing for the other tests. True in that process,
    /// where the test goes on.
    pub(super) fn alone(module: &str, name: &str, variables: &[(&str, &str)]) -> bool {
        const ALONE: &str = "JESS_TEST_ALONE";
        if std::env::var(ALONE).as_deref() == Ok(name) {
            return true;
        }
        let (_, module) = module.split_once("::").unwrap();
        let run = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &format!("{module}::{name}"), "--nocapture"])
            .env(ALONE, name)
            .envs(variables.iter().copied())
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&run.stdout).into_owned() + &String::from_utf8_lossy(&run.stderr);
        assert!(run.status.success() && said.contains("1 passed"), "{said}");
        eprint!("{said}");
        false
    }

    #[test]
    fn a_panic_in_the_library_is_an_error_and_loses_the_device() {
        let Ok(gpu) = Gpu::headless() else {
            eprintln!("SKIPPED a_panic_in_the_library: no wgpu adapter on this machine");
            return;
        };
        let failed = gpu.checked(|| panic!("a library's panic")).unwrap_err();
        assert_eq!(
            failed.to_string(),
            "the GPU refused it: the GPU library failed, and the device is lost: a library's panic"
        );
        let buffer = gpu.buffer(16, BufferUsage::STORAGE);
        assert!(buffer.and_then(|buffer| gpu.read_buffer(&buffer, 0, 16)).is_err());
    }

    /// What a panic carries that panics itself when it is freed.
    struct Carried;

    impl Drop for Carried {
        fn drop(&mut self) {
            panic!("freeing what a panic carried");
        }
    }

    fn fails<T>() -> T {
        std::panic::panic_any(Carried)
    }

    #[test]
    fn a_panic_that_panics_again_goes_no_further_wherever_wgpu_is_called() {
        let Err(opened) = opening(fails::<()>) else {
            panic!("opening a device");
        };
        assert_eq!(
            opened.to_string(),
            GpuError::Device("the GPU library failed: it gave no reason".to_owned()).to_string()
        );
        let Ok(gpu) = Gpu::headless() else {
            eprintln!("SKIPPED a_panic_that_panics_again: no wgpu adapter on this machine");
            return;
        };
        let compiling = gpu.compiled(fails::<Result<(), GpuError>>).unwrap_err();
        assert_eq!(
            compiling.to_string(),
            "the GPU refused it: compiling failed: it gave no reason"
        );
        // The thread that compiles outlives it, and so does the device.
        assert_eq!(gpu.compiled(|| Ok(1)), Ok(1));
        drop(Contained::new(Carried));
        assert!(gpu.checked(fails::<()>).is_err());
        let buffer = gpu.buffer(16, BufferUsage::STORAGE);
        let read = buffer.and_then(|buffer| gpu.read_buffer(&buffer, 0, 16));
        assert!(read.is_err(), "the device is lost");
    }

    #[test]
    fn every_adapter_is_a_candidate_once_and_the_one_a_device_opens_on_the_first() {
        const NAME: &str = "every_adapter_is_a_candidate_once_and_the_one_a_device_opens_on_the_first";
        // Looking at every adapter reaches OpenGL's, which keeps the gate.
        if !alone(module_path!(), NAME, &[]) {
            return;
        }
        let _opening = OPENING.lock().unwrap_or_else(PoisonError::into_inner);
        for power in [Power::Low, Power::High] {
            let found: Vec<Found> = candidates(power).collect();
            let Some(first) = found.first() else {
                eprintln!("SKIPPED every_adapter_is_a_candidate: no wgpu adapter on this machine");
                return;
            };
            assert_eq!(candidates(power).next().map(|found| found.key), Some(first.key.clone()));
            for (index, one) in found.iter().enumerate() {
                assert!(found[..index].iter().all(|other| other.key != one.key), "{:?}", one.key);
            }
        }
    }

    #[test]
    fn the_environments_backends_are_the_only_ones_a_device_opens_through() {
        let reached =
            |named| -> Vec<wgpu::Backends> { instances(named).into_iter().map(|(_, backends)| backends).collect() };
        assert_eq!(reached(None), [wgpu::Backends::PRIMARY, wgpu::Backends::GL]);
        for named in [
            wgpu::Backends::GL,
            wgpu::Backends::VULKAN,
            wgpu::Backends::VULKAN | wgpu::Backends::GL,
        ] {
            assert_eq!(reached(Some(named)), [named]);
        }
    }

    /// The environment is read once a process.
    #[test]
    fn a_device_the_environment_puts_on_opengl_keeps_the_gate() {
        const NAME: &str = "a_device_the_environment_puts_on_opengl_keeps_the_gate";
        if !alone(module_path!(), NAME, &[("WGPU_BACKEND", "gl")]) {
            return;
        }
        match Gpu::headless() {
            Ok(gpu) => {
                assert_eq!(gpu.info().backend, "gl");
                let buffer = gpu.buffer(16, BufferUsage::STORAGE).unwrap();
                assert_eq!(gpu.read_buffer(&buffer, 0, 16).unwrap(), [0; 16]);
            }
            Err(problem) => eprintln!("SKIPPED the device on OpenGL: {problem}"),
        }
        assert!(gate::kept(), "before anything of OpenGL's is reached");
    }

    #[test]
    fn a_device_goes_in_the_middle_of_its_loads_and_compiles() {
        use std::fmt::Write as _;

        let file = std::env::current_exe().unwrap();
        for round in 0..8 {
            let Ok(gpu) = Gpu::headless() else {
                eprintln!("SKIPPED a_device_goes: no wgpu adapter on this machine");
                return;
            };
            let gpu = Arc::new(gpu);
            let size = LOAD_CHUNK * 2;
            let buffer = Arc::new(gpu.buffer(size, BufferUsage::STORAGE).unwrap());
            let held = std::fs::metadata(&file).unwrap().len() / 4 * 4;
            let loads: Vec<_> = (0..3)
                .map(|_| {
                    let file = std::fs::File::open(&file).unwrap();
                    gpu.load_file(&buffer, 0, file, 0, size.min(held)).unwrap()
                })
                .collect();
            let compiling = Arc::clone(&gpu);
            let thread = std::thread::spawn(move || {
                let mut source = String::new();
                write!(source, "@compute @workgroup_size({}) fn main() {{}}", round + 1).unwrap();
                let device = (*compiling.device).clone();
                compiling.compiled(move || {
                    checked_on(&device, || {
                        drop(device.create_shader_module(wgpu::ShaderModuleDescriptor {
                            label: None,
                            source: wgpu::ShaderSource::Wgsl(source.into()),
                        }));
                    })
                })
            });
            drop(buffer);
            // On some rounds the script's loads go first, on the others the device.
            if round % 2 == 0 {
                drop(loads);
                drop(gpu);
            } else {
                drop(gpu);
                for load in loads {
                    assert!(load.wait().is_ok() || load.poll().is_err());
                }
            }
            thread.join().unwrap().unwrap();
        }
    }

    #[test]
    fn a_program_the_compiler_panics_on_is_an_error() {
        // naga 30 writes the store before what its own statement computes.
        let source = "enable f16; enable wgpu_cooperative_matrix;
            @group(0) @binding(0) var<storage, read_write> to: array<f32>;
            @compute @workgroup_size(32) fn main() {
                var sum = coop_mat16x16<f32, C>();
                var place = 4u;
                coopStore(sum, &to[place], place);
            }";
        #[cfg(any(windows, target_os = "linux", target_os = "android"))]
        {
            let failed = pipeline::compiles(source, true, wgpu::Backend::Vulkan)
                .unwrap_err()
                .to_string();
            assert!(
                failed.starts_with("the GPU refused it: the GPU library can't compile the program: "),
                "{failed}"
            );
        }
        // Only a writer panics, so a backend with none has nothing to panic.
        pipeline::compiles(source, true, wgpu::Backend::Noop).unwrap();
    }

    #[test]
    fn a_program_is_written_for_the_backend_the_device_is_on() {
        let program = "enable f16;
            @group(0) @binding(0) var<storage, read_write> to: array<u32>;
            var<workgroup> kept: array<f16, 64>;
            @compute @workgroup_size(64) fn main(@builtin(local_invocation_index) at: u32) {
                kept[at] = f16(at);
                workgroupBarrier();
                if at < 32u && kept[at + 1u] > 0h { to[at] = pack2x16float(vec2(f32(kept[at]))); }
            }
            @vertex fn vertex(@builtin(vertex_index) at: u32) -> @builtin(position) vec4<f32> {
                return vec4(f32(at), 0.0, 0.0, 1.0);
            }
            @fragment fn fragment() -> @location(0) vec4<f32> { return vec4(1.0); }";
        let backends = [
            wgpu::Backend::Vulkan,
            wgpu::Backend::Dx12,
            wgpu::Backend::Metal,
            wgpu::Backend::Gl,
            wgpu::Backend::Noop,
        ];
        for backend in backends {
            let given = pipeline::compiles(program, true, backend);
            assert!(matches!(given, Ok(wgpu::ShaderSource::Wgsl(_))), "{backend:?}");
        }
    }

    #[test]
    fn a_program_is_given_parsed_where_every_device_takes_it_and_as_text_elsewhere() {
        let parsed = |source: &str, packed| {
            let given = pipeline::compiles(source, packed, wgpu::Backend::Vulkan).unwrap();
            matches!(given, wgpu::ShaderSource::Naga(_))
        };
        let plain = "@compute @workgroup_size(1) fn main() {}";
        let halves = "@group(0) @binding(0) var<storage, read_write> to: array<vec2<f32>>;
            @compute @workgroup_size(1) fn main() { to[0] = unpack2x16float(arrayLength(&to)); }";
        let special = "enable f16; @compute @workgroup_size(1) fn main() { var half = 1h; half += 1h; }";
        assert!(parsed(plain, false));
        assert!(parsed(halves, true));
        assert!(!parsed(halves, false));
        assert!(!parsed(special, true));
        assert!(!parsed("not a program", true));
    }
}
