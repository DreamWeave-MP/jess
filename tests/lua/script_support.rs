//! TOML through `@jess/data/toml`, and running files: what load-order scripts use besides
//! records.

use jess::lua::l3i::Runtime;

use super::common::{self, run};

fn lua() -> Runtime {
    common::runtime()
}

#[test]
fn package_exports_survive_while_loose_module_caches_are_collectible() {
    let root = tempfile::tempdir().unwrap();
    let script = root.path().join("entry.jsl");
    std::fs::write(root.path().join("reader.jsl"), "return { read = function() return arg end }").unwrap();
    std::fs::write(
        &script,
        r"
        return require('@jess/json'), require('./reader')
        ",
    )
    .unwrap();
    let runtime = lua();
    let run = || jess::lua::scripts::run_file(&runtime, &script, &[]).unwrap();
    let first = run();
    let second = run();
    assert_eq!(first[0], second[0]);
    assert_ne!(first[1], second[1]);
    let released = runtime
        .load_function(
            r"
            return function(value)
                local weak = setmetatable({ value }, { __mode = 'v' })
                return function() return weak[1] == nil end
            end
            ",
        )
        .unwrap();
    let probe: l3i::value::Function = released.invoke(&runtime.stack(), (&first[1],)).unwrap();
    assert!(!probe.invoke::<bool, _>(&runtime.stack(), ()).unwrap());
    drop(first);
    runtime.collect_garbage();
    runtime.collect_garbage();
    assert!(probe.invoke::<bool, _>(&runtime.stack(), ()).unwrap());
}

#[test]
fn relative_modules_are_cached_for_one_script_invocation() {
    let root = tempfile::tempdir().unwrap();
    let script = root.path().join("entry.jsl");
    std::fs::write(root.path().join("reader.jsl"), "return function() return arg[1] end").unwrap();
    std::fs::write(
        &script,
        "local read = require('./reader')\nassert(read == require('./reader'))\nassert(read() == ...)",
    )
    .unwrap();
    let runtime = lua();
    for expected in ["first", "second"] {
        jess::lua::scripts::run_file(&runtime, &script, &[expected.to_owned()]).unwrap();
    }
}

#[test]
fn deferred_imports_keep_the_invocation_that_created_the_callback() {
    let root = tempfile::tempdir().unwrap();
    let script = root.path().join("entry.jsl");
    std::fs::write(root.path().join("reader.jsl"), "return arg[1]").unwrap();
    std::fs::write(
        root.path().join("lazy.jsl"),
        "return function() return require('./reader') end",
    )
    .unwrap();
    std::fs::write(&script, "return require('./lazy')").unwrap();
    let runtime = lua();
    let run = |argument: &str| {
        let values = jess::lua::scripts::run_file(&runtime, &script, &[argument.to_owned()]).unwrap();
        l3i::value::Function::from_value(values[0].clone()).unwrap()
    };
    let first = run("first");
    let second = run("second");
    assert_eq!(first.invoke::<String, _>(&runtime.stack(), ()).unwrap(), "first");
    assert_eq!(second.invoke::<String, _>(&runtime.stack(), ()).unwrap(), "second");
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

#[test]
fn script_instances_keep_private_relative_imports_and_share_named_exports() {
    let root = tempfile::tempdir().unwrap();
    let write = |path: &str, source: &str| std::fs::write(root.path().join(path), source).unwrap();
    write("counter.jsl", "local n = 0 return function() n += 1 return n end");
    write("reader.jsl", "return function() return require('./counter')() end");
    std::fs::create_dir(root.path().join("nested")).unwrap();
    write("nested/counter.jsl", "return function() return 101 end");
    write("nested/reader.jsl", "return function() return require('./counter')() end");
    write("broken.jsl", "return false");
    write(
        "behaviour.jsl",
        r"
        local read = require('./reader')
        local entity = require('@app/self')
        local start = ...
        assert(table.isfrozen(_G) and not getfenv)
        return {
            step = function(delta) return entity, start + delta + read(), require('@jess/json') end,
            again = function() return require('./counter')() end,
            retain = function() return require('./nested/reader') end,
        }
    ",
    );
    write(
        "entry.jsl",
        r"
        local script = require('@jess/script')
        local sandbox = require('@dream/sandbox')
        assert(not pcall(sandbox.compile, 'denied', 'return 1'))
        assert(script.load('@jess/json'))
        local ok, template = pcall(script.load, './behaviour')
        assert(ok, tostring(template))
        local modules = { ['@app/self'] = 'first' }
        local first = template:instantiate({ modules = modules }, 10)
        modules['@app/self'] = 'second'
        local second = template:instantiate({ modules = modules }, 20)
        local id, count, json = first:call('step', 4)
        assert(id == 'first' and count == 15 and json == require('@jess/json'))
        assert(first:call('again') == 2)
        local other, nextCount = second:call('step', 3)
        assert(other == 'second' and nextCount == 24)
        assert(not pcall(first.call, first, 'missing'))
        local retained = first:call('retain')
        first:close()
        assert(retained() == 101)
        assert(not pcall(first.call, first, 'step', 1))
        assert(second:call('again') == 2)
        local broken = script.load('./broken')
        assert(not pcall(broken.instantiate, broken))
    ",
    );
    jess::lua::scripts::run_file(&lua(), &root.path().join("entry.jsl"), &[]).unwrap();
}

#[test]
fn script_instances_and_the_files_they_require_see_the_jess_global() {
    let root = tempfile::tempdir().unwrap();
    let write = |path: &str, source: &str| std::fs::write(root.path().join(path), source).unwrap();
    write("helper.jsl", "return function() return jess.version end");
    write(
        "child.jsl",
        r"
        local helper = require('./helper')
        assert(jess == require('jess') and table.isfrozen(_G))
        assert(arg == nil, 'the arguments come through ...')
        return { versions = function() return jess.version, helper() end }
    ",
    );
    write(
        "entry.jsl",
        r"
        local child = require('@jess/script').load('./child'):instantiate()
        local own, helped = child:call('versions')
        assert(own == jess.version and helped == jess.version)
    ",
    );
    jess::lua::scripts::run_file(&lua(), &root.path().join("entry.jsl"), &[]).unwrap();
}

#[test]
fn sandbox_source_needs_a_grant_and_generates_typed_stubs() {
    let runtime =
        jess::lua::runtime_with_capabilities(jess::lua::Options::default(), &["script.compile".to_owned()]).unwrap();
    let source = r"
        local sandbox = require('@dream/sandbox')
        local chunk = sandbox.compile('sum', 'local value = ... return value + 1')
        local instance = sandbox.create({ name = 'sum' })
        assert(instance:run(chunk, 3) == 4)
        instance:close()
    ";
    run(&runtime, source);
    let report = common::type_check(source);
    assert!(report.is_empty(), "{report}");
    let report = common::type_check(
        "local script = require('@jess/script') local value = script.load('./x'):instantiate() value:call('step', 1) value:close()",
    );
    assert!(report.is_empty(), "{report}");
}
