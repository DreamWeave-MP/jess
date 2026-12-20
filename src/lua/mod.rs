//! Generic native services and package execution for Luau applications.

// Counts, lengths, and indices here come from Luau tables and Rust collections far below 2^52
// entries, pushed as the numbers scripts see; the wrap lint has nothing to add.
#![allow(clippy::cast_possible_wrap)]

use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt::Display;
use std::rc::Rc;

use l3i::Runtime;
use l3i::bind::Call;
use l3i::extension::RuntimePlan;
use l3i::source::LoadScope;
use l3i::stack::{Frame, Scope, TableView, ValueView};
use l3i::value::{Function, Table, Value};

pub use l3i;

#[cfg(feature = "gpu")]
pub use gpu::SharedDevice;

pub mod application;
mod audio;
pub mod bench;
pub mod builtin;
pub mod check;
mod convert;
pub mod document;
mod embedded;
mod files;
mod gc;
mod gpu;
pub mod image;
pub mod init;
mod input;
pub mod install;
#[expect(
    clippy::module_inception,
    reason = "the binding shapes keep the name they had as the jess-lua crate's `lua` module"
)]
mod lua;
mod mach_o;
#[doc(hidden)]
pub mod namespaces;
pub mod package;
pub mod plan;
pub(crate) mod reload;
pub(crate) mod require;
pub mod scripts;
pub mod shader;
pub mod stdlib;
pub mod testing;
pub mod types;
pub mod workspace;

pub(crate) use lua::{Bytes, Text, kind, push_table};

/// Luau type definitions for the generic runtime services and installed modules.
///
/// # Panics
/// Panics if the extension plan cannot be finalized.
#[must_use]
pub fn definitions() -> String {
    format!(
        "-- jess {} Luau types, from `jess luau-types`, for Luau {} on l3i.\n\n{}\n{}\n",
        env!("CARGO_PKG_VERSION"),
        l3i::LUAU_VERSION,
        plan::downstream_definitions().expect("the downstream plan finalizes"),
        include_str!("definitions.jsl"),
    )
}

/// Host options for a generic runtime; no application configuration is loaded implicitly.
#[derive(Clone, Debug, Default)]
pub struct Options {
    /// The processor kinds scripts can make by name: the built-in ones, and any the host adds
    /// with [`Registry::register`](crate::audio::Registry::register).
    pub processors: crate::audio::Registry,
    /// The Luau heap ceiling, in bytes, of every runtime made with these options, a worker's
    /// included: each VM has a ceiling of its own, enforced by its allocator, and an allocation
    /// past it fails with Luau's out-of-memory error. The heap jess's own setup of the VM used
    /// counts toward it. Zero is none. It is the Luau heap only: what native services hold
    /// outside it, shared buffers among them, they bound themselves.
    pub max_heap: usize,
}

/// The generic runtime plan, cached per thread on first use.
///
/// # Errors
///
/// Returns an error if the plan doesn't finalize.
pub fn plan() -> l3i::Result<Rc<RuntimePlan>> {
    plan::plan()
}

/// A sandboxed Luau VM with generic Jess services, package-aware `require`, and `print`.
///
/// Relative file imports resolve beside their calling script. Application VFS policy belongs
/// to packages, not the host.
///
/// # Errors
///
/// Returns an error if the plan doesn't finalize or the VM can't be set up.
pub fn runtime(options: Options) -> l3i::Result<Runtime> {
    runtime_with_capabilities(options, &[])
}

/// What a script a person runs holds without asking.
///
/// Its terminal, and the input devices, GPU, screen, and speakers in front of it, which that person
/// already has. `jess run`, `jess test`, and a package's tests grant these; a package target holds
/// only what it declares, and running it grants the ones of these it does.
pub const HOST_SCRIPT_CAPABILITIES: [&str; 7] = [
    l3i::process::STDIO_CAPABILITY,
    crate::input::capability::ACTIONS,
    crate::input::capability::OBSERVE,
    crate::input::capability::CONFIGURE,
    gpu::DEVICE_CAPABILITY,
    gpu::WINDOW_CAPABILITY,
    crate::audio::capability::OUTPUT,
];

/// What a host script runs with: [`HOST_SCRIPT_CAPABILITIES`] and `granted`, each once.
#[must_use]
pub fn host_script_grant(granted: &[String]) -> Vec<String> {
    let mut capabilities: Vec<String> = HOST_SCRIPT_CAPABILITIES.iter().map(|name| (*name).to_owned()).collect();
    for name in granted {
        if !capabilities.contains(name) {
            capabilities.push(name.clone());
        }
    }
    capabilities
}

/// Every capability a jess runtime can be granted: the ones the plan's extensions declare, and
/// `worker.spawn`, which a domain's broker checks.
///
/// # Errors
///
/// Returns an error if the plan doesn't finalize.
pub fn known_capabilities() -> l3i::Result<Vec<String>> {
    let mut known = vec![crate::runtime::WORKER_SPAWN.to_owned()];
    for descriptor in plan::plan()?.descriptors() {
        for name in descriptor.capabilities().chain(descriptor.optional_capabilities()) {
            if !known.iter().any(|known| known == name) {
                known.push(name.to_owned());
            }
        }
    }
    known.sort();
    Ok(known)
}

/// Refuses a capability no extension declares: a misspelled grant would otherwise grant nothing,
/// silently.
fn check_capabilities(capabilities: &[String]) -> l3i::Result<()> {
    if capabilities.is_empty() {
        return Ok(());
    }
    let known = known_capabilities()?;
    let Some(unknown) = capabilities.iter().find(|name| !known.contains(name)) else {
        return Ok(());
    };
    Err(error(format!(
        "unknown capability '{unknown}'; a jess runtime can be granted {}",
        known.join(", ")
    )))
}

/// Makes a runtime granting only the optional capabilities explicitly approved by its host.
/// The ordinary [`runtime`] constructor grants none; a plan's grants cannot change after code starts.
///
/// # Errors
///
/// Returns an error if the runtime plan doesn't finalize or the VM can't be set up.
pub fn runtime_with_capabilities(options: Options, capabilities: &[String]) -> l3i::Result<Runtime> {
    runtime_with_profile(options, capabilities, false)
}

/// Makes a runtime with optional capabilities and l3i call/native-code profiling enabled.
/// Sampling is attributed to the context `1` used by Jess's script runner.
///
/// # Errors
///
/// Returns an error if the runtime plan doesn't finalize or the VM can't be set up.
pub fn runtime_with_profile(options: Options, capabilities: &[String], profiling: bool) -> l3i::Result<Runtime> {
    check_capabilities(capabilities)?;
    let runtime_plan = if profiling {
        plan::plan_with_profiling(capabilities)?
    } else {
        plan::plan_with_capabilities(capabilities)?
    };
    let runtime = Runtime::from_plan(&runtime_plan)?;
    let jess = state(&runtime)?;
    *jess.compile_options.borrow_mut() = Some(runtime.compile_options());
    *jess.processors.borrow_mut() = options.processors;
    runtime.set_global("jess", &jess.module)?;
    require::seed_require(&runtime, &jess)?;
    let require = runtime.bind_function("jess.require", move |call: &Call<'_>, name: Text| {
        require::require(call, &jess, &name.0, &require::Requirer::Script)
    })?;
    runtime.set_global("require", &require)?;
    runtime.set_global("print", &print_function(&runtime)?)?;
    // Luau only resolves builtins like `buffer.readi32` and `math.floor` once, and only calls them
    // on its fast path, in an environment marked safe. Without it every call is a table lookup
    // and a full call, which is most of the time a numeric script spends. What jess replaces
    // (`print`, `require`) is replaced above, before any script loads.
    runtime.sandbox_globals()?;
    // Package entrypoints can load exports before the first script runs. Those
    // closures see the main globals, so reserve the first invocation's table
    // before activation seals the bindings. No later invocation writes it.
    let globals = Table::from_value(runtime.global("_G")?)?;
    let arg = Table::new(&runtime.stack(), 0, 1)?;
    l3i::readonly::set_read_only_field(&runtime, &globals, "arg", &arg)?;
    if profiling {
        runtime.set_sampled_context(Some(1));
    }
    if options.max_heap > 0 {
        runtime.set_limits(l3i::runtime::Limits {
            memory_bytes: options.max_heap,
            ..runtime.limits()
        });
    }
    Ok(runtime)
}

/// Per-VM generic service and module-loading state.
/// A chunk's bytecode and a hash of the source it was compiled from.
type Compiled = (u64, Rc<Vec<u8>>);

pub(crate) struct Jess {
    /// The `jess` module table, the global of the same name.
    pub(crate) module: Table,
    /// The plan's compile options, for the chunks jess loads; set with the runtime.
    compile_options: RefCell<Option<l3i::source::CompileOptions>>,
    /// Each chunk's bytecode by its key, with a hash of the source it was compiled from, compiled
    /// once per runtime and again when the source changes. Luau resolves builtin imports against
    /// the loading environment's sealed globals up front.
    bytecode: RefCell<HashMap<String, Compiled>>,
    /// The first successful entry load claims the argument table reserved at activation.
    script_started: std::cell::Cell<bool>,
    /// Idle thread for loading relative modules against their invocation's globals.
    module_loader: l3i::thread::Thread,
    /// Runtime-wide cache for installed modules, package exports and host loads.
    pub(crate) loaded: Table,
    /// Luau's own `require`, for the `@` module paths the plan registers.
    pub(crate) luau_require: RefCell<Option<Function>>,
    /// The packages an activated plan mounted ([`package::activate`]); `None` until one is.
    pub(crate) packages: RefCell<Option<package::Mounted>>,
    /// The package chunk that supplied a worker's source, if any.
    pub(crate) worker_origin: RefCell<Option<String>>,
    /// `tostring`, for `print`.
    pub(crate) tostring: Function,
    /// The built-in package's manifest, decoded the first time `require` needs it.
    pub(crate) builtin: RefCell<Option<Rc<builtin::Manifest>>>,
    /// The runtime's TOML decoder, the built-in package's, loaded the first time it is asked for.
    pub(crate) toml_decode: RefCell<Option<Function>>,
    /// Every capability the runtime's plan grants: what [`guard`] allows, and `jess.granted`
    /// answers, outside a domain.
    pub(crate) granted: Vec<String>,
    /// The audio outputs the runtime opened, which play until closed or the runtime ends.
    pub(crate) outputs: audio::Outputs,
    /// The feeds the runtime started, which it stops and waits for when it ends.
    pub(crate) feeds: audio::Feeds,
    /// The processor kinds `jess.audio` makes by name: the built-in ones and the host's.
    pub(crate) processors: RefCell<crate::audio::Registry>,
}

impl Jess {
    /// Loads a named chunk against the supplied scope's globals. The runtime caches
    /// bytecode and applies the plan's native-code policy on load. The resulting
    /// function can run on any Lua thread in the same VM.
    pub(crate) fn load(&self, scope: &impl Scope, name: &str, source: &[u8]) -> l3i::Result<Function> {
        self.load_as(scope, name, name, source)
    }

    /// [`Jess::load`], with the bytecode cached under `key` rather than the chunk name: a package
    /// module's chunk name is the same in every generation of its package, its key is not.
    pub(crate) fn load_as(&self, scope: &impl Scope, key: &str, name: &str, source: &[u8]) -> l3i::Result<Function> {
        let hash = {
            let mut hasher = std::hash::DefaultHasher::new();
            std::hash::Hasher::write(&mut hasher, source);
            std::hash::Hasher::finish(&hasher)
        };
        let cached = self.bytecode.borrow().get(key).cloned();
        let bytecode = if let Some((compiled, bytecode)) = cached
            && compiled == hash
        {
            bytecode
        } else {
            let source = std::str::from_utf8(source).map_err(|_| error(format!("{name}: the script isn't UTF-8")))?;
            let source = scripts::strip_shebang(source);
            let options = self.compile_options.borrow();
            let options = options
                .as_ref()
                .ok_or_else(|| error("this runtime wasn't made by jess::lua::runtime"))?;
            let bytecode = Rc::new(l3i::source::compile(source, options)?);
            self.bytecode.borrow_mut().insert(key.to_owned(), (hash, bytecode.clone()));
            bytecode
        };
        scope.load_bytecode(name, &bytecode)
    }

    /// Forgets the bytecode of every package module, when a new plan replaces the mounted one: an
    /// old generation's modules are never loaded again, and their keys name their digests.
    pub(crate) fn forget_package_bytecode(&self) {
        self.bytecode.borrow_mut().retain(|key, _| !key.starts_with("\0package\0"));
    }
}

/// The jess state of a runtime made by [`runtime`].
pub(crate) fn state(runtime: &Runtime) -> l3i::Result<Rc<Jess>> {
    runtime
        .state_of::<Jess>(plan::EXTENSION_ID)
        .ok_or_else(|| error("jess isn't installed in this Luau runtime"))
}

/// Luau's `print`, written through Rust's stdout.
///
/// Luau's own writes with C's `stdout`, which Windows opens in text mode, turning every `\n` into
/// `\r\n`, and which buffers apart from Rust's stdout, so the two could interleave out of order.
/// Like Luau's, it ignores write errors.
fn print_function(runtime: &Runtime) -> l3i::Result<Function> {
    let jess = state(runtime)?;
    runtime.bind_function("jess.print", move |call: &Call<'_>, values: l3i::bind::ArgView<'_>| {
        use std::io::Write;

        let mut line = Vec::new();
        for index in 0..values.len() {
            if index > 0 {
                line.push(b'\t');
            }
            let text = jess
                .tostring
                .invoke_with(call, (values.get(index),), |_, text| Ok(text.read::<&[u8]>()?.to_vec()))?;
            line.extend_from_slice(&text);
        }
        line.push(b'\n');
        let mut stdout = std::io::stdout().lock();
        drop(stdout.write_all(&line).and_then(|()| stdout.flush()));
        Ok::<(), l3i::Error>(())
    })
}

/// An error's message as a script or the host should see it: what jess or the script said, without
/// the `Lua error: ` a call from Rust into Lua puts in front.
pub(crate) fn error_message(problem: &l3i::Error) -> String {
    let message = problem.to_string();
    if let Some(rest) = message.strip_prefix("Lua error: ") {
        return rest.to_owned();
    }
    if let Some(rest) = message.strip_prefix("Lua error at stack index ") {
        return rest.split_once(": ").map_or(message.as_str(), |(_, rest)| rest).to_owned();
    }
    message
}

/// An error a call from Rust into a script's function raised, as the script sees it.
#[allow(clippy::needless_pass_by_value)] // Used as `map_err(callback_error)`.
pub(crate) fn callback_error(problem: l3i::Error) -> l3i::Error {
    error(error_message(&problem))
}

/// Checks an option table's keys against the ones `function` takes, so a misspelled option is an
/// error naming it instead of silently doing nothing.
pub(crate) fn check_options(frame: &Frame<'_>, options: ValueView<'_>, function: &str, keys: &[&str]) -> l3i::Result<()> {
    if options.is_nil() {
        return Ok(());
    }
    let table = options.as_table()?;
    let mut unknown = None;
    table.for_each(frame, |_, key, _| {
        if unknown.is_some() {
            return Ok(());
        }
        let known = key
            .read::<&[u8]>()
            .is_ok_and(|name| key.is_string() && keys.iter().any(|known| known.as_bytes() == name));
        if !known {
            unknown = Some(unknown_option(function, key, keys));
        }
        Ok(())
    })?;
    unknown.map_or(Ok(()), Err)
}

/// Visits each entry of an options table once, by name: `visit` reads an option it takes and
/// returns false for one it doesn't, which is the error naming `keys`. A call costs what the
/// table holds, not what `function` could take, which matters to one made thousands of times a
/// second.
pub(crate) fn read_options(
    frame: &Frame<'_>,
    options: &TableView<'_>,
    function: &str,
    keys: &[&str],
    mut visit: impl FnMut(&Frame<'_>, &[u8], ValueView<'_>) -> l3i::Result<bool>,
) -> l3i::Result<()> {
    options.for_each(frame, |frame, key, value| {
        if let Ok(name) = key.read::<&[u8]>()
            && visit(frame, name, value)?
        {
            return Ok(());
        }
        Err(unknown_option(function, key, keys))
    })
}

/// The value of option `key`, as `T`.
pub(crate) fn option_value<'v, T: l3i::convert::FromView<'v>>(
    value: ValueView<'v>,
    key: &str,
    function: &str,
) -> l3i::Result<T> {
    if T::matches(value) {
        return value.read::<T>();
    }
    Err(l3i::Error::logic(format!(
        "{function} \"{key}\" has an invalid value \"{}\"",
        l3i::diagnostics::describe_value(value, 64)
    )))
}

/// The error for an option `function` doesn't take, listing the ones it does.
pub(crate) fn unknown_option(function: &str, key: ValueView<'_>, keys: &[&str]) -> l3i::Error {
    let key = if key.is_string() {
        format!("'{}'", String::from_utf8_lossy(key.read::<&[u8]>().unwrap_or_default()))
    } else if key.is_number() {
        lua::number_text(key.read::<f64>().unwrap_or_default())
    } else {
        kind(key).to_owned()
    };
    let expected = match keys {
        [] => "none".to_owned(),
        [only] => (*only).to_owned(),
        [first, second] => format!("{first} or {second}"),
        [rest @ .., last] => format!("{}, or {last}", rest.join(", ")),
    };
    error(format!("unknown {function} option {key}: expected {expected}"))
}

/// A Luau error carrying `message`.
pub(crate) fn error(message: impl Display) -> l3i::Error {
    l3i::Error::runtime(message.to_string())
}

/// Checks that the calling script holds `capability`, as `function` needs it.
///
/// Under a `ScriptDomain` the check is the broker's, and a denial is its permission error,
/// attributed to the domain, generation, and context or worker that asked. Outside any domain the
/// runtime's own plan decides: a capability it wasn't granted is denied, so a library caller
/// states its authority by the capabilities it builds the runtime with ([`host_script_grant`] is
/// what the CLI gives the scripts a person runs).
pub(crate) fn guard(jess: &Jess, function: &str, capability: &str) -> l3i::Result<()> {
    guard_granted(granted(jess, capability), function, capability)
}

/// Whether the runtime's own plan grants `capability`.
pub(crate) fn granted(jess: &Jess, capability: &str) -> bool {
    jess.granted.iter().any(|held| held == capability)
}

/// As [`guard`], for a caller that knows whether the runtime's plan grants `capability`.
pub(crate) fn guard_granted(granted: bool, function: &str, capability: &str) -> l3i::Result<()> {
    if crate::runtime::current_authority().is_some() {
        return crate::runtime::require_capability(capability).map_err(l3i::Error::from);
    }
    if granted {
        return Ok(());
    }
    Err(l3i::Error::denied(function, capability))
}

/// Whether the calling script holds `capability`, asked as [`guard`] decides it but without
/// refusing anything or reporting a denial: for a function that behaves differently, not that
/// fails, where it isn't held.
#[cfg(feature = "gpu")]
pub(crate) fn holds(jess: &Jess, capability: &str) -> bool {
    crate::runtime::current_authority().map_or_else(
        || jess.granted.iter().any(|held| held == capability),
        |authority| authority.capabilities().contains_name(capability),
    )
}

/// The `Value` on top of `scope` after `build` pushed it, pinned.
pub(crate) fn stored(scope: &impl Scope, build: impl FnOnce(&Frame<'_>) -> l3i::Result<()>) -> l3i::Result<Value> {
    scope.with_frame(|frame| {
        build(frame)?;
        Value::store(frame.top_value())
    })
}

/// Load cached bytecode against a private copy of the globals. L3i 4's
/// `load_with_env` accepts only source. Like L3i's sandbox loader, give a new
/// Lua thread its own globals before `LoadScope` seals them on the first load.
fn environment_loader(runtime: &Runtime, arg: Option<&Table>) -> l3i::Result<l3i::thread::Thread> {
    let globals = Table::from_value(runtime.global("_G")?)?;
    let thread = runtime.new_thread()?;
    let env = Table::from_value(stored(&runtime.stack(), |frame| {
        globals.push_to(frame)?.clone_table(frame)?;
        Ok(())
    })?)?;
    env.set(&runtime.stack(), "_G", &env)?;
    if let Some(arg) = arg {
        env.set(&runtime.stack(), "arg", arg)?;
        let require = require::script_require(runtime, &env)?;
        env.set(&runtime.stack(), "require", &require)?;
    }
    thread.with_stack(&runtime.stack(), |loader| {
        loader.with_frame(|frame| {
            env.push_to(frame)?;
            replace_loader_globals(frame);
            Ok(())
        })
    })?;
    Ok(thread)
}

/// Pop a table pushed by the host into the globals slot of an idle loader.
fn replace_loader_globals(frame: &Frame<'_>) {
    // SAFETY: both callers push a table from this VM on an idle thread.
    // Replacing the thread globals neither allocates nor runs Lua.
    #[allow(ffi_unwind_calls)]
    unsafe {
        l3i::ffi::lua_replace(Scope::state(frame), l3i::ffi::LUA_GLOBALSINDEX);
    }
}
