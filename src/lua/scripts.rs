//! File and module execution through the runtime's ordinary loading and require paths.

use std::path::Path;

use l3i::Runtime;
use l3i::bind::Call;
use l3i::runtime::{CallContext, CallKind, MemoryCategory};
use l3i::userdata::Userdata;
use l3i::value::{Function, Table, Value};

use crate::lua::require::{self, Requirer};
use crate::lua::{error, state};

/// A normalized virtual script path.
#[must_use]
pub fn script_name(entry: &str) -> String {
    entry.replace('\\', "/").to_lowercase()
}

fn script_call(runtime: &Runtime) -> l3i::runtime::CallScope<'_> {
    runtime.call_scope(
        CallContext {
            id: 1,
            category: MemoryCategory(0),
        },
        CallKind::ScriptCall,
    )
}

/// The chunk name a loose script at `path` loads with: `@` and the path, with `./` in front of a
/// relative path whose first name holds an `@` or a `:`.
///
/// A package module's chunk is `@<id>@<version>/...` and the built-in decoder's
/// `@jess:bootstrap/...`, and `require` gives a chunk the package scope its name names. With the
/// `./`, a script can't be taken for one of them, whatever its file is called.
pub(crate) fn chunk_name(path: &str) -> String {
    let first = path.split(['/', '\\']).next().unwrap_or_default();
    if Path::new(path).is_absolute() || !first.contains(['@', ':']) {
        return format!("@{path}");
    }
    format!("@./{path}")
}

/// Loads a named source chunk as a function.
///
/// # Errors
/// Returns a compilation error or an error if the runtime has no Jess host state.
pub fn load(runtime: &Runtime, name: &str, source: &[u8]) -> l3i::Result<Function> {
    let jess = state(runtime)?;
    jess.load(&runtime.stack(), &chunk_name(name), source)
}

/// Runs a file, passing its arguments through `...` and the global `arg` table.
///
/// # Errors
/// Returns a file-read, compilation, or script error.
pub fn run_file(runtime: &Runtime, path: &Path, args: &[String]) -> l3i::Result<Vec<Value>> {
    require_jsl(path)?;
    let source = std::fs::read(path).map_err(|source| error(format!("failed to read '{}': {source}", path.display())))?;
    let name = path.display().to_string();
    let chunk = chunk_name(&name);
    run_script(runtime, &chunk, &chunk, &name, &source, args)
}

/// `source` without a shebang line.
///
/// A first line starting with `#!` is blanked, its newline kept, so an executable script
/// (`#!/usr/bin/env jess`) compiles and keeps its line numbers; anything else is returned as it is.
/// Luau has no notion of a shebang, so every reader of a source does this before parsing: the
/// loader, the checker, and the style checker.
#[must_use]
pub fn strip_shebang(source: &str) -> &str {
    if !source.starts_with("#!") {
        return source;
    }
    source.find('\n').map_or("", |end| &source[end..])
}

/// Refuses a script that isn't a `.jsl` file: jess's sources are `.jsl`, the only extension its
/// `require`, its manifests, and its checker take, and a script run from the command line is no
/// exception.
///
/// # Errors
///
/// Returns an error naming the path when its extension isn't `jsl`.
pub fn require_jsl(path: &Path) -> l3i::Result<()> {
    if path
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("jsl"))
    {
        return Ok(());
    }
    Err(error(format!(
        "'{}' isn't a .jsl file: jess runs .jsl sources, and nothing else",
        path.display()
    )))
}

pub(crate) fn run_entry(
    runtime: &Runtime,
    module: &super::package::PackageModule,
    args: &[String],
) -> l3i::Result<Vec<Value>> {
    run_script(
        runtime,
        &module.key,
        &module.chunk,
        module.chunk.trim_start_matches('@'),
        &module.source,
        args,
    )
}

/// Keep the argument table local to this invocation, even when a previous
/// script retained it, gave it a metatable or froze it.
fn run_script(
    runtime: &Runtime,
    key: &str,
    chunk: &str,
    name: &str,
    source: &[u8],
    args: &[String],
) -> l3i::Result<Vec<Value>> {
    let jess = state(runtime)?;
    let arg = if jess.script_started.get() {
        Table::new(&runtime.stack(), args.len(), 1)?
    } else {
        // An entrypoint may already have taken ownership of the reserved table.
        // Never let it supply arguments or a metatable to the entry script.
        let stack = runtime.stack();
        let first = jess.load(
            &stack,
            "=jess.arguments",
            b"if table.isfrozen(arg) or getmetatable(arg) ~= nil or next(arg) ~= nil then return {} end return arg",
        )?;
        first.invoke::<Table, _>(&stack, ())?
    };
    let loader = super::environment_loader(runtime, Some(&arg))?;
    let stack = runtime.stack();
    let function = loader.with_stack(&stack, |scope| jess.load_as(scope, key, chunk, source))?;
    let unpack = jess.load(&stack, "=jess", b"local chunk, args = ...\nreturn chunk(table.unpack(args))")?;
    // A compile error must leave the first table available for a retry.
    stack.with_frame(|frame| {
        let table = arg.push_to(frame)?;
        frame.push_string(name)?;
        table.raw_set_index(frame, 0)?;
        for (index, value) in args.iter().enumerate() {
            frame.push_string(value)?;
            table.raw_set_index(frame, index as i64 + 1)?;
        }
        Ok(())
    })?;
    jess.script_started.set(true);
    let _scope = script_call(runtime);
    unpack
        .invoke_multi(&stack, (&function, &arg))
        .map_err(crate::lua::callback_error)
}

/// Runs a file or requires a module and checks its first returned userdata value.
///
/// # Errors
/// Returns a loading/execution error, or an error when the result is not a `T`.
pub fn load_module<T: Userdata + Clone>(runtime: &Runtime, module: &Path) -> l3i::Result<T> {
    let jess = state(runtime)?;
    let name = module.display().to_string();
    let function = if module.is_file() {
        let source = std::fs::read(module).map_err(|source| error(format!("failed to read '{name}': {source}")))?;
        jess.load(&runtime.stack(), &chunk_name(&name), &source)?
    } else {
        // The global `require` needs a script to answer for, and here Rust is asking.
        let host = jess.clone();
        runtime.bind_function("jess.require", move |call: &Call<'_>, name: super::Text| {
            require::require(call, &host, &name.0, &Requirer::Host)
        })?
    };
    let stack = runtime.stack();
    let _scope = script_call(runtime);
    function
        .invoke_with(&stack, (name.as_str(),), |_, returned| {
            if let Some(value) = l3i::userdata::receiver::<T>(returned) {
                return Ok(value.clone());
            }
            let came_back = if returned.is_nil() {
                "nil".to_owned()
            } else if returned.is_userdata() {
                format!("a {}", l3i::diagnostics::object_type_name(returned))
            } else {
                format!("a {}", crate::lua::kind(returned))
            };
            Err(error(format!(
                "{name}: expected the module to return a {}, but it returned {came_back}",
                T::NAME
            )))
        })
        .map_err(crate::lua::callback_error)
}
