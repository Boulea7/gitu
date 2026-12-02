//! The file view: a file whole, as committed, opened with `.`, whose lines take comments. They are
//! kept in the branch's files review, apart from its PR, for an agent to answer.

use super::local_pr::{answer_as_printed, init_app, review_cli, setup};
use super::*;

/// `setup`, with `notes.md` committed on `feature`.
fn setup_notes(ctx: &mut TestContext) {
    setup(ctx);
    commit(&ctx.dir, "notes.md", "# Notes\nhello world\nthe end\n");
}

/// The row the cursor is on.
fn cursor_row(ctx: &TestContext) -> String {
    let screen = ctx.redact_buffer();
    screen
        .lines()
        .find(|line| line.starts_with('▌'))
        .unwrap_or_else(|| panic!("no cursor:\n{screen}"))
        .to_owned()
}

/// Where `ctx.dir`'s workspace threads are recorded.
fn files_review(ctx: &TestContext) -> serde_json::Value {
    let path = crate::threads::workspace::store_path_for_root(&ctx.dir);
    serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap()
}

/// `.` on a line of a diff opens its file whole, as committed, at that line.
#[test]
fn dot_on_a_diff_line_opens_the_file_whole_at_the_line() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys("OO/new<enter>"));

    ctx.update(&mut app, keys("."));

    let screen = ctx.redact_buffer();
    assert!(cursor_row(&ctx).contains("new"), "{screen}");
    assert!(!screen.contains("added.txt"), "{screen}");
}

/// `.` anywhere else opens a picker of the files git tracks, and the one picked opens.
#[test]
fn dot_elsewhere_picks_a_file_to_open() {
    let mut ctx = setup_clone!();
    setup_notes(&mut ctx);
    let mut app = init_app(&mut ctx);

    ctx.update(&mut app, keys("."));
    let screen = ctx.redact_buffer();
    assert!(screen.contains("Open file"), "{screen}");
    assert!(screen.contains("notes.md"), "{screen}");
    assert!(screen.contains("lines.txt"), "{screen}");

    ctx.update(&mut app, keys(".notes<enter>"));
    let screen = ctx.redact_buffer();
    assert!(screen.contains("hello world"), "{screen}");
}

/// In the file view, `.` picks another file.
#[test]
fn dot_in_the_file_view_picks_a_file() {
    let mut ctx = setup_clone!();
    setup_notes(&mut ctx);
    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys(".notes<enter>/hello<enter>"));

    ctx.update(&mut app, keys("."));

    let screen = ctx.redact_buffer();
    assert!(screen.contains("Open file"), "{screen}");
}

/// The file view shows the working tree version of the file, including uncommitted edits,
/// without a synthetic `@@` hunk header.
#[test]
fn the_file_view_shows_working_tree_changes_without_hunk_header() {
    let mut ctx = setup_clone!();
    setup_notes(&mut ctx);
    fs::write(ctx.dir.join("notes.md"), "# Notes\nchanged in worktree\n").unwrap();
    let mut app = init_app(&mut ctx);

    ctx.update(&mut app, keys(".notes<enter>"));

    let screen = super::pr::screen_text(&ctx);
    assert!(screen.contains("changed in worktree"), "{screen}");
    assert!(!screen.contains("hello world"), "{screen}");
    assert!(!screen.contains("@@"), "{screen}");
}

/// Comments in the file view follow their line when the working tree file is edited without
/// committing.
#[test]
fn file_view_comments_follow_working_tree_edits() {
    let mut ctx = setup_clone!();
    setup_notes(&mut ctx);
    let mut app = init_app(&mut ctx);
    ctx.update(
        &mut app,
        keys(".notes<enter>/hello<enter>ifix this<ctrl+s>"),
    );

    // Insert two lines above "hello world" in the working tree (no commit).
    fs::write(
        ctx.dir.join("notes.md"),
        "# Notes\nline a\nline b\nhello world\nthe end\n",
    )
    .unwrap();

    let shown = review_cli(&ctx.dir, &["show", "--workspace"]);
    assert!(
        shown.contains("## notes.md:4"),
        "expected comment to follow line 2 -> line 4:\n{shown}"
    );
    assert!(shown.contains("fix this"), "{shown}");
}

/// `delta tui <file>` opens the file directly in the file view.
#[test]
fn cli_file_argument_opens_file_directly() {
    let mut ctx = setup_clone!();
    setup_notes(&mut ctx);
    fs::write(ctx.dir.join("draft.md"), "# Draft\nuntracked content\n").unwrap();

    let args = crate::cli::try_parse_with(
        <crate::cli::Args as clap::CommandFactory>::command(),
        ["gitu", "draft.md"],
    )
    .unwrap();
    assert_eq!(args.file.as_deref(), Some(std::path::Path::new("draft.md")));
    assert!(args.command.is_none());

    let mut app = ctx.init_app_with_args(ctx.dir.clone(), args);
    ctx.update(&mut app, vec![]);
    let screen = super::pr::screen_text(&ctx);
    assert!(screen.contains("untracked content"), "{screen}");
    assert!(!screen.contains("@@"), "{screen}");
}

/// A comment on a line of the file view is local-only, in the branch's files review: there is no
/// PR to post it to.
#[test]
fn a_comment_in_the_file_view_is_local_only_in_the_files_review() {
    let mut ctx = setup_clone!();
    setup_notes(&mut ctx);
    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys(".notes<enter>/hello<enter>"));

    ctx.update(&mut app, keys("imake it louder<ctrl+s>"));

    let screen = ctx.redact_buffer();
    assert!(screen.contains("make it louder"), "{screen}");
    let file = files_review(&ctx);
    let thread = &file["threads"][0];
    assert_eq!(thread["anchor"]["path"], "notes.md", "{file}");
    assert_eq!(thread["anchor"]["line"], 2, "{file}");
    assert!(thread["comments"][0]["review"].is_null(), "{file}");

    let shown = review_cli(&ctx.dir, &["show", "--workspace"]);
    assert!(shown.contains("## notes.md:2"), "{shown}");
    assert!(shown.contains("make it louder"), "{shown}");
}

/// A comment in the files review can't move to a draft review: there is no PR to post it to.
#[test]
fn a_comment_in_the_files_review_stays_local_only() {
    let mut ctx = setup_clone!();
    setup_notes(&mut ctx);
    let mut app = init_app(&mut ctx);
    ctx.update(
        &mut app,
        keys(".notes<enter>/hello<enter>imake it louder<ctrl+s>/louder<enter>"),
    );

    ctx.update(&mut app, keys("p"));

    let screen = super::pr::screen_text(&ctx);
    assert!(
        screen.contains("A comment on a file is local-only"),
        "{screen}"
    );
    assert!(files_review(&ctx)["threads"][0]["comments"][0]["review"].is_null());
}

/// `@` in the file view sends a message that `listen` prints, saying how to answer it: with
/// `--base` the branch, which is the files review's.
#[test]
fn at_in_the_file_view_sends_a_message_listen_prints_with_how_to_answer() {
    let mut ctx = setup_clone!();
    setup_notes(&mut ctx);
    let mut app = init_app(&mut ctx);
    ctx.update(
        &mut app,
        keys(".notes<enter>/hello<enter>imake it louder<ctrl+s>/louder<enter>"),
    );
    let thread = files_review(&ctx)["threads"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    ctx.update(&mut app, keys("@<enter>"));

    let printed = review_cli(&ctx.dir, &["listen"]);
    assert!(printed.contains("on workspace "), "{printed}");
    assert!(printed.contains("--workspace"), "{printed}");
    assert!(printed.contains(&thread), "{printed}");
    assert!(printed.contains("## notes.md:2"), "{printed}");
}

/// The command a message from the file view says to answer with replies in the files review.
#[test]
fn a_message_from_the_file_view_says_how_to_answer_it() {
    let mut ctx = setup_clone!();
    setup_notes(&mut ctx);
    let mut app = init_app(&mut ctx);
    ctx.update(
        &mut app,
        keys(".notes<enter>/hello<enter>imake it louder<ctrl+s>/louder<enter>@<enter>"),
    );
    let printed = review_cli(&ctx.dir, &["listen"]);

    answer_as_printed(&ctx.dir, &printed, "", "🤖 louder now").unwrap();

    let file = files_review(&ctx);
    let reply = &file["threads"][0]["comments"][1];
    assert_eq!(reply["body"], "🤖 louder now", "{file}");
    assert_eq!(reply["agent"], "bot", "{file}");
}

/// The files review is not a PR: the branch's PR opens as before.
#[test]
fn the_files_review_is_not_a_pr() {
    let mut ctx = setup_clone!();
    setup_notes(&mut ctx);
    let mut app = init_app(&mut ctx);
    ctx.update(
        &mut app,
        keys(".notes<enter>/hello<enter>imake it louder<ctrl+s>"),
    );

    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys("OO"));

    let screen = ctx.redact_buffer();
    assert!(screen.contains("added: added.txt"), "{screen}");
}

/// On the base branch, which has no PR, the file view takes comments too.
#[test]
fn the_file_view_takes_comments_on_the_base_branch() {
    let mut ctx = setup_clone!();
    setup_notes(&mut ctx);
    run(&ctx.dir, &["git", "checkout", "main"]);
    let mut app = init_app(&mut ctx);

    ctx.update(&mut app, keys(".lines<enter>/old<enter>ifix this<ctrl+s>"));

    let shown = review_cli(&ctx.dir, &["show", "--workspace"]);
    assert!(shown.contains("## lines.txt:2"), "{shown}");
    assert!(shown.contains("fix this"), "{shown}");
}

/// The files review has nothing to do with GitHub: an agent answers a comment in it whatever
/// GitHub has of the branch, as when GitHub's `main` is at a commit this repository hasn't fetched.
#[test]
fn an_agent_answers_in_the_files_review_whatever_github_has() {
    let mut ctx = setup_clone!();
    setup_notes(&mut ctx);
    run(&ctx.dir, &["git", "checkout", "main"]);
    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys(".lines<enter>/old<enter>ifix this<ctrl+s>"));
    let file = files_review(&ctx);
    let thread = file["threads"][0]["id"].as_str().unwrap().to_owned();

    super::local_pr::review_cli_with_input(
        &ctx.dir,
        &["reply", &thread, "--workspace", "--agent", "claude"],
        "Done.\n",
    )
    .unwrap();

    let shown = review_cli(&ctx.dir, &["show", "--workspace"]);
    assert!(shown.contains("Done."), "{shown}");
}

/// Adding a comment or reply in the file view says it is local-only, not that it was added to a
/// draft review.
#[test]
fn a_comment_and_reply_in_the_file_view_say_local_only_not_draft_review() {
    let mut ctx = setup_clone!();
    setup_notes(&mut ctx);
    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys(".notes<enter>/hello<enter>"));

    ctx.update(&mut app, keys("imake it louder<ctrl+s>"));
    let screen = super::pr::screen_text(&ctx);
    assert!(screen.contains("Comment added, local-only"), "{screen}");
    assert!(!screen.contains("draft review"), "{screen}");

    ctx.update(&mut app, keys("/louder<enter>iactually keep it<ctrl+s>"));
    let screen = super::pr::screen_text(&ctx);
    assert!(screen.contains("Comment added, local-only"), "{screen}");
    assert!(!screen.contains("draft review"), "{screen}");
}

/// A fake markdown renderer that checks `OSC1717=V1`, `--columns`, and `--file-name`, reads raw
/// markdown on stdin, and emits OSC 1717 records for a heading + underline, a blank separator, and
/// body lines.
fn fake_markdown_renderer() -> Vec<String> {
    [
        "sh",
        "-c",
        r##"
file=""
while [ $# -gt 0 ]; do
    case "$1" in
        --file-name) file="$2"; shift 2 ;;
        --columns) shift 2 ;;
        *) shift ;;
    esac
done
[ "$OSC1717" = "V1" ] || { echo "missing OSC1717=V1" >&2; exit 1; }
printf '\033]1717;1\033\\\n'
n=0
while IFS= read -r line; do
    n=$((n + 1))
    case "$line" in
        "# "*)
            title="${line#\# }"
            printf '\033]1717;1;c;%d;;%s\033\\%s\n' "$n" "$file" "$title"
            printf '\033]1717;1;c;%d;;%s\033\\═════\n' "$n" "$file"
            ;;
        "")
            printf '\n'
            ;;
        *)
            printf '\033]1717;1;c;%d;;%s\033\\%s\n' "$n" "$file" "$line"
            ;;
    esac
done
"##,
        "fake-mdcat",
    ]
    .map(String::from)
    .to_vec()
}

/// Opening a markdown file in the file view renders it with `markdown_renderer` (keeping blank
/// separator lines), and commenting on rendered lines anchors to their source lines and places
/// threads after continuation rows such as heading underlines.
#[test]
fn markdown_file_uses_markdown_renderer_and_takes_comments_on_source_lines() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    commit(&ctx.dir, "notes.md", "# Notes\n\nhello world\nthe end\n");
    ctx.config().general.markdown_renderer.command = fake_markdown_renderer();
    let mut app = init_app(&mut ctx);

    ctx.update(&mut app, keys(".notes<enter>"));
    let screen = ctx.redact_buffer();
    assert!(screen.contains("Notes"), "{screen}");
    assert!(screen.contains("═════"), "{screen}");
    assert!(!screen.contains("# Notes"), "{screen}");
    assert!(screen.contains("hello world"), "{screen}");

    // The blank separator line between the heading underline and the paragraph is preserved.
    let rows: Vec<&str> = screen.lines().collect();
    let underline_i = rows
        .iter()
        .position(|l| l.contains("═════"))
        .expect("underline row");
    let hello_i = rows
        .iter()
        .position(|l| l.contains("hello world"))
        .expect("hello row");
    assert!(
        hello_i > underline_i + 1,
        "expected blank separator between underline and paragraph:\n{screen}"
    );

    // Comment on the heading (source line 1): thread renders below its underline.
    ctx.update(&mut app, keys("/Notes<enter>irename heading<ctrl+s>"));
    let screen = ctx.redact_buffer();
    let rows: Vec<&str> = screen.lines().collect();
    let underline_i = rows
        .iter()
        .position(|l| l.contains("═════"))
        .expect("underline row");
    let comment_i = rows
        .iter()
        .position(|l| l.contains("rename heading"))
        .expect("comment row");
    assert!(
        comment_i > underline_i,
        "comment on heading should appear below its underline:\n{screen}"
    );

    // Comment on the paragraph (source line 3).
    ctx.update(&mut app, keys("/hello<enter>icheck wording<ctrl+s>"));

    let shown = review_cli(&ctx.dir, &["show", "--workspace"]);
    assert!(shown.contains("## notes.md:1"), "{shown}");
    assert!(shown.contains("rename heading"), "{shown}");
    assert!(shown.contains("## notes.md:3"), "{shown}");
    assert!(shown.contains("check wording"), "{shown}");
}

/// Non-markdown files in the file view still use `diff_renderer`, not `markdown_renderer`.
#[test]
fn non_markdown_file_ignores_markdown_renderer() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    ctx.config().general.markdown_renderer.command =
        ["sh", "-c", "echo SHOULD_NOT_RUN >&2; exit 1"]
            .map(String::from)
            .to_vec();
    let mut app = init_app(&mut ctx);

    ctx.update(&mut app, keys(".lines<enter>"));
    let screen = super::pr::screen_text(&ctx);
    assert!(screen.contains("new"), "{screen}");
    assert!(!screen.contains("SHOULD_NOT_RUN"), "{screen}");
}

/// `delta tui review import` imports structured threads (matching quotes or block context to
/// working-tree lines, or attaching page-level threads to the file), is idempotent on re-import,
/// and preserves local replies.
#[test]
fn review_import_anchors_quotes_is_idempotent_and_shows_in_file_view() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    fs::write(
        ctx.dir.join("doc.md"),
        "# Design\n\nWe should **decouple** streams from workflow tasks.\n\nSecond paragraph.\n",
    )
    .unwrap();

    let payload = serde_json::json!({
        "threads": [
            {
                "id": "notion-disc-1",
                "quote": "decouple streams",
                "context": "We should decouple streams from workflow tasks.",
                "resolved": false,
                "comments": [
                    {
                        "id": "notion-c-1",
                        "author": "Roey Berman",
                        "body": "Agree with decoupling.",
                        "created_at": "2026-11-25T18:33:00Z"
                    }
                ]
            },
            {
                "id": "notion-disc-2",
                "resolved": true,
                "comments": [
                    {
                        "id": "notion-c-2",
                        "author": "Max",
                        "body": "Overall looks good."
                    }
                ]
            }
        ]
    });

    super::local_pr::review_cli_with_input(
        &ctx.dir,
        &["import", "--path", "doc.md"],
        &payload.to_string(),
    )
    .unwrap();

    // Re-importing with a new reply updates the existing thread without duplicating it.
    let updated = serde_json::json!({
        "threads": [
            {
                "id": "notion-disc-1",
                "quote": "decouple streams",
                "context": "We should decouple streams from workflow tasks.",
                "resolved": false,
                "comments": [
                    {
                        "id": "notion-c-1",
                        "author": "Roey Berman",
                        "body": "Agree with decoupling.",
                        "created_at": "2026-11-25T18:33:00Z"
                    },
                    {
                        "id": "notion-c-3",
                        "author": "Dan Davison",
                        "body": "Sounds good.",
                        "created_at": "2026-11-25T19:00:00Z"
                    }
                ]
            }
        ]
    });
    super::local_pr::review_cli_with_input(
        &ctx.dir,
        &["import", "--path", "doc.md"],
        &updated.to_string(),
    )
    .unwrap();

    let shown = review_cli(&ctx.dir, &["show", "--workspace"]);
    assert!(shown.contains("## doc.md:3"), "{shown}");
    assert_eq!(
        shown.matches("Agree with decoupling.").count(),
        1,
        "{shown}"
    );
    assert!(shown.contains("Roey Berman"), "{shown}");
    assert!(shown.contains("Sounds good."), "{shown}");
    assert!(shown.contains("Overall looks good."), "{shown}");

    // Opens directly in `delta tui doc.md` with the imported thread rendered inline.
    let args = crate::cli::try_parse_with(
        <crate::cli::Args as clap::CommandFactory>::command(),
        ["gitu", "doc.md"],
    )
    .unwrap();
    let mut app = ctx.init_app_with_args(ctx.dir.clone(), args);
    ctx.update(&mut app, keys("/Agree<enter>"));
    let screen = super::pr::screen_text(&ctx);
    assert!(screen.contains("Agree with decoupling."), "{screen}");
    assert!(screen.contains("Roey Berman"), "{screen}");
}

/// A key bound to `comment_editor.comment_submit_and_message` saves the comment and immediately
/// sends a message to the agent for that thread without opening the `@` prompt.
#[test]
fn comment_submit_and_message_saves_comment_and_sends_agent_message() {
    let mut ctx = setup_clone!();
    setup_notes(&mut ctx);
    ctx.config().bindings.push_test(
        crate::bindings::Binding::parse(
            crate::menu::Menu::CommentEditor,
            "alt+enter",
            crate::ops::Op::CommentSubmitAndMessage,
        )
        .unwrap(),
    );
    let mut app = init_app(&mut ctx);

    ctx.update(
        &mut app,
        keys(".notes<enter>/hello<enter>iexplain this<alt+enter>"),
    );

    let review = files_review(&ctx);
    assert_eq!(review["threads"].as_array().unwrap().len(), 1, "{review}");
    let thread_id = review["threads"][0]["id"].as_str().unwrap();
    assert_eq!(
        review["threads"][0]["comments"][0]["body"].as_str(),
        Some("explain this")
    );
    let messages = review["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 1, "{review}");
    assert_eq!(messages[0]["thread"].as_str(), Some(thread_id));
    assert_eq!(
        messages[0]["body"].as_str(),
        Some("Please respond to this thread")
    );
}

/// By default in the comment box, `enter` saves the comment while `shift+enter` and `ctrl+j`
/// insert newlines.
#[test]
fn enter_saves_comment_and_shift_enter_or_ctrl_j_inserts_newline() {
    let mut ctx = setup_clone!();
    setup_notes(&mut ctx);
    let mut app = init_app(&mut ctx);

    ctx.update(
        &mut app,
        keys(".notes<enter>/hello<enter>iline one<shift+enter>line two<ctrl+j>line three<enter>"),
    );

    let review = files_review(&ctx);
    assert_eq!(review["threads"].as_array().unwrap().len(), 1, "{review}");
    assert_eq!(
        review["threads"][0]["comments"][0]["body"].as_str(),
        Some("line one\nline two\nline three")
    );
}

/// `esc` closes an empty or unchanged comment box immediately, and asks for confirmation before
/// discarding unsaved text.
#[test]
fn esc_closes_empty_comment_box_and_confirms_discard_when_modified() {
    let mut ctx = setup_clone!();
    setup_notes(&mut ctx);
    let mut app = init_app(&mut ctx);

    // Empty box closes immediately on esc.
    ctx.update(&mut app, keys(".notes<enter>/hello<enter>i<esc>"));
    let screen = super::pr::screen_text(&ctx);
    assert!(!screen.contains("New comment"), "{screen}");

    // Non-empty box asks to confirm; `n` keeps editing, `y` discards.
    ctx.update(&mut app, keys("idraft<esc>n!"));
    let screen = super::pr::screen_text(&ctx);
    assert!(screen.contains("draft!"), "{screen}");

    ctx.update(&mut app, keys("<esc>y"));
    let screen = super::pr::screen_text(&ctx);
    assert!(!screen.contains("draft!"), "{screen}");
    assert!(!screen.contains("New comment"), "{screen}");

    // Save a comment, then press `e` and `esc` without editing: closes immediately.
    ctx.update(&mut app, keys("isaved<enter>/saved<enter>e<esc>"));
    let screen = super::pr::screen_text(&ctx);
    assert!(!screen.contains("Edit comment"), "{screen}");
    assert!(screen.contains("saved"), "{screen}");
}

/// `?` in the file view lists comment and comment-editor keys under `Comments` and
/// `Comment editor`, without GitHub PR-only keys (`Toggle viewed`, `Open in GitHub`, `p`).
#[test]
fn help_in_file_view_shows_comments_and_comment_editor_without_pr_only_keys() {
    let mut ctx = setup_clone!();
    setup_notes(&mut ctx);
    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys(".notes<enter>/hello<enter>"));
    ctx.resize(&mut app, &[(120, 40)]);

    ctx.update(&mut app, keys("?"));
    let screen = ctx.redact_buffer();
    assert!(screen.contains("Threads"), "{screen}");
    assert!(screen.contains("Write a comment"), "{screen}");
    assert!(screen.contains("Send message"), "{screen}");
    assert!(screen.contains("Comment editor"), "{screen}");
    assert!(screen.contains("Save comment"), "{screen}");
    assert!(screen.contains("Insert newline"), "{screen}");
    assert!(!screen.contains("Toggle viewed"), "{screen}");
    assert!(!screen.contains("Open in GitHub"), "{screen}");

    // On a saved comment, `?` shows Reply, Edit comment, Delete comment, Send message.
    ctx.update(&mut app, keys("<esc>imyremark<enter>/myremark<enter>?"));
    let screen = ctx.redact_buffer();
    assert!(screen.contains("Threads"), "{screen}");
    assert!(screen.contains("Reply"), "{screen}");
    assert!(screen.contains("Edit comment"), "{screen}");
    assert!(screen.contains("Delete comment"), "{screen}");
    assert!(screen.contains("Send message"), "{screen}");
    assert!(!screen.contains("Toggle viewed"), "{screen}");
    assert!(!screen.contains("Open in GitHub"), "{screen}");
    assert!(!screen.contains("Move between"), "{screen}");
}

/// The CLI separates universal `threads` commands from PR-only `pr` commands, and accepts
/// `--root` / `--workspace` on `threads` commands.
#[test]
fn cli_threads_and_pr_subcommands_parse() {
    let parse = |argv: &[&str]| {
        crate::cli::try_parse_with(
            <crate::cli::Args as clap::CommandFactory>::command(),
            argv.iter().copied(),
        )
    };
    parse(&["gitu", "threads", "show", "--workspace"]).expect("threads show --workspace");
    parse(&["gitu", "threads", "show", "--root", "/tmp/proj"]).expect("threads show --root");
    parse(&[
        "gitu",
        "threads",
        "comment",
        "--path",
        "notes.md",
        "--line",
        "2",
        "--root",
        "/tmp/proj",
    ])
    .expect("threads comment --root");
    parse(&["gitu", "threads", "reply", "t1", "--workspace"]).expect("threads reply --workspace");
    parse(&["gitu", "threads", "listen", "--root", "/tmp/proj"]).expect("threads listen --root");
    parse(&["gitu", "review", "sync"]).expect("review sync");
    parse(&["gitu", "review", "fetch"]).expect("review fetch");
    parse(&["gitu", "review", "move", "c1", "--local"]).expect("review move");
}

/// Workspace file threads are scoped to the worktree, not to a git branch: switching branches
/// preserves threads on working-tree files.
#[test]
fn file_view_threads_persist_across_branch_switches() {
    let mut ctx = setup_clone!();
    setup_notes(&mut ctx);
    let mut app = init_app(&mut ctx);
    ctx.update(
        &mut app,
        keys(".notes<enter>/hello<enter>ikeep across branches<ctrl+s>"),
    );

    run(&ctx.dir, &["git", "checkout", "main"]);
    fs::write(ctx.dir.join("notes.md"), "# Notes\nhello world\nthe end\n").unwrap();

    let mut app = init_app(&mut ctx);
    ctx.update(&mut app, keys(".notes<enter>"));
    let screen = super::pr::screen_text(&ctx);
    assert!(
        screen.contains("keep across branches"),
        "expected workspace thread to persist after switching branches:\n{screen}"
    );
}

/// Opening a file and commenting on it works in a freshly initialized git repo with no commits.
#[test]
fn file_view_opens_and_takes_comments_without_head_commit() {
    let mut ctx = setup_clone!();
    ctx.config().general.experimental = true;
    let empty_repo = ctx.dir.join("empty-repo");
    fs::create_dir_all(&empty_repo).unwrap();
    run(&empty_repo, &["git", "init"]);
    fs::write(empty_repo.join("notes.md"), "# Notes\nhello world\n").unwrap();

    let args = crate::cli::try_parse_with(
        <crate::cli::Args as clap::CommandFactory>::command(),
        ["gitu", "notes.md"],
    )
    .unwrap();
    let mut app = ctx.init_app_with_args(empty_repo, args);
    ctx.update(&mut app, keys("/hello<enter>ifirst comment<ctrl+s>"));
    let screen = super::pr::screen_text(&ctx);
    assert!(screen.contains("first comment"), "{screen}");
}

/// `delta tui <file>` and `delta tui threads --root <dir>` work completely outside a git repo.
#[test]
fn file_view_and_threads_cli_work_outside_a_git_repo() {
    let mut ctx = setup_clone!();
    ctx.config().general.experimental = true;
    let standalone = std::env::temp_dir().join(format!(
        "gitu-standalone-dir-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&standalone).unwrap();
    let notes = standalone.join("notes.md");
    fs::write(&notes, "# Notes\nhello standalone\n").unwrap();

    let args = crate::cli::try_parse_with(
        <crate::cli::Args as clap::CommandFactory>::command(),
        [
            "gitu",
            notes.to_str().unwrap(),
            "--root",
            standalone.to_str().unwrap(),
        ],
    )
    .unwrap();
    let mut app = ctx.init_app_without_repo(args);
    ctx.update(
        &mut app,
        keys("/standalone<enter>iexplain this<ctrl+s>/explain<enter>@<enter>"),
    );
    let screen = super::pr::screen_text(&ctx);
    assert!(screen.contains("explain this"), "{screen}");

    let root_str = standalone.to_str().unwrap();
    let listened = review_cli(&standalone, &["listen", "--root", root_str]);
    assert!(listened.contains("explain this"), "{listened}");
    assert!(listened.contains("--root "), "{listened}");

    let store_path = crate::threads::workspace::store_path_for_root(&standalone);
    let store: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&store_path).unwrap()).unwrap();
    let thread_id = store["threads"][0]["id"].as_str().unwrap();
    super::local_pr::review_cli_with_input(
        &standalone,
        &["reply", thread_id, "--root", root_str, "--agent", "bot"],
        "Explained.\n",
    )
    .unwrap();

    let shown = review_cli(&standalone, &["show", "--root", root_str]);
    assert!(shown.contains("Explained."), "{shown}");
    let _ = fs::remove_dir_all(&standalone);
}

/// `threads show` and agent messages quote 5 lines of context before and after the anchored line.
#[test]
fn threads_show_and_messages_quote_five_lines_of_context() {
    let mut ctx = setup_clone!();
    setup(&mut ctx);
    let content = (1..=15)
        .map(|n| format!("line-{n:02}"))
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    commit(&ctx.dir, "long.txt", &content);
    let mut app = init_app(&mut ctx);
    ctx.update(
        &mut app,
        keys(".long<enter>/line-08<enter>icheck middle<ctrl+s>"),
    );

    let shown = review_cli(&ctx.dir, &["show", "--workspace"]);
    assert!(shown.contains("  line-03\n"), "{shown}");
    assert!(shown.contains("  line-07\n"), "{shown}");
    assert!(shown.contains("> line-08\n"), "{shown}");
    assert!(shown.contains("  line-09\n"), "{shown}");
    assert!(shown.contains("  line-13\n"), "{shown}");
    assert!(!shown.contains("line-02"), "{shown}");
    assert!(!shown.contains("line-14"), "{shown}");
}

/// Pressing `i` on the file header in the file view creates a file-scoped thread (`Subject::File`).
#[test]
fn i_on_a_file_header_creates_a_file_scoped_thread() {
    let mut ctx = setup_clone!();
    setup_notes(&mut ctx);
    let mut app = init_app(&mut ctx);

    ctx.update(&mut app, keys(".notes<enter>ggioverall file note<ctrl+s>"));

    let screen = super::pr::screen_text(&ctx);
    assert!(screen.contains("overall file note"), "{screen}");
    let shown = review_cli(&ctx.dir, &["show", "--workspace"]);
    assert!(shown.contains("## notes.md (file)"), "{shown}");
    assert!(shown.contains("overall file note"), "{shown}");
}

/// `delta tui threads comment` without `--line` creates a file-scoped thread.
#[test]
fn threads_comment_without_line_creates_a_file_scoped_thread() {
    let mut ctx = setup_clone!();
    setup_notes(&mut ctx);

    super::local_pr::review_cli_with_input(
        &ctx.dir,
        &["comment", "--path", "notes.md", "--workspace"],
        "whole file review\n",
    )
    .unwrap();

    let shown = review_cli(&ctx.dir, &["show", "--workspace"]);
    assert!(shown.contains("## notes.md (file)"), "{shown}");
    assert!(shown.contains("whole file review"), "{shown}");
}
