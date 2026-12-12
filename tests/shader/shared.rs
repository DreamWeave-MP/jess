//! Arrays a workgroup shares: what they lower to, and what is refused of them.

use jess::shader::wgsl;
use jess::shader::{
    Access, BinaryOperator, Builtin, Element, Frequency, MatrixProblem, Place, PlaceProblem, PlaceRoot, ProgramBuilder,
    Rate, SharedId, Site, Stage, Step, StorageId, Type, ValidationError, ValidationErrorKind, Value,
};

fn output(site: &mut Site<'_>) -> StorageId {
    site.storage(Frequency::Pass, "output", Element::Value(Type::Float), Access::ReadWrite)
        .unwrap()
}

fn at(shared: SharedId, index: Value) -> Place {
    Place::new(PlaceRoot::Shared(shared), &[Step::Index(index.expression())]).unwrap()
}

fn problem<T: std::fmt::Debug>(result: Result<T, ValidationError>) -> ValidationErrorKind {
    result.unwrap_err().kind
}

/// What each invocation writes, the others read after the barrier.
#[test]
fn a_shared_array_is_written_waited_for_and_read() {
    let mut builder = ProgramBuilder::compute([64, 1, 1]);
    let mut site = builder.site();
    let output = output(&mut site);
    site.enter(Stage::Compute).unwrap();
    let sums = site.shared(Type::Float, 64).unwrap();
    let vectors = site.shared(Type::Vec4u, 8).unwrap();
    let own = site.builtin(Builtin::LocalInvocationIndex);
    let float = site.convert(Type::Float, own).unwrap();
    site.write(at(sums, own), float, &[own]).unwrap();
    site.barrier().unwrap();
    let one = site.uint(1);
    let next = site.binary(BinaryOperator::Add, own, one).unwrap();
    let neighbour = site.load(at(sums, next), &[next]).unwrap();
    assert_eq!(neighbour.ty(), Type::Float);
    let zero = site.uint(0);
    let vector = site.load(at(vectors, zero), &[zero]).unwrap();
    assert_eq!(vector.ty(), Type::Vec4u);
    let place = Place::new(PlaceRoot::Storage(output), &[Step::Index(own.expression())]).unwrap();
    site.write(place, neighbour, &[own]).unwrap();
    let program = builder.finish().unwrap();
    let source = wgsl::lower(&program).unwrap().source;
    for expected in [
        "var<workgroup> h0: array<f32, 64>;",
        "var<workgroup> h1: array<vec4<u32>, 8>;",
        "workgroupBarrier();",
    ] {
        assert!(source.contains(expected), "{expected} in\n{source}");
    }
    assert!(!source.contains("enable"), "an array of values needs no extension:\n{source}");
}

#[test]
fn a_badly_made_shared_array_is_refused() {
    let mut builder = ProgramBuilder::compute([64, 1, 1]);
    let mut site = builder.site();
    site.enter(Stage::Compute).unwrap();
    let matrix = |kind| match kind {
        ValidationErrorKind::Matrix { problem } => problem,
        other => panic!("{other:?}"),
    };
    assert_eq!(
        matrix(problem(site.shared(Type::Bool, 4))),
        MatrixProblem::Element(Type::Bool)
    );
    assert_eq!(
        matrix(problem(site.shared(Type::Mat4f, 4))),
        MatrixProblem::Element(Type::Mat4f)
    );
    assert_eq!(matrix(problem(site.shared(Type::Float, 0))), MatrixProblem::Length(0));
    // A Vec3f takes the sixteen bytes of a Vec4f in an array.
    assert_eq!(matrix(problem(site.shared(Type::Vec3f, 4097))), MatrixProblem::Length(65552));
    let floats = site.shared(Type::Float, 4).unwrap();
    let halves = site.halves(16).unwrap();
    let four = site.uint(4);
    assert!(matches!(
        problem(site.load(at(floats, four), &[four])),
        ValidationErrorKind::InvalidPlace {
            problem: PlaceProblem::IndexOutOfRange { index: 4, length: 4 },
            ..
        }
    ));
    // Halves are read as floats, inside them, and written only as halves.
    let zero = site.uint(0);
    assert_eq!(site.load(at(halves, zero), &[zero]).unwrap().ty(), Type::Float);
    let sixteen = site.uint(16);
    assert!(matches!(
        problem(site.load(at(halves, sixteen), &[sixteen])),
        ValidationErrorKind::InvalidPlace {
            problem: PlaceProblem::IndexOutOfRange { index: 16, length: 16 },
            ..
        }
    ));
    let one = site.float(1.0).unwrap();
    assert!(matches!(
        problem(site.write(at(halves, zero), one, &[zero])),
        ValidationErrorKind::InvalidWrite {
            problem: PlaceProblem::Halves
        }
    ));
    let whole = site.uint(7);
    assert!(matches!(
        problem(site.write(at(floats, zero), whole, &[zero])),
        ValidationErrorKind::WriteType {
            place: Type::Float,
            value: Type::UInt
        }
    ));
}

/// Shared memory takes 64 KiB in all, whatever it holds: here 32 KiB of vectors and a half more than
/// 32 KiB of halves.
#[test]
fn what_a_workgroup_shares_fits_in_sixty_four_kilobytes() {
    let mut builder = ProgramBuilder::compute([64, 1, 1]);
    let mut site = builder.site();
    site.enter(Stage::Compute).unwrap();
    site.shared(Type::Vec4f, 2048).unwrap();
    site.halves(16385).unwrap();
    let errors = builder.finish().unwrap_err();
    assert!(
        errors.iter().any(|error| matches!(
            error.kind,
            ValidationErrorKind::Matrix {
                problem: MatrixProblem::Length(65538)
            }
        )),
        "{errors:?}"
    );
}

#[test]
fn shared_memory_is_only_in_a_compute_program() {
    let mut builder = ProgramBuilder::new();
    let mut site = builder.site();
    site.enter(Stage::Vertex).unwrap();
    site.attribute(Rate::Vertex, "position", Type::Vec4f).unwrap();
    assert_eq!(
        problem(site.shared(Type::Float, 4)),
        ValidationErrorKind::Matrix {
            problem: MatrixProblem::Stage
        }
    );
}

/// Another invocation may have written it since: a barrier decided by it may not be reached by all.
#[test]
fn a_shared_read_varies_across_the_workgroup() {
    let mut builder = ProgramBuilder::compute([64, 1, 1]);
    let mut site = builder.site();
    site.enter(Stage::Compute).unwrap();
    let flags = site.shared(Type::UInt, 1).unwrap();
    let zero = site.uint(0);
    let flag = site.load(at(flags, zero), &[zero]).unwrap();
    let condition = site.binary(BinaryOperator::Equal, flag, zero).unwrap();
    site.begin_if(condition).unwrap();
    site.barrier().unwrap();
    site.end_if().unwrap();
    let errors = builder.finish().unwrap_err();
    assert!(
        errors.iter().any(|error| matches!(
            error.kind,
            ValidationErrorKind::Matrix {
                problem: MatrixProblem::Alone
            }
        )),
        "{errors:?}"
    );
}
