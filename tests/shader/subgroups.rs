//! Subgroups: what their functions and built-ins lower to, and where they are refused.

use super::common::assert_valid_wgsl;

use jess::shader::wgsl;
use jess::shader::{
    Access, BinaryOperator, Builtin, Element, Frequency, Function, Place, PlaceRoot, ProgramBuilder, Rate, Site, Stage,
    Step, StorageId, Type, ValidationErrorKind, Value,
};

fn output(site: &mut Site<'_>) -> StorageId {
    site.storage(Frequency::Pass, "output", Element::Value(Type::Float), Access::ReadWrite)
        .unwrap()
}

/// Writes `value` where the invocation's index says.
fn written(site: &mut Site<'_>, output: StorageId, value: Value) {
    let own = site.builtin(Builtin::LocalInvocationIndex);
    let place = Place::new(PlaceRoot::Storage(output), &[Step::Index(own.expression())]).unwrap();
    site.write(place, value, &[own]).unwrap();
}

#[test]
fn subgroup_functions_and_values_lower_to_wgsl_naga_accepts() {
    let mut builder = ProgramBuilder::compute([64, 1, 1]);
    let mut site = builder.site();
    let output = output(&mut site);
    site.enter(Stage::Compute).unwrap();
    let invocations = site.builtin(Builtin::SubgroupSize);
    let invocation = site.builtin(Builtin::SubgroupInvocationId);
    let value = site.convert(Type::Float, invocation).unwrap();
    let sum = site.call(Function::SubgroupAdd, &[value]).unwrap();
    let most = site.call(Function::SubgroupMax, &[invocation]).unwrap();
    assert_eq!(most.ty(), Type::UInt);
    let one = site.uint(1);
    let neighbour = site.call(Function::SubgroupShuffleXor, &[sum, one]).unwrap();
    assert_eq!(neighbour.ty(), Type::Float);
    let most = site.convert(Type::Float, most).unwrap();
    let invocations = site.convert(Type::Float, invocations).unwrap();
    let total = site.add(neighbour, most).unwrap();
    let total = site.add(total, invocations).unwrap();
    written(&mut site, output, total);
    let program = builder.finish().unwrap_or_else(|errors| panic!("{errors:#?}"));
    let module = wgsl::lower(&program).unwrap_or_else(|errors| panic!("{errors:#?}"));
    assert_valid_wgsl(&module);
    // naga takes subgroups without the extension WGSL names for them, and refuses it.
    assert!(!module.source.contains("enable"), "{}", module.source);
    for line in [
        "@builtin(subgroup_size) subgroup_size: u32",
        "@builtin(subgroup_invocation_id) subgroup_invocation_id: u32",
        "subgroupAdd(",
        "subgroupMax(subgroup_invocation_id)",
        "subgroupShuffleXor(",
    ] {
        assert!(module.source.contains(line), "no {line:?} in:\n{}", module.source);
    }
}

#[test]
fn a_program_without_subgroups_enables_none() {
    let mut builder = ProgramBuilder::compute([64, 1, 1]);
    let mut site = builder.site();
    let output = output(&mut site);
    site.enter(Stage::Compute).unwrap();
    let one = site.float(1.0).unwrap();
    written(&mut site, output, one);
    let source = wgsl::lower(&builder.finish().unwrap()).unwrap().source;
    assert!(!source.contains("subgroup"), "{source}");
}

#[test]
fn a_subgroup_function_takes_numbers_and_a_uint_mask() {
    let mut builder = ProgramBuilder::compute([64, 1, 1]);
    let mut site = builder.site();
    site.enter(Stage::Compute).unwrap();
    let yes = site.bool(true);
    let (float, one) = (site.float(1.0).unwrap(), site.int(1));
    for (function, arguments) in [
        (Function::SubgroupAdd, vec![yes]),
        (Function::SubgroupMax, vec![yes]),
        (Function::SubgroupShuffleXor, vec![float, one]),
        (Function::SubgroupShuffleXor, vec![yes, site.uint(1)]),
    ] {
        let error = site.call(function, &arguments).unwrap_err();
        assert!(
            matches!(error.kind, ValidationErrorKind::InvalidOperation { .. }),
            "{}: {error:?}",
            function.name()
        );
    }
}

#[test]
fn a_subgroup_function_is_refused_outside_the_compute_stage() {
    let mut builder = ProgramBuilder::new();
    let mut site = builder.site();
    let position = site.attribute(Rate::Vertex, "position", Type::Vec4f).unwrap();
    let position = site.read_attribute(position);
    site.set_position(position).unwrap();
    let shade = site.attribute(Rate::Vertex, "shade", Type::Float).unwrap();
    let shade = site.read_attribute(shade);
    let shade = site.pass("shade", shade).unwrap();
    let sum = site.call(Function::SubgroupAdd, &[shade]).unwrap();
    let color = site.construct(Type::Vec4f, &[sum]).unwrap();
    site.output(color).unwrap();
    let errors = builder.finish().unwrap_err();
    assert!(
        errors.iter().any(|error| matches!(
            error.kind,
            ValidationErrorKind::SubgroupOutsideCompute {
                function: Function::SubgroupAdd,
                stage: Stage::Fragment,
                ..
            }
        )),
        "{errors:?}"
    );
    assert_eq!(
        errors[0].to_string(),
        "subgroupAdd is used in the fragment stage: subgroups work together in the compute stage"
    );
}

/// Where only some of the workgroup goes, a subgroup's sum depends on which; where its size
/// decides, all of it goes.
#[test]
fn a_subgroup_function_is_called_where_the_whole_workgroup_is() {
    let build = |decided_by: Builtin| {
        let mut builder = ProgramBuilder::compute([64, 1, 1]);
        let mut site = builder.site();
        let output = output(&mut site);
        site.enter(Stage::Compute).unwrap();
        let decider = site.builtin(decided_by);
        let four = site.uint(4);
        let condition = site.binary(BinaryOperator::Less, decider, four).unwrap();
        site.begin_if(condition).unwrap();
        let one = site.float(1.0).unwrap();
        let sum = site.call(Function::SubgroupAdd, &[one]).unwrap();
        written(&mut site, output, sum);
        site.end_if().unwrap();
        builder.finish()
    };
    build(Builtin::SubgroupSize).unwrap_or_else(|errors| panic!("{errors:#?}"));
    let errors = build(Builtin::LocalInvocationIndex).unwrap_err();
    assert!(
        errors.iter().any(|error| matches!(
            error.kind,
            ValidationErrorKind::NonUniformSubgroup {
                function: Function::SubgroupAdd,
                ..
            }
        )),
        "{errors:?}"
    );
    assert!(
        errors[0]
            .to_string()
            .starts_with("subgroupAdd is used where invocations of a workgroup may take different paths"),
        "{}",
        errors[0]
    );
}
