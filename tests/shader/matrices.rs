//! Shared halves, barriers, and matrices: what they lower to, and what is refused of them.

use jess::shader::wgsl;
use jess::shader::{
    Access, BinaryOperator, Builtin, Element, Frequency, LocalId, LocalKind, MatrixMemory, MatrixProblem, Place, PlaceRoot,
    ProgramBuilder, Rate, Side, Site, Stage, Step, StorageId, Sums, Swizzle, Type, ValidationError, ValidationErrorKind,
    Value,
};

fn buffers(site: &mut Site<'_>) -> [StorageId; 2] {
    let input = site
        .storage(Frequency::Pass, "input", Element::Value(Type::UInt), Access::Read)
        .unwrap();
    let output = site
        .storage(Frequency::Pass, "output", Element::Value(Type::Float), Access::ReadWrite)
        .unwrap();
    [input, output]
}

fn problem<T: std::fmt::Debug>(result: Result<T, ValidationError>) -> MatrixProblem {
    match result.unwrap_err().kind {
        ValidationErrorKind::Matrix { problem } => problem,
        other => panic!("{other:?}"),
    }
}

/// Every place is moved inside what holds it, and named before the matrix that reads it.
#[test]
fn a_product_lowers_to_matrices_kept_inside_what_holds_them() {
    let mut builder = ProgramBuilder::compute([32, 1, 1]);
    let mut site = builder.site();
    let [input, output] = buffers(&mut site);
    site.enter(Stage::Compute).unwrap();
    let halves = site.halves(256).unwrap();
    let (zero, stride) = (site.uint(0), site.uint(16));
    let one = site.float(1.0).unwrap();
    site.write_halves(halves, zero, one).unwrap();
    site.barrier().unwrap();
    let matrix = site.matrix(Sums::Float).unwrap();
    site.add_matrix(matrix, (halves, [zero, stride]), (input, [zero, stride]))
        .unwrap();
    site.write_matrix(matrix, MatrixMemory::Storage(output), [zero, stride])
        .unwrap();
    let source = wgsl::lower(&builder.finish().unwrap()).unwrap().source;
    assert!(
        source.starts_with("enable f16;\nenable wgpu_cooperative_matrix;\n"),
        "{source}"
    );
    for line in [
        "var<workgroup> h0: array<f16, 256>;",
        "var<storage, read> b_pass_input: array<f16>;",
        "workgroupBarrier();",
        "storageBarrier();",
        "l0 = coop_mat16x16<f32, C>();",
        "let left = max(min(16u, (256u - 16u) / 15u), 0u) / 8u * 8u;",
        "let left_at = min(0u, 256u - 16u - 15u * left) / 8u * 8u;",
        "let right = max(min(16u, (arrayLength(&b_pass_input) - 16u) / 15u), 0u) / 8u * 8u;",
        "let to = max(min(16u, (arrayLength(&b_pass_output) - 16u) / 15u), 16u) / 4u * 4u;",
        "let to_at = min(0u, arrayLength(&b_pass_output) - 16u - 15u * to) / 4u * 4u;",
        "coopStore(sum, &b_pass_output[to_at], to);",
    ] {
        assert!(source.contains(line), "{line}\n{source}");
    }
}

#[test]
fn a_badly_made_matrix_is_refused() {
    let mut builder = ProgramBuilder::compute([32, 1, 1]);
    let mut site = builder.site();
    let [input, output] = buffers(&mut site);
    site.enter(Stage::Compute).unwrap();
    assert_eq!(problem(site.halves(0)), MatrixProblem::Length(0));
    assert_eq!(problem(site.halves(32769)), MatrixProblem::Length(65538), "two bytes a half");
    let halves = site.halves(256).unwrap();
    let short = site.halves(255).unwrap();
    let (zero, stride) = (site.uint(0), site.uint(16));
    let (one, float) = (site.uint(1), site.float(1.0).unwrap());
    let (eight, end) = (site.uint(8), site.uint(256));
    assert_eq!(
        problem(site.write_halves(halves, end, float)),
        MatrixProblem::PastEnd { last: 256, length: 256 }
    );
    assert_eq!(
        problem(site.write_halves(halves, zero, one)),
        MatrixProblem::Value(Type::UInt)
    );
    assert_eq!(
        problem(site.write_halves(halves, float, float)),
        MatrixProblem::Place(Type::Float)
    );
    let matrix = site.matrix(Sums::Float).unwrap();
    let at = [zero, stride];
    assert_eq!(
        problem(site.add_matrix(matrix, (short, at), (input, at))),
        MatrixProblem::Short(255)
    );
    assert_eq!(
        problem(site.add_matrix(matrix, (halves, [eight, stride]), (input, at))),
        MatrixProblem::PastEnd { last: 263, length: 256 }
    );
    for place in [[one, stride], [zero, one]] {
        let unaligned = MatrixProblem::Unaligned { found: 1, multiple: 8 };
        assert_eq!(problem(site.add_matrix(matrix, (halves, place), (input, at))), unaligned);
        assert_eq!(problem(site.add_matrix(matrix, (halves, at), (input, place))), unaligned);
        assert_eq!(
            problem(site.write_matrix(matrix, MatrixMemory::Storage(output), place)),
            MatrixProblem::Unaligned { found: 1, multiple: 4 }
        );
    }
    let twelve = site.uint(12);
    assert_eq!(
        problem(site.write_matrix(matrix, MatrixMemory::Storage(output), [zero, twelve])),
        MatrixProblem::Overlapping(12)
    );
    assert_eq!(
        problem(site.write_matrix(matrix, MatrixMemory::Storage(output), [zero, zero])),
        MatrixProblem::Overlapping(0)
    );
    assert_eq!(
        problem(site.add_matrix(matrix, (halves, at), (output, at))),
        MatrixProblem::Input("output".to_owned())
    );
    assert_eq!(
        problem(site.write_matrix(matrix, MatrixMemory::Storage(input), at)),
        MatrixProblem::Output("input".to_owned())
    );
    assert_eq!(
        problem(site.write_matrix(matrix, MatrixMemory::Storage(output), [zero, float])),
        MatrixProblem::Place(Type::Float)
    );
    // A matrix is never a value.
    assert!(matches!(
        site.read_local(matrix).unwrap_err().kind,
        ValidationErrorKind::LocalKindMismatch { .. }
    ));
}

/// A matrix of half sums is written to shared halves, as one of floats is to a buffer.
#[test]
fn half_sums_are_written_to_shared_halves() {
    let mut builder = ProgramBuilder::compute([32, 1, 1]);
    let mut site = builder.site();
    let [input, output] = buffers(&mut site);
    site.enter(Stage::Compute).unwrap();
    let halves = site.halves(256).unwrap();
    let short = site.halves(255).unwrap();
    let (zero, one, eight, stride) = (site.uint(0), site.uint(1), site.uint(8), site.uint(16));
    let half = site.matrix(Sums::Half).unwrap();
    let float = site.matrix(Sums::Float).unwrap();
    let to = MatrixMemory::Shared(halves);
    assert_eq!(
        problem(site.write_matrix(half, MatrixMemory::Storage(output), [zero, stride])),
        MatrixProblem::Sums(Sums::Half)
    );
    assert_eq!(
        problem(site.write_matrix(float, to, [zero, stride])),
        MatrixProblem::Sums(Sums::Float)
    );
    assert_eq!(
        problem(site.write_matrix(half, MatrixMemory::Shared(short), [zero, stride])),
        MatrixProblem::Short(255)
    );
    assert_eq!(
        problem(site.write_matrix(half, to, [eight, stride])),
        MatrixProblem::PastEnd { last: 263, length: 256 }
    );
    assert_eq!(
        problem(site.write_matrix(half, to, [one, stride])),
        MatrixProblem::Unaligned { found: 1, multiple: 8 }
    );
    assert_eq!(
        problem(site.write_matrix(half, to, [zero, eight])),
        MatrixProblem::Overlapping(8)
    );
    site.add_matrix(half, (halves, [zero, stride]), (input, [zero, stride]))
        .unwrap();
    site.write_matrix(half, to, [zero, stride]).unwrap();
    site.barrier().unwrap();
    // What the matrix wrote is read back a half at a time, as floats.
    let read = site
        .load(
            Place::new(PlaceRoot::Shared(halves), &[Step::Index(one.expression())]).unwrap(),
            &[one],
        )
        .unwrap();
    let place = Place::new(PlaceRoot::Storage(output), &[Step::Index(one.expression())]).unwrap();
    site.write(place, read, &[one]).unwrap();
    let source = wgsl::lower(&builder.finish().unwrap()).unwrap().source;
    for line in [
        "var l0: coop_mat16x16<f16, C>;",
        "var l1: coop_mat16x16<f32, C>;",
        "l0 = coop_mat16x16<f16, C>();",
        "let to = max(min(16u, (256u - 16u) / 15u), 16u) / 8u * 8u;",
        "let to_at = min(0u, 256u - 16u - 15u * to) / 8u * 8u;",
        "coopStore(sum, &h0[to_at], to);",
        "f32(h0[1u])",
    ] {
        assert!(source.contains(line), "{line}\n{source}");
    }
}

#[test]
fn matrices_are_only_in_a_compute_program() {
    let mut builder = ProgramBuilder::new();
    let mut site = builder.site();
    site.enter(Stage::Vertex).unwrap();
    site.attribute(Rate::Vertex, "position", Type::Vec4f).unwrap();
    assert_eq!(problem(site.halves(256)), MatrixProblem::Stage);
    assert_eq!(problem(site.barrier()), MatrixProblem::Stage);
    assert_eq!(problem(site.matrix(Sums::Float)), MatrixProblem::Stage);
}

/// A compute program whose body has the invocation's own index, its workgroup's, and a matrix.
fn together(body: impl FnOnce(&mut Site<'_>, Value, Value, LocalId, [StorageId; 2])) -> Vec<MatrixProblem> {
    let mut builder = ProgramBuilder::compute([32, 1, 1]);
    let mut site = builder.site();
    let buffers = buffers(&mut site);
    site.enter(Stage::Compute).unwrap();
    let own = site.builtin(Builtin::LocalInvocationIndex);
    let group = site.builtin(Builtin::WorkgroupId);
    let group = site.swizzle(group, Swizzle::parse("x").unwrap()).unwrap();
    let matrix = site.matrix(Sums::Float).unwrap();
    body(&mut site, own, group, matrix, buffers);
    match builder.finish().and_then(|program| wgsl::lower(&program).map(drop)) {
        Ok(()) => Vec::new(),
        Err(errors) => errors
            .into_iter()
            .map(|error| match error.kind {
                ValidationErrorKind::Matrix { problem } => problem,
                other => panic!("{other:?}"),
            })
            .collect(),
    }
}

#[test]
fn what_a_workgroup_does_together_is_where_all_of_it_is() {
    let when = |site: &mut Site<'_>, value: Value| {
        let three = site.uint(3);
        let condition = site.binary(BinaryOperator::Less, value, three).unwrap();
        site.begin_if(condition).unwrap();
    };
    assert_eq!(
        together(|site, own, _, _, _| {
            when(site, own);
            site.barrier().unwrap();
            site.end_if().unwrap();
        }),
        [MatrixProblem::Alone]
    );
    assert_eq!(
        together(|site, _, group, _, _| {
            when(site, group);
            site.barrier().unwrap();
            site.end_if().unwrap();
        }),
        [MatrixProblem::Branched]
    );
    // A loop every invocation of the workgroup takes passes its barrier as often.
    assert_eq!(
        together(|site, _, _, _, _| {
            let count = site.uint(3);
            site.begin_loop(count).unwrap();
            site.barrier().unwrap();
            site.end_loop().unwrap();
        }),
        []
    );
    assert_eq!(
        together(|site, own, _, matrix, [_, output]| {
            when(site, own);
            let zero = site.uint(0);
            let stride = site.uint(16);
            site.write_matrix(matrix, MatrixMemory::Storage(output), [zero, stride])
                .unwrap();
            site.end_if().unwrap();
        }),
        [MatrixProblem::Alone]
    );
    // What decides it through a local is followed.
    assert_eq!(
        together(|site, own, _, _, _| {
            let local = site.var(own).unwrap();
            let value = site.read_local(local).unwrap();
            when(site, value);
            site.barrier().unwrap();
            site.end_if().unwrap();
        }),
        [MatrixProblem::Alone]
    );
    // naga takes any local for one that varies, where a matrix is.
    assert_eq!(
        together(|site, _, group, matrix, [_, output]| {
            let local = site.var(group).unwrap();
            let value = site.read_local(local).unwrap();
            when(site, value);
            site.barrier().unwrap();
            let zero = site.uint(0);
            let stride = site.uint(16);
            site.write_matrix(matrix, MatrixMemory::Storage(output), [zero, stride])
                .unwrap();
            site.end_if().unwrap();
        }),
        [MatrixProblem::Branched, MatrixProblem::Local]
    );
    assert_eq!(
        together(|site, own, _, matrix, [_, output]| {
            let stride = site.uint(16);
            site.write_matrix(matrix, MatrixMemory::Storage(output), [own, stride])
                .unwrap();
        }),
        [MatrixProblem::Apart]
    );
    assert_eq!(
        together(|site, _, group, matrix, [_, output]| {
            let stride = site.uint(16);
            site.write_matrix(matrix, MatrixMemory::Storage(output), [group, stride])
                .unwrap();
        }),
        []
    );
}

/// A matrix is its subgroup's: where it is may differ between subgroups, by `subgroupId`, though
/// what decides whether it is reached may not.
#[test]
fn a_matrix_is_placed_by_its_subgroup() {
    let by = |site: &mut Site<'_>, builtin: Builtin| {
        let index = site.builtin(builtin);
        let tile = site.uint(256);
        site.binary(BinaryOperator::Multiply, index, tile).unwrap()
    };
    assert_eq!(
        together(|site, _, _, matrix, [_, output]| {
            let at = by(site, Builtin::SubgroupId);
            let stride = site.uint(16);
            site.write_matrix(matrix, MatrixMemory::Storage(output), [at, stride])
                .unwrap();
        }),
        []
    );
    // Through a local too, and with how many subgroups there are.
    assert_eq!(
        together(|site, _, _, matrix, [input, _]| {
            let at = by(site, Builtin::SubgroupId);
            let count = site.builtin(Builtin::NumSubgroups);
            let at = site.binary(BinaryOperator::Add, at, count).unwrap();
            let local = site.var(at).unwrap();
            let at = site.read_local(local).unwrap();
            let right = site.factor(Side::Right).unwrap();
            let stride = site.uint(16);
            site.load_factor(right, MatrixMemory::Storage(input), [at, stride]).unwrap();
            let left = site.factor(Side::Left).unwrap();
            site.add_product(matrix, left, right).unwrap();
        }),
        []
    );
    assert_eq!(
        together(|site, _, _, matrix, [_, output]| {
            let at = by(site, Builtin::SubgroupInvocationId);
            let stride = site.uint(16);
            site.write_matrix(matrix, MatrixMemory::Storage(output), [at, stride])
                .unwrap();
        }),
        [MatrixProblem::Apart]
    );
    // A subgroup may reach a matrix without the rest of its workgroup, but not a barrier.
    let first = |site: &mut Site<'_>| {
        let index = site.builtin(Builtin::SubgroupId);
        let one = site.uint(1);
        let condition = site.binary(BinaryOperator::Less, index, one).unwrap();
        site.begin_if(condition).unwrap();
    };
    assert_eq!(
        together(|site, _, _, matrix, [_, output]| {
            first(site);
            let zero = site.uint(0);
            let stride = site.uint(16);
            site.write_matrix(matrix, MatrixMemory::Storage(output), [zero, stride])
                .unwrap();
            site.end_if().unwrap();
        }),
        []
    );
    assert_eq!(
        together(|site, _, _, _, _| {
            first(site);
            site.barrier().unwrap();
            site.end_if().unwrap();
        }),
        [MatrixProblem::Alone]
    );
    // An invocation's own place still decides for itself alone.
    assert_eq!(
        together(|site, _, _, matrix, [_, output]| {
            let index = site.builtin(Builtin::SubgroupInvocationId);
            let one = site.uint(1);
            let condition = site.binary(BinaryOperator::Less, index, one).unwrap();
            site.begin_if(condition).unwrap();
            let zero = site.uint(0);
            let stride = site.uint(16);
            site.write_matrix(matrix, MatrixMemory::Storage(output), [zero, stride])
                .unwrap();
            site.end_if().unwrap();
        }),
        [MatrixProblem::Alone]
    );
}

/// Factors are loaded once and multiplied into any number of matrices: a left one from shared
/// halves read across, a right one from a buffer read down.
#[test]
fn factors_lower_to_loads_and_products() {
    let mut builder = ProgramBuilder::compute([32, 1, 1]);
    let mut site = builder.site();
    let [input, output] = buffers(&mut site);
    site.enter(Stage::Compute).unwrap();
    let halves = site.halves(256).unwrap();
    let (zero, stride) = (site.uint(0), site.uint(16));
    let one = site.float(1.0).unwrap();
    site.write_halves(halves, zero, one).unwrap();
    site.barrier().unwrap();
    let (first, second) = (site.matrix(Sums::Float).unwrap(), site.matrix(Sums::Float).unwrap());
    let left = site.factor(Side::Left).unwrap();
    let right = site.factor(Side::Right).unwrap();
    site.load_factor(left, MatrixMemory::Shared(halves), [zero, stride]).unwrap();
    site.load_factor(right, MatrixMemory::Storage(input), [zero, stride]).unwrap();
    site.add_product(first, left, right).unwrap();
    site.add_product(second, left, right).unwrap();
    site.write_matrix(first, MatrixMemory::Storage(output), [zero, stride])
        .unwrap();
    site.write_matrix(second, MatrixMemory::Storage(output), [stride, stride])
        .unwrap();
    let source = wgsl::lower(&builder.finish().unwrap()).unwrap().source;
    for line in [
        "var<storage, read> b_pass_input: array<f16>;",
        "var l2: coop_mat16x16<f16, A>;",
        "var l3: coop_mat16x16<f16, B>;",
        "let source = max(min(16u, (256u - 16u) / 15u), 0u) / 8u * 8u;",
        "l2 = coopLoadT<coop_mat16x16<f16, A>>(&h0[source_at], source);",
        "let source = max(min(16u, (arrayLength(&b_pass_input) - 16u) / 15u), 0u) / 8u * 8u;",
        "l3 = coopLoad<coop_mat16x16<f16, B>>(&b_pass_input[source_at], source);",
        "l0 = coopMultiplyAdd(l2, l3, l0);",
        "l1 = coopMultiplyAdd(l2, l3, l1);",
    ] {
        assert!(source.contains(line), "{line}\n{source}");
    }
}

#[test]
fn a_badly_used_factor_is_refused() {
    let mut builder = ProgramBuilder::compute([32, 1, 1]);
    let mut site = builder.site();
    let [input, output] = buffers(&mut site);
    site.enter(Stage::Compute).unwrap();
    let halves = site.halves(256).unwrap();
    let short = site.halves(255).unwrap();
    let (zero, one, stride) = (site.uint(0), site.uint(1), site.uint(16));
    let matrix = site.matrix(Sums::Float).unwrap();
    let left = site.factor(Side::Left).unwrap();
    let right = site.factor(Side::Right).unwrap();
    let at = [zero, stride];
    let mismatch = |result: Result<(), ValidationError>| match result.unwrap_err().kind {
        ValidationErrorKind::LocalKindMismatch { expected } => expected,
        other => panic!("{other:?}"),
    };
    assert_eq!(mismatch(site.add_product(matrix, right, left)), LocalKind::Factor(Side::Left));
    assert_eq!(mismatch(site.add_product(matrix, left, left)), LocalKind::Factor(Side::Right));
    assert_eq!(mismatch(site.add_product(left, left, right)), LocalKind::Matrix(Sums::Float));
    assert_eq!(
        mismatch(site.load_factor(matrix, MatrixMemory::Shared(halves), at)),
        LocalKind::Factor(Side::Left)
    );
    assert_eq!(
        problem(site.load_factor(left, MatrixMemory::Shared(short), at)),
        MatrixProblem::Short(255)
    );
    assert_eq!(
        problem(site.load_factor(left, MatrixMemory::Shared(halves), [stride, stride])),
        MatrixProblem::PastEnd { last: 271, length: 256 }
    );
    assert_eq!(
        problem(site.load_factor(right, MatrixMemory::Storage(input), [one, stride])),
        MatrixProblem::Unaligned { found: 1, multiple: 8 }
    );
    assert_eq!(
        problem(site.load_factor(right, MatrixMemory::Storage(output), at)),
        MatrixProblem::Input("output".to_owned())
    );
    // A factor is never a value.
    assert!(matches!(
        site.read_local(left).unwrap_err().kind,
        ValidationErrorKind::LocalKindMismatch { .. }
    ));
}

#[test]
fn a_factor_is_loaded_where_all_of_the_workgroup_is() {
    assert_eq!(
        together(|site, own, _, matrix, [input, _]| {
            let three = site.uint(3);
            let condition = site.binary(BinaryOperator::Less, own, three).unwrap();
            let (left, right) = (site.factor(Side::Left).unwrap(), site.factor(Side::Right).unwrap());
            let at = [site.uint(0), site.uint(16)];
            site.begin_if(condition).unwrap();
            site.load_factor(right, MatrixMemory::Storage(input), at).unwrap();
            site.add_product(matrix, left, right).unwrap();
            site.end_if().unwrap();
        }),
        [MatrixProblem::Alone, MatrixProblem::Alone]
    );
    assert_eq!(
        together(|site, own, _, _, [input, _]| {
            let right = site.factor(Side::Right).unwrap();
            let stride = site.uint(16);
            site.load_factor(right, MatrixMemory::Storage(input), [own, stride]).unwrap();
        }),
        [MatrixProblem::Apart]
    );
}

/// A matrix of float sums is written to shared floats, which a factor is never read from.
#[test]
fn float_sums_are_written_to_shared_floats() {
    let mut builder = ProgramBuilder::compute([32, 1, 1]);
    let mut site = builder.site();
    let [_, output] = buffers(&mut site);
    site.enter(Stage::Compute).unwrap();
    let floats = site.shared(Type::Float, 256).unwrap();
    let vectors = site.shared(Type::Vec4f, 256).unwrap();
    let (zero, four, stride) = (site.uint(0), site.uint(4), site.uint(16));
    let half = site.matrix(Sums::Half).unwrap();
    let float = site.matrix(Sums::Float).unwrap();
    let to = MatrixMemory::Shared(floats);
    assert_eq!(
        problem(site.write_matrix(half, to, [zero, stride])),
        MatrixProblem::Sums(Sums::Half)
    );
    assert_eq!(
        problem(site.write_matrix(float, MatrixMemory::Shared(vectors), [zero, stride])),
        MatrixProblem::Sums(Sums::Float)
    );
    assert_eq!(
        problem(site.write_matrix(float, to, [four, stride])),
        MatrixProblem::PastEnd { last: 259, length: 256 }
    );
    let left = site.factor(Side::Left).unwrap();
    assert_eq!(
        problem(site.load_factor(left, MatrixMemory::Shared(floats), [zero, stride])),
        MatrixProblem::NotHalves
    );
    site.write_matrix(float, to, [zero, stride]).unwrap();
    site.barrier().unwrap();
    let read = site
        .load(
            Place::new(PlaceRoot::Shared(floats), &[Step::Index(four.expression())]).unwrap(),
            &[four],
        )
        .unwrap();
    let place = Place::new(PlaceRoot::Storage(output), &[Step::Index(four.expression())]).unwrap();
    site.write(place, read, &[four]).unwrap();
    let source = wgsl::lower(&builder.finish().unwrap()).unwrap().source;
    for line in [
        "var<workgroup> h0: array<f32, 256>;",
        "let to_at = min(0u, 256u - 16u - 15u * to) / 4u * 4u;",
        "coopStore(sum, &h0[to_at], to);",
    ] {
        assert!(source.contains(line), "{line}\n{source}");
    }
}

/// Bools a workgroup holds alike, combined, decide alike: logic lowers to what doesn't short-circuit,
/// which naga would otherwise take through a local that varies.
#[test]
fn combined_conditions_keep_a_matrix_together_for_naga() {
    let mut builder = ProgramBuilder::compute([32, 1, 1]);
    let mut site = builder.site();
    let [_, output] = buffers(&mut site);
    site.enter(Stage::Compute).unwrap();
    let group = site.builtin(Builtin::WorkgroupId);
    let group = site.swizzle(group, Swizzle::parse("x").unwrap()).unwrap();
    let matrix = site.matrix(Sums::Float).unwrap();
    let (one, three) = (site.uint(1), site.uint(3));
    let below = site.binary(BinaryOperator::Less, group, three).unwrap();
    let above = site.binary(BinaryOperator::Greater, group, one).unwrap();
    let both = site.binary(BinaryOperator::And, below, above).unwrap();
    let either = site.binary(BinaryOperator::Or, both, below).unwrap();
    let halves = site.halves(256).unwrap();
    let (zero, stride) = (site.uint(0), site.uint(16));
    site.barrier().unwrap();
    site.begin_if(either).unwrap();
    let (left, right) = (site.factor(Side::Left).unwrap(), site.factor(Side::Right).unwrap());
    site.load_factor(left, MatrixMemory::Shared(halves), [zero, stride]).unwrap();
    site.load_factor(right, MatrixMemory::Shared(halves), [zero, stride]).unwrap();
    site.add_product(matrix, left, right).unwrap();
    site.write_matrix(matrix, MatrixMemory::Storage(output), [zero, stride])
        .unwrap();
    site.end_if().unwrap();
    let source = wgsl::lower(&builder.finish().unwrap()).unwrap().source;
    let parsed = naga::front::wgsl::parse_str(&source).unwrap_or_else(|error| panic!("{error}\n{source}"));
    naga::valid::Validator::new(naga::valid::ValidationFlags::all(), naga::valid::Capabilities::all())
        .validate(&parsed)
        .unwrap_or_else(|error| panic!("naga rejects it: {error:?}\n{source}"));
}
