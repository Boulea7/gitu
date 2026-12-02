//! `delta tui --show-config` lists every setting the TUI takes from git config, with what it
//! does and its value.

use super::*;
use crate::{
    cli::{Args, ConfigFormat},
    config_git,
    screen::threads::OPTION_NAMES,
    show_config::{self, Shown},
};
use clap::{CommandFactory, Parser};

#[test]
fn show_config_is_a_flag_with_an_optional_format() {
    let format = |args: &[&str]| Args::parse_from(args).show_config;
    assert_eq!(format(&["gitu", "--show-config"]), Some(ConfigFormat::Text));
    assert_eq!(
        format(&["gitu", "--show-config=json"]),
        Some(ConfigFormat::Json)
    );
    assert_eq!(format(&["gitu"]), None);
}

/// The settings in `ctx`'s repository, with `options` set in git config.
fn shown(ctx: &mut TestContext, options: &'static [(&'static str, &'static str)]) -> Vec<Shown> {
    super::pr::with_options(ctx, options);
    let dir = ctx.dir.clone();
    show_config::settings(ctx.config(), &dir).unwrap()
}

fn find<'a>(shown: &'a [Shown], name: &str) -> &'a Shown {
    shown
        .iter()
        .find(|setting| setting.name == name)
        .unwrap_or_else(|| panic!("{name} is not shown"))
}

/// Every setting the TUI reads from git config is listed, each with what it does.
#[test]
fn every_setting_is_listed_with_what_it_does() {
    let mut ctx = setup_clone!();
    let shown = shown(&mut ctx, &[]);
    for name in config_git::names()
        .iter()
        .map(String::as_str)
        .chain(OPTION_NAMES)
    {
        let setting = find(&shown, name);
        assert!(
            !setting.description.trim().is_empty(),
            "{name} does not say what it does"
        );
    }
}

/// A setting set in git config is shown with its value, as set; one not set is shown with its
/// default. A style is written as delta writes one, and a key binding as `bind` takes one.
#[test]
fn a_setting_is_shown_with_its_value() {
    let mut ctx = setup_clone!();
    let shown = shown(
        &mut ctx,
        &[
            ("section-header-style", "bold red"),
            ("comment-style", "blue"),
        ],
    );

    let header = find(&shown, "section-header-style");
    assert_eq!(header.values, ["bold red"]);
    assert!(header.set);
    let info = find(&shown, "info-msg-style");
    assert_eq!(info.values, ["bold green"]);
    assert_eq!(info.default, ["bold green"]);
    assert!(!info.set);
    let comment = find(&shown, "comment-style");
    assert_eq!(comment.values, ["blue"]);
    assert!(comment.set);
    assert!(
        find(&shown, "bind")
            .values
            .contains(&"root.quit q".to_owned()),
        "{:?}",
        find(&shown, "bind").values
    );
}

/// The text is git config: each setting under a comment saying what it does, and a setting with
/// no value commented out.
#[test]
fn the_text_is_git_config_saying_what_each_setting_does() {
    let mut ctx = setup_clone!();
    let shown = shown(&mut ctx, &[("section-header-style", "bold red")]);

    let text = show_config::text(&shown, false);

    let lines: Vec<&str> = text.lines().collect();
    let at = lines
        .iter()
        .position(|line| *line == "section-header-style = bold red")
        .unwrap_or_else(|| panic!("{text}"));
    assert!(lines[at - 1].starts_with("# "), "{text}");
    assert!(lines.contains(&"# alt-editor ="), "{text}");
}

/// Painted, as for a terminal, a style is drawn in itself, a decoration style too, and nothing
/// else is; unpainted, as for a file, nothing is.
#[test]
fn the_text_paints_each_style_in_itself() {
    let mut ctx = setup_clone!();
    let shown = shown(
        &mut ctx,
        &[
            ("section-header-style", "bold red"),
            ("comment-decoration-style", "blue box"),
        ],
    );

    let painted = show_config::text(&shown, true);

    let line = |name: &str| {
        painted
            .lines()
            .find(|line| line.starts_with(&format!("{name} = ")))
            .unwrap_or_else(|| panic!("no {name}:\n{painted}"))
            .to_owned()
    };
    for (name, value) in [
        ("section-header-style", "bold red"),
        ("comment-decoration-style", "blue box"),
    ] {
        let line = line(name);
        let value_at = line.find(value).unwrap_or_else(|| panic!("{line:?}"));
        assert!(line[..value_at].contains("\x1b["), "{line:?}");
        assert!(line[value_at..].contains("\x1b["), "{line:?}");
    }
    assert!(!line("stash-list-limit").contains('\x1b'));
    assert!(!show_config::text(&shown, false).contains('\x1b'));
}

#[test]
fn the_json_has_each_settings_name_value_default_and_description() {
    let mut ctx = setup_clone!();
    let shown = shown(&mut ctx, &[("section-header-style", "bold red")]);

    let json = show_config::json(&shown);

    let header = json
        .as_array()
        .unwrap()
        .iter()
        .find(|setting| setting["name"] == "section-header-style")
        .unwrap_or_else(|| panic!("{json}"));
    assert_eq!(header["values"], serde_json::json!(["bold red"]));
    assert_eq!(header["set"], true);
    assert!(header["default"].is_array(), "{header}");
    assert!(
        header["description"]
            .as_str()
            .is_some_and(|d| !d.is_empty())
    );
}

/// What `delta tui` prints for `flag`, `-h` or `--help`.
fn help(flag: &str) -> String {
    crate::cli::try_parse_with(Args::command(), ["gitu", flag])
        .unwrap_err()
        .to_string()
}

/// `text` with each run of whitespace as one space.
fn words(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `-h` lists every setting `--show-config` lists, one line each: its name, then the start of
/// what it does.
#[test]
fn short_help_lists_every_setting_on_a_line() {
    let mut ctx = setup_clone!();
    *ctx.config() = crate::config::init_test_config_with(false).unwrap();
    let shown = shown(&mut ctx, &[]);
    let help = help("-h");
    for setting in &shown {
        let lines: Vec<&str> = help
            .lines()
            .filter(|line| line.split_whitespace().next() == Some(setting.name.as_str()))
            .collect();
        let [line] = lines[..] else {
            panic!("{} is not on one line: {help}", setting.name);
        };
        let summary = words(
            line.trim_start()
                .strip_prefix(setting.name.as_str())
                .unwrap(),
        );
        assert!(!summary.is_empty(), "{line}");
        assert!(
            words(&setting.description).starts_with(&summary),
            "{line}\n{}",
            setting.description
        );
    }
}

/// `--help` lists every setting `--show-config` lists, with all it says the setting does, and its
/// default, but for the default key bindings, which ? lists.
#[test]
fn long_help_lists_every_setting_with_what_it_does_and_its_default() {
    let mut ctx = setup_clone!();
    *ctx.config() = crate::config::init_test_config_with(false).unwrap();
    let shown = shown(&mut ctx, &[]);
    let help = words(&help("--help"));
    for setting in &shown {
        assert!(
            help.contains(&words(&setting.description)),
            "{}: {help}",
            setting.name
        );
        if setting.name != "bind" && !setting.default.is_empty() {
            let default = format!("[default: {}]", setting.default.join(", "));
            assert!(
                help.contains(&words(&default)),
                "{}: {default}",
                setting.name
            );
        }
    }
    assert!(!help.contains("root.quit q"), "{help}");
}

/// `--show-config` lists the settings in alphabetical order, experimental features' with the
/// others.
#[test]
fn show_config_lists_the_settings_alphabetically() {
    for experimental in [false, true] {
        let mut ctx = setup_clone!();
        *ctx.config() = crate::config::init_test_config_with(experimental).unwrap();
        let names: Vec<String> = shown(&mut ctx, &[]).into_iter().map(|s| s.name).collect();
        let mut sorted = names.clone();
        sorted.sort();
        assert_eq!(names, sorted, "experimental = {experimental}");
    }
}

/// `-h` and `--help` list the settings in alphabetical order.
#[test]
fn help_lists_the_settings_alphabetically() {
    let mut ctx = setup_clone!();
    *ctx.config() = crate::config::init_test_config_with(false).unwrap();
    let all: Vec<String> = shown(&mut ctx, &[]).into_iter().map(|s| s.name).collect();
    for flag in ["-h", "--help"] {
        let help = help(flag);
        let names: Vec<&str> = help
            .lines()
            .filter_map(|line| line.strip_prefix("  "))
            .filter(|line| !line.starts_with(' '))
            .filter_map(|line| line.split_whitespace().next())
            .filter(|name| all.iter().any(|setting| setting == name))
            .collect();
        let mut sorted = names.clone();
        sorted.sort();
        assert_eq!(names.len(), all.len(), "{flag}: {names:?}");
        assert_eq!(names, sorted, "{flag}");
    }
}

/// `Args::command()` has no list of settings: making it takes milliseconds, and `Args::command()`
/// is built on every start, so the list is added only when help is printed (see
/// [`crate::cli::try_parse_with`]).
#[test]
fn the_list_of_settings_is_not_made_on_every_start() {
    let command = Args::command();
    assert!(command.get_after_help().is_none());
    assert!(command.get_after_long_help().is_none());
}
