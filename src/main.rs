// clap turns doc comments into terminal help, where Markdown backticks print literally.
#![allow(clippy::doc_markdown)]

use std::process::ExitCode;

use clap::{CommandFactory, FromArgMatches, Parser, Subcommand};
use clap_complete::Shell;

#[path = "cli/application.rs"]
mod application;
#[path = "cli/check.rs"]
mod check;
#[path = "cli/docs.rs"]
mod docs;
#[path = "cli/init.rs"]
mod init;
#[path = "cli/install.rs"]
mod install;
#[path = "cli/output.rs"]
mod output;
#[path = "cli/package.rs"]
mod package;
#[path = "cli/run.rs"]
mod run;
#[path = "cli/test.rs"]
mod test;
#[path = "cli/types.rs"]
mod types;
#[path = "cli/workspace.rs"]
mod workspace;

/// Where `jess --help` sends people new to jess.
const START_HERE: &str = "Start here:
  jess init my-scripts        Set up a folder for Luau scripts, with types for your editor
  jess run script.jsl        Run a Luau script with the jess API
  jess docs                  Read the guide here, without the network

Docs: https://DreamWeave-MP.github.io/jess";

/// The version line. A build without l3i's verified toolchain (`L3I_UNVERIFIED_TOOLCHAIN`, as the
/// no-LTO development setup sets) runs Luau without cross-language LTO, so it says so: the bench
/// harness refuses to measure it.
const VERSION: &str = if option_env!("L3I_UNVERIFIED_TOOLCHAIN").is_some() {
    concat!(
        env!("CARGO_PKG_VERSION"),
        " (unverified toolchain, no cross-language LTO: not for measuring)"
    )
} else {
    env!("CARGO_PKG_VERSION")
};

#[derive(Debug, Parser)]
#[command(
    name = "jess",
    version = VERSION,
    propagate_version = true,
    about = "Run Luau applications and manage packages",
    after_help = START_HERE
)]
struct Cli {
    /// Output format: YAML (the default), compact one-line JSON, or TOML.
    #[arg(long, global = true, value_enum)]
    format: Option<output::Format>,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Run a Luau script with the jess API.
    Run(Box<run::RunArgs>),
    /// Run Luau test modules returning an @jess/test suite.
    Test(Box<test::TestArgs>),
    /// Type-check Luau scripts in strict mode, with jess's types and any packages they require.
    /// Runs nothing.
    Check(Box<check::CheckArgs>),
    /// Pack a Package Source folder into a JPK.
    Pack(Box<package::PackArgs>),
    /// Inspect, resolve, and test packages: Package Source folders and JPKs.
    Package(Box<package::PackageArgs>),
    /// Work in a workspace: the Package Sources a jess-workspace.toml lists, developed together.
    Workspace(Box<workspace::WorkspaceArgs>),
    /// Put an application on the PATH: a package from its publisher, a .jsw, or a workspace,
    /// embedded in this jess as one executable per command it exports.
    #[command(disable_version_flag = true)]
    Install(Box<install::InstallArgs>),
    /// Remove applications jess install put on the PATH.
    Uninstall(Box<install::UninstallArgs>),
    /// Set up a folder for Luau scripts: jess's types, an example, and editor settings.
    Init(Box<init::InitArgs>),
    /// Write jess's Luau types into a folder: jess.d.jsl and one stub module per require name.
    LuauTypes(Box<types::LuauTypesArgs>),
    /// Read the guide this jess carries: the pages it has, or one of them.
    Docs(Box<docs::DocsArgs>),
    /// Generate shell completion scripts.
    Completions(Box<CompletionsArgs>),
    /// Generate man pages: jess(1) to stdout, or one page per command into a folder.
    Man(Box<ManArgs>),
}

#[derive(Debug, Parser)]
struct CompletionsArgs {
    /// The shell to generate completions for.
    shell: Shell,
}

#[derive(Debug, Parser)]
struct ManArgs {
    /// Folder to write jess.1 and a page per subcommand (jess-package-inspect.1, ...) into.
    #[arg(long)]
    output: Option<std::path::PathBuf>,
}

/// The section a macOS jess reserves for the packed workspace a standalone executable carries:
/// `jess workspace pack --runtime` grows it to hold one. Code signing on macOS seals the file, so
/// a payload can't follow it; it goes in a section of its own, which only the linker can add room
/// for. It holds the trailer magic until then.
#[cfg(target_os = "macos")]
#[used]
#[unsafe(link_section = "__JESS,__jsw")]
static PACKED_WORKSPACE: [u8; 16] = *jess::lua::image::MAGIC;

fn main() -> ExitCode {
    restore_default_sigpipe();
    // An executable carrying a packed workspace is that application, not jess: every argument is
    // the application's.
    let outcome = match jess::lua::image::Image::embedded() {
        Err(problem) => Err(problem),
        Ok(Some(image)) => {
            let args = std::env::args_os()
                .skip(1)
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect();
            workspace::run_standalone(image, args)
        }
        Ok(None) => {
            if let Some((image, args)) = image_to_run() {
                image.and_then(|image| workspace::run_packed(image, None, args))
            } else if let Some((script, args)) = script_to_run() {
                run::run_as_program(script, args)
            } else {
                let matches = command().get_matches();
                let cli = Cli::from_arg_matches(&matches).unwrap_or_else(|error| error.exit());
                run(cli)
            }
        }
    };
    match outcome {
        Ok(code) => ExitCode::from(code),
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

/// The packed workspace `jess <app>.jsw [ARGS]...` names, and its arguments: a first argument
/// ending in `.jsw`, which no command is called, is an application to run, its default target
/// getting every argument after it.
fn image_to_run() -> Option<(Result<jess::lua::image::Image, String>, Vec<String>)> {
    let mut args = std::env::args_os().skip(1);
    let first = args.next()?;
    let path = std::path::Path::new(&first);
    if !path
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("jsw"))
    {
        return None;
    }
    let image = jess::lua::image::Image::open(path).map_err(|error| format!("failed to open '{}': {error}", path.display()));
    let rest = args.map(|arg| arg.to_string_lossy().into_owned()).collect();
    Some((image, rest))
}

/// The script `jess <script>.jsl [ARGS]...` names, and its arguments: a first argument ending in
/// `.jsl`, which no command is called, is a program to run. It is what a shebang line hands jess.
fn script_to_run() -> Option<(std::path::PathBuf, Vec<String>)> {
    let mut args = std::env::args_os().skip(1);
    let first = args.next()?;
    let script = std::path::Path::new(&first);
    let is_script = script
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("jsl"));
    if !is_script {
        return None;
    }
    let rest = args.map(|arg| arg.to_string_lossy().into_owned()).collect();
    Some((script.to_path_buf(), rest))
}

/// Leaves `runtime` and what came out of it for the process's exit to reclaim.
///
/// The exit comes right after, and freeing a whole load order piece by piece only delays it. What
/// buffers and needs closing to finish (a writer a script never closed) is closed first. A run
/// that opened a GPU is freed instead, its devices with it: a GPU driver works on threads of its
/// own, and an exit with a device alive tears the driver down under them.
pub fn leave<T>(runtime: l3i::Runtime, values: T) {
    runtime.shutdown();
    #[cfg(feature = "gpu")]
    if jess::gpu::opened() {
        drop(values);
        drop(runtime);
        return;
    }
    std::mem::forget((runtime, values));
}

fn command() -> clap::Command {
    Cli::command()
}

/// Prints jess(1), or writes a page for every command into `folder` and reports them.
fn man(folder: Option<&std::path::Path>, format: output::Format) -> Result<(), String> {
    fn pages(
        command: clap::Command,
        prefix: &str,
        folder: &std::path::Path,
        written: &mut Vec<String>,
    ) -> Result<(), String> {
        let name = if prefix.is_empty() {
            command.get_name().to_owned()
        } else {
            format!("{prefix}-{}", command.get_name())
        };
        for subcommand in command.get_subcommands().filter(|subcommand| !subcommand.is_hide_set()) {
            pages(subcommand.clone(), &name, folder, written)?;
        }
        let page = clap_mangen::Man::new(command.display_name(&name).bin_name(name.replace('-', " ")))
            .source(concat!("jess ", env!("CARGO_PKG_VERSION")));
        let path = page
            .generate_to(folder)
            .map_err(|error| format!("failed to write the man page for {name}: {error}"))?;
        written.push(path.display().to_string());
        Ok(())
    }

    let mut command = command().disable_help_subcommand(true);
    command.build();
    let Some(folder) = folder else {
        return clap_mangen::Man::new(command)
            .render(&mut std::io::stdout())
            .map_err(|error| format!("failed to render man page: {error}"));
    };
    std::fs::create_dir_all(folder).map_err(|error| format!("failed to create '{}': {error}", folder.display()))?;
    let mut written = Vec::new();
    pages(command, "", folder, &mut written)?;
    written.sort();
    output::print(&serde_json::json!({ "written": written }), format)
}

/// Rust ignores SIGPIPE, turning `jess ... | head` into write errors and panics. Restore the
/// default so a closed pipe ends the process quietly, like other command-line tools.
fn restore_default_sigpipe() {
    #[cfg(unix)]
    // SAFETY: called first thing in `main`, before any threads exist; SIG_DFL is always valid.
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
}

fn run(cli: Cli) -> Result<u8, String> {
    let Some(subcommand) = cli.command else {
        return command()
            .print_help()
            .map(|()| 0)
            .map_err(|error| format!("failed to print the help: {error}"));
    };
    match subcommand {
        Command::Completions(args) => {
            clap_complete::generate(args.shell, &mut command(), "jess", &mut std::io::stdout());
            Ok(0)
        }
        Command::Man(args) => man(args.output.as_deref(), cli.format.unwrap_or(output::Format::Yaml)).map(|()| 0),
        Command::LuauTypes(args) => types::run(&args, cli.format.unwrap_or(output::Format::Yaml)).map(|()| 0),
        Command::Docs(args) => docs::run(&args).map(|()| 0),
        Command::Run(args) => run::run(&args),
        Command::Test(args) => test::run(&args, cli.format.unwrap_or(output::Format::Yaml)).map(|()| 0),
        Command::Check(args) => check::run(&args, cli.format.unwrap_or(output::Format::Yaml)).map(|()| 0),
        Command::Pack(args) => package::pack(&args, cli.format.unwrap_or(output::Format::Yaml)).map(|()| 0),
        Command::Package(args) => package::run(&args, cli.format.unwrap_or(output::Format::Yaml)),
        Command::Workspace(args) => workspace::run(&args, cli.format.unwrap_or(output::Format::Yaml)),
        Command::Init(args) => init::run(&args, cli.format.unwrap_or(output::Format::Yaml)).map(|()| 0),
        Command::Install(args) => install::run(&args, cli.format.unwrap_or(output::Format::Yaml)),
        Command::Uninstall(args) => install::uninstall(&args, cli.format.unwrap_or(output::Format::Yaml)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every command below `command`, with its full name.
    fn all_commands(command: &clap::Command, prefix: &str, out: &mut Vec<(String, clap::Command)>) {
        let name = format!("{prefix} {}", command.get_name()).trim().to_owned();
        for subcommand in command.get_subcommands() {
            all_commands(subcommand, &name, out);
        }
        out.push((name, command.clone()));
    }

    #[test]
    fn help_explains_every_argument_in_plain_text() {
        let mut command = command();
        command.build();
        let mut commands = Vec::new();
        all_commands(&command, "", &mut commands);
        for (name, command) in commands {
            if name != "jess" && !name.ends_with(" help") {
                assert!(command.get_about().is_some(), "{name} has no summary");
            }
            let texts = command.get_about().into_iter().chain(command.get_long_about());
            for text in texts.map(ToString::to_string) {
                assert!(!text.contains('`'), "{name}'s summary has backticks: {text}");
            }
            for arg in command.get_arguments().filter(|arg| !arg.is_hide_set()) {
                let id = arg.get_id();
                let help = arg.get_help().map(ToString::to_string);
                assert!(help.is_some(), "{name}'s {id} has no help");
                let help = help.unwrap();
                assert!(!help.contains('`'), "{name}'s {id} help has backticks: {help}");
            }
        }
    }

    /// The command set is exactly the documented one: a command jess doesn't have is rejected, and
    /// nothing is registered that the CLI reference doesn't list.
    #[test]
    fn the_command_set_is_exactly_the_documented_one() {
        let command = command();
        let mut names = command
            .get_subcommands()
            .map(|subcommand| subcommand.get_name().to_owned())
            .filter(|name| name != "help")
            .collect::<Vec<_>>();
        names.sort();
        assert_eq!(
            names,
            [
                "check",
                "completions",
                "docs",
                "init",
                "install",
                "luau-types",
                "man",
                "pack",
                "package",
                "run",
                "test",
                "uninstall",
                "workspace"
            ]
        );
        assert!(command.find_subcommand("frobnicate").is_none());
        assert!(Cli::try_parse_from(["jess", "frobnicate"]).is_err());
    }
}
