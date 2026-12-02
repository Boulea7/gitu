use super::*;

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
        --version) exit 0 ;;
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

/// Pressing `#` in `git show` toggles rendering newly added markdown files with
/// `markdown_renderer`, hiding their `@@` hunk header while keeping the file header.
#[test]
fn new_markdown_file_in_git_show_renders_when_toggled() {
    let mut ctx = setup_clone!();
    commit(&ctx.dir, "notes.md", "# Notes\n\nhello world\n");
    ctx.config().general.markdown_renderer.command = fake_markdown_renderer();
    let mut app = ctx.init_app_as_pager_of(&["git", "show", "--format=%s"]);

    let before = ctx.redact_buffer();
    assert!(before.contains("# Notes"), "{before}");
    assert!(before.contains("@@"), "{before}");
    assert!(!before.contains("═════"), "{before}");

    ctx.update(&mut app, keys("#"));
    let rendered = ctx.redact_buffer();
    assert!(rendered.contains("notes.md"), "{rendered}");
    assert!(rendered.contains("Notes"), "{rendered}");
    assert!(rendered.contains("═════"), "{rendered}");
    assert!(rendered.contains("hello world"), "{rendered}");
    assert!(!rendered.contains("# Notes"), "{rendered}");
    assert!(!rendered.contains("@@"), "{rendered}");

    ctx.update(&mut app, keys("#"));
    let after = ctx.redact_buffer();
    assert!(after.contains("# Notes"), "{after}");
    assert!(after.contains("@@"), "{after}");
    assert!(!after.contains("═════"), "{after}");
}

/// Enabling the `markdown` feature in git config renders newly added markdown files in `git diff`
/// immediately without pressing `#`.
#[test]
fn new_markdown_file_in_git_diff_renders_when_enabled_by_config() {
    let mut ctx = setup_clone!();
    fs::write(ctx.dir.join("doc.md"), "# Doc\n\nbody line\n").unwrap();
    run(&ctx.dir, &["git", "add", "doc.md"]);
    ctx.config().general.markdown_renderer.command = fake_markdown_renderer();
    ctx.config().general.diff_renderer.enabled_features =
        crate::config::EnabledFeatures::new(|_| vec!["markdown".to_owned()]);
    let _app = ctx.init_app_as_pager_of(&["git", "diff", "--cached"]);

    let screen = ctx.redact_buffer();
    assert!(screen.contains("doc.md"), "{screen}");
    assert!(screen.contains("Doc"), "{screen}");
    assert!(screen.contains("═════"), "{screen}");
    assert!(screen.contains("body line"), "{screen}");
    assert!(!screen.contains("# Doc"), "{screen}");
    assert!(!screen.contains("@@"), "{screen}");
}

/// Only newly added markdown files are rendered with `markdown_renderer`; modified markdown files
/// and newly added non-markdown files stay as raw diffs.
#[test]
fn modified_markdown_and_non_markdown_files_stay_raw_diff() {
    let mut ctx = setup_clone!();
    commit(&ctx.dir, "existing.md", "# Old\n\nline one\n");
    fs::write(ctx.dir.join("existing.md"), "# Changed\n\nline one\n").unwrap();
    fs::write(ctx.dir.join("new.md"), "# New\n\nfresh body\n").unwrap();
    fs::write(ctx.dir.join("added.rs"), "fn main() {}\n").unwrap();
    run(&ctx.dir, &["git", "add", "."]);
    run(&ctx.dir, &["git", "commit", "-m", "mixed"]);
    ctx.config().general.markdown_renderer.command = fake_markdown_renderer();
    let mut app = ctx.init_app_as_pager_of(&["git", "show", "--format=%s"]);

    ctx.update(&mut app, keys("#"));
    let screen = ctx.redact_buffer();
    assert!(screen.contains("═════"), "{screen}");
    assert!(screen.contains("fresh body"), "{screen}");
    assert!(!screen.contains("# New"), "{screen}");
    assert!(screen.contains("# Old"), "{screen}");
    assert!(screen.contains("# Changed"), "{screen}");
    assert!(screen.contains("fn main() {}"), "{screen}");
}

/// Without the configured markdown renderer on PATH, pressing `#` reports the error and leaves the
/// diff as delta drew it.
#[test]
fn markdown_renderer_not_found_reports_error() {
    let mut ctx = setup_clone!();
    commit(&ctx.dir, "notes.md", "# Notes\n\nhello\n");
    ctx.config().general.markdown_renderer.command = vec!["no-such-mdcat".to_owned()];
    let mut app = ctx.init_app_as_pager_of(&["git", "show", "--format=%s"]);

    ctx.update(&mut app, keys("#"));
    let screen = ctx.redact_buffer();
    assert!(screen.contains("no-such-mdcat"), "{screen}");
    assert!(screen.contains("# Notes"), "{screen}");
}

/// Newly added markdown files in `git log -p` also render when `#` is toggled on.
#[test]
fn new_markdown_file_in_git_log_p_renders_when_toggled() {
    let mut ctx = setup_clone!();
    commit(&ctx.dir, "a.txt", "first\n");
    commit(&ctx.dir, "notes.md", "# Log Note\n\ndetails\n");
    ctx.config().general.markdown_renderer.command = fake_markdown_renderer();
    let mut app = ctx.init_app_as_pager_of(&["git", "log", "-p", "-n", "2", "--format=%s"]);

    ctx.update(&mut app, keys("#"));
    let screen = ctx.redact_buffer();
    assert!(screen.contains("Log Note"), "{screen}");
    assert!(screen.contains("═════"), "{screen}");
    assert!(screen.contains("details"), "{screen}");
    assert!(!screen.contains("# Log Note"), "{screen}");
}
