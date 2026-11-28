use super::*;
use std::path::Path;

/// A change difftastic sees as the code's structure changing around expressions that stay the
/// same: a boolean expression rewritten as a `match`.
const OLD: &str = include_str!("fixtures/difftastic/match/old.rs");
const NEW: &str = include_str!("fixtures/difftastic/match/new.rs");

/// difftastic as the tests run it: whatever it is asked, it prints the output real difftastic
/// printed for the fixture `name`.
fn recorded_difftastic(name: &str) -> Vec<String> {
    let json = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("src/tests/fixtures/difftastic")
        .join(name)
        .join("difft.json");
    ["sh", "-c", &format!("cat '{}'", json.display()), "difft"]
        .map(String::from)
        .to_vec()
}

#[test]
fn unstaged_change_as_difftastic_sees_it() {
    let mut ctx = setup_clone!();
    commit(&ctx.dir, "src.rs", OLD);
    fs::write(ctx.dir.join("src.rs"), NEW).unwrap();
    ctx.config().general.difftastic.command = recorded_difftastic("match");
    snapshot!(ctx, "*jj<tab>");
}

#[test]
fn unstaged_change_as_git_sees_it_after_toggling_twice() {
    let mut ctx = setup_clone!();
    commit(&ctx.dir, "src.rs", OLD);
    fs::write(ctx.dir.join("src.rs"), NEW).unwrap();
    ctx.config().general.difftastic.command = recorded_difftastic("match");
    snapshot!(ctx, "**jj<tab>");
}

/// A line staged from difftastic's view is staged as git's patch has it: gitu stages from
/// git's patch, which adds the line after the lines it removes.
#[test]
fn stage_a_line_of_difftastics_hunk() {
    let mut ctx = setup_clone!();
    commit(&ctx.dir, "src.rs", OLD);
    fs::write(ctx.dir.join("src.rs"), NEW).unwrap();
    ctx.config().general.difftastic.command = recorded_difftastic("match");
    let mut app = ctx.init_app();
    // The hunk, its two context lines, then its sixth changed line, which difftastic finds new
    // throughout.
    ctx.update(&mut app, keys("*jj<tab>jjjjjjjjjs"));
    insta::assert_snapshot!(ctx.redact_buffer());
    assert_eq!(
        run(&ctx.dir, &["git", "show", ":src.rs"]),
        OLD.replace(
            "                && self.line.starts_with(\"+Subproject commit \")\n",
            "                && self.line.starts_with(\"+Subproject commit \")\n                    || self.line.starts_with(\"+Subproject commit \")\n",
        )
    );
}

#[test]
fn commit_as_difftastic_sees_it() {
    let mut ctx = setup_clone!();
    commit(&ctx.dir, "src.rs", OLD);
    commit(&ctx.dir, "src.rs", NEW);
    ctx.config().general.difftastic.command = recorded_difftastic("match");
    let mut app = ctx.init_app_as_pager_of(&["git", "show", "--format=%s"]);
    ctx.update(&mut app, keys("*"));
    insta::assert_snapshot!(ctx.redact_buffer());
}

/// Without difftastic, turning its view on says why it cannot be, and changes stay as git shows
/// them.
#[test]
fn difftastic_not_found() {
    let mut ctx = setup_clone!();
    commit(&ctx.dir, "src.rs", OLD);
    fs::write(ctx.dir.join("src.rs"), NEW).unwrap();
    ctx.config().general.difftastic.command = vec!["no-such-difftastic".to_owned()];
    snapshot!(ctx, "*");
}

/// The view is the delta feature named difftastic: a user whose config enables the feature sees
/// changes as difftastic sees them from the start.
#[test]
fn enabled_by_the_users_config() {
    let mut ctx = setup_clone!();
    commit(&ctx.dir, "src.rs", OLD);
    fs::write(ctx.dir.join("src.rs"), NEW).unwrap();
    ctx.config().general.difftastic.command = recorded_difftastic("match");
    ctx.config().general.diff_renderer.enabled_features =
        crate::config::EnabledFeatures::new(|_| vec!["difftastic".to_owned()]);
    snapshot!(ctx, "jj<tab>");
}

/// A field whose type is wrapped in `Option` is shown once, as it is now. Showing the old field
/// too, with nothing on it marked as removed, would show a struct with the field twice.
#[test]
fn a_changed_line_with_nothing_removed_is_shown_once() {
    let mut ctx = setup_clone!();
    commit(
        &ctx.dir,
        "fields.rs",
        include_str!("fixtures/difftastic/optional-field/old.rs"),
    );
    fs::write(
        ctx.dir.join("fields.rs"),
        include_str!("fixtures/difftastic/optional-field/new.rs"),
    )
    .unwrap();
    ctx.config().general.difftastic.command = recorded_difftastic("optional-field");
    let mut app = ctx.init_app();
    ctx.update(&mut app, keys("*jj<tab>"));
    let screen = ctx.redact_buffer();
    assert!(screen.contains("pub lhs_name: Option<String>,"), "{screen}");
    assert!(!screen.contains("pub lhs_name: String,"), "{screen}");
}

/// With delta's `side-by-side = N` and a screen narrower than `N`, delta draws a line to a row, so
/// a changed line is shown once, as it is when side-by-side is off.
#[test]
fn a_changed_line_is_shown_once_where_side_by_side_needs_a_wider_screen() {
    let mut ctx = setup_clone!();
    commit(
        &ctx.dir,
        "fields.rs",
        include_str!("fixtures/difftastic/optional-field/old.rs"),
    );
    fs::write(
        ctx.dir.join("fields.rs"),
        include_str!("fixtures/difftastic/optional-field/new.rs"),
    )
    .unwrap();
    ctx.config().general.difftastic.command = recorded_difftastic("optional-field");
    let renderer = &mut ctx.config().general.diff_renderer;
    renderer.enabled_features =
        crate::config::EnabledFeatures::new(|_| vec!["side-by-side".to_owned()]);
    renderer.side_by_side = crate::config::RendererSideBySide::new(|_, _, columns| columns >= 120);
    let mut app = ctx.init_app();
    ctx.update(&mut app, keys("*jj<tab>"));
    let screen = ctx.redact_buffer();
    assert!(screen.contains("pub lhs_name: Option<String>,"), "{screen}");
    assert!(!screen.contains("pub lhs_name: String,"), "{screen}");
}

/// Staging the line shown once stages its change: the old field is removed and the new one
/// added, as git's patch has them.
#[test]
fn stage_a_changed_line_shown_once() {
    let mut ctx = setup_clone!();
    let old = include_str!("fixtures/difftastic/optional-field/old.rs");
    let new = include_str!("fixtures/difftastic/optional-field/new.rs");
    commit(&ctx.dir, "fields.rs", old);
    fs::write(ctx.dir.join("fields.rs"), new).unwrap();
    ctx.config().general.difftastic.command = recorded_difftastic("optional-field");
    let mut app = ctx.init_app();
    // The hunk, its first context line, then the changed field.
    ctx.update(&mut app, keys("*jj<tab>jjjs"));
    assert_eq!(run(&ctx.dir, &["git", "show", ":fields.rs"]), new);
}

/// Old lines joined into one new line are not drawn, and neither is the hunk header that keeps the
/// lines after them numbered as they are.
#[test]
fn lines_joined_into_one_are_drawn_once() {
    let mut ctx = setup_clone!();
    commit(
        &ctx.dir,
        "join.rs",
        include_str!("fixtures/difftastic/join/old.rs"),
    );
    fs::write(
        ctx.dir.join("join.rs"),
        include_str!("fixtures/difftastic/join/new.rs"),
    )
    .unwrap();
    ctx.config().general.difftastic.command = recorded_difftastic("join");
    snapshot!(ctx, "*jj<tab>");
}

/// In difftastic's view a line can stand for a removed and an added line, or have only been
/// rewrapped, which a `+` or `-` marker would misstate, so the markers cannot be turned on there,
/// and the user is told why.
#[test]
fn plus_minus_markers_are_refused_in_difftastics_view() {
    let mut ctx = setup_clone!();
    commit(&ctx.dir, "src.rs", OLD);
    fs::write(ctx.dir.join("src.rs"), NEW).unwrap();
    ctx.config().general.difftastic.command = recorded_difftastic("match");
    ctx.config().general.diff_renderer.feature_keys = [
        ("difftastic".into(), '*'),
        ("plus-minus-markers".into(), '#'),
    ]
    .into();
    let mut app = ctx.init_app();
    ctx.update(&mut app, keys("*#"));
    assert!(
        !app.state.features.iter().any(|f| f == "plus-minus-markers"),
        "{:?}",
        app.state.features
    );
    let screen = ctx.redact_buffer();
    assert!(
        screen.contains("+ and - markers are not shown in difftastic's view"),
        "{screen}"
    );
}

/// A difftastic command that logs each file it is run on to `log` and prints the recorded output
/// for `fixture`.
fn logging_difftastic(fixture: &str, log: &Path) -> Vec<String> {
    let json = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("src/tests/fixtures/difftastic")
        .join(fixture)
        .join("difft.json");
    [
        "sh",
        "-c",
        &format!(
            "basename \"$2\" >> '{}' && cat '{}'",
            log.display(),
            json.display()
        ),
        "difft",
    ]
    .map(String::from)
    .to_vec()
}

/// With streaming on, files whose difftastic runs finish first are shown before a slow later file
/// finishes, rather than blocking the first screen on every file in the diff.
#[test]
fn difftastic_streams_first_files_before_later_files_finish() {
    use std::time::{Duration, Instant};

    let mut ctx = setup_clone!();
    let old = include_str!("fixtures/difftastic/optional-field/old.rs");
    let new = include_str!("fixtures/difftastic/optional-field/new.rs");
    for i in 1..=15 {
        let name = format!("a{i:02}.rs");
        commit(&ctx.dir, &name, old);
        fs::write(ctx.dir.join(&name), new).unwrap();
    }
    commit(&ctx.dir, "z.rs", old);
    fs::write(ctx.dir.join("z.rs"), new).unwrap();
    let json = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("src/tests/fixtures/difftastic/optional-field/difft.json");
    ctx.config().general.difftastic.command = [
        "sh",
        "-c",
        &format!(
            "case \"$2\" in */z.rs) sleep 3 ;; esac; cat '{}'",
            json.display()
        ),
        "difft",
    ]
    .map(String::from)
    .to_vec();
    ctx.config().general.diff_renderer.command = super::pager::annotating_renderer()
        .into_iter()
        .map(|arg| arg.replace("file_header()}", "file_header(); fflush()}"))
        .collect();
    ctx.config().general.diff_renderer.enabled_features =
        crate::config::EnabledFeatures::new(|_| vec!["difftastic".to_owned()]);

    let started = Instant::now();
    let mut app = ctx.init_app_streaming_as_pager_of(&["git", "diff"]);

    assert!(
        started.elapsed() < Duration::from_secs(2),
        "first screen waited for slow z.rs: {:?}",
        started.elapsed()
    );
    let screen = ctx.redact_buffer();
    assert!(screen.contains("a01.rs"), "{screen}");
    assert!(screen.contains("pub lhs_name: Option<String>,"), "{screen}");
    assert!(!screen.contains("pub lhs_name: String,"), "{screen}");

    // Once the slow file finishes, it arrives in the view.
    let wait = Instant::now();
    while app.screen().is_drawing() {
        assert!(wait.elapsed() < Duration::from_secs(10), "never finished");
        std::thread::sleep(Duration::from_millis(50));
        app.update(&mut ctx.term, None).unwrap();
    }
    ctx.update(&mut app, keys("G"));
    let bottom = ctx.redact_buffer();
    assert!(bottom.contains("z.rs"), "{bottom}");
}

/// When files start folded, difftastic does not run on them until a file is unfolded, and then
/// runs only on that file.
#[test]
fn difftastic_does_not_run_on_folded_files_until_unfolded() {
    let mut ctx = setup_clone!();
    let old = include_str!("fixtures/difftastic/optional-field/old.rs");
    let new = include_str!("fixtures/difftastic/optional-field/new.rs");
    commit(&ctx.dir, "a.rs", old);
    commit(&ctx.dir, "b.rs", old);
    fs::write(ctx.dir.join("a.rs"), new).unwrap();
    fs::write(ctx.dir.join("b.rs"), new).unwrap();

    let log = ctx.dir.join(".git/difft.log");
    ctx.config().general.start_folded = true;
    ctx.config().general.difftastic.command = logging_difftastic("optional-field", &log);
    ctx.config().general.diff_renderer.enabled_features =
        crate::config::EnabledFeatures::new(|_| vec!["difftastic".to_owned()]);

    let mut app = ctx.init_app_as_pager_of(&["git", "diff"]);
    let ran_on_open = fs::read_to_string(&log).unwrap_or_default();
    assert!(
        ran_on_open.is_empty(),
        "difft ran on folded files at open:\n{ran_on_open}"
    );

    // Unfolding a.rs runs difft only on a.rs and shows its difftastic view.
    ctx.update(&mut app, keys("<tab>"));
    let ran_after_unfold = fs::read_to_string(&log).unwrap_or_default();
    assert_eq!(ran_after_unfold.lines().collect::<Vec<_>>(), vec!["a.rs"]);
    let screen = ctx.redact_buffer();
    assert!(screen.contains("pub lhs_name: Option<String>,"), "{screen}");
    assert!(!screen.contains("pub lhs_name: String,"), "{screen}");
}

/// On the status screen, files start folded, so difftastic does not run until a file is unfolded.
#[test]
fn status_does_not_run_difftastic_on_folded_files_until_unfolded() {
    let mut ctx = setup_clone!();
    let old = include_str!("fixtures/difftastic/optional-field/old.rs");
    let new = include_str!("fixtures/difftastic/optional-field/new.rs");
    commit(&ctx.dir, "a.rs", old);
    commit(&ctx.dir, "b.rs", old);
    fs::write(ctx.dir.join("a.rs"), new).unwrap();
    fs::write(ctx.dir.join("b.rs"), new).unwrap();

    let log = ctx.dir.join(".git/difft.log");
    ctx.config().general.difftastic.command = logging_difftastic("optional-field", &log);
    ctx.config().general.diff_renderer.enabled_features =
        crate::config::EnabledFeatures::new(|_| vec!["difftastic".to_owned()]);

    let mut app = ctx.init_app();
    let ran_on_open = fs::read_to_string(&log).unwrap_or_default();
    assert!(
        ran_on_open.is_empty(),
        "difft ran on folded status files at open:\n{ran_on_open}"
    );

    ctx.update(&mut app, keys("jj<tab>"));
    let ran_after_unfold = fs::read_to_string(&log).unwrap_or_default();
    assert_eq!(ran_after_unfold.lines().collect::<Vec<_>>(), vec!["a.rs"]);
    let screen = ctx.redact_buffer();
    assert!(screen.contains("pub lhs_name: Option<String>,"), "{screen}");
    assert!(!screen.contains("pub lhs_name: String,"), "{screen}");
}

/// Unfolding all folded files with shift+tab switches to difftastic for every file.
#[test]
fn unfolding_all_files_runs_difftastic_for_all_of_them() {
    let mut ctx = setup_clone!();
    let old = include_str!("fixtures/difftastic/optional-field/old.rs");
    let new = include_str!("fixtures/difftastic/optional-field/new.rs");
    commit(&ctx.dir, "a.rs", old);
    commit(&ctx.dir, "b.rs", old);
    fs::write(ctx.dir.join("a.rs"), new).unwrap();
    fs::write(ctx.dir.join("b.rs"), new).unwrap();

    let log = ctx.dir.join(".git/difft.log");
    ctx.config().general.start_folded = true;
    ctx.config().general.difftastic.command = logging_difftastic("optional-field", &log);
    ctx.config().general.diff_renderer.enabled_features =
        crate::config::EnabledFeatures::new(|_| vec!["difftastic".to_owned()]);

    let mut app = ctx.init_app_as_pager_of(&["git", "diff"]);
    assert!(fs::read_to_string(&log).unwrap_or_default().is_empty());

    ctx.update(&mut app, keys("<backtab>"));
    let mut ran: Vec<String> = fs::read_to_string(&log)
        .unwrap_or_default()
        .lines()
        .map(String::from)
        .collect();
    ran.sort();
    assert_eq!(ran, vec!["a.rs", "b.rs"]);
    let screen = ctx.redact_buffer();
    assert!(screen.contains("pub lhs_name: Option<String>,"), "{screen}");
    assert!(!screen.contains("pub lhs_name: String,"), "{screen}");
}
