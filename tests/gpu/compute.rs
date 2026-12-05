//! Compute: a compute program run over workgroups, reading and writing storage buffers, read back.

use super::gpu;

use jess::gpu::{Binding, BufferRange, BufferUsage, Gpu, GpuError};
use jess::shader::{
    Access, BinaryOperator, Builtin, DataType, Element, Frequency, MAX_BLOCKS, Place, PlaceRoot, Program, ProgramBuilder,
    Stage, Step, StorageId, Swizzle, Type, ValidationErrorKind,
};

/// Moves each position by its velocity times the step, for as many as the buffer holds; with the
/// positions' and velocities' storage buffers.
fn integrate() -> (Program, [StorageId; 2]) {
    let mut builder = ProgramBuilder::compute([64, 1, 1]);
    let mut site = builder.site();
    let positions = site
        .storage(Frequency::Pass, "positions", Element::Value(Type::Vec4f), Access::ReadWrite)
        .unwrap();
    let velocities = site
        .storage(Frequency::Pass, "velocities", Element::Value(Type::Vec4f), Access::Read)
        .unwrap();
    site.uniform(Frequency::Pass, "step", DataType::Value(Type::Float)).unwrap();
    site.enter(Stage::Compute).unwrap();
    let invocation = site.builtin(Builtin::GlobalInvocationId);
    let index = site.swizzle(invocation, Swizzle::parse("x").unwrap()).unwrap();
    let count = site.storage_length(positions).unwrap();
    let inside = site.binary(BinaryOperator::Less, index, count).unwrap();
    site.begin_if(inside).unwrap();
    let at = |storage| Place::new(PlaceRoot::Storage(storage), &[Step::Index(index.expression())]).unwrap();
    let position = site.load(at(positions), &[index]).unwrap();
    let velocity = site.load(at(velocities), &[index]).unwrap();
    let step = Place::new(PlaceRoot::Uniform(Frequency::Pass), &[Step::Field(0)]).unwrap();
    let step = site.load(step, &[]).unwrap();
    let moved = site.multiply(velocity, step).unwrap();
    let moved = site.add(position, moved).unwrap();
    site.write(at(positions), moved, &[index]).unwrap();
    site.end_if().unwrap();
    (builder.finish().unwrap(), [positions, velocities])
}

fn floats(bytes: &[u8]) -> Vec<f32> {
    bytes
        .chunks(4)
        .map(|word| f32::from_le_bytes(word.try_into().unwrap()))
        .collect()
}

#[test]
fn a_dispatch_writes_storage_buffers() {
    let Some(gpu) = gpu("a_dispatch_writes_storage_buffers") else {
        return;
    };
    let (program, [positions_id, velocities_id]) = integrate();
    let pipeline = gpu.compute_pipeline(&program).unwrap();
    assert_eq!(pipeline.workgroup_size(), [64, 1, 1]);
    // 100 particles: two workgroups, the second only partly inside the buffer.
    let count = 100usize;
    let positions: Vec<f32> = (0..400u16).map(f32::from).collect();
    let velocities = vec![1.0f32; count * 4];
    let bytes = |values: &[f32]| -> Vec<u8> { values.iter().flat_map(|value| value.to_le_bytes()).collect() };
    let positions_buffer = gpu.buffer((count * 16) as u64, BufferUsage::STORAGE).unwrap();
    gpu.write_buffer(&positions_buffer, 0, &bytes(&positions)).unwrap();
    let velocities_buffer = gpu.buffer((count * 16) as u64, BufferUsage::STORAGE).unwrap();
    gpu.write_buffer(&velocities_buffer, 0, &bytes(&velocities)).unwrap();
    let step = gpu.buffer(16, BufferUsage::UNIFORM).unwrap();
    gpu.write_buffer(&step, 0, &bytes(&[0.5, 0.0, 0.0, 0.0])).unwrap();
    let pass = gpu
        .compute_bind_group(
            &pipeline,
            Frequency::Pass,
            &[
                Binding::Uniform(&step),
                Binding::Storage(positions_id, &positions_buffer),
                Binding::Storage(velocities_id, &velocities_buffer),
            ],
        )
        .unwrap();
    gpu.dispatch(&pipeline, [Some(&pass), None, None], [2, 1, 1]).unwrap();
    let moved = floats(&gpu.read_buffer(&positions_buffer, 0, (count * 16) as u64).unwrap());
    let expected: Vec<f32> = positions.iter().map(|position| position + 0.5).collect();
    assert_eq!(moved, expected);

    let refusals = [
        (
            gpu.dispatch(&pipeline, [None; 3], [1, 1, 1]).unwrap_err(),
            "the dispatch is invalid: its program binds a pass group, and the dispatch gives none",
        ),
        (
            gpu.dispatch(&pipeline, [Some(&pass), None, None], [0, 1, 1]).unwrap_err(),
            "a dispatch of 0×1×1 workgroups is invalid: expected from 1 to",
        ),
        (
            gpu.compute_pipeline(&Program::new()).unwrap_err(),
            "a vertex and fragment program draws: make it a render pipeline",
        ),
    ];
    for (error, message) in refusals {
        assert!(matches!(error, GpuError::Invalid(_)), "{error:?}");
        assert!(error.to_string().starts_with(message), "{error} doesn't start with {message}");
    }
}

/// A program that writes each element's index into `out`, a buffer of words, a row of `row` of them
/// for each invocation on the y axis.
fn indices(row: u32) -> (Program, StorageId) {
    let mut builder = ProgramBuilder::compute([64, 1, 1]);
    let mut site = builder.site();
    let out = site
        .storage(Frequency::Pass, "out", Element::Value(Type::UInt), Access::ReadWrite)
        .unwrap();
    site.enter(Stage::Compute).unwrap();
    let invocation = site.builtin(Builtin::GlobalInvocationId);
    let column = site.swizzle(invocation, Swizzle::parse("x").unwrap()).unwrap();
    let line = site.swizzle(invocation, Swizzle::parse("y").unwrap()).unwrap();
    let width = site.uint(row);
    let start = site.multiply(line, width).unwrap();
    let index = site.add(start, column).unwrap();
    let place = Place::new(PlaceRoot::Storage(out), &[Step::Index(index.expression())]).unwrap();
    site.write(place, index, &[index]).unwrap();
    (builder.finish().unwrap(), out)
}

/// A plain device keeps WebGPU's default limits, and refuses a storage binding past them by name.
#[test]
fn a_plain_device_refuses_a_binding_over_its_limit() {
    if gpu("a_plain_device_refuses_a_binding_over_its_limit").is_none() {
        return;
    }
    let gpu = Gpu::headless_plain().unwrap();
    let info = gpu.info();
    assert_eq!(info.max_buffer_size, 256 << 20);
    assert_eq!(info.max_storage_binding, 128 << 20);
    assert_eq!(info.max_storage_buffers, 8);
    let (program, out) = indices(64);
    let pipeline = gpu.compute_pipeline(&program).unwrap();
    let at = gpu.buffer(128 << 20, BufferUsage::STORAGE).unwrap();
    gpu.compute_bind_group(&pipeline, Frequency::Pass, &[Binding::Storage(out, &at)])
        .expect("a binding at the limit");
    drop(at);
    let over = gpu.buffer((128 << 20) + 4, BufferUsage::STORAGE).unwrap();
    let error = gpu
        .compute_bind_group(&pipeline, Frequency::Pass, &[Binding::Storage(out, &over)])
        .unwrap_err();
    assert!(matches!(error, GpuError::Invalid(_)), "{error:?}");
    assert!(
        error
            .to_string()
            .contains("at most 134217728 bytes, the device's storageBindingSize, not a 134217732-byte buffer"),
        "{error}"
    );
}

/// A program that shares `bytes` a workgroup, as floats, each invocation writing its own.
fn sharing(bytes: u32) -> Program {
    let mut builder = ProgramBuilder::compute([64, 1, 1]);
    let mut site = builder.site();
    site.enter(Stage::Compute).unwrap();
    let shared = site.shared(Type::Float, bytes / 4).unwrap();
    let index = site.builtin(Builtin::LocalInvocationIndex);
    let value = site.float(1.0).unwrap();
    let place = Place::new(PlaceRoot::Shared(shared), &[Step::Index(index.expression())]).unwrap();
    site.write(place, value, &[index]).unwrap();
    builder.finish().unwrap()
}

/// A plain device shares WebGPU's 16 KiB a workgroup, and refuses a program past it by name; a
/// device of jess's own shares what the adapter does, never less.
#[test]
fn a_device_shares_what_its_adapter_does_a_workgroup() {
    let Some(gpu) = gpu("a_device_shares_what_its_adapter_does_a_workgroup") else {
        return;
    };
    assert!(gpu.info().workgroup_memory >= 16384, "{}", gpu.info().workgroup_memory);
    let plain = Gpu::headless_plain().unwrap();
    assert_eq!(plain.info().workgroup_memory, 16384);
    plain.compute_pipeline(&sharing(16384)).expect("a program at the limit");
    let error = plain.compute_pipeline(&sharing(16384 + 4)).unwrap_err();
    assert!(matches!(error, GpuError::Invalid(_)), "{error:?}");
    assert!(
        error.to_string().contains(
            "the program shares 16388 bytes a workgroup: the device takes at most 16384, its workgroupMemory limit"
        ),
        "{error}"
    );
    let most = gpu.info().workgroup_memory.min(jess::shader::MOST_SHARED);
    gpu.compute_pipeline(&sharing(most)).expect("a program at its own limit");
}

/// A device whose adapter allows it binds a buffer larger than 256 MiB whole and writes its end.
#[test]
fn a_storage_binding_larger_than_the_default_limits_is_written() {
    // Rows of 16384 workgroups of 64 words, 4 MiB each.
    const ROW: u32 = 16384 * 64;
    const ROWS: u32 = 65;
    const BYTES: u64 = ROW as u64 * ROWS as u64 * 4;
    let test = "a_storage_binding_larger_than_the_default_limits_is_written";
    let Some(gpu) = gpu(test) else {
        return;
    };
    let info = gpu.info();
    if info.max_buffer_size < BYTES || info.max_storage_binding < BYTES {
        eprintln!("SKIPPED {test}: {} binds {} bytes", info.name, info.max_storage_binding);
        return;
    }
    let before = gpu.memory().buffers;
    let (program, out) = indices(ROW);
    let pipeline = gpu.compute_pipeline(&program).unwrap();
    let buffer = gpu.buffer(BYTES, BufferUsage::STORAGE).unwrap();
    assert_eq!(gpu.memory().buffers - before, BYTES);
    let group = gpu
        .compute_bind_group(&pipeline, Frequency::Pass, &[Binding::Storage(out, &buffer)])
        .unwrap();
    gpu.dispatch(&pipeline, [Some(&group), None, None], [ROW / 64, ROWS, 1])
        .unwrap();
    for offset in [0, (256 << 20) - 4, 256 << 20, BYTES - 4] {
        let word = u32::from_le_bytes(gpu.read_buffer(&buffer, offset, 4).unwrap().try_into().unwrap());
        assert_eq!(u64::from(word), offset / 4);
    }
}

/// The plain device's limits hold for ranges too, and a dispatch sees only the range it binds.
#[test]
fn a_dispatch_sees_only_the_ranges_it_binds() {
    let Some(gpu) = gpu("a_dispatch_sees_only_the_ranges_it_binds") else {
        return;
    };
    let (program, [positions_id, velocities_id]) = integrate();
    let pipeline = gpu.compute_pipeline(&program).unwrap();
    let alignment = u64::from(gpu.info().storage_offset_alignment);
    let positions = gpu.buffer(alignment * 4, BufferUsage::STORAGE).unwrap();
    let velocities = gpu.buffer(alignment, BufferUsage::STORAGE).unwrap();
    let ones: Vec<u8> = (0..alignment / 4).flat_map(|_| 1.0f32.to_le_bytes()).collect();
    gpu.write_buffer(&velocities, 0, &ones).unwrap();
    let step = gpu.buffer(16, BufferUsage::UNIFORM).unwrap();
    gpu.write_buffer(&step, 0, &0.5f32.to_le_bytes().repeat(4)).unwrap();
    let range = BufferRange {
        offset: alignment * 2,
        size: Some(32),
    };
    let pass = gpu
        .compute_bind_group(
            &pipeline,
            Frequency::Pass,
            &[
                Binding::Uniform(&step),
                Binding::StorageRange(positions_id, &positions, range),
                Binding::Storage(velocities_id, &velocities),
            ],
        )
        .unwrap();
    gpu.dispatch(&pipeline, [Some(&pass), None, None], [1, 1, 1]).unwrap();
    let found = floats(&gpu.read_buffer(&positions, 0, alignment * 4).unwrap());
    let start = usize::try_from(alignment * 2 / 4).unwrap();
    assert!(
        found[start..start + 8]
            .iter()
            .all(|value| value.to_bits() == 0.5f32.to_bits())
    );
    let outside = found[..start].iter().chain(&found[start + 8..]);
    assert!(outside.into_iter().all(|value| value.to_bits() == 0), "{found:?}");
}

/// A program whose one write is inside `depth` blocks: an `if`, a loop, and so on by turns.
fn nested(depth: usize) -> Program {
    let mut builder = ProgramBuilder::compute([1, 1, 1]);
    let mut site = builder.site();
    let output = site
        .storage(Frequency::Pass, "output", Element::Value(Type::UInt), Access::ReadWrite)
        .unwrap();
    site.enter(Stage::Compute).unwrap();
    let length = site.storage_length(output).unwrap();
    for block in 0..depth {
        if block % 2 == 0 {
            let most = site.uint(1000);
            let condition = site.binary(BinaryOperator::Less, length, most).unwrap();
            site.begin_if(condition).unwrap();
        } else {
            let once = site.uint(1);
            site.begin_loop(once).unwrap();
        }
    }
    if depth == MAX_BLOCKS {
        let condition = site.binary(BinaryOperator::Less, length, length).unwrap();
        assert_eq!(site.begin_if(condition).unwrap_err().kind, ValidationErrorKind::TooDeep);
        assert_eq!(site.begin_loop(length).unwrap_err().kind, ValidationErrorKind::TooDeep);
    }
    let zero = site.uint(0);
    let seven = site.uint(7);
    let place = Place::new(PlaceRoot::Storage(output), &[Step::Index(zero.expression())]).unwrap();
    site.write(place, seven, &[zero]).unwrap();
    for block in (0..depth).rev() {
        if block % 2 == 0 {
            site.end_if().unwrap();
        } else {
            site.end_loop().unwrap();
        }
    }
    builder.finish().unwrap()
}

#[test]
fn the_deepest_program_compiles_on_a_thread_with_a_small_stack() {
    let Some(gpu) = gpu("the_deepest_program") else {
        return;
    };
    // What a main thread has on Windows; a stack that overflows would end the tests. A driver
    // may refuse a program this deep (Direct3D's FXC flattens its ifs past a limit), and says so:
    // what it may not do is take Jess down.
    std::thread::Builder::new()
        .stack_size(1024 * 1024)
        .spawn(move || match gpu.compute_pipeline(&nested(MAX_BLOCKS)) {
            Ok(_) => {}
            Err(GpuError::Backend(refused)) if refused.contains("Internal error") => {}
            Err(error) => panic!("{error:?}"),
        })
        .unwrap()
        .join()
        .unwrap();
}
