//! Application targets: the supervisor that runs a package's `kind = "application"` target in a
//! [`Host`] of its own, and `@jess/application`, what the target's code asks of that host.
//!
//! An application is one [`ScriptDomain`]. Its package resolves with its dependencies exactly as a
//! command target's does; then, inside [`ScriptDomain::load`], in the domain's one primary
//! runtime:
//!
//! 1. the plan is resolved, every entrypoint admitted against the target's capabilities, and the
//!    plan mounted, before anything a package holds runs; then its layers' entrypoints run;
//! 2. every selected package's `[managed]` modules run, packages in dependency order (smallest
//!    id first among packages free to go) and each package's modules by managed id. A module
//!    returns `{ on = { host = ..., event = ... }, interface = ... }`; the supervisor checks the
//!    shape, declares a context named `<package>/<managed>` that schedules exactly the host
//!    phases it declared (and the event phase for named events), and binds its handlers there;
//! 3. interfaces are composed in that same order: a later provider of an interface id replaces
//!    an earlier one, after its `on.host.interfaceOverride(previous)` ran with the table it
//!    replaces. Each table is frozen once its turn is done, and the effective ones are published
//!    together, so no lookup sees a half-composed registry;
//! 4. the target's private `entry` runs, its return values ignored;
//!
//! and then `load` handlers, and at [`Application::start`] `startup` handlers. Frames come from
//! whoever drives the application ([`Application::run`] for the command line), until the code
//! asks to stop (`application.exit`) or the driver stops it; [`Application::stop`] runs the
//! `shutdown` handlers and tears everything down.
//!
//! The code it runs is read once, whole, before any of it runs, and kept: a worker started later,
//! or the same code started again after a reload that failed, runs what was read and not what the
//! disk holds by then. [`Application::reload`] replaces it.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Sender, channel, sync_channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use l3i::Runtime;
use l3i::bind::{Call, StackResults};
use l3i::debug::DebugScope;
use l3i::stack::{Frame, TableView, ValueView};
use l3i::value::{Function, Table, Value};

use crate::host::{ExitRequest, FrameReport, Host, HostSpec, InputSource};
use crate::lua::package::{self, Inspection, LaunchOptions, Managed, Search, Target, TargetRequest};
pub use crate::lua::reload::ReloadError;
use crate::lua::reload::{Code, Hook, ReloadCallback, ReloadRequest, find_handle, module_source};
use crate::lua::{error, kind, state};
use crate::runtime::{
    CapabilitySet, ContextId, ContextSpec, Diagnostic, DiagnosticSink, DomainSpec, DomainState, FixedStep, Generation,
    Message, Phase, PhaseReport, RootAuthority, RuntimeError, RuntimeFactory, ScriptDomain, TeardownReport,
};

/// `application.exit(status)`: asks the host to stop with `status` (0 without one) after the
/// current frame. Only the domain's own code asks; a worker tells the domain in a message.
fn exit(status: Option<f64>) -> l3i::Result<()> {
    let status = status.unwrap_or(0.0);
    if status.fract() != 0.0 || !(0.0..=f64::from(u8::MAX)).contains(&status) {
        return Err(error(format!(
            "application.exit: the status is an integer from 0 to 255, not {status}"
        )));
    }
    let no_host = || {
        error(
            "application.exit: needs an application host; jess run, jess test, and command targets end when their script returns. An application target has one: jess init --application writes one, and jess package run runs it",
        )
    };
    let authority = crate::runtime::current_authority().ok_or_else(no_host)?;
    if authority.attribution().worker.is_some() {
        return Err(error(
            "application.exit is for the domain's own code; a worker asks the domain in a message",
        ));
    }
    let request = authority.service::<ExitRequest>().ok_or_else(no_host)?;
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "the guard above requires an integral value in 0..=255"
    )]
    request.request(status as u8);
    Ok(())
}

/// The pacing of the application the calling code is: its host's, for the domain's own code.
fn pacing(function: &str) -> l3i::Result<Arc<Pacing>> {
    let no_host = || {
        error(format!(
            "application.{function}: needs an application host; jess run, jess test, and command targets drive no frames"
        ))
    };
    let authority = crate::runtime::current_authority().ok_or_else(no_host)?;
    if authority.attribution().worker.is_some() {
        return Err(error(format!(
            "application.{function} is for the domain's own code; a worker asks the domain in a message"
        )));
    }
    authority.service::<Pacing>().ok_or_else(no_host)
}

/// Sets `key` of `table` to `pace` as Luau has it: `'display'`, `'unpaced'`, or frames a second.
fn pace_field(frame: &Frame<'_>, table: &TableView<'_>, key: &str, pace: Pace) -> l3i::Result<()> {
    match pace {
        Pace::Capped(rate) => table.raw_set_value(frame, key, &f64::from(rate)),
        Pace::Display => table.raw_set_value(frame, key, "display"),
        Pace::Unpaced => table.raw_set_value(frame, key, "unpaced"),
    }
}

/// `application.pace()`: what the application asks for, where that came from, what overrides
/// it, and what is in effect.
fn pace(call: &Call<'_>) -> l3i::Result<StackResults> {
    let pacing = pacing("pace")?;
    let (requested, origin) = pacing.requested();
    crate::lua::push_table(call, 0, 4, |frame, table| {
        pace_field(frame, table, "requested", requested)?;
        pace_field(frame, table, "effective", pacing.effective())?;
        if let Some(overridden) = pacing.overridden() {
            pace_field(frame, table, "override", overridden)?;
        }
        let origin = match origin {
            Origin::Default => "default",
            Origin::Manifest => "manifest",
            Origin::Application => "application",
        };
        table.raw_set_value(frame, "origin", origin)
    })?;
    Ok(StackResults)
}

/// `application.setPace(pace)`: asks for `pace` from the end of this frame on.
fn set_pace(pace: ValueView<'_>) -> l3i::Result<()> {
    const FUNCTION: &str = "application.setPace";
    let wanted = if pace.is_string() {
        match pace.read::<&str>()? {
            "display" => Some(Pace::Display),
            "unpaced" => Some(Pace::Unpaced),
            _ => None,
        }
    } else if pace.is_number() {
        let rate = pace.read::<f64>()?;
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "the guard requires an integral value in 1..=MAX_RATE"
        )]
        (rate.fract() == 0.0 && (1.0..=f64::from(crate::host::pacing::MAX_RATE)).contains(&rate))
            .then_some(Pace::Capped(rate as u32))
    } else {
        None
    };
    let Some(wanted) = wanted else {
        return Err(error(format!(
            "{FUNCTION}: the pace is 'display', 'unpaced', or a whole number of frames a second from 1 to {}, not {}",
            crate::host::pacing::MAX_RATE,
            if pace.is_string() {
                format!("'{}'", pace.read::<&str>()?)
            } else if pace.is_number() {
                pace.read::<f64>()?.to_string()
            } else {
                kind(pace).to_owned()
            }
        )));
    };
    pacing("setPace")?.request(wanted);
    Ok(())
}

/// `application.frameStats()`: how the frames are going, and where the domain's time is between
/// fixed steps. Waits on nothing.
fn frame_stats(call: &Call<'_>) -> l3i::Result<StackResults> {
    let pacing = pacing("frameStats")?;
    let stats = pacing.stats();
    let step = pacing.fixed_step();
    let remainder = crate::runtime::current_authority()
        .and_then(|authority| authority.service::<crate::runtime::FixedProgress>())
        .map_or(Duration::ZERO, |progress| progress.remainder());
    crate::lua::push_table(call, 0, 8, |frame, table| {
        #[expect(clippy::cast_precision_loss, reason = "a count of frames is far below 2^53")]
        table.raw_set_value(frame, "frames", &(stats.frames as f64))?;
        table.raw_set_value(frame, "delta", &stats.delta.as_secs_f64())?;
        table.raw_set_value(frame, "work", &stats.work.as_secs_f64())?;
        table.raw_set_value(frame, "waited", &stats.waited.as_secs_f64())?;
        table.raw_set_value(frame, "rate", &stats.rate)?;
        if let Some((refresh, confirmed)) = stats.refresh {
            table.raw_set_value(frame, "refresh", &refresh.as_secs_f64())?;
            table.raw_set_value(frame, "refreshConfirmed", &confirmed)?;
        }
        table.raw_set_value(frame, "fixedStep", &step.as_secs_f64())?;
        let interpolation = if step.is_zero() {
            0.0
        } else {
            (remainder.as_secs_f64() / step.as_secs_f64()).clamp(0.0, 1.0)
        };
        table.raw_set_value(frame, "interpolation", &interpolation)?;
        let collection = stats.collection;
        let totals = stats.collections;
        let gc = frame.push_table(0, 9)?;
        gc.raw_set_value(frame, "time", &collection.spent.as_secs_f64())?;
        gc.raw_set_value(frame, "budget", &collection.budget.as_secs_f64())?;
        gc.raw_set_value(frame, "steps", &f64::from(collection.steps))?;
        gc.raw_set_value(frame, "finished", &collection.finished)?;
        gc.raw_set_value(frame, "overran", &collection.overran())?;
        gc.raw_set_value(frame, "overranTwice", &collection.overran_twice())?;
        #[expect(clippy::cast_precision_loss, reason = "counts of frames are far below 2^53")]
        {
            gc.raw_set_value(frame, "cycles", &(totals.cycles as f64))?;
            gc.raw_set_value(frame, "overruns", &(totals.overruns as f64))?;
            gc.raw_set_value(frame, "overrunsTwice", &(totals.overruns_twice as f64))?;
        }
        table.raw_set(frame, "gc")
    })?;
    Ok(StackResults)
}

/// The `jess.application` table.
pub(crate) fn module(runtime: &Runtime) -> l3i::Result<Table> {
    let module = crate::lua::plan::Functions::module(runtime, "application")?;
    module.function("exit", exit)?;
    module.function("pace", pace)?;
    module.function("setPace", set_pace)?;
    module.function("frameStats", frame_stats)?;
    module.finish()
}

/// Who calls a host callback.
#[derive(Clone, Copy)]
enum Called {
    /// The domain's scheduler, in the phase it binds to.
    Phase(Phase),
    /// The loader, composing interfaces.
    Override,
    /// [`Application::reload`].
    Reload(ReloadCallback),
}

/// The host callbacks a managed module may declare under `on.host`, and who calls each.
const HOST_CALLBACKS: [(&str, Called); 14] = [
    ("load", Called::Phase(Phase::Load)),
    ("startup", Called::Phase(Phase::Startup)),
    ("fixedUpdate", Called::Phase(Phase::FixedUpdate)),
    ("update", Called::Phase(Phase::Update)),
    ("lateUpdate", Called::Phase(Phase::LateUpdate)),
    ("input", Called::Phase(Phase::Input)),
    ("renderPrepare", Called::Phase(Phase::RenderPrepare)),
    ("onDemand", Called::Phase(Phase::OnDemand)),
    ("shutdown", Called::Phase(Phase::Shutdown)),
    ("interfaceOverride", Called::Override),
    ("reloadRequested", Called::Reload(ReloadCallback::Requested)),
    ("saveState", Called::Reload(ReloadCallback::SaveState)),
    ("loadState", Called::Reload(ReloadCallback::LoadState)),
    ("reloadFailed", Called::Reload(ReloadCallback::Failed)),
];

/// An application target's fixed steps a second when its manifest doesn't say (`fixed_rate`).
pub const DEFAULT_FIXED_RATE: u32 = 60;

/// The most fixed steps one of its frames catches up on when its manifest doesn't say
/// (`max_catch_up`).
pub const DEFAULT_MAX_CATCH_UP: u32 = 5;

pub use crate::host::pacing::Pace;
use crate::host::pacing::{Effective, Origin, Pacing, Presentation, Scheduler, Wait};

/// A managed module that has run and passed its checks: what it declared, ready to bind.
struct Declared {
    /// `managed '<id>' of <package> (<chunk>)`, for messages.
    label: String,
    /// The context it runs in, `<package>/<managed>`.
    context: String,
    phases: Vec<(Phase, Function, String)>,
    events: Vec<(String, Function, String)>,
    interface: Option<(String, Table)>,
    replaces: Option<(Function, String)>,
    reload: Vec<(ReloadCallback, Function, String)>,
}

/// One interface provider, in composition order.
struct Provider {
    label: String,
    context: ContextId,
    id: String,
    table: Table,
    replaces: Option<(Function, String)>,
}

/// What each module saved before its generation ended, by its context's name.
type Saved = BTreeMap<String, Message>;

/// Everything an application needs to load its code, again at every restart.
struct Setup {
    options: crate::lua::Options,
    request: TargetRequest,
    package: String,
    target: String,
    /// The entry and the layers the target's package was launched with.
    entry: String,
    layers: Vec<String>,
    /// The code the domain's generation runs.
    code: RefCell<Option<Rc<Code>>>,
    /// The code the next load runs, already read; without it, the load reads the packages itself.
    next: RefCell<Option<Rc<Code>>>,
    /// What the generation's modules decide a reload with, in load order.
    hooks: RefCell<Vec<Hook>>,
    locations: Vec<String>,
    capabilities: Vec<String>,
    search: Search,
    worker_plan: Arc<Mutex<Option<Arc<WorkerPlan>>>>,
    args: Vec<String>,
    /// The contexts the last load declared, so the next one can retire those its code dropped.
    declared: RefCell<Vec<String>>,
}

struct WorkerPlan {
    plan: package::Plan,
    mount: Arc<package::SharedMount>,
    sources: Arc<package::Sources>,
    provider: Mutex<Option<WorkerProvider>>,
}

struct WorkerProvider {
    sender: Sender<package::ProviderRead>,
    thread: std::thread::JoinHandle<()>,
}

impl Drop for WorkerPlan {
    fn drop(&mut self) {
        if let Some(provider) = self.provider.get_mut().unwrap_or_else(PoisonError::into_inner).take() {
            drop(provider.sender);
            drop(provider.thread.join());
        }
    }
}

struct ApplicationFactory {
    options: crate::lua::Options,
    capabilities: Vec<String>,
}

impl RuntimeFactory for ApplicationFactory {
    fn create(&self) -> l3i::Result<Runtime> {
        crate::lua::runtime_with_capabilities(self.options.clone(), &self.capabilities)
    }

    fn create_worker(&self, capabilities: &CapabilitySet) -> l3i::Result<Runtime> {
        let names = capabilities
            .iter()
            .map(|capability| capability.name().to_owned())
            .collect::<Vec<_>>();
        crate::lua::runtime_with_capabilities(self.options.clone(), &names)
    }
}

/// Where a function was defined, `source:line`, for diagnostics.
fn defined(frame: &Frame<'_>, function: ValueView<'_>) -> String {
    frame
        .function_info(function)
        .map(|info| format!("{}:{}", info.source, info.line_defined))
        .unwrap_or_default()
}

/// A stored function from `value`, or an error naming where it was and what it was instead.
fn handler(frame: &Frame<'_>, label: &str, path: &str, value: ValueView<'_>) -> l3i::Result<(Function, String)> {
    if !value.is_function() {
        return Err(error(format!("{label}: {path} is a {}, not a function", kind(value))));
    }
    Ok((Function::from_value(Value::store(value)?)?, defined(frame, value)))
}

/// The keys of the table `value`, which must all be strings: `what` names it in errors.
fn string_keys<'f>(frame: &'f Frame<'_>, label: &str, what: &str, table: ValueView<'f>) -> l3i::Result<Vec<String>> {
    let mut keys = Vec::new();
    table.as_table()?.for_each(frame, |_, key, _| {
        if !key.is_string() {
            return Err(error(format!(
                "{label}: {what} is keyed by names, and has a {} key",
                kind(key)
            )));
        }
        keys.push(key.read::<String>()?);
        Ok(())
    })?;
    keys.sort();
    Ok(keys)
}

/// Checks a managed module's `on` table and reads its host callbacks and named-event handlers
/// into `declared`.
fn read_on(frame: &Frame<'_>, label: &str, on: ValueView<'_>, declared: &mut Declared) -> l3i::Result<()> {
    if !on.is_table() {
        return Err(error(format!("{label}: on is a {}, not a table of host and event", kind(on))));
    }
    for key in string_keys(frame, label, "on", on)? {
        if key != "host" && key != "event" {
            return Err(error(format!(
                "{label}: on.{key} is not a handler group; expected host or event"
            )));
        }
    }
    let on = on.as_table()?;
    let host = on.raw_get(frame, "host")?;
    if !host.is_nil() {
        if !host.is_table() {
            return Err(error(format!("{label}: on.host is a {}, not a table", kind(host))));
        }
        for key in string_keys(frame, label, "on.host", host)? {
            let Some((_, called)) = HOST_CALLBACKS.iter().find(|(name, _)| *name == key) else {
                return Err(unknown_callback(label, &key));
            };
            let value = host.as_table()?.raw_get(frame, key.as_str())?;
            let (function, source) = handler(frame, label, &format!("on.host.{key}"), value)?;
            match called {
                Called::Phase(phase) => declared.phases.push((*phase, function, source)),
                Called::Override => declared.replaces = Some((function, source)),
                Called::Reload(callback) => declared.reload.push((*callback, function, source)),
            }
        }
    }
    let event = on.raw_get(frame, "event")?;
    if event.is_nil() {
        return Ok(());
    }
    if !event.is_table() {
        return Err(error(format!("{label}: on.event is a {}, not a table", kind(event))));
    }
    for key in string_keys(frame, label, "on.event", event)? {
        if key.is_empty() {
            return Err(error(format!("{label}: on.event has a handler for an empty event name")));
        }
        let value = event.as_table()?.raw_get(frame, key.as_str())?;
        let (function, source) = handler(frame, label, &format!("on.event[\"{key}\"]"), value)?;
        declared.events.push((key, function, source));
    }
    Ok(())
}

/// Checks what a managed module returned and reads it into a [`Declared`].
fn declared(
    frame: &Frame<'_>,
    package: &str,
    managed: &Managed,
    chunk: &str,
    value: ValueView<'_>,
) -> l3i::Result<Declared> {
    let label = format!("managed '{}' of {package} ({})", managed.id, chunk.trim_start_matches('@'));
    if !value.is_table() {
        return Err(error(format!(
            "{label}: returned a {}, not a table of on and interface",
            kind(value)
        )));
    }
    let table = value.as_table()?;
    for key in string_keys(frame, &label, "the returned table", value)? {
        if key != "on" && key != "interface" {
            return Err(error(format!(
                "{label}: returned an unknown key '{key}'; a managed module returns on and interface"
            )));
        }
    }
    let mut declared = Declared {
        context: format!("{package}/{}", managed.id),
        label: label.clone(),
        phases: Vec::new(),
        events: Vec::new(),
        interface: None,
        replaces: None,
        reload: Vec::new(),
    };
    let on = table.raw_get(frame, "on")?;
    if !on.is_nil() {
        read_on(frame, &label, on, &mut declared)?;
    }
    let interface = table.raw_get(frame, "interface")?;
    match (&managed.interface, interface.is_nil()) {
        (Some(id), true) => {
            return Err(error(format!(
                "{label}: [managed.{}] provides the interface '{id}', and the module returned no interface table",
                managed.id
            )));
        }
        (None, false) => {
            return Err(error(format!(
                "{label}: returned an interface, and [managed.{}] declares none; add interface = \"<id>\" to it",
                managed.id
            )));
        }
        (Some(id), false) => {
            if !interface.is_table() {
                return Err(error(format!("{label}: interface is a {}, not a table", kind(interface))));
            }
            declared.interface = Some((id.clone(), Table::from_value(Value::store(interface)?)?));
        }
        (None, true) => {}
    }
    if declared.replaces.is_some() && declared.interface.is_none() {
        return Err(error(format!(
            "{label}: on.host.interfaceOverride needs an interface to override, and [managed.{}] declares none",
            managed.id
        )));
    }
    Ok(declared)
}

fn unknown_callback(label: &str, key: &str) -> l3i::Error {
    let hint = match key {
        "event" => "raw events are @jess/context's; named events go in on.event".to_owned(),
        "message" => "nothing in the kernel dispatches the message phase yet".to_owned(),
        "timer" => "a timer is scheduled with @jess/timer, and runs in the context that scheduled it".to_owned(),
        _ => {
            let names = HOST_CALLBACKS.iter().map(|(name, _)| *name).collect::<Vec<_>>();
            format!("expected {}", names.join(", "))
        }
    };
    error(format!("{label}: on.host.{key} is not a host callback; {hint}"))
}

/// The message of a runtime error, without the attribution a diagnostic carries anyway.
fn message_of(problem: &RuntimeError) -> String {
    match problem {
        RuntimeError::Script { message, .. } => message.clone(),
        other => other.to_string(),
    }
}

impl Setup {
    /// Resolves the packages and reads all their code, in a runtime of its own that runs none of it.
    fn read(&self, opened: Runtime, layers: &[String], entry: &str, check: bool) -> l3i::Result<Code> {
        let plan = package::mount_with(&opened, &self.locations, layers, Some(&self.capabilities), &self.search)?;
        Code::read(opened, plan, entry.to_owned(), check)
    }

    fn runtime(&self) -> l3i::Result<Runtime> {
        crate::lua::runtime_with_capabilities(self.options.clone(), &self.capabilities)
    }

    /// The packages as they are now, every module compiled, or why they can't replace the code that
    /// is running.
    fn check(&self) -> l3i::Result<Code> {
        let opened = self.runtime()?;
        let inspection = package::inspect_with(&opened, &self.request.package, self.request.image.as_ref())?;
        if inspection.id != self.package {
            return Err(error(format!(
                "the package is {} now, and was {}; start the application again",
                inspection.id, self.package
            )));
        }
        let target = package::target(&inspection, Some(&self.target))?;
        if target.kind != "application" {
            return Err(error(format!("target '{}' is no application target any more", self.target)));
        }
        let more = target
            .capabilities
            .iter()
            .filter(|capability| !self.capabilities.contains(capability))
            .map(String::as_str)
            .collect::<Vec<_>>();
        if !more.is_empty() {
            return Err(error(format!(
                "target '{}' asks for more than the application was started with ({}); start it again",
                self.target,
                more.join(", ")
            )));
        }
        let layers = inspection.layers.iter().map(|layer| layer.id.clone()).collect::<Vec<_>>();
        self.read(opened, &layers, &target.entry, true)
    }

    fn mount(&self, runtime: &Runtime) -> l3i::Result<()> {
        let code = if let Some(code) = self.next.take() {
            code
        } else {
            let running = self.code.borrow().clone();
            let (layers, entry) = running
                .as_ref()
                .map_or((&self.layers, &self.entry), |code| (&code.plan.requested, &code.entry));
            Rc::new(self.read(self.runtime()?, layers, entry, false)?)
        };
        code.mount.install(runtime, &code.reader())?;
        *self.worker_plan.lock().unwrap_or_else(PoisonError::into_inner) = Some(Arc::new(WorkerPlan {
            plan: code.plan.clone(),
            mount: Arc::clone(&code.mount),
            sources: Arc::clone(&code.sources),
            provider: Mutex::new(None),
        }));
        self.code.replace(Some(code));
        Ok(())
    }

    /// The generation's callbacks of one kind, in load order.
    fn hooks(&self, callback: ReloadCallback) -> Vec<Hook> {
        self.hooks
            .borrow()
            .iter()
            .filter(|hook| hook.callback == callback)
            .cloned()
            .collect()
    }

    /// Asks every module whether the application may reload now; the first to refuse says why.
    fn ask(&self, domain: &ScriptDomain, reason: &Message) -> Result<(), String> {
        for hook in self.hooks(ReloadCallback::Requested) {
            let mut answer = (None, None);
            call_hook(domain, &hook, Phase::OnDemand, |runtime, function| {
                answer = function.invoke::<(Option<bool>, Option<String>), _>(&runtime.stack(), (reason,))?;
                Ok(())
            })
            .map_err(|problem| format!("{}: reloadRequested failed: {problem}", hook.name))?;
            if answer.0 == Some(false) {
                let why = answer.1.unwrap_or_else(|| "it gave no reason".to_owned());
                return Err(format!("{} refused: {why}", hook.name));
            }
        }
        Ok(())
    }

    /// What every module wants its next self to have.
    fn save(&self, domain: &ScriptDomain) -> Result<Saved, String> {
        let mut saved = Saved::new();
        for hook in self.hooks(ReloadCallback::SaveState) {
            let mut state = Message::Nil;
            call_hook(domain, &hook, Phase::OnDemand, |runtime, function| {
                state = function.invoke_with(&runtime.stack(), (), |frame, value| {
                    Message::read(frame, value, "saveState").map_err(|problem| error(problem.to_string()))
                })?;
                if let Some(path) = find_handle(&state, "saveState") {
                    return Err(error(format!(
                        "{path} is a handle, and what it names ends with the code that made it"
                    )));
                }
                Ok(())
            })
            .map_err(|problem| format!("{}: saveState failed: {problem}", hook.name))?;
            if state != Message::Nil {
                saved.insert(hook.name, state);
            }
        }
        Ok(saved)
    }

    /// Gives each module what its last self saved. With `strict` the first that can't take it fails
    /// the load; without, each is a line in `notes`, as is state no module is there to take.
    fn restore(
        &self,
        domain: &ScriptDomain,
        saved: &Saved,
        strict: bool,
        notes: &mut Vec<String>,
    ) -> Result<(), RuntimeError> {
        let hooks = self.hooks(ReloadCallback::LoadState);
        for hook in &hooks {
            let Some(state) = saved.get(&hook.name) else {
                continue;
            };
            let taken = domain.call_between(
                hook.context,
                Phase::Load,
                Some(hook.source.clone()),
                hook.function.clone(),
                |runtime, function| function.invoke::<(), _>(&runtime.stack(), (state,)),
            );
            match taken {
                Err(RuntimeError::Script {
                    attribution,
                    phase,
                    message,
                }) if strict => {
                    return Err(RuntimeError::Script {
                        attribution,
                        phase,
                        message: format!("{}: loadState failed: {message}", hook.name),
                    });
                }
                Err(problem) if strict => return Err(problem),
                Err(problem) => notes.push(format!("{}: loadState failed: {}", hook.name, message_of(&problem))),
                Ok(()) => {}
            }
        }
        for name in saved.keys().filter(|name| !hooks.iter().any(|hook| hook.name == **name)) {
            notes.push(format!("{name} saved state, and has no loadState now to take it"));
        }
        Ok(())
    }

    /// Tells every module that the application is still, or again, running this code.
    fn tell_failed(&self, domain: &ScriptDomain, message: &str, report: &mut impl FnMut(&str)) {
        for hook in self.hooks(ReloadCallback::Failed) {
            let told = call_hook(domain, &hook, Phase::OnDemand, |runtime, function| {
                function.invoke::<(), _>(&runtime.stack(), (message,))
            });
            if let Err(problem) = told {
                report(&format!("{}: reloadFailed failed: {problem}", hook.name));
            }
        }
    }

    /// Loads the application into `runtime`, the domain's primary one. See the module docs.
    fn load(&self, runtime: &Runtime) -> l3i::Result<()> {
        let domain = crate::runtime::luau::domain_of(runtime)
            .ok_or_else(|| error("an application loads into a ScriptDomain's primary runtime"))?;
        self.hooks.borrow_mut().clear();
        self.mount(runtime)?;
        // From here until they are published, a lookup says the interfaces are being composed:
        // the layers' entrypoints run before any managed module, and are early too.
        crate::runtime::luau::compose_interfaces(runtime);
        package::run_entrypoints(runtime)?;
        let jess = state(runtime)?;
        let mut providers = Vec::new();
        let order = {
            let mounted = jess.packages.borrow();
            let mounted = mounted.as_ref().ok_or_else(|| error("the application mounted no plan"))?;
            mounted
                .dependency_order()
                .into_iter()
                .flat_map(|index| {
                    let id = mounted.id(index).to_owned();
                    mounted
                        .managed(index)
                        .iter()
                        .map(move |managed| (index, id.clone(), managed.clone()))
                        .collect::<Vec<_>>()
                })
                .collect::<Vec<_>>()
        };
        let mut declaring = Vec::new();
        for (index, package, managed) in order {
            let declared = Self::run_managed(runtime, index, &package, &managed)?;
            declaring.push(declared.context.clone());
            let context = domain
                .declare_context(
                    ContextSpec::new(&declared.context).schedule(
                        declared
                            .phases
                            .iter()
                            .map(|(phase, _, _)| *phase)
                            .chain((!declared.events.is_empty()).then_some(Phase::Event))
                            .chain([Phase::Timer]),
                    ),
                )
                .map_err(|problem| error(format!("{}: {problem}", declared.label)))?;
            for (phase, function, source) in declared.phases {
                domain
                    .bind_handlers(&declared.context, vec![(phase, function)], Some(&source))
                    .map_err(|problem| error(format!("{}: {problem}", declared.label)))?;
            }
            domain
                .bind_event_handlers(
                    &declared.context,
                    declared
                        .events
                        .into_iter()
                        .map(|(event, function, source)| (event, function, Some(source)))
                        .collect(),
                )
                .map_err(|problem| error(format!("{}: {problem}", declared.label)))?;
            self.hooks
                .borrow_mut()
                .extend(declared.reload.into_iter().map(|(callback, function, source)| Hook {
                    callback,
                    context,
                    name: declared.context.clone(),
                    function,
                    source,
                }));
            if let Some((id, table)) = declared.interface {
                providers.push(Provider {
                    label: declared.label,
                    context,
                    id,
                    table,
                    replaces: declared.replaces,
                });
            }
        }
        // A module the code no longer has leaves no context behind.
        for name in self.declared.replace(declaring) {
            if !self.declared.borrow().contains(&name) {
                domain.remove_context(&name);
            }
        }
        let effective = compose(runtime, &domain, providers)?;
        crate::runtime::luau::publish_interfaces(runtime, effective);
        self.run_entry(runtime)
    }

    /// Runs one managed module and checks what it returned. It loads as `require` and a layer's
    /// entrypoints load a package module: once per runtime, cached by its package identity, so
    /// a relative `require` of the same file, before or after, is the same instance.
    fn run_managed(runtime: &Runtime, index: usize, package: &str, managed: &Managed) -> l3i::Result<Declared> {
        let jess = state(runtime)?;
        let stack = runtime.stack();
        let module = {
            let mounted = jess.packages.borrow();
            let mounted = mounted.as_ref().ok_or_else(|| error("the application mounted no plan"))?;
            mounted.load(&stack, index, &managed.module)?.ok_or_else(|| {
                error(format!(
                    "managed '{}' of {package}: {package} doesn't hold '{}'",
                    managed.id, managed.module
                ))
            })?
        };
        let value = stack.with_frame(|frame| {
            let loaded = jess.loaded.push_to(frame)?;
            let cached = loaded.raw_get(frame, &module.key)?;
            if !cached.is_nil() {
                return Value::store(cached);
            }
            let chunk = jess.load_as(frame, &module.key, &module.chunk, &module.source)?;
            let value = chunk
                .invoke_with(frame, (managed.id.as_str(),), |_, value| Value::store(value))
                .map_err(|problem| {
                    error(format!(
                        "managed '{}' of {package} ({}) failed to load: {}",
                        managed.id,
                        module.chunk.trim_start_matches('@'),
                        crate::lua::error_message(&problem)
                    ))
                })?;
            crate::lua::require::freeze_export(&module.key, value.push_to(frame)?)?;
            value.push_to(frame)?;
            loaded.raw_set(frame, &module.key)?;
            Ok(value)
        })?;
        stack.with_frame(|frame| declared(frame, package, managed, &module.chunk, value.push_to(frame)?))
    }

    /// Runs the target's entry as a script, with the target's arguments; what it returns is
    /// ignored.
    fn run_entry(&self, runtime: &Runtime) -> l3i::Result<()> {
        let jess = state(runtime)?;
        let entry = self
            .code
            .borrow()
            .as_ref()
            .map(|code| code.entry.clone())
            .ok_or_else(|| error("the application read no code"))?;
        let module = {
            let mounted = jess.packages.borrow();
            let mounted = mounted.as_ref().ok_or_else(|| error("the application mounted no plan"))?;
            let index = mounted
                .index_of(&self.package)
                .ok_or_else(|| error(format!("{} activated without itself", self.package)))?;
            let stack = runtime.stack();
            mounted
                .load(&stack, index, &entry)?
                .ok_or_else(|| error(format!("target {}: {} doesn't hold '{entry}'", self.target, self.package)))?
        };
        crate::lua::scripts::run_entry(runtime, &module, &self.args)?;
        Ok(())
    }
}

/// The effective interfaces of `providers`, in composition order: each replaces the one before it
/// of its id, and is asked about it first.
fn compose(
    runtime: &Runtime,
    domain: &crate::runtime::DomainCore,
    providers: Vec<Provider>,
) -> l3i::Result<BTreeMap<String, Table>> {
    let mut effective: BTreeMap<String, Table> = BTreeMap::new();
    for provider in providers {
        if let (Some(previous), Some((callback, source))) = (effective.get(&provider.id), provider.replaces) {
            domain
                .call_in_context(runtime, provider.context, Phase::Load, Some(source), callback, |callback| {
                    callback.invoke::<(), _>(&runtime.stack(), (previous,))
                })
                .map_err(|problem| {
                    error(format!(
                        "{}: on.host.interfaceOverride of '{}' failed: {}",
                        provider.label,
                        provider.id,
                        message_of(&problem)
                    ))
                })?;
        }
        // Its turn is done: frozen, like a package export, so neither a consumer nor the next
        // provider can patch it for the whole domain.
        runtime.stack().with_frame(|frame| {
            let table = provider.table.push_to(frame)?;
            if !table.is_read_only() {
                table.set_read_only(true)?;
            }
            Ok(())
        })?;
        effective.insert(provider.id, provider.table);
    }
    Ok(effective)
}

/// Calls a module's reload callback between phases; the error is the message alone.
fn call_hook(
    domain: &ScriptDomain,
    hook: &Hook,
    phase: Phase,
    invoke: impl FnOnce(&Runtime, &Function) -> l3i::Result<()>,
) -> Result<(), String> {
    domain
        .call_between(hook.context, phase, Some(hook.source.clone()), hook.function.clone(), invoke)
        .map_err(|problem| message_of(&problem))
}

/// The code that was running before a reload, and what its modules saved.
struct Previous {
    code: Rc<Code>,
    saved: Saved,
    /// Why the code that replaced it isn't running.
    message: String,
}

/// An application target, loaded into a host of its own and ready to start. See the module docs.
pub struct Application {
    host: Host,
    setup: Rc<Setup>,
    diagnostics: Arc<Diagnostics>,
    /// Context names by id, kept past teardown for the diagnostics it reports.
    names: BTreeMap<ContextId, String>,
    step: FixedStep,
    pacing: Arc<Pacing>,
    reloads: Arc<ReloadRequest>,
    /// What to go back to, while a failed reload has left nothing running.
    previous: Option<Previous>,
    /// What its steps and [`Application::run`] tell each other about frames.
    frames: Frames,
    /// The GPU device the application's generations share, committed at the end of each frame.
    #[cfg(feature = "gpu")]
    device: Arc<crate::lua::SharedDevice>,
}

impl std::fmt::Debug for Application {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Application")
            .field("package", &self.setup.package)
            .field("target", &self.setup.target)
            .field("host", &self.host)
            .finish_non_exhaustive()
    }
}

fn worker_setup(
    accepted: Arc<Mutex<Option<Arc<WorkerPlan>>>>,
    worker_locations: Vec<String>,
    worker_capabilities: Vec<String>,
    worker_search: Search,
    worker_options: crate::lua::Options,
) -> crate::runtime::SetupHook {
    Arc::new(move |runtime: &Runtime| {
        let accepted = accepted
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .ok_or_else(|| error("worker package plan is not activated"))?;
        let plan = Arc::clone(&accepted);
        let worker_locations = worker_locations.clone();
        let worker_capabilities = worker_capabilities.clone();
        let worker_search = worker_search.clone();
        let worker_options = worker_options.clone();
        let provider = move || -> l3i::Result<Sender<package::ProviderRead>> {
            let mut provider = plan.provider.lock().unwrap_or_else(PoisonError::into_inner);
            if provider.is_none() {
                let (sender, receiver) = channel();
                let (ready, started) = sync_channel(1);
                let locations = worker_locations.clone();
                let capabilities = worker_capabilities.clone();
                let search = worker_search.clone();
                let options = worker_options.clone();
                let expected = plan.plan.clone();
                let thread = std::thread::Builder::new()
                    .name("jess-package-provider".to_owned())
                    .spawn(move || {
                        let result = (|| {
                            let runtime = crate::lua::runtime_with_capabilities(options, &capabilities)?;
                            let plan = package::mount_with(
                                &runtime,
                                &locations,
                                &expected.requested,
                                Some(&capabilities),
                                &search,
                            )?;
                            if plan != expected {
                                return Err(error("worker package plan changed since the application activated it"));
                            }
                            drop(ready.send(Ok(())));
                            package::serve_provider(&runtime, &receiver)
                        })();
                        if let Err(problem) = result {
                            drop(ready.send(Err(problem.to_string())));
                        }
                    })
                    .map_err(|problem| error(format!("cannot start worker package provider: {problem}")))?;
                started
                    .recv()
                    .map_err(|_| error("worker package provider failed to start"))?
                    .map_err(error)?;
                *provider = Some(WorkerProvider { sender, thread });
            }
            Ok(provider.as_ref().expect("provider just started").sender.clone())
        };
        // A module is the one the application read; only other files are read when asked for.
        let sources = Arc::clone(&accepted.sources);
        let read: package::ReadPayload = Rc::new(move |index, path| match module_source(&sources, index, path) {
            Some(source) => Ok(Some(source)),
            None => package::ProviderRead::ask(&provider()?, index, path),
        });
        accepted.mount.install(runtime, &read)
    })
}

fn target_search(request: &TargetRequest, inspection: &Inspection) -> Search {
    Search {
        paths: request.paths.clone(),
        candidates: request.candidates.clone(),
        pins: request.pins.clone(),
        roots: vec![inspection.id.clone()],
        dev: Vec::new(),
        image: request.image.clone(),
    }
}

/// The fixed step `target` declares, or the default one.
fn fixed_step(target: &Target) -> FixedStep {
    let rate = target.fixed_rate.unwrap_or(DEFAULT_FIXED_RATE).max(1);
    FixedStep {
        step: Duration::from_secs(1) / rate,
        max_catch_up: target.max_catch_up.unwrap_or(DEFAULT_MAX_CATCH_UP),
    }
}

/// The input of an application's host. A target that may open windows hears their keyboard and
/// pointer, whatever else its host polls; one that may not stays as headless as it was asked to be.
#[cfg(feature = "window")]
fn hearing(windowed: bool, input: Option<InputSource>) -> Option<InputSource> {
    use crate::window::WindowInput;

    if !windowed {
        return input;
    }
    Some(match input {
        Some(InputSource::Backend(backend)) => InputSource::Backend(Box::new(WindowInput::new(Some(backend)))),
        Some(InputSource::Synthetic) => InputSource::Synthetic,
        None => InputSource::Backend(Box::new(WindowInput::new(None))),
    })
}

/// The input of an application's host, which has no windows to hear.
#[cfg(not(feature = "window"))]
fn hearing(_windowed: bool, input: Option<InputSource>) -> Option<InputSource> {
    input
}

/// Loads the application target `target` of the package `inspection` describes, as `request`
/// asks, into a host of its own, set up as `launch` says. The domain's load resolves the package's
/// plan and admits every entrypoint against the target's capabilities before anything a package
/// holds runs.
///
/// # Errors
///
/// Returns an error if the plan doesn't resolve or needs a capability the target doesn't declare,
/// the host can't be built, or the application fails to load: a malformed managed module, an
/// override that raised, an entry that raised, or a `load` handler that did.
pub(crate) fn launch(
    options: &crate::lua::Options,
    request: &TargetRequest,
    inspection: &Inspection,
    target: &Target,
    launch: LaunchOptions,
) -> l3i::Result<Application> {
    let LaunchOptions { input, pace, reload } = launch;
    let step = fixed_step(target);
    let windowed = target
        .capabilities
        .iter()
        .any(|capability| capability == crate::lua::gpu::WINDOW_CAPABILITY);
    let pacing = Arc::new(pacing_of(target, windowed, step, pace)?);
    let layers = inspection.layers.iter().map(|layer| layer.id.clone()).collect::<Vec<_>>();
    let mut locations = vec![request.package.clone()];
    locations.extend_from_slice(&request.packages);
    let search = target_search(request, inspection);
    let worker_plan: Arc<Mutex<Option<Arc<WorkerPlan>>>> = Arc::new(Mutex::new(None));
    let worker_setup = worker_setup(
        Arc::clone(&worker_plan),
        locations.clone(),
        target.capabilities.clone(),
        search.clone(),
        options.clone(),
    );
    let setup = Rc::new(Setup {
        options: options.clone(),
        request: request.clone(),
        package: inspection.id.clone(),
        target: target.id.clone(),
        entry: target.entry.clone(),
        layers,
        code: RefCell::new(None),
        next: RefCell::new(None),
        hooks: RefCell::new(Vec::new()),
        locations,
        capabilities: target.capabilities.clone(),
        search,
        worker_plan,
        args: request.args.clone(),
        declared: RefCell::new(Vec::new()),
    });
    let factory: Arc<dyn RuntimeFactory> = Arc::new(ApplicationFactory {
        options: options.clone(),
        capabilities: target.capabilities.clone(),
    });
    let grant = RootAuthority::new().grant(CapabilitySet::from_names(&target.capabilities).map_err(l3i::Error::from)?);
    let diagnostics = Arc::new(Diagnostics::default());
    let reloads = Arc::new(ReloadRequest::new(reload));
    let spec = DomainSpec::new(format!("{}:{}", inspection.id, target.id), grant)
        .worker_setup(worker_setup)
        .diagnostics(diagnostics.clone())
        .fixed_step(step)
        .service(Arc::clone(&pacing))
        .service(Arc::clone(&reloads));
    // One GPU device for every generation, so a restart reloads code without reopening it.
    #[cfg(feature = "gpu")]
    let device = Arc::new(crate::lua::SharedDevice::default());
    #[cfg(feature = "gpu")]
    let spec = spec.service(Arc::clone(&device));
    let input = hearing(windowed, input);
    let host_spec = match input {
        Some(source) => HostSpec::new(spec).input(source),
        None => HostSpec::new(spec),
    };
    let host = Host::create(factory, host_spec).map_err(l3i::Error::from)?;
    let loading = Rc::clone(&setup);
    if let Err(problem) = host.domain().load(|runtime| loading.load(runtime)) {
        // Every failure the load reported, each attributed to the context it happened in (a
        // module's load handler) or to the application, and the first one when none was.
        let names = host
            .domain()
            .contexts()
            .into_iter()
            .map(|context| (context.id, context.name))
            .collect::<BTreeMap<_, _>>();
        let mut lines = diagnostics
            .drain(true)
            .iter()
            .map(|held| tell(&setup, &names, held))
            .collect::<Vec<_>>();
        if lines.is_empty() {
            lines.push(message_of(&problem));
        }
        drop(host.stop());
        return Err(error(format!(
            "{} target {} failed to load:\n{}",
            inspection.id,
            target.id,
            lines.join("\n")
        )));
    }
    let mut application = Application {
        host,
        setup,
        diagnostics,
        names: BTreeMap::new(),
        step,
        pacing,
        reloads,
        previous: None,
        frames: Frames::default(),
        #[cfg(feature = "gpu")]
        device,
    };
    application.remember_contexts();
    Ok(application)
}

impl Application {
    /// The host the application runs in.
    #[must_use]
    pub fn host(&self) -> &Host {
        &self.host
    }

    /// Its fixed step: how long each `fixedUpdate` step is, and how many one frame catches up on.
    #[must_use]
    pub fn fixed_step(&self) -> FixedStep {
        self.step
    }

    /// Its pacing: what it asks for, what overrides that, what is in effect, and how its frames
    /// are going. An embedder overrides the pace here, at any time, as `--pace` does at launch.
    #[must_use]
    pub fn pacing(&self) -> &Arc<Pacing> {
        &self.pacing
    }

    /// The application's domain.
    #[must_use]
    pub fn domain(&self) -> &ScriptDomain {
        self.host.domain()
    }

    fn remember_contexts(&mut self) {
        for context in self.host.domain().contexts() {
            self.names.insert(context.id, context.name);
        }
    }

    /// Starts the application: its `startup` handlers run.
    ///
    /// # Errors
    ///
    /// As [`ScriptDomain::start`]. A handler that raised is in the report and the diagnostics.
    pub fn start(&self) -> Result<PhaseReport, RuntimeError> {
        self.host.domain().start()
    }

    /// One frame of `delta`: input, fixed steps, update, late update, and the event drain.
    ///
    /// # Errors
    ///
    /// As [`Host::frame`].
    pub fn frame(&mut self, delta: Duration) -> Result<FrameReport, crate::host::Error> {
        self.host.frame(delta)
    }

    /// The status the application's code asked to stop with, if it asked.
    #[must_use]
    pub fn exit_requested(&self) -> Option<u8> {
        self.host.exit_requested()
    }

    /// Restarts the application as a new generation: shutdown handlers run, and its code loads
    /// again from the packages, all of it, in a new runtime: module tables, handlers, and
    /// interfaces are new, and nothing of the old generation is reachable or delivered.
    ///
    /// # Errors
    ///
    /// As [`Host::restart`]; a failed load leaves nothing running.
    pub fn restart(&mut self) -> Result<Generation, RuntimeError> {
        self.restart_with(|_| Ok(()))
    }

    /// Whether the application's code asked to be reloaded (`debug.reloadLua`) since it last was:
    /// for a driver of its own, which calls [`Application::reload`] between frames when it did.
    #[must_use]
    pub fn reload_requested(&self) -> bool {
        self.reloads.asked()
    }

    /// Replaces the application's code with what its packages hold now, if that is any good.
    ///
    /// The modules are asked first (`on.host.reloadRequested`). Then, with the old code still
    /// there to carry on, the packages are read again, every module is compiled, and the modules
    /// save what they want kept (`on.host.saveState`). Only then does it restart, as
    /// [`Application::restart`] does, from exactly the code that was checked; each module gets back
    /// what it saved (`on.host.loadState`) after the `load` handlers and before `startup`.
    ///
    /// New code that raises as it loads, or that can't take its state, is replaced by the code
    /// before it, started again with that same state. Code that stays because a reload failed is
    /// told (`on.host.reloadFailed`). What isn't an error goes to `report`, as a line for people.
    ///
    /// # Errors
    ///
    /// [`ReloadError`] when the new code isn't running, which says what is.
    pub fn reload(&mut self, report: &mut impl FnMut(&str)) -> Result<Generation, ReloadError> {
        let reason = self.reloads.take().unwrap_or_default();
        let setup = Rc::clone(&self.setup);
        setup.ask(self.host.domain(), &reason).map_err(ReloadError::Refused)?;
        let ready = setup
            .check()
            .map_err(|problem| crate::lua::error_message(&problem))
            .and_then(|code| Ok((code, setup.save(self.host.domain())?)));
        let (code, saved) = match ready {
            Ok(ready) => ready,
            Err(message) => {
                setup.tell_failed(self.host.domain(), &message, report);
                return Err(ReloadError::Rejected(message));
            }
        };
        let previous = setup.code.borrow().clone();
        match self.run_code(Rc::new(code), &saved, true, report) {
            Ok(generation) => Ok(generation),
            Err(problem) => {
                let message = message_of(&problem);
                if self.host.domain().state() != DomainState::Failed {
                    setup.tell_failed(self.host.domain(), &message, report);
                    return Err(ReloadError::Rejected(message));
                }
                self.previous = previous.map(|code| Previous {
                    code,
                    saved,
                    message: message.clone(),
                });
                match self.recover(report) {
                    Ok(_) => Err(ReloadError::RolledBack(message)),
                    Err(again) => Err(ReloadError::Down(format!("{message}\n{}", message_of(&again)))),
                }
            }
        }
    }

    /// Starts the code from before a failed reload again, with the state it saved, when
    /// [`Application::reload`] couldn't ([`ReloadError::Down`]): what stopped it may have passed,
    /// such as a port the new code still held.
    ///
    /// # Errors
    ///
    /// As [`Application::restart`]; the code is kept, to be tried again. When no reload has left
    /// the application down, this is a restart.
    pub fn recover(&mut self, report: &mut impl FnMut(&str)) -> Result<Generation, RuntimeError> {
        let Some(previous) = self.previous.take() else {
            return self.restart();
        };
        match self.run_code(Rc::clone(&previous.code), &previous.saved, false, report) {
            Ok(generation) => {
                let setup = Rc::clone(&self.setup);
                setup.tell_failed(self.host.domain(), &previous.message, report);
                Ok(generation)
            }
            Err(problem) => {
                self.previous = Some(previous);
                Err(problem)
            }
        }
    }

    /// Restarts the application as `code`, whose modules get what is `saved` before they start.
    fn run_code(
        &mut self,
        code: Rc<Code>,
        saved: &Saved,
        strict: bool,
        report: &mut impl FnMut(&str),
    ) -> Result<Generation, RuntimeError> {
        let setup = Rc::clone(&self.setup);
        setup.next.replace(Some(code));
        let mut notes = Vec::new();
        let generation = self.restart_with(|domain| setup.restore(domain, saved, strict, &mut notes));
        // A restart the domain refused loaded nothing.
        setup.next.take();
        self.flush(report);
        for note in notes {
            report(&note);
        }
        generation
    }

    fn restart_with(
        &mut self,
        restore: impl FnOnce(&ScriptDomain) -> Result<(), RuntimeError>,
    ) -> Result<Generation, RuntimeError> {
        let loading = Rc::clone(&self.setup);
        let pacing = Arc::clone(&self.pacing);
        let reloads = Arc::clone(&self.reloads);
        // What the old code asked for goes with it, forgotten as the new code loads: after the old
        // generation's shutdown handlers, which may still ask, and never by a restart the domain
        // refuses. An override, whoever runs it, stays.
        let load = move |runtime: &Runtime| {
            pacing.reset();
            reloads.take();
            loading.load(runtime)
        };
        // Windows the new code opens again by key stay open through the load, showing the last.
        #[cfg(feature = "window")]
        let generation = crate::window::reclaim(|| self.host.restart_with(load, restore));
        #[cfg(not(feature = "window"))]
        let generation = self.host.restart_with(load, restore);
        self.remember_contexts();
        generation
    }

    /// The diagnostics reported since the last call, each as a line for people: what failed,
    /// where (the managed module's context, by name), in which phase or named event, and the
    /// source line its handler was defined at. A run of identical diagnostics is its first and,
    /// when the run ends (or every few thousand), how many more there were; past a few thousand
    /// undrained, the rest are counted as dropped.
    #[must_use]
    pub fn diagnostics(&self) -> Vec<String> {
        self.diagnostics
            .drain(false)
            .iter()
            .map(|held| tell(&self.setup, &self.names, held))
            .collect()
    }

    /// The diagnostics reported since the last call, as the runtime reported them: each distinct
    /// one, without the counts of its repeats or of what was dropped.
    #[must_use]
    pub fn drain_diagnostics(&self) -> Vec<Diagnostic> {
        self.diagnostics
            .drain(false)
            .into_iter()
            .filter_map(|held| match held {
                Held::Reported(diagnostic) => Some(diagnostic),
                Held::Repeated { .. } | Held::Dropped(_) => None,
            })
            .collect()
    }

    /// `diagnostic` as a line for people.
    #[must_use]
    pub fn describe(&self, diagnostic: &Diagnostic) -> String {
        describe(&self.setup, &self.names, diagnostic)
    }

    /// Tears the application down: `shutdown` handlers, then the domain and host.
    ///
    /// # Errors
    ///
    /// As [`ScriptDomain::stop`].
    pub fn stop(self) -> Result<TeardownReport, RuntimeError> {
        let stopped = self.host.stop();
        #[cfg(feature = "window")]
        crate::window::release();
        stopped
    }

    /// Runs the application to the end: starts it, drives frames at its [`Pace`] until its code
    /// asks to stop, `frames` frames have run, or `interrupt` is set, and stops it,
    /// passing each diagnostic line to `report` as it comes. The status is the one the code asked
    /// for, 0 when it ran out of frames, and 130 when interrupted.
    ///
    /// However it ends, it ends the same way: the application is stopped, shutdown handlers and
    /// all, and what they report is passed on before the run returns.
    ///
    /// # Errors
    ///
    /// Returns an error if the domain refuses to start or to advance a frame (it isn't in a state
    /// to), or input fails to poll; that failure, not one teardown met after it.
    pub fn run(mut self, frames: Option<u64>, interrupt: &AtomicBool, mut report: impl FnMut(&str)) -> l3i::Result<u8> {
        let outcome = self.drive(frames, interrupt, &mut report);
        let diagnostics = Arc::clone(&self.diagnostics);
        let names = std::mem::take(&mut self.names);
        let setup = Rc::clone(&self.setup);
        // Teardown removes the contexts, so the names its diagnostics need are kept apart.
        let stopped = self.stop();
        for held in diagnostics.drain(true) {
            report(&tell(&setup, &names, &held));
        }
        let status = outcome?;
        stopped.map_err(l3i::Error::from)?;
        Ok(status)
    }

    /// [`Application::run`] up to teardown: startup, then frames until something says stop.
    fn drive(&mut self, frames: Option<u64>, interrupt: &AtomicBool, report: &mut impl FnMut(&str)) -> l3i::Result<u8> {
        let started = self.start();
        self.flush(report);
        started.map_err(l3i::Error::from)?;
        let mut ran = 0u64;
        let mut scheduler = Scheduler::new(Instant::now());
        let mut wait = (Wait::Now, None);
        loop {
            if let Some(status) = self.exit_requested() {
                return Ok(status);
            }
            if frames.is_some_and(|frames| ran >= frames) {
                return Ok(0);
            }
            if interrupt.load(Ordering::Acquire) {
                return Ok(130);
            }
            if self.reload_requested() {
                if let Err(problem) = self.reload(report) {
                    report(&problem.to_string());
                    if let ReloadError::Down(message) = problem {
                        // A run of so many frames has an end, and would wait for it here for ever.
                        if frames.is_some() {
                            return Err(error(message));
                        }
                        if !self.wait_to_recover(interrupt, report) {
                            return Ok(130);
                        }
                    }
                }
                self.flush(report);
                // However long that took, no frame of the new code's was late for it.
                scheduler = Scheduler::new(Instant::now());
                wait = (Wait::Now, None);
                continue;
            }
            self.frames.waited = waited(wait);
            let delta = scheduler.begin(Instant::now());
            let outcome = self.step(delta, report);
            let ended = self.frames.ended.take().expect("a step records how it ended");
            wait = (
                scheduler.wait(ended.worked, ended.effective, &ended.presentation),
                ended.pacer,
            );
            self.flush(report);
            outcome.map_err(|problem| error(problem.to_string()))?;
            ran += 1;
        }
    }

    /// Tries the code from before a failed reload again every second until it starts. False when
    /// `interrupt` is set first.
    fn wait_to_recover(&mut self, interrupt: &AtomicBool, report: &mut impl FnMut(&str)) -> bool {
        const EVERY: Duration = Duration::from_secs(1);
        const LOOK: Duration = Duration::from_millis(20);
        report("trying the code before it again every second");
        let mut tried = Instant::now();
        loop {
            if interrupt.load(Ordering::Acquire) {
                return false;
            }
            // Its windows are still open, and the window system expects them to answer.
            #[cfg(feature = "window")]
            crate::window::pump();
            if tried.elapsed() >= EVERY {
                if self.recover(report).is_ok() {
                    report("the code before it is running again");
                    return true;
                }
                tried = Instant::now();
            }
            std::thread::sleep(LOOK);
        }
    }

    /// One frame of `delta` as [`Application::run`] runs it: the window system's news, the frame
    /// ([`Application::frame`]), the frame's changes to what the GPU draws committed together,
    /// and the windows told to draw them; then, while they draw, the frame's collection
    /// ([`Host::collect`]). What windows and the GPU refused goes to `report`.
    ///
    /// Every step is a frame of the application's statistics (`application.frameStats`), however
    /// it is driven: it begins when the step does, with `delta` as its delta, and its work is the
    /// step's, to its windows told to draw; the pace in effect is resolved at its end. `waited` is
    /// what [`Application::run`] waited before it, and nothing for a driver of its own, which does
    /// its waiting outside. [`Application::frame`] is the domain's frame alone and counts in none
    /// of it.
    ///
    /// # Errors
    ///
    /// As [`Application::frame`].
    // Without a GPU there are no windows or commits to report on.
    #[cfg_attr(not(feature = "gpu"), allow(unused_variables))]
    pub fn step(&mut self, delta: Duration, report: &mut impl FnMut(&str)) -> Result<FrameReport, crate::host::Error> {
        let began = Instant::now();
        self.pacing.began(began, delta, std::mem::take(&mut self.frames.waited));
        // The window system's news reaches the frame's input; what the frame left the windows
        // showing is drawn after it.
        #[cfg(feature = "window")]
        {
            crate::window::pump();
            self.announce_windows(report);
        }
        let outcome = self.frame(delta);
        // What the frame changed about what the GPU draws, all of it at once.
        #[cfg(feature = "gpu")]
        if let Some(gpu) = self.device.opened()
            && let Err(problem) = gpu.commit()
        {
            report(&format!("the GPU refused a change: {problem}"));
        }
        #[cfg(feature = "window")]
        if let Err(failures) = crate::window::present() {
            for (title, problem) in failures {
                report(&format!("window {title}: {problem}"));
            }
        }
        // The windows draw on their presenters' threads: this is time the frame would otherwise wait.
        let collection = self.host.collect();
        self.pacing.collected(collection);
        self.end_frame(began);
        outcome.map(|report| FrameReport {
            collection: Some(collection),
            ..report
        })
    }

    /// Records how the frame that began at `began` ended, for its statistics and for
    /// [`Application::run`]'s wait. Which window paces is asked once the frame is submitted: the
    /// frame's own code may have opened, closed, or chosen it, and what display pacing waits for
    /// is that window drawing the commit this frame submitted.
    fn end_frame(&mut self, began: Instant) {
        let pacer = Pacer::now();
        let presentation = pacer.as_ref().map(Pacer::presentation).unwrap_or_default();
        let effective = crate::host::pacing::resolve(self.pacing.chosen(), &presentation, self.step.step);
        let worked = Instant::now();
        self.pacing.ended(worked - began, effective.pace(), &presentation);
        self.frames.ended = Some(Ended {
            worked,
            effective,
            presentation,
            pacer,
        });
    }

    /// Posts [`crate::window::NEWS`] for each window something happened to, for the frame's
    /// event drain to deliver: `{ title, key }`, and the handler reads the window's events.
    #[cfg(feature = "window")]
    fn announce_windows(&self, report: &mut impl FnMut(&str)) {
        let news = crate::window::news();
        if news.is_empty() {
            return;
        }
        let Ok(mailbox) = self.host.domain().mailbox() else {
            return;
        };
        for (title, key) in news {
            let payload = Message::map([
                ("title", Message::text(&title)),
                ("key", key.as_deref().map_or(Message::Nil, Message::text)),
            ]);
            if let Err(refused) = mailbox.post_named(crate::window::NEWS, payload) {
                report(&format!("window {title}: its news wasn't delivered: {refused}"));
            }
        }
    }

    fn flush(&self, report: &mut impl FnMut(&str)) {
        for line in self.diagnostics() {
            report(&line);
        }
    }
}

/// What an application's steps and [`Application::run`] tell each other about frames.
#[derive(Default)]
struct Frames {
    /// How long `run` waited before the frame it steps next, for its statistics.
    waited: Duration,
    /// How the last step ended, for `run` to decide its wait by: held in place, written every
    /// step and taken by `run`, so the hottest path allocates nothing for it.
    ended: Option<Ended>,
}

/// How a step ended: when its work did, the pace in effect, what the pacing window said, and the
/// pacing window itself.
struct Ended {
    worked: Instant,
    effective: Effective,
    presentation: Presentation,
    pacer: Option<Pacer>,
}

/// The pacing window as a frame was submitted, and the commit of its device the frame submitted
/// to it, which display pacing waits for it to draw.
struct Pacer {
    #[cfg(feature = "window")]
    window: crate::window::Pacer,
    #[cfg(feature = "window")]
    submitted: u64,
}

impl Pacer {
    /// The window pacing frames now, if there is one.
    fn now() -> Option<Pacer> {
        #[cfg(feature = "window")]
        return crate::window::pacer().map(|window| Pacer {
            submitted: window.submitted(),
            window,
        });
        #[cfg(not(feature = "window"))]
        None
    }

    /// What display pacing needs of it at a frame's end: never waits on it.
    fn presentation(&self) -> Presentation {
        #[cfg(feature = "window")]
        return Presentation {
            refresh: self.window.refresh().map(|refresh| refresh.duration),
            refresh_confirmed: self.window.refresh().is_some_and(|refresh| refresh.confirmed),
            waits: self.window.waits(),
            pending: self.window.pending(),
        };
        #[cfg(not(feature = "window"))]
        Presentation::default()
    }

    /// Waits until it has drawn the commit it was given, or `deadline`: whether it did.
    fn wait_presented(&self, deadline: Instant) -> bool {
        #[cfg(feature = "window")]
        return self.window.wait_presented(self.submitted, deadline);
        #[cfg(not(feature = "window"))]
        {
            let _ = deadline;
            false
        }
    }
}

/// Waits as `wait` says, on the pacing window it was decided with: how long it waited.
fn waited((wait, pacer): (Wait, Option<Pacer>)) -> Duration {
    crate::host::pacing::wait(wait, &mut crate::host::pacing::SystemClock, |give_up| {
        pacer.is_some_and(|pacer| pacer.wait_presented(give_up))
    })
}

/// The pacing an application target starts with: its manifest's pace, or by default the display
/// for one that may open windows and its fixed rate for one that may not; overridden by
/// `overridden`, whoever runs it.
fn pacing_of(target: &Target, windowed: bool, step: FixedStep, overridden: Option<Pace>) -> l3i::Result<Pacing> {
    let (requested, origin) = match &target.pace {
        Some(text) => (
            Pace::parse(text).ok_or_else(|| error(format!("target {}: '{text}' is no pace", target.id)))?,
            Origin::Manifest,
        ),
        None if windowed => (Pace::Display, Origin::Default),
        None => (Effective::Timer(step.step).pace(), Origin::Default),
    };
    let pacing = Pacing::new(requested, origin, step.step);
    pacing.set_override(overridden);
    Ok(pacing)
}

/// `diagnostic` as a line for people: the context it happened in by name (the application's
/// `<package>:<target>` when none), then phase, named event, and source.
fn describe(setup: &Setup, names: &BTreeMap<ContextId, String>, diagnostic: &Diagnostic) -> String {
    let place = diagnostic
        .attribution
        .context
        .and_then(|context| names.get(&context).cloned())
        .unwrap_or_else(|| format!("{}:{}", setup.package, setup.target));
    let phase = diagnostic.phase.map(|phase| format!(" during {phase}")).unwrap_or_default();
    let event = diagnostic
        .event
        .as_ref()
        .map(|event| format!(" '{event}'"))
        .unwrap_or_default();
    let source = diagnostic
        .source
        .as_ref()
        .map(|source| format!(" ({source})"))
        .unwrap_or_default();
    format!(
        "{} in {place}{phase}{event}{source}: {}",
        diagnostic.severity, diagnostic.message
    )
}

/// How many diagnostics an application holds for its driver before it counts the rest as dropped.
const HELD: usize = 4_096;

/// How many repeats of one diagnostic go by between reports of how many there have been.
const REPEATS_REPORTED_EVERY: u64 = 3_600;

/// One thing an application reported, as its driver reads it.
enum Held {
    /// A diagnostic, the first of any run of identical ones.
    Reported(Diagnostic),
    /// The diagnostic before it, repeated `times` more times since it was last told.
    Repeated { of: Diagnostic, times: u64 },
    /// Diagnostics past [`HELD`] that nobody drained in time, counted and gone.
    Dropped(u64),
}

#[derive(Default)]
struct Holding {
    held: Vec<Held>,
    dropped: u64,
    /// The last diagnostic reported, kept across drains, and how many times it has repeated
    /// since that was last told.
    last: Option<Diagnostic>,
    repeats: u64,
}

impl Holding {
    fn tell_repeats(&mut self) {
        if self.repeats == 0 {
            return;
        }
        if let Some(last) = &self.last {
            let repeated = Held::Repeated {
                of: last.clone(),
                times: self.repeats,
            };
            self.hold(repeated);
        }
        self.repeats = 0;
    }

    fn hold(&mut self, held: Held) {
        if self.held.len() < HELD {
            self.held.push(held);
        } else {
            self.dropped += 1;
        }
    }
}

/// An application's diagnostics, held for whoever drives it: at most [`HELD`] of them, and a run
/// of identical ones as the first and a count, so a handler that fails every frame says so once
/// and then how often, not sixty times a second.
#[derive(Default)]
struct Diagnostics(Mutex<Holding>);

impl DiagnosticSink for Diagnostics {
    fn report(&self, diagnostic: Diagnostic) {
        let mut holding = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if holding.last.as_ref() == Some(&diagnostic) {
            holding.repeats += 1;
            if holding.repeats >= REPEATS_REPORTED_EVERY {
                holding.tell_repeats();
            }
            return;
        }
        holding.tell_repeats();
        holding.last = Some(diagnostic.clone());
        holding.hold(Held::Reported(diagnostic));
    }
}

impl Diagnostics {
    /// What was held since the last drain; with `ending`, the count of a run of repeats still
    /// going, too, since nothing will end it now.
    fn drain(&self, ending: bool) -> Vec<Held> {
        let (mut held, dropped) = {
            let mut holding = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            if ending {
                holding.tell_repeats();
            }
            (std::mem::take(&mut holding.held), std::mem::take(&mut holding.dropped))
        };
        if dropped > 0 {
            held.push(Held::Dropped(dropped));
        }
        held
    }
}

/// `held` as a line for people.
fn tell(setup: &Setup, names: &BTreeMap<ContextId, String>, held: &Held) -> String {
    match held {
        Held::Reported(diagnostic) => describe(setup, names, diagnostic),
        Held::Repeated { of, times } => {
            format!("{} (repeated {times} more times)", describe(setup, names, of))
        }
        Held::Dropped(count) => format!("{count} more diagnostics were dropped: nothing read them in time"),
    }
}
