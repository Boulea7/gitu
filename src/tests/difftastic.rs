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

/// A difftastic command that sleeps `delay_secs` (if non-empty), logs each file it is run on to
/// `log`, and prints the recorded output for `fixture`.
fn slow_logging_difftastic(fixture: &str, log: &Path, delay_secs: &str) -> Vec<String> {
    let json = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("src/tests/fixtures/difftastic")
        .join(fixture)
        .join("difft.json");
    let sleep = if delay_secs.is_empty() {
        String::new()
    } else {
        format!("sleep {delay_secs} && ")
    };
    [
        "sh",
        "-c",
        &format!(
            "{sleep}basename \"$2\" >> '{}' && cat '{}'",
            log.display(),
            json.display()
        ),
        "difft",
    ]
    .map(String::from)
    .to_vec()
}

fn logging_difftastic(fixture: &str, log: &Path) -> Vec<String> {
    slow_logging_difftastic(fixture, log, "")
}

fn wait_for_log_entries(log: &Path, expected: &[&str], timeout: std::time::Duration) {
    let started = std::time::Instant::now();
    loop {
        let mut got: Vec<String> = fs::read_to_string(log)
            .unwrap_or_default()
            .lines()
            .map(String::from)
            .collect();
        got.sort();
        if got == expected {
            return;
        }
        assert!(
            started.elapsed() < timeout,
            "timed out waiting for difftastic log entries {expected:?}, got {got:?}"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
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

/// When files start folded in `git diff`, opening does not block on difftastic, difftastic runs
/// in the background for the folded files, and unfolding once finished is instantaneous.
#[test]
fn folded_diff_prefetches_difftastic_in_background_without_blocking_open() {
    use std::time::{Duration, Instant};

    let mut ctx = setup_clone!();
    let old = include_str!("fixtures/difftastic/optional-field/old.rs");
    let new = include_str!("fixtures/difftastic/optional-field/new.rs");
    commit(&ctx.dir, "a.rs", old);
    commit(&ctx.dir, "b.rs", old);
    fs::write(ctx.dir.join("a.rs"), new).unwrap();
    fs::write(ctx.dir.join("b.rs"), new).unwrap();

    let log = ctx.dir.join(".git/difft.log");
    ctx.config().general.start_folded = true;
    ctx.config().general.difftastic.command =
        slow_logging_difftastic("optional-field", &log, "0.5");
    ctx.config().general.diff_renderer.enabled_features =
        crate::config::EnabledFeatures::new(|_| vec!["difftastic".to_owned()]);

    let open_started = Instant::now();
    let mut app = ctx.init_app_as_pager_of(&["git", "diff"]);
    assert!(
        open_started.elapsed() < Duration::from_millis(450),
        "opening folded diff blocked on difftastic: {:?}",
        open_started.elapsed()
    );

    // Background workers run difftastic on both folded files without any keypresses.
    wait_for_log_entries(&log, &["a.rs", "b.rs"], Duration::from_secs(5));
    // Give the background renderer a moment to finish delta and store the rendered result.
    std::thread::sleep(Duration::from_millis(150));

    // Unfolding a.rs is instantaneous and does not re-run difftastic.
    let unfold_started = Instant::now();
    ctx.update(&mut app, keys("<tab>"));
    assert!(
        unfold_started.elapsed() < Duration::from_millis(250),
        "unfolding already-prefetched file was slow: {:?}",
        unfold_started.elapsed()
    );
    let screen = ctx.redact_buffer();
    assert!(screen.contains("pub lhs_name: Option<String>,"), "{screen}");
    assert!(!screen.contains("pub lhs_name: String,"), "{screen}");
    let mut ran: Vec<String> = fs::read_to_string(&log)
        .unwrap_or_default()
        .lines()
        .map(String::from)
        .collect();
    ran.sort();
    assert_eq!(ran, vec!["a.rs", "b.rs"]);
}

/// When files start folded in `git show`, opening does not block on difftastic, difftastic runs
/// in the background for the folded files, and unfolding once finished is instantaneous.
#[test]
fn folded_show_prefetches_difftastic_in_background_without_blocking_open() {
    use std::time::{Duration, Instant};

    let mut ctx = setup_clone!();
    let old = include_str!("fixtures/difftastic/optional-field/old.rs");
    let new = include_str!("fixtures/difftastic/optional-field/new.rs");
    commit(&ctx.dir, "a.rs", old);
    commit(&ctx.dir, "b.rs", old);
    fs::write(ctx.dir.join("a.rs"), new).unwrap();
    fs::write(ctx.dir.join("b.rs"), new).unwrap();
    run(&ctx.dir, &["git", "add", "a.rs", "b.rs"]);
    run(&ctx.dir, &["git", "commit", "-m", "update both"]);

    let log = ctx.dir.join(".git/difft.log");
    ctx.config().general.start_folded = true;
    ctx.config().general.difftastic.command =
        slow_logging_difftastic("optional-field", &log, "0.5");
    ctx.config().general.diff_renderer.enabled_features =
        crate::config::EnabledFeatures::new(|_| vec!["difftastic".to_owned()]);

    let open_started = Instant::now();
    let mut app = ctx.init_app_as_pager_of(&["git", "show", "HEAD"]);
    assert!(
        open_started.elapsed() < Duration::from_millis(450),
        "opening folded show blocked on difftastic: {:?}",
        open_started.elapsed()
    );

    wait_for_log_entries(&log, &["a.rs", "b.rs"], Duration::from_secs(5));
    std::thread::sleep(Duration::from_millis(150));

    let unfold_started = Instant::now();
    ctx.update(&mut app, keys("<tab>"));
    assert!(
        unfold_started.elapsed() < Duration::from_millis(250),
        "unfolding already-prefetched file in show was slow: {:?}",
        unfold_started.elapsed()
    );
    let screen = ctx.redact_buffer();
    assert!(screen.contains("pub lhs_name: Option<String>,"), "{screen}");
    assert!(!screen.contains("pub lhs_name: String,"), "{screen}");
}

/// On the status screen, files start folded, opening does not block on difftastic, difftastic
/// runs in the background for the folded files, and unfolding once finished is instantaneous.
#[test]
fn status_prefetches_difftastic_in_background_without_blocking_open() {
    use std::time::{Duration, Instant};

    let mut ctx = setup_clone!();
    let old = include_str!("fixtures/difftastic/optional-field/old.rs");
    let new = include_str!("fixtures/difftastic/optional-field/new.rs");
    commit(&ctx.dir, "a.rs", old);
    commit(&ctx.dir, "b.rs", old);
    fs::write(ctx.dir.join("a.rs"), new).unwrap();
    fs::write(ctx.dir.join("b.rs"), new).unwrap();

    let log = ctx.dir.join(".git/difft.log");
    ctx.config().general.difftastic.command =
        slow_logging_difftastic("optional-field", &log, "0.5");
    ctx.config().general.diff_renderer.enabled_features =
        crate::config::EnabledFeatures::new(|_| vec!["difftastic".to_owned()]);

    let open_started = Instant::now();
    let mut app = ctx.init_app();
    assert!(
        open_started.elapsed() < Duration::from_millis(450),
        "opening status blocked on difftastic: {:?}",
        open_started.elapsed()
    );

    wait_for_log_entries(&log, &["a.rs", "b.rs"], Duration::from_secs(5));
    std::thread::sleep(Duration::from_millis(150));

    let unfold_started = Instant::now();
    ctx.update(&mut app, keys("jj<tab>"));
    assert!(
        unfold_started.elapsed() < Duration::from_millis(250),
        "unfolding already-prefetched status file was slow: {:?}",
        unfold_started.elapsed()
    );
    let screen = ctx.redact_buffer();
    assert!(screen.contains("pub lhs_name: Option<String>,"), "{screen}");
    assert!(!screen.contains("pub lhs_name: String,"), "{screen}");
}

/// Unfolding a file before its background difftastic run finishes blocks until it is ready,
/// shows difftastic's view (never falling back to plain diff), and runs difftastic only once.
#[test]
fn unfolding_before_background_difftastic_finishes_blocks_and_shows_difftastic() {
    use std::time::{Duration, Instant};

    let mut ctx = setup_clone!();
    let old = include_str!("fixtures/difftastic/optional-field/old.rs");
    let new = include_str!("fixtures/difftastic/optional-field/new.rs");
    commit(&ctx.dir, "a.rs", old);
    fs::write(ctx.dir.join("a.rs"), new).unwrap();

    let log = ctx.dir.join(".git/difft.log");
    ctx.config().general.start_folded = true;
    ctx.config().general.difftastic.command =
        slow_logging_difftastic("optional-field", &log, "0.5");
    ctx.config().general.diff_renderer.enabled_features =
        crate::config::EnabledFeatures::new(|_| vec!["difftastic".to_owned()]);

    let open_started = Instant::now();
    let mut app = ctx.init_app_as_pager_of(&["git", "diff"]);
    assert!(
        open_started.elapsed() < Duration::from_millis(450),
        "opening folded diff blocked on difftastic: {:?}",
        open_started.elapsed()
    );

    // Unfold immediately while background difftastic is still sleeping.
    ctx.update(&mut app, keys("<tab>"));
    let screen = ctx.redact_buffer();
    assert!(screen.contains("pub lhs_name: Option<String>,"), "{screen}");
    assert!(!screen.contains("pub lhs_name: String,"), "{screen}");
    let ran: Vec<String> = fs::read_to_string(&log)
        .unwrap_or_default()
        .lines()
        .map(String::from)
        .collect();
    assert_eq!(ran, vec!["a.rs"]);
}

/// Unfolding all folded files with shift+tab shows difftastic for every file.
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
