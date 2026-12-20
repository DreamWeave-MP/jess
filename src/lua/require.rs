//! Generic module loading: native modules, package exports, and caller-relative files.

use std::path::PathBuf;
use std::rc::Rc;

use l3i::sandbox::script::{ScriptSandbox, ScriptTemplate};
use l3i::userdata::Owned;

use l3i::Runtime;
use l3i::bind::{Call, StackResults};
use l3i::debug::DebugScope;
use l3i::stack::Scope;
use l3i::value::{Function, Table, Value};

use crate::lua::{Jess, error};

/// Standard libraries available by name.
const PRELOADED: [&str; 6] = ["coroutine", "math", "string", "table", "utf8", "os"];

/// The members the built-in package wraps in a Luau module of the same `@jess/` name: `jess.input`
/// is the native half of `@jess/input`.
const WRAPPED: [&str; 2] = ["input", "audio"];

/// Fills `require`'s cache with what it hands out by name: the preloaded standard libraries, and
/// the installed modules by their global names, with and without a leading `@`. Luau's own
/// `require`, which the plan installed, is kept for the `@` module paths it knows.
pub fn seed_require(runtime: &Runtime, jess: &Jess) -> l3i::Result<()> {
    let stack = runtime.stack();
    stack.with_frame(|frame| {
        let loaded = jess.loaded.push_to(frame)?;
        for name in PRELOADED {
            let library = Value::get_global(frame, name)?;
            if library.is_table() {
                library.push_to(frame)?;
                loaded.raw_set(frame, name)?;
            }
        }
        let module = Value::get_global(frame, "jess")?;
        for name in ["jess", "@jess"] {
            module.push_to(frame)?;
            loaded.raw_set(frame, name)?;
        }
        // Each of jess's own modules is `@jess/<name>` too: `require("@jess/shader")`, except the
        // ones the built-in package wraps, whose `@jess/` name is its Luau module.
        let jess_module = jess.module.push_to(frame)?;
        for name in crate::lua::plan::MEMBERS.into_iter().filter(|name| !WRAPPED.contains(name)) {
            frame.with_frame(|frame| {
                let member = jess_module.raw_get(frame, name)?;
                if member.is_table() {
                    loaded.raw_set(frame, &format!("@jess/{name}"))?;
                }
                Ok(())
            })?;
        }
        Ok(())
    })?;
    drop(stack);
    *jess.luau_require.borrow_mut() = Some(Function::from_value(runtime.global("require")?)?);
    Ok(())
}

/// Keep the cache and environment in Lua upvalues. Pinning either in the Rust
/// closure would keep the entire invocation alive through its own require.
pub(super) fn script_require(runtime: &Runtime, env: &Table) -> l3i::Result<Function> {
    let jess = super::state(runtime)?;
    let factory = jess.load(
        &runtime.stack(),
        "=jess.require",
        b"local resolve, env = ...\nlocal loaded = {}\nreturn function(name) return resolve(env, loaded, name) end",
    )?;
    let resolve = runtime.bind_function(
        "jess.resolve",
        move |call: &Call<'_>, globals: Table, loaded: Table, name: super::Text| {
            require(
                call,
                &jess,
                &name.0,
                &Requirer::Invocation(Invocation {
                    globals,
                    loaded,
                    sandbox: None,
                }),
            )
        },
    )?;
    factory.invoke(&runtime.stack(), (&resolve, env))
}

/// The public facade and handler lifetimes live in JSL. Only this host seam can
/// turn a resolved file into a template with that package's chunk identity.
pub(super) fn script_module(runtime: &Runtime, jess: &Rc<Jess>, sandbox: Rc<ScriptSandbox>) -> l3i::Result<Table> {
    let host = jess.clone();
    let pool = sandbox.clone();
    let load = runtime.bind_function("jess.script.load", move |call: &Call<'_>, name: super::Text| {
        // The public load function is one frame above this private binding.
        let caller = import_origin(call, 2)?;
        let module = if is_relative(&name.0) {
            resolve_relative(call, &host, &name.0, &caller)?
        } else {
            check_declared(&host, &name.0, || Ok(caller))?;
            package_export(call, &host, &name.0)?.ok_or_else(|| error(format!("no script export: {}", name.0)))?
        };
        module.compile(call, &pool).map(Owned)
    })?;
    let pool = sandbox.clone();
    let host = jess.clone();
    let create = runtime.bind_function("jess.script.create", move |call: &Call<'_>, name: super::Text| {
        let instance = pool.create_in(call, &name.0)?;
        // The pool's base environment was copied before this global was set.
        call.with_frame(|frame| instance.env.push_to(frame)?.raw_set_value(frame, "jess", &host.module))?;
        Ok((instance.env, instance.loaded))
    })?;
    let pool = sandbox.clone();
    let bind = runtime.bind_function(
        "jess.script.bind",
        move |call: &Call<'_>, template: &ScriptTemplate, env: Table| pool.instantiate_in(call, template, &env),
    )?;
    let host = jess.clone();
    let resolve = runtime.bind_function(
        "jess.script.resolve",
        move |call: &Call<'_>, globals: Table, loaded: Table, name: super::Text| {
            require(
                call,
                &host,
                &name.0,
                &Requirer::Invocation(Invocation {
                    globals,
                    loaded,
                    sandbox: Some(&sandbox),
                }),
            )
        },
    )?;
    super::stdlib::script(runtime, (&load, &create, &bind, &resolve))
}

/// Who asks for a module.
pub(super) enum Requirer<'a> {
    /// Rust, with no script asking. It chose the plan, so it may name any export in it.
    Host,
    /// A script, through the global `require`.
    Script,
    /// A script with its own environment and module cache, through its own `require`.
    Invocation(Invocation<'a>),
}

pub(super) struct Invocation<'a> {
    globals: Table,
    loaded: Table,
    sandbox: Option<&'a ScriptSandbox>,
}

impl Invocation<'_> {
    fn load(&self, scope: &impl Scope, jess: &Jess, module: &Module) -> l3i::Result<Function> {
        if let Some(sandbox) = self.sandbox {
            let template = module.compile(scope, sandbox)?;
            return sandbox.instantiate_in(scope, &template, &self.globals);
        }
        jess.module_loader.with_stack(scope, |stack| {
            stack.with_frame(|frame| {
                // Restore the idle thread before running any module, even on a
                // compilation error. Its registry pin must never root the script.
                frame.push_value(frame.at(l3i::ffi::LUA_GLOBALSINDEX))?;
                self.globals.push_to(frame)?;
                super::replace_loader_globals(frame);
                let chunk = jess.load_as(frame, &module.key, &module.chunk, &module.source);
                super::replace_loader_globals(frame);
                chunk
            })
        })
    }
}

/// Resolves installed modules, package exports, and caller-relative files.
pub(super) fn require(call: &Call<'_>, jess: &Jess, name: &str, requirer: &Requirer<'_>) -> l3i::Result<StackResults> {
    // The script wrapper contributes one Lua frame and two private arguments.
    let (invocation, caller_level) = match requirer {
        Requirer::Host => (None, None),
        Requirer::Script => (None, Some(1)),
        Requirer::Invocation(invocation) => (Some(invocation), Some(2)),
    };
    let relative = is_relative(name);
    // Before the cache: a module one package loaded is no more another's to require for that.
    if !relative && let Some(level) = caller_level {
        check_declared(jess, name, || import_origin(call, level))?;
    }
    let cached = call.with_frame(|frame| {
        let loaded = jess.loaded.push_to(frame)?;
        let cached = loaded.raw_get(frame, name)?;
        if cached.is_nil() {
            return Ok(None);
        }
        Value::store(cached).map(Some)
    })?;
    if let Some(cached) = cached {
        cached.push_to_scope(call)?;
        return Ok(StackResults);
    }
    // A package export comes before Luau's own `@` modules; resolution already refused any
    // export a host module has.
    let export = if relative { None } else { package_export(call, jess, name)? };
    // `@jess/` is jess's own namespace: its built-in modules, its members, and the exports of its
    // built-in package, never a file.
    if export.is_none() && name.starts_with("@jess/") && !crate::lua::stdlib::contains(name) {
        return Err(error(format!(
            "module not found: {name}: @jess/ is jess's own namespace (its members, such as @jess/shader, {}, and the built-in package's exports, such as @jess/style), never a file",
            crate::lua::stdlib::MODULES.join(", ")
        )));
    }
    if export.is_none() && !relative && name.starts_with('@') {
        let luau_require = jess
            .luau_require
            .borrow()
            .clone()
            .ok_or_else(|| error("this runtime wasn't made by jess::lua::runtime"))?;
        // Luau's own require says "could not reset to requiring context" for a name nothing
        // registered, which says nothing of what is wrong: no package in this run exports it.
        return match call.forward_to(&luau_require, if invocation.is_some() { 3 } else { 1 }) {
            Ok(_) => Ok(StackResults),
            // The failed call left its error on top of the stack.
            Err(l3i::Error::LuaErrorOnStack)
                if call
                    .at(-1)
                    .read::<&str>()
                    .is_ok_and(|message| message.contains("could not reset to requiring context")) =>
            {
                Err(error(format!(
                    "module not found: {name}: no package activated in this run exports it, and it isn't one of jess's own modules"
                )))
            }
            Err(problem) => Err(problem),
        };
    }
    let module = if let Some(module) = export {
        module
    } else if relative {
        match caller_level {
            Some(level) => resolve_relative(call, jess, name, &import_origin(call, level)?)?,
            None => find_relative(name, None)?,
        }
    } else {
        return Err(error(format!("module not found: {name}")));
    };
    // Named exports keep their activation identity. A sandbox owns its whole
    // relative import graph, including private helpers inside a package.
    let private = invocation.filter(|script| relative && (script.sandbox.is_some() || !module.key.starts_with('\0')));
    let value = call.with_frame(|frame| {
        let loaded = private.map_or(&jess.loaded, |script| &script.loaded).push_to(frame)?;
        let cached = loaded.raw_get(frame, &module.key)?;
        let value = if cached.is_nil() {
            let chunk = if let Some(script) = private {
                script.load(frame, jess, &module)?
            } else {
                jess.load_as(frame, &module.key, &module.chunk, &module.source)?
            };
            let value = chunk
                .invoke_with(frame, (name,), |_, value| Value::store(value))
                .map_err(crate::lua::callback_error)?;
            freeze_export(&module.key, value.push_to(frame)?)?;
            loaded.raw_set(frame, &module.key)?;
            value
        } else {
            Value::store(cached)?
        };
        if !relative {
            value.push_to(frame)?;
            loaded.raw_set(frame, name)?;
        }
        Ok(value)
    })?;
    value.push_to_scope(call)?;
    Ok(StackResults)
}

/// Freezes `value`, what the module cached under `key` returned, when it is a package module's
/// table. A package module's value is shared by every module that requires it, whether `require`
/// or a layer's entrypoint loaded it first, so it is frozen once returned: one package can't
/// patch another's API for the whole plan. A loose script's own files (keyed by their chunk name,
/// not `\0...`) stay its business.
pub fn freeze_export(key: &str, value: l3i::stack::ValueView<'_>) -> l3i::Result<()> {
    if key.starts_with('\0') && value.is_table() {
        let table = value.as_table()?;
        if !table.is_read_only() {
            table.set_read_only(true)?;
        }
    }
    Ok(())
}

/// Fails when a mounted package's module requires another mounted package's export without
/// declaring that package as a dependency. A script that belongs to no package holds the whole
/// plan's namespace: it is the host's, and the host chose the plan. A worker's source has
/// the spawning package's dependencies even though it is an anonymous chunk.
fn check_declared(jess: &Jess, name: &str, origin_of_call: impl FnOnce() -> l3i::Result<String>) -> l3i::Result<()> {
    let mounted = jess.packages.borrow();
    let Some(mounted) = mounted.as_ref() else {
        return Ok(());
    };
    let Some((owner, _)) = mounted.export(name) else {
        return Ok(());
    };
    let caller = origin_of_call()?;
    let origin = jess.worker_origin.borrow();
    let Some((index, _)) = mounted
        .owner(&caller)
        .or_else(|| origin.as_deref().and_then(|chunk| mounted.owner(chunk)))
    else {
        return Ok(());
    };
    if mounted.may_require(index, owner) {
        return Ok(());
    }
    Err(error(format!(
        "module not found: {name} (required by {caller}): {} exports it, and {} doesn't declare {} as a dependency",
        mounted.id(owner),
        mounted.id(index),
        mounted.id(owner)
    )))
}

/// The chunk name of the function that called `require`, with its `@`: level 1 above the
/// `require` C function.
pub fn caller_chunk(call: &Call<'_>) -> Option<String> {
    chunk_at(call, 1)
}

fn chunk_at(call: &Call<'_>, level: i32) -> Option<String> {
    let site = call.call_site(level)?;
    (site.source != "[C]").then(|| format!("@{}", site.source))
}

/// A module's source, the chunk name it loads with (`@` and its path on disk or in
/// a package), and the key it is cached by: the chunk name, or for a package module its package's
/// identity and digest with its path.
pub struct Module {
    pub chunk: String,
    pub key: String,
    pub source: Vec<u8>,
}

fn is_relative(name: &str) -> bool {
    name.starts_with("./") || name.starts_with("../") || name.starts_with("@self/")
}

/// Skip native frames such as pcall. A detached resolver or a source string
/// has no package origin and must never inherit the host's whole namespace.
fn import_origin(call: &Call<'_>, level: i32) -> l3i::Result<String> {
    (level..)
        .map_while(|depth| call.call_site(depth))
        .find(|site| site.source != "[C]")
        .filter(|site| !site.source.starts_with(l3i::sandbox::script::SOURCE_PREFIX))
        .map(|site| format!("@{}", site.source))
        .ok_or_else(|| error("module resolution needs a script origin"))
}

fn resolve_relative(call: &Call<'_>, jess: &Jess, name: &str, caller: &str) -> l3i::Result<Module> {
    package_relative(call, jess, name, Some(caller))?.map_or_else(|| find_relative(name, Some(caller)), Ok)
}

impl Module {
    fn compile(&self, scope: &impl Scope, pool: &ScriptSandbox) -> l3i::Result<ScriptTemplate> {
        let source = std::str::from_utf8(&self.source).map_err(|_| error(format!("{}: invalid UTF-8", self.chunk)))?;
        pool.compile_in(scope, &self.chunk, super::scripts::strip_shebang(source))
    }

    fn new(chunk: String, source: Vec<u8>) -> Self {
        Self {
            key: chunk.clone(),
            chunk,
            source,
        }
    }
}

impl From<crate::lua::package::PackageModule> for Module {
    fn from(module: crate::lua::package::PackageModule) -> Self {
        Self {
            chunk: module.chunk,
            key: module.key,
            source: module.source,
        }
    }
}

/// A mounted copy takes precedence over the identical embedded package.
fn package_export(call: &Call<'_>, jess: &Jess, name: &str) -> l3i::Result<Option<Module>> {
    let mounted = mounted_export(call, jess, name)?;
    if mounted.is_some() || !name.starts_with("@jess/") {
        return Ok(mounted);
    }
    let manifest = crate::lua::builtin::manifest(call, jess)?;
    Ok(manifest.export(name).and_then(|path| manifest.module(path)).map(Module::from))
}

fn mounted_export(call: &Call<'_>, jess: &Jess, name: &str) -> l3i::Result<Option<Module>> {
    let mounted = jess.packages.borrow();
    let Some(mounted) = mounted.as_ref() else {
        return Ok(None);
    };
    let Some((index, path)) = mounted.export(name) else {
        return Ok(None);
    };
    let module = mounted.load(call, index, path)?.ok_or_else(|| {
        error(format!(
            "module not found: {name}: {} exports it as '{path}', which it doesn't hold",
            mounted.id(index)
        ))
    })?;
    Ok(Some(module.into()))
}

/// A `./`, `../`, or `@self/` module required from a mounted package's module, resolved the way
/// [`find_relative`] resolves files, inside that package: a path that leaves its root is an error,
/// never a lookup somewhere else. `None` when the caller isn't a package module.
fn package_relative(call: &Call<'_>, jess: &Jess, name: &str, caller: Option<&str>) -> l3i::Result<Option<Module>> {
    let Some(caller) = caller else {
        return Ok(None);
    };
    let mounted = jess.packages.borrow();
    if let Some(mounted) = mounted.as_ref()
        && let Some((index, path)) = mounted.owner(caller)
    {
        for candidate in relative_candidates(name, caller, path, mounted.id(index))? {
            if let Some(module) = mounted.load(call, index, &candidate)? {
                return Ok(Some(module.into()));
            }
        }
        return Err(error(format!("module not found: {name} (required by {caller})")));
    }
    // The modules the bootstrap loaded to read TOML, before any manifest was read.
    if let Some(path) = caller.strip_prefix(crate::lua::builtin::BOOTSTRAP_PREFIX) {
        for candidate in relative_candidates(name, caller, path, crate::lua::builtin::ID)? {
            if let Some(module) = crate::lua::builtin::bootstrap_module(&candidate) {
                return Ok(Some(module.into()));
            }
        }
        return Err(error(format!("module not found: {name} (required by {caller})")));
    }
    // The built-in package, when it wasn't activated from disk.
    if caller.starts_with(&format!("@{}@", crate::lua::builtin::ID)) {
        let manifest = crate::lua::builtin::manifest(call, jess)?;
        if let Some(path) = caller.strip_prefix(manifest.prefix()) {
            for candidate in relative_candidates(name, caller, path, crate::lua::builtin::ID)? {
                if let Some(module) = manifest.module(&candidate) {
                    return Ok(Some(module.into()));
                }
            }
            return Err(error(format!("module not found: {name} (required by {caller})")));
        }
    }
    Ok(None)
}

/// The package paths a relative `name` required from the module at `path` may be, in the order
/// [`find_relative`] tries files: a path that leaves the package's root is an error.
pub fn relative_candidates(name: &str, caller: &str, path: &str, package: &str) -> l3i::Result<Vec<String>> {
    let init = std::path::Path::new(path)
        .file_stem()
        .is_some_and(|stem| stem.eq_ignore_ascii_case("init"));
    let (relative, levels) = match name.strip_prefix("@self/") {
        Some(_) if !init => {
            return Err(error(format!("module not found: {name}: @self is only for init scripts")));
        }
        Some(rest) => (format!("./{rest}"), 1),
        None => (name.to_owned(), if init { 2 } else { 1 }),
    };
    let escapes = || {
        error(format!(
            "module not found: {name} (required by {caller}): it leaves the package root of {package}"
        ))
    };
    let mut parts = path.split('/').collect::<Vec<_>>();
    for _ in 0..levels {
        parts.pop().ok_or_else(escapes)?;
    }
    for part in relative.split('/') {
        match part {
            "." | "" => {}
            ".." => {
                parts.pop().ok_or_else(escapes)?;
            }
            part => parts.push(part),
        }
    }
    let base = parts.join("/");
    if base.is_empty() {
        return Ok(Vec::new());
    }
    Ok([".jsl", "/init.jsl"].iter().map(|suffix| format!("{base}{suffix}")).collect())
}

/// Resolves a file import relative to its calling script.
///
/// It reads the host's files without `filesystem.read`, on purpose: a loose script's sibling
/// modules are its own code, which the host chose to run when it ran the script, and reading them
/// is loading code, not reading data. Only a loose script gets here: a package module's relative
/// imports resolve inside its payload (`package_relative`), and a chunk can't pass for a loose
/// script's (`scripts::chunk_name`).
fn find_relative(name: &str, caller: Option<&str>) -> l3i::Result<Module> {
    let not_found = || error(format!("module not found: {name}"));
    let Some(caller) = caller.and_then(|caller| caller.strip_prefix('@')) else {
        return Err(error(format!(
            "module not found: {name}: a relative require needs a script file to be relative to"
        )));
    };
    let suffixes = [".jsl", "/init.jsl"];
    // An init script is its folder's module: `./` starts beside the folder, and `@self/` in it.
    let init = std::path::Path::new(caller)
        .file_stem()
        .is_some_and(|stem| stem.eq_ignore_ascii_case("init"));
    let (name, levels) = match name.strip_prefix("@self/") {
        Some(_) if !init => {
            return Err(error(format!("module not found: {name}: @self is only for init scripts")));
        }
        Some(rest) => (format!("./{rest}"), 1),
        None => (name.to_owned(), if init { 2 } else { 1 }),
    };
    let script = std::path::Path::new(caller);
    if script.is_file() {
        let mut base = script;
        for _ in 0..levels {
            base = base.parent().unwrap_or_else(|| std::path::Path::new(""));
        }
        let base = base.join(&name);
        for suffix in suffixes {
            let candidate = PathBuf::from(format!("{}{suffix}", base.display()));
            if candidate.is_file() {
                let path = std::fs::canonicalize(&candidate).unwrap_or(candidate);
                let source = std::fs::read(&path)
                    .map_err(|source| error(format!("failed to read '{}': {source}", path.display())))?;
                return Ok(Module::new(format!("@{}", path.display()), source));
            }
        }
        return Err(not_found());
    }
    Err(not_found())
}
