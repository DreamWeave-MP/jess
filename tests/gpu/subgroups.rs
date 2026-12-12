//! Subgroups, run in a compute pass: their sizes, their indices, and what their functions give.

use super::gpu;

use jess::gpu::{Binding, BufferUsage, Gpu};
use jess::shader::{
    Access, BinaryOperator, Builtin, Element, Frequency, Function, Place, PlaceRoot, ProgramBuilder, Site, Stage, Step,
    Swizzle, Type, Value,
};

/// The workgroups' size, and how many of them a run has.
const SIZE: u32 = 64;
const GROUPS: u32 = 4;

/// What `map` makes of each invocation's index in the dispatch, a `UInt`, in a compute pass.
fn mapped(gpu: &Gpu, map: impl FnOnce(&mut Site<'_>, Value) -> Value) -> Vec<u32> {
    let mut builder = ProgramBuilder::compute([SIZE, 1, 1]);
    let mut site = builder.site();
    let to = site
        .storage(Frequency::Pass, "to", Element::Value(Type::UInt), Access::ReadWrite)
        .unwrap();
    site.enter(Stage::Compute).unwrap();
    let group = site.builtin(Builtin::WorkgroupId);
    let group = site.swizzle(group, Swizzle::parse("x").unwrap()).unwrap();
    let workgroup = site.uint(SIZE);
    let first = site.binary(BinaryOperator::Multiply, group, workgroup).unwrap();
    let own = site.builtin(Builtin::LocalInvocationIndex);
    let index = site.add(first, own).unwrap();
    let result = map(&mut site, index);
    let place = Place::new(PlaceRoot::Storage(to), &[Step::Index(index.expression())]).unwrap();
    site.write(place, result, &[index]).unwrap();
    let program = builder.finish().unwrap_or_else(|errors| panic!("{errors:#?}"));

    let length = u64::from(SIZE * GROUPS * 4);
    let output = gpu.buffer(length, BufferUsage::STORAGE).unwrap();
    let pipeline = gpu.compute_pipeline(&program).unwrap();
    let group = gpu
        .compute_bind_group(&pipeline, Frequency::Pass, &[Binding::Storage(to, &output)])
        .unwrap();
    gpu.dispatch(&pipeline, [Some(&group), None, None], [GROUPS, 1, 1]).unwrap();
    let read = gpu.read_buffer(&output, 0, length).unwrap();
    read.chunks(4)
        .map(|word| u32::from_le_bytes(word.try_into().unwrap()))
        .collect()
}

/// Each invocation's subgroup, as `values` of its run of `size` neighbours make it.
fn by_subgroup(size: u32, values: impl Fn(&[u32]) -> u32) -> Vec<u32> {
    let indices: Vec<u32> = (0..SIZE * GROUPS).collect();
    indices
        .chunks(size as usize)
        .flat_map(|run| std::iter::repeat_n(values(run), run.len()))
        .collect()
}

#[test]
fn subgroups_add_find_the_largest_and_shuffle() {
    let Some(gpu) = gpu("subgroups_add_find_the_largest_and_shuffle") else {
        return;
    };
    if !gpu.info().subgroups {
        eprintln!("skipping: the device has no subgroups");
        return;
    }
    let [least, most] = gpu.info().subgroup_sizes;
    let sizes = mapped(&gpu, |site, _| site.builtin(Builtin::SubgroupSize));
    let size = sizes[0];
    assert!(sizes.iter().all(|found| *found == size), "{sizes:?}");
    assert!(
        size.is_power_of_two() && (least..=most).contains(&size),
        "{size} of {least} to {most}"
    );

    // Every device met so far keeps neighbouring invocations in a subgroup.
    let indices = mapped(&gpu, |site, _| site.builtin(Builtin::SubgroupInvocationId));
    let expected: Vec<u32> = (0..SIZE * GROUPS).map(|index| index % size).collect();
    assert_eq!(indices, expected);

    let sums = mapped(&gpu, |site, index| site.call(Function::SubgroupAdd, &[index]).unwrap());
    assert_eq!(sums, by_subgroup(size, |run| run.iter().sum()));
    let largest = mapped(&gpu, |site, index| site.call(Function::SubgroupMax, &[index]).unwrap());
    assert_eq!(largest, by_subgroup(size, |run| run[run.len() - 1]));
    if size < 2 {
        return;
    }
    // Every bit below the subgroup's top one, and always the lowest.
    let mask = ((size / 2).max(2) - 1) | 1;
    let shuffled = mapped(&gpu, |site, index| {
        let mask = site.uint(mask);
        site.call(Function::SubgroupShuffleXor, &[index, mask]).unwrap()
    });
    let expected: Vec<u32> = (0..SIZE * GROUPS).map(|index| index ^ mask).collect();
    assert_eq!(shuffled, expected, "a mask of {mask}");
}

#[test]
fn a_device_without_subgroups_refuses_a_program_that_uses_them() {
    if gpu("a_device_without_subgroups_refuses_a_program_that_uses_them").is_none() {
        return;
    }
    let plain = Gpu::headless_plain().unwrap();
    assert!(!plain.info().subgroups);
    let mut builder = ProgramBuilder::compute([SIZE, 1, 1]);
    let mut site = builder.site();
    let to = site
        .storage(Frequency::Pass, "to", Element::Value(Type::UInt), Access::ReadWrite)
        .unwrap();
    site.enter(Stage::Compute).unwrap();
    let invocations = site.builtin(Builtin::SubgroupSize);
    let first = site.uint(0);
    let place = Place::new(PlaceRoot::Storage(to), &[Step::Index(first.expression())]).unwrap();
    site.write(place, invocations, &[first]).unwrap();
    let error = plain.compute_pipeline(&builder.finish().unwrap()).unwrap_err();
    assert_eq!(
        error.to_string(),
        "the program works over subgroups, and this device doesn't: it reports subgroups as false"
    );
}
