//! Compute pipelines and dispatches: a compute program run over a grid of workgroups.

use super::bind::{BindGroup, Binding, alias_problem};
use super::contained::Contained;
use super::live::{Kind, Token};
use super::pipeline::{Group, compiles, invalid_program};
use super::{Gpu, GpuError, checked_on};
use crate::shader::wgsl::{self, COMPUTE_ENTRY_POINT, WgslModule};
use crate::shader::{Frequency, Program};

/// A compute program ready to dispatch.
#[derive(Debug)]
pub struct ComputePipeline {
    raw: Contained<wgpu::ComputePipeline>,
    pub(crate) groups: [Group; 3],
    workgroup_size: [u32; 3],
    _live: Token,
}

impl ComputePipeline {
    /// How many invocations each workgroup runs, as the program declares.
    #[must_use]
    pub fn workgroup_size(&self) -> [u32; 3] {
        self.workgroup_size
    }
}

impl Gpu {
    /// The pipeline that runs `program`, a compute program.
    ///
    /// # Errors
    ///
    /// A vertex and fragment program, or one that doesn't validate.
    pub fn compute_pipeline(&self, program: &Program) -> Result<ComputePipeline, GpuError> {
        let Some(workgroup_size) = program.workgroup_size() else {
            return Err(GpuError::Invalid(
                "a vertex and fragment program draws: make it a render pipeline".to_owned(),
            ));
        };
        let module = wgsl::lower(program).map_err(|errors| invalid_program(&errors))?;
        self.compute_pipeline_of(program, &module, workgroup_size)
    }

    /// The pipeline of `program`, a compute program of `workgroup_size`, lowered to `module`.
    pub(crate) fn compute_pipeline_of(
        &self,
        program: &Program,
        module: &WgslModule,
        workgroup_size: [u32; 3],
    ) -> Result<ComputePipeline, GpuError> {
        let groups = self.groups(program, &module.layout.groups, wgpu::ShaderStages::COMPUTE)?;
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
                device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                    label: None,
                    layout: Some(&layout),
                    module: &shader,
                    entry_point: Some(COMPUTE_ENTRY_POINT),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    cache: None,
                })
            })
        })?;
        Ok(ComputePipeline {
            raw: Contained::new(raw),
            groups,
            workgroup_size,
            _live: self.live.token(Kind::Pipeline),
        })
    }

    /// What `frequency` binds for a compute pipeline, as [`bind_group`](Gpu::bind_group) does for
    /// a render pipeline.
    ///
    /// # Errors
    ///
    /// As [`bind_group`](Gpu::bind_group).
    pub fn compute_bind_group(
        &self,
        pipeline: &ComputePipeline,
        frequency: Frequency,
        bindings: &[Binding<'_>],
    ) -> Result<BindGroup, GpuError> {
        self.bind_group_of(&pipeline.groups[frequency as usize], bindings)
    }

    /// Runs `pipeline` over `workgroups` workgroups on each axis, each of the pipeline's workgroup
    /// size, and submits it.
    ///
    /// # Errors
    ///
    /// A bind group missing for a frequency the program binds, given for one it doesn't, or made
    /// for another pipeline; a buffer both read and written, or written in ranges that overlap; or no
    /// workgroups, or more on an axis than the device allows.
    pub fn dispatch(
        &self,
        pipeline: &ComputePipeline,
        groups: [Option<&BindGroup>; 3],
        workgroups: [u32; 3],
    ) -> Result<(), GpuError> {
        if let Some(problem) = group_problem(pipeline, groups) {
            return Err(GpuError::Invalid(format!("the dispatch is invalid: {problem}")));
        }
        self.check_workgroups(workgroups)?;
        self.checked(|| {
            let mut encoder = self
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
            encode(&mut encoder, pipeline, groups, workgroups, None);
            self.queue.submit([encoder.finish()]);
        })
    }

    /// Whether the device runs `workgroups` workgroups in one dispatch.
    pub(crate) fn check_workgroups(&self, workgroups: [u32; 3]) -> Result<(), GpuError> {
        let limit = self.info.max_workgroups;
        if workgroups.contains(&0) || workgroups.iter().any(|count| *count > limit) {
            let [x, y, z] = workgroups;
            return Err(GpuError::Invalid(format!(
                "a dispatch of {x}×{y}×{z} workgroups is invalid: expected from 1 to {limit} on each axis"
            )));
        }
        Ok(())
    }
}

/// What is wrong with the bind groups a dispatch of `pipeline` gives, if anything.
pub fn group_problem(pipeline: &ComputePipeline, groups: [Option<&BindGroup>; 3]) -> Option<String> {
    for (frequency, (group, bound)) in Frequency::ALL.into_iter().zip(pipeline.groups.iter().zip(groups)) {
        match (&group.layout, bound) {
            (Some(_), None) => return Some(format!("its program binds a {frequency} group, and the dispatch gives none")),
            (None, Some(_)) => {
                return Some(format!(
                    "its program binds nothing per {frequency}, and the dispatch gives a group"
                ));
            }
            (Some(layout), Some(bound)) if !bound.fits(frequency, layout) => {
                return Some(format!("its {frequency} bind group was made for another frequency or layout"));
            }
            _ => {}
        }
    }
    alias_problem(groups)
}

/// Records a dispatch whose groups and workgroups were checked into `encoder`, timed as
/// [`pass::encode`](super::pass::encode) times a pass.
pub fn encode(
    encoder: &mut wgpu::CommandEncoder,
    pipeline: &ComputePipeline,
    groups: [Option<&BindGroup>; 3],
    workgroups: [u32; 3],
    timed: Option<(&wgpu::QuerySet, u32)>,
) {
    let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
        label: None,
        timestamp_writes: timed.map(|(query_set, first)| wgpu::ComputePassTimestampWrites {
            query_set,
            beginning_of_pass_write_index: Some(first),
            end_of_pass_write_index: Some(first + 1),
        }),
    });
    dispatch(&mut pass, pipeline, groups, workgroups);
}

/// Records a dispatch whose groups and workgroups were checked into `pass`, beside whatever else it
/// holds: wgpu keeps what each dispatch uses apart, and puts a barrier between two that need one.
pub fn dispatch(
    pass: &mut wgpu::ComputePass<'_>,
    pipeline: &ComputePipeline,
    groups: [Option<&BindGroup>; 3],
    workgroups: [u32; 3],
) {
    pass.set_pipeline(&pipeline.raw);
    for (group, bound) in (0..).zip(groups) {
        if let Some(bound) = bound {
            pass.set_bind_group(group, &*bound.raw, &[]);
        }
    }
    let [x, y, z] = workgroups;
    pass.dispatch_workgroups(x, y, z);
}
