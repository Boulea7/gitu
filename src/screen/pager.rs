//! The screen gitu shows as git's pager: a patch that arrived on stdin rather than
//! one gitu asked git for.
//!
//! Set as git's pager, gitu is handed the very bytes `git diff` / `git show`
//! produce, so the patch text is the source of truth exactly as it is
//! everywhere else — the difference is only where it came from. git colours
//! what it writes to a pager, so the text is stripped of ANSI before it is
//! parsed; the colours in the view are the renderer's, applied afterwards.

use super::{Items, Screen, streamed_items};
use crate::style::{Modifier, Style};
use crate::{
    Res,
    calling_process::{GitCommand, Stat},
    config::{Config, FileHeader},
    error::Error,
    git::diff::{Diff, DiffType, Display},
    gitu_diff,
    item_data::ItemData,
    items::{self, Item, RenderParams},
    stream::{Input, Snapshot, Stream, Streams},
};
use git2::Repository;
use regex::Regex;
use std::{cell::RefCell, rc::Rc, sync::Arc};

/// What git handed gitu as its pager: its output, and the argv of the command
/// that produced it where gitu could find it.
pub struct Paged {
    pub text: String,
    pub git_argv: Option<Vec<String>>,
    /// Where git ran the command, relative to the repository's root (see
    /// [`GitCommand::prefix`]).
    pub prefix: String,
    /// Whether reading the input stopped at the byte limit rather than at its
    /// end (see [`crate::capped_input::Capped`]).
    pub truncated: bool,
}

pub(crate) fn create(
    config: Arc<Config>,
    repo: Rc<Repository>,
    params: RenderParams,
    paged: Paged,
) -> Res<Screen> {
    create_decorated(config, repo, params, paged, None)
}

/// Rows of gitu's own added to those built from the output, each time they are
/// built: given the rows built so far and what they were rendered with, it
/// returns them with its own among them.
pub(crate) type Decorate = Rc<dyn Fn(&RenderParams, Vec<Item>) -> Vec<Item>>;

fn create_decorated(
    config: Arc<Config>,
    repo: Rc<Repository>,
    params: RenderParams,
    paged: Paged,
    decorate: Option<Decorate>,
) -> Res<Screen> {
    let source = Source::of(paged, &config.general.hide);
    of_source(config, Some(repo), params, source, decorate)
}

/// A screen showing the file at `disk_path` whole (displayed as `display_path`), as a patch every
/// line of which is context, so that its lines are numbered and take threads as a diff's do,
/// with gitu's own rows added by `decorate`. Works with or without a git repository.
pub(crate) fn whole(
    config: Arc<Config>,
    repo: Option<Rc<Repository>>,
    params: RenderParams,
    disk_path: std::path::PathBuf,
    display_path: String,
    decorate: Decorate,
) -> Res<Screen> {
    let source = Source::File {
        disk_path,
        display_path,
    };
    of_source(config, repo, params, source, Some(decorate))
}

fn of_source(
    config: Arc<Config>,
    repo: Option<Rc<Repository>>,
    params: RenderParams,
    source: Source,
    decorate: Option<Decorate>,
) -> Res<Screen> {
    let git_command = source.git_command();
    let screen_repo = repo.clone();

    let mut screen = Screen::streamed(
        Arc::clone(&config),
        params,
        Box::new(move |params: RenderParams| {
            // The config in force when the rows are built, which follows the features in force.
            let config = Arc::clone(&params.config);
            if params.streaming {
                source.first_items(&config, repo.as_ref(), &params)
            } else {
                source
                    .items(&config, repo.as_deref(), &params)
                    .map(Items::from)
            }
        }),
    )?;
    if let Some(decorate) = decorate {
        screen.set_decorate(decorate);
    }
    screen.git_command = git_command;
    let lazy_difftastic = config.general.start_folded
        || screen
            .git_command
            .as_ref()
            .is_some_and(|git| git.borrow().stat() == Stat::Folded);
    if let Some(screen_repo) = screen_repo {
        if lazy_difftastic {
            screen.enable_lazy_difftastic(screen_repo);
        } else {
            screen.repo = Some(screen_repo);
        }
    }
    // With its files folded there is no hunk to start on; the first file is
    // where the one wanted is chosen from.
    if !matches!(screen.get_selected_item().data, ItemData::Hunk { .. }) {
        screen.select_matching(|data| matches!(data, ItemData::Delta { .. }));
    }

    Ok(screen)
}

/// The view `git show <reference>` gives with gitu as git's pager.
pub(crate) fn show(
    config: Arc<Config>,
    repo: Rc<Repository>,
    params: RenderParams,
    reference: &str,
) -> Res<Screen> {
    let git_argv = ["git", "show"]
        .into_iter()
        .chain(config.general.show_args.iter().map(String::as_str))
        .chain([reference])
        .map(String::from)
        .collect();
    live(config, repo, params, git_argv)
}

/// The view `git log` gives with gitu as git's pager: of `revs`, or of `HEAD`
/// if there are none, at most `limit` commits, and only those whose message
/// matches `msg_regex`.
pub(crate) fn log(
    config: Arc<Config>,
    repo: Rc<Repository>,
    params: RenderParams,
    limit: usize,
    revs: Vec<String>,
    msg_regex: Option<&Regex>,
) -> Res<Screen> {
    let mut git_argv: Vec<String> = ["git", "log"]
        .into_iter()
        .map(String::from)
        .chain(config.general.log_args.iter().cloned())
        .collect();
    // "No limit" is `u32::MAX`, which git rejects as not an integer; leaving the
    // option off is what an unrepresentable limit means anyway.
    if let Ok(limit) = i32::try_from(limit) {
        git_argv.push(format!("-n{limit}"));
    }
    if let Some(regex) = msg_regex {
        git_argv.push("--extended-regexp".into());
        git_argv.push(format!("--grep={regex}"));
    }
    git_argv.extend(revs);
    live(config, repo, params, git_argv)
}

/// The view of a git command gitu runs itself, as though git had been run with
/// gitu as its pager.
pub(crate) fn live(
    config: Arc<Config>,
    repo: Rc<Repository>,
    params: RenderParams,
    git_argv: Vec<String>,
) -> Res<Screen> {
    live_in(config, repo, params, git_argv, String::new())
}

/// A PR screen backed by `pr`, switching between its full diff, its since-last-reviewed diff,
/// and its guided walkthrough view on rebuild.
pub(crate) fn pr_decorated(
    config: Arc<Config>,
    repo: Rc<Repository>,
    params: RenderParams,
    pr: Rc<crate::pr::OpenThreads>,
    git_argv: Vec<String>,
    decorate: Decorate,
) -> Res<Screen> {
    let git = GitCommand::of(git_argv)
        .ok_or_else(|| Error::LocalPr("Invalid git diff command".into()))?;
    let mut patterns = git.file_patterns();
    patterns.extend(config.general.hide.iter().map(|glob| format!("!{glob}")));
    let source = Source::Pr {
        pr,
        git: Rc::new(RefCell::new(git.asking_for(&patterns))),
    };
    of_source(config, Some(repo), params, source, Some(decorate))
}

/// [`live`], for a command run in `prefix` (see [`GitCommand::prefix`]).
pub(crate) fn live_in(
    config: Arc<Config>,
    repo: Rc<Repository>,
    params: RenderParams,
    git_argv: Vec<String>,
    prefix: String,
) -> Res<Screen> {
    create(
        config,
        repo,
        params,
        Paged {
            text: String::new(),
            git_argv: Some(git_argv),
            prefix,
            truncated: false,
        },
    )
}

/// Read the UTF-8 contents of `disk_path`. A missing, binary, or non-UTF-8 file is an error, as it
/// has no lines to show.
fn whole_file_content(disk_path: &std::path::Path, display_path: &str) -> Res<String> {
    let bytes = match std::fs::read(disk_path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(Error::LocalPr(format!(
                "{display_path} does not exist on disk"
            )));
        }
        Err(e) => return Err(Error::LocalPr(format!("Couldn't read {display_path}: {e}"))),
    };
    if bytes.iter().take(8000).any(|&b| b == 0) {
        return Err(Error::LocalPr(format!(
            "{display_path} is binary, which can't be opened"
        )));
    }
    String::from_utf8(bytes).map_err(|_| {
        Error::LocalPr(format!(
            "{display_path} is not UTF-8, which can't be opened"
        ))
    })
}

/// Format `text` at `path` as a unified diff every line of which is context.
fn whole_file_patch(path: &str, text: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let mut patch = format!("diff --git a/{path} b/{path}\n--- a/{path}\n+++ b/{path}\n");
    if !lines.is_empty() {
        patch += &format!("@@ -1,{n} +1,{n} @@\n", n = lines.len());
        for line in lines {
            patch += " ";
            patch += line;
            patch += "\n";
        }
    }
    patch
}

/// Whether `path` has a markdown file extension.
fn is_markdown_path(path: &str) -> bool {
    std::path::Path::new(path)
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "md" | "markdown" | "mdown" | "mkd"
            )
        })
}

/// Where the rows come from each time the screen is rebuilt.
enum Source {
    /// A question git can be put again, gitu having found the command that
    /// produced the patch. Asking again is what makes it a live view — staging
    /// a hunk changes what it shows — and the question itself can be edited,
    /// so what comes back is classified afresh on every ask.
    Live { git: Rc<RefCell<GitCommand>> },
    /// A patch gitu found no command for: a saved patch file, another repo's,
    /// one piped in from a process already gone. It stays as it came, and gitu
    /// structures it.
    Patch { text: String, truncated: bool },
    /// Output with no diff in it: a log, a blame, a grep, a man page. gitu has
    /// no structure of its own to impose, so the renderer draws it and what it
    /// says about the rows it drew decides what they are.
    Unstructured { text: String, truncated: bool },
    /// The file at `disk_path` whole, displayed as `display_path`, read again on each refresh.
    File {
        disk_path: std::path::PathBuf,
        display_path: String,
    },
    /// A PR screen that renders either its full diff, its since-last-reviewed diff, or its
    /// guided walkthrough chapters depending on `pr.view`.
    Pr {
        pr: Rc<crate::pr::OpenThreads>,
        git: Rc<RefCell<GitCommand>>,
    },
}

impl Source {
    /// The command gitu found is what the patch is: it says what the patch is a
    /// diff of, and so which ops it admits (see [`DiffType`]), and it can be
    /// put again. Without one, the patch stays as it came and gitu structures
    /// whatever of it is a diff.
    ///
    /// The files the user has said to `hide` are dropped from the question
    /// before it is first asked, so the command holds them like any other
    /// pathspec: `:` shows them, and `&` takes them back.
    fn of(paged: Paged, hide: &[String]) -> Self {
        if let Some(git) = paged.git_argv.and_then(GitCommand::of) {
            let git = git.run_in(paged.prefix);
            let mut patterns = git.file_patterns();
            patterns.extend(hide.iter().map(|glob| format!("!{glob}")));

            return Source::Live {
                git: Rc::new(RefCell::new(git.asking_for(&patterns))),
            };
        }

        let file_diffs = gitu_diff::Parser::new(&crate::diff_renderer::strip_ansi(&paged.text))
            .parse_diff()
            .unwrap_or_default();

        if file_diffs.is_empty() {
            return Source::Unstructured {
                text: paged.text,
                truncated: paged.truncated,
            };
        }

        Source::Patch {
            text: paged.text,
            truncated: paged.truncated,
        }
    }

    /// The command being asked, where there is one to edit.
    fn git_command(&self) -> Option<Rc<RefCell<GitCommand>>> {
        match self {
            Source::Live { git, .. } | Source::Pr { git, .. } => Some(Rc::clone(git)),
            Source::Patch { .. } | Source::Unstructured { .. } | Source::File { .. } => None,
        }
    }

    /// All of the rows, once the renderer has drawn all of them.
    fn items(
        &self,
        config: &Config,
        repo: Option<&Repository>,
        params: &RenderParams,
    ) -> Res<Vec<Item>> {
        let (stream, shape) = self.start(config, repo, params)?;
        stream.wait_for(usize::MAX);
        built(config, repo, params, &shape, stream.snapshot())
    }

    /// The rows as soon as the renderer has drawn two screenfuls of them, as a
    /// pager shows the first screen of a pipeline, and all of them once it has
    /// drawn the rest.
    fn first_items(
        &self,
        config: &Arc<Config>,
        repo: Option<&Rc<Repository>>,
        params: &RenderParams,
    ) -> Res<Items> {
        let (stream, shape) = self.start(config, repo.map(Rc::as_ref), params)?;
        let (config, repo, built_params) = (Arc::clone(config), repo.cloned(), params.clone());
        streamed_items(Streams(vec![stream]), params, move |mut snapshots| {
            built(
                &config,
                repo.as_deref(),
                &built_params,
                &shape,
                snapshots.remove(0),
            )
        })
    }

    /// Start the output through the renderer: the command put again, or the
    /// text that arrived.
    fn start(
        &self,
        config: &Config,
        repo: Option<&Repository>,
        params: &RenderParams,
    ) -> Res<(Stream, Shape)> {
        let (input, shape, difftastic) = match self {
            Source::Live { git } => {
                let repo = repo.ok_or(Error::NoRepoWorkdir)?;
                let git = git.borrow();
                let stat = git.stat();
                // A diffstat gitu counts is shown as the files of the patch
                // headed by their stat rows, so the patch alone is what is
                // asked for.
                let mut command = match stat {
                    Stat::No => git.command(params.context.as_deref()),
                    Stat::Git => git.command(None),
                    Stat::WithPatch | Stat::Folded => {
                        git.as_patch().command(params.context.as_deref())
                    }
                };
                let workdir = repo.workdir().ok_or(Error::NoRepoWorkdir)?;
                command.current_dir(workdir.join(git.prefix()));
                let difftastic = if params.difftastic
                    && stat == Stat::No
                    && (!config.general.start_folded || params.difftastic_all)
                {
                    Some(crate::difftastic::Options {
                        repo_path: repo.path().to_owned(),
                        command: config.general.difftastic.command.clone(),
                        layout: crate::difftastic::Layout::of(params, config, repo),
                    })
                } else {
                    None
                };
                let shape = Shape::Diff {
                    diff_type: git.diff_type(),
                    named_commit: true,
                    stat,
                    truncated: false,
                    whole_file: false,
                };
                (Input::Command(command), shape, difftastic)
            }
            Source::Patch { text, truncated } => {
                let shape = Shape::Diff {
                    diff_type: DiffType::TreeToTree,
                    named_commit: false,
                    stat: Stat::No,
                    truncated: *truncated,
                    whole_file: false,
                };
                (Input::Text(text.clone()), shape, None)
            }
            Source::File {
                disk_path,
                display_path,
            } => {
                let shape = Shape::Diff {
                    diff_type: DiffType::TreeToTree,
                    named_commit: false,
                    stat: Stat::No,
                    truncated: false,
                    whole_file: true,
                };
                let raw = whole_file_content(disk_path, display_path)?;
                let patch = whole_file_patch(display_path, &raw);
                if is_markdown_path(display_path)
                    && !config.general.markdown_renderer.command.is_empty()
                {
                    let renderer = crate::diff_renderer::markdown_renderer_command(
                        &config.general.markdown_renderer.command,
                        params,
                        display_path,
                    );
                    let stream = Stream::start_with_difftastic(
                        Input::Split {
                            text: patch,
                            renderer_input: raw,
                        },
                        renderer,
                        config.general.max_input_bytes,
                        None,
                    )
                    .map_err(Error::GitDiff)?;
                    return Ok((stream, shape));
                }
                (Input::Text(patch), shape, None)
            }
            Source::Unstructured { text, truncated } => (
                Input::Text(text.clone()),
                Shape::Rows {
                    truncated: *truncated,
                },
                None,
            ),
            Source::Pr { pr, git } => {
                let pr_state = pr.pr().expect("Source::Pr has PrState");
                match pr_state.view.get() {
                    crate::pr::PrView::Full => {
                        return Source::Live {
                            git: Rc::clone(git),
                        }
                        .start(config, repo, params);
                    }
                    crate::pr::PrView::SinceReviewed => {
                        let mut since_git = git.borrow().clone();
                        if let (Ok(full_range), Some(since_range)) =
                            (pr_state.diff_range(), pr_state.since_reviewed_range())
                        {
                            since_git.replace_arg(&full_range, &since_range);
                        }
                        return Source::Live {
                            git: Rc::new(RefCell::new(since_git)),
                        }
                        .start(config, repo, params);
                    }
                    crate::pr::PrView::Walkthrough => {
                        let repo = repo.ok_or(Error::NoRepoWorkdir)?;
                        let chapters = pr_state.walkthroughs.borrow().clone();
                        let (patch, emitted) =
                            crate::pr::walkthrough::build_combined_diff(repo, &chapters);
                        let shape = Shape::Walkthrough {
                            pr: Rc::clone(pr),
                            chapters,
                            emitted,
                        };
                        (Input::Text(patch), shape, None)
                    }
                }
            }
        };

        let renderer = (!config.general.diff_renderer.command.is_empty())
            .then(|| {
                crate::diff_renderer::renderer_command(
                    &config.general.diff_renderer.command,
                    params,
                    None,
                )
            })
            .flatten();
        let stream = Stream::start_with_difftastic(
            input,
            renderer,
            config.general.max_input_bytes,
            difftastic,
        )
        .map_err(Error::GitDiff)?;
        Ok((stream, shape))
    }
}

/// What the output is taken to be, and what is said about it besides.
enum Shape {
    /// A patch, or what may be one: what the command put again says is
    /// classified on every ask.
    Diff {
        diff_type: DiffType,
        /// Whether its first line names the commit it is of, as `git show`'s
        /// does.
        named_commit: bool,
        /// The diffstat the command asks for.
        stat: Stat,
        /// Whether the input it came from was already cut short.
        truncated: bool,
        /// Whether it is a file whole (see [`Source::File`]), which is never folded or headed by
        /// a stat row, as it is the one file, and has no changes.
        whole_file: bool,
    },
    /// Output with no diff in it, which the renderer draws.
    Rows { truncated: bool },
    /// Synthesized walkthrough diff rendered through delta and wrapped with chapter/step headers.
    Walkthrough {
        pr: Rc<crate::pr::OpenThreads>,
        chapters: Vec<crate::pr::walkthrough::Walkthrough>,
        emitted: Vec<crate::pr::walkthrough::EmittedSpan>,
    },
}

/// The rows for what the output and the renderer have produced so far.
fn built(
    config: &Config,
    repo: Option<&Repository>,
    params: &RenderParams,
    shape: &Shape,
    snapshot: Snapshot,
) -> Res<Vec<Item>> {
    if let Shape::Walkthrough {
        pr,
        chapters,
        emitted,
    } = shape
    {
        let repo = repo.ok_or(Error::NoRepoWorkdir)?;
        let diff_shape = Shape::Diff {
            diff_type: DiffType::TreeToTree,
            named_commit: false,
            stat: Stat::No,
            truncated: false,
            whole_file: false,
        };
        let diff_items = built(config, Some(repo), params, &diff_shape, snapshot)?;
        let dir = repo.workdir().unwrap_or(repo.path());
        let options = crate::ops::pr::comment_options(pr, config, dir, &params.features);
        return Ok(super::threads::build_walkthrough_items(
            diff_items, emitted, chapters, pr, repo, params, &options,
        ));
    }
    if let Some(refused) = snapshot.refused {
        return Err(Error::GitRefusedTheCommand(refused));
    }
    let limit = config.general.max_input_bytes;
    // Without a renderer, or with one that failed, the text is drawn as it
    // arrived.
    let drawn = snapshot.rendered.as_deref().unwrap_or(&snapshot.text);

    // A renderer that failed has drawn nothing; what it failed to draw is
    // shown as it arrived, under what went wrong.
    let failed = snapshot.renderer_failed.clone();
    let (mut items, truncated) = match shape {
        Shape::Rows { truncated } => (rows(repo, drawn), *truncated),
        Shape::Walkthrough { .. } => unreachable!("handled above"),
        Shape::Diff {
            diff_type,
            named_commit,
            stat,
            truncated,
            whole_file,
        } => {
            let mut items = Vec::new();
            let headed_by_stat = !whole_file
                && (stat.is_counted() || config.general.file_header == FileHeader::Stat);
            // Files folded to stat rows are shown before the renderer reaches
            // them; other files are not, and only what the renderer has taken
            // need be parsed.
            let stat_folded =
                *stat == Stat::Folded || (config.general.start_folded && headed_by_stat);
            let input = if snapshot.done || stat_folded {
                &snapshot.text
            } else {
                snapshot.taken()
            };
            // The output arrives coloured; the parser reads none of it through
            // the escapes.
            let text = crate::diff_renderer::strip_ansi(input);
            let file_diffs = gitu_diff::Parser::new(&text)
                .parse_patches()
                .unwrap_or_default();
            // What came back has no diff in it: a log, a blame, a grep, a man
            // page. gitu has no structure of its own to impose, so the renderer
            // draws it.
            // `git diff --stat` is the patch with its files folded, as every
            // patch is with `start_folded`.
            let fold = *stat == Stat::Folded || (config.general.start_folded && !whole_file);
            let patches = items::patches_of(&text, &file_diffs);
            if file_diffs.is_empty() {
                items.extend(rows(repo, drawn));
            } else if patches.len() > 1 {
                // A log of patches. A renderer that does not say which of its
                // rows are which leaves gitu nothing to place them by.
                items.extend(
                    snapshot
                        .rendered
                        .as_deref()
                        .zip(repo)
                        .and_then(|(rendered, repo)| {
                            items::log_of_patches_items(
                                config,
                                params,
                                repo,
                                patches,
                                rendered,
                                snapshot.done,
                                diff_type,
                                stat.is_counted(),
                                fold,
                            )
                        })
                        .unwrap_or_else(|| rows(repo, drawn)),
                );
            } else {
                let diff = Rc::new(Diff {
                    file_diffs,
                    diff_type: diff_type.clone(),
                    commit: named_commit.then(|| commit_named_by(&text)).flatten(),
                    display: (!snapshot.stands_for.is_empty()).then(|| Display {
                        text: String::new(),
                        stands_for: snapshot.stands_for,
                    }),
                    text,
                });
                let folded_to_stat_rows = fold && headed_by_stat;
                let drawn = items::drawn_diff_items(
                    config,
                    &diff,
                    snapshot.rendered.as_deref(),
                    !snapshot.done && !folded_to_stat_rows,
                    0,
                    fold,
                    None,
                );
                if let Some(preamble) = preamble(&snapshot.text, &diff.text) {
                    items.extend(items::plain_rows(&render(config, params, &preamble)));
                }
                let drawn = if *whole_file {
                    let mut in_hunk_header = false;
                    drawn
                        .into_iter()
                        .filter(|item| {
                            if matches!(item.data, crate::item_data::ItemData::Hunk { .. }) {
                                in_hunk_header = true;
                                return false;
                            }
                            if in_hunk_header {
                                if item.unselectable
                                    && matches!(item.data, crate::item_data::ItemData::Raw(_))
                                {
                                    return false;
                                }
                                in_hunk_header = false;
                            }
                            !(item.unselectable && item.depth == 1 && item.decorates_next)
                        })
                        .collect()
                } else {
                    drawn
                };
                items.extend(if headed_by_stat {
                    items::headed_by_counted_stat(drawn, params.width(), true)
                } else {
                    drawn
                });
            }
            (items, *truncated)
        }
    };

    items.extend(truncated_rows(truncated || snapshot.truncated, limit));
    if let Some(failed) = failed {
        items.insert(0, items::error_row(config, failed));
    }
    Ok(items)
}

/// One line saying that what is shown is not all of the output, for output that
/// stopped at the byte limit rather than at its end. It goes last, where the
/// reading stops: nobody who does not get that far needs to be told. What is
/// past the limit was not read, so there is nothing to say about how much of it
/// there was.
fn truncated_rows(truncated: bool, limit: u64) -> Vec<Item> {
    if !truncated {
        return Vec::new();
    }

    vec![dim_row(format!(
        "input truncated at {limit} bytes (general.max_input_bytes)"
    ))]
}

/// A row of gitu's own, saying something about the view rather than being part
/// of it.
fn dim_row(text: String) -> Item {
    Item {
        unselectable: true,
        rendered: Some(Rc::new(vec![(
            text,
            Style {
                add_modifier: Modifier::DIM,
                ..Style::new()
            },
        )])),
        ..Default::default()
    }
}

/// Text the renderer drew, which gitu does not structure. A renderer that says
/// which commit a row belongs to has turned it into a log; one that says
/// nothing has just drawn it.
fn rows(repo: Option<&Repository>, drawn: &str) -> Vec<Item> {
    repo.and_then(|repo| items::rendered_log_items(repo, drawn))
        .unwrap_or_else(|| items::plain_rows(drawn))
}

/// The commit a patch from `git show` is of, named in its first line.
fn commit_named_by(text: &str) -> Option<String> {
    let id = text
        .lines()
        .next()?
        .strip_prefix("commit ")?
        .split_whitespace()
        .next()?;

    id.chars()
        .all(|c| c.is_ascii_hexdigit())
        .then(|| id.to_owned())
}

/// What a patch opens with before its first file's diff, in the colours it
/// arrived with: the commit it is of, or a diffstat. It belongs to no file, so
/// gitu has no structure to give it. A patch whose first line already begins a
/// file's diff opens with none. `plain` is `coloured` without its colours,
/// line for line.
fn preamble(coloured: &str, plain: &str) -> Option<String> {
    let end = match plain.find("\ndiff --git ") {
        Some(i) if !plain.starts_with("diff --git ") => i + 1,
        _ => return None,
    };
    let lines = plain[..end].lines().count();
    Some(coloured.split_inclusive('\n').take(lines).collect())
}

/// `text` as the renderer draws it, or as it arrived when there is no renderer
/// to draw it — which is also how output that already came through one keeps
/// the records it came with.
fn render(config: &Config, params: &RenderParams, text: &str) -> String {
    if config.general.diff_renderer.command.is_empty() {
        return text.to_owned();
    }

    // A renderer that fails here fails on the rest of the view too, which says
    // so.
    crate::diff_renderer::run(
        &config.general.diff_renderer.command,
        Some(text),
        params,
        None,
    )
    .ok()
    .flatten()
    .unwrap_or_else(|| text.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config;
    use crate::item_data::ItemData;
    use crate::repo_setup_clone;
    use crate::tests::helpers::{RepoTestContext, run};
    use stdext::function_name;

    const PATCH: &str = "diff --git a/f.rs b/f.rs\n\
                         index 1..2 100644\n\
                         --- a/f.rs\n\
                         +++ b/f.rs\n\
                         @@ -1,3 +1,3 @@\n\
                         \x20keep\n\
                         -gone\n\
                         +added\n";

    /// Input as it arrives when the limit did not stop it.
    fn paged(text: &str, git_argv: Option<Vec<String>>) -> Paged {
        Paged {
            text: text.to_owned(),
            git_argv,
            prefix: String::new(),
            truncated: false,
        }
    }

    fn items_of(repo: &Repository, patch: &str) -> Vec<ItemData> {
        let config = config::init_test_config().unwrap();
        Source::of(paged(patch, None), &[])
            .items(&config, Some(repo), &Default::default())
            .unwrap()
            .into_iter()
            .map(|item| item.data)
            .collect()
    }

    fn screen_of(ctx: &RepoTestContext, patch: &str) -> Screen {
        create(
            Arc::new(config::init_test_config().unwrap()),
            Rc::new(Repository::open(&ctx.dir).unwrap()),
            RenderParams {
                size: (80, 20),
                features: Rc::from([]),
                context: None,
                difftastic: false,
                difftastic_all: false,
                streaming: false,
                config: Default::default(),
            },
            paged(patch, None),
        )
        .unwrap()
    }

    #[test]
    fn a_piped_patch_becomes_a_file_a_hunk_and_its_lines() {
        let ctx = repo_setup_clone!();
        let items = items_of(&ctx.local_repo, PATCH);

        assert!(
            matches!(items.first(), Some(ItemData::Delta { .. })),
            "got {items:?}"
        );
        assert!(items.iter().any(|d| matches!(d, ItemData::Hunk { .. })));
        assert_eq!(
            items
                .iter()
                .filter(|d| matches!(d, ItemData::HunkLine { .. }))
                .count(),
            3
        );
    }

    /// git colours what it writes to its pager, and the parser reads none of it
    /// through the escapes, so they have to come off first.
    #[test]
    fn a_coloured_patch_parses_the_same_as_a_plain_one() {
        let ctx = repo_setup_clone!();
        let coloured = "\x1b[1mdiff --git a/f.rs b/f.rs\x1b[m\n\
             \x1b[1mindex 1..2 100644\x1b[m\n\
             \x1b[1m--- a/f.rs\x1b[m\n\
             \x1b[1m+++ b/f.rs\x1b[m\n\
             \x1b[36m@@ -1,3 +1,3 @@\x1b[m\n\
             \x20keep\n\
             \x1b[31m-gone\x1b[m\n\
             \x1b[32m+added\x1b[m\n";

        assert_eq!(
            items_of(&ctx.local_repo, coloured).len(),
            items_of(&ctx.local_repo, PATCH).len()
        );
    }

    /// A patch from `git show` opens with the commit it is the diff of. That is
    /// not part of any file's diff, and dropping it loses who wrote the change
    /// and why.
    #[test]
    fn a_commit_patch_keeps_its_message_above_the_diff() {
        let ctx = repo_setup_clone!();
        let patch = format!(
            "commit 0123456789abcdef\n\
                             Author: Author Name <author@email.com>\n\
                             \n\
                             \x20   add initial-file\n\
                             \n\
                             {PATCH}"
        );

        let screen = screen_of(&ctx, &patch);

        let rows = screen.row_texts();
        assert!(
            rows.starts_with(&[
                "commit 0123456789abcdef".to_string(),
                "Author: Author Name <author@email.com>".to_string(),
                String::new(),
                "    add initial-file".to_string(),
                String::new(),
            ]),
            "got {rows:?}"
        );
        assert!(
            items_of(&ctx.local_repo, &patch)
                .iter()
                .any(|data| matches!(data, ItemData::HunkLine { .. })),
            "the diff below it is still a diff"
        );
    }

    /// A patch that opens with a file's diff has nothing above it, and every
    /// file it touches is shown once.
    #[test]
    fn a_patch_of_several_files_shows_each_of_them_once() {
        let ctx = repo_setup_clone!();
        let patch = format!("{PATCH}{}", PATCH.replace("f.rs", "g.rs"));

        let items = items_of(&ctx.local_repo, &patch);

        assert!(
            matches!(items.first(), Some(ItemData::Delta { .. })),
            "got {items:?}"
        );
        assert_eq!(
            items
                .iter()
                .filter(|d| matches!(d, ItemData::Delta { .. }))
                .count(),
            2
        );
        assert_eq!(
            items
                .iter()
                .filter(|d| matches!(d, ItemData::HunkLine { .. }))
                .count(),
            6
        );
    }

    /// Unstructured rows are rows like any other: each one takes the cursor.
    #[test]
    fn the_cursor_moves_between_unstructured_rows() {
        let ctx = repo_setup_clone!();
        let mut screen = screen_of(&ctx, "one\ntwo\nthree\n");
        assert_eq!(screen.row_texts().len(), 3, "{:?}", screen.row_texts());

        screen.select_next(crate::screen::NavMode::IncludeSubLines);

        assert_eq!(selected_row(&screen), "two");
    }

    fn selected_row(screen: &Screen) -> String {
        screen
            .get_selected_item()
            .rendered
            .as_ref()
            .map(|row| row.iter().map(|(text, _)| text.as_str()).collect())
            .unwrap_or_default()
    }

    /// Input that is not a git patch offers no structure rather than failing.
    #[test]
    fn output_that_is_not_a_patch_yields_no_files() {
        let ctx = repo_setup_clone!();
        assert!(
            !items_of(&ctx.local_repo, "this is not a diff\nnor is this\n")
                .iter()
                .any(|data| matches!(
                    data,
                    ItemData::Delta { .. } | ItemData::Hunk { .. } | ItemData::HunkLine { .. }
                ))
        );
        assert!(items_of(&ctx.local_repo, "").is_empty());
    }

    /// ... and is shown as it arrived, rather than as an empty screen.
    #[test]
    fn output_that_is_not_a_patch_is_still_readable() {
        let ctx = repo_setup_clone!();
        let grep = "m.rs:2:    let alpha = 1;\nm.rs:3:    let gamma = 42;\n";
        let screen = screen_of(&ctx, grep);

        assert_eq!(
            screen.row_texts(),
            ["m.rs:2:    let alpha = 1;", "m.rs:3:    let gamma = 42;"]
        );
    }

    /// A diff against another rev is as live as any other: git names the
    /// command it ran, so gitu can run it again and ask for more of the file
    /// around each change.
    #[test]
    fn the_context_of_a_diff_against_a_rev_can_be_widened() {
        let ctx = repo_setup_clone!();
        let lines = (1..=21).map(|n| format!("line {n}\n")).collect::<String>();
        write(&ctx, &lines);
        run(&ctx.dir, &["git", "add", "f.txt"]);
        run(&ctx.dir, &["git", "commit", "-m", "add f.txt"]);
        run(&ctx.dir, &["git", "checkout", "-b", "topic"]);
        write(&ctx, &lines.replace("line 11\n", "LINE 11\n"));
        run(&ctx.dir, &["git", "commit", "-am", "change f.txt"]);

        let patch = run(&ctx.dir, &["git", "diff", "main"]);
        let argv = ["git", "diff", "main"].map(String::from).to_vec();

        assert!(
            hunk_lines(&ctx, &patch, &argv, Some("-U5")) > hunk_lines(&ctx, &patch, &argv, None)
        );
    }

    /// Output with no diff in it is still a question gitu holds, so editing it
    /// into one that has a diff turns rows into files and hunks.
    #[test]
    fn an_edit_that_asks_for_a_diff_gets_one() {
        let ctx = repo_setup_clone!();
        let config = config::init_test_config().unwrap();
        let repo = Repository::open(&ctx.dir).unwrap();
        let source = Source::of(
            paged(
                &run(&ctx.dir, &["git", "log"]),
                Some(["git", "log"].map(String::from).to_vec()),
            ),
            &[],
        );
        let items = |source: &Source| {
            source
                .items(&config, Some(&repo), &Default::default())
                .unwrap()
                .into_iter()
                .map(|item| item.data)
                .collect::<Vec<_>>()
        };

        assert!(
            !items(&source)
                .iter()
                .any(|data| matches!(data, ItemData::HunkLine { .. })),
            "a log has no diff in it"
        );

        let git = source.git_command().expect("the command was found");
        let edited = git.borrow().edited("git log -p").unwrap();
        *git.borrow_mut() = edited;

        assert!(
            items(&source)
                .iter()
                .any(|data| matches!(data, ItemData::HunkLine { .. })),
            "a log with patches does"
        );
    }

    /// Generated files and fixtures are noise in every patch, so saying so once
    /// in config drops them before the question is first asked.
    #[test]
    fn the_files_config_hides_are_gone_from_the_first_ask() {
        let ctx = repo_setup_clone!();
        let config = config::init_test_config().unwrap();
        let repo = Repository::open(&ctx.dir).unwrap();
        for file in ["a.rs", "a.pb.rs"] {
            std::fs::write(ctx.dir.join(file), "generated\n").unwrap();
        }
        run(&ctx.dir, &["git", "add", "."]);

        let source = Source::of(
            paged(
                &run(&ctx.dir, &["git", "diff", "--cached"]),
                Some(["git", "diff", "--cached"].map(String::from).to_vec()),
            ),
            &["*.pb.rs".to_owned()],
        );
        let files = source
            .items(&config, Some(&repo), &Default::default())
            .unwrap()
            .iter()
            .filter_map(|item| match &item.data {
                ItemData::Delta { diff, file_i, .. } => Some(
                    diff.file_diffs[*file_i]
                        .header
                        .new_file
                        .fmt(&diff.text)
                        .into_owned(),
                ),
                _ => None,
            })
            .collect::<Vec<_>>();

        assert_eq!(files, ["a.rs"]);
    }

    /// `git diff --stat` paged by gitu reads as git prints it, a row per file
    /// and the summary, and each file's row is that file.
    #[test]
    fn a_stat_shows_a_row_per_file_as_git_prints_it() {
        let ctx = repo_setup_clone!();
        let screen = stat_screen(&ctx);

        assert_eq!(
            screen.shown_row_texts(),
            run(&ctx.dir, &["git", "diff", "--stat"])
                .lines()
                .collect::<Vec<_>>()
        );
        assert_eq!(
            screen
                .visible_items()
                .filter(|&i| matches!(screen.items()[i].data, ItemData::Delta { .. }))
                .count(),
            2
        );
    }

    /// ... and each of those rows is a file, which unfolds to its diff.
    #[test]
    fn a_file_in_a_stat_unfolds_to_its_diff() {
        let ctx = repo_setup_clone!();
        let mut screen = stat_screen(&ctx);
        let shows_a_line = |screen: &Screen| {
            screen
                .visible_items()
                .any(|i| matches!(screen.items()[i].data, ItemData::HunkLine { .. }))
        };
        assert!(!shows_a_line(&screen));

        screen.toggle_section().unwrap();

        assert!(shows_a_line(&screen));
    }

    /// ... and an unfolded file is headed by its stat row, not the renderer's
    /// file header.
    #[test]
    fn an_unfolded_stat_file_keeps_its_stat_row() {
        let ctx = repo_setup_clone!();
        let mut screen = stat_screen(&ctx);
        let stat_row = screen.shown_row_texts()[0].clone();

        screen.toggle_section().unwrap();

        assert_eq!(screen.shown_row_texts()[0], stat_row);
        assert_eq!(
            screen.get_selected_item().header.as_deref().map(|row| row
                .iter()
                .map(|(text, _)| text.as_str())
                .collect::<String>()),
            Some(stat_row)
        );
    }

    /// Moving down a stat goes from file to file.
    #[test]
    fn the_cursor_moves_down_a_stat_file_by_file() {
        let ctx = repo_setup_clone!();
        let mut screen = stat_screen(&ctx);
        let first = screen.get_selected_item().data.clone();

        screen.select_next(crate::screen::NavMode::Normal);

        assert!(
            matches!(first, ItemData::Delta { file_i: 0, .. }),
            "{first:?}"
        );
        assert!(
            matches!(
                screen.get_selected_item().data,
                ItemData::Delta { file_i: 1, .. }
            ),
            "{:?}",
            screen.get_selected_item().data
        );
    }

    /// Folding everything from within a file's diff leaves the cursor on that
    /// file.
    #[test]
    fn folding_all_from_within_a_stat_file_keeps_the_cursor_on_it() {
        let ctx = repo_setup_clone!();
        for file_i in 0..2 {
            let mut screen = stat_screen(&ctx);
            for _ in 0..file_i {
                screen.select_next(crate::screen::NavMode::Normal);
            }
            screen.toggle_section().unwrap();
            for _ in 0..3 {
                screen.select_next(crate::screen::NavMode::IncludeSubLines);
            }
            assert!(
                matches!(screen.get_selected_item().data, ItemData::HunkLine { .. }),
                "{:?}",
                screen.get_selected_item().data
            );

            screen.toggle_all_sections();

            assert!(
                matches!(
                    screen.get_selected_item().data,
                    ItemData::Delta { file_i: i, .. } if i == file_i
                ),
                "file {file_i}: {:?}",
                screen.get_selected_item().data
            );
        }
    }

    /// The screen for `git diff --stat` of changes to two files.
    fn stat_screen(ctx: &RepoTestContext) -> Screen {
        std::fs::write(ctx.dir.join("initial-file"), "hello\nworld\n").unwrap();
        std::fs::write(ctx.dir.join("second-file"), "one\n").unwrap();
        run(&ctx.dir, &["git", "add", "-N", "second-file"]);
        let argv = ["git", "diff", "--stat"].map(String::from).to_vec();

        create(
            Arc::new(config::init_test_config().unwrap()),
            Rc::new(Repository::open(&ctx.dir).unwrap()),
            RenderParams {
                size: (80, 20),
                features: Rc::from([]),
                context: None,
                difftastic: false,
                difftastic_all: false,
                streaming: false,
                config: Default::default(),
            },
            paged(&run(&ctx.dir, &["git", "diff", "--stat"]), Some(argv)),
        )
        .unwrap()
    }

    fn write(ctx: &RepoTestContext, content: &str) {
        std::fs::write(ctx.dir.join("f.txt"), content).unwrap();
    }

    /// How many lines of the diff the screen shows, for the patch git piped and
    /// the command it ran to make it.
    fn hunk_lines(
        ctx: &RepoTestContext,
        patch: &str,
        argv: &[String],
        context: Option<&str>,
    ) -> usize {
        let config = config::init_test_config().unwrap();
        let repo = Repository::open(&ctx.dir).unwrap();
        Source::of(paged(patch, Some(argv.to_vec())), &[])
            .items(
                &config,
                Some(&repo),
                &RenderParams {
                    context: context.map(Rc::from),
                    ..Default::default()
                },
            )
            .unwrap()
            .iter()
            .filter(|item| matches!(item.data, ItemData::HunkLine { .. }))
            .count()
    }
}
