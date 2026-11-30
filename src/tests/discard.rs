use super::*;

fn setup(ctx: TestContext) -> TestContext {
    run(&ctx.dir, &["git", "checkout", "-b", "merged"]);
    run(&ctx.dir, &["git", "checkout", "-b", "unmerged"]);
    commit(&ctx.dir, "first commit", "");
    run(&ctx.dir, &["git", "checkout", "main"]);
    ctx
}

#[test]
pub(crate) fn discard_branch_confirm_prompt() {
    let ctx = setup_clone!();
    run(&ctx.dir, &["git", "branch", "asd"]);
    snapshot!(ctx, "YjK");
}

#[test]
pub(crate) fn discard_branch_yes() {
    let ctx = setup_clone!();
    run(&ctx.dir, &["git", "branch", "asd"]);
    snapshot!(ctx, "YjKy");
}

#[test]
pub(crate) fn discard_branch_no() {
    let ctx = setup_clone!();
    run(&ctx.dir, &["git", "branch", "asd"]);
    snapshot!(ctx, "YjKn");
}

#[test]
pub(crate) fn discard_untracked_file() {
    let ctx = setup_clone!();
    run(&ctx.dir, &["touch", "some-file"]);
    snapshot!(ctx, "jjKy");
}

#[test]
pub(crate) fn discard_untracked_staged_file() {
    let ctx = setup_clone!();
    run(&ctx.dir, &["touch", "some-file"]);
    run(&ctx.dir, &["git", "add", "some-file"]);
    snapshot!(ctx, "jsjKy");
}

#[test]
pub(crate) fn discard_staged_file_while_unstaged_changes() {
    let ctx = setup_clone!();

    // added staged
    fs::write(ctx.dir.join("initial-file"), "added\n").unwrap();
    run(&ctx.dir, &["git", "add", "initial-file"]);

    // modified unstaged
    fs::write(ctx.dir.join("initial-file"), "modified\n").unwrap();

    snapshot!(ctx, "jj<tab><ctrl+j><ctrl+j><ctrl+j><tab>Ky");
}

#[test]
pub(crate) fn discard_staged_hunk_while_unstaged_changes() {
    let ctx = setup_clone!();

    // added staged
    fs::write(ctx.dir.join("initial-file"), "added\n").unwrap();
    run(&ctx.dir, &["git", "add", "initial-file"]);

    // modified unstaged
    fs::write(ctx.dir.join("initial-file"), "modified\n").unwrap();

    snapshot!(ctx, "jj<tab><ctrl+j><ctrl+j><ctrl+j><tab><ctrl+j>Ky");
}

#[test]
pub(crate) fn discard_staged_line_while_unstaged_changes() {
    let ctx = setup_clone!();

    // added staged
    fs::write(ctx.dir.join("initial-file"), "added\n").unwrap();
    run(&ctx.dir, &["git", "add", "initial-file"]);

    // modified unstaged
    fs::write(ctx.dir.join("initial-file"), "modified\n").unwrap();

    snapshot!(ctx, "jj<tab><ctrl+j><ctrl+j><ctrl+j><tab><ctrl+j>jKy");
}

#[test]
pub(crate) fn discard_file_move() {
    let ctx = setup_clone!();
    commit(&ctx.dir, "new-file", "hello");
    run(&ctx.dir, &["git", "mv", "new-file", "moved-file"]);

    snapshot!(ctx, "jjKy");
}

#[test]
pub(crate) fn discard_unstaged_delta() {
    let ctx = setup_clone!();
    commit(&ctx.dir, "file-one", "FOO\nBAR\n");
    fs::write(ctx.dir.join("file-one"), "blahonga\n").unwrap();
    snapshot!(ctx, "jjKy");
}

#[test]
pub(crate) fn discard_unstaged_hunk() {
    let ctx = setup_clone!();
    commit(&ctx.dir, "file-one", "FOO\nBAR\n");
    fs::write(ctx.dir.join("file-one"), "blahonga\n").unwrap();
    snapshot!(ctx, "jj<tab>jKy");
}

#[test]
pub(crate) fn discard_unstaged_line() {
    let ctx = setup_clone!();
    commit(&ctx.dir, "file-one", "FOO\nBAR\n");
    fs::write(ctx.dir.join("file-one"), "blahonga\n").unwrap();
    snapshot!(ctx, "jj<tab>jjKyjjKy");
}

#[test]
fn branch_selected_confirm() {
    snapshot!(setup(setup_clone!()), "YjjK");
}

#[test]
fn branch_selected() {
    snapshot!(setup(setup_clone!()), "YjjKy");
}

#[test]
fn unmerged_branch_selected_unmerged_confirm() {
    snapshot!(setup(setup_clone!()), "YjjjKy");
}

#[test]
fn unmerged_branch_selected() {
    snapshot!(setup(setup_clone!()), "YjjjKyy");
}

/// `K` on a hunk discards it from its own file when git's diffs have no `a/`
/// and `b/` prefixes (`diff.noprefix`).
#[test]
fn discard_unstaged_hunk_with_noprefix() {
    let mut ctx = setup_clone!();
    commit(&ctx.dir, "fruit.txt", "apple 1\napple 2\n");
    fs::create_dir(ctx.dir.join("basket")).unwrap();
    commit(&ctx.dir, "basket/fruit.txt", "apple 1\napple 2\n");
    run(&ctx.dir, &["git", "config", "diff.noprefix", "true"]);
    fs::write(ctx.dir.join("fruit.txt"), "apple 1\nmango 2\n").unwrap();
    fs::write(ctx.dir.join("basket/fruit.txt"), "apple 1\nmango 2\n").unwrap();

    let mut app = ctx.init_app();
    ctx.update(&mut app, keys("jj<tab>jKy"));

    assert_eq!(
        run(&ctx.dir, &["git", "diff", "--name-only"]),
        "fruit.txt\n"
    );
}
