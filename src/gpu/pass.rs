//! Render passes: draws into color and depth targets, each checked against its pipeline.

use std::sync::Arc;

use super::{BindGroup, Buffer, BufferUsage, Gpu, GpuError, RenderPipeline, Texture, TextureUsage};
use crate::render::{ClearValue, LoadOp, StoreOp};
use crate::shader::Frequency;

/// A level of a layer of a texture a pass draws into, and what it starts and ends with.
#[derive(Clone, Copy, Debug)]
pub struct Target<'a> {
    /// The texture, made to be a target.
    pub texture: &'a Texture,
    /// The mip level drawn into.
    pub level: u32,
    /// The layer drawn into: an array's layer or a cube's face; 0 otherwise.
    pub layer: u32,
    /// What it holds when the pass starts.
    pub load: LoadOp,
    /// Whether what the pass drew is kept.
    pub store: StoreOp,
    /// Where a multisampled color target's samples average into when the pass ends: a level of a
    /// layer of a single-sample texture of its format and size.
    pub resolve: Option<Resolve<'a>>,
}

/// A level of a layer of a texture a multisampled color target resolves into.
#[derive(Clone, Copy, Debug)]
pub struct Resolve<'a> {
    /// The texture, made to be a target.
    pub texture: &'a Texture,
    /// The mip level.
    pub level: u32,
    /// The layer.
    pub layer: u32,
}

impl<'a> Target<'a> {
    /// Level 0 of layer 0 of `texture`, cleared to `clear` and stored.
    #[must_use]
    pub fn cleared(texture: &'a Texture, clear: ClearValue) -> Target<'a> {
        Target {
            texture,
            level: 0,
            layer: 0,
            load: LoadOp::Clear(clear),
            store: StoreOp::Store,
            resolve: None,
        }
    }
}

/// How wide each index of an index buffer is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum IndexFormat {
    /// Two bytes: at most 65 535 vertices.
    U16,
    /// Four bytes.
    U32,
}

/// One draw: a pipeline, what each frequency binds for it, its buffers, and how much to draw.
#[derive(Clone, Copy, Debug)]
pub struct Draw<'a> {
    /// The pipeline.
    pub pipeline: &'a RenderPipeline,
    /// The pass's, the material's, and the draw's bind groups, for each its program binds
    /// anything for.
    pub groups: [Option<&'a BindGroup>; 3],
    /// The per-vertex attributes, if the program declares any.
    pub vertices: Option<&'a Buffer>,
    /// The per-instance attributes, if the program declares any.
    pub instances: Option<&'a Buffer>,
    /// The program's streams, in order: a vertex buffer for each, holding its attributes for the
    /// same vertices `vertices` holds, each bound from its start.
    pub streams: &'a [Arc<Buffer>],
    /// The indices of the vertices to draw, if the draw is indexed.
    pub indices: Option<(&'a Buffer, IndexFormat)>,
    /// How many vertices, or indices, to draw.
    pub count: u32,
    /// How many instances; none draws nothing.
    pub instance_count: u32,
    /// The first vertex drawn, or the first index of an indexed draw.
    pub first: u32,
    /// What is added to every index before it names a vertex; an indexed draw's only.
    pub base_vertex: i32,
    /// How many bytes into `vertices` its first vertex is: a multiple of 4.
    pub vertices_offset: u64,
    /// How many bytes into `instances` its first instance is: a multiple of 4.
    pub instances_offset: u64,
    /// Where the counts come from instead, written by the GPU: the buffer, and the offset of
    /// four `u32`s in it (vertex count, instance count, first vertex, first instance) or, for an
    /// indexed draw, five (index count, instance count, first index, base vertex, first instance).
    /// `count`, `instance_count`, `first`, and `base_vertex` are then the buffer's, and nothing
    /// checks the counts against the buffers: the GPU keeps a draw past their ends inside them.
    /// A first instance that isn't 0 needs a device with
    /// [`indirect_first_instance`](super::GpuInfo::indirect_first_instance).
    pub indirect: Option<(&'a Buffer, u64)>,
}

impl<'a> Draw<'a> {
    /// `count` vertices of `pipeline`, once, with nothing bound.
    #[must_use]
    pub fn new(pipeline: &'a RenderPipeline, count: u32) -> Draw<'a> {
        Draw {
            pipeline,
            groups: [None; 3],
            vertices: None,
            instances: None,
            streams: &[],
            indices: None,
            count,
            instance_count: 1,
            first: 0,
            base_vertex: 0,
            vertices_offset: 0,
            instances_offset: 0,
            indirect: None,
        }
    }

    /// Whether it draws nothing at all: no vertices, or no instances, by its own counts.
    fn is_empty(&self) -> bool {
        self.indirect.is_none() && (self.count == 0 || self.instance_count == 0)
    }
}

impl Gpu {
    /// Draws `draws`, in order, into `colors` (by location) and `depth`, and submits the pass.
    ///
    /// # Errors
    ///
    /// No target, a target that isn't one or hasn't the level or layer, a clear value of the
    /// wrong kind, or a draw whose pipeline's targets aren't the pass's, whose bind groups or
    /// buffers are missing or laid out for another program, or whose count runs past its
    /// vertices.
    pub fn render(&self, colors: &[Target<'_>], depth: Option<&Target<'_>>, draws: &[Draw<'_>]) -> Result<(), GpuError> {
        check_pass(colors, depth, false, draws)?;
        self.checked(|| {
            let mut encoder = self
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
            encode(&mut encoder, colors, depth, false, draws, None);
            self.queue.submit([encoder.finish()]);
        })
    }
}

/// Whether a pass of `draws` into `colors` and `depth` can be drawn, as
/// [`render`](Gpu::render) checks it. A pass that only tests against `depth` (`read_only`) draws
/// nothing that writes it.
pub fn check_pass(
    colors: &[Target<'_>],
    depth: Option<&Target<'_>>,
    read_only: bool,
    draws: &[Draw<'_>],
) -> Result<(), GpuError> {
    if colors.is_empty() && depth.is_none() {
        return Err(GpuError::Invalid(
            "a pass draws into nothing: expected a color or depth target".to_owned(),
        ));
    }
    for (position, target) in colors.iter().chain(depth).enumerate() {
        check_target(target, position == colors.len())?;
    }
    for (index, draw) in draws.iter().enumerate() {
        check_draw(index, draw, colors, depth)?;
        if read_only && draw.pipeline.state().depth.is_some_and(|depth| depth.write) {
            return Err(GpuError::Invalid(format!(
                "draw {index} is invalid: its pipeline writes depth, and the pass only tests against its depth target"
            )));
        }
    }
    Ok(())
}

/// Records a pass [`check_pass`] accepted into `encoder`, with its start and end timestamps at
/// `timed`'s query and the next, if it is timed.
pub fn encode(
    encoder: &mut wgpu::CommandEncoder,
    colors: &[Target<'_>],
    depth: Option<&Target<'_>>,
    read_only: bool,
    draws: &[Draw<'_>],
    timed: Option<(&wgpu::QuerySet, u32)>,
) {
    let attachments: Vec<Option<wgpu::RenderPassColorAttachment<'_>>> = colors
        .iter()
        .map(|target| {
            Some(wgpu::RenderPassColorAttachment {
                view: target.texture.level_view(target.level, target.layer),
                depth_slice: None,
                resolve_target: target
                    .resolve
                    .map(|resolve| resolve.texture.level_view(resolve.level, resolve.layer)),
                ops: wgpu::Operations {
                    load: match target.load {
                        LoadOp::Clear(clear) => wgpu::LoadOp::Clear(clear_color(clear)),
                        LoadOp::Load => wgpu::LoadOp::Load,
                        LoadOp::DontCare => wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    },
                    store: store(target.store),
                },
            })
        })
        .collect();
    let depth_attachment = depth.map(|target| wgpu::RenderPassDepthStencilAttachment {
        view: target.texture.level_view(target.level, target.layer),
        depth_ops: (!read_only).then(|| wgpu::Operations {
            load: match target.load {
                LoadOp::Clear(ClearValue::Depth(depth)) => wgpu::LoadOp::Clear(depth),
                LoadOp::Load => wgpu::LoadOp::Load,
                _ => wgpu::LoadOp::Clear(1.0),
            },
            store: store(target.store),
        }),
        stencil_ops: None,
    });
    let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: None,
        color_attachments: &attachments,
        depth_stencil_attachment: depth_attachment,
        timestamp_writes: timed.map(|(query_set, first)| wgpu::RenderPassTimestampWrites {
            query_set,
            beginning_of_pass_write_index: Some(first),
            end_of_pass_write_index: Some(first + 1),
        }),
        occlusion_query_set: None,
        multiview_mask: None,
    });
    // A draw of nothing binds nothing: its offsets may leave its buffers no bytes to bind.
    for draw in draws.iter().filter(|draw| !draw.is_empty()) {
        pass.set_pipeline(&draw.pipeline.raw);
        for (group, bound) in (0..).zip(draw.groups) {
            if let Some(bound) = bound {
                pass.set_bind_group(group, &*bound.raw, &[]);
            }
        }
        for (slot, buffer, offset) in [
            (0, draw.vertices, draw.vertices_offset),
            (1, draw.instances, draw.instances_offset),
        ] {
            if let Some(buffer) = buffer {
                pass.set_vertex_buffer(slot, buffer.raw.slice(offset..));
            }
        }
        for (slot, stream) in (2..).zip(draw.streams) {
            pass.set_vertex_buffer(slot, stream.raw.slice(..));
        }
        // The check kept `first + count` inside a `u32`.
        let range = draw.first..draw.first + draw.count;
        match draw.indices {
            Some((buffer, format)) => {
                let format = match format {
                    IndexFormat::U16 => wgpu::IndexFormat::Uint16,
                    IndexFormat::U32 => wgpu::IndexFormat::Uint32,
                };
                pass.set_index_buffer(buffer.raw.slice(..), format);
                match draw.indirect {
                    Some((arguments, offset)) => pass.draw_indexed_indirect(&arguments.raw, offset),
                    None => pass.draw_indexed(range, draw.base_vertex, 0..draw.instance_count),
                }
            }
            None => match draw.indirect {
                Some((arguments, offset)) => pass.draw_indirect(&arguments.raw, offset),
                None => pass.draw(range, 0..draw.instance_count),
            },
        }
    }
}

/// Whether `target` can be drawn into: a target texture with the level and layer, and a clear
/// value of its format's kind.
fn check_target(target: &Target<'_>, is_depth: bool) -> Result<(), GpuError> {
    let desc = target.texture.desc();
    let format = desc.format;
    let problem = if !desc.usage.contains(TextureUsage::TARGET) {
        Some("a texture made to be a target".to_owned())
    } else if format.is_depth() != is_depth {
        Some(if is_depth { "a depth format" } else { "a color format" }.to_owned())
    } else if target.level >= desc.mips || target.layer >= desc.shape.layers() {
        Some(format!("one of its {} levels and {} layers", desc.mips, desc.shape.layers()))
    } else if let Some(problem) = target.resolve.and_then(|resolve| resolve_problem(target, resolve, is_depth)) {
        Some(problem)
    } else if let LoadOp::Clear(clear) = target.load
        && !(clear.fits(format) && clear.is_valid())
    {
        Some(format!("a clear value for {format}, not {clear:?}"))
    } else {
        None
    };
    let Some(expected) = problem else {
        return Ok(());
    };
    let what = if is_depth { "depth target" } else { "color target" };
    Err(GpuError::Invalid(format!(
        "a {what} of {format}, level {} of layer {}, is invalid: expected {expected}",
        target.level, target.layer
    )))
}

/// What is wrong with resolving `target` into `resolve`, if anything.
fn resolve_problem(target: &Target<'_>, resolve: Resolve<'_>, is_depth: bool) -> Option<String> {
    let (from, into) = (target.texture.desc(), resolve.texture.desc());
    let size = |desc: &super::TextureDesc, level: u32| ((desc.width >> level).max(1), (desc.height >> level).max(1));
    if is_depth {
        Some("a color target: depth doesn't resolve".to_owned())
    } else if from.samples == 1 {
        Some("a multisampled target, being resolved".to_owned())
    } else if into.samples > 1 || !into.usage.contains(TextureUsage::TARGET) {
        Some("to resolve into a single-sample texture made to be a target".to_owned())
    } else if into.format != from.format {
        Some(format!("to resolve into {}, not {}", from.format, into.format))
    } else if resolve.level >= into.mips || resolve.layer >= into.shape.layers() {
        Some(format!(
            "to resolve into one of its {} levels and {} layers",
            into.mips,
            into.shape.layers()
        ))
    } else if size(into, resolve.level) != size(from, target.level) {
        Some("to resolve into a level of its own size".to_owned())
    } else {
        None
    }
}

fn check_draw(index: usize, draw: &Draw<'_>, colors: &[Target<'_>], depth: Option<&Target<'_>>) -> Result<(), GpuError> {
    let pipeline = draw.pipeline;
    let state = pipeline.state();
    let formats: Vec<_> = colors.iter().map(|target| target.texture.desc().format).collect();
    let wanted: Vec<_> = state.colors.iter().map(|color| color.format).collect();
    let problem = if formats != wanted {
        Some(format!("its pipeline draws into {wanted:?}, and the pass has {formats:?}"))
    } else if state.depth.map(|depth| depth.format) != depth.map(|target| target.texture.desc().format) {
        Some("its pipeline's depth target and the pass's differ".to_owned())
    } else if let Some(target) = colors
        .iter()
        .chain(depth)
        .find(|target| target.texture.desc().samples != state.samples())
    {
        Some(format!(
            "its pipeline draws {} samples a texel, and the pass's targets have {}",
            state.samples(),
            target.texture.desc().samples
        ))
    } else {
        group_problem(draw, &Frequency::ALL)
            .or_else(|| buffer_problem(draw))
            .or_else(|| first_instance_problem(draw))
    };
    let Some(problem) = problem else {
        return Ok(());
    };
    Err(GpuError::Invalid(format!("draw {index} is invalid: {problem}")))
}

/// What is wrong with a draw's bind groups for `frequencies`, if anything.
pub fn group_problem(draw: &Draw<'_>, frequencies: &[Frequency]) -> Option<String> {
    for &frequency in frequencies {
        let (group, bound) = (&draw.pipeline.groups[frequency as usize], draw.groups[frequency as usize]);
        match (&group.layout, bound) {
            (Some(_), None) => return Some(format!("its program binds a {frequency} group, and the draw gives none")),
            (None, Some(_)) => {
                return Some(format!(
                    "its program binds nothing per {frequency}, and the draw gives a group"
                ));
            }
            (Some(layout), Some(bound)) if !bound.fits(frequency, layout) => {
                return Some(format!("its {frequency} bind group was made for another frequency or layout"));
            }
            _ => {}
        }
    }
    None
}

/// What is wrong with an indirect draw's arguments, in `buffer` at `offset`, if anything.
fn arguments_problem(draw: &Draw<'_>, buffer: &Buffer, offset: u64) -> Option<String> {
    let needed = if draw.indices.is_some() { 20 } else { 16 };
    if !buffer.usage().contains(BufferUsage::INDIRECT) {
        return Some("its indirect buffer isn't one".to_owned());
    }
    if !offset.is_multiple_of(4) || buffer.size().checked_sub(needed).is_none_or(|last| last < offset) {
        return Some(format!(
            "its indirect arguments take {needed} bytes from {offset}, a multiple of 4, in its {}-byte buffer",
            buffer.size()
        ));
    }
    if draw.first != 0 || draw.base_vertex != 0 {
        return Some("its first vertex and base vertex are its indirect arguments', and the draw gives them too".to_owned());
    }
    None
}

/// What is wrong with the instance an indirect draw starts at, where the device starts at 0 only
/// and the CPU wrote the arguments. They are data, like the counts beside them, so this is a
/// pass's check of a draw it is about to record, never a draw set's of what it may draw later.
fn first_instance_problem(draw: &Draw<'_>) -> Option<String> {
    let (buffer, offset) = draw.indirect?;
    let last = if draw.indices.is_some() { 16 } else { 12 };
    buffer.first_instance(offset + last).map(|first| {
        format!(
            "its indirect arguments start at instance {first}, and this device draws an indirect draw from instance \
             0 only: bind its instances from an offset instead"
        )
    })
}

/// What is wrong with a draw's buffers and the range of them it draws, if anything. An indirect
/// draw's counts are the GPU's, so only its buffers' usages and offsets and its argument buffer's
/// size are checked. A range of nothing fits wherever it ends inside its buffers.
pub fn buffer_problem(draw: &Draw<'_>) -> Option<String> {
    let counted = draw.indirect.is_none();
    let indexed = draw.indices.is_some();
    if let Some((buffer, offset)) = draw.indirect {
        if let Some(problem) = arguments_problem(draw, buffer, offset) {
            return Some(problem);
        }
    } else if draw.base_vertex != 0 && !indexed {
        return Some("its base vertex is added to indices, and the draw has none".to_owned());
    } else if draw.first.checked_add(draw.count).is_none() {
        return Some(format!(
            "{} from {} pass {}, the most a draw counts to",
            draw.count,
            draw.first,
            u32::MAX
        ));
    } else if draw.base_vertex != 0 && !draw.pipeline.base_vertex {
        return Some(format!(
            "its base vertex is {}, and this device adds none to an index",
            draw.base_vertex
        ));
    }
    let [vertex_stride, instance_stride] = draw.pipeline.strides;
    // What each buffer holds from its offset on: the vertices a draw without indices names, and
    // its instances. Indices name whichever vertices they like, so theirs aren't counted.
    let vertex_count = if indexed {
        0
    } else {
        u64::from(draw.first) + u64::from(draw.count)
    };
    for (name, plural, buffer, stride, offset, count, first) in [
        (
            "vertex",
            "vertices",
            draw.vertices,
            vertex_stride,
            draw.vertices_offset,
            vertex_count,
            if indexed { 0 } else { draw.first },
        ),
        (
            "instance",
            "instances",
            draw.instances,
            instance_stride,
            draw.instances_offset,
            u64::from(draw.instance_count),
            0,
        ),
    ] {
        let Some(buffer) = buffer else {
            if stride > 0 {
                return Some(format!(
                    "its program has {name} attributes, and the draw gives no {name} buffer"
                ));
            }
            continue;
        };
        if stride == 0 {
            return Some(format!(
                "its program has no {name} attributes, and the draw gives a {name} buffer"
            ));
        }
        if !buffer.usage().contains(BufferUsage::VERTEX) {
            return Some(format!("its {name} buffer isn't a vertex buffer"));
        }
        // A draw of something binds the buffer from its offset, which must leave it bytes to bind.
        let left = buffer.size().checked_sub(offset).filter(|left| *left > 0 || draw.is_empty());
        let Some(left) = left.filter(|_| offset.is_multiple_of(4)) else {
            return Some(format!(
                "its {plural} start {offset} bytes into its {}-byte {name} buffer: expected a multiple of 4 \
                 before its end",
                buffer.size()
            ));
        };
        if counted && left < u64::from(stride) * count {
            let drawn = count - u64::from(first);
            let from = match (first, offset) {
                (0, 0) => String::new(),
                (0, _) => format!(", {offset} bytes in,"),
                (_, 0) => format!(" from {name} {first}"),
                _ => format!(" from {name} {first}, {offset} bytes in,"),
            };
            return Some(format!(
                "{drawn} {plural} of {stride} bytes{from} run past its {}-byte {name} buffer",
                buffer.size()
            ));
        }
    }
    stream_problem(draw).or_else(|| index_problem(draw))
}

/// What is wrong with a draw's streams, if anything: one for each the program reads, each a
/// vertex buffer holding the vertices drawn. A stream is bound from its start, so with streams
/// the vertices are too, and a range of them is named by first vertex or base vertex.
fn stream_problem(draw: &Draw<'_>) -> Option<String> {
    let strides = &draw.pipeline.stream_strides;
    if draw.streams.len() != strides.len() {
        let streams = |count: usize| {
            if count == 1 {
                "1 stream".to_owned()
            } else {
                format!("{count} streams")
            }
        };
        return Some(format!(
            "its program reads {}, and the draw gives {}",
            streams(strides.len()),
            draw.streams.len()
        ));
    }
    if !strides.is_empty() && draw.vertices_offset != 0 {
        return Some(format!(
            "its vertices start {} bytes in, and its streams at their starts: with streams, name a range by its \
             first vertex or base vertex",
            draw.vertices_offset
        ));
    }
    let counted = draw.indirect.is_none() && draw.indices.is_none();
    let vertices = u64::from(draw.first) + u64::from(draw.count);
    for (number, (buffer, stride)) in (1..).zip(draw.streams.iter().zip(strides)) {
        if !buffer.usage().contains(BufferUsage::VERTEX) {
            return Some(format!("its stream {number} isn't a vertex buffer"));
        }
        if counted && buffer.size() < u64::from(*stride) * vertices {
            return Some(format!(
                "{vertices} vertices of {stride} bytes run past its {}-byte stream {number}",
                buffer.size()
            ));
        }
    }
    None
}

/// What is wrong with the indices a draw draws, if it has any and anything is.
fn index_problem(draw: &Draw<'_>) -> Option<String> {
    let counted = draw.indirect.is_none();
    let (buffer, format) = draw.indices?;
    let width = match format {
        IndexFormat::U16 => 2,
        IndexFormat::U32 => 4,
    };
    if !buffer.usage().contains(BufferUsage::INDEX) {
        return Some("its index buffer isn't one".to_owned());
    }
    (counted && buffer.size() < width * (u64::from(draw.first) + u64::from(draw.count))).then(|| {
        let from = match draw.first {
            0 => String::new(),
            first => format!(" from index {first}"),
        };
        format!(
            "{} indices of {width} bytes{from} run past its {}-byte index buffer",
            draw.count,
            buffer.size()
        )
    })
}

fn clear_color(clear: ClearValue) -> wgpu::Color {
    let color = |[r, g, b, a]: [f64; 4]| wgpu::Color { r, g, b, a };
    match clear {
        ClearValue::Color(values) => color(values.map(f64::from)),
        ClearValue::Uint(values) => color(values.map(f64::from)),
        ClearValue::Sint(values) => color(values.map(f64::from)),
        ClearValue::Depth(depth) => color([f64::from(depth); 4]),
        ClearValue::Zero => wgpu::Color::TRANSPARENT,
    }
}

fn store(op: StoreOp) -> wgpu::StoreOp {
    match op {
        StoreOp::Store => wgpu::StoreOp::Store,
        StoreOp::Discard => wgpu::StoreOp::Discard,
    }
}
