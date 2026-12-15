//! TOML through `@jess/data/toml`, and running files: what load-order scripts use besides
//! records.

use jess::lua::l3i::Runtime;

use super::common::{self, run};

fn lua() -> Runtime {
    common::runtime()
}

#[test]
fn toml_decodes_with_its_layout_through_the_one_codec() {
    run(
        &lua(),
        r#"
        local toml = require("@jess/data/toml")
        local value, layout = toml.decode([[
            zeta = 1
            alpha = 2.5
            flag = true
            list = [1, 2.0, "three"]

            [table.inner]
            name = "x"
            when = 1979-05-27
        ]])
        assert(value.zeta == 1 and value.alpha == 2.5 and value.flag == true)
        local keys = layout[value].keys
        assert(keys[1] == "zeta" and keys[2] == "alpha" and keys[3] == "flag" and keys[4] == "list")
        assert(layout[value].floats.alpha and not layout[value].floats.zeta)
        assert(layout[value.list].floats[2] and not layout[value.list].floats[1])
        assert(value.table.inner.name == "x" and value.table.inner.when == "1979-05-27")
        assert(layout[value.table.inner].datetimes.when and not layout[value.table.inner].datetimes.name)
        assert(not pcall(toml.decode, "key = "))
        assert(jess.toml == nil and not pcall(require, "@jess/toml"))
        "#,
    );
}

/// A runtime that runs a file twice runs what the file holds each time: bytecode is cached by
/// the source it came from, not just by the chunk name.
#[test]
fn a_file_run_again_after_an_edit_runs_the_edit() {
    let root = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("script-support-edited");
    drop(std::fs::remove_dir_all(&root));
    std::fs::create_dir_all(&root).unwrap();
    let script = root.join("edited.jsl");
    let runtime = lua();
    let run_text = |text: &str| {
        std::fs::write(&script, text).unwrap();
        let values = jess::lua::scripts::run_file(&runtime, &script, &[]).unwrap();
        runtime
            .stack()
            .with_frame(|frame| values[0].push_to(frame)?.read::<f64>())
            .unwrap()
    };
    let one = run_text("return 1");
    assert!((one - 1.0).abs() < f64::EPSILON, "{one}");
    let two = run_text("return 2");
    assert!((two - 2.0).abs() < f64::EPSILON, "{two}");
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn each_script_gets_its_own_argument_table() {
    let root = tempfile::tempdir().unwrap();
    let first = root.path().join("first.jsl");
    let second = root.path().join("second.jsl");
    std::fs::write(
        &first,
        r"
        assert(arg == _G.arg and arg[1] == ...)
        assert(table.isfrozen(_G) and coroutine.running() == nil)
        setmetatable(arg, { __index = { marker = true } })
        table.freeze(arg)
        return function() return arg[0], arg[1], arg.marker end
        ",
    )
    .unwrap();
    std::fs::write(
        &second,
        r"
        assert(arg == _G.arg and arg[1] == ... and arg[1] == 'second')
        assert(getmetatable(arg) == nil and not table.isfrozen(arg))
        assert(require('./reader') == 'second')
        arg[1] = 'changed'
        ",
    )
    .unwrap();
    std::fs::write(root.path().join("reader.jsl"), "return arg[1]").unwrap();
    let runtime = lua();
    let values = jess::lua::scripts::run_file(&runtime, &first, &["first".to_owned()]).unwrap();
    let retained = l3i::value::Function::from_value(values[0].clone()).unwrap();
    jess::lua::scripts::run_file(&runtime, &second, &["second".to_owned()]).unwrap();
    let (name, value, marker): (String, String, bool) = retained.invoke(&runtime.stack(), ()).unwrap();
    assert_eq!(std::path::Path::new(&name), first);
    assert_eq!(value, "first");
    assert!(marker);
}

#[test]
fn a_suite_can_first_require_a_module_from_a_callback() {
    let root = tempfile::tempdir().unwrap();
    let script = root.path().join("suite.jsl");
    std::fs::write(root.path().join("reader.jsl"), "return arg[0]").unwrap();
    std::fs::write(
        &script,
        r"
        local suite = require('@jess/test').new()
        suite.it('inherits the entry environment', function()
          assert(coroutine.running() == nil)
          assert(require('./reader') == arg[0])
        end)
        return suite
    ",
    )
    .unwrap();
    let run = jess::lua::testing::run_in(&lua(), &[script]).unwrap();
    assert_eq!((run.passed, run.failed), (1, 0), "{run:?}");
}

#[test]
fn a_failed_load_does_not_publish_arguments_to_preloaded_modules() {
    let root = tempfile::tempdir().unwrap();
    let script = root.path().join("entry.jsl");
    let runtime = lua();
    let reader = runtime.load_function("return function() return _G.arg[1] end").unwrap();
    std::fs::write(&script, "local =").unwrap();
    assert!(jess::lua::scripts::run_file(&runtime, &script, &["failed".to_owned()]).is_err());
    assert!(reader.invoke::<Option<String>, _>(&runtime.stack(), ()).unwrap().is_none());
    std::fs::write(&script, "assert(arg[1] == ...)").unwrap();
    jess::lua::scripts::run_file(&runtime, &script, &["retry".to_owned()]).unwrap();
    assert_eq!(reader.invoke::<String, _>(&runtime.stack(), ()).unwrap(), "retry");
}
