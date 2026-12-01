use super::*;

/// `?` in the help opens the list of every binding.
const BINDINGS: &str = "??";

/// The rows of the binding list that mention `name`.
fn rows_of(app: &crate::app::App, name: &str) -> Vec<String> {
    app.screen()
        .row_texts()
        .into_iter()
        .filter(|row| row.split_whitespace().any(|word| word == name))
        .collect()
}

#[test]
fn the_help_offers_the_binding_list() {
    let mut ctx = setup_clone!();
    let mut app = ctx.init_app();
    ctx.resize(&mut app, &[HELP_FITS]);
    ctx.update(&mut app, keys(HELP));
    let buffer = ctx.redact_buffer();
    assert!(
        regex::Regex::new(r"\? +Key bindings")
            .unwrap()
            .is_match(&buffer),
        "{buffer}"
    );
}

#[test]
fn the_binding_list() {
    let mut ctx = setup_clone!();
    let mut app = ctx.init_app();
    ctx.resize(&mut app, &[HELP_FITS]);
    ctx.update(&mut app, keys(BINDINGS));
    insta::assert_snapshot!(ctx.redact_buffer());
}

/// The help's key closes it, as it does a menu.
#[test]
fn h_closes_the_help() {
    let mut ctx = setup_clone!();
    let mut app = ctx.init_app();
    ctx.resize(&mut app, &[HELP_FITS]);
    ctx.update(&mut app, keys("hh"));
    assert!(app.state.pending_menu.is_none());
}

/// A row gives the binding's keys, its name as it is set in git config, and
/// what it does.
#[test]
fn a_row_is_keys_name_and_description() {
    let mut ctx = setup_clone!();
    let mut app = ctx.init_app();
    ctx.update(&mut app, keys(BINDINGS));
    let rows = rows_of(&app, "move-down");
    assert!(
        rows.iter().any(|row| regex::Regex::new(
            r"^ *ctrl\+j ctrl\+down +move-down +Down, stopping only at file headers, hunk headers and commits$"
        )
        .unwrap()
        .is_match(row)),
        "{rows:#?}"
    );
}

/// An operation with no key is listed, so that it can be found to bind.
#[test]
fn an_unbound_operation_is_listed() {
    let mut ctx = setup_clone!();
    let mut app = ctx.init_app();
    ctx.update(&mut app, keys(BINDINGS));
    assert_eq!(rows_of(&app, "search-backward").len(), 1);
}

/// A binding the user set gives the keys it replaced.
#[test]
fn a_binding_set_in_git_config_gives_its_default() {
    let mut ctx = setup_clone!();
    ctx.config().bindings =
        crate::config::configured("", "[delta]\n\tbind = root.move-down ctrl+pagedown\n").bindings;
    let mut app = ctx.init_app();
    ctx.update(&mut app, keys(BINDINGS));
    let rows = rows_of(&app, "move-down");
    assert!(
        rows.iter()
            .any(|row| row.ends_with("(default ctrl+j ctrl+down)")
                && row.trim_start().starts_with("ctrl+pagedown ")),
        "{rows:#?}"
    );
}

#[test]
fn a_binding_set_in_the_config_file_gives_its_default() {
    let mut ctx = setup_clone!();
    ctx.config().bindings =
        crate::config::configured("[bindings]\nroot.move_down = [\"ctrl+pagedown\"]\n", "")
            .bindings;
    let mut app = ctx.init_app();
    ctx.update(&mut app, keys(BINDINGS));
    let rows = rows_of(&app, "move-down");
    assert!(
        rows.iter()
            .any(|row| row.ends_with("(default ctrl+j ctrl+down)")),
        "{rows:#?}"
    );
}

/// As in the root menu, so in the others.
#[test]
fn a_merge_menu_binding_set_in_git_config_gives_its_default() {
    let mut ctx = setup_clone!();
    ctx.config().bindings =
        crate::config::configured("", "[delta]\n\tbind = merge-menu.merge x\n").bindings;
    let mut app = ctx.init_app();
    ctx.update(&mut app, keys(BINDINGS));
    let rows = rows_of(&app, "merge");
    assert!(
        rows.iter().any(|row| row.ends_with("(default m)")),
        "{rows:#?}"
    );
}

/// A default binding gives no default.
#[test]
fn a_default_binding_gives_no_default() {
    let mut ctx = setup_clone!();
    let mut app = ctx.init_app();
    ctx.update(&mut app, keys(BINDINGS));
    let rows = app.screen().row_texts();
    assert!(
        !rows.iter().any(|row| row.contains("(default ")),
        "{rows:#?}"
    );
}

/// The list is searched as any view is.
#[test]
fn the_binding_list_is_searched() {
    let mut ctx = setup_clone!();
    let mut app = ctx.init_app();
    ctx.update(&mut app, keys(BINDINGS));
    ctx.update(&mut app, keys("/search-backward<enter>"));
    let selected = app.screen().get_selected_item();
    let text: String = selected
        .rendered
        .as_ref()
        .unwrap()
        .iter()
        .map(|(text, _)| text.as_str())
        .collect();
    assert!(text.contains("search-backward"), "{text}");
}

/// A user-configured binding on a key that has a default binding overrides the default instead of
/// leaving both bound and breaking the key.
#[test]
fn user_binding_overrides_conflicting_default_binding() {
    use crate::menu::Menu;
    use crate::ops::Op;
    use crossterm::event::{KeyCode, KeyModifiers};

    let config = crate::config::configured("", "[delta]\n\tbind = root.search-backward -\n");
    let minus = [(KeyModifiers::NONE, KeyCode::Char('-'))];
    let matched: Vec<Op> = config
        .bindings
        .match_bindings(&Menu::Root, &minus)
        .map(|b| b.op.clone())
        .collect();
    assert_eq!(matched, vec![Op::SearchBackward]);

    // The displaced default op no longer claims `-` in the binding list.
    let mut ctx = setup_clone!();
    ctx.config().bindings = config.bindings;
    let mut app = ctx.init_app();
    ctx.update(&mut app, keys(BINDINGS));
    let rows = rows_of(&app, "narrower-diff-context");
    assert_eq!(rows.len(), 1, "{rows:#?}");
    assert!(
        !rows[0].trim_start().starts_with("- "),
        "displaced default should not still show `-`: {rows:#?}"
    );
}

/// Binding two different actions to the same key in user config records a binding error without
/// preventing startup.
#[test]
fn conflicting_user_bindings_are_an_error() {
    let config = crate::config::configured_with(
        "",
        "[delta]\n\tbind = root.stage -\n\tbind = root.unstage -\n",
        None,
    )
    .expect("conflicting user bindings should not prevent startup");
    let message = config.binding_errors.join("\n");
    assert!(
        message.contains("stage") && message.contains("unstage"),
        "{message}"
    );
}

/// `root.toggle-stage` bound to `-` stages an unstaged file and unstages a staged one.
#[test]
fn toggle_stage_stages_unstaged_and_unstages_staged() {
    let mut ctx = setup_clone!();
    ctx.config().bindings =
        crate::config::configured("", "[delta]\n\tbind = root.toggle-stage -\n").bindings;
    commit(&ctx.dir, "file.txt", "before\n");
    fs::write(ctx.dir.join("file.txt"), "after\n").unwrap();

    let mut app = ctx.init_app();
    // Move to the unstaged file and press `-` to stage it.
    ctx.update(&mut app, keys("/file.txt<enter>-"));
    let staged = run(&ctx.dir, &["git", "diff", "--cached", "--name-only"]);
    assert_eq!(staged.trim(), "file.txt");

    // Press `-` on the now-staged file to unstage it again.
    ctx.update(&mut app, keys("gg/file.txt<enter>-"));
    let staged = run(&ctx.dir, &["git", "diff", "--cached", "--name-only"]);
    assert_eq!(staged.trim(), "");
}

/// A user-configured feature-key steals a conflicting default top-level binding without error.
#[test]
fn feature_key_steals_conflicting_default_binding() {
    let config = crate::config::configured_with(
        "",
        "[delta]\n\texperimental = true\n\tfeature-key = comments-compact W\n",
        None,
    )
    .expect("feature-key on a default top-level key should succeed");
    assert_eq!(
        config
            .general
            .diff_renderer
            .feature_keys
            .get("comments-compact"),
        Some(&'W')
    );
    assert!(
        !config.bindings.binds_at_top_level('W'),
        "default top-level W binding should be displaced by feature-key"
    );
}

/// Conflicting or invalid key bindings do not prevent delta tui from starting; the error is shown
/// inside the TUI instead.
#[test]
fn bad_bindings_do_not_prevent_startup_and_show_error_in_tui() {
    let config = crate::config::configured_with(
        "",
        "[delta]\n\tbind = root.stage -\n\tbind = root.unstage -\n",
        None,
    )
    .expect("conflicting user bindings should not prevent startup");
    let mut ctx = setup_clone!();
    *ctx.config() = config;
    let mut app = ctx.init_app();
    ctx.update(&mut app, vec![]);
    let screen = ctx.redact_buffer();
    assert!(
        screen.contains("stage") && screen.contains("unstage"),
        "expected binding conflict error on screen:\n{screen}"
    );
}
