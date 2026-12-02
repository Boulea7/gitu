//! Reviewing a local PR: `O O` opens the current branch's diff against `main`, as a PR that
//! exists only in the repository. Its Viewed checkboxes and review threads are stored in the
//! repository's git directory, shared by all its worktrees.

use super::pr::{CreatedPr, FakeGitHub};
use super::*;
use crate::pr::github::GitHub;
use std::sync::Arc;

/// A repository with `feature` checked out, which changes `lines.txt` and adds `added.txt`, and
/// `main`, which has moved on since with `main-only.txt`.
pub(super) fn setup(ctx: &mut TestContext) {
    ctx.debug = false;
    commit(&ctx.dir, "lines.txt", "keep\nold\nkeep\n");
    run(&ctx.dir, &["git", "checkout", "-b", "feature"]);
    commit(&ctx.dir, "lines.txt", "keep\nnew\nkeep\n");
    commit(&ctx.dir, "added.txt", "added\n");
    run(&ctx.dir, &["git", "checkout", "main"]);
    commit(&ctx.dir, "main-only.txt", "main\n");
    run(&ctx.dir, &["git", "checkout", "feature"]);
}

/// The app in the repository, with a GitHub on which `feature` has no PR, and whose default
/// branch is `main`.
pub(super) fn init_app(ctx: &mut TestContext) -> crate::app::App {
    let dir = ctx.dir.clone();
    init_app_at(ctx, dir)
}

fn init_app_at(ctx: &mut TestContext, dir: std::path::PathBuf) -> crate::app::App {
    let mut app = ctx.init_app_at_path(dir);
    let github = FakeGitHub::new("", "");
    *github.has_pr.borrow_mut() = false;
    app.state.github = Arc::new(github);
    app
}

/// The line of the screen that shows `text`.
fn line_with(ctx: &TestContext, text: &str) -> String {
    let screen = ctx.redact_buffer();
    screen
        .lines()
        .find(|line| line.contains(text))
        .unwrap_or_else(|| panic!("no line with {text}:\n{screen}"))
        .to_owned()
}

#[test]
fn oo_opens_the_branch_against_main() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let mut app = init_app(&mut ctx);

    ctx.update(&mut app, keys("OO"));

    let screen = ctx.redact_buffer();
    assert!(screen.contains("lines.txt"), "{screen}");
    assert!(screen.contains("added.txt"), "{screen}");
    assert!(!screen.contains("main-only.txt"), "{screen}");
    assert!(line_with(&ctx, "added.txt").contains("[ ]"), "{screen}");
    assert!(!screen.contains("not the PR's head"), "{screen}");
}

#[test]
fn oo_on_main_says_there_is_nothing_to_review() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    run(&ctx.dir, &["git", "checkout", "main"]);
    let mut app = init_app(&mut ctx);

    ctx.update(&mut app, keys("OO"));

    let screen = ctx.redact_buffer();
    assert!(
        screen.contains("No PR to review: main is the base branch"),
        "{screen}"
    );
}

#[test]
fn a_ticked_file_stays_ticked_when_the_pr_is_opened_again() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys("OO/added.txt<enter>x"));
    assert!(line_with(&ctx, "added.txt").contains("[x]"));

    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys("OO"));

    assert!(line_with(&ctx, "added.txt").contains("[x]"));
    assert!(line_with(&ctx, "lines.txt").contains("[ ]"));
}

#[test]
fn x_unticks_a_ticked_file() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys("OO/added.txt<enter>x"));

    ctx.update(&mut app, keys("x"));

    assert!(line_with(&ctx, "added.txt").contains("[ ]"));
}

#[test]
fn a_ticked_file_changed_since_shows_as_changed() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys("OO/added.txt<enter>x"));

    commit(&ctx.dir, "added.txt", "added\nmore\n");
    ctx.update(&mut app, keys("gr"));

    assert!(line_with(&ctx, "added.txt").contains("[~]"));
}

#[test]
fn ticks_are_shared_by_the_repositorys_worktrees() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys("OO/added.txt<enter>x"));
    // `feature` can be checked out in only one worktree at a time.
    run(&ctx.dir, &["git", "checkout", "main"]);
    let worktree = ctx.dir.parent().unwrap().join("feature-worktree");
    run(
        &ctx.dir,
        &[
            "git",
            "worktree",
            "add",
            // Relative, as git can't make a worktree under the `\\?\` paths Windows canonicalizes to.
            "../feature-worktree",
            "feature",
        ],
    );

    let mut app = init_app_at(&mut ctx, worktree);
    ctx.update(&mut app, keys("OO"));

    assert!(line_with(&ctx, "added.txt").contains("[x]"));
}

/// Where the PR `feature` into `main` is recorded.
fn review_file_path(ctx: &TestContext) -> std::path::PathBuf {
    ctx.dir.join(".git/delta/review/feature...main.json")
}

/// The JSON file the PR `feature` into `main` is recorded in.
fn review_file(ctx: &TestContext) -> serde_json::Value {
    serde_json::from_str(&fs::read_to_string(review_file_path(ctx)).unwrap()).unwrap()
}

#[test]
fn ctrl_s_adds_a_comment_on_the_line_to_a_draft_review() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys("OO/new<enter>ihello"));

    ctx.update(&mut app, keys("<ctrl+s>"));

    let screen = ctx.redact_buffer();
    assert!(
        screen.contains("Comment added to your draft review"),
        "{screen}"
    );
    let header = line_with(&ctx, "CI [");
    assert!(header.contains("draft"), "{screen}");
    assert!(screen.contains("hello"), "{screen}");
    assert!(
        !screen.contains("New comment"),
        "the box is gone:\n{screen}"
    );
}

#[test]
fn a_comment_is_there_when_the_pr_is_opened_again() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys("OO/new<enter>ihello<ctrl+s>"));

    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys("OO"));

    let screen = ctx.redact_buffer();
    let lines: Vec<&str> = screen.lines().collect();
    let new = lines.iter().position(|line| line.contains("+new")).unwrap();
    assert!(lines[new + 1].contains("CI ["), "{screen}");
    assert!(lines[new + 2].contains("hello"), "{screen}");
}

#[test]
fn i_on_my_agents_comment_replies_to_it_in_the_same_draft_review() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    review_cli_with_input(
        &ctx.dir,
        &[
            "comment",
            "--path",
            "lines.txt",
            "--line",
            "2",
            "--agent",
            "agent",
        ],
        "hello",
    )
    .unwrap();
    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys("OO"));

    ctx.update(&mut app, keys("/agent \\[<enter>iand more<ctrl+s>"));

    let screen = ctx.redact_buffer();
    assert!(screen.contains("hello"), "{screen}");
    assert!(screen.contains("and more"), "{screen}");
    let file = review_file(&ctx);
    assert_eq!(file["reviews"].as_array().unwrap().len(), 1, "{file}");
    let comments = file["threads"][0]["comments"].as_array().unwrap();
    assert_eq!(comments.len(), 2, "{file}");
    assert_eq!(comments[0]["agent"], "agent", "{file}");
    assert_eq!(comments[1]["agent"], serde_json::Value::Null, "{file}");
    assert_eq!(comments[0]["review"], comments[1]["review"], "{file}");
}

#[test]
fn the_review_file_records_the_comment_and_the_lines_it_is_on() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let head = run(&ctx.dir, &["git", "rev-parse", "feature"])
        .trim()
        .to_owned();
    let mut app = init_app(&mut ctx);

    ctx.update(&mut app, keys("OO/new<enter>ihello<ctrl+s>"));

    let file = review_file(&ctx);
    let review = &file["reviews"][0];
    assert_eq!(review["author"], "CI", "{file}");
    assert_eq!(review["state"], "draft", "{file}");
    let thread = &file["threads"][0];
    assert_eq!(thread["resolved"], false, "{file}");
    let anchor = &thread["anchor"];
    assert_eq!(anchor["path"], "lines.txt", "{file}");
    assert_eq!(anchor["side"], "new", "{file}");
    assert_eq!(anchor["line"], 2, "{file}");
    assert_eq!(anchor["commit"], head.as_str(), "{file}");
    assert_eq!(anchor["text"], serde_json::json!(["new"]), "{file}");
    assert_eq!(anchor["before"], serde_json::json!(["keep"]), "{file}");
    assert_eq!(anchor["after"], serde_json::json!(["keep"]), "{file}");
    let comment = &thread["comments"][0];
    assert_eq!(comment["author"], "CI", "{file}");
    assert_eq!(comment["body"], "hello", "{file}");
    assert_eq!(comment["review"], review["id"], "{file}");
}

#[test]
fn a_comment_on_a_removed_line_is_shown_under_it() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys("OO/old<enter>igone<ctrl+s>"));

    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys("OO"));

    let screen = ctx.redact_buffer();
    let lines: Vec<&str> = screen.lines().collect();
    let old = lines.iter().position(|line| line.contains("-old")).unwrap();
    assert!(lines[old + 1].contains("CI ["), "{screen}");
    assert!(lines[old + 2].contains("gone"), "{screen}");
    assert_eq!(review_file(&ctx)["threads"][0]["anchor"]["side"], "old");
}

#[test]
fn comments_are_shared_by_the_repositorys_worktrees() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys("OO/new<enter>ihello<ctrl+s>"));
    run(&ctx.dir, &["git", "checkout", "main"]);
    let worktree = ctx.dir.parent().unwrap().join("feature-worktree");
    run(
        &ctx.dir,
        &[
            "git",
            "worktree",
            "add",
            // Relative, as git can't make a worktree under the `\\?\` paths Windows canonicalizes to.
            "../feature-worktree",
            "feature",
        ],
    );

    let mut app = init_app_at(&mut ctx, worktree);
    ctx.update(&mut app, keys("OO"));

    assert!(
        ctx.redact_buffer().contains("hello"),
        "{}",
        ctx.redact_buffer()
    );
}

#[test]
fn e_on_my_draft_comment_edits_it_in_the_box() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys("OO/new<enter>ihello<ctrl+s>/hello<enter>"));

    ctx.update(&mut app, keys("e"));
    let screen = ctx.redact_buffer();
    assert!(screen.contains("Edit comment"), "{screen}");
    assert!(line_with(&ctx, "hello").contains("hello"), "{screen}");

    ctx.update(&mut app, keys("<space>world<ctrl+s>"));
    let screen = ctx.redact_buffer();
    assert!(screen.contains("Comment updated"), "{screen}");
    assert!(screen.contains("hello world"), "{screen}");
    assert!(
        !screen.contains("Edit comment"),
        "the box is gone:\n{screen}"
    );
    let file = review_file(&ctx);
    let comments = file["threads"][0]["comments"].as_array().unwrap();
    assert_eq!(comments.len(), 1, "{file}");
    assert_eq!(comments[0]["body"], "hello world", "{file}");
}

#[test]
fn k_deletes_a_draft_comment() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys("OO/new<enter>ihello<ctrl+s>/hello<enter>"));

    ctx.update(&mut app, keys("Ky"));

    let screen = ctx.redact_buffer();
    assert!(screen.contains("Comment deleted"), "{screen}");
    assert!(!screen.contains("CI ["), "{screen}");
    assert_eq!(review_file(&ctx)["threads"], serde_json::json!([]));
}

#[test]
fn deleting_a_reply_keeps_the_rest_of_the_thread() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    review_cli_with_input(
        &ctx.dir,
        &[
            "comment",
            "--path",
            "lines.txt",
            "--line",
            "2",
            "--agent",
            "agent",
        ],
        "hello",
    )
    .unwrap();
    let mut app = init_app(&mut ctx);
    ctx.update(
        &mut app,
        keys("OO/agent \\[<enter>iand more<ctrl+s>/and more<enter>"),
    );

    ctx.update(&mut app, keys("Ky"));

    let screen = ctx.redact_buffer();
    assert!(screen.contains("hello"), "{screen}");
    assert!(!screen.contains("and more"), "{screen}");
    let file = review_file(&ctx);
    let comments = file["threads"][0]["comments"].as_array().unwrap();
    assert_eq!(comments.len(), 1, "{file}");
    assert_eq!(comments[0]["body"], "hello", "{file}");
}

/// The line of the screen after the `n`th, counting from 0, that shows `text`.
fn line_after(ctx: &TestContext, text: &str, n: usize) -> String {
    let screen = ctx.redact_buffer();
    let lines: Vec<&str> = screen.lines().collect();
    let i = lines
        .iter()
        .enumerate()
        .filter(|(_, line)| line.contains(text))
        .nth(n)
        .unwrap_or_else(|| panic!("no line {n} with {text}:\n{screen}"))
        .0;
    lines[i + 1].to_owned()
}

#[test]
fn a_thread_follows_its_line_when_lines_are_added_above_it() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys("OO/new<enter>ihello<ctrl+s>"));

    commit(&ctx.dir, "lines.txt", "top\nkeep\nnew\nkeep\n");
    ctx.update(&mut app, keys("gr"));

    assert!(
        line_after(&ctx, "+new", 0).contains("CI ["),
        "{}",
        ctx.redact_buffer()
    );
    assert!(
        !ctx.redact_buffer().contains("outdated"),
        "{}",
        ctx.redact_buffer()
    );
}

#[test]
fn a_thread_whose_line_has_gone_is_outdated() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys("OO/new<enter>ihello<ctrl+s>"));

    commit(&ctx.dir, "lines.txt", "keep\nnewer\nkeep\n");
    ctx.update(&mut app, keys("gr"));

    let header = line_after(&ctx, "lines.txt", 0);
    assert!(header.contains("CI ["), "{}", ctx.redact_buffer());
    assert!(header.contains("outdated"), "{}", ctx.redact_buffer());
}

#[test]
fn a_thread_on_a_repeated_line_follows_the_one_with_its_surrounding_lines() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    commit(&ctx.dir, "lines.txt", "keep\nnew\nkeep\nother\nnew\nend\n");
    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys("OO/new<enter>nihello<ctrl+s>"));
    assert!(
        line_after(&ctx, "+new", 1).contains("CI ["),
        "{}",
        ctx.redact_buffer()
    );

    commit(
        &ctx.dir,
        "lines.txt",
        "top\nkeep\nnew\nkeep\nother\nnew\nend\n",
    );
    ctx.update(&mut app, keys("gr"));

    assert!(
        line_after(&ctx, "+new", 1).contains("CI ["),
        "{}",
        ctx.redact_buffer()
    );
    assert!(
        !line_after(&ctx, "+new", 0).contains("CI ["),
        "{}",
        ctx.redact_buffer()
    );
}

/// What `gitu review <args>` prints, run in `dir`.
pub(super) fn review_cli(dir: &std::path::Path, args: &[&str]) -> String {
    review_cli_with_input(dir, args, "").unwrap()
}

/// What `gitu review <args>` prints, run in `dir` with `input` on stdin, with a GitHub on which
/// the branch has no PR.
pub(super) fn review_cli_with_input(
    dir: &std::path::Path,
    args: &[&str],
    input: &str,
) -> Result<String, crate::error::Error> {
    let github = FakeGitHub::new("", "");
    *github.has_pr.borrow_mut() = false;
    review_cli_with_github(dir, args, input, Arc::new(github))
}

/// What `gitu threads/pr <args>` prints, run in `dir` with `input` on stdin and `github` as GitHub.
fn review_cli_with_github(
    dir: &std::path::Path,
    args: &[&str],
    input: &str,
    github: Arc<FakeGitHub>,
) -> Result<String, crate::error::Error> {
    use clap::Parser;
    let is_pr_sub = matches!(
        args.first().copied(),
        Some("sync" | "fetch" | "move" | "checkpoint" | "walkthrough")
    );
    let sub = if is_pr_sub { "review" } else { "threads" };
    let parsed = crate::cli::Args::try_parse_from(["gitu", sub].iter().chain(args))
        .unwrap_or_else(|e| panic!("{e}"));
    let mut out = vec![];
    match parsed.command {
        Some(crate::cli::Commands::Threads { command }) => crate::pr::cli::run_threads(
            &command,
            git2::Repository::open(dir).ok(),
            github,
            &mut input.as_bytes(),
            &mut out,
        )?,
        Some(crate::cli::Commands::Review { command }) => crate::pr::cli::run_pr(
            &command,
            git2::Repository::open(dir).unwrap(),
            github,
            &mut input.as_bytes(),
            &mut out,
        )?,
        _ => unreachable!(),
    }
    Ok(String::from_utf8(out).unwrap())
}

#[test]
fn review_show_prints_each_thread_with_its_lines_and_comments() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    review_cli_with_input(
        &ctx.dir,
        &[
            "comment",
            "--path",
            "lines.txt",
            "--line",
            "2",
            "--agent",
            "agent",
        ],
        "hello",
    )
    .unwrap();
    let mut app = init_app(&mut ctx);
    ctx.update(
        &mut app,
        keys("OO/agent \\[<enter>iand more<ctrl+s>/old<enter>igone<ctrl+s>"),
    );

    let markdown = review_cli(&ctx.dir, &["show"]);

    assert!(
        markdown.starts_with("# Review of feature into main\n"),
        "{markdown}"
    );
    let new = markdown.find("## lines.txt:2\n").expect(&markdown);
    let old = markdown
        .find("## lines.txt:2 (old side)\n")
        .expect(&markdown);
    let (new_section, old_section) = if new < old {
        (&markdown[new..old], &markdown[old..])
    } else {
        (&markdown[new..], &markdown[old..new])
    };
    assert!(
        new_section.contains("````\n  keep\n> new\n  keep\n````\n"),
        "{markdown}"
    );
    assert!(new_section.contains("**CI** (draft, "), "{markdown}");
    assert!(new_section.contains("hello\n"), "{markdown}");
    assert!(
        new_section.find("hello").unwrap() < new_section.find("and more").unwrap(),
        "{markdown}"
    );
    assert!(
        old_section.contains("````\n  keep\n> old\n  keep\n````\n"),
        "{markdown}"
    );
    assert!(old_section.contains("gone\n"), "{markdown}");
}

#[test]
fn review_show_says_where_an_outdated_thread_was() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys("OO/new<enter>ihello<ctrl+s>"));
    commit(&ctx.dir, "lines.txt", "keep\nnewer\nkeep\n");

    let markdown = review_cli(&ctx.dir, &["show"]);

    assert!(
        markdown.contains("## lines.txt (outdated: was line 2)\n"),
        "{markdown}"
    );
}

#[test]
fn review_show_reads_the_pr_given_by_head_and_base() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys("OO/new<enter>ihello<ctrl+s>"));
    run(&ctx.dir, &["git", "checkout", "main"]);

    let markdown = review_cli(&ctx.dir, &["show", "--head", "feature", "--base", "main"]);

    assert!(markdown.contains("hello"), "{markdown}");
}

#[test]
fn review_reply_with_an_agent_adds_the_reply_to_my_draft_review_with_its_name() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys("OO/new<enter>ihello<ctrl+s>"));
    let thread = review_file(&ctx)["threads"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    review_cli_with_input(
        &ctx.dir,
        &["reply", &thread, "--agent", "claude"],
        "Agreed.\n",
    )
    .unwrap();

    let file = review_file(&ctx);
    let comments = file["threads"][0]["comments"].as_array().unwrap();
    assert_eq!(comments.len(), 2, "{file}");
    assert_eq!(comments[1]["author"], "CI", "{file}");
    assert_eq!(comments[1]["agent"], "claude", "{file}");
    assert_eq!(comments[1]["body"], "Agreed.", "{file}");
    let reviews = file["reviews"].as_array().unwrap();
    assert_eq!(reviews.len(), 1, "{file}");
    assert_eq!(reviews[0]["author"], "CI", "{file}");
    assert_eq!(reviews[0]["state"], "draft", "{file}");
    assert_eq!(comments[1]["review"], reviews[0]["id"], "{file}");
    let markdown = review_cli(&ctx.dir, &["show"]);
    assert!(markdown.contains("**claude** (draft, "), "{markdown}");
    assert!(markdown.contains("Agreed.\n"), "{markdown}");
}

#[test]
fn review_reply_prints_the_id_of_the_comment_it_adds() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys("OO/new<enter>ihello<ctrl+s>"));
    let thread = review_file(&ctx)["threads"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    let out = review_cli_with_input(
        &ctx.dir,
        &["reply", &thread, "--agent", "claude", "--local"],
        "Looking.",
    )
    .unwrap();

    let file = review_file(&ctx);
    let id = file["threads"][0]["comments"][1]["id"].as_str().unwrap();
    assert_eq!(out, format!("{id}\n"), "{file}");
}

/// A thread with my comment in the draft review, and its id.
fn thread_with_my_comment(ctx: &mut TestContext) -> String {
    let mut app = init_app(ctx);
    ctx.update(&mut app, keys("OO/new<enter>ihello<ctrl+s>"));
    review_file(ctx)["threads"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[test]
fn review_progress_adds_an_unfinished_local_only_comment_and_replaces_its_text() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let thread = thread_with_my_comment(&mut ctx);

    review_cli_with_input(
        &ctx.dir,
        &["progress", &thread, "--agent", "claude"],
        "Reading.\n",
    )
    .unwrap();
    review_cli_with_input(
        &ctx.dir,
        &["progress", &thread, "--agent", "claude"],
        "Fixing.\n",
    )
    .unwrap();

    let file = review_file(&ctx);
    let comments = file["threads"][0]["comments"].as_array().unwrap();
    assert_eq!(comments.len(), 2, "{file}");
    assert_eq!(comments[1]["agent"], "claude", "{file}");
    assert_eq!(comments[1]["body"], "Fixing.", "{file}");
    assert_eq!(comments[1]["unfinished"], true, "{file}");
    assert_eq!(comments[1]["review"], serde_json::Value::Null, "{file}");
    let markdown = review_cli(&ctx.dir, &["show"]);
    assert!(
        markdown.contains("**claude** (local-only, unfinished, "),
        "{markdown}"
    );
    let json = review_cli(&ctx.dir, &["show", "--format", "json"]);
    let json: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(
        json["threads"][0]["comments"][1]["unfinished"], true,
        "{json}"
    );
    assert_eq!(
        json["threads"][0]["comments"][0]["unfinished"], false,
        "{json}"
    );
}

#[test]
fn review_reply_replaces_the_agents_unfinished_comment() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let thread = thread_with_my_comment(&mut ctx);
    review_cli_with_input(
        &ctx.dir,
        &["progress", &thread, "--agent", "claude"],
        "Reading.\n",
    )
    .unwrap();
    let unfinished = review_file(&ctx)["threads"][0]["comments"][1]["id"].clone();

    review_cli_with_input(
        &ctx.dir,
        &["reply", &thread, "--agent", "claude"],
        "Agreed.\n",
    )
    .unwrap();

    let file = review_file(&ctx);
    let comments = file["threads"][0]["comments"].as_array().unwrap();
    assert_eq!(comments.len(), 2, "{file}");
    assert_eq!(comments[1]["id"], unfinished, "{file}");
    assert_eq!(comments[1]["body"], "Agreed.", "{file}");
    assert!(comments[1].get("unfinished").is_none(), "{file}");
    // In the draft review, as a reply to a thread whose first comment is in it.
    assert_eq!(comments[1]["review"], file["reviews"][0]["id"], "{file}");
}

/// The agent's progress, and its reply, go after the comments written since its last progress,
/// so that the thread stays in the order its comments were written.
#[test]
fn review_progress_and_reply_go_after_comments_written_since_the_last_progress() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let thread = thread_with_my_comment(&mut ctx);
    let progress = |ctx: &TestContext, body: &str| {
        review_cli_with_input(&ctx.dir, &["progress", &thread, "--agent", "claude"], body).unwrap();
    };
    let bodies = |ctx: &TestContext| {
        let file = review_file(ctx);
        file["threads"][0]["comments"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["body"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };

    progress(&ctx, "Reading.\n");
    review_cli_with_input(&ctx.dir, &["reply", &thread], "Keep me posted.\n").unwrap();
    progress(&ctx, "Fixing.\n");
    assert_eq!(bodies(&ctx), ["hello", "Keep me posted.", "Fixing."]);

    review_cli_with_input(&ctx.dir, &["reply", &thread], "And then?\n").unwrap();
    review_cli_with_input(
        &ctx.dir,
        &["reply", &thread, "--agent", "claude"],
        "Fixed.\n",
    )
    .unwrap();
    assert_eq!(
        bodies(&ctx),
        ["hello", "Keep me posted.", "And then?", "Fixed."]
    );
}

#[test]
fn review_reply_by_another_agent_leaves_the_unfinished_comment() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let thread = thread_with_my_comment(&mut ctx);
    review_cli_with_input(
        &ctx.dir,
        &["progress", &thread, "--agent", "claude"],
        "Reading.\n",
    )
    .unwrap();

    review_cli_with_input(&ctx.dir, &["reply", &thread, "--agent", "other"], "Hi.\n").unwrap();

    let file = review_file(&ctx);
    let comments = file["threads"][0]["comments"].as_array().unwrap();
    assert_eq!(comments.len(), 3, "{file}");
    assert_eq!(comments[1]["unfinished"], true, "{file}");
}

#[test]
fn review_progress_without_an_agent_is_an_error() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let thread = thread_with_my_comment(&mut ctx);

    let result = review_cli_with_input(&ctx.dir, &["progress", &thread], "Reading.\n");

    let error = result.unwrap_err().to_string();
    assert!(error.contains("--agent"), "{error}");
}

#[test]
fn moving_an_unfinished_comment_to_the_draft_review_is_an_error() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let thread = thread_with_my_comment(&mut ctx);
    review_cli_with_input(
        &ctx.dir,
        &["progress", &thread, "--agent", "claude"],
        "Reading.\n",
    )
    .unwrap();
    let id = review_file(&ctx)["threads"][0]["comments"][1]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    let result = review_cli_with_input(&ctx.dir, &["move", &id, "--draft"], "");

    let error = result.unwrap_err().to_string();
    assert!(error.contains("unfinished"), "{error}");
    assert_eq!(
        review_file(&ctx)["threads"][0]["comments"][1]["review"],
        serde_json::Value::Null
    );
}

#[test]
fn review_reply_by_default_is_by_gits_user() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys("OO/new<enter>ihello<ctrl+s>"));
    let thread = review_file(&ctx)["threads"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    review_cli_with_input(&ctx.dir, &["reply", &thread], "more").unwrap();

    let file = review_file(&ctx);
    assert_eq!(file["reviews"].as_array().unwrap().len(), 1, "{file}");
    assert_eq!(file["threads"][0]["comments"][1]["author"], "CI", "{file}");
}

#[test]
fn review_reply_to_a_thread_that_is_not_there_is_an_error() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);

    let result = review_cli_with_input(&ctx.dir, &["reply", "nope"], "hi");

    let error = result.unwrap_err().to_string();
    assert!(error.contains("no thread nope"), "{error}");
    let file = review_file(&ctx);
    assert_eq!(
        file["reviews"],
        serde_json::json!([]),
        "no review is started: {file}"
    );
}

#[test]
fn review_reply_that_is_empty_is_an_error() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys("OO/new<enter>ihello<ctrl+s>"));
    let thread = review_file(&ctx)["threads"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    let result = review_cli_with_input(&ctx.dir, &["reply", &thread], " \n");

    let error = result.unwrap_err().to_string();
    assert!(error.contains("Nothing to reply"), "{error}");
    assert_eq!(
        review_file(&ctx)["threads"][0]["comments"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn review_comment_with_an_agent_starts_a_thread_in_my_draft_review() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);

    review_cli_with_input(
        &ctx.dir,
        &[
            "comment",
            "--path",
            "lines.txt",
            "--line",
            "2",
            "--agent",
            "claude",
        ],
        "Why new?\n",
    )
    .unwrap();

    let file = review_file(&ctx);
    let thread = &file["threads"][0];
    assert_eq!(thread["anchor"]["path"], "lines.txt", "{file}");
    assert_eq!(thread["anchor"]["side"], "new", "{file}");
    assert_eq!(thread["anchor"]["line"], 2, "{file}");
    assert_eq!(
        thread["anchor"]["text"],
        serde_json::json!(["new"]),
        "{file}"
    );
    assert_eq!(thread["comments"][0]["author"], "CI", "{file}");
    assert_eq!(thread["comments"][0]["agent"], "claude", "{file}");
    assert_eq!(thread["comments"][0]["body"], "Why new?", "{file}");
    assert_eq!(file["reviews"][0]["author"], "CI", "{file}");
    assert_eq!(file["reviews"][0]["state"], "draft", "{file}");
    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys("OO"));
    assert!(
        line_after(&ctx, "+new", 0).contains("claude ["),
        "{}",
        ctx.redact_buffer()
    );
}

#[test]
fn review_comment_on_the_old_side_is_on_the_removed_line() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);

    review_cli_with_input(
        &ctx.dir,
        &[
            "comment",
            "--path",
            "lines.txt",
            "--line",
            "2",
            "--side",
            "old",
        ],
        "Why not old?",
    )
    .unwrap();

    let file = review_file(&ctx);
    assert_eq!(file["threads"][0]["anchor"]["side"], "old", "{file}");
    assert_eq!(
        file["threads"][0]["anchor"]["text"],
        serde_json::json!(["old"]),
        "{file}"
    );
    assert_eq!(file["threads"][0]["comments"][0]["author"], "CI", "{file}");
}

#[test]
fn review_comment_on_a_line_not_in_the_diff_is_an_error() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    // long.txt is where the PR branched from, so only its first lines are in the diff.
    run(&ctx.dir, &["git", "checkout", "main"]);
    commit(&ctx.dir, "long.txt", &"line\n".repeat(20));
    run(&ctx.dir, &["git", "checkout", "feature"]);
    run(&ctx.dir, &["git", "merge", "--no-edit", "main"]);
    commit(
        &ctx.dir,
        "long.txt",
        &format!("changed\n{}", "line\n".repeat(19)),
    );

    for (path, line) in [
        ("long.txt", "15"),
        ("main-only.txt", "1"),
        ("lines.txt", "9"),
    ] {
        let result =
            review_cli_with_input(&ctx.dir, &["comment", "--path", path, "--line", line], "hi");

        let error = result.unwrap_err().to_string();
        assert!(
            error.contains(&format!("{path}:{line} is not in the review's diff")),
            "{error}"
        );
    }
    let path = ctx.dir.join(".git/delta/review/feature...main.json");
    assert!(!path.exists(), "nothing is recorded");
}

#[test]
fn review_comment_that_is_empty_is_an_error() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);

    let result = review_cli_with_input(
        &ctx.dir,
        &["comment", "--path", "lines.txt", "--line", "2"],
        "\n",
    );

    let error = result.unwrap_err().to_string();
    assert!(error.contains("Nothing to comment"), "{error}");
}

/// GitHub with a PR of `feature` into `main` whose head is where `feature` is now, with its
/// commits.
pub(super) fn github_at_head(ctx: &TestContext) -> Arc<FakeGitHub> {
    let github = FakeGitHub::new(
        run(&ctx.dir, &["git", "rev-parse", "main"]).trim(),
        run(&ctx.dir, &["git", "rev-parse", "feature"]).trim(),
    );
    *github.commits.borrow_mut() = run(&ctx.dir, &["git", "rev-list", "--count", "main..feature"])
        .trim()
        .parse()
        .unwrap();
    github.branches.borrow_mut().insert(
        "feature".to_owned(),
        run(&ctx.dir, &["git", "rev-parse", "feature"])
            .trim()
            .to_owned(),
    );
    Arc::new(github)
}

/// The short id of `rev`.
fn short_id(ctx: &TestContext, rev: &str) -> String {
    run(&ctx.dir, &["git", "rev-parse", "--short=7", rev])
        .trim()
        .to_owned()
}

/// Sync creates a draft PR of a branch that is on GitHub, as the user pushed it, and posts to it.
/// It pushes nothing itself.
#[test]
fn review_sync_creates_a_draft_pr_of_a_branch_on_github_when_there_is_none() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys("OO/new<enter>ihello<ctrl+s>"));
    let github = github_at_head(&ctx);
    *github.has_pr.borrow_mut() = false;

    review_cli_with_github(&ctx.dir, &["sync", "--create-pr"], "", Arc::clone(&github)).unwrap();

    assert_eq!(
        *github.created.borrow(),
        vec![CreatedPr {
            head: "feature".to_owned(),
            base: "main".to_owned(),
            title: "Feature".to_owned(),
            body: String::new(),
        }]
    );
    assert_eq!(github.posted.borrow().len(), 1);
    let pushed = run(&ctx.remote_dir, &["git", "branch", "--list", "feature"]);
    assert!(pushed.trim().is_empty(), "{pushed}");
}

/// A branch that is not on GitHub has no PR made of it: sync says how to push it.
#[test]
fn review_sync_on_a_branch_not_on_github_says_to_push_it() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    comment_with_base(&ctx, None);
    let github = github_at_head(&ctx);
    *github.has_pr.borrow_mut() = false;
    github.branches.borrow_mut().clear();

    let error = review_cli_with_github(&ctx.dir, &["sync", "--create-pr"], "", Arc::clone(&github))
        .unwrap_err()
        .to_string();

    assert!(
        error.contains(
            "Your local branch feature is not on GitHub. To sync a PR to GitHub, your local \
             branch must be on exactly the same commit as the remote branch. To get there: git \
             push -u origin feature"
        ),
        "{error}"
    );
    assert!(github.created.borrow().is_empty());
    assert!(github.posted.borrow().is_empty());
}

/// The command to push a branch names its push remote.
#[test]
fn the_command_to_push_a_branch_names_its_push_remote() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    comment_with_base(&ctx, None);
    run(
        &ctx.dir,
        &["git", "config", "branch.feature.pushRemote", "fork"],
    );
    let github = github_at_head(&ctx);
    *github.has_pr.borrow_mut() = false;
    github.branches.borrow_mut().clear();

    let error = review_cli_with_github(&ctx.dir, &["sync", "--create-pr"], "", Arc::clone(&github))
        .unwrap_err()
        .to_string();

    assert!(error.contains("git push -u fork feature"), "{error}");
}

/// `O s` says how to push a branch that is not on GitHub before asking whether to create a PR.
#[test]
fn os_on_a_branch_not_on_github_says_to_push_it_without_asking() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    comment_with_base(&ctx, None);
    let github = github_at_head(&ctx);
    *github.has_pr.borrow_mut() = false;
    github.branches.borrow_mut().clear();
    let mut app = init_app(&mut ctx);
    app.state.github = Arc::clone(&github) as Arc<dyn GitHub>;

    ctx.update(&mut app, keys("Os"));

    let screen = super::pr::screen_text(&ctx);
    assert!(screen.contains("feature is not on GitHub"), "{screen}");
    assert!(!screen.contains("draft PR title"), "{screen}");
}

/// Sync doesn't move the branch: one behind GitHub's PR is refused, saying how to bring in
/// GitHub's commits.
#[test]
fn review_sync_on_a_branch_behind_its_pr_says_to_check_the_pr_out() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    comment_with_base(&ctx, None);
    commit(&ctx.dir, "more.txt", "more\n");
    let githubs = run(&ctx.dir, &["git", "rev-parse", "feature"]);
    run(&ctx.dir, &["git", "reset", "--hard", "HEAD~1"]);
    let before = run(&ctx.dir, &["git", "rev-parse", "feature"]);
    let github = Arc::new(FakeGitHub::new(
        run(&ctx.dir, &["git", "rev-parse", "main"]).trim(),
        githubs.trim(),
    ));

    let error = review_cli_with_github(&ctx.dir, &["sync"], "", Arc::clone(&github))
        .unwrap_err()
        .to_string();

    assert!(
        error.contains(
            "Your local branch feature is 1 commit behind GitHub's PR #7. To sync a PR to \
             GitHub, your local branch must be on exactly the same commit as the remote branch. \
             To get there: gh pr checkout 7"
        ),
        "{error}"
    );
    assert_eq!(run(&ctx.dir, &["git", "rev-parse", "feature"]), before);
    assert!(github.posted.borrow().is_empty());
}

/// `O O` on a branch behind its GitHub PR says so, with how to bring in GitHub's commits, and
/// opens the PR only if told to.
#[test]
fn oo_on_a_branch_behind_its_pr_asks_before_opening() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    commit(&ctx.dir, "more.txt", "more\n");
    let githubs = run(&ctx.dir, &["git", "rev-parse", "feature"]);
    run(&ctx.dir, &["git", "reset", "--hard", "HEAD~1"]);
    let main = run(&ctx.dir, &["git", "rev-parse", "main"]);
    let github = || Arc::new(FakeGitHub::new(main.trim(), githubs.trim()));
    let mut app = init_app(&mut ctx);
    app.state.github = github();

    ctx.update(&mut app, keys("OO"));
    let screen = super::pr::screen_text(&ctx);
    assert!(
        screen.contains(
            "Your local branch feature is 1 commit behind GitHub's PR #7. To bring it in: gh pr \
             checkout 7. Open your local branch anyway? [y/n]"
        ),
        "{screen}"
    );

    let mut app = init_app(&mut ctx);
    app.state.github = github();
    ctx.update(&mut app, keys("OOn"));
    assert!(!ctx.redact_buffer().contains("added: added.txt"));

    let mut app = init_app(&mut ctx);
    app.state.github = github();
    ctx.update(&mut app, keys("OOy"));
    let screen = ctx.redact_buffer();
    assert!(screen.contains("added: added.txt"), "{screen}");
}

/// A branch rebased onto a newer base since its PR was pushed says it is on a newer base with
/// the same commits, likely rebased locally and not yet pushed.
#[test]
fn oo_on_a_branch_rebased_since_its_pr_says_so() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let githubs = run(&ctx.dir, &["git", "rev-parse", "feature"]);
    run(&ctx.dir, &["git", "rebase", "-q", "main"]);
    let mut app = init_app(&mut ctx);
    app.state.github = Arc::new(FakeGitHub::new(
        run(&ctx.dir, &["git", "rev-parse", "main"]).trim(),
        githubs.trim(),
    ));

    ctx.update(&mut app, keys("OO"));

    let screen = super::pr::screen_text(&ctx);
    assert!(
        screen.contains(
            "Your local branch feature is on a newer main than GitHub's PR #7 (same 2 commits"
        ),
        "{screen}"
    );
    assert!(
        screen
            .contains("likely rebased locally and not yet pushed. Open your local branch anyway?"),
        "{screen}"
    );
}

/// When GitHub's PR was rebased onto a newer base and merged (as after a parent PR in a stack
/// squash-merges), `O O` on the stale local branch says the PR is merged and that GitHub's PR is
/// on a newer base, rather than claiming the local branch was rebased.
#[test]
fn oo_on_a_stale_branch_whose_github_pr_was_rebased_and_merged_says_so() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let stale_local = run(&ctx.dir, &["git", "rev-parse", "feature"]);

    // Advance `main` with a squash-like commit, then rebase `feature` onto it to form GitHub's PR.
    run(&ctx.dir, &["git", "checkout", "main"]);
    commit(&ctx.dir, "parent.txt", "parent\n");
    let new_main = run(&ctx.dir, &["git", "rev-parse", "main"]);
    run(&ctx.dir, &["git", "checkout", "feature"]);
    run(&ctx.dir, &["git", "rebase", "-q", "main"]);
    let rebased_github = run(&ctx.dir, &["git", "rev-parse", "feature"]);

    // Move local `feature` back to the stale un-rebased commit.
    run(
        &ctx.dir,
        &["git", "reset", "-q", "--hard", stale_local.trim()],
    );

    // Open PR: reports that GitHub's PR is on a newer main.
    let github = Arc::new(FakeGitHub::new(new_main.trim(), rebased_github.trim()));
    let mut app = init_app(&mut ctx);
    app.state.github = Arc::clone(&github) as Arc<dyn GitHub>;
    ctx.update(&mut app, keys("OO"));

    let screen = super::pr::screen_text(&ctx);
    assert!(
        screen.contains(
            "GitHub's PR #7 is on a newer main than your local branch feature (same 2 commits"
        ),
        "{screen}"
    );
    assert!(
        screen.contains("GitHub's PR was likely rebased onto main. Open your local branch anyway?"),
        "{screen}"
    );

    // Merged PR: leads with the PR being merged rather than rebase history.
    *github.state.borrow_mut() = crate::pr::github::PrState::Merged;
    let mut app = init_app(&mut ctx);
    app.state.github = Arc::clone(&github) as Arc<dyn GitHub>;
    ctx.update(&mut app, keys("OO"));

    let screen = super::pr::screen_text(&ctx);
    assert!(
        screen.contains(
            "PR #7 is already merged; your local branch feature hasn't been updated. Open your \
             local branch anyway? [y/n]"
        ),
        "{screen}"
    );
}

/// A branch rebased onto a newer base since its PR was pushed opens with only the branch's
/// commits, as GitHub will show it once the branch is pushed, rather than with the base's new
/// commits: GitHub's saved base goes with GitHub's head, not the branch's.
#[test]
fn oo_on_a_branch_rebased_onto_a_newer_base_has_only_the_branchs_commits() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    run(&ctx.dir, &["git", "checkout", "main"]);
    run(
        &ctx.dir,
        &[
            "git",
            "commit",
            "--amend",
            "--no-edit",
            "--author",
            "Other Person <other@example.com>",
        ],
    );
    run(&ctx.dir, &["git", "checkout", "feature"]);
    let githubs_base = run(&ctx.dir, &["git", "rev-parse", "main~1"]);
    let githubs_head = run(&ctx.dir, &["git", "rev-parse", "feature"]);
    run(&ctx.dir, &["git", "rebase", "-q", "main"]);
    let mut app = init_app(&mut ctx);
    app.state.github = Arc::new(FakeGitHub::new(githubs_base.trim(), githubs_head.trim()));

    ctx.update(&mut app, keys("OOy"));

    let screen = ctx.redact_buffer();
    assert!(!screen.contains("Other Person"), "{screen}");
    assert!(screen.contains("added: added.txt"), "{screen}");
    assert!(!screen.contains("main-only.txt"), "{screen}");
}

/// A branch and its GitHub PR that have each moved on are refused, saying how they stand, with no
/// command:the branch may have been rewritten, as by a rebase, or both may have new work.
#[test]
fn review_sync_on_a_branch_diverged_from_its_pr_suggests_no_command() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    comment_with_base(&ctx, None);
    commit(&ctx.dir, "theirs.txt", "theirs\n");
    let githubs = run(&ctx.dir, &["git", "rev-parse", "feature"]);
    run(&ctx.dir, &["git", "reset", "--hard", "HEAD~1"]);
    commit(&ctx.dir, "mine.txt", "mine\n");
    let github = Arc::new(FakeGitHub::new(
        run(&ctx.dir, &["git", "rev-parse", "main"]).trim(),
        githubs.trim(),
    ));

    let error = review_cli_with_github(&ctx.dir, &["sync"], "", Arc::clone(&github))
        .unwrap_err()
        .to_string();

    // Whether to rebase or merge, or to force a rewrite onto GitHub, is the user's to judge: no
    // command is safe to suggest.
    assert!(
        error.contains("diverged after ") && error.contains("(1 commit here vs 1 there)."),
        "{error}"
    );
    assert!(!error.contains("To get there"), "{error}");
}

/// A PR whose head on GitHub is a commit this repository doesn't have is refused, saying to
/// fetch it.
#[test]
fn oo_on_a_pr_at_a_commit_not_here_says_to_fetch() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let mut app = init_app(&mut ctx);
    app.state.github = Arc::new(FakeGitHub::new(
        run(&ctx.dir, &["git", "rev-parse", "main"]).trim(),
        &"1".repeat(40),
    ));

    ctx.update(&mut app, keys("OO"));

    let screen = super::pr::screen_text(&ctx);
    assert!(
        screen.contains("To get there: git fetch origin"),
        "{screen}"
    );
}

/// A PR whose base on GitHub is a commit this repository doesn't have is refused, saying to
/// fetch it.
#[test]
fn oo_on_a_pr_whose_base_is_not_here_says_to_fetch() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let mut app = init_app(&mut ctx);
    app.state.github = Arc::new(FakeGitHub::new(
        &"1".repeat(40),
        run(&ctx.dir, &["git", "rev-parse", "feature"]).trim(),
    ));

    ctx.update(&mut app, keys("OO"));

    let screen = super::pr::screen_text(&ctx);
    assert!(
        screen.contains("To get there: git fetch origin"),
        "{screen}"
    );
}

/// A thread GitHub doesn't add is not posted: `O s` says so, and the comment stays a draft.
#[test]
fn os_says_so_when_github_does_not_add_a_thread_and_keeps_it_a_draft() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let github = github_at_head(&ctx);
    *github.refuses_threads.borrow_mut() = true;
    let mut app = init_app(&mut ctx);
    app.state.github = Arc::clone(&github) as Arc<dyn GitHub>;
    ctx.update(&mut app, keys("OO/new<enter>ihello<ctrl+s>"));

    ctx.update(&mut app, keys("Os"));

    let screen = ctx.redact_buffer();
    assert!(screen.contains("Couldn't add the thread"), "{screen}");
    assert!(!screen.contains("Posted"), "{screen}");
    let file = review_file(&ctx);
    assert_eq!(file["threads"][0]["comments"][0]["body"], "hello", "{file}");
    let reviews = file["reviews"].as_array().unwrap();
    assert!(reviews.iter().any(|r| r["state"] == "draft"), "{file}");
}

/// Creating a PR on GitHub makes the branch visible to everyone who can see the repository, so
/// posting from a branch with no PR creates one only when told to.
#[test]
fn review_sync_on_a_branch_with_no_github_pr_needs_create_pr() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    comment_with_base(&ctx, None);
    let github = github_at_head(&ctx);
    *github.has_pr.borrow_mut() = false;

    let result = review_cli_with_github(&ctx.dir, &["sync"], "", Arc::clone(&github));

    let error = result.unwrap_err().to_string();
    assert!(error.contains("--create-pr"), "{error}");
    assert!(github.created.borrow().is_empty());
    assert!(github.posted.borrow().is_empty());
}

/// `O s` on a branch with no GitHub PR says it would create one, which everyone who can see the
/// repository sees, and does nothing unless told to.
#[test]
fn os_on_a_branch_with_no_github_pr_asks_before_creating_one() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    comment_with_base(&ctx, None);
    let github = github_at_head(&ctx);
    *github.has_pr.borrow_mut() = false;
    let mut app = init_app(&mut ctx);
    app.state.github = Arc::clone(&github) as Arc<dyn GitHub>;

    ctx.update(&mut app, keys("Os"));
    let screen = ctx.redact_buffer();
    assert!(
        screen.contains("No PR on GitHub — draft PR title:"),
        "{screen}"
    );

    let mut app = init_app(&mut ctx);
    app.state.github = Arc::clone(&github) as Arc<dyn GitHub>;
    ctx.update(&mut app, keys("Os<esc>"));
    assert!(github.created.borrow().is_empty());
    assert!(github.posted.borrow().is_empty());
}

/// `O s` with no draft comments and no PR on GitHub still offers to create a draft PR:
/// `O s <enter> <enter>` accepts the default title and empty body.
#[test]
fn os_with_no_draft_comments_prompts_for_title_and_body_and_creates_a_draft_pr() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let github = github_at_head(&ctx);
    *github.has_pr.borrow_mut() = false;
    let mut app = init_app(&mut ctx);
    app.state.github = Arc::clone(&github) as Arc<dyn GitHub>;

    ctx.update(&mut app, keys("Os"));
    let screen = ctx.redact_buffer();
    assert!(
        screen.contains("No PR on GitHub — draft PR title:") && screen.contains("Feature"),
        "{screen}"
    );

    let mut app = init_app(&mut ctx);
    app.state.github = Arc::clone(&github) as Arc<dyn GitHub>;
    ctx.update(&mut app, keys("Os<enter>"));
    let screen = ctx.redact_buffer();
    assert!(screen.contains("Draft PR body:"), "{screen}");

    let mut app = init_app(&mut ctx);
    app.state.github = Arc::clone(&github) as Arc<dyn GitHub>;
    ctx.update(&mut app, keys("Os<enter><enter>"));
    let screen = ctx.redact_buffer();
    assert!(screen.contains("Created draft PR"), "{screen}");
    assert_eq!(
        *github.created.borrow(),
        vec![CreatedPr {
            head: "feature".to_owned(),
            base: "main".to_owned(),
            title: "Feature".to_owned(),
            body: String::new(),
        }]
    );
    assert!(github.posted.borrow().is_empty());
}

/// `O s` on the screen of a PR not on GitHub, with no draft comments, creates the draft PR, and
/// the screen is then that PR's, with its Viewed checkboxes.
#[test]
fn os_on_a_prs_screen_with_no_draft_comments_creates_the_pr_and_shows_it() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let github = github_at_head(&ctx);
    *github.has_pr.borrow_mut() = false;
    let mut app = init_app(&mut ctx);
    app.state.github = Arc::clone(&github) as Arc<dyn GitHub>;

    ctx.update(&mut app, keys("OOOs<enter><enter>"));

    let screen = ctx.redact_buffer();
    assert!(screen.contains("Created draft PR"), "{screen}");
    assert!(screen.contains("#7"), "{screen}");
    assert!(screen.contains("[x] "), "{screen}");
}

/// The user can edit the prefilled title and enter a body at the `O s` prompts.
#[test]
fn os_uses_edited_title_and_body_when_creating_a_draft_pr() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let github = github_at_head(&ctx);
    *github.has_pr.borrow_mut() = false;
    let mut app = init_app(&mut ctx);
    app.state.github = Arc::clone(&github) as Arc<dyn GitHub>;

    ctx.update(
        &mut app,
        keys("Os<ctrl+u>My custom title<enter>Some details<enter>"),
    );

    assert_eq!(
        *github.created.borrow(),
        vec![CreatedPr {
            head: "feature".to_owned(),
            base: "main".to_owned(),
            title: "My custom title".to_owned(),
            body: "Some details".to_owned(),
        }]
    );
}

/// Clearing the PR title and pressing enter refuses to create a PR.
#[test]
fn os_rejects_empty_pr_title() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let github = github_at_head(&ctx);
    *github.has_pr.borrow_mut() = false;
    let mut app = init_app(&mut ctx);
    app.state.github = Arc::clone(&github) as Arc<dyn GitHub>;

    ctx.update(&mut app, keys("Os<ctrl+u><enter>"));

    let screen = ctx.redact_buffer();
    assert!(screen.contains("title can't be empty"), "{screen}");
    assert!(github.created.borrow().is_empty());
}

/// When a branch has a single commit, `O s` prefills that commit's subject as the PR title.
#[test]
fn os_prefills_single_commit_subject_as_default_pr_title() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    run(&ctx.dir, &["git", "checkout", "-b", "single", "main"]);
    std::fs::write(ctx.dir.join("one.txt"), "one\n").unwrap();
    run(&ctx.dir, &["git", "add", "one.txt"]);
    run(&ctx.dir, &["git", "commit", "-m", "Fix blank lines"]);
    let head = run(&ctx.dir, &["git", "rev-parse", "single"])
        .trim()
        .to_owned();
    let github = Arc::new(FakeGitHub::new(
        run(&ctx.dir, &["git", "rev-parse", "main"]).trim(),
        &head,
    ));
    github
        .branches
        .borrow_mut()
        .insert("single".to_owned(), head);
    *github.has_pr.borrow_mut() = false;
    let mut app = init_app(&mut ctx);
    app.state.github = Arc::clone(&github) as Arc<dyn GitHub>;

    ctx.update(&mut app, keys("Os"));
    let screen = ctx.redact_buffer();
    assert!(
        screen.contains("No PR on GitHub — draft PR title:") && screen.contains("Fix blank lines"),
        "{screen}"
    );
}

/// When proposing a PR title from a multi-commit branch name, path prefixes are stripped,
/// separators become spaces (preserving issue keys like `ENG-123`), and the first letter is
/// capitalized.
#[test]
fn os_formats_branch_name_as_default_pr_title() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let cases = [
        ("dan/fix-blank-lines", "Fix blank lines"),
        ("dandavison/feat/fix_blank_lines", "Fix blank lines"),
        ("fix--blank__lines", "Fix blank lines"),
        ("dan/ENG-123-fix-GitHub-PR", "ENG-123 fix GitHub PR"),
        ("ENG-123", "ENG-123"),
        ("_leading_and_trailing_", "Leading and trailing"),
    ];
    let repo = std::rc::Rc::new(git2::Repository::open(&ctx.dir).unwrap());
    let base_oid = run(&ctx.dir, &["git", "rev-parse", "main"])
        .trim()
        .to_owned();
    let feature_oid = run(&ctx.dir, &["git", "rev-parse", "feature"])
        .trim()
        .to_owned();

    for (branch, expected) in cases {
        run(&ctx.dir, &["git", "branch", "-f", branch, "feature"]);
        let github = Arc::new(FakeGitHub::new(&base_oid, &feature_oid));
        *github.has_pr.borrow_mut() = false;
        let local = crate::pr::local::LocalBackend::new(
            std::rc::Rc::clone(&repo),
            github as Arc<dyn GitHub>,
            Some(branch.to_owned()),
            Some("main".to_owned()),
        )
        .unwrap();
        assert_eq!(
            local.default_pr_title().unwrap(),
            expected,
            "branch: {branch}"
        );
    }

    // Also verify the formatted title appears prefilled in the `O s` prompt.
    run(&ctx.dir, &["git", "checkout", "dan/fix-blank-lines"]);
    let github = Arc::new(FakeGitHub::new(&base_oid, &feature_oid));
    github
        .branches
        .borrow_mut()
        .insert("dan/fix-blank-lines".to_owned(), feature_oid);
    *github.has_pr.borrow_mut() = false;
    let mut app = init_app(&mut ctx);
    app.state.github = Arc::clone(&github) as Arc<dyn GitHub>;

    ctx.update(&mut app, keys("Os"));
    let screen = ctx.redact_buffer();
    assert!(
        screen.contains("No PR on GitHub — draft PR title:") && screen.contains("Fix blank lines"),
        "{screen}"
    );
}

/// Cancelling at the body prompt creates no PR.
#[test]
fn os_cancelling_at_body_prompt_creates_no_pr() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let github = github_at_head(&ctx);
    *github.has_pr.borrow_mut() = false;
    let mut app = init_app(&mut ctx);
    app.state.github = Arc::clone(&github) as Arc<dyn GitHub>;

    ctx.update(&mut app, keys("Os<enter><esc>"));

    assert!(github.created.borrow().is_empty());
}

/// `review sync --create-pr` with no draft comments creates a draft PR.
#[test]
fn review_sync_create_pr_with_no_draft_comments_creates_a_draft_pr() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let github = github_at_head(&ctx);
    *github.has_pr.borrow_mut() = false;

    let out = review_cli_with_github(&ctx.dir, &["sync", "--create-pr"], "", Arc::clone(&github))
        .unwrap();

    assert!(out.contains("Created draft PR"), "{out}");
    assert_eq!(github.created.borrow().len(), 1);
    assert!(github.posted.borrow().is_empty());
}

/// Uncommitted changes don't stop a sync that doesn't need to move the branch.
#[test]
fn syncing_a_branch_at_githubs_head_with_uncommitted_changes_posts() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    comment_with_base(&ctx, None);
    std::fs::write(ctx.dir.join("lines.txt"), "uncommitted\n").unwrap();
    let github = github_at_head(&ctx);

    review_cli_with_github(&ctx.dir, &["sync"], "", Arc::clone(&github)).unwrap();

    assert_eq!(github.posted.borrow().len(), 1);
}

/// o on the summary of a PR not on GitHub says so.
#[test]
fn o_on_the_summary_of_a_pr_not_on_github_says_so() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys("OOgg"));

    ctx.update(&mut app, keys("o"));

    assert!(
        ctx.redact_buffer().contains("This PR is not on GitHub"),
        "{}",
        ctx.redact_buffer()
    );
}

/// O o on a PR not on GitHub says so.
#[test]
fn o_o_on_a_pr_not_on_github_says_so() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys("OO/new<enter>"));

    ctx.update(&mut app, keys("Oo"));

    assert!(
        ctx.redact_buffer().contains("This PR is not on GitHub"),
        "{}",
        ctx.redact_buffer()
    );
}

/// Each comment is drawn, over comment-style, in the style of where it is: local-only, in the draft
/// review, in my pending review on GitHub, which says so, or in a submitted review.
#[test]
fn each_comment_is_drawn_in_the_style_of_where_it_is() {
    use crate::style::Color;
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    super::pr::with_options(
        &mut ctx,
        &[
            ("comment-local-only-style", "magenta"),
            ("comment-draft-style", "yellow"),
            ("comment-pending-style", "cyan"),
            ("comment-submitted-style", "green"),
        ],
    );
    let comment = |line: &str, local: &str, body: &str| {
        let args = ["comment", "--path", "lines.txt", "--line", line, local];
        review_cli_with_input(&ctx.dir, &args, body).unwrap();
    };
    comment("1", "--local", "Local words");
    comment("2", "--draft", "Draft words");
    let github = github_at_head(&ctx);
    let side = Some((crate::pr::Side::New, 3));
    let mut pending = super::pr::thread("t2", side, false, &[("me", "Pending words")]);
    pending.comments[0].draft = true;
    pending.comments[0].submitted = false;
    *github.threads.borrow_mut() = vec![
        super::pr::thread("t1", side, false, &[("alice", "Submitted words")]),
        pending,
    ];
    let mut app = init_app(&mut ctx);
    app.state.github = Arc::clone(&github) as Arc<dyn GitHub>;

    ctx.update(&mut app, keys("OOgr"));

    let fg = |text: &str| super::pr::cell(&ctx, text, text.chars().next().unwrap()).fg;
    assert_eq!(fg("Local words"), Color::Magenta);
    assert_eq!(fg("Draft words"), Color::Yellow);
    assert_eq!(fg("Pending words"), Color::Cyan);
    assert_eq!(fg("Submitted words"), Color::Green);
    assert!(
        ctx.redact_buffer().contains("(pending)"),
        "{}",
        ctx.redact_buffer()
    );
}

/// The comment in the review file whose text is `body`.
fn stored_comment(ctx: &TestContext, body: &str) -> serde_json::Value {
    let file = review_file(ctx);
    file["threads"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|t| t["comments"].as_array().unwrap())
        .find(|c| c["body"] == body)
        .unwrap_or_else(|| panic!("no comment {body}: {file}"))
        .clone()
}

/// The id of the comment whose text is `body`, as the review command line takes it.
fn comment_id(ctx: &TestContext, body: &str) -> String {
    stored_comment(ctx, body)["id"].as_str().unwrap().to_owned()
}

/// A local-only comment is in no review, and sync never posts it.
#[test]
fn a_local_only_comment_is_never_posted() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    review_cli_with_input(
        &ctx.dir,
        &["comment", "--path", "lines.txt", "--line", "2", "--local"],
        "just between us",
    )
    .unwrap();
    let github = github_at_head(&ctx);

    review_cli_with_github(&ctx.dir, &["sync"], "", Arc::clone(&github)).unwrap();

    assert!(github.posted.borrow().is_empty());
    assert_eq!(
        stored_comment(&ctx, "just between us")["review"],
        serde_json::Value::Null
    );
    let show = &["show", "--format", "json"];
    let json = review_cli_with_github(&ctx.dir, show, "", Arc::clone(&github)).unwrap();
    let json: serde_json::Value = serde_json::from_str(&json).unwrap();
    let comment = &json["threads"][0]["comments"][0];
    assert_eq!(comment["local_only"], true, "{json}");
}

/// A reply in a thread whose first comment is local-only is local-only too, unless said.
#[test]
fn a_reply_in_a_local_only_thread_is_local_only_unless_said() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    review_cli_with_input(
        &ctx.dir,
        &["comment", "--path", "lines.txt", "--line", "2", "--local"],
        "just between us",
    )
    .unwrap();
    let thread = review_file(&ctx)["threads"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    review_cli_with_input(&ctx.dir, &["reply", &thread], "agreed").unwrap();
    review_cli_with_input(&ctx.dir, &["reply", &thread, "--draft"], "for GitHub").unwrap();

    assert_eq!(
        stored_comment(&ctx, "agreed")["review"],
        serde_json::Value::Null
    );
    assert_ne!(
        stored_comment(&ctx, "for GitHub")["review"],
        serde_json::Value::Null
    );
}

/// A comment moves between the draft review and local-only, and sync posts it only from the
/// draft review.
#[test]
fn review_move_moves_a_comment_between_the_draft_review_and_local_only() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    comment_with_base(&ctx, None);
    let id = comment_id(&ctx, "hello");
    let github = github_at_head(&ctx);

    review_cli_with_input(&ctx.dir, &["move", &id, "--local"], "").unwrap();
    review_cli_with_github(&ctx.dir, &["sync"], "", Arc::clone(&github)).unwrap();
    assert!(github.posted.borrow().is_empty());

    review_cli_with_github(&ctx.dir, &["move", &id, "--draft"], "", Arc::clone(&github)).unwrap();
    review_cli_with_github(&ctx.dir, &["sync"], "", Arc::clone(&github)).unwrap();
    assert_eq!(github.posted.borrow().len(), 1);
}

/// A draft reply in a thread whose first comment is local-only can't reach GitHub before its
/// thread: sync posts nothing, and says which reply it is.
#[test]
fn a_draft_reply_in_a_local_only_thread_blocks_sync() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    review_cli_with_input(
        &ctx.dir,
        &["comment", "--path", "lines.txt", "--line", "2", "--local"],
        "just between us",
    )
    .unwrap();
    let thread = review_file(&ctx)["threads"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    review_cli_with_input(&ctx.dir, &["reply", &thread, "--draft"], "for GitHub").unwrap();
    let github = github_at_head(&ctx);

    let error = review_cli_with_github(&ctx.dir, &["sync"], "", Arc::clone(&github))
        .unwrap_err()
        .to_string();

    assert!(error.contains("local-only"), "{error}");
    assert!(error.contains("for GitHub"), "{error}");
    assert!(github.posted.borrow().is_empty());
}

/// p on a comment moves it between the draft review and local-only, and the screen says which
/// it is in.
#[test]
fn p_moves_a_comment_to_local_only_and_back() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    comment_with_base(&ctx, None);
    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys("OO/hello<enter>"));

    ctx.update(&mut app, keys("p"));
    assert!(
        line_with(&ctx, "CI [").contains("local-only"),
        "{}",
        ctx.redact_buffer()
    );
    assert_eq!(
        stored_comment(&ctx, "hello")["review"],
        serde_json::Value::Null
    );

    ctx.update(&mut app, keys("p"));
    assert!(
        line_with(&ctx, "CI [").contains("draft"),
        "{}",
        ctx.redact_buffer()
    );
    assert_ne!(
        stored_comment(&ctx, "hello")["review"],
        serde_json::Value::Null
    );
}

/// A comment GitHub added, though its reply was lost, as when the network fails just after GitHub
/// has made the change, is not posted again by the next sync: it is found in the pending review.
#[test]
fn a_comment_whose_reply_from_github_was_lost_is_not_posted_twice() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let github = github_at_head(&ctx);
    comment_with_base(&ctx, None);
    *github.loses_replies.borrow_mut() = 1;

    review_cli_with_github(&ctx.dir, &["sync"], "", Arc::clone(&github)).unwrap_err();
    assert_eq!(github.posted.borrow().len(), 1);

    review_cli_with_github(&ctx.dir, &["sync"], "", Arc::clone(&github)).unwrap();

    assert_eq!(github.posted.borrow().len(), 1);
    let file = review_file(&ctx);
    let comments = file["threads"][0]["comments"].as_array().unwrap();
    assert_eq!(comments.len(), 1, "{file}");
    assert_eq!(comments[0]["github"], "new0_0", "{file}");
}

/// A comment a sync was posting when it stopped may be in the pending review on GitHub already. It
/// can't be edited, deleted or moved to local-only until a sync finishes: the next sync would not
/// find it there and would post it twice, or it would be left there.
#[test]
fn a_comment_a_stopped_sync_was_posting_cant_be_changed_until_a_sync_finishes() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let github = github_at_head(&ctx);
    comment_with_base(&ctx, None);
    *github.loses_replies.borrow_mut() = 1;
    review_cli_with_github(&ctx.dir, &["sync"], "", Arc::clone(&github)).unwrap_err();
    let id = comment_id(&ctx, "hello");

    for args in [
        vec!["edit", id.as_str()],
        vec!["delete", id.as_str()],
        vec!["move", id.as_str(), "--local"],
    ] {
        let error = review_cli_with_github(&ctx.dir, &args, "changed", Arc::clone(&github))
            .unwrap_err()
            .to_string();
        assert!(error.contains("sync again"), "{args:?}: {error}");
    }
    assert_ne!(
        stored_comment(&ctx, "hello")["review"],
        serde_json::Value::Null
    );

    review_cli_with_github(&ctx.dir, &["sync"], "", Arc::clone(&github)).unwrap();
    assert_eq!(github.posted.borrow().len(), 1);
}

/// A comment GitHub added though its reply was lost, and whose review I then submitted on GitHub,
/// is not posted again by the next sync: it is found among my comments, though no longer pending.
#[test]
fn a_comment_whose_reply_was_lost_is_not_posted_twice_once_its_review_is_submitted() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let github = github_at_head(&ctx);
    comment_with_base(&ctx, None);
    *github.loses_replies.borrow_mut() = 1;
    review_cli_with_github(&ctx.dir, &["sync"], "", Arc::clone(&github)).unwrap_err();
    assert_eq!(github.posted.borrow().len(), 1);

    // On GitHub, I submit the pending review.
    for comment in github
        .threads
        .borrow_mut()
        .iter_mut()
        .flat_map(|t| &mut t.comments)
    {
        comment.draft = false;
        comment.submitted = true;
    }
    *github.submitted_by_me.borrow_mut() = true;
    *github.pending.borrow_mut() = None;

    review_cli_with_github(&ctx.dir, &["sync"], "", Arc::clone(&github)).unwrap();

    assert_eq!(github.posted.borrow().len(), 1);
    // Nor is a pending review started, which would be left with nothing in it.
    assert_eq!(*github.reviews_started.borrow(), 1);
}

/// Of two identical draft comments on a line, one posted though its reply was lost, the other
/// is still posted: only a comment from an attempt that didn't finish is looked for.
#[test]
fn two_identical_drafts_are_both_posted_after_a_lost_reply() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let github = github_at_head(&ctx);
    comment_with_base(&ctx, None);
    comment_with_base(&ctx, None);
    *github.loses_replies.borrow_mut() = 1;

    review_cli_with_github(&ctx.dir, &["sync"], "", Arc::clone(&github)).unwrap_err();
    review_cli_with_github(&ctx.dir, &["sync"], "", Arc::clone(&github)).unwrap();

    let posted = github.posted.borrow();
    assert_eq!(posted.len(), 2, "{posted:?}");
    assert!(posted.iter().all(|(_, body)| body == "hello"), "{posted:?}");
}

/// Changing my comment in a submitted review changes what others see: the review command line
/// does it only when given --publish.
#[test]
fn review_edit_of_my_comment_in_a_submitted_review_needs_publish() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let github = github_at_head(&ctx);
    *github.submitted_by_me.borrow_mut() = true;
    *github.threads.borrow_mut() = vec![super::pr::thread(
        "t1",
        Some((crate::pr::Side::New, 2)),
        false,
        &[("me", "Why new?")],
    )];
    review_cli_with_github(&ctx.dir, &["sync"], "", Arc::clone(&github)).unwrap();

    let refused = review_cli_with_github(
        &ctx.dir,
        &["edit", "github-t1_0"],
        "Why new? really",
        Arc::clone(&github),
    );

    let error = refused.unwrap_err().to_string();
    assert!(error.contains("--publish"), "{error}");
    assert!(github.edited.borrow().is_empty());

    review_cli_with_github(
        &ctx.dir,
        &["edit", "github-t1_0", "--publish"],
        "Why new? really",
        Arc::clone(&github),
    )
    .unwrap();
    assert_eq!(
        *github.edited.borrow(),
        vec![("t1_0".to_owned(), "Why new? really".to_owned())]
    );
}

/// My comment was in my pending review when fetched, and I then submitted that review on
/// GitHub. The comment is now public, so editing it without --publish must be refused.
#[test]
fn editing_my_comment_whose_review_was_submitted_on_github_since_the_fetch_needs_publish() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let github = github_at_head(&ctx);
    let mut t = super::pr::thread(
        "t1",
        Some((crate::pr::Side::New, 2)),
        false,
        &[("me", "Why new?")],
    );
    t.comments[0].draft = true;
    t.comments[0].submitted = false;
    *github.threads.borrow_mut() = vec![t];
    review_cli_with_github(&ctx.dir, &["sync"], "", Arc::clone(&github)).unwrap();

    // On GitHub, I submit the pending review. delta has not fetched since.
    github.threads.borrow_mut()[0].comments[0].draft = false;
    github.threads.borrow_mut()[0].comments[0].submitted = true;
    *github.submitted_by_me.borrow_mut() = true;
    *github.pending.borrow_mut() = None;

    let result = review_cli_with_github(
        &ctx.dir,
        &["edit", "github-t1_0"],
        "Why new? really",
        Arc::clone(&github),
    );
    assert!(
        result.is_err() && github.edited.borrow().is_empty(),
        "edited a now-public comment without --publish: {:?}",
        github.edited.borrow()
    );
}

/// I edited my pending comment on GitHub after delta last fetched. Editing it in delta
/// from the stale copy must not silently overwrite the edit made on GitHub.
#[test]
fn editing_my_comment_from_a_copy_older_than_github_is_refused() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let github = github_at_head(&ctx);
    let mut t = super::pr::thread(
        "t1",
        Some((crate::pr::Side::New, 2)),
        false,
        &[("me", "Why new?")],
    );
    t.comments[0].draft = true;
    t.comments[0].submitted = false;
    *github.threads.borrow_mut() = vec![t];
    review_cli_with_github(&ctx.dir, &["sync"], "", Arc::clone(&github)).unwrap();

    // On GitHub, I edit the comment. delta has not fetched since.
    github.threads.borrow_mut()[0].comments[0].body = "Why new? (edited on GitHub)".to_owned();

    let result = review_cli_with_github(
        &ctx.dir,
        &["edit", "github-t1_0"],
        "Why new? edited in delta",
        Arc::clone(&github),
    );
    assert!(
        result.is_err() && github.edited.borrow().is_empty(),
        "overwrote an edit made on GitHub since the last fetch: {:?}",
        github.edited.borrow()
    );
}

/// My reply was in my pending review when fetched, and I then submitted that review on GitHub.
/// The reply is now public, so deleting it without --publish must be refused.
#[test]
fn deleting_my_reply_whose_review_was_submitted_on_github_since_the_fetch_needs_publish() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let github = github_at_head(&ctx);
    let mut t = super::pr::thread(
        "t1",
        Some((crate::pr::Side::New, 2)),
        false,
        &[("me", "Why new?"), ("me", "And more")],
    );
    for comment in &mut t.comments {
        comment.draft = true;
        comment.submitted = false;
    }
    *github.threads.borrow_mut() = vec![t];
    review_cli_with_github(&ctx.dir, &["sync"], "", Arc::clone(&github)).unwrap();

    // On GitHub, I submit the pending review. delta has not fetched since.
    for comment in &mut github.threads.borrow_mut()[0].comments {
        comment.draft = false;
        comment.submitted = true;
    }
    *github.submitted_by_me.borrow_mut() = true;
    *github.pending.borrow_mut() = None;

    let result = review_cli_with_github(
        &ctx.dir,
        &["delete", "github-t1_1"],
        "",
        Arc::clone(&github),
    );
    assert!(
        result.is_err() && github.deleted.borrow().is_empty(),
        "deleted a now-public comment without --publish: {:?}",
        github.deleted.borrow()
    );
}

/// Sync never pushes: a branch with commits GitHub's PR doesn't have is refused, with nothing
/// pushed or posted.
#[test]
fn review_sync_with_commits_github_doesnt_have_refuses_and_pushes_nothing() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    run(&ctx.dir, &["git", "push", "-u", "origin", "feature"]);
    let pushed = run(&ctx.remote_dir, &["git", "rev-parse", "feature"]);
    let github = github_at_head(&ctx);
    comment_with_base(&ctx, None);
    commit(&ctx.dir, "added.txt", "added\nmore\n");

    let result = review_cli_with_github(&ctx.dir, &["sync"], "", Arc::clone(&github));

    let error = result.unwrap_err().to_string();
    assert!(
        error.contains(
            "Your local branch feature has 1 commit that GitHub's PR #7 doesn't. To sync a PR \
             to GitHub, your local branch must be on exactly the same commit as the remote \
             branch. To get there: git push origin feature"
        ),
        "{error}"
    );
    assert_eq!(
        run(&ctx.remote_dir, &["git", "rev-parse", "feature"]),
        pushed
    );
    assert!(github.posted.borrow().is_empty());
}

/// When gitu can't yet open a branch's PR, it says how to see the drafts, which are kept.
#[test]
fn a_pr_not_handled_yet_says_how_to_see_its_drafts() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let github = github_at_head(&ctx);
    review_cli_with_github(
        &ctx.dir,
        &["comment", "--path", "lines.txt", "--line", "2"],
        "hello",
        Arc::clone(&github),
    )
    .unwrap();
    *github.has_pr.borrow_mut() = false;

    let error = review_cli_with_github(&ctx.dir, &["show"], "", Arc::clone(&github))
        .unwrap_err()
        .to_string();

    assert!(error.contains("no longer has open"), "{error}");
    assert!(
        error.contains("delta tui threads show --head feature --base main"),
        "{error}"
    );
}

/// With more than one local PR for a branch, gitu says how to see each one's drafts.
#[test]
fn two_local_prs_for_a_branch_say_how_to_see_each_ones_drafts() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    run(&ctx.dir, &["git", "branch", "release", "main"]);
    comment_with_base(&ctx, None);
    comment_with_base(&ctx, Some("release"));

    let error = review_cli_with_input(&ctx.dir, &["show"], "")
        .unwrap_err()
        .to_string();

    assert!(
        error.contains("delta tui threads show --head feature --base main"),
        "{error}"
    );
    assert!(
        error.contains("delta tui threads show --head feature --base release"),
        "{error}"
    );
}

#[test]
fn review_sync_refuses_when_githubs_head_is_not_the_branchs() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys("OO/new<enter>ihello<ctrl+s>"));
    let main = run(&ctx.dir, &["git", "rev-parse", "main"]);
    let github = Arc::new(FakeGitHub::new(main.trim(), &"0".repeat(40)));

    let result = review_cli_with_github(&ctx.dir, &["sync"], "", Arc::clone(&github));

    let error = result.unwrap_err().to_string();
    assert!(
        error.contains("Your local repository doesn't have commit 0000000, which GitHub's PR #7"),
        "{error}"
    );
    assert!(github.posted.borrow().is_empty());
    assert_eq!(review_file(&ctx)["reviews"][0]["state"], "draft");
}

#[test]
fn os_posts_the_review() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let github = github_at_head(&ctx);
    let mut app = init_app(&mut ctx);
    app.state.github = Arc::clone(&github) as Arc<dyn GitHub>;
    ctx.update(&mut app, keys("OO/new<enter>ihello<ctrl+s>"));

    ctx.update(&mut app, keys("Os"));

    assert_eq!(github.posted.borrow().len(), 1);
    let screen = ctx.redact_buffer();
    assert!(screen.contains("Posted 1 thread"), "{screen}");
    // Fetched back from GitHub, where it is in my pending review, by my GitHub login.
    assert!(!screen.contains("CI ["), "{screen}");
    assert!(!line_with(&ctx, "me [").contains("draft"), "{screen}");
}

#[test]
fn review_sync_refuses_when_the_github_prs_base_is_not_the_local_prs() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys("OO/new<enter>ihello<ctrl+s>"));
    let github = github_at_head(&ctx);
    *github.base_ref.borrow_mut() = "release".to_owned();

    let result = review_cli_with_github(
        &ctx.dir,
        &["sync", "--base", "main"],
        "",
        Arc::clone(&github),
    );

    let error = result.unwrap_err().to_string();
    assert!(error.contains("is into release, not main"), "{error}");
    assert!(github.posted.borrow().is_empty());
}

#[test]
fn the_base_is_the_github_prs_base() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    run(&ctx.dir, &["git", "branch", "release", "main"]);
    let github = github_at_head(&ctx);
    *github.base_ref.borrow_mut() = "release".to_owned();

    let markdown = review_cli_with_github(&ctx.dir, &["show"], "", github).unwrap();

    assert!(
        markdown.starts_with("# Review of feature into release\n"),
        "{markdown}"
    );
}

#[test]
fn without_a_github_pr_the_base_is_githubs_default_branch() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    run(&ctx.dir, &["git", "branch", "trunk", "main"]);
    let github = Arc::new(FakeGitHub::new("", ""));
    *github.has_pr.borrow_mut() = false;
    *github.default_branch.borrow_mut() = "trunk".to_owned();

    let markdown = review_cli_with_github(&ctx.dir, &["show"], "", github).unwrap();

    assert!(
        markdown.starts_with("# Review of feature into trunk\n"),
        "{markdown}"
    );
}

#[test]
fn when_gh_fails_the_base_must_be_given() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    // Rename `main` to a non-default name and remove origin so local default-branch resolution has
    // nothing to fall back to.
    run(&ctx.dir, &["git", "branch", "-m", "main", "trunk"]);
    run(&ctx.dir, &["git", "remote", "remove", "origin"]);
    let github = Arc::new(FakeGitHub::new("", ""));
    *github.fails.borrow_mut() = true;

    let error = review_cli_with_github(&ctx.dir, &["show"], "", Arc::clone(&github))
        .unwrap_err()
        .to_string();
    let given = review_cli_with_github(&ctx.dir, &["show", "--base", "trunk"], "", github);

    assert!(error.contains("--base"), "{error}");
    assert!(
        error.contains("error connecting to api.github.com"),
        "{error}"
    );
    assert!(
        given
            .unwrap()
            .starts_with("# Review of feature into trunk\n")
    );
}

#[test]
fn fetching_a_thread_whose_commit_is_not_in_the_repository_is_an_error() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let main = run(&ctx.dir, &["git", "rev-parse", "main"]);
    let github = Arc::new(FakeGitHub::new(main.trim(), &"0".repeat(40)));
    *github.threads.borrow_mut() = vec![super::pr::thread(
        "t1",
        Some((crate::pr::Side::New, 2)),
        false,
        &[("alice", "Why new?")],
    )];

    let result = review_cli_with_github(&ctx.dir, &["fetch"], "", github);

    let error = result.unwrap_err().to_string();
    assert!(error.contains("is not in the repository"), "{error}");
}

/// Every comment GitHub gives is in one of the reviews it lists. One that is not would be lost
/// from the local copy, so fetching it is an error.
#[test]
fn fetching_a_comment_in_no_review_is_an_error() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let github = github_at_head(&ctx);
    *github.threads.borrow_mut() = vec![super::pr::thread(
        "t1",
        Some((crate::pr::Side::New, 2)),
        false,
        &[("alice", "Why new?")],
    )];
    *github.unreviewed.borrow_mut() = vec!["t1_0".to_owned()];

    let result = review_cli_with_github(&ctx.dir, &["fetch"], "", github);

    let error = result.unwrap_err().to_string();
    assert!(error.contains("t1_0"), "{error}");
    assert!(error.contains("in no review"), "{error}");
}

/// A thread on a file that is not in the PR's diff has nowhere to be shown, so the screen says
/// it is not shown.
#[test]
fn a_thread_on_a_file_not_in_the_diff_is_said_not_to_be_shown() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    review_cli_with_input(
        &ctx.dir,
        &["comment", "--path", "added.txt", "--line", "1"],
        "hello",
    )
    .unwrap();
    let mut file = review_file(&ctx);
    file["threads"][0]["anchor"]["path"] = "elsewhere.txt".into();
    fs::write(
        review_file_path(&ctx),
        serde_json::to_string_pretty(&file).unwrap(),
    )
    .unwrap();
    let mut app = init_app(&mut ctx);

    ctx.update(&mut app, keys("OO"));

    let screen = ctx.redact_buffer();
    assert!(
        screen.contains("1 thread on elsewhere.txt is not shown"),
        "{screen}"
    );
}

/// A pending review on GitHub with no comments has no threads to show it by, so the PR's summary
/// says it is there.
#[test]
fn the_summary_shows_a_pending_review_on_github_with_no_comments() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let github = github_at_head(&ctx);
    *github.pending.borrow_mut() = Some("R1".to_owned());
    review_cli_with_github(&ctx.dir, &["fetch"], "", Arc::clone(&github)).unwrap();
    let mut app = init_app(&mut ctx);
    app.state.github = github;

    ctx.update(&mut app, keys("OO"));

    let screen = ctx.redact_buffer();
    // The summary, which wraps onto the rows under it before the blank row after it.
    let summary = screen
        .lines()
        .map(|line| line.trim_end_matches('|').trim())
        .take_while(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        summary.contains("pending review on GitHub with no comments"),
        "{screen}"
    );
    assert!(!screen.contains("won't post"), "{screen}");
}

/// Sync adds the draft comments to the user's pending review on GitHub, whoever started it.
#[test]
fn review_sync_adds_to_a_pending_review_it_did_not_start() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let github = github_at_head(&ctx);
    *github.pending.borrow_mut() = Some("R1".to_owned());
    review_cli_with_input(
        &ctx.dir,
        &["comment", "--path", "lines.txt", "--line", "2"],
        "hello",
    )
    .unwrap();

    review_cli_with_github(&ctx.dir, &["sync"], "", Arc::clone(&github)).unwrap();

    assert_eq!(*github.reviews_started.borrow(), 0);
    assert_eq!(
        *github.posted.borrow(),
        vec![("R1 lines.txt:(New, 2)".to_owned(), "hello".to_owned())]
    );
}

/// With no draft comments and no PR on GitHub, there is nothing to sync.
#[test]
fn review_sync_with_nothing_to_post_and_no_github_pr_is_an_error() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let github = github_at_head(&ctx);
    *github.has_pr.borrow_mut() = false;

    let result = review_cli_with_github(&ctx.dir, &["sync"], "", Arc::clone(&github));

    let error = result.unwrap_err().to_string();
    assert!(error.contains("Nothing to sync"), "{error}");
    assert!(github.created.borrow().is_empty());
}

/// A repository whose `main` is behind `origin/main`, with `feature` branched from
/// `origin/main` and pushed: `main` lacks `upstream.txt`, which is on `origin/main`, and
/// `feature` adds `feature.txt`.
fn setup_stale_main(ctx: &mut TestContext) {
    ctx.debug = false;
    commit(&ctx.dir, "upstream.txt", "upstream\n");
    run(&ctx.dir, &["git", "push", "origin", "main"]);
    run(&ctx.dir, &["git", "reset", "--hard", "HEAD~1"]);
    run(
        &ctx.dir,
        &["git", "checkout", "-b", "feature", "origin/main"],
    );
    commit(&ctx.dir, "feature.txt", "feature\n");
    run(&ctx.dir, &["git", "push", "-u", "origin", "feature"]);
}

/// The PR's base is where its base branch is on the remote when the local branch is behind it,
/// as it often is: the PR's diff has only the branch's own changes.
#[test]
fn oo_with_main_behind_origin_main_diffs_against_origin_main() {
    let mut ctx = setup_clone!();
    setup_stale_main(&mut ctx);
    let mut app = init_app(&mut ctx);

    ctx.update(&mut app, keys("OO"));

    let screen = ctx.redact_buffer();
    assert!(screen.contains("feature.txt"), "{screen}");
    assert!(!screen.contains("upstream.txt"), "{screen}");
}

/// When the local base branch and the remote's have each moved on, which the PR is into can't
/// be told, so opening it is an error.
#[test]
fn oo_with_main_and_origin_main_diverged_is_an_error() {
    let mut ctx = setup_clone!();
    setup_stale_main(&mut ctx);
    run(&ctx.dir, &["git", "checkout", "main"]);
    commit(&ctx.dir, "local-only.txt", "local\n");
    run(&ctx.dir, &["git", "checkout", "feature"]);
    let mut app = init_app(&mut ctx);

    ctx.update(&mut app, keys("OO"));

    let screen = ctx.redact_buffer();
    assert!(screen.contains("have diverged"), "{screen}");
    assert!(!screen.contains("added: feature.txt"), "{screen}");
}

/// When the branch has a PR on GitHub, its diff is GitHub's, from where GitHub has its base,
/// though the base here has moved on, which it says.
#[test]
fn oo_branched_from_elsewhere_than_on_github_shows_githubs_diff_saying_so() {
    let mut ctx = setup_clone!();
    setup_stale_main(&mut ctx);
    let stale = run(&ctx.dir, &["git", "rev-parse", "main"]);
    let feature = run(&ctx.dir, &["git", "rev-parse", "feature"]);
    let mut app = init_app(&mut ctx);
    app.state.github = Arc::new(FakeGitHub::new(stale.trim(), feature.trim()));

    ctx.update(&mut app, keys("OO"));

    let screen = ctx.redact_buffer();
    assert!(screen.contains("GitHub's PR #7 includes"), "{screen}");
    assert!(screen.contains("upstream.txt"), "{screen}");
}

/// GitHub's base for a PR is where the base branch was when the PR was last updated, which the
/// base branch has moved on from since: the PR still branched from where GitHub has it, and opens.
#[test]
fn oo_when_main_has_moved_on_since_the_pr_was_updated_opens_it() {
    let mut ctx = setup_clone!();
    setup_stale_main(&mut ctx);
    let githubs_base = run(&ctx.dir, &["git", "rev-parse", "origin/main"]);
    let feature = run(&ctx.dir, &["git", "rev-parse", "feature"]);
    run(&ctx.dir, &["git", "checkout", "main"]);
    run(&ctx.dir, &["git", "reset", "--hard", "origin/main"]);
    commit(&ctx.dir, "later.txt", "later\n");
    run(&ctx.dir, &["git", "push", "origin", "main"]);
    run(&ctx.dir, &["git", "checkout", "feature"]);
    let github = FakeGitHub::new(githubs_base.trim(), feature.trim());
    *github.commits.borrow_mut() = 1;
    let mut app = init_app(&mut ctx);
    app.state.github = Arc::new(github);

    ctx.update(&mut app, keys("OO"));

    let screen = ctx.redact_buffer();
    assert!(screen.contains("added: feature.txt"), "{screen}");
    assert!(!screen.contains("later.txt"), "{screen}");
}

/// A base behind GitHub's doesn't matter to a PR on GitHub, whose diff is from where GitHub has
/// its base: it opens.
#[test]
fn oo_with_a_base_behind_githubs_opens_the_pr_as_github_has_it() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    run(&ctx.dir, &["git", "checkout", "-b", "githubs-main", "main"]);
    commit(&ctx.dir, "newer.txt", "newer\n");
    let githubs_base = run(&ctx.dir, &["git", "rev-parse", "githubs-main"]);
    run(&ctx.dir, &["git", "checkout", "feature"]);
    let feature = run(&ctx.dir, &["git", "rev-parse", "feature"]);
    let mut app = init_app(&mut ctx);
    app.state.github = Arc::new(FakeGitHub::new(githubs_base.trim(), feature.trim()));

    ctx.update(&mut app, keys("OO"));

    let screen = ctx.redact_buffer();
    assert!(screen.contains("added: added.txt"), "{screen}");
}

/// When the branch is where GitHub has the PR's head, the local PR has the GitHub PR's commits,
/// as many as GitHub says.
#[test]
fn oo_with_a_commit_count_not_githubs_is_an_error() {
    let mut ctx = setup_clone!();
    setup_stale_main(&mut ctx);
    let base = run(&ctx.dir, &["git", "rev-parse", "origin/main"]);
    let feature = run(&ctx.dir, &["git", "rev-parse", "feature"]);
    let github = FakeGitHub::new(base.trim(), feature.trim());
    *github.commits.borrow_mut() = 26;
    let mut app = init_app(&mut ctx);
    app.state.github = Arc::new(github);

    ctx.update(&mut app, keys("OO"));

    let screen = ctx.redact_buffer();
    assert!(screen.contains("GitHub's PR has 26 commits"), "{screen}");
    assert!(!screen.contains("added: feature.txt"), "{screen}");
}

/// `setup`, with a commit on `feature` by another author.
pub(super) fn setup_two_authors(ctx: &mut TestContext) {
    setup(ctx);
    fs::write(ctx.dir.join("other.txt"), "other\n").unwrap();
    run(&ctx.dir, &["git", "add", "other.txt"]);
    run(
        &ctx.dir,
        &[
            "git",
            "commit",
            "-m",
            "add other.txt",
            "--author",
            "Other Person <other@example.com>",
        ],
    );
}

/// A PR whose commits are by more than one author may have a wrong base, so its authors are
/// listed, and it is opened only when the user says to go on.
#[test]
fn oo_with_commits_by_several_authors_asks_before_opening() {
    let mut ctx = setup_clone!();
    setup_two_authors(&mut ctx);
    let mut app = init_app(&mut ctx);

    ctx.update(&mut app, keys("OO"));

    let prompt = ctx.prompt_line();
    assert!(prompt.contains("Author Name"), "{prompt}");
    assert!(prompt.contains("Other Person"), "{prompt}");

    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys("OOn"));
    assert!(
        !ctx.redact_buffer().contains("added: other.txt"),
        "{}",
        ctx.redact_buffer()
    );

    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys("OOy"));
    assert!(
        ctx.redact_buffer().contains("added: other.txt"),
        "{}",
        ctx.redact_buffer()
    );
}

/// A branch behind GitHub's would be reviewed as it was, not as it is, so opening its PR says so,
/// with how to bring in GitHub's commits, and asks first.
#[test]
fn oo_on_a_branch_behind_its_branch_on_github_asks_before_opening() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    commit(&ctx.dir, "more.txt", "more\n");
    let githubs = run(&ctx.dir, &["git", "rev-parse", "feature"]);
    run(&ctx.dir, &["git", "reset", "--hard", "HEAD~1"]);
    let mut app = init_app(&mut ctx);
    let github = FakeGitHub::new("", "");
    *github.has_pr.borrow_mut() = false;
    github
        .branches
        .borrow_mut()
        .insert("feature".to_owned(), githubs.trim().to_owned());
    app.state.github = Arc::new(github);

    ctx.update(&mut app, keys("OO"));

    let screen = super::pr::screen_text(&ctx);
    assert!(
        screen.contains("Your local branch feature is 1 commit behind GitHub's feature."),
        "{screen}"
    );
    assert!(
        screen.contains("Open your local branch anyway? [y/n]"),
        "{screen}"
    );
    assert!(!screen.contains("added: added.txt"), "{screen}");
}

/// A branch whose remote branch is gone, as once it is deleted on GitHub, has no remote branch
/// to be behind, so its PR opens.
#[test]
fn oo_on_a_branch_whose_remote_branch_is_gone_opens_its_pr() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    run(&ctx.dir, &["git", "push", "-u", "origin", "feature"]);
    run(&ctx.dir, &["git", "push", "origin", "--delete", "feature"]);
    let mut app = init_app(&mut ctx);

    ctx.update(&mut app, keys("OO"));

    let screen = ctx.redact_buffer();
    assert!(screen.contains("added: added.txt"), "{screen}");
}

/// A branch with no commits since its base, as once it is merged, has nothing to review.
#[test]
fn oo_on_a_branch_with_no_commits_since_its_base_is_an_error() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    run(&ctx.dir, &["git", "checkout", "-b", "empty", "main"]);
    let mut app = init_app(&mut ctx);

    ctx.update(&mut app, keys("OO"));

    let screen = ctx.redact_buffer();
    assert!(
        screen.contains("No PR to review: empty has no commits since main"),
        "{screen}"
    );
}

/// Where the PR `feature` into `release` is recorded.
fn release_file_path(ctx: &TestContext) -> std::path::PathBuf {
    ctx.dir.join(".git/delta/review/feature...release.json")
}

/// A comment on `feature`, as the review command line writes it, into the base `base` if given.
fn comment_with_base(ctx: &TestContext, base: Option<&str>) {
    let mut args = vec!["comment", "--path", "lines.txt", "--line", "2"];
    if let Some(base) = base {
        args.extend(["--base", base]);
    }
    review_cli_with_input(&ctx.dir, &args, "hello").unwrap();
}

/// Opening the branch's PR when GitHub has one links the local PR to it: the link is recorded,
/// so that the local PR stays that GitHub PR's.
#[test]
fn oo_records_the_github_pr_it_links_to() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let github = github_at_head(&ctx);
    let mut app = init_app(&mut ctx);
    app.state.github = Arc::clone(&github) as Arc<dyn GitHub>;

    ctx.update(&mut app, keys("OOgr"));

    let file = review_file(&ctx);
    assert_eq!(file["github_pr"]["number"], 7, "{file}");
    assert_eq!(
        file["github_pr"]["url"], "https://github.com/o/r/pull/7",
        "{file}"
    );
}

/// A local PR made before its GitHub PR is linked to it once GitHub has it, keeping its drafts.
#[test]
fn oo_links_a_local_pr_made_before_its_github_pr() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    comment_with_base(&ctx, None);
    let github = github_at_head(&ctx);
    let mut app = init_app(&mut ctx);
    app.state.github = Arc::clone(&github) as Arc<dyn GitHub>;

    ctx.update(&mut app, keys("OOgr"));

    let file = review_file(&ctx);
    assert_eq!(file["github_pr"]["number"], 7, "{file}");
    assert!(
        ctx.redact_buffer().contains("hello"),
        "{}",
        ctx.redact_buffer()
    );
}

/// A local PR linked to a GitHub PR that GitHub no longer has open is not handled yet.
#[test]
fn oo_on_a_branch_whose_github_pr_is_no_longer_open_is_an_error() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let github = github_at_head(&ctx);
    let mut app = init_app(&mut ctx);
    app.state.github = Arc::clone(&github) as Arc<dyn GitHub>;
    ctx.update(&mut app, keys("OO"));
    *github.has_pr.borrow_mut() = false;

    let mut app = init_app(&mut ctx);
    app.state.github = Arc::clone(&github) as Arc<dyn GitHub>;
    ctx.update(&mut app, keys("OO"));

    let screen = ctx.redact_buffer();
    assert!(
        screen.contains("linked to #7, which GitHub no longer"),
        "{screen}"
    );
}

/// A local PR linked to one GitHub PR, when GitHub's PR for the branch is another, is not
/// handled yet.
#[test]
fn oo_on_a_branch_linked_to_another_github_pr_is_an_error() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let github = github_at_head(&ctx);
    let mut app = init_app(&mut ctx);
    app.state.github = Arc::clone(&github) as Arc<dyn GitHub>;
    ctx.update(&mut app, keys("OO"));
    let mut file = review_file(&ctx);
    file["github_pr"]["number"] = 8.into();
    fs::write(
        review_file_path(&ctx),
        serde_json::to_string_pretty(&file).unwrap(),
    )
    .unwrap();

    let mut app = init_app(&mut ctx);
    app.state.github = Arc::clone(&github) as Arc<dyn GitHub>;
    ctx.update(&mut app, keys("OO"));

    let screen = ctx.redact_buffer();
    assert!(
        screen.contains("linked to #8, but GitHub's PR for it is"),
        "{screen}"
    );
}

/// When GitHub's PR for the branch is into another base than its local PR, as once the PR is
/// retargeted, the local PR moves to GitHub's base, with its threads. A PR drawn as last stored
/// while GitHub was asked says so, and opens into the new base when opened again.
#[test]
fn oo_moves_a_local_pr_into_another_base_than_githubs_to_githubs_base() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    run(&ctx.dir, &["git", "branch", "release", "main"]);
    comment_with_base(&ctx, Some("release"));
    let github = github_at_head(&ctx);
    let mut app = init_app(&mut ctx);
    app.state.github = Arc::clone(&github) as Arc<dyn GitHub>;

    ctx.update(&mut app, keys("OOgr"));

    let screen = ctx.redact_buffer();
    assert!(
        screen.contains("local PR has moved from release to"),
        "{screen}"
    );
    assert!(!release_file_path(&ctx).exists());
    let file = review_file(&ctx);
    assert_eq!(file["threads"][0]["comments"][0]["body"], "hello", "{file}");

    let mut app = init_app(&mut ctx);
    app.state.github = Arc::clone(&github) as Arc<dyn GitHub>;
    ctx.update(&mut app, keys("OO"));

    let screen = ctx.redact_buffer();
    assert!(!screen.contains("moved from"), "{screen}");
    assert!(screen.contains("hello"), "{screen}");
}

/// A local PR that was already linked to a GitHub PR moves cleanly when that GitHub PR is
/// retargeted to another base, as when a stacked PR's parent merges: the first `O O` reports the
/// move rather than failing to read Viewed checkboxes, and the second opens into the new base.
#[test]
fn oo_moves_a_linked_pr_whose_github_pr_was_retargeted() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    run(&ctx.dir, &["git", "branch", "release", "main"]);
    let github = github_at_head(&ctx);
    *github.base_ref.borrow_mut() = "release".to_owned();

    // Open and link the PR against `release`, and record a local thread.
    let mut app = init_app(&mut ctx);
    app.state.github = Arc::clone(&github) as Arc<dyn GitHub>;
    ctx.update(&mut app, keys("OO"));
    comment_with_base(&ctx, Some("release"));
    assert!(release_file_path(&ctx).exists());

    // GitHub retargets the PR to `main`.
    *github.base_ref.borrow_mut() = "main".to_owned();

    let mut app = init_app(&mut ctx);
    app.state.github = Arc::clone(&github) as Arc<dyn GitHub>;
    ctx.update(&mut app, keys("OOgr"));

    let screen = ctx.redact_buffer();
    assert!(
        screen.contains("local PR has moved from release to"),
        "{screen}"
    );
    assert!(!release_file_path(&ctx).exists());
    let file = review_file(&ctx);
    assert_eq!(file["threads"][0]["comments"][0]["body"], "hello", "{file}");
    assert_eq!(file["github_pr"]["described"]["base_ref"], "main", "{file}");

    // Opening again succeeds into `main`, rather than rejecting the stale stored link.
    let mut app = init_app(&mut ctx);
    app.state.github = Arc::clone(&github) as Arc<dyn GitHub>;
    ctx.update(&mut app, keys("OO"));

    let screen = ctx.redact_buffer();
    assert!(!screen.contains("moved from"), "{screen}");
    assert!(!screen.contains("Couldn't open the PR"), "{screen}");
    assert!(screen.contains("hello"), "{screen}");
}

/// If a stored local PR file already has a stale `github_pr.described.base_ref` that disagrees
/// with the file's base, `O O` asks GitHub instead of refusing to open it.
#[test]
fn oo_recovers_from_a_stored_pr_whose_link_has_a_stale_base() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let github = github_at_head(&ctx);

    let mut app = init_app(&mut ctx);
    app.state.github = Arc::clone(&github) as Arc<dyn GitHub>;
    ctx.update(&mut app, keys("OO"));

    // Simulate a stored file whose recorded GitHub link still points to the old base.
    let mut file = review_file(&ctx);
    file["github_pr"]["described"]["base_ref"] = serde_json::json!("release");
    fs::write(
        review_file_path(&ctx),
        serde_json::to_string_pretty(&file).unwrap(),
    )
    .unwrap();

    let mut app = init_app(&mut ctx);
    app.state.github = Arc::clone(&github) as Arc<dyn GitHub>;
    ctx.update(&mut app, keys("OO"));

    let screen = ctx.redact_buffer();
    assert!(!screen.contains("Couldn't open the PR"), "{screen}");
    let file = review_file(&ctx);
    assert_eq!(file["github_pr"]["described"]["base_ref"], "main", "{file}");
}

/// The PR summary bar shows draft state, CI check status, merge conflicts, and review decision
/// when the PR is open, and omits them once the PR is merged.
#[test]
fn pr_summary_shows_draft_ci_conflicts_and_review_decision() {
    use crate::pr::github::{CheckState, MergeableState, PrState, ReviewDecision};

    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let github = github_at_head(&ctx);
    *github.is_draft.borrow_mut() = true;
    *github.checks.borrow_mut() = Some(CheckState::Failure);
    *github.mergeable.borrow_mut() = Some(MergeableState::Conflicting);
    *github.review_decision.borrow_mut() = Some(ReviewDecision::ChangesRequested);

    let mut app = init_app(&mut ctx);
    app.state.github = Arc::clone(&github) as Arc<dyn GitHub>;
    ctx.update(&mut app, keys("OO"));

    let screen = super::pr::screen_text(&ctx);
    assert!(
        screen.contains("#7 (draft) · 2 commits · CI ❌ · ⚠️ conflicts · ✗ changes requested"),
        "{screen}"
    );

    // Passing checks + approved + non-draft.
    *github.is_draft.borrow_mut() = false;
    *github.checks.borrow_mut() = Some(CheckState::Success);
    *github.mergeable.borrow_mut() = Some(MergeableState::Mergeable);
    *github.review_decision.borrow_mut() = Some(ReviewDecision::Approved);
    ctx.update(&mut app, keys("gr"));

    let screen = super::pr::screen_text(&ctx);
    assert!(
        screen.contains("#7 · 2 commits · CI ✅ · ✓ approved"),
        "{screen}"
    );
    assert!(!screen.contains("conflicts"), "{screen}");

    // Merged PR omits draft/CI/conflicts/review decision.
    *github.state.borrow_mut() = PrState::Merged;
    *github.is_draft.borrow_mut() = true;
    *github.checks.borrow_mut() = Some(CheckState::Pending);
    *github.mergeable.borrow_mut() = Some(MergeableState::Conflicting);
    ctx.update(&mut app, keys("gr"));

    let screen = super::pr::screen_text(&ctx);
    assert!(screen.contains("#7 (merged) · 2 commits"), "{screen}");
    assert!(!screen.contains("CI "), "{screen}");
    assert!(!screen.contains("conflicts"), "{screen}");
    assert!(!screen.contains("approved"), "{screen}");
}

/// Each PR status in the summary is drawn in its own color, with unicode indicators, on both the
/// PR screen and the status screen.
#[test]
fn pr_summary_colors_each_status_and_uses_unicode() {
    use crate::pr::github::{CheckState, MergeableState, PrState, ReviewDecision};
    use crate::style::Color;

    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let github = github_at_head(&ctx);
    *github.is_draft.borrow_mut() = true;
    *github.checks.borrow_mut() = Some(CheckState::Failure);
    *github.mergeable.borrow_mut() = Some(MergeableState::Conflicting);
    *github.review_decision.borrow_mut() = Some(ReviewDecision::ChangesRequested);

    let mut app = init_app(&mut ctx);
    app.state.github = Arc::clone(&github) as Arc<dyn GitHub>;
    ctx.update(&mut app, keys("OO"));

    let cell_of = |ctx: &TestContext, text: &str| {
        let crate::term::TermBackend::Test { buffer, .. } = &ctx.term else {
            unreachable!();
        };
        for row in buffer.cells.chunks(buffer.width as usize) {
            let line: String = row.iter().map(|cell| cell.symbol.as_str()).collect();
            if let Some(byte_pos) = line.find(text) {
                let mut seen = 0;
                for cell in row {
                    if seen == byte_pos {
                        return cell.clone();
                    }
                    seen += cell.symbol.len();
                }
            }
        }
        panic!("no {text:?} on screen:\n{}", ctx.redact_buffer());
    };

    let screen = super::pr::screen_text(&ctx);
    assert!(
        screen.contains("#7 (draft) · 2 commits · CI ❌ · ⚠️ conflicts · ✗ changes requested"),
        "{screen}"
    );
    assert_eq!(cell_of(&ctx, "#7 (draft)").fg, Color::DarkGray);
    assert_eq!(cell_of(&ctx, "CI ❌").fg, Color::Red);
    assert_eq!(cell_of(&ctx, "⚠️").fg, Color::Red);
    assert_eq!(cell_of(&ctx, "conflicts").fg, Color::Red);
    assert_eq!(cell_of(&ctx, "changes requested").fg, Color::Red);

    // Open, passing CI, approved.
    *github.is_draft.borrow_mut() = false;
    *github.checks.borrow_mut() = Some(CheckState::Success);
    *github.mergeable.borrow_mut() = Some(MergeableState::Mergeable);
    *github.review_decision.borrow_mut() = Some(ReviewDecision::Approved);
    ctx.update(&mut app, keys("gr"));

    let screen = super::pr::screen_text(&ctx);
    assert!(
        screen.contains("#7 · 2 commits · CI ✅ · ✓ approved"),
        "{screen}"
    );
    assert_eq!(cell_of(&ctx, "#7").fg, Color::Green);
    assert_eq!(cell_of(&ctx, "CI ✅").fg, Color::Green);
    assert_eq!(cell_of(&ctx, "✓ approved").fg, Color::Green);

    // Pending CI and review required.
    *github.checks.borrow_mut() = Some(CheckState::Pending);
    *github.review_decision.borrow_mut() = Some(ReviewDecision::ReviewRequired);
    ctx.update(&mut app, keys("gr"));

    let screen = super::pr::screen_text(&ctx);
    assert!(screen.contains("CI ⏳ · review required"), "{screen}");
    assert_eq!(cell_of(&ctx, "CI ⏳").fg, Color::Yellow);
    assert_eq!(cell_of(&ctx, "review required").fg, Color::Yellow);

    // Merged PR is magenta, on the PR screen and on the status screen.
    *github.state.borrow_mut() = PrState::Merged;
    ctx.update(&mut app, keys("gr"));
    assert_eq!(cell_of(&ctx, "#7 (merged)").fg, Color::Magenta);
    ctx.update(&mut app, keys("q"));
    assert_eq!(cell_of(&ctx, "#7 (merged)").fg, Color::Magenta);

    // Closed PR is red.
    *github.state.borrow_mut() = PrState::Closed;
    ctx.update(&mut app, keys("OO"));
    assert_eq!(cell_of(&ctx, "#7 (closed)").fg, Color::Red);
}

/// The review command line, too, moves a local PR into another base than its GitHub PR's to
/// GitHub's base.
#[test]
fn review_show_moves_a_local_pr_into_another_base_than_githubs_to_githubs_base() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    run(&ctx.dir, &["git", "branch", "release", "main"]);
    comment_with_base(&ctx, Some("release"));
    let github = github_at_head(&ctx);

    let printed = review_cli_with_github(&ctx.dir, &["show"], "", github).unwrap();

    assert!(
        printed.starts_with("# Review of feature into main"),
        "{printed}"
    );
    assert!(printed.contains("hello"), "{printed}");
    assert!(!release_file_path(&ctx).exists());
}

/// A branch with more than one local PR, into different bases, is not handled yet.
#[test]
fn oo_on_a_branch_with_two_local_prs_is_an_error() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    run(&ctx.dir, &["git", "branch", "release", "main"]);
    comment_with_base(&ctx, None);
    comment_with_base(&ctx, Some("release"));
    assert!(release_file_path(&ctx).exists());
    let mut app = init_app(&mut ctx);

    ctx.update(&mut app, keys("OO"));

    let screen = ctx.redact_buffer();
    assert!(
        screen.contains("feature has local PRs into main and release"),
        "{screen}"
    );
}

/// Without GitHub, the branch's local PR opens, saying it was not checked against GitHub.
#[test]
fn oo_without_github_opens_the_local_pr_and_says_github_was_not_checked() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    comment_with_base(&ctx, None);
    let github = FakeGitHub::new("", "");
    *github.fails.borrow_mut() = true;
    let mut app = init_app(&mut ctx);
    app.state.github = Arc::new(github);

    ctx.update(&mut app, keys("OOgr"));

    let screen = ctx.redact_buffer();
    assert!(screen.contains("hello"), "{screen}");
    assert!(
        super::pr::screen_text(&ctx).contains("error connecting to api.github.com"),
        "{screen}"
    );
}

/// Without GitHub, and with no stored review yet, `O O` resolves the default base branch locally
/// from git and opens the review without errors.
#[test]
fn oo_without_github_resolves_local_default_branch() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let github = FakeGitHub::new("", "");
    *github.fails.borrow_mut() = true;
    let mut app = init_app(&mut ctx);
    app.state.github = Arc::new(github);

    ctx.update(&mut app, keys("OO"));

    let screen = ctx.redact_buffer();
    assert!(
        screen.contains("Review into main"),
        "expected local review into main:\n{screen}"
    );
    assert!(
        !screen.contains("Couldn't"),
        "expected no GitHub error:\n{screen}"
    );
}

/// Opening an already-stored unlinked local review with `O O` does not query GitHub.
#[test]
fn oo_on_unlinked_stored_review_does_not_call_github() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    comment_with_base(&ctx, None);

    let github = FakeGitHub::new("", "");
    *github.fails.borrow_mut() = true;
    let mut app = init_app(&mut ctx);
    app.state.github = Arc::new(github);

    ctx.update(&mut app, keys("OO"));

    let screen = ctx.redact_buffer();
    assert!(screen.contains("Review into main"), "{screen}");
    assert!(!screen.contains("asking GitHub"), "{screen}");
    assert!(!screen.contains("Couldn't"), "{screen}");
}

/// The name of the repository: its main worktree's directory's.
fn repo_name(ctx: &TestContext) -> String {
    ctx.dir.file_name().unwrap().to_str().unwrap().to_owned()
}

/// The status view shows the current branch's local PR, as one line: the repository and branch,
/// its base, whether it is on GitHub, and how many commits it has, but not its comments. Its
/// commits are not listed: they are in its log.
#[test]
fn the_status_view_shows_the_branchs_pr_as_a_summary() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    comment_with_base(&ctx, None);

    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys(""));

    let header = line_with(&ctx, "Review into main");
    assert!(
        header.contains(&format!(
            "{}/feature · Review into main · 2 commits",
            repo_name(&ctx)
        )),
        "{header}"
    );
    assert!(!header.contains("comment"), "{header}");
    let screen = ctx.redact_buffer();
    let lines: Vec<&str> = screen.lines().collect();
    let at = lines
        .iter()
        .position(|line| line.contains("Review into main"))
        .unwrap();
    assert!(!lines[at + 1].contains("add added.txt"), "{screen}");
}

/// The PR's screen starts with the same summary of the PR.
#[test]
fn the_pr_screen_starts_with_a_summary_of_the_pr() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    comment_with_base(&ctx, None);
    let mut app = init_app(&mut ctx);

    ctx.update(&mut app, keys("OO"));

    let screen = ctx.redact_buffer();
    let first = screen.lines().next().unwrap();
    assert!(
        first.contains(&format!(
            "{}/feature · Review into main · 2 commits",
            repo_name(&ctx)
        )),
        "{screen}"
    );
    assert!(!first.contains("comment"), "{screen}");
}

/// In a linked worktree, the summary names the repository by its main worktree, as the linked
/// one's directory may be named anything.
#[test]
fn the_pr_summary_in_a_linked_worktree_names_the_repository() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    run(&ctx.dir, &["git", "checkout", "main"]);
    let worktree = ctx.dir.parent().unwrap().join("elsewhere");
    run(
        &ctx.dir,
        &[
            "git",
            "worktree",
            "add",
            // Relative, as git can't make a worktree under the `\\?\` paths Windows canonicalizes to.
            "../elsewhere",
            "feature",
        ],
    );
    let mut app = init_app_at(&mut ctx, worktree);

    ctx.update(&mut app, keys("OO"));

    let first = ctx.redact_buffer().lines().next().unwrap().to_owned();
    assert!(
        first.contains(&format!("{}/feature · Review into main", repo_name(&ctx))),
        "{first}"
    );
}

/// The summary atop the PR's screen is drawn in `pr-summary-style`, and followed by a blank line.
#[test]
fn the_pr_summary_is_drawn_in_its_style_and_followed_by_a_blank_line() {
    let ctx = setup_clone!();
    let mut ctx =
        super::delta_config::with_delta_config(ctx, "[delta]\n\tpr-summary-style = red\n");
    setup(&mut ctx);
    comment_with_base(&ctx, None);
    let mut app = init_app(&mut ctx);

    ctx.update(&mut app, keys("OO"));

    let screen = ctx.redact_buffer();
    let lines: Vec<&str> = screen.lines().collect();
    assert!(lines[0].contains("Review into main"), "{screen}");
    assert!(lines[1].trim_end_matches('|').trim().is_empty(), "{screen}");
    assert_eq!(
        super::pr::cell(&ctx, "Review into main", 'R').fg,
        crate::style::Color::Red
    );
}

/// `pr-summary-top-margin` puts blank lines above the PR summary, and keeps them in view when
/// scrolling back up to it.
#[test]
fn pr_summary_top_margin_leaves_blank_lines_above_the_pr_summary() {
    let ctx = setup_clone!();
    let mut ctx =
        super::delta_config::with_delta_config(ctx, "[delta]\n\tpr-summary-top-margin = 2\n");
    setup(&mut ctx);
    comment_with_base(&ctx, None);
    let mut app = init_app(&mut ctx);

    ctx.update(&mut app, keys("OO"));

    let screen = ctx.redact_buffer();
    let lines: Vec<&str> = screen.lines().collect();
    assert!(lines[0].trim_end_matches('|').trim().is_empty(), "{screen}");
    assert!(lines[1].trim_end_matches('|').trim().is_empty(), "{screen}");
    assert!(lines[2].contains("Review into main"), "{screen}");
    assert!(lines[3].trim_end_matches('|').trim().is_empty(), "{screen}");

    // Scrolling down and stepping back up to the summary with k keeps the top margin visible.
    ctx.update(&mut app, keys("Gkkkkkkkkkkkkkkkkkkkk"));
    let screen = ctx.redact_buffer();
    let lines: Vec<&str> = screen.lines().collect();
    assert!(lines[0].trim_end_matches('|').trim().is_empty(), "{screen}");
    assert!(lines[1].trim_end_matches('|').trim().is_empty(), "{screen}");
    assert!(lines[2].contains("Review into main"), "{screen}");
}

/// The back arrow stops at a PR's screen: it folds there, but doesn't close the PR, which q does.
/// From a screen opened on top of it, it goes back to the PR.
#[test]
fn left_stops_at_the_pr_screen() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys("OO"));
    let screens = app.state.screens.len();

    ctx.update(&mut app, keys("<left><left><left><left>"));
    assert_eq!(app.state.screens.len(), screens);
    assert!(
        ctx.redact_buffer().contains("added: added.txt"),
        "{}",
        ctx.redact_buffer()
    );

    ctx.update(&mut app, keys("ll<left><left>"));
    assert_eq!(app.state.screens.len(), screens);

    ctx.update(&mut app, keys("q"));
    assert_eq!(app.state.screens.len(), screens - 1);
}

/// On the PR's screen, the log is the PR's: its commits, as the user's log arguments show them,
/// on top of the PR's screen.
#[test]
fn ll_on_the_pr_screen_shows_the_prs_log() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    ctx.config().general.log_args = vec!["--format=logged %s".to_owned()];
    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys("OO"));

    ctx.update(&mut app, keys("ll"));

    let screen = ctx.redact_buffer();
    assert!(screen.contains("logged add added.txt"), "{screen}");
    assert!(screen.contains("logged modify lines.txt"), "{screen}");
    assert!(!screen.contains("logged add lines.txt"), "{screen}");
    let screens = app.state.screens.len();

    ctx.update(&mut app, keys("q"));

    assert_eq!(app.state.screens.len(), screens - 1);
    assert!(
        ctx.redact_buffer().contains("added: added.txt"),
        "{}",
        ctx.redact_buffer()
    );
}

/// A local PR linked to a GitHub PR shows the GitHub PR's number in the status view.
#[test]
fn the_status_view_shows_the_github_pr_a_pr_is_linked_to() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let github = github_at_head(&ctx);
    let mut app = init_app(&mut ctx);
    app.state.github = Arc::clone(&github) as Arc<dyn GitHub>;
    ctx.update(&mut app, keys("OO"));

    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys(""));

    assert!(
        line_with(&ctx, "Review into main").contains("PR #7"),
        "{}",
        ctx.redact_buffer()
    );
}

/// `enter` on the status view's review opens it.
#[test]
fn enter_on_the_status_views_pr_opens_it() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    comment_with_base(&ctx, None);
    let mut app = init_app(&mut ctx);

    ctx.update(&mut app, keys("/Review into<enter><enter>"));

    let screen = ctx.redact_buffer();
    assert!(screen.contains("added: added.txt"), "{screen}");
    assert!(screen.contains("hello"), "{screen}");
}

/// A branch with no local review has no review in the status view.
#[test]
fn the_status_view_shows_no_pr_for_a_branch_without_one() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let mut app = init_app(&mut ctx);

    ctx.update(&mut app, keys(""));

    let screen = ctx.redact_buffer();
    assert!(!screen.contains("Review into"), "{screen}");
}

/// What can't be shown of the branch's PR in the status view is said there.
#[test]
fn the_status_view_says_when_a_branch_has_two_local_prs() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    run(&ctx.dir, &["git", "branch", "release", "main"]);
    comment_with_base(&ctx, None);
    comment_with_base(&ctx, Some("release"));
    let mut app = init_app(&mut ctx);

    ctx.update(&mut app, keys(""));

    let screen = ctx.redact_buffer();
    assert!(
        screen.contains("feature has local PRs into main and release"),
        "{screen}"
    );
}

#[test]
fn oo_without_gits_user_name_says_to_set_it() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    run(&ctx.dir, &["git", "config", "--unset", "user.name"]);
    let mut app = init_app(&mut ctx);

    ctx.update(&mut app, keys("OO"));

    let screen = ctx.redact_buffer();
    assert!(screen.contains("user.name"), "{screen}");
}

#[test]
fn k_deletes_an_agents_draft_comment() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    review_cli_with_input(
        &ctx.dir,
        &[
            "comment",
            "--path",
            "lines.txt",
            "--line",
            "2",
            "--agent",
            "agent",
        ],
        "hello",
    )
    .unwrap();
    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys("OO/agent \\[<enter>"));

    ctx.update(&mut app, keys("Ky"));

    let screen = ctx.redact_buffer();
    assert!(screen.contains("Comment deleted"), "{screen}");
    assert!(!screen.contains("hello"), "{screen}");
}

#[test]
fn syncing_posts_an_agents_draft_comments_too() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    review_cli_with_input(
        &ctx.dir,
        &[
            "comment",
            "--path",
            "lines.txt",
            "--line",
            "2",
            "--agent",
            "agent",
        ],
        "hello",
    )
    .unwrap();
    review_cli_with_input(
        &ctx.dir,
        &[
            "comment",
            "--path",
            "lines.txt",
            "--line",
            "2",
            "--side",
            "old",
        ],
        "mine",
    )
    .unwrap();

    let github = github_at_head(&ctx);

    review_cli_with_github(&ctx.dir, &["sync"], "", Arc::clone(&github)).unwrap();

    let mut bodies: Vec<String> = github
        .posted
        .borrow()
        .iter()
        .map(|(_, body)| body.clone())
        .collect();
    bodies.sort();
    assert_eq!(bodies, ["hello", "mine"]);
}

/// With `refresh_on_file_change`, an agent's reply written while the PR is open
/// shows without `g r`.
#[test]
fn an_agents_reply_shows_without_refreshing() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    ctx.config().general.refresh_on_file_change.enabled = true;
    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys("OO/new<enter>ihello<ctrl+s>"));
    let thread = review_file(&ctx)["threads"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    // The watcher starts on a thread of its own.
    std::thread::sleep(std::time::Duration::from_millis(500));

    review_cli_with_input(
        &ctx.dir,
        &["reply", &thread, "--agent", "claude"],
        "Agreed.\n",
    )
    .unwrap();

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !ctx.redact_buffer().contains("Agreed.") {
        assert!(
            std::time::Instant::now() < deadline,
            "{}",
            ctx.redact_buffer()
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
        app.update(&mut ctx.term, None).unwrap();
    }
}

/// `review listen` run in `dir` on a thread of its own, as an agent runs it in the background.
fn listen_in_background(dir: &std::path::Path) -> std::thread::JoinHandle<Result<String, String>> {
    let dir = dir.to_owned();
    std::thread::spawn(move || {
        review_cli_with_input(&dir, &["listen"], "").map_err(|e| e.to_string())
    })
}

/// What `listen` printed, once it has exited.
fn listened(listen: std::thread::JoinHandle<Result<String, String>>) -> String {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !listen.is_finished() {
        assert!(
            std::time::Instant::now() < deadline,
            "listen is still waiting"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    listen.join().unwrap().unwrap()
}

/// Whether `listen` is still waiting, a while after it started.
fn still_listening(listen: &std::thread::JoinHandle<Result<String, String>>) -> bool {
    std::thread::sleep(std::time::Duration::from_millis(300));
    !listen.is_finished()
}

/// `@` asks for a message to the agent, which `review listen` prints: from the PR's summary,
/// about the whole PR.
#[test]
fn at_sends_a_message_about_the_pr_that_review_listen_prints() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys("OOgg"));

    ctx.update(&mut app, keys("@please respond to the comments<enter>"));

    let printed = review_cli(&ctx.dir, &["listen"]);
    assert!(
        printed.contains("please respond to the comments"),
        "{printed}"
    );
    let heading = printed.lines().next().unwrap();
    assert!(!heading.contains("thread"), "{printed}");
}

/// From a thread, the message is about the thread, and `review listen` prints its id.
#[test]
fn at_on_a_thread_sends_a_message_about_the_thread() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys("OO/new<enter>ihello<ctrl+s>/hello<enter>"));
    let thread = review_file(&ctx)["threads"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    ctx.update(&mut app, keys("@fix this<enter>"));

    let printed = review_cli(&ctx.dir, &["listen"]);
    assert!(printed.contains("fix this"), "{printed}");
    assert!(printed.contains(&thread), "{printed}");
}

/// Run, in `dir`, the reply command in `printed`, a message as `listen` printed it, as an agent
/// named `bot` would: with `thread` for a `<thread-id>` placeholder, and `reply` as its input.
pub(super) fn answer_as_printed(
    dir: &std::path::Path,
    printed: &str,
    thread: &str,
    reply: &str,
) -> Result<String, crate::error::Error> {
    run_as_printed(dir, printed, "reply", thread, reply)
}

/// Run, in `dir`, the `review <command>` command in `printed`, a message as `listen` printed it,
/// as an agent named `bot` would: with `thread` for a `<thread-id>` placeholder, and `input` as
/// its input.
fn run_as_printed(
    dir: &std::path::Path,
    printed: &str,
    command: &str,
    thread: &str,
    input: &str,
) -> Result<String, crate::error::Error> {
    let prefix = format!("delta tui threads {command} ");
    let command = printed
        .lines()
        .map(str::trim)
        .find(|line| line.starts_with(&prefix))
        .unwrap_or_else(|| panic!("no {command} command in:\n{printed}"));
    let args = command
        .strip_prefix("delta tui threads ")
        .unwrap()
        .split_whitespace()
        .take_while(|arg| !arg.starts_with("<<"))
        .map(|arg| match arg {
            "<your-name>" => "bot",
            "<thread-id>" => thread,
            arg => arg,
        })
        .collect::<Vec<_>>();
    review_cli_with_input(dir, &args, input)
}

/// A message about a thread says how to answer it: the command `listen` prints replies in the
/// thread, local-only, as the agent.
#[test]
fn a_message_about_a_thread_says_how_to_answer_it() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys("OO/new<enter>ihello<ctrl+s>/hello<enter>"));
    ctx.update(&mut app, keys("@fix this<enter>"));
    let printed = review_cli(&ctx.dir, &["listen"]);
    assert!(!printed.contains("<thread-id>"), "{printed}");

    answer_as_printed(&ctx.dir, &printed, "", "🤖 fixed").unwrap();

    let file = review_file(&ctx);
    let reply = &file["threads"][0]["comments"][1];
    assert_eq!(reply["body"], "🤖 fixed", "{file}");
    assert_eq!(reply["agent"], "bot", "{file}");
    assert!(reply["review"].is_null(), "{file}");
}

/// A message about a thread says how to show the agent's progress in the thread, which its reply
/// replaces.
#[test]
fn a_message_about_a_thread_says_how_to_show_progress_in_it() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys("OO/new<enter>ihello<ctrl+s>/hello<enter>"));
    ctx.update(&mut app, keys("@fix this<enter>"));
    let printed = review_cli(&ctx.dir, &["listen"]);

    run_as_printed(&ctx.dir, &printed, "progress", "", "🤖 fixing").unwrap();

    let file = review_file(&ctx);
    let progress = &file["threads"][0]["comments"][1];
    assert_eq!(progress["body"], "🤖 fixing", "{file}");
    assert_eq!(progress["unfinished"], true, "{file}");
    answer_as_printed(&ctx.dir, &printed, "", "🤖 fixed").unwrap();
    let file = review_file(&ctx);
    let comments = file["threads"][0]["comments"].as_array().unwrap();
    assert_eq!(comments.len(), 2, "{file}");
    assert_eq!(comments[1]["body"], "🤖 fixed", "{file}");
}

/// A message about the whole PR says how to answer a comment in any of its threads.
#[test]
fn a_message_about_the_pr_says_how_to_answer_its_threads() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys("OO/new<enter>ihello<ctrl+s>gg"));
    ctx.update(&mut app, keys("@please respond<enter>"));
    let thread = review_file(&ctx)["threads"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let printed = review_cli(&ctx.dir, &["listen"]);

    answer_as_printed(&ctx.dir, &printed, &thread, "🤖 done").unwrap();

    let file = review_file(&ctx);
    let reply = &file["threads"][0]["comments"][1];
    assert_eq!(reply["body"], "🤖 done", "{file}");
    assert_eq!(reply["agent"], "bot", "{file}");
    assert!(reply["review"].is_null(), "{file}");
}

/// With no message waiting, `review listen` waits for one.
#[test]
fn review_listen_waits_for_a_message() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys("OOgg"));
    let listen = listen_in_background(&ctx.dir);
    assert!(still_listening(&listen));

    ctx.update(&mut app, keys("@please respond<enter>"));

    let printed = listened(listen);
    assert!(printed.contains("please respond"), "{printed}");
}

/// A `review listen` started on a branch with no commits since its base, as on a branch just
/// created, prints the messages sent to its PR once it has commits.
#[test]
fn review_listen_started_before_the_branch_has_commits_prints_its_messages() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    run(&ctx.dir, &["git", "checkout", "-b", "new", "main"]);
    let listen = listen_in_background(&ctx.dir);
    assert!(still_listening(&listen));
    commit(&ctx.dir, "new.txt", "new\n");
    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys("OOgg"));

    ctx.update(&mut app, keys("@please respond<enter>"));

    let printed = listened(listen);
    assert!(printed.contains("please respond"), "{printed}");
}

/// The same, with the base given.
#[test]
fn review_listen_with_base_started_before_the_branch_has_commits_prints_its_messages() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    run(&ctx.dir, &["git", "checkout", "-b", "new", "main"]);
    let dir = ctx.dir.clone();
    let listen = std::thread::spawn(move || {
        review_cli_with_input(&dir, &["listen", "--base", "main"], "").map_err(|e| e.to_string())
    });
    assert!(still_listening(&listen));
    commit(&ctx.dir, "new.txt", "new\n");
    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys("OOgg"));

    ctx.update(&mut app, keys("@please respond<enter>"));

    let printed = listened(listen);
    assert!(printed.contains("please respond"), "{printed}");
}

/// Each message is printed once: by the first `review listen` after it is sent, with any others
/// waiting.
#[test]
fn review_listen_prints_each_message_once() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys("OOgg"));
    ctx.update(&mut app, keys("@first<enter>@second<enter>"));
    let printed = review_cli(&ctx.dir, &["listen"]);
    assert!(printed.contains("first"), "{printed}");
    assert!(printed.contains("second"), "{printed}");

    let listen = listen_in_background(&ctx.dir);
    assert!(still_listening(&listen));
    ctx.update(&mut app, keys("@third<enter>"));

    let printed = listened(listen);
    assert!(printed.contains("third"), "{printed}");
    assert!(!printed.contains("first"), "{printed}");
}

/// `@` asks for the message to send, which is by default to respond to the comments: from the
/// PR's summary, to all of them.
#[test]
fn at_with_nothing_typed_asks_to_respond_to_the_comments() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys("OOgg"));

    ctx.update(&mut app, keys("@"));
    assert_eq!(
        ctx.prompt_line(),
        "Send message (Please respond to the comments): |"
    );
    ctx.update(&mut app, keys("@<enter>"));

    let printed = review_cli(&ctx.dir, &["listen"]);
    assert!(
        printed.contains("Please respond to the comments"),
        "{printed}"
    );
}

/// From a thread, the message is by default to respond to the thread.
#[test]
fn at_on_a_thread_with_nothing_typed_asks_to_respond_to_the_thread() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys("OO/new<enter>ihello<ctrl+s>/hello<enter>"));

    ctx.update(&mut app, keys("@"));
    assert_eq!(
        ctx.prompt_line(),
        "Send message (Please respond to this thread): |"
    );
    ctx.update(&mut app, keys("@<enter>"));

    let printed = review_cli(&ctx.dir, &["listen"]);
    assert!(
        printed.contains("Please respond to this thread"),
        "{printed}"
    );
}

/// `esc` at the prompt sends nothing.
#[test]
fn esc_at_the_message_prompt_sends_nothing() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys("OOgg"));
    let listen = listen_in_background(&ctx.dir);

    ctx.update(&mut app, keys("@hello<esc>"));

    assert!(still_listening(&listen));
    ctx.update(&mut app, keys("@done<enter>"));
    assert!(listened(listen).contains("done"));
}

/// When `listen` printed the message `i` to an agent.
fn delivered_at(ctx: &TestContext, i: usize) -> chrono::DateTime<chrono::FixedOffset> {
    let file = review_file(ctx);
    let at = file["messages"][i]["delivered_at"]
        .as_str()
        .unwrap_or_else(|| panic!("not delivered: {file}"));
    chrono::DateTime::parse_from_rfc3339(at).unwrap()
}

/// Draw the PR on screen as at `time`.
fn draw_at(
    ctx: &mut TestContext,
    app: &mut crate::app::App,
    time: chrono::DateTime<chrono::FixedOffset>,
) {
    app.screen().threads.as_ref().unwrap().now.set(Some(time));
    app.update(&mut ctx.term, None).unwrap();
}

/// The color of the bar down the left of the thread showing `text`.
fn bar_color(ctx: &TestContext, text: &str) -> crate::style::Color {
    super::pr::cell(ctx, text, '│').fg
}

/// Options in which a thread's bar is blue, and pulses to red within a minute.
const PULSE_OPTIONS: &[(&str, &str)] = &[
    ("comment-decoration-style", "blue"),
    ("comment-pulse-style", "red"),
    ("comment-pulse-timeout", "60"),
];

/// While an agent works on a message about a thread, from when `listen` prints it, the thread's
/// decoration pulses: to comment-pulse-style and back every 2 seconds, for at most
/// comment-pulse-timeout seconds.
#[test]
fn a_thread_pulses_while_an_agent_works_on_a_message_about_it() {
    use crate::style::Color;
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    super::pr::with_options(&mut ctx, PULSE_OPTIONS);
    let mut app = init_app(&mut ctx);
    ctx.update(
        &mut app,
        keys("OO/new<enter>ihello<ctrl+s>/hello<enter>@fix this<enter>"),
    );
    review_cli(&ctx.dir, &["listen"]);
    ctx.update(&mut app, keys("gr"));
    let since = delivered_at(&ctx, 0);

    draw_at(&mut ctx, &mut app, since);
    assert_eq!(bar_color(&ctx, "hello"), Color::Red);
    draw_at(&mut ctx, &mut app, since + chrono::Duration::seconds(1));
    assert_eq!(bar_color(&ctx, "hello"), Color::Blue);
    draw_at(&mut ctx, &mut app, since + chrono::Duration::seconds(2));
    assert_eq!(bar_color(&ctx, "hello"), Color::Red);
    // Past the timeout, where the pulse would be red.
    draw_at(&mut ctx, &mut app, since + chrono::Duration::seconds(62));
    assert_eq!(bar_color(&ctx, "hello"), Color::Blue);
}

/// Scrolling through a PR while a thread is pulsing does not redecorate the whole PR on each
/// keypress; the pulse advances on idle ticks instead.
#[test]
fn a_keypress_does_not_redecorate_a_pulsing_pr() {
    use crate::style::Color;
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    super::pr::with_options(&mut ctx, PULSE_OPTIONS);
    with_send_message_command(&mut ctx, "cat > /dev/null");
    let mut app = init_app(&mut ctx);
    ctx.update(
        &mut app,
        keys("OO/new<enter>ihello<ctrl+s>/hello<enter>@fix this<enter>"),
    );
    ctx.update(&mut app, keys("gr"));
    let since = delivered_at(&ctx, 0);

    draw_at(&mut ctx, &mut app, since);
    assert_eq!(bar_color(&ctx, "hello"), Color::Red);

    // Advance time to the blue half of the pulse, then send a keypress: the pulse does not
    // redecorate during key input, and advances on the next tick.
    app.screen()
        .threads
        .as_ref()
        .unwrap()
        .now
        .set(Some(since + chrono::Duration::seconds(1)));
    ctx.update(&mut app, keys("j"));
    assert_eq!(bar_color(&ctx, "hello"), Color::Red);

    app.update(&mut ctx.term, None).unwrap();
    assert_eq!(bar_color(&ctx, "hello"), Color::Blue);
}

/// A message sent that no agent has listened for yet does not pulse.
#[test]
fn a_thread_does_not_pulse_before_an_agent_listens() {
    use crate::style::Color;
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    super::pr::with_options(&mut ctx, PULSE_OPTIONS);
    let mut app = init_app(&mut ctx);
    ctx.update(
        &mut app,
        keys("OO/new<enter>ihello<ctrl+s>/hello<enter>@fix this<enter>"),
    );

    draw_at(&mut ctx, &mut app, chrono::Local::now().fixed_offset());

    assert_eq!(bar_color(&ctx, "hello"), Color::Blue);
}

/// An agent's reply in the thread ends the pulse.
#[test]
fn a_thread_stops_pulsing_when_an_agent_replies_in_it() {
    use crate::style::Color;
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    super::pr::with_options(&mut ctx, PULSE_OPTIONS);
    let mut app = init_app(&mut ctx);
    ctx.update(
        &mut app,
        keys("OO/new<enter>ihello<ctrl+s>/hello<enter>@fix this<enter>"),
    );
    review_cli(&ctx.dir, &["listen"]);
    let since = delivered_at(&ctx, 0);
    let thread = review_file(&ctx)["threads"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    review_cli_with_input(
        &ctx.dir,
        &["reply", &thread, "--agent", "claude", "--local"],
        "Fixed.\n",
    )
    .unwrap();
    ctx.update(&mut app, keys("gr"));

    draw_at(&mut ctx, &mut app, since);
    assert_eq!(bar_color(&ctx, "hello"), Color::Blue);
}

/// An agent's unfinished comment, which `review progress` writes, does not end the pulse, and
/// says it is being written while the thread pulses, and that it is unfinished once it stops.
#[test]
fn a_thread_keeps_pulsing_while_an_agent_writes_its_progress_in_it() {
    use crate::style::Color;
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    super::pr::with_options(&mut ctx, PULSE_OPTIONS);
    let mut app = init_app(&mut ctx);
    ctx.update(
        &mut app,
        keys("OO/new<enter>ihello<ctrl+s>/hello<enter>@fix this<enter>"),
    );
    review_cli(&ctx.dir, &["listen"]);
    let since = delivered_at(&ctx, 0);
    let thread = review_file(&ctx)["threads"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    review_cli_with_input(
        &ctx.dir,
        &["progress", &thread, "--agent", "claude"],
        "Reading.\n",
    )
    .unwrap();
    ctx.update(&mut app, keys("gr"));

    draw_at(&mut ctx, &mut app, since);
    assert_eq!(bar_color(&ctx, "hello"), Color::Red);
    let screen = ctx.redact_buffer();
    assert!(screen.contains("(local-only, writing)"), "{screen}");
    draw_at(&mut ctx, &mut app, since + chrono::Duration::seconds(62));
    let screen = ctx.redact_buffer();
    assert!(screen.contains("(local-only, unfinished)"), "{screen}");
}

/// The agent listening for the next message, as it does once it has done what the last asked,
/// ends the pulse.
#[test]
fn a_thread_stops_pulsing_when_the_agent_listens_again() {
    use crate::style::Color;
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    super::pr::with_options(&mut ctx, PULSE_OPTIONS);
    let mut app = init_app(&mut ctx);
    ctx.update(
        &mut app,
        keys("OO/new<enter>ihello<ctrl+s>/hello<enter>@fix this<enter>"),
    );
    review_cli(&ctx.dir, &["listen"]);
    let since = delivered_at(&ctx, 0);

    let listen = listen_in_background(&ctx.dir);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while review_file(&ctx)["messages"][0]["done_at"].is_null() {
        assert!(
            std::time::Instant::now() < deadline,
            "{}",
            review_file(&ctx)
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    ctx.update(&mut app, keys("gr"));

    draw_at(&mut ctx, &mut app, since);
    assert_eq!(bar_color(&ctx, "hello"), Color::Blue);
    ctx.update(&mut app, keys("@done<enter>"));
    listened(listen);
}

/// A message about the whole PR pulses the threads the agent is to answer: those whose last
/// comment is mine.
#[test]
fn a_message_about_the_pr_pulses_the_threads_whose_last_comment_is_mine() {
    use crate::style::Color;
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    super::pr::with_options(&mut ctx, PULSE_OPTIONS);
    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys("OO/new<enter>ihello<ctrl+s>"));
    review_cli_with_input(
        &ctx.dir,
        &[
            "comment",
            "--agent",
            "claude",
            "--local",
            "--path",
            "added.txt",
            "--line",
            "1",
        ],
        "Agent here.\n",
    )
    .unwrap();
    ctx.update(&mut app, keys("grgg@please respond<enter>"));
    review_cli(&ctx.dir, &["listen"]);
    ctx.update(&mut app, keys("gr"));

    let since = delivered_at(&ctx, 0);
    draw_at(&mut ctx, &mut app, since);

    assert_eq!(bar_color(&ctx, "hello"), Color::Red);
    assert_eq!(bar_color(&ctx, "Agent here."), Color::Blue);
}

/// For a message about the whole PR, an agent's progress in a thread, which comes after my
/// comment there, does not end the thread's pulse.
#[test]
fn a_message_about_the_pr_keeps_pulsing_a_thread_with_the_agents_progress_in_it() {
    use crate::style::Color;
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    super::pr::with_options(&mut ctx, PULSE_OPTIONS);
    let mut app = init_app(&mut ctx);
    ctx.update(
        &mut app,
        keys("OO/new<enter>ihello<ctrl+s>gg@please respond<enter>"),
    );
    review_cli(&ctx.dir, &["listen"]);
    let thread = review_file(&ctx)["threads"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    review_cli_with_input(
        &ctx.dir,
        &["progress", &thread, "--agent", "claude"],
        "Reading.\n",
    )
    .unwrap();
    ctx.update(&mut app, keys("gr"));
    let since = delivered_at(&ctx, 0);

    draw_at(&mut ctx, &mut app, since);

    assert_eq!(bar_color(&ctx, "hello"), Color::Red);
}

/// An agent in another worktree listens to a branch's PR with `--head`, and a message says which
/// PR it is about.
#[test]
fn an_agent_in_another_worktree_listens_with_head() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    run(&ctx.dir, &["git", "checkout", "main"]);
    let worktree = ctx.dir.parent().unwrap().join("feature-worktree");
    run(
        &ctx.dir,
        &[
            "git",
            "worktree",
            "add",
            // Relative, as git can't make a worktree under the `\\?\` paths Windows canonicalizes to.
            "../feature-worktree",
            "feature",
        ],
    );
    let mut app = init_app_at(&mut ctx, worktree);
    ctx.update(&mut app, keys("OOgg@please respond<enter>"));

    let printed = review_cli(&ctx.dir, &["listen", "--head", "feature"]);

    assert!(printed.contains("please respond"), "{printed}");
    assert!(printed.contains("feature into main"), "{printed}");
}

/// In side-by-side, a row with only a removed line, as in a hunk that only removes lines, has `i`
/// comment on the removed line, in the left panel, and the box says so.
#[test]
fn i_on_a_side_by_side_row_with_only_a_removed_line_comments_on_it() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    commit(&ctx.dir, "lines.txt", "keep\nkeep\n");
    ctx.config().general.diff_renderer.command = super::pager::layout_renderer("always", 0);
    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys("OO/old<enter>"));

    ctx.update(&mut app, keys("i"));

    let screen = ctx.redact_buffer();
    assert!(
        screen.contains("New comment on removed line 2 "),
        "{screen}"
    );
    let bar = line_with(&ctx, "New comment")
        .chars()
        .position(|c| c == '│')
        .unwrap();
    assert_eq!(bar, 1 + 2, "{screen}");
}

/// The short id of `feature`'s last commit.
fn feature_commit(ctx: &TestContext) -> String {
    run(&ctx.dir, &["git", "rev-parse", "--short=7", "feature"])
        .trim()
        .to_owned()
}

/// A message says which commit the PR's diff shows: the branch's last commit when the PR was
/// last read, not one made since.
#[test]
fn a_message_says_which_commit_the_diff_shows() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys("OOgg"));
    let shown = feature_commit(&ctx);
    commit(&ctx.dir, "more.txt", "more\n");

    ctx.update(&mut app, keys("@<enter>"));
    let printed = review_cli(&ctx.dir, &["listen"]);
    assert!(printed.contains(&format!(" at {shown}")), "{printed}");

    ctx.update(&mut app, keys("grgg@<enter>"));
    let printed = review_cli(&ctx.dir, &["listen"]);
    assert!(
        printed.contains(&format!(" at {}", feature_commit(&ctx))),
        "{printed}"
    );
}

/// `listen` prints a message's thread as at the message's commit: its line, the lines around
/// it, and its comments.
#[test]
fn review_listen_prints_the_thread_as_at_the_messages_commit() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys("OO/new<enter>ihello<ctrl+s>/hello<enter>"));
    let thread = review_file(&ctx)["threads"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    // Lines added above the thread's, after the PR was read: the diff shows it on line 2 still.
    commit(&ctx.dir, "lines.txt", "top\ntop\nkeep\nnew\nkeep\n");

    ctx.update(&mut app, keys("@<enter>"));
    let printed = review_cli(&ctx.dir, &["listen"]);
    assert!(printed.contains("## lines.txt:2\n"), "{printed}");
    assert!(
        printed.contains(&format!("Thread id: {thread}")),
        "{printed}"
    );
    assert!(printed.contains("  keep\n> new\n  keep\n"), "{printed}");
    assert!(printed.contains("hello"), "{printed}");

    ctx.update(&mut app, keys("gr/hello<enter>@<enter>"));
    let printed = review_cli(&ctx.dir, &["listen"]);
    assert!(printed.contains("## lines.txt:4\n"), "{printed}");
    assert!(printed.contains("  top\n  keep\n> new\n"), "{printed}");
}

/// A message about the whole PR has `listen` print every thread.
#[test]
fn review_listen_prints_every_thread_for_a_message_about_the_pr() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys("OO/new<enter>ihello<ctrl+s>"));
    review_cli_with_input(
        &ctx.dir,
        &["comment", "--local", "--path", "added.txt", "--line", "1"],
        "second\n",
    )
    .unwrap();

    ctx.update(&mut app, keys("grgg@<enter>"));

    let printed = review_cli(&ctx.dir, &["listen"]);
    assert!(printed.contains("## lines.txt:2\n"), "{printed}");
    assert!(printed.contains("hello"), "{printed}");
    assert!(printed.contains("## added.txt:1\n"), "{printed}");
    assert!(printed.contains("second"), "{printed}");
}

/// `review show` quotes the lines around a thread's line as they are, not as they were when the
/// thread was started.
#[test]
fn review_show_quotes_the_lines_as_they_are() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys("OO/new<enter>ihello<ctrl+s>"));
    commit(&ctx.dir, "lines.txt", "keep\nnew\nchanged\n");

    let printed = review_cli(&ctx.dir, &["show"]);

    assert!(printed.contains("> new\n  changed\n"), "{printed}");
}

/// GitHub, on which `main` is where `origin/main` is, behind `main`: `feature` has a commit of
/// `main` that GitHub's `main` doesn't have.
fn github_behind_main(ctx: &TestContext) -> Arc<FakeGitHub> {
    let github = FakeGitHub::new(
        run(&ctx.dir, &["git", "rev-parse", "origin/main"]).trim(),
        run(&ctx.dir, &["git", "rev-parse", "feature"]).trim(),
    );
    Arc::new(github)
}

/// Sync refuses to create a PR whose diff on GitHub would have commits of its base that the diff
/// here doesn't, before pushing anything.
#[test]
fn review_sync_refuses_to_create_a_pr_whose_diff_on_github_would_not_be_the_one_here() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys("OO/new<enter>ihello<ctrl+s>"));
    let github = github_behind_main(&ctx);
    *github.has_pr.borrow_mut() = false;

    let error = review_cli_with_github(&ctx.dir, &["sync", "--create-pr"], "", Arc::clone(&github))
        .unwrap_err()
        .to_string();

    // Whether main's commit belongs on GitHub is the user's to judge: no command is suggested.
    assert!(
        error.contains("Your local branch feature has 1 commit from main that GitHub's main"),
        "{error}"
    );
    assert!(!error.contains("To get there"), "{error}");
    assert!(github.created.borrow().is_empty());
    let pushed = run(&ctx.remote_dir, &["git", "branch", "--list", "feature"]);
    assert!(pushed.trim().is_empty(), "{pushed}");
}

/// A PR on GitHub whose diff there has commits of its base, as GitHub saved where its base was
/// before it had them, opens as GitHub has it, saying so.
#[test]
fn opening_a_pr_whose_diff_on_github_has_commits_of_its_base_shows_it_as_github_does() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let github = github_behind_main(&ctx);
    *github.commits.borrow_mut() = 3;
    let mut app = init_app(&mut ctx);
    app.state.github = github;

    ctx.update(&mut app, keys("OO"));

    let screen = ctx.redact_buffer();
    let note = format!(
        "GitHub's PR #7 includes {} from main",
        short_id(&ctx, "feature~2")
    );
    assert!(screen.contains(&note), "{screen}");
    assert!(screen.contains("added: lines.txt"), "{screen}");
}

/// An agent's commands don't compare the branch with GitHub, as opening the PR and sync do: one
/// edits and replies though the branch is behind its PR on GitHub, as when someone has pushed
/// since.
#[test]
fn an_agent_edits_and_replies_though_the_branch_is_behind_its_pr() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    comment_with_base(&ctx, None);
    let comment = comment_id(&ctx, "hello");
    let thread = review_file(&ctx)["threads"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    commit(&ctx.dir, "more.txt", "more\n");
    let githubs = run(&ctx.dir, &["git", "rev-parse", "feature"]);
    run(&ctx.dir, &["git", "reset", "--hard", "HEAD~1"]);
    let github = Arc::new(FakeGitHub::new(
        run(&ctx.dir, &["git", "rev-parse", "main"]).trim(),
        githubs.trim(),
    ));

    review_cli_with_github(
        &ctx.dir,
        &["edit", &comment],
        "hello again",
        Arc::clone(&github),
    )
    .unwrap();
    review_cli_with_github(
        &ctx.dir,
        &["reply", &thread, "--agent", "claude", "--local"],
        "Done.",
        Arc::clone(&github),
    )
    .unwrap();

    let shown = review_cli_with_github(&ctx.dir, &["show"], "", github).unwrap();
    assert!(shown.contains("hello again"), "{shown}");
    assert!(shown.contains("Done."), "{shown}");
}

/// `ctx` with `send-message-command` set to `command`.
fn with_send_message_command(ctx: &mut TestContext, command: &str) {
    ctx.config().general.send_message_command = Some(command.to_owned());
}

/// With `send-message-command` set, `@` runs it with `{branch}` filled in and the message on
/// stdin, as `listen` would print it, and the message counts as delivered.
#[test]
fn send_message_command_is_given_the_message() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    with_send_message_command(&mut ctx, "cat > .git/sent-to-{branch}");
    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys("OO/new<enter>ihello<ctrl+s>/hello<enter>"));
    let thread = review_file(&ctx)["threads"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    ctx.update(&mut app, keys("@fix this<enter>"));

    let sent = fs::read_to_string(ctx.dir.join(".git/sent-to-feature"))
        .unwrap_or_else(|e| panic!("{e}: {}", ctx.redact_buffer()));
    assert!(sent.starts_with("# Message from"), "{sent}");
    assert!(sent.contains("fix this"), "{sent}");
    assert!(
        sent.contains(&format!("delta tui threads reply {thread} ")),
        "{sent}"
    );
    delivered_at(&ctx, 0);
}

/// A message sent with `send-message-command` pulses from when it is sent.
#[test]
fn a_thread_pulses_from_when_send_message_command_sends_a_message_about_it() {
    use crate::style::Color;
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    super::pr::with_options(&mut ctx, PULSE_OPTIONS);
    with_send_message_command(&mut ctx, "cat > /dev/null");
    let mut app = init_app(&mut ctx);
    ctx.update(
        &mut app,
        keys("OO/new<enter>ihello<ctrl+s>/hello<enter>@fix this<enter>"),
    );
    ctx.update(&mut app, keys("gr"));

    let since = delivered_at(&ctx, 0);
    draw_at(&mut ctx, &mut app, since);

    assert_eq!(bar_color(&ctx, "hello"), Color::Red);
}

/// When `send-message-command` fails, `@` says why, and records no message.
#[test]
fn a_failing_send_message_command_says_why_and_records_no_message() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    with_send_message_command(&mut ctx, "cat > /dev/null; echo no server >&2; exit 1");
    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys("OO/new<enter>ihello<ctrl+s>/hello<enter>"));

    ctx.update(&mut app, keys("@fix this<enter>"));

    let screen = ctx.redact_buffer();
    assert!(screen.contains("no server"), "{screen}");
    assert!(!screen.contains("Message sent"), "{screen}");
    let file = review_file(&ctx);
    assert!(
        file["messages"].as_array().is_none_or(Vec::is_empty),
        "{file}"
    );
}

/// `&` picks the PR's files to show.
#[test]
fn the_file_picker_limits_a_prs_files() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let mut app = init_app(&mut ctx);

    ctx.update(&mut app, keys("OO&added<enter>"));

    let screen = ctx.redact_buffer();
    assert!(screen.contains("added.txt"), "{screen}");
    assert!(!screen.contains("lines.txt"), "{screen}");
}

/// `i` on a comment of mine replies to it, as on anyone's: `e` is what edits it.
#[test]
fn i_on_my_own_comment_replies_to_it() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys("OO/new<enter>ihello<ctrl+s>/hello<enter>"));

    ctx.update(&mut app, keys("ia reply<ctrl+s>"));

    let file = review_file(&ctx);
    let comments = &file["threads"][0]["comments"];
    assert_eq!(comments[0]["body"], "hello", "{file}");
    assert_eq!(comments[1]["body"], "a reply", "{file}");
}

/// `ctx` with the command `go`, bound to `t`, writing `{agent-session}` to `.git/session`.
fn with_session_command(ctx: &mut TestContext) {
    let config = ctx.config();
    config.general.commands.insert(
        "go".to_owned(),
        "echo {agent-session} > .git/session".to_owned(),
    );
    config
        .general
        .diff_renderer
        .feature_keys
        .insert("go".to_owned(), 't');
}

/// An agent can leave its session, such as the tmux pane it runs in, with what it writes, and a
/// command's `{agent-session}` is the last session left in the thread under the cursor.
#[test]
fn a_command_is_given_the_session_an_agent_left_in_the_thread_under_the_cursor() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    with_session_command(&mut ctx);
    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys("OO/new<enter>ihello<ctrl+s>"));
    let thread = review_file(&ctx)["threads"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    for session in ["%1", "%2"] {
        review_cli_with_input(
            &ctx.dir,
            &[
                "reply",
                &thread,
                "--agent",
                "claude",
                "--agent-session",
                session,
            ],
            "On it.\n",
        )
        .unwrap();
    }
    ctx.update(&mut app, keys("gr/hello<enter>"));

    ctx.update(&mut app, keys("t"));

    let session = fs::read_to_string(ctx.dir.join(".git/session"))
        .unwrap_or_else(|e| panic!("{e}: {}", ctx.redact_buffer()));
    assert_eq!(session, "%2\n");
}

/// The session an agent leaves with a comment starting a thread is the thread's session.
#[test]
fn a_command_is_given_the_session_an_agent_left_with_the_comment_starting_the_thread() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    with_session_command(&mut ctx);
    review_cli_with_input(
        &ctx.dir,
        &[
            "comment",
            "--path",
            "lines.txt",
            "--line",
            "2",
            "--agent",
            "claude",
            "--agent-session",
            "%1",
        ],
        "Why?\n",
    )
    .unwrap();
    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys("OO/Why<enter>"));

    ctx.update(&mut app, keys("t"));

    let session = fs::read_to_string(ctx.dir.join(".git/session"))
        .unwrap_or_else(|e| panic!("{e}: {}", ctx.redact_buffer()));
    assert_eq!(session, "%1\n");
}

/// A command asking for `{agent-session}` on a thread where no agent left one is not run, and says why.
#[test]
fn a_command_needing_a_session_is_not_run_on_a_thread_without_one() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    with_session_command(&mut ctx);
    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys("OO/new<enter>ihello<ctrl+s>/hello<enter>"));

    ctx.update(&mut app, keys("t"));

    assert!(!ctx.dir.join(".git/session").exists());
    let screen = ctx.redact_buffer();
    assert!(screen.contains("{agent-session}"), "{screen}");
}

/// Replying to a local-only thread in a PR says the reply is local-only, not in a draft review.
#[test]
fn replying_to_a_local_only_thread_says_local_only_not_draft_review() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys("OO/new<enter>ihello<ctrl+s>/hello<enter>p"));

    ctx.update(&mut app, keys("ithanks<ctrl+s>"));

    let screen = super::pr::screen_text(&ctx);
    assert!(screen.contains("Comment added, local-only"), "{screen}");
    assert!(!screen.contains("draft review"), "{screen}");
}

/// Run `review listen` with `args` in `dir` on a background thread.
fn listen_args_in_background(
    dir: &std::path::Path,
    args: &[&str],
) -> std::thread::JoinHandle<Result<String, String>> {
    let dir = dir.to_owned();
    let args: Vec<String> = std::iter::once("listen".to_owned())
        .chain(args.iter().map(|s| (*s).to_owned()))
        .collect();
    std::thread::spawn(move || {
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        review_cli_with_input(&dir, &refs, "").map_err(|e| e.to_string())
    })
}

/// Wait until `.git/delta/review/listeners` has `expected` `.json` files.
fn wait_for_listeners(dir: &std::path::Path, expected: usize) {
    let listeners_dir = dir.join(".git/delta/review/listeners");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let count = fs::read_dir(&listeners_dir)
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .filter(|e| e.path().extension().is_some_and(|ext| ext == "json"))
            .count();
        if count == expected {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "expected {expected} listener files in {}, found {count}",
            listeners_dir.display()
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// While `delta tui review listen --agent <name>` is running, both the PR screen summary and the
/// status screen's PR summary show it; once it receives a message and exits, it disappears and its
/// listener file is removed.
#[test]
fn pr_summary_shows_listening_agent_and_clears_when_it_exits() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let listen =
        listen_args_in_background(&ctx.dir, &["--agent", "claude", "--agent-session", "%1"]);
    wait_for_listeners(&ctx.dir, 1);

    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys("OO/new<enter>ihello<ctrl+s>"));
    let screen = super::pr::screen_text(&ctx);
    assert!(screen.contains("· listening: claude"), "{screen}");

    // Status screen's PR summary shows it too.
    ctx.update(&mut app, keys("qgr"));
    let status = super::pr::screen_text(&ctx);
    assert!(status.contains("· listening: claude"), "{status}");

    // Sending a message wakes the listener and it exits, clearing the indicator.
    ctx.update(&mut app, keys("OOgg@hi<enter>"));
    let printed = listened(listen);
    assert!(printed.contains("hi"), "{printed}");

    wait_for_listeners(&ctx.dir, 0);
    ctx.update(&mut app, keys("gr"));
    let screen = super::pr::screen_text(&ctx);
    assert!(!screen.contains("listening"), "{screen}");
}

/// An unnamed listener shows `listening`; multiple named listeners are shown in deterministic
/// order.
#[test]
fn pr_summary_shows_unnamed_and_multiple_listening_agents() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);

    let unnamed = listen_args_in_background(&ctx.dir, &[]);
    wait_for_listeners(&ctx.dir, 1);
    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys("OO"));
    let screen = super::pr::screen_text(&ctx);
    assert!(screen.contains("· listening"), "{screen}");
    assert!(!screen.contains("listening:"), "{screen}");

    ctx.update(&mut app, keys("gg@wake<enter>"));
    listened(unnamed);
    wait_for_listeners(&ctx.dir, 0);

    let codex = listen_args_in_background(&ctx.dir, &["--agent", "codex"]);
    let claude = listen_args_in_background(&ctx.dir, &["--agent", "claude"]);
    wait_for_listeners(&ctx.dir, 2);

    ctx.update(&mut app, keys("gr"));
    let screen = super::pr::screen_text(&ctx);
    assert!(screen.contains("· listening: claude, codex"), "{screen}");

    // Wake both listeners so threads exit cleanly.
    ctx.update(&mut app, keys("gg@one<enter>"));
    wait_for_listeners(&ctx.dir, 1);
    ctx.update(&mut app, keys("gg@two<enter>"));
    listened(codex);
    listened(claude);
    wait_for_listeners(&ctx.dir, 0);
}

/// A stale listener file whose lock is not held (e.g. after a crash or SIGKILL) is ignored and
/// cleaned up automatically.
#[test]
fn stale_listener_file_without_lock_is_ignored_and_cleaned_up() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let dir = ctx.dir.join(".git/delta/review/listeners");
    fs::create_dir_all(&dir).unwrap();
    let json_path = dir.join("99999-stale.json");
    let lock_path = dir.join("99999-stale.json.lock");
    fs::write(
        &json_path,
        r#"{"pid":99999,"head":"feature","agent":"crashed","started_at":"2026-01-01T00:00:00Z"}"#,
    )
    .unwrap();
    fs::write(&lock_path, "").unwrap();

    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys("OO"));

    let screen = super::pr::screen_text(&ctx);
    assert!(!screen.contains("crashed"), "{screen}");
    assert!(!screen.contains("listening"), "{screen}");
    assert!(!json_path.exists(), "stale json should be removed");
    assert!(!lock_path.exists(), "stale lock should be removed");
}

/// Listeners for another branch or scoped to workspace files are not shown in this PR's summary.
#[test]
fn listener_on_another_branch_or_base_is_not_shown_on_this_pr() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    run(&ctx.dir, &["git", "branch", "other", "feature"]);
    let other_branch = listen_args_in_background(
        &ctx.dir,
        &[
            "--head",
            "other",
            "--base",
            "main",
            "--agent",
            "other-branch",
        ],
    );
    let files_only = listen_args_in_background(&ctx.dir, &["--workspace", "--agent", "files-only"]);
    wait_for_listeners(&ctx.dir, 2);

    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys("OO"));
    let screen = super::pr::screen_text(&ctx);
    assert!(!screen.contains("other-branch"), "{screen}");
    assert!(!screen.contains("files-only"), "{screen}");
    assert!(!screen.contains("listening"), "{screen}");

    // Wake both listeners so threads exit cleanly.
    ctx.update(&mut app, keys("q.lines<enter>@wake-files<enter>"));
    let files_screen = super::pr::screen_text(&ctx);
    assert!(files_screen.contains("Message sent"), "{files_screen}");
    listened(files_only);
    run(&ctx.dir, &["git", "checkout", "other"]);
    let mut other_app = init_app(&mut ctx);
    ctx.update(&mut other_app, keys("OOgg@wake-other<enter>"));
    let other_screen = super::pr::screen_text(&ctx);
    assert!(other_screen.contains("Message sent"), "{other_screen}");
    listened(other_branch);
    wait_for_listeners(&ctx.dir, 0);
}

/// The status view has a "Listening agents" section showing each active listener's details
/// (name, scope, session, pid) even before a local PR file exists, and `{agent-session}` commands
/// can target a listener row directly.
#[test]
fn status_view_shows_listening_agents_section_with_details_and_session() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    with_session_command(&mut ctx);

    let branch_listener =
        listen_args_in_background(&ctx.dir, &["--agent", "claude", "--agent-session", "%7"]);
    let files_listener = listen_args_in_background(&ctx.dir, &["--workspace", "--agent", "codex"]);
    wait_for_listeners(&ctx.dir, 2);

    let mut app = init_app(&mut ctx);
    let screen = super::pr::screen_text(&ctx);
    assert!(screen.contains("Listening agents"), "{screen}");
    assert!(screen.contains("claude"), "{screen}");
    assert!(!screen.contains("PR + files"), "{screen}");
    assert!(screen.contains("session %7"), "{screen}");
    assert!(!screen.contains("pid "), "{screen}");
    assert!(screen.contains("codex"), "{screen}");
    assert!(screen.contains("files"), "{screen}");

    // `{agent-session}` works on the listener row in the status view.
    ctx.update(&mut app, keys("/claude<enter>t"));
    let session = fs::read_to_string(ctx.dir.join(".git/session"))
        .unwrap_or_else(|e| panic!("{e}: {}", ctx.redact_buffer()));
    assert_eq!(session, "%7\n");

    // Wake both listeners and verify the section disappears.
    ctx.update(&mut app, keys(".lines<enter>@wake-one<enter>"));
    wait_for_listeners(&ctx.dir, 1);
    ctx.update(&mut app, keys("@wake-two<enter>"));
    listened(branch_listener);
    listened(files_listener);
    wait_for_listeners(&ctx.dir, 0);

    ctx.update(&mut app, keys("qgr"));
    let screen = super::pr::screen_text(&ctx);
    assert!(!screen.contains("Listening agents"), "{screen}");
}

/// Pressing `i` on a file header in a PR creates a file-scoped thread.
#[test]
fn i_on_a_pr_file_header_creates_a_file_scoped_thread() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let mut app = init_app(&mut ctx);

    ctx.update(
        &mut app,
        keys("OO/added.txt<enter>ifile-level pr note<ctrl+s>"),
    );

    let screen = super::pr::screen_text(&ctx);
    assert!(screen.contains("file-level pr note"), "{screen}");
    let shown = review_cli(&ctx.dir, &["show"]);
    assert!(shown.contains("## added.txt (file)"), "{shown}");
    assert!(shown.contains("file-level pr note"), "{shown}");
}

/// `@agent` in a message routes it only to the listener with `--agent <name>`, leaving other
/// listeners waiting, and pre-fills `--agent <name>` in the reply instructions.
#[test]
fn at_mention_routes_message_to_named_listener_only() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);

    let neon = listen_args_in_background(&ctx.dir, &["--agent", "neon1"]);
    let claude = listen_args_in_background(&ctx.dir, &["--agent", "claude2"]);
    wait_for_listeners(&ctx.dir, 2);

    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys("OOgg@@neon1 check this<enter>"));
    let neon_msg = listened(neon);
    assert!(neon_msg.contains("@neon1 check this"), "{neon_msg}");
    assert!(neon_msg.contains("--agent neon1"), "{neon_msg}");
    assert!(
        still_listening(&claude),
        "claude2 should still be waiting for its own message"
    );

    ctx.update(&mut app, keys("@check this @claude2<enter>"));
    let claude_msg = listened(claude);
    assert!(claude_msg.contains("@claude2"), "{claude_msg}");
    assert!(claude_msg.contains("--agent claude2"), "{claude_msg}");
}

/// Mentioning multiple agents in one message delivers a copy to each mentioned listener.
#[test]
fn at_mention_of_multiple_agents_delivers_to_each() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);

    let neon = listen_args_in_background(&ctx.dir, &["--agent", "neon1"]);
    let claude = listen_args_in_background(&ctx.dir, &["--agent", "claude2"]);
    wait_for_listeners(&ctx.dir, 2);

    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys("OOgg@@neon1 @claude2 both look<enter>"));

    let neon_msg = listened(neon);
    let claude_msg = listened(claude);
    assert!(neon_msg.contains("both look"), "{neon_msg}");
    assert!(claude_msg.contains("both look"), "{claude_msg}");
}

/// In the `@` message prompt, typing `@<prefix>` shows matching listening agents and `Tab`
/// completes the agent name.
#[test]
fn at_prompt_tab_completes_listening_agent_names() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);

    let neon = listen_args_in_background(&ctx.dir, &["--agent", "neon1"]);
    let claude = listen_args_in_background(&ctx.dir, &["--agent", "claude2"]);
    wait_for_listeners(&ctx.dir, 2);

    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys("OOgg@@n"));
    let prompt_screen = ctx.redact_buffer();
    assert!(
        prompt_screen.contains("@neon1"),
        "expected @neon1 completion suggestion:\n{prompt_screen}"
    );
    assert!(
        !prompt_screen.contains("@claude2"),
        "did not expect non-matching @claude2:\n{prompt_screen}"
    );

    ctx.update(&mut app, keys("@@n<tab>please check<enter>"));
    let neon_msg = listened(neon);
    assert!(neon_msg.contains("@neon1 please check"), "{neon_msg}");
    assert!(
        still_listening(&claude),
        "claude2 should not have received neon1's message"
    );

    // Clean up claude listener.
    ctx.update(&mut app, keys("@@claude2 done<enter>"));
    listened(claude);
}

/// Multiple `@agent` mentions are refused unless they are all at the beginning of the message;
/// a single inline mention is allowed, and the confirmation says who the message was sent to.
#[test]
fn multiple_non_leading_at_mentions_are_refused() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);

    let neon = listen_args_in_background(&ctx.dir, &["--agent", "neon1"]);
    let claude = listen_args_in_background(&ctx.dir, &["--agent", "claude2"]);
    wait_for_listeners(&ctx.dir, 2);

    let mut app = init_app(&mut ctx);
    ctx.update(
        &mut app,
        keys("OOgg@@neon1 review this, and @claude2 draw a diagram<enter>"),
    );
    let screen = super::pr::screen_text(&ctx);
    assert!(
        screen.contains("sends a copy of the whole message to every mentioned agent"),
        "expected refusal message:\n{screen}"
    );
    assert!(still_listening(&neon), "neon1 should not have been woken");
    assert!(
        still_listening(&claude),
        "claude2 should not have been woken"
    );

    // Leading multiple mentions succeed and report recipients.
    ctx.update(&mut app, keys("@@neon1 @claude2 review this<enter>"));
    let after = ctx.redact_buffer();
    assert!(
        after.contains("Message sent to @neon1, @claude2"),
        "expected recipients in confirmation:\n{after}"
    );
    listened(neon);
    listened(claude);
}

/// Pressing `i` on the review summary row creates a whole-review local-only thread rendered under
/// the summary, and `threads show` prints it under `## Review`.
#[test]
fn i_on_review_summary_creates_whole_review_local_only_thread() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let mut app = init_app(&mut ctx);

    ctx.update(&mut app, keys("OOggioverall architecture note<ctrl+s>"));

    let screen = super::pr::screen_text(&ctx);
    assert!(screen.contains("overall architecture note"), "{screen}");
    assert!(screen.contains("local-only"), "{screen}");
    let shown = review_cli(&ctx.dir, &["show"]);
    assert!(shown.contains("## Review"), "{shown}");
    assert!(shown.contains("overall architecture note"), "{shown}");
}

/// `delta tui threads comment` without `--path` or `--line` creates a whole-review local-only
/// thread, and refuses `--draft` or `--line` without `--path`.
#[test]
fn threads_comment_without_path_creates_whole_review_local_only_thread() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);

    // `--draft` is refused for whole-review comments.
    let draft_err = review_cli_with_input(&ctx.dir, &["comment", "--draft"], "nope\n")
        .unwrap_err()
        .to_string();
    assert!(draft_err.contains("local-only"), "{draft_err}");

    // `--line` without `--path` is refused.
    let line_err = review_cli_with_input(&ctx.dir, &["comment", "--line", "1"], "nope\n")
        .unwrap_err()
        .to_string();
    assert!(line_err.contains("--path"), "{line_err}");

    // No `--path` or `--line` succeeds as a whole-review local-only thread.
    review_cli_with_input(&ctx.dir, &["comment"], "high-level feedback\n").unwrap();
    let shown = review_cli(&ctx.dir, &["show"]);
    assert!(shown.contains("## Review"), "{shown}");
    assert!(shown.contains("high-level feedback"), "{shown}");
    assert!(shown.contains("local-only"), "{shown}");
}

/// An unlinked local branch review says `Review into <base>` without `PR` or `not on GitHub`,
/// and `delta tui review` is the CLI subcommand for review operations.
#[test]
fn local_review_summary_uses_review_terminology_without_pr() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let mut app = init_app(&mut ctx);

    ctx.update(&mut app, keys("OO"));
    let header = line_with(&ctx, "Review into main");
    assert_eq!(
        header.trim_end_matches('|').trim(),
        format!("{}/feature · Review into main · 2 commits", repo_name(&ctx))
    );
    assert!(!header.contains("PR"), "{header}");
    assert!(!header.contains("not on GitHub"), "{header}");
}
