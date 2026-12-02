//! `delta tui --show-config`: every setting the TUI takes from git config's `[delta]` section,
//! what it does, and its value in the repository it is run in.
//!
//! The settings are those [`config_git`] reads, named as it names them, and the delta options
//! gitu draws comments with ([`crate::screen::threads::OPTIONS`]). What a setting does is the
//! comment over it in gitu's defaults, which the defaults keep for each one.

use crate::{
    Res,
    config::{Config, DEFAULT_CONFIG},
    config_git::{self, Kind, parse_delta_style},
    config_migrate::quoted,
    error::Error,
    screen::threads::{OPTION_NAMES, OPTIONS, comment_style_default},
    term::styled,
};
use figment::{
    Figment,
    providers::{Format, Serialized, Toml},
    value::{Dict, Value},
};
use std::{collections::HashMap, path::Path, sync::LazyLock};

/// A setting, as `--show-config` shows it.
#[derive(Debug, PartialEq)]
pub(crate) struct Shown {
    /// Its name in git config's `[delta]` section.
    pub name: String,
    /// What it does.
    pub description: String,
    /// Its value, as git config gives it: an item for each of a list's items, and none for a
    /// setting with no value.
    pub values: Vec<String>,
    /// Its default, as `values` gives its value.
    pub default: Vec<String>,
    /// Whether the user set it, in git config or in gitu's config file.
    pub set: bool,
    /// Whether its value is a style, and which kind.
    pub style: Option<StyleKind>,
}

/// The kinds of style a setting can be, as delta reads them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum StyleKind {
    Style,
    /// A style that can also ask for one of delta's decorations, such as a box.
    Decoration,
}

/// What `bind` does, which has no comment of its own in gitu's defaults.
const BIND: &str = "A key for an action, as menu.action key, one key an entry. An action's keys
replace its default keys. ? lists every action.";

/// Every setting the TUI takes from git config, with its value in the repository at `dir` with
/// `config`, in alphabetical order.
pub(crate) fn settings(config: &Config, dir: &Path) -> Res<Vec<Shown>> {
    let parsed = parsed_defaults()?;
    let defaults = Figment::from(Serialized::defaults(&parsed));
    let renderer = &config.general.diff_renderer;
    let git = Figment::from(Serialized::defaults(config_git::read(
        &renderer.options,
        dir,
        None,
        &defaults,
    )?));
    let values = defaults
        .clone()
        .merge(config.file.clone())
        .merge(git.clone());
    let experimental = config.general.experimental;

    let mut shown = vec![];
    for documented in documented(&parsed, experimental)? {
        let Documented {
            setting,
            description,
            default,
        } = documented;
        let path = setting.path.join(".");
        let mut values = strings(values.find_value(&path).ok(), setting.kind, &setting.name)?;
        if !experimental {
            values.retain(|binding| setting.kind != Kind::Bindings || !theirs(binding));
        }
        shown.push(Shown {
            values,
            default,
            set: git.contains(&path) || config.file.contains(&path),
            style: (setting.kind == Kind::Style).then_some(StyleKind::Style),
            name: setting.name,
            description,
        });
    }

    // The comment-* options are experimental features'.
    if !experimental {
        return Ok(shown);
    }
    let options = renderer.options.get(dir, None, &OPTION_NAMES);
    for (option, value) in OPTIONS.iter().zip(options) {
        let default = match option.name {
            "comment-style" => Some(comment_style_default(renderer.color_mode)),
            _ => option.default,
        }
        .filter(|default| !default.is_empty())
        .map(str::to_owned);
        let style = if option.name.ends_with("-decoration-style") {
            Some(StyleKind::Decoration)
        } else if option.name.ends_with("-style") {
            Some(StyleKind::Style)
        } else {
            None
        };
        shown.push(Shown {
            style,
            name: option.name.to_owned(),
            description: option.description.to_owned(),
            set: value.is_some(),
            values: value.or(default.clone()).into_iter().collect(),
            default: default.into_iter().collect(),
        });
    }
    shown.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(shown)
}

/// A setting the TUI takes from git config, as gitu's defaults have it.
struct Documented {
    setting: config_git::Setting,
    /// What it does.
    description: String,
    /// Its default, as git config gives it.
    default: Vec<String>,
}

/// gitu's defaults, parsed. A figment parses its TOML again for each value found in it, so this
/// is parsed once and the figments are made from it.
fn parsed_defaults() -> Res<Value> {
    Figment::from(Toml::string(DEFAULT_CONFIG))
        .extract()
        .map_err(|error| Error::Config(Box::new(error)))
}

/// Every setting the TUI takes from git config, with what it does and its default in
/// `defaults`, in alphabetical order. Experimental features' settings and key bindings are left
/// out unless `experimental`.
fn documented(defaults: &Value, experimental: bool) -> Res<Vec<Documented>> {
    let descriptions = descriptions(DEFAULT_CONFIG);
    let mut documented = vec![];
    for setting in config_git::settings(&Figment::from(Serialized::defaults(defaults))) {
        if !experimental && crate::config::EXPERIMENTAL_SETTINGS.contains(&setting.name.as_str()) {
            continue;
        }
        let path = setting.path.join(".");
        let mut default = strings(
            defaults.find_ref(&path).cloned(),
            setting.kind,
            &setting.name,
        )?;
        if !experimental {
            default.retain(|binding| setting.kind != Kind::Bindings || !theirs(binding));
        }
        documented.push(Documented {
            description: description(&setting, &descriptions),
            default,
            setting,
        });
    }
    documented.sort_by(|a, b| a.setting.name.cmp(&b.setting.name));
    Ok(documented)
}

/// Whether `binding`, as `bind` takes one, is an experimental feature's.
fn theirs(binding: &str) -> bool {
    let (path, _) = binding.split_once(' ').unwrap_or((binding, ""));
    let (menu, op) = path.split_once('.').unwrap_or((path, ""));
    crate::config::is_experimental(menu, op)
}

/// What `setting` does, from `descriptions`.
fn description(setting: &config_git::Setting, descriptions: &HashMap<String, String>) -> String {
    if setting.kind == Kind::Bindings {
        BIND.to_owned()
    } else {
        descriptions
            .get(&setting.path.join("."))
            .cloned()
            .unwrap_or_default()
    }
}

/// Every setting the TUI takes from git config, with what it does and its default, as `-h` and
/// `--help` list them. Help is printed before any config is read, so it lists the settings as
/// they are with experimental features off, and shows defaults rather than values.
fn help_settings() -> &'static [Documented] {
    static SETTINGS: LazyLock<Vec<Documented>> = LazyLock::new(|| {
        let mut documented = parsed_defaults()
            .and_then(|defaults| documented(&defaults, false))
            .expect("gitu's defaults are valid");
        // The default key bindings are too many to list; ? lists them.
        for setting in &mut documented {
            if setting.setting.kind == Kind::Bindings {
                setting.default.clear();
            }
        }
        documented
    });
    &SETTINGS
}

/// The width clap wraps help to.
const HELP_WIDTH: usize = 100;

/// The heading over the settings in `-h` and `--help`, styled as clap styles its headings.
fn help_heading() -> String {
    let header = clap::builder::Styles::default().get_header().to_owned();
    format!(
        "{header}Settings in git config's [delta] section (`--show-config` shows their values):{header:#}"
    )
}

/// The settings, as `-h` lists them after the options: one line each, with the first sentence of
/// what each does, wrapped to clap's width under the others.
pub(crate) fn short_help() -> String {
    let settings = help_settings();
    let width = settings
        .iter()
        .map(|documented| documented.setting.name.len())
        .max()
        .unwrap_or(0);
    let mut out = help_heading();
    for Documented {
        setting,
        description,
        ..
    } in settings
    {
        let name = &setting.name;
        out.push_str(&format!("\n  {name:width$}  "));
        let indent = width + 4;
        let mut column = indent;
        for (i, word) in first_sentence(description).split_whitespace().enumerate() {
            if i > 0 && column + 1 + word.len() > HELP_WIDTH {
                out.push_str(&format!("\n{:indent$}", ""));
                column = indent;
            } else if i > 0 {
                out.push(' ');
                column += 1;
            }
            out.push_str(word);
            column += word.len();
        }
    }
    out
}

/// The settings, as `--help` lists them after the options: each with all it does and its
/// default, laid out as clap lays out an option's long help.
pub(crate) fn long_help() -> String {
    let mut out = help_heading();
    for Documented {
        setting,
        description,
        default,
    } in help_settings()
    {
        let name = &setting.name;
        out.push_str(&format!("\n  {name}\n"));
        for line in description.lines() {
            out.push_str(format!("          {line}").trim_end());
            out.push('\n');
        }
        if !default.is_empty() {
            out.push_str(&format!("\n          [default: {}]\n", default.join(", ")));
        }
    }
    out
}

/// The first sentence of `text`: up to the first full stop that ends a line or is followed by a
/// space, but for that of "e.g." or "i.e.", or all of it if it has none.
fn first_sentence(text: &str) -> &str {
    text.match_indices('.')
        .map(|(i, _)| i + 1)
        .find(|&end| {
            text[end..].chars().next().is_none_or(char::is_whitespace)
                && !text[..end].ends_with("e.g.")
                && !text[..end].ends_with("i.e.")
        })
        .map_or(text, |end| &text[..end])
}

/// What each setting in gitu's `defaults` does, by its path in gitu's config: the comment over
/// it. A comment says what the run of settings under it does, up to a blank line or the next
/// comment. A setting with no default, which is only an example in a comment, takes the comment
/// it is in.
fn descriptions(defaults: &str) -> HashMap<String, String> {
    let mut descriptions = HashMap::new();
    let mut section = String::new();
    let mut comment: Vec<&str> = vec![];
    let mut run: Option<String> = None;
    for line in defaults.lines() {
        let line = line.trim_end();
        if line.is_empty() {
            comment.clear();
            run = None;
        } else if let Some(text) = line.strip_prefix('#') {
            run = None;
            let text = text.strip_prefix(' ').unwrap_or(text);
            comment.push(text);
            for unset in config_git::UNSET_BY_DEFAULT {
                let (unset_section, key) = unset.split_once('.').unwrap_or_default();
                if unset_section == section && setting_of(text.trim()) == Some(key) {
                    descriptions.insert(unset.to_owned(), comment.join("\n"));
                }
            }
        } else if let Some(name) = line
            .strip_prefix('[')
            .and_then(|line| line.strip_suffix(']'))
        {
            section = name.to_owned();
            comment.clear();
            run = None;
        } else if let Some(key) = setting_of(line) {
            if !comment.is_empty() {
                run = Some(comment.join("\n"));
                comment.clear();
            }
            if let Some(description) = &run {
                descriptions.insert(format!("{section}.{key}"), description.clone());
            }
        }
    }
    descriptions
}

/// The setting `line` sets, as `key = value` or `a.b = value`.
fn setting_of(line: &str) -> Option<&str> {
    let (key, _) = line.split_once('=')?;
    let key = key.trim();
    key.chars()
        .all(|c| c.is_ascii_alphanumeric() || "_.-".contains(c))
        .then_some(key)
        .filter(|key| !key.is_empty())
}

/// `value` as git config gives the setting `name` of `kind`: an item for each of a list's items.
fn strings(value: Option<Value>, kind: Kind, name: &str) -> Res<Vec<String>> {
    let Some(value) = value else {
        return Ok(vec![]);
    };
    let unexpected = || {
        Error::Config(Box::new(figment::Error::from(format!(
            "{name}: gitu's config has {value:?}, which is not a {kind:?}"
        ))))
    };
    Ok(match (kind, &value) {
        (Kind::Bool | Kind::Int | Kind::Str, _) => scalar(&value).into_iter().collect(),
        (Kind::List, Value::Array(_, items)) => items.iter().filter_map(scalar).collect(),
        (Kind::Style, Value::Dict(_, style)) => vec![style_string(style, name)?],
        (Kind::Table, Value::Dict(_, table)) => table
            .iter()
            .filter_map(|(entry, value)| Some(format!("{entry} {}", scalar(value)?)))
            .collect(),
        (Kind::Bindings, Value::Dict(_, menus)) => bindings(menus),
        _ => return Err(unexpected()),
    })
}

/// A string, number or boolean as git config gives it, or `None` for no value.
fn scalar(value: &Value) -> Option<String> {
    match value {
        Value::String(_, value) => Some(value.clone()),
        Value::Char(_, value) => Some(value.to_string()),
        Value::Bool(_, value) => Some(value.to_string()),
        Value::Num(_, number) => number
            .to_i128()
            .map(|number| number.to_string())
            .or_else(|| number.to_f64().map(|number| number.to_string())),
        _ => None,
    }
}

/// A style in gitu's config, `{ fg, bg, mods }`, as delta writes one: its attributes, then its
/// foreground and background colors, with `normal` for no foreground before a background.
fn style_string(style: &Dict, name: &str) -> Res<String> {
    let mut words: Vec<String> = vec![];
    if let Some(Value::String(_, mods)) = style.get("mods") {
        for modifier in mods.split('|').map(str::trim).filter(|m| !m.is_empty()) {
            let word = match modifier {
                "BOLD" => "bold",
                "DIM" => "dim",
                "ITALIC" => "italic",
                "UNDERLINED" => "ul",
                "SLOW_BLINK" => "blink",
                "REVERSED" => "reverse",
                "HIDDEN" => "hidden",
                "CROSSED_OUT" => "strike",
                _ => {
                    return Err(Error::Config(Box::new(figment::Error::from(format!(
                        "{name}: delta's styles have no word for {modifier}"
                    )))));
                }
            };
            words.push(word.to_owned());
        }
    }
    // A color as one word, as delta reads one: `light red` is `lightred`.
    let color = |key: &str| match style.get(key) {
        Some(Value::String(_, color)) => Some(color.replace(' ', "")),
        _ => None,
    };
    match (color("fg"), color("bg")) {
        (fg, Some(bg)) => {
            words.push(fg.unwrap_or_else(|| "normal".to_owned()));
            words.push(bg);
        }
        (Some(fg), None) => words.push(fg),
        (None, None) => {}
    }
    Ok(if words.is_empty() {
        "normal".to_owned()
    } else {
        words.join(" ")
    })
}

/// Key bindings in gitu's config, by menu and action, as `bind` takes them: `menu.action key`,
/// with dashes for underscores but in a menu argument, such as `--all`.
fn bindings(menus: &Dict) -> Vec<String> {
    let mut bindings = vec![];
    for (menu, actions) in menus {
        let Value::Dict(_, actions) = actions else {
            continue;
        };
        for (action, keys) in actions {
            let Value::Array(_, keys) = keys else {
                continue;
            };
            let action = if action.starts_with('-') {
                action.clone()
            } else {
                action.replace('_', "-")
            };
            for key in keys.iter().filter_map(scalar) {
                bindings.push(format!("{}.{action} {key}", menu.replace('_', "-")));
            }
        }
    }
    bindings
}

/// `settings` as git config's `[delta]` section: each setting under a comment saying what it
/// does, a list as an entry for each item, a setting with no value commented out, and the
/// default of one the user set to something else after it. With `paint`, a style is drawn in
/// itself, as `delta --show-config` draws one. A value that is not a style says why.
pub(crate) fn text(settings: &[Shown], paint: bool) -> String {
    let mut out = String::from("# delta tui settings\n\n[delta]\n");
    for setting in settings {
        out.push('\n');
        for line in setting.description.lines() {
            out.push_str(format!("# {line}").trim_end());
            out.push('\n');
        }
        if setting.values.is_empty() {
            out.push_str(&format!("# {} =\n", setting.name));
        }
        for value in &setting.values {
            let mut shown = quoted(value);
            let mut not_a_style = None;
            if let Some(kind) = setting.style {
                match parse_delta_style(value, kind == StyleKind::Decoration) {
                    Ok(parsed) if paint => shown = styled(&shown, &parsed.style),
                    Ok(_) => {}
                    Err(error) => not_a_style = Some(error),
                }
            }
            out.push_str(&format!("{} = {shown}\n", setting.name));
            if let Some(error) = not_a_style {
                out.push_str(&format!("# This is not a style: {error}\n"));
            }
        }
        if setting.set && setting.values != setting.default {
            let default = match setting.default.as_slice() {
                [] => "none".to_owned(),
                default => default.join(", "),
            };
            out.push_str(&format!("# default: {default}\n"));
        }
    }
    out
}

/// `settings` as JSON: for each, its name, what it does, its value and its default, each as a
/// list of git config values, and whether the user set it.
pub(crate) fn json(settings: &[Shown]) -> serde_json::Value {
    settings
        .iter()
        .map(|setting| {
            serde_json::json!({
                "name": setting.name,
                "description": setting.description,
                "values": setting.values,
                "default": setting.default,
                "set": setting.set,
            })
        })
        .collect()
}
