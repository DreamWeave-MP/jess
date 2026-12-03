//! Shared halves, barriers, and matrices: what they lower to, and what is refused of them.

use jess::shader::wgsl;
use jess::shader::{
    Access, Element, Frequency, MatrixProblem, ProgramBuilder, Rate, Site, Stage, StorageId, Type, ValidationError,
    ValidationErrorKind,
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
    let matrix = site.matrix().unwrap();
    site.add_matrix(matrix, (halves, [zero, stride]), (input, [zero, stride]))
        .unwrap();
    site.write_matrix(matrix, output, [zero, stride]).unwrap();
    let source = wgsl::lower(&builder.finish().unwrap()).unwrap().source;
    assert!(
        source.starts_with("enable f16;\nenable wgpu_cooperative_matrix;\n"),
        "{source}"
    );
    for line in [
        "var<workgroup> h0: array<f16, 256>;",
        "var<storage, read> b_pass_input: array<f16>;",
        "workgroupBarrier();",
        "l0 = coop_mat16x16<f32, C>();",
        "let left = min(16u, (256u - 16u) / 15u);",
        "let left_at = min(0u, 256u - 16u - 15u * left);",
        "let right = min(16u, (arrayLength(&b_pass_input) - 16u) / 15u);",
        "let to_at = min(0u, arrayLength(&b_pass_output) - 16u - 15u * to);",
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
    assert_eq!(problem(site.halves(8193)), MatrixProblem::Length(8193));
    let halves = site.halves(256).unwrap();
    let short = site.halves(255).unwrap();
    let (zero, stride) = (site.uint(0), site.uint(16));
    let (one, float) = (site.uint(1), site.float(1.0).unwrap());
    let end = site.uint(256);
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
    let matrix = site.matrix().unwrap();
    let at = [zero, stride];
    assert_eq!(
        problem(site.add_matrix(matrix, (short, at), (input, at))),
        MatrixProblem::Short(255)
    );
    assert_eq!(
        problem(site.add_matrix(matrix, (halves, [one, stride]), (input, at))),
        MatrixProblem::PastEnd { last: 256, length: 256 }
    );
    assert_eq!(
        problem(site.add_matrix(matrix, (halves, at), (output, at))),
        MatrixProblem::Input("output".to_owned())
    );
    assert_eq!(
        problem(site.write_matrix(matrix, input, at)),
        MatrixProblem::Output("input".to_owned())
    );
    assert_eq!(
        problem(site.write_matrix(matrix, output, [zero, float])),
        MatrixProblem::Place(Type::Float)
    );
    // A matrix is never a value.
    assert!(matches!(
        site.read_local(matrix).unwrap_err().kind,
        ValidationErrorKind::LocalKindMismatch { .. }
    ));
}

#[test]
fn matrices_are_only_in_a_compute_program() {
    let mut builder = ProgramBuilder::new();
    let mut site = builder.site();
    site.enter(Stage::Vertex).unwrap();
    site.attribute(Rate::Vertex, "position", Type::Vec4f).unwrap();
    assert_eq!(problem(site.halves(256)), MatrixProblem::Stage);
    assert_eq!(problem(site.barrier()), MatrixProblem::Stage);
    assert_eq!(problem(site.matrix()), MatrixProblem::Stage);
}
