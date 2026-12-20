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
