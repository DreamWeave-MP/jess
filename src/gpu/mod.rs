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
//! error scope, so a mistake wgpu catches is a [`GpuError`] too, never a panic.

#![warn(missing_docs)]

mod bind;
mod buffer;
mod cache;
mod commit;
mod compute;
mod display;
mod draw_set;
mod live;
mod pass;
mod pipeline;
mod plan;
mod read;
mod sampler;
mod select;
#[cfg(feature = "window")]
mod surface;
mod texture;

use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

pub use bind::{BindGroup, Binding};
pub use buffer::{Buffer, BufferUsage};
pub use cache::PipelineStats;
pub use commit::{BYTES, CHANGES, Room};
pub use compute::ComputePipeline;
pub use draw_set::{DrawRange, DrawSet, DrawSetDesc, DrawSets};
pub use live::{LiveBytes, LiveCounts};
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
    /// preference chooses here, since wgpu's preferences only sort adapters.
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
    /// The most workgroups a dispatch may have on one axis.
    pub max_workgroups: u32,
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

/// An instance of `backends`, unless `WGPU_BACKEND` names others.
fn instance(backends: wgpu::Backends) -> wgpu::Instance {
    let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
    descriptor.backends = backends;
    wgpu::Instance::new(descriptor.with_env())
}

/// One adapter and the device opened on it.
pub struct Gpu {
    /// The process-wide instance the adapter was found through, which surfaces are made on.
    #[cfg_attr(not(feature = "window"), allow(dead_code))]
    instance: &'static wgpu::Instance,
    #[cfg_attr(not(feature = "window"), allow(dead_code))]
    adapter: wgpu::Adapter,
    device: wgpu::Device,
    queue: wgpu::Queue,
    info: GpuInfo,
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
    /// a software one, and of several hardware ones the one that draws the least power. Nothing
    /// is drawn to a window; everything is offscreen.
    ///
    /// # Errors
    ///
    /// No adapter at all, or one that opens no device.
    pub fn headless() -> Result<Gpu, GpuError> {
        Gpu::open(false, Power::Low, None)
    }

    /// As [`Gpu::headless`], on the adapter `power` prefers.
    ///
    /// # Errors
    ///
    /// As [`Gpu::headless`].
    pub fn headless_with(power: Power) -> Result<Gpu, GpuError> {
        Gpu::open(false, power, None)
    }

    /// As [`Gpu::headless`], on the same adapter, with everything a device may lack left off: it
    /// times no pass, starts no indirect draw past instance 0, adds no base vertex to an index,
    /// and clamps no depth bias. Tests open it to meet, on any machine, what a script meets on a device that can't.
    ///
    /// # Errors
    ///
    /// As [`Gpu::headless`].
    #[doc(hidden)]
    pub fn headless_plain() -> Result<Gpu, GpuError> {
        Gpu::open(true, Power::Low, None)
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
        Gpu::open(false, Power::Low, display.as_ref())
    }

    /// A device on whatever adapter the machine has that `power` prefers, with what it offers of
    /// what jess uses, or none of it for a `plain` one, moved to the hardware adapter at `display`
    /// if it opens there. `display` is given only with low power.
    fn open(plain: bool, power: Power, display: Option<&select::PciAddress>) -> Result<Gpu, GpuError> {
        let wanted = if plain {
            wgpu::Features::empty()
        } else {
            wgpu::Features::TIMESTAMP_QUERY | wgpu::Features::INDIRECT_FIRST_INSTANCE
        };
        let _opening = OPENING.lock().unwrap_or_else(PoisonError::into_inner);
        let (instance, adapter, hardware) = find(power).ok_or(GpuError::NoAdapter)?;
        // Only a primary backend's hardware adapter has an address; OpenGL's and a software one don't.
        let (preferred, reported) = match display {
            Some(display) if hardware => at_display(instance, &adapter, display),
            _ => (None, None),
        };
        let chosen = select::open_preferred(adapter, preferred, |adapter| {
            let features = adapter.features() & wanted;
            let descriptor = wgpu::DeviceDescriptor {
                required_features: features,
                ..wgpu::DeviceDescriptor::default()
            };
            block_on(adapter.request_device(&descriptor)).map(|opened| (opened, features))
        })
        .map_err(|error| GpuError::Device(error.to_string()))?;
        let select::Chosen {
            adapter,
            device: ((device, queue), features),
            moved,
        } = chosen;
        // An error no scope catches would panic in wgpu's default handler; every call here opens a
        // scope, so this only ever sees what slips past one, and drops it rather than abort.
        device.on_uncaptured_error(Arc::new(|_| {}));
        let adapter_info = adapter.get_info();
        let limits = device.limits();
        let info = GpuInfo {
            name: adapter_info.name,
            backend: backend_name(adapter_info.backend),
            kind: device_kind(adapter_info.device_type),
            power: if moved { reported } else { Some(power) },
            display: moved,
            max_texture_size: limits.max_texture_dimension_2d,
            max_texture_layers: limits.max_texture_array_layers,
            max_buffer_size: limits.max_buffer_size,
            max_workgroups: limits.max_compute_workgroups_per_dimension,
            timestamps: features.contains(wgpu::Features::TIMESTAMP_QUERY),
            indirect_first_instance: features.contains(wgpu::Features::INDIRECT_FIRST_INSTANCE),
            base_vertex: !plain
                && adapter
                    .get_downlevel_capabilities()
                    .flags
                    .contains(wgpu::DownlevelFlags::BASE_VERTEX),
            depth_bias_clamp: !plain
                && adapter
                    .get_downlevel_capabilities()
                    .flags
                    .contains(wgpu::DownlevelFlags::DEPTH_BIAS_CLAMP),
        };
        Ok(Gpu {
            instance,
            adapter,
            device,
            queue,
            info,
            layouts: Mutex::default(),
            cache: Mutex::default(),
            live: Arc::default(),
            pending: Mutex::default(),
            frame: Mutex::default(),
            commits: AtomicU64::new(0),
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

    /// Runs `work` inside error scopes for validation and memory, turning what they catch into a
    /// [`GpuError::Backend`].
    fn checked<T>(&self, work: impl FnOnce() -> T) -> Result<T, GpuError> {
        let memory = self.device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        let validation = self.device.push_error_scope(wgpu::ErrorFilter::Validation);
        let value = work();
        let caught = block_on(validation.pop()).or_else(|| block_on(memory.pop()));
        if let Some(error) = caught {
            return Err(GpuError::Backend(error.to_string()));
        }
        Ok(value)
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

/// The adapter `power` prefers, and its instance: a primary backend's hardware one where there is
/// one (`true`), else a software or OpenGL one.
fn find(power: Power) -> Option<(&'static wgpu::Instance, wgpu::Adapter, bool)> {
    for (instance, backends) in [(&PRIMARY, wgpu::Backends::PRIMARY), (&FALLBACK, wgpu::Backends::GL)] {
        let instance: &'static wgpu::Instance = instance.get_or_init(|| self::instance(backends));
        for force_fallback_adapter in [false, true] {
            let options = wgpu::RequestAdapterOptions {
                power_preference: match power {
                    Power::Low => wgpu::PowerPreference::LowPower,
                    Power::High => wgpu::PowerPreference::HighPerformance,
                },
                force_fallback_adapter,
                compatible_surface: None,
                ..Default::default()
            };
            if let Ok(adapter) = block_on(instance.request_adapter(&options)) {
                let hardware = backends == wgpu::Backends::PRIMARY && !force_fallback_adapter;
                return Some((instance, adapter, hardware));
            }
        }
    }
    None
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

/// The adapter of `instance`'s at `display`, where it isn't `low`, the low-power one, and the
/// preference that chooses it here, if either does.
fn at_display(
    instance: &wgpu::Instance,
    low: &wgpu::Adapter,
    display: &select::PciAddress,
) -> (Option<wgpu::Adapter>, Option<Power>) {
    let low = key(&low.get_info());
    let mut adapters = block_on(instance.enumerate_adapters(wgpu::Backends::all()));
    let keys: Vec<_> = adapters.iter().map(|adapter| key(&adapter.get_info())).collect();
    let Some(index) = select::display_candidate(display, &low, &keys) else {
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
    let reported = select::reported(&keys[index], &low, high.as_ref());
    (Some(adapters.swap_remove(index)), reported)
}

fn block_on<T>(future: impl Future<Output = T>) -> T {
    pollster::block_on(future)
}
