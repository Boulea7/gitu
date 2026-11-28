//! GitHub is asked off the main thread wherever gitu can draw without its answer: a PR opened
//! before is drawn from what was last fetched, and GitHub's answer is drawn when it arrives.

use super::pr::{FakeGitHub, init_app, setup, thread};
use super::*;
use crate::{app::App, review::Side};
use crossterm::event::Event;
use std::{
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

/// gitu as it runs outside tests, drawing while commands run, with `github`, and with a renderer
/// that writes a line to `runs` each time it runs.
fn init_async_app(ctx: &mut TestContext, github: &Arc<FakeGitHub>, runs: &Path) -> App {
    let runs = runs.to_str().unwrap().replace('\\', "/");
    ctx.config().general.diff_renderer.command = super::pager::annotating_renderer()
        .into_iter()
        .map(|arg| {
            arg.replace(
                "BEGIN{",
                &format!("BEGIN{{print 1 >> \"{runs}\"; close(\"{runs}\")}}\nBEGIN{{"),
            )
        })
        .collect();
    ctx.debug = false;
    let mut app = ctx.init_app_streaming_with_args(Default::default());
    app.state.github = Arc::clone(github) as Arc<dyn crate::review::github::GitHub>;
    app
}

/// How many times the renderer has run, as [`init_async_app`] counts them.
fn renderer_runs(runs: &Path) -> usize {
    std::fs::read_to_string(runs)
        .map(|text| text.lines().count())
        .unwrap_or(0)
}

/// Run the app's loop until the screen shows what `done` looks for, and return the screen.
fn wait_for(ctx: &mut TestContext, app: &mut App, done: impl Fn(&str) -> bool) -> String {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        ctx.update(app, vec![Event::FocusGained]);
        let screen = ctx.redact_buffer();
        if done(&screen) {
            return screen;
        }
        assert!(Instant::now() < deadline, "{screen}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// GitHub with a thread by alice, a PR opened once with it, and then a thread by bob that gitu
/// hasn't fetched.
fn opened_before(ctx: &mut TestContext) -> Arc<FakeGitHub> {
    let github = setup(ctx);
    *github.threads.borrow_mut() = vec![thread(
        "t1",
        Some((Side::New, 2)),
        false,
        &[("alice", "First")],
    )];
    let mut app = init_app(ctx, &github);
    ctx.update(&mut app, keys("OO"));
    github.threads.borrow_mut().push(thread(
        "t2",
        Some((Side::New, 2)),
        false,
        &[("bob", "Second")],
    ));
    github
}

/// A PR opened before is drawn from what was last fetched, with its checkboxes, while GitHub is
/// asked; GitHub's answer is drawn when it arrives, without the diff being rendered again.
#[test]
fn a_pr_opened_before_is_drawn_before_github_answers() {
    let mut ctx = setup_clone!();
    let github = opened_before(&mut ctx);
    let runs = ctx.dir.parent().unwrap().join("renderer-runs");
    let mut app = init_async_app(&mut ctx, &github, &runs);
    *github.held.borrow_mut() = true;

    ctx.update(&mut app, keys("OO"));
    let screen = wait_for(&mut ctx, &mut app, |screen| screen.contains("First"));
    assert!(screen.contains("[x] "), "{screen}");
    assert!(screen.contains("asking GitHub"), "{screen}");
    assert!(!screen.contains("Second"), "{screen}");
    let runs_before = renderer_runs(&runs);

    *github.held.borrow_mut() = false;
    let screen = wait_for(&mut ctx, &mut app, |screen| screen.contains("Second"));
    assert!(!screen.contains("asking GitHub"), "{screen}");
    assert_eq!(renderer_runs(&runs), runs_before);
}

/// A PR's diff is rendered once, narrower than the terminal to leave room for its checkboxes, and
/// not again once the terminal has kept its width for long enough to render again at a new one.
#[test]
fn a_prs_diff_is_rendered_once() {
    let mut ctx = setup_clone!();
    let github = opened_before(&mut ctx);
    let runs = ctx.dir.parent().unwrap().join("renderer-runs");
    let mut app = init_async_app(&mut ctx, &github, &runs);

    ctx.update(&mut app, keys("OO"));
    wait_for(&mut ctx, &mut app, |screen| screen.contains("Second"));
    let deadline = Instant::now() + Duration::from_millis(300);
    while Instant::now() < deadline {
        ctx.update(&mut app, vec![Event::FocusGained]);
        std::thread::sleep(Duration::from_millis(10));
    }

    assert_eq!(renderer_runs(&runs), 1);
}

/// Refreshing a PR's screen draws it again at once, and GitHub's answer when it arrives.
#[test]
fn refreshing_a_pr_does_not_wait_for_github() {
    let mut ctx = setup_clone!();
    let github = opened_before(&mut ctx);
    let runs = ctx.dir.parent().unwrap().join("renderer-runs");
    let mut app = init_async_app(&mut ctx, &github, &runs);
    ctx.update(&mut app, keys("OO"));
    wait_for(&mut ctx, &mut app, |screen| screen.contains("Second"));
    github.threads.borrow_mut().push(thread(
        "t3",
        Some((Side::New, 2)),
        false,
        &[("carol", "Third")],
    ));
    *github.held.borrow_mut() = true;

    ctx.update(&mut app, keys("gr"));
    let screen = wait_for(&mut ctx, &mut app, |screen| {
        screen.contains("asking GitHub")
    });
    assert!(!screen.contains("Third"), "{screen}");

    *github.held.borrow_mut() = false;
    let screen = wait_for(&mut ctx, &mut app, |screen| screen.contains("Third"));
    assert!(!screen.contains("asking GitHub"), "{screen}");
}
