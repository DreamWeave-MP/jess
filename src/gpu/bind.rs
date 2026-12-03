//! Bind groups: what one frequency binds for a pipeline, checked against what its program
//! declares there.

use std::ops::Range;
use std::sync::Arc;

use super::contained::Contained;
use super::live::{Kind, Token};
use super::pipeline::{Group, Layout, Slot};
use super::{Buffer, BufferUsage, Gpu, GpuError, GpuInfo, Sampler, Texture, TextureShape, TextureUsage};
use crate::render::SampleKind;
use crate::shader::{Access, Frequency, ResourceId, ResourceKind, StorageId};

/// The part of a buffer a storage binding reads or writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BufferRange {
    /// Where it starts, in bytes: a multiple of the device's storage offset alignment.
    pub offset: u64,
    /// How many bytes it is, a multiple of the element's stride; the rest of the buffer for `None`.
    pub size: Option<u64>,
}

impl BufferRange {
    /// Its bytes in `buffer`, whose size it was checked against.
    fn bytes(self, buffer: &Buffer) -> Range<u64> {
        let end = self
            .size
            .map_or_else(|| buffer.size(), |size| self.offset.saturating_add(size));
        self.offset..end
    }
}

/// One thing a group binds.
#[derive(Clone, Copy, Debug)]
pub enum Binding<'a> {
    /// The group's uniform block.
    Uniform(&'a Buffer),
    /// A declared texture.
    Texture(ResourceId, &'a Texture),
    /// A declared 2D texture, bound to one level of one layer of a texture: the level, then the
    /// layer.
    Level(ResourceId, &'a Texture, u32, u32),
    /// A declared sampler, its own or a texture's.
    Sampler(ResourceId, &'a Sampler),
    /// A declared storage buffer.
    Storage(StorageId, &'a Buffer),
    /// A declared storage buffer, bound to part of a buffer.
    StorageRange(StorageId, &'a Buffer, BufferRange),
}

/// What one frequency binds, for every pipeline whose program lays that frequency out the same.
#[derive(Debug)]
pub struct BindGroup {
    pub(crate) raw: Contained<wgpu::BindGroup>,
    pub(crate) frequency: Frequency,
    layout: Arc<Layout>,
    held: Vec<Held>,
    _live: Token,
}

/// A buffer a group binds, and what it does there.
#[derive(Debug)]
struct Held {
    buffer: u64,
    bytes: Range<u64>,
    writes: bool,
    name: String,
}

/// What is wrong with one dispatch binding every buffer of `groups`, if anything: a buffer is
/// read or written, not both, whatever its ranges; and what is written doesn't overlap.
pub fn alias_problem(groups: [Option<&BindGroup>; 3]) -> Option<String> {
    let held: Vec<&Held> = groups.iter().flatten().flat_map(|group| &group.held).collect();
    for (index, first) in held.iter().enumerate() {
        for second in &held[index + 1..] {
            if first.buffer != second.buffer || !(first.writes || second.writes) {
                continue;
            }
            if first.writes != second.writes {
                let (read, written) = if first.writes { (second, first) } else { (first, second) };
                return Some(format!(
                    "{} reads the buffer {} writes: one dispatch can't do both, even in ranges apart, unless both are declared readWrite",
                    read.name, written.name
                ));
            }
            if first.bytes.start < second.bytes.end && second.bytes.start < first.bytes.end {
                return Some(format!(
                    "{} and {} write one buffer and overlap: bytes {} to {} and {} to {}",
                    first.name, second.name, first.bytes.start, first.bytes.end, second.bytes.start, second.bytes.end
                ));
            }
        }
    }
    None
}

impl BindGroup {
    /// The frequency whose group it is.
    #[must_use]
    pub fn frequency(&self) -> Frequency {
        self.frequency
    }

    /// Whether it binds for `frequency` laid out as `layout`.
    pub(crate) fn fits(&self, frequency: Frequency, layout: &Arc<Layout>) -> bool {
        self.frequency == frequency && Arc::ptr_eq(&self.layout, layout)
    }
}

impl Gpu {
    /// What `frequency` binds for `pipeline`: exactly one binding for each of the uniform block,
    /// textures, samplers, and storage buffers its program declares there, each of the kind
    /// declared.
    ///
    /// # Errors
    ///
    /// A frequency the program binds nothing for, a declaration left unbound or bound twice, a
    /// binding the program doesn't declare there, or one of the wrong kind: a buffer without the
    /// usage or too small, a texture of another shape or sample kind, a filtering sampler for a
    /// comparison one.
    pub fn bind_group(
        &self,
        pipeline: &super::RenderPipeline,
        frequency: Frequency,
        bindings: &[Binding<'_>],
    ) -> Result<BindGroup, GpuError> {
        self.bind_group_of(&pipeline.groups[frequency as usize], bindings)
    }

    pub(crate) fn bind_group_of(&self, group: &Group, bindings: &[Binding<'_>]) -> Result<BindGroup, GpuError> {
        let frequency = group.frequency;
        let Some(layout) = &group.layout else {
            return Err(GpuError::Invalid(format!(
                "the program binds nothing per {frequency}: it needs no {frequency} bind group"
            )));
        };
        let mut entries = Vec::with_capacity(group.slots.len());
        let mut held = Vec::new();
        for (number, slot, name) in &group.slots {
            let what = slot_name(*slot, name);
            let mut matching = bindings.iter().filter(|binding| answers(**binding, *slot));
            let (Some(binding), None) = (matching.next(), matching.next()) else {
                return Err(GpuError::Invalid(format!(
                    "the {frequency} bind group needs exactly one {what}"
                )));
            };
            check_binding(*binding, *slot, &self.info).map_err(|expected| {
                GpuError::Invalid(format!("the {frequency} bind group's {what} is invalid: expected {expected}"))
            })?;
            held.extend(buffer_of(*binding, *slot, what));
            entries.push(wgpu::BindGroupEntry {
                binding: *number,
                resource: resource(*binding),
            });
        }
        if let Some(extra) = bindings
            .iter()
            .find(|binding| !group.slots.iter().any(|(_, slot, _)| answers(**binding, *slot)))
        {
            return Err(GpuError::Invalid(format!(
                "the program declares no {} per {frequency}",
                binding_name(*extra)
            )));
        }
        let raw = self.checked(|| {
            self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: None,
                layout: &layout.raw,
                entries: &entries,
            })
        })?;
        Ok(BindGroup {
            raw: Contained::new(raw),
            frequency,
            layout: layout.clone(),
            held,
            _live: self.live.token(Kind::BindGroup),
        })
    }
}

/// Whether `binding` is the one for `slot`: the same declaration, ignoring kind.
fn answers(binding: Binding<'_>, slot: Slot) -> bool {
    match (binding, slot) {
        (Binding::Uniform(_), Slot::Uniform(_)) => true,
        (Binding::Texture(id, _) | Binding::Level(id, ..) | Binding::Sampler(id, _), Slot::Resource(declared, _)) => {
            id == declared
        }
        (Binding::Storage(id, _) | Binding::StorageRange(id, ..), Slot::Storage(declared, ..)) => id == declared,
        _ => false,
    }
}

/// What `binding` holds of a buffer for `slot`, called `name`, if it is one.
fn buffer_of(binding: Binding<'_>, slot: Slot, name: String) -> Option<Held> {
    let (buffer, bytes) = match binding {
        Binding::Uniform(buffer) | Binding::Storage(_, buffer) => (buffer, 0..buffer.size()),
        Binding::StorageRange(_, buffer, range) => (buffer, range.bytes(buffer)),
        _ => return None,
    };
    Some(Held {
        buffer: buffer.id(),
        bytes,
        writes: matches!(slot, Slot::Storage(_, Access::ReadWrite | Access::Atomic, _)),
        name,
    })
}

/// What is wrong with binding `range` of `buffer` to a storage buffer of `stride`-byte elements on
/// the device of `info`, if anything.
fn range_problem(buffer: &Buffer, range: BufferRange, stride: u32, info: &GpuInfo) -> Option<String> {
    let alignment = u64::from(info.storage_offset_alignment);
    let BufferRange { offset, .. } = range;
    if !offset.is_multiple_of(alignment) {
        return Some(format!(
            "a range that starts at a multiple of {alignment} bytes, the device's storageOffsetAlignment, not at {offset}"
        ));
    }
    let bytes = range.bytes(buffer);
    if bytes.start >= bytes.end || bytes.end > buffer.size() {
        return Some(format!(
            "a range inside the buffer's {} bytes, not bytes {} to {}",
            buffer.size(),
            bytes.start,
            bytes.end
        ));
    }
    let size = bytes.end - bytes.start;
    if !size.is_multiple_of(u64::from(stride)) {
        return Some(format!("a range of whole {stride}-byte elements, not of {size} bytes"));
    }
    (size > info.max_storage_binding).then(|| {
        format!(
            "at most {} bytes, the device's storageBindingSize, not a {size}-byte range",
            info.max_storage_binding
        )
    })
}

/// Whether `binding` fits `slot` on the device of `info`, or what was expected instead.
fn check_binding(binding: Binding<'_>, slot: Slot, info: &GpuInfo) -> Result<(), String> {
    let problem = match (binding, slot) {
        (Binding::Uniform(buffer), Slot::Uniform(size)) => {
            (!buffer.usage().contains(BufferUsage::UNIFORM) || buffer.size() < size).then(|| {
                format!(
                    "a uniform buffer of at least {size} bytes, not a {}-byte {} buffer",
                    buffer.size(),
                    buffer.usage()
                )
            })
        }
        (Binding::StorageRange(_, buffer, _), Slot::Storage(..)) if !buffer.usage().contains(BufferUsage::STORAGE) => {
            Some(format!("a storage buffer, not a {} buffer", buffer.usage()))
        }
        (Binding::StorageRange(_, buffer, range), Slot::Storage(_, _, stride)) => range_problem(buffer, range, stride, info),
        (Binding::Storage(_, buffer), Slot::Storage(_, _, stride)) => (!buffer.usage().contains(BufferUsage::STORAGE)
            || buffer.size() < u64::from(stride))
        .then(|| {
            format!(
                "a storage buffer of at least one {stride}-byte element, not a {}-byte {} buffer",
                buffer.size(),
                buffer.usage()
            )
        })
        .or_else(|| {
            (buffer.size() > info.max_storage_binding).then(|| {
                format!(
                    "at most {} bytes, the device's storageBindingSize, not a {}-byte buffer",
                    info.max_storage_binding,
                    buffer.size()
                )
            })
        }),
        (Binding::Texture(_, texture), Slot::Resource(_, kind)) => texture_problem(texture, kind, None),
        (Binding::Level(_, texture, level, layer), Slot::Resource(_, kind)) => {
            texture_problem(texture, kind, Some((level, layer)))
        }
        (Binding::Sampler(_, sampler), Slot::Resource(_, kind)) => {
            let comparing = sampler.desc().compare.is_some();
            match kind {
                ResourceKind::Sampler if comparing => Some("a filtering sampler, not a comparison one".to_owned()),
                ResourceKind::ComparisonSampler if !comparing => {
                    Some("a comparison sampler, not a filtering one".to_owned())
                }
                ResourceKind::Sampler | ResourceKind::ComparisonSampler => None,
                _ => Some(format!("a {} texture, not a sampler", kind.name())),
            }
        }
        _ => unreachable!("answers() paired the binding with a slot of its kind"),
    };
    problem.map_or(Ok(()), Err)
}

/// What is wrong with binding `texture`, or `level` of a layer of it, where a texture of `kind`
/// is declared, if anything.
fn texture_problem(texture: &Texture, kind: ResourceKind, level: Option<(u32, u32)>) -> Option<String> {
    if kind.is_sampler() {
        return Some("a sampler, not a texture".to_owned());
    }
    let desc = texture.desc();
    if let Some((level, layer)) = level
        && (level >= desc.mips || layer >= desc.shape.layers() || matches!(desc.shape, TextureShape::D3 { .. }))
    {
        return Some(format!(
            "one of the {} levels and {} 2D layers of a {:?}, not level {level} of layer {layer}",
            desc.mips,
            desc.shape.layers(),
            desc.shape
        ));
    }
    // One level of one layer is a 2D texture, whatever the whole is.
    let shape = if level.is_some() { TextureShape::D2 } else { desc.shape };
    let shape = match shape {
        TextureShape::D2 => {
            matches!(
                kind,
                ResourceKind::Texture2D | ResourceKind::Texture2Di | ResourceKind::Texture2Du
            ) || kind == ResourceKind::DepthTexture2D
        }
        TextureShape::D2Array { .. } => matches!(kind, ResourceKind::Texture2DArray | ResourceKind::DepthTexture2DArray),
        TextureShape::Cube => matches!(kind, ResourceKind::TextureCube | ResourceKind::DepthTextureCube),
        TextureShape::D3 { .. } => kind == ResourceKind::Texture3D,
    };
    let samples = match desc.format.sample_kind() {
        SampleKind::Float => !kind.is_integer() && !kind.is_depth(),
        SampleKind::UnfilterableFloat => false,
        SampleKind::Uint => kind == ResourceKind::Texture2Du,
        SampleKind::Sint => kind == ResourceKind::Texture2Di,
        SampleKind::Depth => kind.is_depth(),
    };
    let wanted = format!("a {} texture", kind.name());
    if !shape {
        return Some(format!("{wanted}, not a {shape:?}"));
    }
    if !samples {
        return Some(format!("{wanted} of a format it reads, not {}", desc.format));
    }
    if !desc.usage.contains(TextureUsage::SAMPLED) {
        return Some(format!("{wanted} made to be sampled"));
    }
    None
}

fn resource(binding: Binding<'_>) -> wgpu::BindingResource<'_> {
    match binding {
        Binding::Uniform(buffer) | Binding::Storage(_, buffer) => buffer.raw.as_entire_binding(),
        Binding::StorageRange(_, buffer, range) => wgpu::BindingResource::Buffer(wgpu::BufferBinding {
            buffer: &buffer.raw,
            offset: range.offset,
            // A range without a size ends where the buffer does, as wgpu's does.
            size: range.size.and_then(std::num::NonZeroU64::new),
        }),
        Binding::Sampler(_, sampler) => wgpu::BindingResource::Sampler(&sampler.raw),
        // A texture's own view is of its shape, which check_binding matched to the declaration.
        Binding::Texture(_, texture) => wgpu::BindingResource::TextureView(&texture.view),
        Binding::Level(_, texture, level, layer) => wgpu::BindingResource::TextureView(texture.level_view(level, layer)),
    }
}

fn slot_name(slot: Slot, name: &str) -> String {
    match slot {
        Slot::Uniform(_) => "uniform block".to_owned(),
        Slot::Resource(_, kind) => format!("{} {name:?}", kind.name()),
        Slot::Storage(..) => format!("storage buffer {name:?}"),
    }
}

fn binding_name(binding: Binding<'_>) -> String {
    match binding {
        Binding::Uniform(_) => "uniform block".to_owned(),
        Binding::Texture(id, _) | Binding::Level(id, ..) => format!("texture {}", id.index()),
        Binding::Sampler(id, _) => format!("sampler {}", id.index()),
        Binding::Storage(id, _) | Binding::StorageRange(id, ..) => format!("storage buffer {}", id.index()),
    }
}
