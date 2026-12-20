//! Reloading an application's code while it runs: `@jess/debug`, the copy of its code an
//! application keeps, and the callbacks its modules decide a reload with.
//!
//! `debug.reloadLua` only asks. The application reloads between frames ([`Application::reload`]):
//! the modules are asked, the packages are read again and every module compiled, and the modules
//! save what they want kept, all while the old code is still there to carry on if any of it
//! fails. Only then does the old code end and the new code start, from the copy that was checked
//! and never from what the disk says by then. New code that fails as it first runs is replaced by
//! the copy of the old code, which gets its saved state back.
//!
//! [`Application::reload`]: crate::lua::application::Application::reload

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::{Arc, Mutex, PoisonError};

use l3i::Runtime;
use l3i::bind::Call;
use l3i::memory::GcControl;
use l3i::stack::{Scope as _, ValueView};
use l3i::value::{Function, Table};

use crate::lua::package::{Plan, ReadPayload, SharedMount, Sources};
use crate::lua::{error, error_message, state};
use crate::runtime::{ContextId, Message, MessageKey};

/// A read this large leaves the runtime that did it a buffer worth collecting at once: nothing
/// else there makes garbage, so nothing else would set its collector going.
const LARGE_READ: usize = 1 << 20;

/// The service an application's domain carries for being asked to reload.
#[derive(Debug, Default)]
pub struct ReloadRequest {
    /// Whether whoever launched the application lets its code ask.
    pub allowed: bool,
    /// What the code said it asks for, when it has asked.
    reason: Mutex<Option<Message>>,
}

impl ReloadRequest {
    pub fn new(allowed: bool) -> ReloadRequest {
        ReloadRequest {
            allowed,
            reason: Mutex::new(None),
        }
    }

    fn ask(&self, reason: Message) {
        *self.reason.lock().unwrap_or_else(PoisonError::into_inner) = Some(reason);
    }

    pub fn asked(&self) -> bool {
        self.reason.lock().unwrap_or_else(PoisonError::into_inner).is_some()
    }

    /// The reason given with the request, which is then forgotten.
    pub fn take(&self) -> Option<Message> {
        self.reason.lock().unwrap_or_else(PoisonError::into_inner).take()
    }
}

/// `debug.reloadLua(reason)`: asks the application to load its code again after the current frame.
fn reload_lua(call: &Call<'_>, reason: Option<ValueView<'_>>) -> l3i::Result<()> {
    let no_application = || {
        error(
            "debug.reloadLua: needs an application; a script under jess run, jess test, or a command target ends when it returns, and can be run again",
        )
    };
    let authority = crate::runtime::current_authority().ok_or_else(no_application)?;
    if authority.attribution().worker.is_some() {
        return Err(error(
            "debug.reloadLua is for the application's own code; a worker asks it in a message",
        ));
    }
    let request = authority.service::<ReloadRequest>().ok_or_else(no_application)?;
    if !request.allowed {
        return Err(error(
            "debug.reloadLua: the program running this application doesn't let its code reload",
        ));
    }
    let reason = match reason {
        Some(reason) => call.with_frame(|frame| {
            Message::read(frame, reason, "reason").map_err(|problem| error(format!("debug.reloadLua: {problem}")))
        })?,
        None => Message::Nil,
    };
    request.ask(reason);
    Ok(())
}

/// The `jess.debug` table.
pub fn module(runtime: &Runtime) -> l3i::Result<Table> {
    let module = crate::lua::plan::Functions::module(runtime, "debug")?;
    module.function("reloadLua", reload_lua)?;
    module.finish()
}

/// The callbacks under `on.host` a managed module decides a reload with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReloadCallback {
    /// `reloadRequested(reason)`: false, and why, refuses.
    Requested,
    /// `saveState()`: what the module's next self gets.
    SaveState,
    /// `loadState(state)`: what its last self saved.
    LoadState,
    /// `reloadFailed(message)`: this code is still the one running.
    Failed,
}

/// One module's callback, in the generation that declared it.
#[derive(Clone)]
pub struct Hook {
    pub callback: ReloadCallback,
    pub context: ContextId,
    /// The context's name, which a module keeps from one generation to the next.
    pub name: String,
    pub function: Function,
    pub source: String,
}

/// An application's code as it was read: the plan, every module's source, and the runtime its
/// packages were opened in, for the files that aren't modules.
pub struct Code {
    pub plan: Plan,
    pub mount: Arc<SharedMount>,
    pub sources: Arc<Sources>,
    /// The module the application's target enters by.
    pub entry: String,
    opened: Runtime,
}

impl Code {
    /// The code of `plan`, which `opened` has mounted and run nothing of. With `check` every module
    /// is compiled, and the error names each one that doesn't.
    pub fn read(opened: Runtime, plan: Plan, entry: String, check: bool) -> l3i::Result<Code> {
        let (mount, sources) = {
            let jess = state(&opened)?;
            let mounted = jess.packages.borrow();
            let mounted = mounted.as_ref().ok_or_else(|| error("the application mounted no plan"))?;
            let stack = opened.stack();
            let mut sources: Sources = Vec::new();
            let mut problems = Vec::new();
            for (package, paths) in mounted.modules().enumerate() {
                let mut files = HashMap::new();
                for path in paths {
                    let Some(module) = mounted.load(&stack, package, path)? else {
                        continue;
                    };
                    if check && let Err(problem) = jess.load_as(&stack, &module.key, &module.chunk, &module.source) {
                        let chunk = module.chunk.trim_start_matches('@');
                        let message = error_message(&problem);
                        problems.push(if message.contains(chunk) {
                            message
                        } else {
                            format!("{chunk}{message}")
                        });
                    }
                    files.insert(path.to_owned(), module.source);
                }
                sources.push(files);
            }
            if !problems.is_empty() {
                return Err(error(problems.join("\n")));
            }
            jess.forget_package_bytecode();
            (mounted.shared(), sources)
        };
        opened.gc(GcControl::Collect);
        Ok(Code {
            plan,
            mount: Arc::new(mount),
            sources: Arc::new(sources),
            entry,
            opened,
        })
    }

    /// Reads the payload for the generation that runs this code: modules as they were read here,
    /// and any other file from where its package was opened.
    pub fn reader(self: &Rc<Code>) -> ReadPayload {
        let code = Rc::clone(self);
        Rc::new(move |package, path| {
            if let Some(source) = module_source(&code.sources, package, path) {
                return Ok(Some(source));
            }
            let read = {
                let jess = state(&code.opened)?;
                let mounted = jess.packages.borrow();
                let mounted = mounted.as_ref().ok_or_else(|| error("the application mounted no plan"))?;
                mounted.read(&code.opened.stack(), package, path)?
            };
            if read.as_ref().is_some_and(|bytes| bytes.len() >= LARGE_READ) {
                code.opened.gc(GcControl::Collect);
            }
            Ok(read)
        })
    }
}

/// The source of the module at `path` in `package`, if it is one.
pub fn module_source(sources: &Sources, package: usize, path: &str) -> Option<Vec<u8>> {
    sources.get(package)?.get(path).cloned()
}

/// Where in `state` a handle is, which names something that ends with the code that made it.
pub fn find_handle(state: &Message, path: &str) -> Option<String> {
    match state {
        Message::Handle(_) => Some(path.to_owned()),
        Message::List(items) => items
            .iter()
            .enumerate()
            .find_map(|(index, item)| find_handle(item, &format!("{path}[{}]", index + 1))),
        Message::Map(entries) => entries.iter().find_map(|(key, value)| {
            let path = match key {
                MessageKey::String(key) => format!("{path}.{}", String::from_utf8_lossy(key)),
                MessageKey::Number(key) => format!("{path}[{key}]"),
            };
            find_handle(value, &path)
        }),
        _ => None,
    }
}

/// Why an application isn't running the code it was asked to reload. Each holds the message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReloadError {
    /// A module's `reloadRequested` said no. Nothing was touched.
    Refused(String),
    /// The new code can't be read or compiled, or asks for what only a new start can give it, or a
    /// module couldn't save its state. The old code never stopped.
    Rejected(String),
    /// The new code failed as it first ran. The old code has been started again, with the state it
    /// saved.
    RolledBack(String),
    /// The new code failed as it first ran, and so did the old code after it. Nothing is running;
    /// [`Application::recover`] tries the old code again.
    ///
    /// [`Application::recover`]: crate::lua::application::Application::recover
    Down(String),
}

impl std::fmt::Display for ReloadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ReloadError::Refused(message) | ReloadError::Rejected(message) => write!(f, "not reloaded: {message}"),
            ReloadError::RolledBack(message) => {
                write!(f, "the new code failed, and the code before it is running again: {message}")
            }
            ReloadError::Down(message) => {
                write!(f, "the new code failed, and the code before it didn't start again: {message}")
            }
        }
    }
}

impl std::error::Error for ReloadError {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::ResourceHandle;

    #[test]
    fn a_handle_is_found_wherever_the_state_holds_it() {
        let handle = Message::Handle(ResourceHandle {
            kind: "stream".into(),
            id: 1,
        });
        let state = Message::map([("tracks", Message::List(vec![Message::Nil, Message::map([("feed", handle)])]))]);
        assert_eq!(find_handle(&state, "saveState").as_deref(), Some("saveState.tracks[2].feed"));
        assert_eq!(find_handle(&Message::map([("a", Message::Number(1.0))]), "saveState"), None);
    }
}
