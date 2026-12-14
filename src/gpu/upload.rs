//! What a commit writes into buffers and textures, gathered into staging buffers of its own and
//! copied in one submission.
//!
//! wgpu makes a staging buffer for each write it is given. A frame of tens of thousands of small
//! writes made that many, and some drivers never came back from it (macOS's, on CI's virtual GPUs).
//! A commit's writes instead share staging buffers of at most [`STAGED`] bytes each, a write too
//! large for one getting one of its own size, and are copied in the order they were made.

use std::sync::Arc;

use super::buffer::Buffer;
use super::contained::Contained;
use super::texture::{Texture, check_write, writable};
use super::{Gpu, GpuError};

/// The most bytes a staging buffer holds, unless one write alone is larger.
pub const STAGED: usize = 4 << 20;

/// Where a texture's rows start in a staging buffer, and how far apart they are.
const ROW: u32 = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;

/// Where a write lands.
enum Target {
    Buffer {
        buffer: Arc<Buffer>,
        offset: u64,
    },
    Texture {
        texture: Arc<Texture>,
        level: u32,
        layer: u32,
        size: wgpu::Extent3d,
        row: u32,
    },
}

/// A copy out of the staging buffer being filled.
struct Copy {
    from: u64,
    length: u64,
    to: Target,
}

/// The writes of one commit.
#[derive(Default)]
pub struct Upload {
    /// What the staging buffer being filled will hold.
    data: Vec<u8>,
    copies: Vec<Copy>,
    encoder: Option<Contained<wgpu::CommandEncoder>>,
}

impl Upload {
    /// Writes `bytes` into `buffer` from `offset`, checked when the write was deferred.
    pub fn buffer(&mut self, gpu: &Gpu, buffer: Arc<Buffer>, offset: u64, bytes: &[u8]) -> Result<(), GpuError> {
        if bytes.is_empty() {
            return Ok(());
        }
        // Before the GPU has them: a draw checked from another thread in between is checked
        // against what it will draw with.
        buffer.cpu_wrote(offset, bytes);
        self.room(gpu, bytes.len())?;
        let from = self.data.len() as u64;
        self.data.extend_from_slice(bytes);
        self.copies.push(Copy {
            from,
            length: bytes.len() as u64,
            to: Target::Buffer { buffer, offset },
        });
        Ok(())
    }

    /// Writes all of mip `level` of `layer` of `texture` from `bytes`, as
    /// [`Gpu::write_texture`] does.
    pub fn texture(
        &mut self,
        gpu: &Gpu,
        texture: Arc<Texture>,
        level: u32,
        layer: u32,
        bytes: &[u8],
    ) -> Result<(), GpuError> {
        let texel = writable(&texture.desc)?;
        let (width, height, depth) = check_write(&texture.desc, level, layer, bytes.len())?;
        let tight = (width * texel) as usize;
        let row = (width * texel).next_multiple_of(ROW);
        let rows = height as usize * depth as usize;
        let length = row as usize * rows;
        self.room(gpu, length + ROW as usize)?;
        self.data.resize(self.data.len().next_multiple_of(ROW as usize), 0);
        let from = self.data.len() as u64;
        for line in bytes.chunks_exact(tight) {
            self.data.extend_from_slice(line);
            self.data.resize(self.data.len() + (row as usize - tight), 0);
        }
        self.copies.push(Copy {
            from,
            length: length as u64,
            to: Target::Texture {
                texture,
                level,
                layer,
                size: wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: depth,
                },
                row,
            },
        });
        Ok(())
    }

    /// Submits every write, in order.
    pub fn finish(mut self, gpu: &Gpu) -> Result<(), GpuError> {
        self.flush(gpu)?;
        let Some(encoder) = self.encoder.take() else {
            return Ok(());
        };
        let encoder = encoder.into_inner();
        gpu.checked(|| gpu.queue.submit([encoder.finish()])).map(drop)
    }

    /// Room for `length` more bytes in the staging buffer being filled: a full one is copied
    /// from first.
    fn room(&mut self, gpu: &Gpu, length: usize) -> Result<(), GpuError> {
        if !self.data.is_empty() && self.data.len() + length > STAGED {
            self.flush(gpu)?;
        }
        Ok(())
    }

    /// Makes a staging buffer of what was gathered, and records the copies out of it.
    fn flush(&mut self, gpu: &Gpu) -> Result<(), GpuError> {
        if self.copies.is_empty() {
            return Ok(());
        }
        // Every buffer write is whole words, and every texture's rows are padded to ROW, so the
        // staging buffer's size is the multiple of 4 one mapped as it is made must be.
        let device = &gpu.device;
        if self.encoder.is_none() {
            let made = gpu.checked(|| device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None }))?;
            self.encoder = Some(Contained::new(made));
        }
        let Some(encoder) = &mut self.encoder else {
            return Ok(());
        };
        let (data, copies) = (&self.data, &self.copies);
        let staged = gpu.checked(|| {
            let staging = Contained::new(device.create_buffer(&wgpu::BufferDescriptor {
                label: None,
                size: data.len() as u64,
                usage: wgpu::BufferUsages::MAP_WRITE | wgpu::BufferUsages::COPY_SRC,
                mapped_at_creation: true,
            }));
            let filled = staging
                .slice(..)
                .get_mapped_range_mut()
                .map(|mut view| view.copy_from_slice(data));
            staging.unmap();
            if filled.is_ok() {
                for copy in copies {
                    record(encoder, &staging, copy);
                }
            }
            filled
        });
        // What failed is reported once, not copied again with the next staging buffer.
        self.data.clear();
        self.copies.clear();
        staged?.map_err(|error| GpuError::Backend(format!("the writes of a commit could not be staged: {error}")))
    }
}

/// Records `copy` out of `staging` into `encoder`.
fn record(encoder: &mut wgpu::CommandEncoder, staging: &wgpu::Buffer, copy: &Copy) {
    match &copy.to {
        Target::Buffer { buffer, offset } => {
            encoder.copy_buffer_to_buffer(staging, copy.from, &buffer.raw, *offset, copy.length);
        }
        Target::Texture {
            texture,
            level,
            layer,
            size,
            row,
        } => encoder.copy_buffer_to_texture(
            wgpu::TexelCopyBufferInfo {
                buffer: staging,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: copy.from,
                    bytes_per_row: Some(*row),
                    rows_per_image: Some(size.height),
                },
            },
            wgpu::TexelCopyTextureInfo {
                texture: &texture.raw,
                mip_level: *level,
                origin: wgpu::Origin3d { x: 0, y: 0, z: *layer },
                aspect: wgpu::TextureAspect::All,
            },
            *size,
        ),
    }
}
