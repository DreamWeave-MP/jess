//! The device handle: the runtime's one GPU, opened when a script first asks for it.
//!
//! Under a script domain that carries a [`SharedDevice`], the device is the domain's: opened once,
//! by whichever generation asks first, and handed to every later one, so a restart reloads code
//! without reopening the GPU. What a generation made on it (buffers, textures, pipelines, draw
//! sets) is its own, and goes when its runtime does.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Mutex, PoisonError};

use l3i::bind::{Call, StackResults};
use l3i::extension::{ExtensionDescriptor, TagPolicy};
use l3i::stack::{Scope, ValueView};
use l3i::userdata::{Owned, Userdata};

use super::pipeline::options;
use super::resources::shown;
use crate::gpu::{DrawSets, Gpu, GpuInfo, Power};
use crate::lua::{error, push_table};

/// The GPU a runtime opened, shared by every handle to it, and the draw sets made on it.
#[derive(Clone, Debug)]
pub struct LuaGpuDevice {
    pub(crate) gpu: Arc<Gpu>,
    pub(crate) sets: Arc<DrawSets>,
    /// Whether the runtime's plan grants reading files: what a load asks outside any domain.
    pub(crate) reads: bool,
}

// SAFETY: an `Rc` to plain Rust state; the destructor never touches the Lua API.
unsafe impl Userdata for LuaGpuDevice {
    const NAME: &'static str = "jess.gpu.Device";
}

/// What a script asks of the device.
#[derive(Clone, Copy, Debug, Default)]
pub struct Wanted {
    /// The adapter to prefer, if it says.
    pub power: Option<Power>,
    /// Whether it multiplies matrices where the adapter does, if it says.
    pub matrices: Option<bool>,
}

impl Wanted {
    /// A new device: on the adapter `power` prefers where a script asks for one, exactly as on any
    /// other; else, for a script that may open `windows`, where they can be presented
    /// ([`Gpu::for_windows`]); else the low-power one, without asking any display
    /// ([`Gpu::headless`]). Only a script that asks for no power gets a device on another adapter
    /// where that one opens none.
    fn open(self, windows: bool) -> Result<Gpu, crate::gpu::GpuError> {
        match (self.power, self.matrices == Some(true)) {
            (None, false) if windows => Gpu::for_windows(),
            (None, true) if windows => Gpu::for_windows_with_matrices(),
            (power, false) => Gpu::headless_with(power),
            (power, true) => Gpu::headless_with_matrices(power),
        }
    }
}

/// The GPU a script domain's generations share: the service a host's domain carries, opened by
/// the first `jess.gpu.device()` of any generation.
#[derive(Debug, Default)]
pub struct SharedDevice(Mutex<Option<Arc<Gpu>>>);

impl SharedDevice {
    /// The domain's device, opened now as `wanted` asks if no generation has opened it yet, where
    /// [`Wanted::open`] says for a generation that may open `windows` and one that may not. Once it
    /// is open, whichever adapter it is on is the one every generation gets.
    ///
    /// # Errors
    ///
    /// As [`Gpu::headless`].
    pub fn device(&self, wanted: Wanted, windows: bool) -> Result<Arc<Gpu>, crate::gpu::GpuError> {
        let mut shared = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(gpu) = &*shared {
            return Ok(Arc::clone(gpu));
        }
        let gpu = Arc::new(wanted.open(windows)?);
        *shared = Some(Arc::clone(&gpu));
        drop(shared);
        Ok(gpu)
    }

    /// The device, if a generation opened it.
    #[must_use]
    pub fn opened(&self) -> Option<Arc<Gpu>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

/// The device a runtime opened, once it has.
#[derive(Clone, Debug, Default)]
pub struct Opened(Rc<RefCell<Option<LuaGpuDevice>>>);

impl Opened {
    /// The runtime's device, opened on the first call as `wanted` asks, where [`Wanted::open`] says
    /// for a script that may open `windows` and one that may not: the domain's, under a domain that
    /// shares one, and the runtime's own otherwise. Its draw sets are the runtime's either way.
    /// `reads` says whether the runtime's plan grants reading files. Asking an open device for
    /// another adapter than it answers to is an error, not a quiet second best.
    pub fn device(&self, wanted: Wanted, windows: bool, reads: bool) -> l3i::Result<Owned<LuaGpuDevice>> {
        let mut opened = self.0.borrow_mut();
        if let Some(device) = &*opened {
            return same(device.gpu.info(), wanted).map(|()| Owned(device.clone()));
        }
        let gpu = crate::runtime::service::<SharedDevice>()
            .map_or_else(|| wanted.open(windows).map(Arc::new), |shared| shared.device(wanted, windows))
            .map_err(|problem| error(format!("jess.gpu.device: {problem}")))?;
        // A domain's device may have been opened by an earlier generation, on another adapter.
        same(gpu.info(), wanted)?;
        let device = LuaGpuDevice {
            gpu,
            sets: Arc::new(DrawSets::new()),
            reads,
        };
        *opened = Some(device.clone());
        Ok(Owned(device))
    }
}

/// What `jess.gpu.device`'s options ask for: `{ power = 'low' | 'high', matrices = boolean }`.
pub fn wanted(call: &Call<'_>, given: Option<ValueView<'_>>) -> l3i::Result<Wanted> {
    const FUNCTION: &str = "jess.gpu.device";
    let Some(given) = given.filter(|given| !given.is_nil()) else {
        return Ok(Wanted::default());
    };
    call.with_frame(|frame| {
        let fields = options(frame, FUNCTION, "its argument", given, &["power", "matrices"])?;
        let matrices = fields.raw_get(frame, "matrices")?;
        if !matrices.is_nil() && !matrices.is_boolean() {
            return Err(error(format!("{FUNCTION}: matrices is a boolean, not {}", shown(matrices))));
        }
        let matrices = matrices.is_boolean().then(|| matrices.read::<bool>()).transpose()?;
        let power = fields.raw_get(frame, "power")?;
        if power.is_nil() {
            return Ok(Wanted { power: None, matrices });
        }
        let name = if power.is_string() { power.read::<&str>().ok() } else { None };
        name.and_then(Power::named)
            .map(|power| Wanted {
                power: Some(power),
                matrices,
            })
            .ok_or_else(|| error(format!("{FUNCTION}: power is 'low' or 'high', not {}", shown(power))))
    })
}

/// Whether the device `info` describes is one `wanted` asks for: nothing asked is always so, and
/// asking for a power is so only where the device answers to that one. Every generation of a domain
/// checks the one device's info, so each gets the same answer.
fn same(info: &GpuInfo, wanted: Wanted) -> l3i::Result<()> {
    if let Some(matrices) = wanted.matrices
        && matrices != info.matrices_asked
    {
        return Err(error(format!(
            "jess.gpu.device: the device is already open {} matrices, so it can't be {} them: ask on the first \
             call, before anything opens it",
            if matrices { "without" } else { "with" },
            if matrices { "with" } else { "without" },
        )));
    }
    let Some(power) = wanted.power else {
        return Ok(());
    };
    match info.power {
        Some(open) if open == power => Ok(()),
        Some(open) => Err(error(format!(
            "jess.gpu.device: the device is already open on the {}-power adapter ({}), so it can't be {}-power: \
             ask for power on the first call, before anything opens it",
            open.name(),
            info.name,
            power.name()
        ))),
        None => Err(error(format!(
            "jess.gpu.device: the device is already open on {} ({}), which isn't the {}-power adapter: ask for \
             power on the first call, before anything opens it",
            if info.display {
                "the GPU the X server renders on"
            } else {
                "another adapter, since the low-power one opened no device"
            },
            info.name,
            power.name()
        ))),
    }
}

/// `device.memory`: the bytes its live buffers and textures hold.
fn memory(this: &LuaGpuDevice, call: &Call<'_>) -> l3i::Result<StackResults> {
    let held = this.gpu.memory();
    push_table(call, 0, 2, |frame, table| {
        // A device holds far fewer than 2^53 bytes.
        #[allow(clippy::cast_precision_loss)]
        {
            table.raw_set_value(frame, "buffers", &(held.buffers as f64))?;
            table.raw_set_value(frame, "textures", &(held.textures as f64))
        }
    })?;
    Ok(StackResults)
}

/// `device.limits`: the largest textures, buffers, and dispatches the device takes.
fn limits(this: &LuaGpuDevice, call: &Call<'_>) -> l3i::Result<StackResults> {
    let info = this.gpu.info();
    push_table(call, 0, 10, |frame, table| {
        table.raw_set_value(frame, "leastSubgroup", &f64::from(info.subgroup_sizes[0]))?;
        table.raw_set_value(frame, "mostSubgroup", &f64::from(info.subgroup_sizes[1]))?;
        table.raw_set_value(frame, "textureSize", &f64::from(info.max_texture_size))?;
        table.raw_set_value(frame, "textureLayers", &f64::from(info.max_texture_layers))?;
        // Buffer sizes are far below 2^53: a Luau number holds them exactly.
        #[allow(clippy::cast_precision_loss)]
        {
            table.raw_set_value(frame, "bufferSize", &(info.max_buffer_size as f64))?;
            table.raw_set_value(frame, "storageBindingSize", &(info.max_storage_binding as f64))?;
        }
        table.raw_set_value(frame, "storageBuffers", &f64::from(info.max_storage_buffers))?;
        table.raw_set_value(frame, "storageOffsetAlignment", &f64::from(info.storage_offset_alignment))?;
        table.raw_set_value(frame, "workgroupMemory", &f64::from(info.workgroup_memory))?;
        table.raw_set_value(frame, "workgroups", &f64::from(info.max_workgroups))
    })?;
    Ok(StackResults)
}

/// Declares the device type, the resources it makes, and its pipelines.
#[allow(clippy::too_many_lines)] // One property after another.
pub fn describe(d: &mut ExtensionDescriptor) {
    let mut device = d.userdata::<LuaGpuDevice>(LuaGpuDevice::NAME);
    device
        .tag(TagPolicy::Never)
        .doc("The GPU a script draws and computes with: an adapter and the device jess opened on it.");
    device
        .getter("name", |this: &LuaGpuDevice| this.gpu.info().name.clone())
        .untyped();
    device
        .getter("backend", |this: &LuaGpuDevice| this.gpu.info().backend)
        .untyped();
    device
        .getter("kind", |this: &LuaGpuDevice| this.gpu.info().kind.name())
        .untyped();
    device
        .getter("power", |this: &LuaGpuDevice| this.gpu.info().power.map(Power::name))
        .untyped();
    device
        .getter("display", |this: &LuaGpuDevice| this.gpu.info().display)
        .untyped();
    device.getter("limits", limits).untyped();
    device
        .getter("timestamps", |this: &LuaGpuDevice| this.gpu.info().timestamps)
        .untyped();
    device
        .getter("indirectFirstInstance", |this: &LuaGpuDevice| {
            this.gpu.info().indirect_first_instance
        })
        .untyped();
    device
        .getter("baseVertex", |this: &LuaGpuDevice| this.gpu.info().base_vertex)
        .untyped();
    device
        .getter("depthBiasClamp", |this: &LuaGpuDevice| this.gpu.info().depth_bias_clamp)
        .untyped();
    device
        .getter("packedHalves", |this: &LuaGpuDevice| this.gpu.info().packed_halves)
        .untyped();
    device
        .getter("matrices", |this: &LuaGpuDevice| this.gpu.info().matrices)
        .untyped();
    device
        .getter("subgroups", |this: &LuaGpuDevice| this.gpu.info().subgroups)
        .untyped();
    device
        .getter("live", |this: &LuaGpuDevice, call: &Call<'_>| counts(call, this.gpu.live()))
        .untyped();
    device
        .getter("made", |this: &LuaGpuDevice, call: &Call<'_>| counts(call, this.gpu.made()))
        .untyped();
    device.getter("memory", memory).untyped();
    device
        .method("commit", |this: &LuaGpuDevice| -> l3i::Result<bool> {
            this.gpu
                .commit()
                .map_err(|problem| super::pipeline::gpu_error("GpuDevice:commit", &problem))
        })
        .untyped();
    device
        .getter("room", |this: &LuaGpuDevice, call: &Call<'_>| -> l3i::Result<StackResults> {
            let room = this.gpu.room();
            let loads = u32::try_from(this.gpu.room_for_loads()).unwrap_or(u32::MAX);
            push_table(call, 0, 3, |frame, table| {
                table.raw_set_value(frame, "loads", &f64::from(loads))?;
                // The room left is at most a few hundred million: well below 2^53.
                #[allow(clippy::cast_precision_loss)]
                {
                    table.raw_set_value(frame, "changes", &(room.changes as f64))?;
                    table.raw_set_value(frame, "bytes", &(room.bytes as f64))
                }
            })?;
            Ok(StackResults)
        })
        .untyped();
    device
        .getter(
            "pipelines",
            |this: &LuaGpuDevice, call: &Call<'_>| -> l3i::Result<StackResults> {
                let stats = this.gpu.pipeline_stats();
                push_table(call, 0, 2, |frame, table| {
                    // Counts of compilations stay far below 2^53.
                    #[allow(clippy::cast_precision_loss)]
                    table.raw_set_value(frame, "compiled", &(stats.compiled as f64))?;
                    #[allow(clippy::cast_precision_loss)]
                    table.raw_set_value(frame, "reused", &(stats.reused as f64))
                })?;
                Ok(StackResults)
            },
        )
        .untyped();
    super::resources::device_methods(&mut device);
    super::pipeline::device_methods(&mut device);
    super::draw_set::device_methods(&mut device);
    super::plan::device_methods(&mut device);
    crate::lua::plan::metamethod(&mut device, "__tostring", |this: &LuaGpuDevice| {
        let info = this.gpu.info();
        format!("GpuDevice({}, {})", info.name, info.backend)
    });
    super::resources::describe(d);
    super::pipeline::describe(d);
    super::draw_set::describe(d);
    super::plan::describe(d);
    #[cfg(feature = "window")]
    super::window::describe(d);
}

/// `{ buffers, textures, samplers, bindGroups, pipelines }` of `counts`.
fn counts(call: &Call<'_>, counts: crate::gpu::LiveCounts) -> l3i::Result<StackResults> {
    push_table(call, 0, 5, |frame, table| {
        // Counts of objects stay far below 2^53.
        #[allow(clippy::cast_precision_loss)]
        for (name, count) in [
            ("buffers", counts.buffers),
            ("textures", counts.textures),
            ("samplers", counts.samplers),
            ("bindGroups", counts.bind_groups),
            ("pipelines", counts.pipelines),
        ] {
            table.raw_set_value(frame, name, &(count as f64))?;
        }
        Ok(())
    })?;
    Ok(StackResults)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gpu::DeviceKind;

    fn info(power: Option<Power>, display: bool) -> GpuInfo {
        GpuInfo {
            name: "adapter".to_owned(),
            backend: "vulkan",
            kind: DeviceKind::Discrete,
            power,
            display,
            max_texture_size: 1,
            max_texture_layers: 1,
            max_buffer_size: 1,
            max_storage_binding: 1,
            max_storage_buffers: 1,
            storage_offset_alignment: 1,
            max_workgroups: 1,
            workgroup_memory: 1,
            timestamps: false,
            indirect_first_instance: false,
            base_vertex: false,
            depth_bias_clamp: false,
            packed_halves: false,
            matrices: false,
            matrices_asked: false,
            subgroups: false,
            subgroup_sizes: [0, 0],
        }
    }

    fn asked(power: Power) -> Wanted {
        Wanted {
            power: Some(power),
            matrices: None,
        }
    }

    /// A device answers to exactly the power it reports: unasked, it is always the one; asked, only
    /// where it reports that power, however it came to be on its adapter.
    #[test]
    fn a_device_is_asked_for_only_by_the_power_it_reports() {
        let opened = [
            (info(Some(Power::Low), false), "opened as asked, or low power unasked"),
            (info(Some(Power::High), false), "opened as asked for high power"),
            (
                info(Some(Power::High), true),
                "moved to the display's GPU, which high power chooses",
            ),
            (
                info(Some(Power::Low), true),
                "moved to the display's GPU, which low power chooses",
            ),
            (info(None, true), "moved to the display's GPU, which neither chooses"),
            (info(None, false), "opened where the low-power adapter opened no device"),
        ];
        for (info, how) in &opened {
            assert!(same(info, Wanted::default()).is_ok(), "{how}: unasked");
            for power in [Power::Low, Power::High] {
                let answered = same(info, asked(power));
                assert_eq!(answered.is_ok(), info.power == Some(power), "{how}: {}", power.name());
            }
        }
        let refused = same(&info(None, true), asked(Power::Low)).unwrap_err().to_string();
        assert!(refused.contains("the GPU the X server renders on (adapter)"), "{refused}");
        let refused = same(&info(None, false), asked(Power::Low)).unwrap_err().to_string();
        assert!(refused.contains("the low-power one opened no device (adapter)"), "{refused}");
        let refused = same(&info(Some(Power::High), true), asked(Power::Low))
            .unwrap_err()
            .to_string();
        assert!(
            refused.contains("already open on the high-power adapter (adapter)"),
            "{refused}"
        );
    }
}
