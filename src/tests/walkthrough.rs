//! Guided walkthroughs and review checkpoints ("since I last looked") on a local PR.

use super::local_pr;
use super::pr::FakeGitHub;
use super::*;
use std::sync::Arc;

/// Run `delta tui pr/threads <args>` in `dir` with `input` on stdin.
fn review_cli(
    dir: &std::path::Path,
    args: &[&str],
    input: &str,
) -> Result<String, crate::error::Error> {
    use clap::Parser;
    let is_pr_sub = matches!(
        args.first().copied(),
        Some("sync" | "fetch" | "move" | "checkpoint" | "walkthrough")
    );
    let sub = if is_pr_sub { "review" } else { "threads" };
    let parsed = crate::cli::Args::try_parse_from(["gitu", sub].iter().chain(args))
        .unwrap_or_else(|e| panic!("CLI failed to parse {:?}: {e}", args));
    let github = FakeGitHub::new("", "");
    *github.has_pr.borrow_mut() = false;
    let mut out = vec![];
    match parsed.command {
        Some(crate::cli::Commands::Threads { command }) => crate::pr::cli::run_threads(
            &command,
            git2::Repository::open(dir).ok(),
            Arc::new(github),
            &mut input.as_bytes(),
            &mut out,
        )?,
        Some(crate::cli::Commands::Review { command }) => crate::pr::cli::run_pr(
            &command,
            git2::Repository::open(dir).unwrap(),
            Arc::new(github),
            &mut input.as_bytes(),
            &mut out,
        )?,
        _ => unreachable!(),
    }
    Ok(String::from_utf8(out).unwrap())
}

#[test]
fn checkpoint_sets_and_clears_last_reviewed_commit() {
    let mut ctx = setup_clone!();
    local_pr::setup(&mut ctx);

    let out = review_cli(&ctx.dir, &["checkpoint"], "").unwrap();
    assert!(out.contains("Checkpoint set at"), "{out}");

    let cleared = review_cli(&ctx.dir, &["checkpoint", "--clear"], "").unwrap();
    assert!(cleared.contains("Checkpoint cleared"), "{cleared}");
}

#[test]
fn walkthrough_set_validates_and_stores_a_full_pr_chapter() {
    let mut ctx = setup_clone!();
    local_pr::setup(&mut ctx);

    let manifest = r#"{
        "summary": "Replaces old line with new and adds added.txt.",
        "steps": [
            {
                "title": "Add added.txt",
                "comment": "Introduces the new file first.",
                "attention": "normal",
                "spans": [{ "path": "added.txt" }]
            },
            {
                "title": "Update lines.txt",
                "comment": "Replaces old with new.",
                "attention": "high",
                "spans": [{
                    "path": "lines.txt",
                    "old_lines": [2, 2],
                    "new_lines": [2, 2],
                    "context_before": 1,
                    "context_after": 1
                }]
            }
        ]
    }"#;

    let out = review_cli(
        &ctx.dir,
        &["walkthrough", "set", "--agent", "claude"],
        manifest,
    )
    .unwrap();
    assert!(out.contains("chapter 1"), "{out}");
    assert!(out.contains("2 steps"), "{out}");

    let shown = review_cli(&ctx.dir, &["walkthrough", "show"], "").unwrap();
    assert!(shown.contains("Replaces old line with new"), "{shown}");
    assert!(shown.contains("Add added.txt"), "{shown}");
    assert!(shown.contains("Update lines.txt"), "{shown}");

    let json = review_cli(&ctx.dir, &["walkthrough", "show", "--format", "json"], "").unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(parsed.as_array().unwrap().len(), 1);
    assert_eq!(parsed[0]["agent"], "claude");
    assert_eq!(parsed[0]["steps"].as_array().unwrap().len(), 2);
}

#[test]
fn walkthrough_set_rejects_uncovered_lines() {
    let mut ctx = setup_clone!();
    local_pr::setup(&mut ctx);

    // Omits added.txt and lines.txt old line 2.
    let manifest = r#"{
        "summary": "Incomplete walkthrough.",
        "steps": [
            {
                "comment": "Only covers new line 2 of lines.txt.",
                "spans": [{ "path": "lines.txt", "new_lines": [2, 2] }]
            }
        ]
    }"#;

    let err = review_cli(&ctx.dir, &["walkthrough", "set"], manifest)
        .unwrap_err()
        .to_string();
    assert!(err.contains("lines.txt"), "{err}");
    assert!(err.contains("added.txt"), "{err}");
}

#[test]
fn walkthrough_set_rejects_overlapping_lines() {
    let mut ctx = setup_clone!();
    local_pr::setup(&mut ctx);

    let manifest = r#"{
        "summary": "Overlapping walkthrough.",
        "steps": [
            {
                "comment": "Covers added.txt.",
                "spans": [{ "path": "added.txt" }]
            },
            {
                "comment": "Covers added.txt again and lines.txt.",
                "spans": [
                    { "path": "added.txt", "new_lines": [1, 1] },
                    { "path": "lines.txt" }
                ]
            }
        ]
    }"#;

    let err = review_cli(&ctx.dir, &["walkthrough", "set"], manifest)
        .unwrap_err()
        .to_string();
    assert!(err.contains("added.txt"), "{err}");
    assert!(
        err.contains("more than once") || err.contains("overlap"),
        "{err}"
    );
}

#[test]
fn walkthrough_set_since_reviewed_chains_a_second_chapter() {
    let mut ctx = setup_clone!();
    local_pr::setup(&mut ctx);

    // Chapter 1 covers base...C1.
    let chapter1 = r#"{
        "summary": "Initial implementation.",
        "steps": [
            { "comment": "Adds added.txt.", "spans": [{ "path": "added.txt" }] },
            { "comment": "Updates lines.txt.", "spans": [{ "path": "lines.txt" }] }
        ]
    }"#;
    review_cli(&ctx.dir, &["walkthrough", "set"], chapter1).unwrap();

    // Mark checkpoint at C1.
    review_cli(&ctx.dir, &["checkpoint"], "").unwrap();

    // Round 2: agent commits C2 touching only added.txt.
    commit(&ctx.dir, "added.txt", "added\nsecond line\n");

    // Chapter 2 covers only C1..C2 (added.txt new line 2).
    let chapter2 = r#"{
        "summary": "Round 2 fix.",
        "steps": [
            {
                "title": "Append second line",
                "comment": "Addresses feedback on added.txt.",
                "spans": [{ "path": "added.txt", "new_lines": [2, 2] }]
            }
        ]
    }"#;
    let out = review_cli(
        &ctx.dir,
        &["walkthrough", "set", "--since-reviewed"],
        chapter2,
    )
    .unwrap();
    assert!(out.contains("chapter 2"), "{out}");

    let json = review_cli(&ctx.dir, &["walkthrough", "show", "--format", "json"], "").unwrap();
    let chapters: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(chapters.as_array().unwrap().len(), 2);
    // Chapter 2 starts where Chapter 1 ended.
    assert_eq!(chapters[1]["from_oid"], chapters[0]["to_oid"]);
}

#[test]
fn walkthrough_set_replaces_existing_chapter_for_the_same_range() {
    let mut ctx = setup_clone!();
    local_pr::setup(&mut ctx);

    let first = r#"{
        "summary": "First draft.",
        "steps": [
            { "comment": "All changes.", "spans": [{ "path": "added.txt" }, { "path": "lines.txt" }] }
        ]
    }"#;
    let revised = r#"{
        "summary": "Revised draft.",
        "steps": [
            { "comment": "All changes, better explained.", "spans": [{ "path": "added.txt" }, { "path": "lines.txt" }] }
        ]
    }"#;
    review_cli(&ctx.dir, &["walkthrough", "set"], first).unwrap();
    review_cli(&ctx.dir, &["walkthrough", "set"], revised).unwrap();

    let json = review_cli(&ctx.dir, &["walkthrough", "show", "--format", "json"], "").unwrap();
    let chapters: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(chapters.as_array().unwrap().len(), 1);
    assert_eq!(chapters[0]["summary"], "Revised draft.");
}

#[test]
fn walkthrough_clear_removes_chapters() {
    let mut ctx = setup_clone!();
    local_pr::setup(&mut ctx);

    let manifest = r#"{
        "summary": "Initial.",
        "steps": [
            { "comment": "All.", "spans": [{ "path": "added.txt" }, { "path": "lines.txt" }] }
        ]
    }"#;
    review_cli(&ctx.dir, &["walkthrough", "set"], manifest).unwrap();
    review_cli(&ctx.dir, &["walkthrough", "clear"], "").unwrap();

    let json = review_cli(&ctx.dir, &["walkthrough", "show", "--format", "json"], "").unwrap();
    let chapters: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(chapters.as_array().unwrap().len(), 0);
}

#[test]
fn oo_opens_in_walkthrough_view_with_low_attention_folded_and_w_toggles() {
    let mut ctx = setup_clone!();
    local_pr::setup(&mut ctx);

    let manifest = r#"{
        "summary": "Overview: adds added.txt and updates lines.txt.",
        "steps": [
            {
                "title": "Introduce added.txt",
                "comment": "Step one explains added.txt.",
                "attention": "normal",
                "spans": [{ "path": "added.txt" }]
            },
            {
                "title": "Mechanical lines.txt edit",
                "comment": "Step two is low-attention.",
                "attention": "low",
                "spans": [{ "path": "lines.txt" }]
            }
        ]
    }"#;
    review_cli(&ctx.dir, &["walkthrough", "set"], manifest).unwrap();

    let mut app = local_pr::init_app(&mut ctx);
    ctx.update(&mut app, keys("OO"));

    let screen = ctx.redact_buffer();
    assert!(
        screen.contains("Overview: adds added.txt"),
        "expected walkthrough summary:\n{screen}"
    );
    assert!(
        screen.contains("[1/2] Introduce added.txt"),
        "expected step 1 header:\n{screen}"
    );
    assert!(
        screen.contains("Step one explains added.txt."),
        "expected step 1 prose:\n{screen}"
    );
    assert!(
        screen.contains("[2/2] Mechanical lines.txt edit"),
        "expected step 2 folded header:\n{screen}"
    );
    // Step 2 is low-attention so its prose should be folded away initially.
    assert!(
        !screen.contains("Step two is low-attention."),
        "low-attention step prose should start folded:\n{screen}"
    );

    // W toggles back to standard full PR diff.
    ctx.update(&mut app, keys("W"));
    let standard = ctx.redact_buffer();
    assert!(
        !standard.contains("[1/2] Introduce added.txt"),
        "expected standard diff without walkthrough headers:\n{standard}"
    );
    assert!(standard.contains("lines.txt"), "{standard}");
    assert!(standard.contains("added.txt"), "{standard}");

    // W again returns to Walkthrough view.
    ctx.update(&mut app, keys("W"));
    let back = ctx.redact_buffer();
    assert!(back.contains("[1/2] Introduce added.txt"), "{back}");
}

#[test]
fn past_chapters_start_folded_above_the_latest_chapter() {
    let mut ctx = setup_clone!();
    local_pr::setup(&mut ctx);

    let chapter1 = r#"{
        "summary": "Chapter one initial work.",
        "steps": [
            { "title": "First step", "comment": "Chapter one prose.", "spans": [{ "path": "added.txt" }, { "path": "lines.txt" }] }
        ]
    }"#;
    review_cli(&ctx.dir, &["walkthrough", "set"], chapter1).unwrap();
    review_cli(&ctx.dir, &["checkpoint"], "").unwrap();

    commit(&ctx.dir, "added.txt", "added\nround two line\n");
    let chapter2 = r#"{
        "summary": "Chapter two follow-up.",
        "steps": [
            {
                "title": "Follow-up edit",
                "comment": "Chapter two prose.",
                "spans": [{ "path": "added.txt", "new_lines": [2, 2] }]
            }
        ]
    }"#;
    review_cli(
        &ctx.dir,
        &["walkthrough", "set", "--since-reviewed"],
        chapter2,
    )
    .unwrap();

    let mut app = local_pr::init_app(&mut ctx);
    ctx.update(&mut app, keys("OO"));

    let screen = ctx.redact_buffer();
    assert!(
        screen.contains("Chapter 1") && screen.contains("Chapter one initial work."),
        "expected folded chapter 1 header:\n{screen}"
    );
    assert!(
        !screen.contains("Chapter one prose."),
        "past chapter prose should start folded:\n{screen}"
    );
    assert!(
        screen.contains("Chapter 2") && screen.contains("Chapter two prose."),
        "latest chapter should be unfolded:\n{screen}"
    );
    assert!(
        screen.contains("round two line"),
        "latest chapter diff should be visible:\n{screen}"
    );
}

#[test]
fn om_sets_checkpoint_and_od_toggles_since_last_reviewed_diff() {
    let mut ctx = setup_clone!();
    local_pr::setup(&mut ctx);

    let mut app = local_pr::init_app(&mut ctx);
    ctx.update(&mut app, keys("OO"));
    // Explicitly mark checkpoint at C1.
    ctx.update(&mut app, keys("Om"));
    let after_mark = ctx.redact_buffer();
    assert!(
        after_mark.contains("Checkpoint set at"),
        "expected checkpoint confirmation:\n{after_mark}"
    );

    // New commit C2 touching only round2.txt.
    commit(&ctx.dir, "round2.txt", "from round 2\n");
    ctx.update(&mut app, keys("gr"));

    // Toggle "since last reviewed" diff with O d.
    ctx.update(&mut app, keys("Od"));
    let since = ctx.redact_buffer();
    assert!(since.contains("round2.txt"), "{since}");
    assert!(
        !since.contains("lines.txt"),
        "since-last-reviewed should exclude unchanged files from round 1:\n{since}"
    );

    // O d again returns to the full PR diff.
    ctx.update(&mut app, keys("Od"));
    let full = ctx.redact_buffer();
    assert!(full.contains("round2.txt"), "{full}");
    assert!(full.contains("lines.txt"), "{full}");
}

#[test]
fn ox_clears_walkthroughs_and_returns_to_standard_diff() {
    let mut ctx = setup_clone!();
    local_pr::setup(&mut ctx);

    let manifest = r#"{
        "summary": "Initial walkthrough.",
        "steps": [
            { "title": "All changes", "comment": "Covers everything.", "spans": [{ "path": "added.txt" }, { "path": "lines.txt" }] }
        ]
    }"#;
    review_cli(&ctx.dir, &["walkthrough", "set"], manifest).unwrap();

    let mut app = local_pr::init_app(&mut ctx);
    ctx.update(&mut app, keys("OO"));
    assert!(ctx.redact_buffer().contains("[1/1] All changes"));

    ctx.update(&mut app, keys("Ox"));
    let after = ctx.redact_buffer();
    assert!(
        !after.contains("[1/1] All changes"),
        "walkthrough should be cleared:\n{after}"
    );
    assert!(after.contains("lines.txt"), "{after}");
}

#[test]
fn review_comments_work_on_lines_inside_walkthrough_view() {
    let mut ctx = setup_clone!();
    local_pr::setup(&mut ctx);

    let manifest = r#"{
        "summary": "Reviewable walkthrough.",
        "steps": [
            { "title": "Add file", "comment": "Adds added.txt.", "spans": [{ "path": "added.txt" }] },
            { "title": "Edit lines", "comment": "Edits lines.txt.", "spans": [{ "path": "lines.txt" }] }
        ]
    }"#;
    review_cli(&ctx.dir, &["walkthrough", "set"], manifest).unwrap();

    let mut app = local_pr::init_app(&mut ctx);
    ctx.update(&mut app, keys("OO/new<enter>inice edit<ctrl+s>"));
    let in_walkthrough = ctx.redact_buffer();
    assert!(
        in_walkthrough.contains("nice edit"),
        "comment should render under line in walkthrough:\n{in_walkthrough}"
    );

    ctx.update(&mut app, keys("W"));
    let in_standard = ctx.redact_buffer();
    assert!(
        in_standard.contains("nice edit"),
        "comment should also appear in standard diff:\n{in_standard}"
    );
}

#[test]
fn at_slash_opens_prompt_picker_with_builtins_and_sends_walkthrough_prompt() {
    let mut ctx = setup_clone!();
    local_pr::setup(&mut ctx);
    let mut app = local_pr::init_app(&mut ctx);

    ctx.update(&mut app, keys("OOgg@/"));
    let picker = ctx.redact_buffer();
    assert!(
        picker.contains("walkthrough"),
        "expected builtin walkthrough:\n{picker}"
    );
    assert!(
        picker.contains("walkthrough-since-reviewed"),
        "expected builtin walkthrough-since-reviewed:\n{picker}"
    );
    assert!(
        picker.contains("review"),
        "expected builtin review:\n{picker}"
    );
    // Picker shows names only, not the prompt body.
    assert!(
        !picker.contains("delta tui review walkthrough set"),
        "picker should show prompt name, not full body:\n{picker}"
    );

    // Now open @/ and pick `walkthrough` in one update (since pick() runs a nested loop).
    ctx.update(&mut app, keys("@/walkthrough<enter>"));
    let after = ctx.redact_buffer();
    assert!(after.contains("Message sent"), "{after}");
    let listened = review_cli(&ctx.dir, &["listen"], "").unwrap();
    assert!(
        listened.contains("delta tui review walkthrough set"),
        "expected walkthrough prompt sent to agent:\n{listened}"
    );
    assert!(
        !listened.contains("{range}"),
        "expected {{range}} placeholder to be expanded:\n{listened}"
    );
}

#[test]
fn user_agent_prompts_inline_file_and_hotkey_work() {
    let mut ctx = setup_clone!();
    local_pr::setup(&mut ctx);

    let prompt_file = ctx.dir.join("my-prompt.md");
    std::fs::write(
        &prompt_file,
        "Please audit {range} on branch {head} into {base}.",
    )
    .unwrap();

    ctx.config()
        .general
        .agent_prompts
        .insert("custom-inline".into(), "Check {head} against {base}".into());
    ctx.config()
        .general
        .agent_prompts
        .insert("from-file".into(), format!("@{}", prompt_file.display()));
    ctx.config()
        .general
        .diff_renderer
        .feature_keys
        .insert("from-file".into(), ')');
    let mut app = local_pr::init_app(&mut ctx);

    // 1. Send inline prompt via @/ picker.
    ctx.update(&mut app, keys("OOgg@/custom-inline<enter>"));
    let after1 = ctx.redact_buffer();
    assert!(after1.contains("Message sent"), "{after1}");
    let msg1 = review_cli(&ctx.dir, &["listen"], "").unwrap();
    assert!(
        msg1.contains("Check feature against main"),
        "expected expanded inline prompt:\n{msg1}"
    );

    // 2. Send @<path> prompt via direct hotkey ).
    ctx.update(&mut app, keys(")"));
    let after2 = ctx.redact_buffer();
    assert!(after2.contains("Message sent"), "{after2}");
    let msg2 = review_cli(&ctx.dir, &["listen"], "").unwrap();
    assert!(
        msg2.contains("Please audit") && msg2.contains("on branch feature into main."),
        "expected expanded file prompt via hotkey:\n{msg2}"
    );
    assert!(!msg2.contains("{range}"), "{msg2}");
}

#[test]
fn missing_agent_prompt_file_reports_error_and_sends_nothing() {
    let mut ctx = setup_clone!();
    local_pr::setup(&mut ctx);
    ctx.config()
        .general
        .agent_prompts
        .insert("broken".into(), "@/nonexistent/path/prompt.md".into());
    ctx.config()
        .general
        .diff_renderer
        .feature_keys
        .insert("broken".into(), ')');
    let mut app = local_pr::init_app(&mut ctx);
    ctx.update(&mut app, keys("OOgg)"));

    let screen = ctx.redact_buffer();
    assert!(
        screen.contains("Couldn't read agent prompt file"),
        "expected missing file error:\n{screen}"
    );
}

#[test]
fn walkthrough_does_not_duplicate_summary_and_wraps_prose_to_readable_width() {
    let mut ctx = setup_clone!();
    local_pr::setup(&mut ctx);
    ctx.size = (160, 30);

    let long_summary = "Adds async handoff for Standalone Activities so a worker can durably hand off a task to an external system while preserving timeouts and retry budgets across attempts.";
    let manifest = format!(
        r#"{{
        "summary": "{long_summary}",
        "steps": [
            {{
                "title": "Add file",
                "comment": "{long_summary}",
                "spans": [{{ "path": "added.txt" }}, {{ "path": "lines.txt" }}]
            }}
        ]
    }}"#
    );
    review_cli(&ctx.dir, &["walkthrough", "set"], &manifest).unwrap();

    let mut app = local_pr::init_app(&mut ctx);
    ctx.update(&mut app, keys("OO"));
    let screen = ctx.redact_buffer();

    // Unfolded chapter header should NOT duplicate the full summary paragraph.
    let chapter_line = screen
        .lines()
        .find(|l| l.contains("Chapter 1"))
        .expect("chapter header");
    assert!(
        !chapter_line.contains("Adds async handoff"),
        "unfolded chapter header should not duplicate summary:\n{screen}"
    );
    // Overview summary should still appear once below the header.
    assert!(
        screen.contains("Adds async handoff"),
        "overview summary should be shown:\n{screen}"
    );
    // Prose lines should be wrapped well under 100 columns even on a 160-col terminal.
    for line in screen.lines() {
        if line.contains("Adds async handoff") {
            let trimmed = line.trim_end_matches([' ', '|']);
            assert!(
                trimmed.chars().count() <= 100,
                "prose line is too wide ({} cols): {trimmed}",
                trimmed.chars().count()
            );
        }
    }
}

#[test]
fn walkthrough_respects_start_folded_and_shift_tab_toggles_step_outline() {
    let mut ctx = setup_clone!();
    local_pr::setup(&mut ctx);
    ctx.config().general.start_folded = true;

    let manifest = r#"{
        "summary": "Two-step overview.",
        "steps": [
            { "title": "First step", "comment": "First step prose.", "spans": [{ "path": "added.txt" }] },
            { "title": "Second step", "comment": "Second step prose.", "spans": [{ "path": "lines.txt" }] }
        ]
    }"#;
    review_cli(&ctx.dir, &["walkthrough", "set"], manifest).unwrap();

    let mut app = local_pr::init_app(&mut ctx);
    ctx.update(&mut app, keys("OO"));

    // With start_folded = true, overview + both step headers are visible, prose is folded.
    let outline = ctx.redact_buffer();
    assert!(outline.contains("Two-step overview."), "{outline}");
    assert!(outline.contains("[1/2] First step"), "{outline}");
    assert!(outline.contains("[2/2] Second step"), "{outline}");
    assert!(
        !outline.contains("First step prose."),
        "step 1 should start folded when start_folded=true:\n{outline}"
    );
    assert!(
        !outline.contains("Second step prose."),
        "step 2 should start folded when start_folded=true:\n{outline}"
    );

    // Move to step 1, unfold with right, then fold back with left.
    ctx.update(&mut app, keys("/First step<enter><right>"));
    let opened = ctx.redact_buffer();
    assert!(
        opened.contains("First step prose."),
        "right should unfold step 1:\n{opened}"
    );
    ctx.update(&mut app, keys("<left>"));
    let refolded = ctx.redact_buffer();
    assert!(
        !refolded.contains("First step prose."),
        "left should fold step 1 back:\n{refolded}"
    );

    // shift+tab unfolds all steps, and shift+tab again folds back to the step outline.
    ctx.update(&mut app, keys("<backtab>"));
    let all_open = ctx.redact_buffer();
    assert!(all_open.contains("First step prose."), "{all_open}");
    assert!(all_open.contains("Second step prose."), "{all_open}");

    ctx.update(&mut app, keys("<backtab>"));
    let back_to_outline = ctx.redact_buffer();
    assert!(
        back_to_outline.contains("[1/2] First step"),
        "{back_to_outline}"
    );
    assert!(
        back_to_outline.contains("[2/2] Second step"),
        "{back_to_outline}"
    );
    assert!(
        !back_to_outline.contains("First step prose."),
        "shift+tab should fold back to step outline:\n{back_to_outline}"
    );
}

#[test]
fn files_inside_walkthrough_steps_honor_start_folded_diffstat_and_left_right() {
    let mut ctx = setup_clone!();
    local_pr::setup(&mut ctx);
    ctx.config().general.start_folded = true;
    ctx.config().general.file_header = crate::config::FileHeader::Stat;

    let manifest = r#"{
        "summary": "Overview.",
        "steps": [
            { "title": "Add file", "comment": "Adds added.txt.", "spans": [{ "path": "added.txt" }] },
            { "title": "Edit lines", "comment": "Edits lines.txt.", "spans": [{ "path": "lines.txt" }] }
        ]
    }"#;
    review_cli(&ctx.dir, &["walkthrough", "set"], manifest).unwrap();

    let mut app = local_pr::init_app(&mut ctx);
    ctx.update(&mut app, keys("OO/Add file<enter><right>"));
    let step_open = ctx.redact_buffer();
    assert!(step_open.contains("Adds added.txt."), "{step_open}");
    // File starts folded as a diffstat row; its hunk content is hidden until unfolded.
    assert!(
        step_open.contains("added.txt") && step_open.contains("| 1 +"),
        "expected diffstat row for folded file:\n{step_open}"
    );
    assert!(
        !step_open.contains("+added"),
        "file hunks should start folded when start_folded=true:\n{step_open}"
    );

    // Unfold the file with right, then fold file with left, then fold step with left.
    ctx.update(&mut app, keys("/added.txt<enter><right>"));
    let file_open = ctx.redact_buffer();
    assert!(
        file_open.contains("+added"),
        "right should unfold the file:\n{file_open}"
    );

    ctx.update(&mut app, keys("<left>"));
    let file_folded = ctx.redact_buffer();
    assert!(
        !file_folded.contains("+added"),
        "first left should fold the file:\n{file_folded}"
    );
    assert!(
        file_folded.contains("Adds added.txt."),
        "step should still be open after folding file:\n{file_folded}"
    );

    ctx.update(&mut app, keys("<left>"));
    let step_folded = ctx.redact_buffer();
    assert!(
        !step_folded.contains("Adds added.txt."),
        "second left should fold the step:\n{step_folded}"
    );
}

/// `delta tui review checkpoint <rev>` sets the checkpoint to `<rev>` (e.g. `HEAD~1`), so `O d`
/// shows only the commits since `<rev>`.
#[test]
fn checkpoint_accepts_a_rev_and_od_shows_only_commits_since_it() {
    let mut ctx = setup_clone!();
    local_pr::setup(&mut ctx);

    let out = review_cli(&ctx.dir, &["checkpoint", "HEAD~1"], "").unwrap();
    assert!(out.contains("Checkpoint set at"), "{out}");

    let mut app = local_pr::init_app(&mut ctx);
    ctx.update(&mut app, keys("OO"));
    let screen = ctx.redact_buffer();
    assert!(screen.contains("Since last reviewed"), "{screen}");
    assert!(
        screen.contains("added.txt"),
        "last commit's file should be shown:\n{screen}"
    );
    assert!(
        !screen.contains("lines.txt"),
        "earlier commit's file should be hidden:\n{screen}"
    );
}

/// Pressing `O m` on a commit row in the log view sets the current branch review's checkpoint to
/// that commit.
#[test]
fn om_on_a_commit_in_log_sets_the_review_checkpoint() {
    let mut ctx = setup_clone!();
    local_pr::setup(&mut ctx);
    let mut app = local_pr::init_app(&mut ctx);

    // Open log, move to the first commit on feature (`modify lines.txt`, i.e. HEAD~1), press O m.
    ctx.update(&mut app, keys("ll/modify lines.txt<enter>Om"));
    let after_mark = ctx.redact_buffer();
    assert!(
        after_mark.contains("Checkpoint set at"),
        "expected checkpoint confirmation:\n{after_mark}"
    );

    ctx.update(&mut app, keys("qOO"));
    let screen = ctx.redact_buffer();
    assert!(screen.contains("Since last reviewed"), "{screen}");
    assert!(screen.contains("added.txt"), "{screen}");
    assert!(!screen.contains("lines.txt"), "{screen}");
}

/// When a checkpoint is set behind `HEAD`, `O O` opens directly in the since-reviewed view
/// without prompting about authors from earlier commits before the checkpoint.
#[test]
fn oo_opens_in_since_reviewed_and_checks_only_unreviewed_authors_when_checkpoint_is_set() {
    let mut ctx = setup_clone!();
    local_pr::setup(&mut ctx);
    // Add a commit by a second author on top of the existing commits.
    fs::write(ctx.dir.join("mine.txt"), "my change\n").unwrap();
    run(&ctx.dir, &["git", "add", "mine.txt"]);
    let status = std::process::Command::new("git")
        .current_dir(&ctx.dir)
        .env("GIT_AUTHOR_NAME", "Dan Davison")
        .env("GIT_COMMITTER_NAME", "Dan Davison")
        .args(["commit", "-m", "my commit"])
        .status()
        .unwrap();
    assert!(status.success());

    review_cli(&ctx.dir, &["checkpoint", "HEAD~1"], "").unwrap();

    let mut app = local_pr::init_app(&mut ctx);
    ctx.update(&mut app, keys("OO"));
    let screen = ctx.redact_buffer();
    assert!(
        !screen.contains("Open it?"),
        "should not prompt about earlier authors before the checkpoint:\n{screen}"
    );
    assert!(
        screen.contains("Since last reviewed"),
        "expected O O to open directly in since-reviewed view:\n{screen}"
    );
    assert!(screen.contains("mine.txt"), "{screen}");
    assert!(!screen.contains("added.txt"), "{screen}");
}

/// Pressing `R R` on a commit row in `l l` opens a review of just that commit (`C~1..C`), and
/// comments written on it appear in the branch's review store.
#[test]
fn rr_on_a_commit_row_reviews_that_commit_only() {
    let mut ctx = setup_clone!();
    local_pr::setup(&mut ctx);
    let mut app = local_pr::init_app(&mut ctx);

    // Cursor on HEAD (`add added.txt`): R R reviews just HEAD.
    ctx.update(&mut app, keys("ll/add added.txt<enter>RR"));
    let head_screen = ctx.redact_buffer();
    assert!(head_screen.contains("added.txt"), "{head_screen}");
    assert!(!head_screen.contains("lines.txt"), "{head_screen}");

    // Go back to log, cursor on HEAD~1 (`modify lines.txt`): R R reviews just HEAD~1.
    ctx.update(&mut app, keys("q/modify lines.txt<enter>RR"));
    let prev_screen = ctx.redact_buffer();
    assert!(prev_screen.contains("lines.txt"), "{prev_screen}");
    assert!(!prev_screen.contains("added.txt"), "{prev_screen}");
}

/// `b b` with `#<number>` checks out that GitHub PR's branch without auto-opening a review.
#[test]
fn bb_with_pr_number_checks_out_github_pr() {
    let mut ctx = setup_clone!();
    let github = super::pr::setup(&ctx);
    run(&ctx.dir, &["git", "checkout", "main"]);
    let mut app = super::pr::init_app(&mut ctx, &github);

    ctx.update(&mut app, keys("bb#7<enter>"));
    let branch = run(&ctx.dir, &["git", "branch", "--show-current"]);
    assert_eq!(branch.trim(), "feature");
    assert!(
        ctx.redact_buffer().contains("Checked out PR #7"),
        "{}",
        ctx.redact_buffer()
    );
}
