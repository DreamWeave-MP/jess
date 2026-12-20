//! Reloading an application's code while it runs: what `debug.reloadLua` asks for, what the modules
//! decide, and which code is running after each way a reload can go.

use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use jess::lua::Options;
use jess::lua::application::{Application, ReloadError};
use jess::lua::l3i::memory::GcControl;
use jess::lua::package::{self, LaunchOptions, Launched, TargetRequest};
use jess::runtime::{DomainState, Message, WorkerSpec};

use super::write;

/// A one-module application that may reload. The module is `source`; it holds the capability to
/// start workers and may read its own payload.
struct App {
    root: tempfile::TempDir,
    application: Application,
}

const MANIFEST: &str = r#"manifest_version = 1

[package]
id = "org.example.reload"
version = "1.0.0"
jess_api = "1"
include = ["src"]

[managed.main]
module = "src/main.jsl"

[targets.app]
kind = "application"
entry = "src/entry.jsl"
capabilities = ["worker.spawn"]
"#;

/// A module that counts its updates, keeps the count through a reload, and says what it is told.
fn counter(version: &str) -> String {
    format!(
        r"
local count, heard = 0, 'nothing'
return {{
  on = {{
    host = {{
      update = function() count += 1 end,
      saveState = function() return {{ count = count }} end,
      loadState = function(state) count = state.count end,
      reloadFailed = function(message) heard = message end,
      onDemand = function(case)
        if case == 'reload' then require('@jess/debug').reloadLua('asked') return end
        error(`SAID {version} {{count}} {{heard}}`, 0)
      end,
    }},
  }},
}}
"
    )
}

impl App {
    fn new(source: &str) -> App {
        App::with(source, &[])
    }

    fn with(source: &str, more: &[(&str, &str)]) -> App {
        let root = tempfile::tempdir().unwrap();
        let mut files = vec![
            ("jess.toml", MANIFEST),
            ("src/main.jsl", source),
            ("src/entry.jsl", "return nil\n"),
        ];
        files.extend_from_slice(more);
        write(root.path(), &files);
        let application = launch(root.path(), true);
        application.start().unwrap();
        App { root, application }
    }

    fn edit(&self, path: &str, text: &str) {
        std::fs::write(self.root.path().join(path), text).unwrap();
    }

    fn update(&mut self, times: usize) {
        for _ in 0..times {
            let report = self.application.frame(Duration::from_millis(16)).unwrap();
            assert!(report.failures().is_empty(), "{:?}", report.failures());
        }
    }

    /// What the module says when asked: its version, its count, and what it heard.
    fn says(&self) -> String {
        let report = self
            .application
            .domain()
            .run_phase(jess::runtime::Phase::OnDemand, &Message::text("say"))
            .unwrap();
        // Its answer is an error, which is no news of the application's.
        drop(self.application.diagnostics());
        let said = report.failures[0].to_string();
        said.split_once("SAID ").expect("the module answered").1.to_owned()
    }

    /// Reloads, and gives the outcome with every line reported.
    fn reload(&mut self) -> (Result<(), ReloadError>, Vec<String>) {
        let mut lines = Vec::new();
        let outcome = self.application.reload(&mut |line: &str| lines.push(line.to_owned()));
        (outcome.map(drop), lines)
    }
}

fn launch(root: &Path, reload: bool) -> Application {
    let request = TargetRequest {
        package: root.display().to_string(),
        target: Some("app".to_owned()),
        ..TargetRequest::default()
    };
    let options = LaunchOptions {
        reload,
        ..LaunchOptions::default()
    };
    match package::launch_with(&Options::default(), &request, options).unwrap_or_else(|problem| panic!("{problem}")) {
        Launched::Application(application) => application,
        Launched::Command(_) => panic!("a command target"),
    }
}

#[test]
fn an_edit_takes_effect_and_the_module_keeps_what_it_saved() {
    let mut app = App::new(&counter("one"));
    app.update(3);
    app.edit("src/main.jsl", &counter("two"));
    assert_eq!(app.says(), "one 3 nothing", "nothing changes until it is asked to");
    assert!(!app.application.reload_requested());
    app.application
        .domain()
        .run_phase(jess::runtime::Phase::OnDemand, &Message::text("reload"))
        .unwrap();
    assert!(app.application.reload_requested());
    assert_eq!(app.reload(), (Ok(()), Vec::new()));
    assert!(!app.application.reload_requested(), "asked once, reloaded once");
    app.update(1);
    assert_eq!(app.says(), "two 4 nothing");
    app.application.stop().unwrap();
}

#[test]
fn code_that_does_not_compile_never_replaces_what_runs() {
    let mut app = App::new(&counter("one"));
    app.update(2);
    let generation = app.application.domain().generation();
    app.edit("src/main.jsl", "local = 1\n");
    app.edit("src/entry.jsl", "return )\n");
    let (outcome, _) = app.reload();
    let Err(ReloadError::Rejected(message)) = outcome else {
        panic!("{outcome:?}")
    };
    for file in ["src/main.jsl", "src/entry.jsl"] {
        assert!(message.contains(file), "every module that is wrong is named: {message}");
    }
    assert_eq!(app.application.domain().generation(), generation);
    app.update(1);
    assert!(app.says().starts_with("one 3 "), "{}", app.says());
    assert!(app.says().contains("src/main.jsl"), "it was told: {}", app.says());

    app.edit("src/main.jsl", &counter("two"));
    app.edit("src/entry.jsl", "return nil\n");
    assert_eq!(app.reload().0, Ok(()));
    assert_eq!(app.says(), "two 3 nothing");
    app.application.stop().unwrap();
}

#[test]
fn code_that_fails_as_it_first_runs_is_replaced_by_the_code_before_it() {
    let broken = [
        ("the module raises", "error('broken module')\n".to_owned(), "broken module"),
        (
            "its load handler raises",
            counter("two").replace("update =", "load = function() error('broken load') end, update ="),
            "broken load",
        ),
        (
            "it can't take the state",
            counter("two").replace("count = state.count", "error('broken state')"),
            "broken state",
        ),
        (
            "it requires what isn't there",
            "return require('./missing')\n".to_owned(),
            "missing",
        ),
    ];
    let mut app = App::new(&counter("one"));
    for (what, source, expected) in broken {
        app.update(1);
        let before = app.says().split(' ').nth(1).unwrap().to_owned();
        app.edit("src/main.jsl", &source);
        let (outcome, _) = app.reload();
        assert!(
            matches!(&outcome, Err(ReloadError::RolledBack(message)) if message.contains(expected)),
            "{what}: {outcome:?}"
        );
        let said = app.says();
        assert!(
            said.starts_with(&format!("one {before} ")),
            "{what}: its state came back: {said}"
        );
        assert!(said.contains(expected), "{what}: it was told: {said}");
        app.update(1);
    }
    app.edit("src/main.jsl", &counter("two"));
    assert_eq!(app.reload().0, Ok(()));
    assert!(app.says().starts_with("two 8 "), "{}", app.says());
    app.application.stop().unwrap();
}

/// Code that worked once and fails when it is started again leaves nothing running, and can be
/// tried until it starts.
#[test]
fn an_application_that_is_down_can_recover() {
    // A module that loads when the file beside it says so: the world changing under the code.
    let source = counter("one").replace(
        "local count",
        "assert(jess.payload().read('src/ready.txt'), 'not ready')\nlocal count",
    );
    let mut app = App::with(&source, &[("src/ready.txt", "yes")]);
    app.update(2);
    app.edit("src/main.jsl", "error('broken module')\n");
    let ready = app.root.path().join("src/ready.txt");
    std::fs::remove_file(&ready).unwrap();
    let (outcome, _) = app.reload();
    assert!(
        matches!(&outcome, Err(ReloadError::Down(message)) if message.contains("broken module")),
        "{outcome:?}"
    );
    assert_eq!(app.application.domain().state(), DomainState::Failed);
    assert!(app.application.recover(&mut |_| ()).is_err());
    std::fs::write(&ready, "yes").unwrap();
    app.application.recover(&mut |_| ()).unwrap();
    assert_eq!(app.application.domain().state(), DomainState::Running);
    assert!(app.says().starts_with("one 2 "), "{}", app.says());
    assert!(app.says().contains("broken module"), "{}", app.says());
    app.application.stop().unwrap();
}

#[test]
fn a_module_refuses_a_reload_and_says_why() {
    let source = counter("one").replace(
        "update =",
        "reloadRequested = function(reason) return false, `recording, not {reason}` end, update =",
    );
    let mut app = App::new(&source);
    app.edit("src/main.jsl", &counter("two"));
    app.application
        .domain()
        .run_phase(jess::runtime::Phase::OnDemand, &Message::text("reload"))
        .unwrap();
    let (outcome, _) = app.reload();
    assert_eq!(
        outcome,
        Err(ReloadError::Refused(
            "org.example.reload/main refused: recording, not asked".to_owned()
        ))
    );
    assert_eq!(app.says(), "one 0 nothing", "a refusal is no failure");
    app.application.stop().unwrap();
}

#[test]
fn state_that_cannot_be_carried_stops_the_reload() {
    for (state, expected) in [("{ list = { print } }", "list[1]"), ("error('not now')", "not now")] {
        let source = counter("one").replace("return { count = count }", &format!("return {state}"));
        let mut app = App::new(&source);
        let (outcome, _) = app.reload();
        assert!(
            matches!(&outcome, Err(ReloadError::Rejected(message)) if message.contains(expected) && message.contains("org.example.reload/main")),
            "{outcome:?}"
        );
        app.update(1);
        assert!(app.says().starts_with("one 1 "), "{}", app.says());
        app.application.stop().unwrap();
    }
}

#[test]
fn state_nobody_takes_is_said() {
    let mut app = App::new(&counter("one"));
    app.edit(
        "src/main.jsl",
        &counter("two").replace("loadState = function(state) count = state.count end,", ""),
    );
    let (outcome, lines) = app.reload();
    assert_eq!(outcome, Ok(()));
    assert_eq!(
        lines,
        ["org.example.reload/main saved state, and has no loadState now to take it"]
    );
    app.application.stop().unwrap();
}

#[test]
fn a_reload_grants_nothing_new() {
    let mut app = App::new(&counter("one"));
    app.edit(
        "jess.toml",
        &MANIFEST.replace("[\"worker.spawn\"]", "[\"worker.spawn\", \"network.transport\"]"),
    );
    let (outcome, _) = app.reload();
    assert!(
        matches!(&outcome, Err(ReloadError::Rejected(message)) if message.contains("network.transport")),
        "{outcome:?}"
    );
    app.application.stop().unwrap();
}

/// A worker started after the files changed runs the code the application runs, not the disk's.
#[test]
fn workers_run_the_code_their_application_runs() {
    const ASK: &str = "local helper = require('@example/helper'); return function() return helper.version end";
    let manifest = format!(
        "{MANIFEST}\n[modules]\n\"@example/helper\" = \"src/helper.jsl\"\n\n[[layer]]\nid = \"example.helper\"\nexports = [\"@example/helper\"]\n"
    );
    let source = counter("one");
    let mut app = App::with(
        &source,
        &[("jess.toml", &manifest), ("src/helper.jsl", "return { version = 1 }\n")],
    );
    let version = |app: &App| {
        let domain = app.application.domain();
        let worker = domain.spawn_worker(WorkerSpec::new("asker", ASK)).unwrap();
        domain.send_to_worker(worker, Message::Nil).unwrap();
        domain.receive_from_worker(worker, Some(Duration::from_secs(20))).unwrap()
    };
    app.edit("src/helper.jsl", "return { version = 2 }\n");
    assert_eq!(version(&app), Some(Message::Number(1.0)));
    assert_eq!(app.reload().0, Ok(()));
    assert_eq!(version(&app), Some(Message::Number(2.0)));
    app.edit("src/helper.jsl", "return { version = 3 }\n");
    app.edit("src/main.jsl", "error('broken module')\n");
    assert!(matches!(app.reload().0, Err(ReloadError::RolledBack(_))));
    assert_eq!(
        version(&app),
        Some(Message::Number(2.0)),
        "the old code's workers are its own"
    );
    app.application.stop().unwrap();
}

#[test]
fn a_hundred_reloads_leave_nothing_behind() {
    let source = counter("one").replace(
        "local count",
        "local held = require('@jess/worker').spawn { source = 'return function() end' }\nlocal count",
    );
    let mut app = App::new(&source);
    let mut heaps = Vec::new();
    for _ in 0..100 {
        app.update(1);
        assert_eq!(app.reload().0, Ok(()));
        assert_eq!(app.application.domain().workers().len(), 1);
        heaps.push(
            app.application
                .domain()
                .with_runtime(|runtime| {
                    runtime.gc(GcControl::Collect);
                    runtime.gc(GcControl::Count)
                })
                .unwrap(),
        );
    }
    assert!(app.says().starts_with("one 100 "), "{}", app.says());
    assert!(
        heaps[99] <= heaps[9] + heaps[9] / 10,
        "the heap grew from {} KiB to {} KiB",
        heaps[9],
        heaps[99]
    );
    app.application.stop().unwrap();
}

/// The whole loop, as the command line runs it: the code asks, the reload happens between frames,
/// a failure is said, and the run goes on to the status the code ends with.
#[test]
fn a_run_reloads_when_its_code_asks() {
    let source = r"
local debugging = require('@jess/debug')
local application = require('@jess/application')
local frames, generation = 0, 1
return {
  on = {
    host = {
      update = function()
        frames += 1
        if frames == 2 and generation < 4 then debugging.reloadLua() end
        if frames == 3 then application.exit(generation) end
      end,
      saveState = function() return generation end,
      loadState = function(saved) generation = saved + 1 end,
    },
  },
}
";
    let root = tempfile::tempdir().unwrap();
    write(
        root.path(),
        &[
            ("jess.toml", MANIFEST),
            ("src/main.jsl", source),
            ("src/entry.jsl", "return nil\n"),
        ],
    );
    let mut lines = Vec::new();
    let status = launch(root.path(), true)
        .run(Some(1_000), &AtomicBool::new(false), |line| lines.push(line.to_owned()))
        .unwrap();
    assert_eq!((status, lines), (4, Vec::new()));
}

/// With neither the new code nor the old able to start, a run stays up and tries the old one again.
#[test]
fn a_run_that_is_down_waits_for_the_code_before_it() {
    let source = r"
assert(jess.payload().read('src/ready.txt'), 'not ready')
return {
  on = {
    host = {
      update = function() require('@jess/debug').reloadLua() end,
      reloadFailed = function(message)
        require('@jess/application').exit(if string.find(message, 'broken module') then 7 else 8)
      end,
    },
  },
}
";
    let root = tempfile::tempdir().unwrap();
    let ready = root.path().join("src/ready.txt");
    write(
        root.path(),
        &[
            ("jess.toml", MANIFEST),
            ("src/main.jsl", source),
            ("src/entry.jsl", "return nil\n"),
            ("src/ready.txt", "yes"),
        ],
    );
    let down = || {
        std::fs::write(root.path().join("src/main.jsl"), source).unwrap();
        std::fs::write(&ready, "yes").unwrap();
        let application = launch(root.path(), true);
        std::fs::write(root.path().join("src/main.jsl"), "error('broken module')\n").unwrap();
        std::fs::remove_file(&ready).unwrap();
        application
    };
    let mut waited = false;
    let status = down()
        .run(None, &AtomicBool::new(false), |line| {
            if line.contains("trying the code before it again") {
                waited = true;
                std::fs::write(&ready, "yes").unwrap();
            }
        })
        .unwrap();
    assert_eq!((status, waited), (7, true));

    let bounded = down().run(Some(5), &AtomicBool::new(false), |_| ()).unwrap_err().to_string();
    assert!(bounded.contains("broken module"), "a run with an end doesn't wait: {bounded}");
}

#[test]
fn only_an_application_that_may_reload_can_ask() {
    const ASK: &str = "require('@jess/debug').reloadLua()";
    let outside = jess::lua::runtime(Options::default()).unwrap();
    let problem = outside.eval::<()>(ASK).unwrap_err().to_string();
    assert!(problem.contains("debug.reloadLua: needs an application"), "{problem}");

    let app = App::new(&counter("one"));
    let domain = app.application.domain();
    let worker = domain
        .spawn_worker(WorkerSpec::new("asker", format!("return function() {ASK} end")))
        .unwrap();
    domain.send_to_worker(worker, Message::Nil).unwrap();
    let problem = domain
        .receive_from_worker(worker, Some(Duration::from_secs(20)))
        .unwrap_err()
        .to_string();
    assert!(problem.contains("for the application's own code"), "{problem}");

    let kept = launch(app.root.path(), false);
    kept.start().unwrap();
    let report = kept
        .domain()
        .run_phase(jess::runtime::Phase::OnDemand, &Message::text("reload"))
        .unwrap();
    let problem = report.failures[0].to_string();
    assert!(problem.contains("doesn't let its code reload"), "{problem}");
    kept.stop().unwrap();
    app.application.stop().unwrap();
}
