//! Render pipelines: a shader program and its fixed-function state, with the bind group and vertex
//! buffer layouts its declarations need, every one from the program's own layout.

use std::num::NonZeroU64;
use std::sync::{Arc, PoisonError};

use super::contained::Contained;
use super::live::{Kind, Token};
use super::texture::raw_format;
use super::{Compare, Gpu, GpuError, checked_on};
use crate::render::{SampleKind, TextureFormat};
use crate::shader::layout::{GroupLayout, MAX_STREAMS, VertexBufferLayout};
use crate::shader::wgsl::{self, FRAGMENT_ENTRY_POINT, VERTEX_ENTRY_POINT, WgslModule};
use crate::shader::{Access, Frequency, Program, ResourceId, ResourceKind, Scalar, StorageId, Type};
use wgpu::naga;

/// How a pipeline assembles vertices into primitives.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Topology {
    /// Each three vertices a triangle.
    #[default]
    Triangles,
    /// Each vertex and the two before it a triangle.
    TriangleStrip,
    /// Each two vertices a line.
    Lines,
    /// Each vertex and the one before it a line.
    LineStrip,
    /// Each vertex a point.
    Points,
}

/// Which triangles a pipeline throws away by the way they face.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Cull {
    /// None.
    #[default]
    None,
    /// The ones facing the camera.
    Front,
    /// The ones facing away.
    Back,
}

/// How a color output combines with what its target holds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Blend {
    /// It replaces it.
    #[default]
    Replace,
    /// Over it, by the output's alpha.
    Alpha,
    /// Over it, by alpha, the output's color already multiplied by it.
    Premultiplied,
    /// Added to it.
    Additive,
}

/// A color target a pipeline draws into, by location.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ColorState {
    /// The target's format.
    pub format: TextureFormat,
    /// How the output combines with what the target holds.
    pub blend: Blend,
}

impl ColorState {
    /// A target of `format` the output replaces.
    #[must_use]
    pub fn new(format: TextureFormat) -> ColorState {
        ColorState {
            format,
            blend: Blend::Replace,
        }
    }
}

/// The depth target a pipeline tests against, and whether it writes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DepthState {
    /// The target's depth format.
    pub format: TextureFormat,
    /// When a fragment passes: compared with what the target holds.
    pub compare: Compare,
    /// Whether a passing fragment writes its depth.
    pub write: bool,
    /// What is added to a triangle's depth before the test.
    pub bias: DepthBias,
}

/// What a pipeline adds to a triangle's depth before the depth test: what keeps a surface from
/// shadowing itself in a shadow map, and lets one of two coplanar surfaces win.
#[derive(Clone, Copy, Debug, Default)]
pub struct DepthBias {
    /// How many of the depth format's smallest steps are added.
    pub constant: i32,
    /// How many times the triangle's depth slope is added.
    pub slope_scale: f32,
    /// The most the two may add: above 0, a limit on a bias that moves a depth further; below 0,
    /// on one that brings it nearer; 0 for no limit. Anything else needs a device with [`depth_bias_clamp`](super::GpuInfo::depth_bias_clamp).
    pub clamp: f32,
}

impl DepthBias {
    /// Whether it moves any depth.
    #[must_use]
    pub fn is_enabled(&self) -> bool {
        self.constant != 0 || self.slope_scale != 0.0
    }

    /// Its numbers as a pipeline cache's key holds them: bit for bit, a zero of either sign the
    /// same zero.
    fn key(self) -> (i32, u32, u32) {
        let bits = |value: f32| if value == 0.0 { 0 } else { value.to_bits() };
        (self.constant, bits(self.slope_scale), bits(self.clamp))
    }
}

impl PartialEq for DepthBias {
    fn eq(&self, other: &DepthBias) -> bool {
        self.key() == other.key()
    }
}

impl Eq for DepthBias {}

impl std::hash::Hash for DepthBias {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.key().hash(state);
    }
}

/// Everything about a pipeline besides its program.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct PipelineState {
    /// How vertices assemble into primitives.
    pub topology: Topology,
    /// Which triangles are thrown away.
    pub cull: Cull,
    /// Whether a triangle whose vertices run clockwise faces the camera; by default
    /// counter-clockwise ones do.
    pub clockwise: bool,
    /// The color targets, one per fragment output, by location.
    pub colors: Vec<ColorState>,
    /// The depth target, if there is one.
    pub depth: Option<DepthState>,
    /// Whether it draws into multisampled targets, 4 samples a texel.
    pub multisampled: bool,
    /// Whether the alpha of color output 0 becomes how many of a texel's samples a fragment
    /// covers: cut-out edges antialiased without sorting or blending. Only for a `multisampled`
    /// pipeline.
    pub alpha_to_coverage: bool,
}

impl PipelineState {
    /// Samples a texel of the targets it draws into.
    #[must_use]
    pub fn samples(&self) -> u32 {
        if self.multisampled { 4 } else { 1 }
    }
}

/// One binding of a group, as a program declares it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Slot {
    /// The uniform block, of so many bytes.
    Uniform(u64),
    /// A texture or sampler.
    Resource(ResourceId, ResourceKind),
    /// A storage buffer, so many bytes an element.
    Storage(StorageId, Access, u32),
}

/// What one frequency's group binds, and its layout, if it binds anything.
#[derive(Debug)]
pub struct Group {
    pub(crate) frequency: Frequency,
    /// Each binding number, what is declared there, and its name.
    pub(crate) slots: Vec<(u32, Slot, String)>,
    /// The layout, shared with every group on the device laid out alike.
    pub(crate) layout: Option<Arc<Layout>>,
}

impl Group {
    /// The layout's wgpu object, for a pipeline layout.
    pub(crate) fn raw_layout(&self) -> Option<&wgpu::BindGroupLayout> {
        self.layout.as_deref().map(|layout| &*layout.raw)
    }
}

/// A bind group layout. A device makes one per distinct layout, so groups laid out alike share it
/// and a bind group made for one binds for all of them.
#[derive(Debug)]
pub struct Layout {
    pub(crate) raw: Contained<wgpu::BindGroupLayout>,
}

/// A program ready to draw, with its fixed-function state.
#[derive(Debug)]
pub struct RenderPipeline {
    pub(crate) raw: Contained<wgpu::RenderPipeline>,
    pub(crate) groups: [Group; 3],
    state: PipelineState,
    /// The bytes per vertex and per instance; 0 for a rate without attributes.
    pub(crate) strides: [u32; 2],
    /// The bytes per vertex of each stream; 0 for one nothing was declared into.
    pub(crate) stream_strides: Box<[u32]>,
    /// Whether its device adds a base vertex to an index.
    pub(crate) base_vertex: bool,
    _live: Token,
}

impl RenderPipeline {
    /// Its fixed-function state.
    #[must_use]
    pub fn state(&self) -> &PipelineState {
        &self.state
    }
}

impl Gpu {
    /// The pipeline that draws with `program` and `state`. The program's layout gives every
    /// binding and vertex attribute; `state` must have a color target per fragment output, each
    /// of a format the output fits.
    ///
    /// # Errors
    ///
    /// A compute program, a program that doesn't validate, color targets that don't fit the
    /// outputs, or a depth state without a depth format.
    pub fn render_pipeline(&self, program: &Program, state: &PipelineState) -> Result<RenderPipeline, GpuError> {
        if program.workgroup_size().is_some() {
            return Err(GpuError::Invalid(
                "a compute program draws nothing: make it a compute pipeline".to_owned(),
            ));
        }
        let module = wgsl::lower(program).map_err(|errors| invalid_program(&errors))?;
        self.render_pipeline_of(program, &module, state)
    }

    /// The pipeline of `program`, lowered to `module`, drawing with `state`.
    pub(crate) fn render_pipeline_of(
        &self,
        program: &Program,
        module: &WgslModule,
        state: &PipelineState,
    ) -> Result<RenderPipeline, GpuError> {
        check_targets(&module.outputs, state)?;
        check_coverage(state)?;
        check_bias(state, self.info.depth_bias_clamp)?;
        let groups = self.groups(program, &module.layout.groups, wgpu::ShaderStages::VERTEX_FRAGMENT)?;
        if module.layout.streams.len() > MAX_STREAMS {
            return Err(GpuError::Invalid(format!(
                "the program reads {} streams, and a draw binds {MAX_STREAMS} at most beside its vertices and instances",
                module.layout.streams.len()
            )));
        }
        let attributes: Vec<Vec<wgpu::VertexAttribute>> = module.layout.buffers().map(vertex_attributes).collect();
        // Every stream advances with the vertices, as the first buffer does.
        let steps = [wgpu::VertexStepMode::Vertex, wgpu::VertexStepMode::Instance]
            .into_iter()
            .chain(std::iter::repeat(wgpu::VertexStepMode::Vertex));
        let buffers: Vec<Option<(u64, wgpu::VertexStepMode, Vec<wgpu::VertexAttribute>)>> = module
            .layout
            .buffers()
            .zip(steps)
            .zip(attributes)
            .map(|((buffer, step_mode), attributes)| {
                (!attributes.is_empty()).then_some((u64::from(buffer.stride), step_mode, attributes))
            })
            .collect();
        let targets = targets(state);
        let primitive = primitive(state);
        let depth_stencil = depth_stencil(state);
        let multisample = wgpu::MultisampleState {
            count: state.samples(),
            alpha_to_coverage_enabled: state.alpha_to_coverage,
            ..Default::default()
        };
        let device = (*self.device).clone();
        let layouts: Vec<Option<wgpu::BindGroupLayout>> = groups.iter().map(|group| group.raw_layout().cloned()).collect();
        let source = module.source.clone();
        let (packed, backend) = (self.info.packed_halves, self.backend);
        let raw = self.compiled(move || {
            let source = compiles(&source, packed, backend)?;
            checked_on(&device, || {
                let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: None, source });
                let layouts: Vec<Option<&wgpu::BindGroupLayout>> = layouts.iter().map(Option::as_ref).collect();
                let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                    label: None,
                    bind_group_layouts: &layouts,
                    immediate_size: 0,
                });
                let buffers: Vec<Option<wgpu::VertexBufferLayout<'_>>> = buffers
                    .iter()
                    .map(|buffer| {
                        buffer
                            .as_ref()
                            .map(|(array_stride, step_mode, attributes)| wgpu::VertexBufferLayout {
                                array_stride: *array_stride,
                                step_mode: *step_mode,
                                attributes,
                            })
                    })
                    .collect();
                device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                    label: None,
                    layout: Some(&layout),
                    vertex: wgpu::VertexState {
                        module: &shader,
                        entry_point: Some(VERTEX_ENTRY_POINT),
                        compilation_options: wgpu::PipelineCompilationOptions::default(),
                        buffers: &buffers,
                    },
                    primitive,
                    depth_stencil,
                    multisample,
                    fragment: Some(wgpu::FragmentState {
                        module: &shader,
                        entry_point: Some(FRAGMENT_ENTRY_POINT),
                        compilation_options: wgpu::PipelineCompilationOptions::default(),
                        targets: &targets,
                    }),
                    multiview_mask: None,
                    cache: None,
                })
            })
        })?;
        Ok(RenderPipeline {
            raw: Contained::new(raw),
            groups,
            state: state.clone(),
            strides: module.layout.vertex_buffers.each_ref().map(|buffer| buffer.stride),
            stream_strides: module.layout.streams.iter().map(|buffer| buffer.stride).collect(),
            base_vertex: self.info.base_vertex,
            _live: self.live.token(Kind::Pipeline),
        })
    }

    /// Each frequency's group: what the program binds there, and the layout of it, visible to
    /// `stages`.
    pub(crate) fn groups(
        &self,
        program: &Program,
        layouts: &[GroupLayout; 3],
        stages: wgpu::ShaderStages,
    ) -> Result<[Group; 3], GpuError> {
        if !self.info.packed_halves
            && let Some(function) = program.packs_halves()
        {
            return Err(GpuError::Invalid(format!(
                "the program calls {}, and this device packs no halves: it reports packedHalves as false",
                function.name()
            )));
        }
        if !self.info.subgroups && program.uses_subgroups() {
            return Err(GpuError::Invalid(
                "the program works over subgroups, and this device doesn't: it reports subgroups as false".to_owned(),
            ));
        }
        if !self.info.matrices && program.multiplies_matrices() {
            return Err(GpuError::Invalid(
                "the program multiplies matrices, and this device doesn't: it reports matrices as false".to_owned(),
            ));
        }
        if program.multiplies_matrices()
            && let Some(size) = program.workgroup_size()
            && !size.iter().product::<u32>().is_multiple_of(32)
        {
            return Err(GpuError::Invalid(format!(
                "the program multiplies matrices in workgroups of {}: expected a multiple of 32",
                size.iter().product::<u32>()
            )));
        }
        let shared = program.shared_bytes();
        let limit = self.info.workgroup_memory;
        if shared > limit {
            return Err(GpuError::Invalid(format!(
                "the program shares {shared} bytes a workgroup: the device takes at most {limit}, its workgroupMemory limit"
            )));
        }
        let storage: usize = layouts.iter().map(|layout| layout.storage.len()).sum();
        let limit = self.info.max_storage_buffers;
        if storage > limit as usize {
            return Err(GpuError::Invalid(format!(
                "the program binds {storage} storage buffers: the device takes at most {limit}, its storageBuffers limit"
            )));
        }
        let mut groups = Vec::with_capacity(3);
        for layout in layouts {
            let mut slots = Vec::new();
            if let Some(block) = &layout.uniform {
                slots.push((0, Slot::Uniform(u64::from(block.size)), String::new()));
            }
            for binding in &layout.resources {
                let resource = &program.resources()[binding.resource.index()];
                let slot = Slot::Resource(binding.resource, resource.kind);
                slots.push((binding.binding, slot, resource.name.clone()));
            }
            for binding in &layout.storage {
                let buffer = &program.storage_buffers()[binding.storage.index()];
                let slot = Slot::Storage(binding.storage, buffer.access, binding.stride);
                slots.push((binding.binding, slot, buffer.name.clone()));
            }
            let most = self.device.limits().max_bindings_per_bind_group;
            if let Some((binding, ..)) = slots.iter().find(|(binding, ..)| *binding >= most) {
                return Err(GpuError::Invalid(format!(
                    "the program's {} group has a binding {binding}: the device takes at most {most} in a group",
                    layout.frequency
                )));
            }
            let entries: Vec<wgpu::BindGroupLayoutEntry> = slots
                .iter()
                .map(|(binding, slot, _)| {
                    let mut entry = layout_entry(*binding, *slot, stages);
                    if let (Slot::Storage(storage, ..), wgpu::BindingType::Buffer { min_binding_size, .. }) =
                        (slot, &mut entry.ty)
                    {
                        *min_binding_size = NonZeroU64::new(program.matrix_bytes(*storage));
                    }
                    entry
                })
                .collect();
            let shared = if entries.is_empty() {
                None
            } else {
                Some(self.layout(entries)?)
            };
            groups.push(Group {
                frequency: layout.frequency,
                slots,
                layout: shared,
            });
        }
        Ok(groups.try_into().unwrap_or_else(|_| unreachable!("a group per frequency")))
    }

    /// The device's layout of `entries`, made the first time it is asked for.
    fn layout(&self, entries: Vec<wgpu::BindGroupLayoutEntry>) -> Result<Arc<Layout>, GpuError> {
        let mut layouts = self.layouts.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(layout) = layouts.get(&entries) {
            return Ok(layout.clone());
        }
        let raw = self.checked(|| {
            self.device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: None,
                entries: &entries,
            })
        })?;
        let layout = Arc::new(Layout {
            raw: Contained::new(raw),
        });
        layouts.insert(entries, layout.clone());
        drop(layouts);
        Ok(layout)
    }
}

/// Compiles `source` as wgpu will through `backend`, so that a program its shader writer panics on
/// is an error here: where nothing of the device's is half done, and the device is as good as
/// before. What it refuses without panicking is left for wgpu to refuse. The compiler the writer's
/// text is then handed to (a driver's, DXC, Metal's) is under [`guarded`](super::guarded) alone.
///
/// Gives what wgpu is to make the program of: what was parsed, if every device takes it (`packed`
/// says the device unpacks halves), and otherwise the text. wgpu has no text to show beside what it
/// refuses of a parsed program, and panics looking for it, so it is given none it might refuse.
pub fn compiles(source: &str, packed: bool, backend: wgpu::Backend) -> Result<wgpu::ShaderSource<'_>, GpuError> {
    std::panic::catch_unwind(|| {
        use naga::front;
        use naga::valid::{Capabilities, ValidationFlags, Validator};
        let text = || wgpu::ShaderSource::Wgsl(source.into());
        let Ok(module) = front::wgsl::parse_str(source) else {
            return text();
        };
        let mut common = Capabilities::empty();
        common.set(Capabilities::SHADER_FLOAT16_IN_FLOAT32, packed);
        let plain = Validator::new(ValidationFlags::all(), common).validate(&module).ok();
        let anywhere = plain.is_some();
        let Some(info) = plain.or_else(|| {
            Validator::new(ValidationFlags::all(), Capabilities::all())
                .validate(&module)
                .ok()
        }) else {
            return text();
        };
        written(&module, &info, backend);
        if anywhere {
            wgpu::ShaderSource::Naga(std::borrow::Cow::Owned(module))
        } else {
            text()
        }
    })
    .map_err(|payload| {
        GpuError::Backend(format!(
            "the GPU library can't compile the program: {}",
            super::said(&*payload)
        ))
    })
}

/// Writes `module` in the language wgpu hands `backend`'s compiler, for what the writer panics on.
/// The options are wgpu's where they decide what is written, and the most permissive where they
/// only decide what is refused, which is wgpu's to refuse. A backend this build of wgpu has no
/// writer for is not reached.
#[cfg_attr(target_family = "wasm", allow(unused_variables))]
fn written(module: &naga::Module, info: &naga::valid::ModuleInfo, backend: wgpu::Backend) {
    #[cfg(not(target_family = "wasm"))]
    use naga::back;
    match backend {
        #[cfg(any(windows, target_os = "linux", target_os = "android"))]
        wgpu::Backend::Vulkan => {
            let options = back::spv::Options {
                lang_version: (1, 6),
                ..Default::default()
            };
            drop(back::spv::write_vec(module, info, &options, None));
        }
        #[cfg(windows)]
        wgpu::Backend::Dx12 => {
            let options = back::hlsl::Options {
                shader_model: back::hlsl::ShaderModel::V6_9,
                ..Default::default()
            };
            let (mut text, every) = (String::new(), back::hlsl::PipelineOptions::default());
            drop(back::hlsl::Writer::new(&mut text, &options, &every).write(module, info, None));
        }
        #[cfg(any(windows, target_os = "linux", target_os = "android"))]
        wgpu::Backend::Gl => {
            // GLSL has one entry point a program, so wgpu writes one at a time.
            let options = back::glsl::Options::default();
            for entry in &module.entry_points {
                let pipeline = back::glsl::PipelineOptions {
                    shader_stage: entry.stage,
                    entry_point: entry.name.clone(),
                    multiview: None,
                };
                let policies = naga::proc::BoundsCheckPolicies::default();
                let writer = back::glsl::Writer::new(String::new(), module, info, &options, &pipeline, policies);
                drop(writer.and_then(|mut writer| writer.write()));
            }
        }
        #[cfg(target_vendor = "apple")]
        wgpu::Backend::Metal => {
            let options = back::msl::Options {
                lang_version: (3, 0),
                ..Default::default()
            };
            drop(back::msl::write_string(
                module,
                info,
                &options,
                &back::msl::PipelineOptions::default(),
            ));
        }
        _ => {}
    }
}

/// A program that didn't validate, as one error listing every problem.
pub fn invalid_program(errors: &[crate::shader::ValidationError]) -> GpuError {
    let problems: Vec<String> = errors.iter().map(ToString::to_string).collect();
    GpuError::Invalid(format!("the shader program is invalid: {}", problems.join("; ")))
}

/// Whether each color target fits the output at its location, and the depth state is depth.
fn check_targets(outputs: &[Type], state: &PipelineState) -> Result<(), GpuError> {
    if outputs.len() != state.colors.len() {
        return Err(GpuError::Invalid(format!(
            "the program writes {} color outputs, and the pipeline has {} color targets: expected one per output",
            outputs.len(),
            state.colors.len()
        )));
    }
    for (location, (output, color)) in outputs.iter().zip(&state.colors).enumerate() {
        let format = color.format;
        let fits = match format.sample_kind() {
            SampleKind::Float | SampleKind::UnfilterableFloat => output.scalar() == Scalar::Float,
            SampleKind::Uint => output.scalar() == Scalar::UInt,
            SampleKind::Sint => output.scalar() == Scalar::Int,
            SampleKind::Depth => false,
        };
        if !fits || output.components() < format.channels() {
            return Err(GpuError::Invalid(format!(
                "color output {location} is a {output}, which a {format} target can't hold: expected {} of {} \
                 channels or more",
                match format.sample_kind() {
                    SampleKind::Uint => "a UInt or UInt vector",
                    SampleKind::Sint => "an Int or Int vector",
                    SampleKind::Depth => "no depth format",
                    _ => "a Float or float vector",
                },
                format.channels()
            )));
        }
        if color.blend != Blend::Replace && (format.is_uint() || format.is_sint()) {
            return Err(GpuError::Invalid(format!(
                "color target {location} blends, and a {format} target can't: integers only replace"
            )));
        }
    }
    if let Some(depth) = state.depth
        && !depth.format.is_depth()
    {
        return Err(GpuError::Invalid(format!(
            "the depth target is {}: expected a depth format",
            depth.format
        )));
    }
    Ok(())
}

/// Whether alpha-to-coverage, if asked for, has samples to cover and an alpha to read.
fn check_coverage(state: &PipelineState) -> Result<(), GpuError> {
    if !state.alpha_to_coverage {
        return Ok(());
    }
    if !state.multisampled {
        return Err(GpuError::Invalid(
            "alpha-to-coverage needs more than one sample a texel to cover: make the pipeline multisampled".to_owned(),
        ));
    }
    let Some(first) = state.colors.first() else {
        return Err(GpuError::Invalid(
            "alpha-to-coverage reads the alpha of color output 0, and the pipeline has no color target: give it one \
             of a four-channel format that isn't an integer one"
                .to_owned(),
        ));
    };
    let format = first.format;
    if format.channels() < 4 || format.is_uint() || format.is_sint() {
        return Err(GpuError::Invalid(format!(
            "alpha-to-coverage reads the alpha of color output 0, and a {format} target has no alpha it can read: \
             expected a four-channel format that isn't an integer one"
        )));
    }
    Ok(())
}

/// Whether the depth bias, if there is one, is of numbers, biases triangles, and is clamped only
/// where the device clamps.
fn check_bias(state: &PipelineState, clamps: bool) -> Result<(), GpuError> {
    let Some(bias) = state.depth.map(|depth| depth.bias) else {
        return Ok(());
    };
    if !bias.slope_scale.is_finite() || !bias.clamp.is_finite() {
        return Err(GpuError::Invalid(format!(
            "the depth bias has a slope scale of {} and a clamp of {}: expected finite numbers",
            bias.slope_scale, bias.clamp
        )));
    }
    if (bias.is_enabled() || bias.clamp != 0.0) && !matches!(state.topology, Topology::Triangles | Topology::TriangleStrip) {
        return Err(GpuError::Invalid(format!(
            "the depth bias moves triangles, and the pipeline draws {}: leave it out of a pipeline of lines or points",
            match state.topology {
                Topology::Lines | Topology::LineStrip => "lines",
                _ => "points",
            }
        )));
    }
    if bias.clamp != 0.0 && !clamps {
        return Err(GpuError::Invalid(format!(
            "the depth bias is clamped to {}, and this device doesn't clamp one: leave the clamp at 0 where the \
             device has no depthBiasClamp",
            bias.clamp
        )));
    }
    Ok(())
}

fn layout_entry(binding: u32, slot: Slot, stages: wgpu::ShaderStages) -> wgpu::BindGroupLayoutEntry {
    let (ty, visibility) = match slot {
        Slot::Uniform(size) => (
            wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: NonZeroU64::new(size),
            },
            stages,
        ),
        Slot::Resource(_, kind) if kind.is_sampler() => {
            let ty = if kind == ResourceKind::ComparisonSampler {
                wgpu::SamplerBindingType::Comparison
            } else {
                wgpu::SamplerBindingType::Filtering
            };
            (wgpu::BindingType::Sampler(ty), stages)
        }
        Slot::Resource(_, kind) => (
            wgpu::BindingType::Texture {
                sample_type: match kind {
                    ResourceKind::Texture2Di => wgpu::TextureSampleType::Sint,
                    ResourceKind::Texture2Du => wgpu::TextureSampleType::Uint,
                    _ if kind.is_depth() => wgpu::TextureSampleType::Depth,
                    _ => wgpu::TextureSampleType::Float { filterable: true },
                },
                view_dimension: view_dimension(kind),
                multisampled: false,
            },
            stages,
        ),
        // The vertex stage may not see a buffer it could write.
        Slot::Storage(_, access, _) => (
            wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Storage {
                    read_only: access == Access::Read,
                },
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            if access.writes() {
                stages - wgpu::ShaderStages::VERTEX
            } else {
                stages
            },
        ),
    };
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility,
        ty,
        count: None,
    }
}

/// The view a texture of `kind` is bound through.
pub fn view_dimension(kind: ResourceKind) -> wgpu::TextureViewDimension {
    match kind {
        ResourceKind::Texture2DArray | ResourceKind::DepthTexture2DArray => wgpu::TextureViewDimension::D2Array,
        ResourceKind::TextureCube | ResourceKind::DepthTextureCube => wgpu::TextureViewDimension::Cube,
        ResourceKind::Texture3D => wgpu::TextureViewDimension::D3,
        _ => wgpu::TextureViewDimension::D2,
    }
}

/// A buffer's attributes as wgpu takes them: a value at its location, or a matrix as one column
/// per location.
fn vertex_attributes(buffer: &VertexBufferLayout) -> Vec<wgpu::VertexAttribute> {
    let mut attributes = Vec::new();
    for attribute in &buffer.attributes {
        let (format, columns, column_bytes) = match attribute.ty {
            Type::Float => (wgpu::VertexFormat::Float32, 1, 4),
            Type::Vec2f => (wgpu::VertexFormat::Float32x2, 1, 8),
            Type::Vec3f => (wgpu::VertexFormat::Float32x3, 1, 12),
            Type::Vec4f => (wgpu::VertexFormat::Float32x4, 1, 16),
            Type::Int => (wgpu::VertexFormat::Sint32, 1, 4),
            Type::Vec2i => (wgpu::VertexFormat::Sint32x2, 1, 8),
            Type::Vec3i => (wgpu::VertexFormat::Sint32x3, 1, 12),
            Type::Vec4i => (wgpu::VertexFormat::Sint32x4, 1, 16),
            Type::UInt | Type::Bool => (wgpu::VertexFormat::Uint32, 1, 4),
            Type::Vec2u => (wgpu::VertexFormat::Uint32x2, 1, 8),
            Type::Vec3u => (wgpu::VertexFormat::Uint32x3, 1, 12),
            Type::Vec4u => (wgpu::VertexFormat::Uint32x4, 1, 16),
            Type::Mat3f => (wgpu::VertexFormat::Float32x3, 3, 12),
            Type::Mat4f => (wgpu::VertexFormat::Float32x4, 4, 16),
        };
        for column in 0..columns {
            attributes.push(wgpu::VertexAttribute {
                format,
                offset: u64::from(attribute.offset + column * column_bytes),
                shader_location: attribute.location + column,
            });
        }
    }
    attributes
}

/// The color targets `state` draws into.
fn targets(state: &PipelineState) -> Vec<Option<wgpu::ColorTargetState>> {
    state
        .colors
        .iter()
        .map(|color| {
            Some(wgpu::ColorTargetState {
                format: raw_format(color.format),
                blend: blend(color.blend),
                write_mask: wgpu::ColorWrites::ALL,
            })
        })
        .collect()
}

/// The depth `state` tests and writes, if any.
fn depth_stencil(state: &PipelineState) -> Option<wgpu::DepthStencilState> {
    state.depth.map(|depth| wgpu::DepthStencilState {
        format: raw_format(depth.format),
        depth_write_enabled: Some(depth.write),
        depth_compare: Some(depth.compare.raw()),
        stencil: wgpu::StencilState::default(),
        bias: wgpu::DepthBiasState {
            constant: depth.bias.constant,
            slope_scale: depth.bias.slope_scale,
            clamp: depth.bias.clamp,
        },
    })
}

fn primitive(state: &PipelineState) -> wgpu::PrimitiveState {
    wgpu::PrimitiveState {
        topology: match state.topology {
            Topology::Triangles => wgpu::PrimitiveTopology::TriangleList,
            Topology::TriangleStrip => wgpu::PrimitiveTopology::TriangleStrip,
            Topology::Lines => wgpu::PrimitiveTopology::LineList,
            Topology::LineStrip => wgpu::PrimitiveTopology::LineStrip,
            Topology::Points => wgpu::PrimitiveTopology::PointList,
        },
        front_face: if state.clockwise {
            wgpu::FrontFace::Cw
        } else {
            wgpu::FrontFace::Ccw
        },
        cull_mode: match state.cull {
            Cull::None => None,
            Cull::Front => Some(wgpu::Face::Front),
            Cull::Back => Some(wgpu::Face::Back),
        },
        ..Default::default()
    }
}

fn blend(blend: Blend) -> Option<wgpu::BlendState> {
    match blend {
        Blend::Replace => None,
        Blend::Alpha => Some(wgpu::BlendState::ALPHA_BLENDING),
        Blend::Premultiplied => Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
        Blend::Additive => {
            let add = wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::One,
                dst_factor: wgpu::BlendFactor::One,
                operation: wgpu::BlendOperation::Add,
            };
            Some(wgpu::BlendState { color: add, alpha: add })
        }
    }
}
