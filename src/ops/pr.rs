//! Review a GitHub PR: check it out, see its diff with GitHub's Viewed
//! checkbox on each file, tick them off, open a line on GitHub, and write
//! comments in a box in the diff.

use super::{Action, OpTrait};
use crate::{
    Res,
    app::{App, KeyUse, PromptParams, State},
    error::Error,
    git::{self, diff::Diff},
    item_data::ItemData,
    picker::{PickerData, PickerItem, PickerState},
    pr::{
        self, CommentEditor, EditorTarget, OpenThreads, PrBackend, Side, ViewedState,
        github::{GitHubPr, PrState as GitHubPrState},
        local::{self, LocalBackend, NOT_DRAFT, Purpose},
        remote::Consent,
        workspace::WorkspaceThreads,
    },
    prompt::HistoryKind,
    screen,
    style::Style,
    term::Term,
    text_area::{Outcome, TextArea},
};
use crossterm::event::KeyEvent;
use std::{
    rc::Rc,
    sync::{Arc, mpsc},
};

const NO_REVIEW: &str = "No review here: O O opens one";
const NOT_ON_GITHUB: &str = "This PR's comments are not on GitHub";
const PR_NOT_ON_GITHUB: &str = "This PR is not on GitHub";

/// Open the current branch's PR: its local PR, linked to its GitHub PR if it has one (see
/// [`LocalBackend::new`]). Nothing is checked out.
pub(crate) struct PrCurrent;
impl OpTrait for PrCurrent {
    fn get_action(&self, _target: &ItemData) -> Option<Action> {
        Some(Rc::new(|app, term| open_current(app, term, None)))
    }

    fn display(&self, _state: &State) -> String {
        "current".into()
    }
}

pub(crate) struct PrOther;
impl OpTrait for PrOther {
    fn get_action(&self, _target: &ItemData) -> Option<Action> {
        Some(Rc::new(|app, term| {
            let selector = app.prompt(
                term,
                &PromptParams {
                    prompt: "PR number or URL".into(),
                    ..Default::default()
                },
            )?;
            open_pr(app, term, Some(&selector))
        }))
    }

    fn display(&self, _state: &State) -> String {
        "check out other".into()
    }
}

/// Open the PR's page on GitHub: the PR on screen, or else the current branch's.
pub(crate) struct PrOpenOnGithub;
impl OpTrait for PrOpenOnGithub {
    fn get_action(&self, _target: &ItemData) -> Option<Action> {
        Some(Rc::new(|app, _term| {
            let on_screen = app.screen().threads.clone().filter(|t| t.pr().is_some());
            let url = if let Some(threads) = on_screen {
                let pr = threads.pr().unwrap();
                match pr.backend.url() {
                    Some(url) => Some(url),
                    None => {
                        app.take_github_answer(true)?;
                        pr.backend.url()
                    }
                }
            } else {
                let repo = app.state.repo()?;
                if let Some(url) =
                    LocalBackend::stored(Rc::clone(&repo), Arc::clone(&app.state.github))?
                        .and_then(|local| local.url())
                {
                    Some(url)
                } else {
                    let branch = local::current_branch(&repo)?;
                    app.state.github.pr_for_branch(&branch)?.map(|pr| pr.url)
                }
            };
            match url {
                Some(url) => app.state.github.open(&url),
                None => {
                    app.display_error(PR_NOT_ON_GITHUB);
                    Ok(())
                }
            }
        }))
    }

    fn display(&self, _state: &State) -> String {
        "open on GitHub".into()
    }
}

/// Toggle between the PR's guided walkthrough view and its standard full diff.
pub(crate) struct PrToggleWalkthrough;
impl OpTrait for PrToggleWalkthrough {
    fn get_action(&self, _target: &ItemData) -> Option<Action> {
        Some(Rc::new(|app, _term| {
            let Some(threads) = app.screen().threads.clone() else {
                app.display_error(NO_REVIEW);
                return Ok(());
            };
            let Some(pr) = threads.pr() else {
                app.display_error(NO_REVIEW);
                return Ok(());
            };
            if pr.view.get() == pr::PrView::Walkthrough {
                pr.view.set(pr::PrView::Full);
            } else {
                threads.reread_threads()?;
                if pr.walkthroughs.borrow().is_empty() {
                    app.display_error("No walkthrough for this review");
                    return Ok(());
                }
                pr.view.set(pr::PrView::Walkthrough);
            }
            app.screen_mut().refresh()?;
            Ok(())
        }))
    }

    fn display(&self, _state: &State) -> String {
        "walkthrough".into()
    }
}

/// Explicitly record a review checkpoint: on a commit row (e.g. in the log view), marks that
/// commit; on a review screen, marks the review's current head commit.
pub(crate) struct PrCheckpoint;
impl OpTrait for PrCheckpoint {
    fn get_action(&self, target: &ItemData) -> Option<Action> {
        let commit_oid = match target {
            ItemData::Commit { oid, .. } => Some(oid.clone()),
            _ => None,
        };
        Some(Rc::new(move |app, _term| {
            if let Some(ref commit_oid) = commit_oid {
                let repo = app.state.repo()?;
                let local =
                    match LocalBackend::stored(Rc::clone(&repo), Arc::clone(&app.state.github))? {
                        Some(local) => local,
                        None => {
                            LocalBackend::for_current_branch(repo, Arc::clone(&app.state.github))?
                        }
                    };
                let oid = local.set_checkpoint_at(Some(commit_oid))?;
                for screen in &app.state.screens {
                    if let Some(pr) = screen.threads.as_ref().and_then(|t| t.pr()) {
                        *pr.last_reviewed.borrow_mut() = Some(oid);
                    }
                }
                app.display_info(format!(
                    "Checkpoint set at {}",
                    pr::walkthrough::short_oid(oid)
                ));
                return Ok(());
            }
            let Some(threads) = app.screen().threads.clone() else {
                app.display_error(NO_REVIEW);
                return Ok(());
            };
            let Some(pr) = threads.pr() else {
                app.display_error(NO_REVIEW);
                return Ok(());
            };
            let Some(local) = pr.backend.as_local() else {
                app.display_error("Checkpoints are only supported on local reviews");
                return Ok(());
            };
            let oid = local.set_checkpoint()?;
            *pr.last_reviewed.borrow_mut() = Some(oid);
            if pr.view.get() == pr::PrView::SinceReviewed {
                pr.view.set(pr::PrView::Full);
                app.screen_mut().refresh()?;
            }
            app.display_info(format!(
                "Checkpoint set at {}",
                pr::walkthrough::short_oid(oid)
            ));
            Ok(())
        }))
    }

    fn is_target_op(&self) -> bool {
        true
    }

    fn display(&self, _state: &State) -> String {
        "mark reviewed".into()
    }
}

/// Toggle between the full PR diff and changes since the last review checkpoint
/// (`last_reviewed..HEAD`).
pub(crate) struct PrSinceReviewed;
impl OpTrait for PrSinceReviewed {
    fn get_action(&self, _target: &ItemData) -> Option<Action> {
        Some(Rc::new(|app, _term| {
            let Some(threads) = app.screen().threads.clone() else {
                app.display_error(NO_REVIEW);
                return Ok(());
            };
            let Some(pr) = threads.pr() else {
                app.display_error(NO_REVIEW);
                return Ok(());
            };
            if pr.view.get() == pr::PrView::SinceReviewed {
                pr.view.set(pr::PrView::Full);
            } else {
                threads.reread_threads()?;
                let Some(last) = *pr.last_reviewed.borrow() else {
                    app.display_error("No review checkpoint set: O m marks one");
                    return Ok(());
                };
                if pr.since_reviewed_range().is_none() {
                    app.display_info(format!(
                        "No commits since last reviewed ({})",
                        pr::walkthrough::short_oid(last)
                    ));
                    return Ok(());
                }
                pr.view.set(pr::PrView::SinceReviewed);
            }
            app.screen_mut().refresh()?;
            Ok(())
        }))
    }

    fn display(&self, _state: &State) -> String {
        "since reviewed".into()
    }
}

/// Clear all walkthrough chapters on the PR and return to the standard diff.
pub(crate) struct PrClearWalkthrough;
impl OpTrait for PrClearWalkthrough {
    fn get_action(&self, _target: &ItemData) -> Option<Action> {
        Some(Rc::new(|app, _term| {
            let Some(threads) = app.screen().threads.clone() else {
                app.display_error(NO_REVIEW);
                return Ok(());
            };
            let Some(pr) = threads.pr() else {
                app.display_error(NO_REVIEW);
                return Ok(());
            };
            let Some(local) = pr.backend.as_local() else {
                app.display_error("Walkthroughs are only supported on local PRs");
                return Ok(());
            };
            let removed = local.clear_walkthroughs(None)?;
            pr.walkthroughs.borrow_mut().clear();
            if pr.view.get() == pr::PrView::Walkthrough {
                pr.view.set(pr::PrView::Full);
                app.screen_mut().refresh()?;
            }
            app.display_info(format!("Cleared {removed} walkthrough chapter(s)"));
            Ok(())
        }))
    }

    fn display(&self, _state: &State) -> String {
        "clear walkthrough".into()
    }
}

/// Check out the GitHub PR `selector` refers to, and open it as `O O` opens the current branch's.
/// Uncommitted changes stop it, rather than being carried onto the PR's branch.
fn open_pr(app: &mut App, term: &mut Term, selector: Option<&str>) -> Res<()> {
    let repo = app.state.repo()?;
    let workdir = repo.workdir().ok_or(Error::NoRepoWorkdir)?;
    let uncommitted = git::status(workdir)?
        .files
        .iter()
        .any(|file| file.status_code != ['?', '?']);
    if uncommitted {
        return Err(Error::PrCheckoutDirty);
    }

    let github = Arc::clone(&app.state.github);
    let pr = github.pr(selector)?;
    app.run_cmd(term, &[], github.checkout(&pr))?;
    open_current(app, term, Some(pr.number))
}

/// Open the current branch's PR, which must be linked to the GitHub PR `expected` if given: its
/// reviews are fetched from GitHub if it is linked, and a PR not checked against GitHub says so.
/// A PR opened before is drawn as last fetched while GitHub is asked for it, unless it is to be
/// `expected`'s, as GitHub was just asked for that.
pub(crate) fn open_current(app: &mut App, term: &mut Term, expected: Option<u64>) -> Res<()> {
    let repo = app.state.repo()?;
    if expected.is_none()
        && let Some(local) = LocalBackend::stored(Rc::clone(&repo), Arc::clone(&app.state.github))?
    {
        // How the branch stands against the PR as GitHub last described it is said now, and
        // again once GitHub answers if that has changed.
        let checked = match local.linked_pr() {
            Some(pr) => local
                .compare_with_github(Some(&pr), Purpose::Review)
                .map_err(local::opening)?,
            None => Default::default(),
        };
        if let Some(warning) = &checked.warning {
            app.confirm(
                term,
                format!("{warning} Open your local branch anyway? [y/n]"),
            )?;
        }
        let is_linked = local.linked_pr().is_some();
        confirm_authors(app, term, &local)?;
        let pr = show_pr(app, term, Rc::new(local))?;
        if let Some(note) = &checked.note {
            app.display_info(note.clone());
        }
        if is_linked {
            return app.ask_github(ask_github(app, pr, Some(checked), None));
        }
        return Ok(());
    }
    let local = LocalBackend::for_current_branch(repo, Arc::clone(&app.state.github))?;
    // A PR not checked against GitHub, as gh couldn't say what it is, says so instead.
    let checked = if local.unchecked().is_some() || local.is_github_offline() {
        Default::default()
    } else {
        local
            .compare_with_github(local.linked_pr().as_ref(), Purpose::Review)
            .map_err(local::opening)?
    };
    if let Some(warning) = checked.warning {
        app.confirm(
            term,
            format!("{warning} Open your local branch anyway? [y/n]"),
        )?;
    }
    let note = checked.note;
    if let Some(expected) = expected
        && local.linked_number() != Some(expected)
    {
        return Err(Error::Gh(format!(
            "Couldn't open PR #{expected}: the branch checked out for it has {}",
            match local.linked_number() {
                Some(number) => format!("GitHub's PR #{number}"),
                None => "no GitHub PR".to_owned(),
            }
        )));
    }
    confirm_authors(app, term, &local)?;
    // GitHub was asked for the PR just now: only its reviews are to be fetched.
    local.fetch_linked()?;
    let unchecked = local.unchecked().map(str::to_owned);
    show_pr(app, term, Rc::new(local))?;
    rebuild_status(app)?;
    if let Some(unchecked) = unchecked {
        app.display_error(unchecked);
    }
    if let Some(note) = note {
        app.display_info(note);
    }
    Ok(())
}

/// Ask the user to go on if the PR's commits are by more than one author, as they would be if
/// its base were wrong.
fn confirm_authors(app: &mut App, term: &mut Term, local: &LocalBackend) -> Res<()> {
    let authors = local.commit_authors()?;
    if authors.len() > 1 {
        app.confirm(
            term,
            format!(
                "The PR's commits are by {} authors: {}. Open it? [y/n]",
                authors.len(),
                authors.join(", ")
            ),
        )?;
    }
    Ok(())
}

/// Sync the current branch's PR with GitHub (see [`pr::post::sync`]): if the branch is out of
/// step with GitHub and a safe git command can reconcile it (fetch, non-forced push, or
/// fast-forward), ask to run it first; then add every draft comment to the user's pending review
/// on GitHub and fetch. With no PR on GitHub, ask before creating one.
pub(crate) struct PrSync;
impl OpTrait for PrSync {
    fn get_action(&self, _target: &ItemData) -> Option<Action> {
        Some(Rc::new(|app, term| {
            app.take_github_answer(true)?;
            // The PR on screen, if it is a local PR's, which may be into another base than the
            // default.
            let on_screen = app.screen().threads.clone();
            let for_current_branch;
            let local = match on_screen.as_ref().and_then(|pr| pr.backend.as_local()) {
                Some(local) => local,
                None => {
                    for_current_branch = LocalBackend::for_current_branch(
                        app.state.repo()?,
                        Arc::clone(&app.state.github),
                    )?;
                    &for_current_branch
                }
            };
            let pr = reconcile_for_sync(app, term, local)?;
            // Creating a PR makes the branch visible to everyone who can see the repository.
            let create_pr = if pr.is_none() {
                let default_title = local.default_pr_title()?;
                let title = app.prompt(
                    term,
                    &PromptParams {
                        prompt: "No PR on GitHub — draft PR title".into(),
                        create_default_value: Box::new(move |_| Some(default_title.clone())),
                        prefill: true,
                        ..Default::default()
                    },
                )?;
                if title.trim().is_empty() {
                    return Err(Error::Gh(
                        "Couldn't create a PR: title can't be empty".to_owned(),
                    ));
                }
                let body = app.prompt(
                    term,
                    &PromptParams {
                        prompt: "Draft PR body".into(),
                        ..Default::default()
                    },
                )?;
                Some(pr::post::CreatePr { title, body })
            } else {
                None
            };
            let github = Arc::clone(&app.state.github);
            let synced = pr::post::sync(local, github, create_pr.as_ref());
            // What sync did is shown, as drafts it moved, even when it posted nothing.
            reread_pr(app)?;
            app.update_screens()?;
            app.display_info(synced?.summary());
            Ok(())
        }))
    }

    fn display(&self, _state: &State) -> String {
        "sync with GitHub".into()
    }
}

/// Reconcile the local branch with GitHub before `O s` syncs reviews, asking `y/n` before running
/// any safe git command (fetch, non-forced push, or fast-forward). Refuses without prompting when
/// the branch has diverged or its base has unpushed commits.
fn reconcile_for_sync(
    app: &mut App,
    term: &mut Term,
    local: &LocalBackend,
) -> Res<Option<GitHubPr>> {
    let mut last_shortfall = None;
    let mut pushed: Option<String> = None;
    loop {
        let pr =
            local::wait_for_pr_head(app.state.github.as_ref(), local.head(), pushed.as_deref())?;
        pushed = None;
        match local.standing(pr.as_ref(), Purpose::Post)? {
            Ok(_) => return Ok(pr),
            Err(out_of_step) => {
                let failed_to_advance = last_shortfall.as_ref() == Some(&out_of_step.shortfall);
                let Some((shown, cmd, is_push)) = (!failed_to_advance)
                    .then(|| sync_fix_command(&out_of_step, pr.as_ref()))
                    .flatten()
                else {
                    let prefix = if pr.is_none() {
                        "Couldn't create a PR"
                    } else {
                        "Couldn't sync"
                    };
                    return Err(Error::Gh(format!("{prefix}: {out_of_step}")));
                };
                let prompt = format!("{}. Run `{shown}`? (y or n)", out_of_step.problem());
                app.confirm(term, prompt)?;
                app.run_cmd(term, &[], cmd)?;
                last_shortfall = Some(out_of_step.shortfall);
                if is_push {
                    pushed = local.pushed()?;
                }
            }
        }
    }
}

/// The safe git command that resolves `out_of_step` for `O s`, together with how to display it and
/// whether it pushes commits to GitHub. Returns `None` when the user must reconcile manually.
fn sync_fix_command(
    out_of_step: &crate::pr::standing::OutOfStep,
    pr: Option<&GitHubPr>,
) -> Option<(String, std::process::Command, bool)> {
    use crate::pr::standing::Shortfall;
    let (branch, remote) = (&out_of_step.branch, &out_of_step.remote);
    let mut cmd = std::process::Command::new("git");
    match &out_of_step.shortfall {
        Shortfall::NotHere { .. } | Shortfall::BaseBehind => {
            cmd.args(["fetch", remote]);
            Some((format!("git fetch {remote}"), cmd, false))
        }
        Shortfall::Ahead { .. } => {
            cmd.args(["push", remote, branch]);
            Some((format!("git push {remote} {branch}"), cmd, true))
        }
        Shortfall::NotOnGitHub => {
            cmd.args(["push", "-u", remote, branch]);
            Some((format!("git push -u {remote} {branch}"), cmd, true))
        }
        Shortfall::Behind { .. } => {
            if let Some(pr) = pr {
                let short = &pr.head_oid[..pr.head_oid.len().min(7)];
                cmd.args(["merge", "--ff-only", &pr.head_oid]);
                Some((format!("git merge --ff-only {short}"), cmd, false))
            } else {
                cmd.args(["pull", "--ff-only", remote, branch]);
                Some((format!("git pull --ff-only {remote} {branch}"), cmd, false))
            }
        }
        Shortfall::Diverged(_) | Shortfall::BaseNotOnGitHub { .. } => None,
    }
}

/// Show the threads of the PR on screen, or else of the current branch's, which is opened, in a
/// view of their own, each as on the PR's screen, narrowed as words are typed to those that match
/// them, and go to the one chosen in the PR's diff.
pub(crate) struct PrThreads;
impl OpTrait for PrThreads {
    fn get_action(&self, _target: &ItemData) -> Option<Action> {
        Some(Rc::new(show_threads))
    }

    fn display(&self, _state: &State) -> String {
        "threads".into()
    }
}

/// Whether `data` is a thread's first row, where the thread view's cursor stops.
fn is_thread(data: &ItemData) -> bool {
    matches!(data, ItemData::ReviewThread { .. })
}

/// The thread view (see [`PrThreads`]). While words are typed, up and down (or ctrl+p and ctrl+n)
/// move between threads, alt+up and alt+down step through what was typed before, as up and down do
/// in the other prompts, enter or right goes to the thread under the cursor, and esc clears what was
/// typed, or, with nothing typed, closes the view.
fn show_threads(app: &mut App, term: &mut Term) -> Res<()> {
    // With no threads on screen, the current branch's PR is opened, as `O O` opens it.
    if app.screen().threads.is_none() {
        open_current(app, term, None)?;
    }
    let threads = app.screen().threads.clone().expect("threads just opened");
    let pattern = Rc::new(std::cell::RefCell::new(String::new()));
    let (view_threads, view_pattern, repo) = (
        Rc::clone(&threads),
        Rc::clone(&pattern),
        app.state.repo.clone(),
    );
    let config_dir = app.state.config_dir();
    let size = term.size().map_err(Error::Term)?;
    let screen = screen::Screen::new(
        Arc::clone(&app.state.config),
        app.render_params(size),
        Box::new(move |params| {
            let config = &params.config;
            let options = comment_options(&view_threads, config, &config_dir, &params.features);
            Ok(screen::threads::thread_view(
                &view_threads,
                repo.as_deref(),
                params.width(),
                &options,
                Style::from(&config.style.pr_summary),
                &view_pattern.borrow(),
            ))
        }),
    )?;
    app.state.screens.push(screen);
    app.screen_mut().select_revealing(is_thread);

    let narrow = |app: &mut App, pattern: &std::cell::RefCell<String>, value: &str| {
        *pattern.borrow_mut() = value.to_owned();
        let refreshed = app.screen_mut().refresh();
        app.screen_mut().select_revealing(is_thread);
        if let Err(e) = refreshed {
            app.display_error(e.to_string());
        }
    };
    let (edited, cleared) = (Rc::clone(&pattern), Rc::clone(&pattern));
    let answer = app.prompt(
        term,
        &PromptParams {
            prompt: "Threads".into(),
            history: Some(HistoryKind::ThreadFilter),
            on_edit: Some(Box::new(move |app, value| narrow(app, &edited, value))),
            on_key: Some(Box::new(move |app, key| {
                use crossterm::event::{KeyCode, KeyModifiers};
                match (key.code, key.modifiers) {
                    (KeyCode::Up | KeyCode::Down, KeyModifiers::ALT) => {
                        let plain = crossterm::event::KeyEvent::new(key.code, KeyModifiers::NONE);
                        app.state.prompt.handle_key(plain);
                        KeyUse::Taken
                    }
                    (KeyCode::Down, KeyModifiers::NONE)
                    | (KeyCode::Char('n'), KeyModifiers::CONTROL) => {
                        app.screen_mut().select_adjacent_matching(is_thread, false);
                        KeyUse::Taken
                    }
                    (KeyCode::Up, KeyModifiers::NONE)
                    | (KeyCode::Char('p'), KeyModifiers::CONTROL) => {
                        app.screen_mut().select_adjacent_matching(is_thread, true);
                        KeyUse::Taken
                    }
                    (KeyCode::Right, _) => KeyUse::Answers,
                    (KeyCode::Esc, _) if !app.state.prompt.state.value.is_empty() => {
                        app.state.prompt.state.value.clear();
                        app.state.prompt.state.move_to(0);
                        narrow(app, &cleared, "");
                        KeyUse::Taken
                    }
                    _ => KeyUse::Typed,
                }
            })),
            ..Default::default()
        },
    );
    let chosen = match app.screen().selected_target() {
        ItemData::ReviewThread { thread_id, .. } | ItemData::ReviewComment { thread_id, .. } => {
            Some(thread_id)
        }
        _ => None,
    };
    app.state.screens.pop();
    match answer {
        Ok(_) => {}
        Err(Error::PromptAborted) => return Ok(()),
        Err(e) => return Err(e),
    }
    let Some(chosen) = chosen else {
        app.display_error("No thread matches");
        return Ok(());
    };
    let found = app.screen_mut().select_revealing(
        |data| matches!(data, ItemData::ReviewThread { thread_id, .. } if *thread_id == chosen),
    );
    if !found {
        return Err(Error::LocalPr(format!(
            "Couldn't find thread {chosen} on the PR's screen"
        )));
    }
    Ok(())
}

/// Open a screen with the diff of the PR `backend` is for, with its checkboxes and threads.
fn show_pr(app: &mut App, term: &mut Term, backend: Rc<dyn PrBackend>) -> Res<Rc<OpenThreads>> {
    let pr = Rc::new(OpenThreads::for_pr(backend)?);
    let pr_state = pr.pr().expect("for_pr sets PrState");
    let repo = app.state.repo()?;

    let (threads_pr, decor_repo) = (Rc::clone(&pr), Rc::clone(&repo));
    let (width, height) = term.size().map_err(Error::Term)?;
    let mut screen = screen::pager::pr_decorated(
        Arc::clone(&app.state.config),
        Rc::clone(&repo),
        app.render_params((width.saturating_sub(pr::FILE_PREFIX_WIDTH), height)),
        Rc::clone(&pr),
        vec!["git".into(), "diff".into(), pr_state.diff_range()?],
        Rc::new(move |params, items| {
            let config = &params.config;
            let dir = decor_repo.workdir().unwrap_or(decor_repo.path());
            let options = comment_options(&threads_pr, config, dir, &params.features);
            let layout = screen::threads::Layout {
                width: params.width(),
                top_margin: config.general.pr_summary_top_margin,
            };
            let error_style = Style::from(&config.style.error_msg);
            let summary_style = Style::from(&config.style.pr_summary);
            screen::threads::with_threads(
                items,
                &threads_pr,
                layout,
                &options,
                summary_style,
                error_style,
            )
        }),
    )?;
    *pr_state.git.borrow_mut() = screen.git_command.clone();
    screen.show_threads(Rc::clone(&pr));
    app.state.screens.push(screen);
    tell_finished_pr(app, &pr);
    Ok(pr)
}

/// Open the file under the cursor whole, as committed, at the cursor's line, to comment on its
/// lines for an agent to answer (see [`LocalBackend::for_files`]); or, where no file is under the
/// cursor, or in the file view, a file picked from those committed.
pub(crate) struct OpenFile;
impl OpTrait for OpenFile {
    fn get_action(&self, target: &ItemData) -> Option<Action> {
        let under_cursor = file_of(target).map(|(diff, file_i)| {
            let line = line_of(target).map(|(_, line)| line);
            (pr::file_path(diff, file_i), line)
        });
        Some(Rc::new(move |app, term| {
            let (path, line) = match (&under_cursor, app.screen().file.is_some()) {
                (Some(under_cursor), false) => under_cursor.clone(),
                _ => match pick_file(app, term)? {
                    Some(path) => (path, None),
                    None => return Ok(()),
                },
            };
            open_file(app, term, path, line)
        }))
    }

    fn display(&self, _state: &State) -> String {
        "Open a file".into()
    }
}

/// A file picked from those in the repository's working tree (tracked or untracked, excluding
/// ignored files), or `None` if the picker is cancelled.
fn pick_file(app: &mut App, term: &mut Term) -> Res<Option<String>> {
    let error =
        |e: git2::Error| Error::LocalPr(format!("Couldn't list the repository's files: {e}"));
    let repo = app.state.repo()?;
    let workdir = repo.workdir().ok_or_else(|| {
        Error::LocalPr("Couldn't list files: repository has no working tree".into())
    })?;
    let mut paths = std::collections::BTreeSet::new();
    if let Ok(tree) = repo.head().and_then(|head| head.peel_to_tree()) {
        tree.walk(git2::TreeWalkMode::PreOrder, |dir, entry| {
            if entry.kind() == Some(git2::ObjectType::Blob)
                && let Some(name) = entry.name()
            {
                let path = format!("{dir}{name}");
                if workdir.join(&path).exists() {
                    paths.insert(path);
                }
            }
            git2::TreeWalkResult::Ok
        })
        .map_err(error)?;
    }
    let mut opts = git2::StatusOptions::new();
    opts.include_untracked(true).recurse_untracked_dirs(true);
    if let Ok(statuses) = repo.statuses(Some(&mut opts)) {
        for entry in statuses.iter() {
            if let Some(path) = entry.path()
                && workdir.join(path).is_file()
            {
                paths.insert(path.to_owned());
            }
        }
    }
    let items = paths
        .into_iter()
        .map(|path| PickerItem::new(path.clone(), PickerData::Item(path)))
        .collect();
    match app.pick(term, PickerState::new("Open file", items, false))? {
        Some(PickerData::Item(path)) => Ok(Some(path)),
        Some(PickerData::CustomInput(_)) => unreachable!("the picker takes no custom input"),
        None => Ok(None),
    }
}

/// Build the file view screen for `disk_path` (displayed as `display_path` relative to `root`), at
/// `line` if given, with workspace threads under their lines when experimental features are
/// enabled. Works with or without a git repository.
pub(crate) fn file_screen(
    config: Arc<crate::config::Config>,
    repo: Option<Rc<git2::Repository>>,
    root: std::path::PathBuf,
    mut params: crate::items::RenderParams,
    disk_path: std::path::PathBuf,
    display_path: String,
    line: Option<u32>,
) -> Res<crate::screen::Screen> {
    let config_dir = repo
        .as_deref()
        .map(|r| r.workdir().unwrap_or(r.path()).to_path_buf())
        .unwrap_or_else(|| root.clone());
    let mut screen = if config.general.experimental {
        let backend = WorkspaceThreads::new(root, repo.as_deref())?;
        let threads = Rc::new(OpenThreads::for_workspace(Rc::new(backend))?);
        let decor_threads = Rc::clone(&threads);
        params.size.0 = params.size.0.saturating_sub(pr::FILE_PREFIX_WIDTH);
        let mut screen = screen::pager::whole(
            Arc::clone(&config),
            repo,
            params,
            disk_path,
            display_path.clone(),
            Rc::new(move |params, items| {
                let config = &params.config;
                let options =
                    comment_options(&decor_threads, config, &config_dir, &params.features);
                let layout = screen::threads::Layout {
                    width: params.width(),
                    top_margin: config.general.pr_summary_top_margin,
                };
                let error_style = Style::from(&config.style.error_msg);
                let summary_style = Style::from(&config.style.pr_summary);
                screen::threads::with_threads(
                    items,
                    &decor_threads,
                    layout,
                    &options,
                    summary_style,
                    error_style,
                )
            }),
        )?;
        screen.show_threads(threads);
        screen
    } else {
        screen::pager::whole(
            config,
            repo,
            params,
            disk_path,
            display_path.clone(),
            Rc::new(|_params, items| items),
        )?
    };
    screen.file = Some(display_path);
    if let Some(line) = line {
        screen.select_matching(|data| new_line_of(data) == Some(line));
    }
    Ok(screen)
}

/// Open the file view: the file at `path` whole, as in the working tree, at `line`, with
/// workspace threads under their lines.
fn open_file(app: &mut App, term: &mut Term, path: String, line: Option<u32>) -> Res<()> {
    let size = term.size().map_err(Error::Term)?;
    let root = app.state.workspace_root()?;
    let disk_path = root.join(&path);
    let screen = file_screen(
        Arc::clone(&app.state.config),
        app.state.repo.clone(),
        root,
        app.render_params(size),
        disk_path,
        path,
        line,
    )?;
    app.state.screens.push(screen);
    Ok(())
}

/// The new side's number of the line `data` is, if it is a line of a diff.
fn new_line_of(data: &ItemData) -> Option<u32> {
    match line_of(data)? {
        (Side::New, line) => Some(line),
        (Side::Old, _) => None,
    }
}

/// Once a push is done, ask GitHub again for the PR on screen, if there is one, as GitHub may
/// have it at the commits pushed, waiting for GitHub to have them (see [`local::ask`]).
pub(crate) fn after_push(app: &mut App, _term: &mut Term) -> Res<()> {
    let Some(pr) = app.screen().threads.clone() else {
        return Ok(());
    };
    let Some(local) = pr.backend.as_local() else {
        return Ok(());
    };
    let pushed = local.pushed()?;
    pr.repin()?;
    app.update_screens()?;
    app.ask_github(ask_github(app, pr, None, pushed))
}

/// Read the checkboxes and threads of the screen again, as recorded here, as they may have
/// changed elsewhere, such as by an agent.
pub(crate) fn reread_pr(app: &mut App) -> Res<()> {
    if let Some(threads) = app.screen().threads.clone() {
        if let Some(pr) = threads.pr() {
            *pr.viewed.borrow_mut() = pr.backend.viewed()?;
        }
        threads.repin()?;
        *threads.options.borrow_mut() = None;
    }
    Ok(())
}

/// Read the PR or workspace threads on screen again, as [`reread_pr`] does, and ask GitHub for it
/// again if it is a PR, as `g r` does: what GitHub says is drawn when it arrives.
pub(crate) fn refresh_pr(app: &mut App) -> Res<()> {
    reread_pr(app)?;
    app.update_screens()?;
    match app.screen().threads.clone() {
        Some(pr) if pr.pr().is_some() => app.ask_github(ask_github(app, pr, None, None)),
        _ => Ok(()),
    }
}

/// Build the status screen again, if one is open, as it shows the current branch's PR as recorded
/// here, which asking GitHub may have changed: linked it to a GitHub PR, or found it merged.
fn rebuild_status(app: &mut App) -> Res<()> {
    for screen in &mut app.state.screens {
        if screen.is_status {
            screen.refresh()?;
        }
    }
    Ok(())
}

/// GitHub being asked for a local PR on screen, on a thread of its own, so that the screen can
/// be used meanwhile.
pub(crate) struct AskingGitHub {
    pub pr: Rc<OpenThreads>,
    /// For a PR being opened, what was said of how its branch stands against the PR as GitHub
    /// last described it, so that GitHub's answer says what has changed.
    opening: Option<local::Checked>,
    answer: mpsc::Receiver<Res<local::Answer>>,
}

impl AskingGitHub {
    /// GitHub's answer, if it has arrived, or once it has, if `wait`.
    pub fn answer(&self, wait: bool) -> Option<Res<local::Answer>> {
        let stopped = || Error::Gh("Couldn't ask GitHub: the thread asking it stopped".to_owned());
        match wait {
            true => Some(self.answer.recv().unwrap_or_else(|_| Err(stopped()))),
            false => match self.answer.try_recv() {
                Ok(answer) => Some(answer),
                Err(mpsc::TryRecvError::Empty) => None,
                Err(mpsc::TryRecvError::Disconnected) => Some(Err(stopped())),
            },
        }
    }
}

/// Start asking GitHub for the PR `pr`, if it is a local PR, waiting for GitHub to have it at the
/// commit `pushed`, if given (see [`local::ask`]). Its answer is for [`App::take_github_answer`].
fn ask_github(
    app: &App,
    pr: Rc<OpenThreads>,
    opening: Option<local::Checked>,
    pushed: Option<String>,
) -> Option<AskingGitHub> {
    let local = pr.backend.as_local()?;
    let (github, head) = (Arc::clone(&app.state.github), local.head().to_owned());
    let (send, answer) = mpsc::channel();
    std::thread::spawn(move || {
        // Nothing is waiting for the answer once GitHub has been asked again, or gitu has quit.
        let _ = send.send(local::ask(github.as_ref(), &head, pushed.as_deref()));
    });
    Some(AskingGitHub {
        pr,
        opening,
        answer,
    })
}

/// Take GitHub's `answer` for the PR `asked` was for: copy it into the local PR, and draw the
/// PR's screen again, rendering its diff again only if the commits it is of have changed. A PR
/// being opened says how its branch stands against GitHub, if that isn't what it said.
pub(crate) fn apply_answer(
    app: &mut App,
    asked: AskingGitHub,
    answer: Res<local::Answer>,
) -> Res<()> {
    let AskingGitHub { pr, opening, .. } = asked;
    let pr_state = pr.pr().ok_or_else(|| {
        Error::LocalPr("Couldn't take GitHub's answer: screen is not a PR".to_owned())
    })?;
    pr_state.asking.set(false);
    let local = pr.backend.as_local().ok_or_else(|| {
        Error::LocalPr("Couldn't take GitHub's answer: the PR is not a local PR".to_owned())
    })?;
    let (applied, checked) = match answer {
        Err(e) if opening.is_some() => (
            false,
            Err(Error::Gh(format!(
                "Couldn't check this branch against GitHub ({e}): it may need updating before you sync"
            ))),
        ),
        Err(e) => (false, Err(e)),
        Ok(local::Answer { pr, branch }) => match local.apply(pr) {
            Err(e) => (false, Err(e)),
            Ok(()) => (
                true,
                match opening {
                    Some(said) => local
                        .compare_with_answer(branch)
                        .map_err(local::opening)
                        .map(|checked| Some((said, checked))),
                    None => Ok(None),
                },
            ),
        },
    };
    rebuild_status(app)?;
    if applied {
        let version = pr_state.version.get();
        *pr_state.viewed.borrow_mut() = pr_state.backend.viewed()?;
        pr.repin()?;
        match pr_state.version.get() == version {
            true => app.redecorate_pr(&pr),
            false => {
                for screen in &mut app.state.screens {
                    if screen
                        .threads
                        .as_ref()
                        .is_some_and(|on| Rc::ptr_eq(on, &pr))
                    {
                        screen.refresh()?;
                    }
                }
                app.stage_redraw();
            }
        }
    } else {
        app.redecorate_pr(&pr);
    }
    if let Some((said, checked)) = checked? {
        if let Some(warning) = checked
            .warning
            .filter(|warning| said.warning.as_ref() != Some(warning))
        {
            app.display_error(warning);
        }
        if let Some(note) = checked.note.filter(|note| said.note.as_ref() != Some(note)) {
            app.display_info(note);
        }
    }
    // GitHub may have said only now that the PR is merged or closed.
    tell_finished_pr(app, &pr);
    Ok(())
}

/// The options to draw the review's comments with, as delta's config sets them with `features`
/// in force, and whether delta draws side by side. delta settles all its options to answer, so
/// it is asked once for each set of features in force, and again after the review is read
/// again, rather than each time the rows are built.
pub(crate) fn comment_options(
    pr: &OpenThreads,
    config: &crate::config::Config,
    dir: &std::path::Path,
    features: &[String],
) -> Rc<screen::threads::CommentOptions> {
    let overlay = crate::diff_renderer::feature_overlay(features);
    if let Some((asked_with, options)) = &*pr.options.borrow()
        && *asked_with == overlay
    {
        return Rc::clone(options);
    }
    let values = config.general.diff_renderer.options.get(
        dir,
        overlay.as_deref(),
        &screen::threads::OPTION_NAMES,
    );
    let options = Rc::new(screen::threads::CommentOptions::of(
        &values,
        config.general.diff_renderer.color_mode,
    ));
    *pr.options.borrow_mut() = Some((overlay, Rc::clone(&options)));
    options
}

/// Tick or untick the Viewed checkbox of the file under the cursor, and, as GitHub does, fold the
/// file when ticking it.
pub(crate) struct ToggleViewed;
impl OpTrait for ToggleViewed {
    fn get_action(&self, target: &ItemData) -> Option<Action> {
        let (diff, file_i) = file_of(target)?;
        let path = pr::file_path(diff, file_i);
        Some(Rc::new(move |app, _term| {
            app.take_github_answer(true)?;
            let Some(threads) = app.screen().threads.clone() else {
                app.display_error(NO_REVIEW);
                return Ok(());
            };
            let Some(pr) = threads.pr() else {
                app.display_error(NO_REVIEW);
                return Ok(());
            };
            let viewed = pr.viewed.borrow().get(&path) != Some(&ViewedState::Viewed);
            pr.backend.set_viewed(&path, viewed)?;
            let state = if viewed {
                ViewedState::Viewed
            } else {
                ViewedState::Unviewed
            };
            pr.viewed.borrow_mut().insert(path.clone(), state);
            if viewed {
                app.screen_mut().fold_file()?;
            }
            Ok(())
        }))
    }

    fn is_target_op(&self) -> bool {
        true
    }

    fn display(&self, _state: &State) -> String {
        "Toggle viewed".into()
    }
}

/// Move a local comment to local-only, which sync never posts, or back to the draft review.
pub(crate) struct ToggleLocalOnly;
impl OpTrait for ToggleLocalOnly {
    fn get_action(&self, target: &ItemData) -> Option<Action> {
        let (thread_id, comment_id) = comment_of(target)?;
        Some(Rc::new(move |app, _term| {
            let Some(threads) = app.screen().threads.clone() else {
                app.display_error(NO_REVIEW);
                return Ok(());
            };
            if threads.backend.as_workspace().is_some() {
                app.display_error(
                    "A comment on a file is local-only: there is no PR to post it to",
                );
                return Ok(());
            }
            let Some(local) = threads.backend.as_local() else {
                app.display_error("Only a local PR's comments can be local-only");
                return Ok(());
            };
            let Some(comment) = threads.comment(&thread_id, &comment_id) else {
                app.display_error("The comment has been deleted");
                return Ok(());
            };
            if !comment.draft && !comment.local_only {
                app.display_error("Only a local comment can be moved: this one is on GitHub");
                return Ok(());
            }
            let to_local = !comment.local_only;
            local.move_comment(&comment_id, to_local)?;
            threads.reread_threads()?;
            app.screen_mut().redecorate();
            app.display_info(if to_local {
                "Moved the comment to local-only: sync won't post it"
            } else {
                "Moved the comment to your draft review: sync will post it"
            });
            Ok(())
        }))
    }

    fn is_target_op(&self) -> bool {
        true
    }

    fn display(&self, _state: &State) -> String {
        "Toggle local-only".into()
    }
}

/// Built-in canned agent prompts offered by `@@` (and bindable via `feature-key`). Any
/// user-defined `agent-prompt` with the same name overrides the built-in.
const BUILTIN_PROMPTS: [(&str, &str); 3] = [
    (
        "walkthrough",
        "Write a guided walkthrough of {range} using `delta tui review walkthrough set`. Start with a gentle overview of why the change exists, order steps by narrative flow, keep each step's explanation short and lucid (1-2 plain sentences — explain the idea, don't list every symbol visible in the diff), orient the reader in the call graph, and cover every +/- line exactly once.",
    ),
    (
        "walkthrough-since-reviewed",
        "Write a short, lucid follow-up walkthrough chapter covering changes since my last review checkpoint ({range}) using `delta tui review walkthrough set --since-reviewed`.",
    ),
    (
        "review",
        "Review {range} and leave review comments on the diff using `delta tui threads comment`.",
    ),
];

/// All available agent prompts (built-ins overridden by user-configured `agent-prompt` entries).
fn all_agent_prompts(config: &crate::config::Config) -> std::collections::BTreeMap<String, String> {
    let mut prompts: std::collections::BTreeMap<String, String> = BUILTIN_PROMPTS
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect();
    for (k, v) in &config.general.agent_prompts {
        prompts.insert(k.clone(), v.clone());
    }
    prompts
}

/// Whether `name` is a built-in or user-configured agent prompt (when experimental features are
/// enabled).
pub(crate) fn is_agent_prompt(config: &crate::config::Config, name: &str) -> bool {
    config.general.experimental
        && (config.general.agent_prompts.contains_key(name)
            || BUILTIN_PROMPTS.iter().any(|(k, _)| *k == name))
}

/// Resolve an agent prompt value: if it starts with `@`, read the prompt text from that file path
/// (expanding leading `~/` and resolving relative paths against `workdir`).
fn resolve_prompt_template(template: &str, workdir: &std::path::Path) -> Res<String> {
    let trimmed = template.trim();
    let Some(raw_path) = trimmed.strip_prefix('@') else {
        return Ok(template.to_owned());
    };
    let raw_path = raw_path.trim();
    let path = if let Some(rest) = raw_path.strip_prefix("~/") {
        let home = std::env::var_os("HOME").ok_or_else(|| {
            Error::LocalPr(format!(
                "Couldn't read agent prompt file {raw_path}: HOME is not set"
            ))
        })?;
        std::path::PathBuf::from(home).join(rest)
    } else if raw_path == "~" {
        let home = std::env::var_os("HOME").ok_or_else(|| {
            Error::LocalPr("Couldn't read agent prompt file ~: HOME is not set".into())
        })?;
        std::path::PathBuf::from(home)
    } else {
        let p = std::path::PathBuf::from(raw_path);
        if p.is_relative() { workdir.join(p) } else { p }
    };
    std::fs::read_to_string(&path).map_err(|e| {
        Error::LocalPr(format!(
            "Couldn't read agent prompt file {}: {e}",
            path.display()
        ))
    })
}

/// Send `body` to an agent for `threads` (whether workspace files or a local PR).
fn send_message_for(
    threads: &OpenThreads,
    body: &str,
    thread: Option<&str>,
    command: Option<&str>,
) -> Res<()> {
    if let Some(ws) = threads.backend.as_workspace() {
        return ws.send_message(body, thread, command);
    }
    if let (Some(local), Some(version)) = (
        threads.backend.as_local(),
        threads.pr().and_then(|p| p.version.get()),
    ) {
        return local.send_message(body, thread, &version, command);
    }
    Err(Error::LocalPr(
        "Couldn't send: this view doesn't support messaging an agent".to_owned(),
    ))
}

/// Expand `{range}`, `{from}`, `{to}`, `{head}`, `{base}`, `{file}`, and `{input}` in `template`.
fn expand_prompt_placeholders(
    app: &mut App,
    term: &mut Term,
    name: &str,
    template: &str,
    threads: &OpenThreads,
    file_under_cursor: Option<&str>,
) -> Res<Option<String>> {
    let mut out = if let (Some(local), Some(pr_state)) = (threads.backend.as_local(), threads.pr())
        && let Some(version) = pr_state.version.get()
    {
        let (range, from_oid) = if pr_state.view.get() == pr::PrView::SinceReviewed
            && let (Some(r), Some(last)) = (
                pr_state.since_reviewed_range(),
                *pr_state.last_reviewed.borrow(),
            ) {
            (r, last)
        } else {
            (version.range(), version.merge_base)
        };
        template
            .replace("{range}", &range)
            .replace("{from}", &from_oid.to_string())
            .replace("{to}", &version.head.to_string())
            .replace("{head}", local.head())
            .replace("{base}", local.base())
    } else {
        template.to_owned()
    };
    if out.contains("{file}") {
        let Some(path) = file_under_cursor else {
            app.display_error(format!(
                "Prompt {name} needs a file under the cursor for {{file}}"
            ));
            return Ok(None);
        };
        out = out.replace("{file}", path);
    }
    if out.contains("{input}") {
        let input = match app.prompt(
            term,
            &PromptParams {
                prompt: name.to_owned().into(),
                ..Default::default()
            },
        ) {
            Ok(v) => v,
            Err(Error::PromptAborted) => return Ok(None),
            Err(e) => return Err(e),
        };
        out = out.replace("{input}", &input);
    }
    Ok(Some(out))
}

/// Send the named canned prompt `name` to an agent for the threads on screen (about the thread
/// under the cursor, or else the whole PR / workspace).
pub(crate) fn send_named_prompt(app: &mut App, term: &mut Term, name: &str) -> Res<()> {
    let Some(threads) = app.screen().threads.clone() else {
        app.display_error(NO_REVIEW);
        return Ok(());
    };
    if threads.backend.as_workspace().is_none() && threads.backend.as_local().is_none() {
        app.display_error("Only a local PR or file view can message an agent");
        return Ok(());
    }
    if let Some(pr_state) = threads.pr()
        && pr_state.version.get().is_none()
    {
        app.display_error(
            "Couldn't send: the diff is not the PR's, as its command was changed with :",
        );
        return Ok(());
    }
    let prompts = all_agent_prompts(&app.state.config);
    let Some(raw) = prompts.get(name) else {
        app.display_error(format!("No agent prompt named {name}"));
        return Ok(());
    };
    let workdir = app.state.config_dir();
    let template = match resolve_prompt_template(raw, &workdir) {
        Ok(t) => t,
        Err(e) => {
            app.display_error(e.to_string());
            return Ok(());
        }
    };
    let selected = app.screen().get_selected_item().data.clone();
    let thread = comment_of(&selected).map(|(thread_id, _)| thread_id);
    let file_path = file_of(&selected).map(|(diff, file_i)| pr::file_path(diff, file_i));
    let Some(body) =
        expand_prompt_placeholders(app, term, name, &template, &threads, file_path.as_deref())?
    else {
        return Ok(());
    };
    send_message_for(
        &threads,
        &body,
        thread.as_deref(),
        app.state.config.general.send_message_command.as_deref(),
    )?;
    app.display_info("Message sent");
    Ok(())
}

/// Open the fuzzy picker listing built-in and user-configured agent prompts by name only, and
/// send the chosen prompt.
fn pick_and_send_prompt(app: &mut App, term: &mut Term) -> Res<()> {
    let prompts = all_agent_prompts(&app.state.config);
    let items: Vec<PickerItem> = prompts
        .keys()
        .map(|name| PickerItem::new(name.clone(), PickerData::Item(name.clone())))
        .collect();
    let chosen = match app.pick(term, PickerState::new("Agent prompt", items, false))? {
        Some(PickerData::Item(name)) => name,
        Some(PickerData::CustomInput(_)) => unreachable!("the picker takes no custom input"),
        None => return Ok(()),
    };
    send_named_prompt(app, term, &chosen)
}

/// Unique sorted names of agents currently listening for this repository/target.
fn listening_agent_names(app: &App, threads: &OpenThreads) -> Vec<String> {
    let Some(repo) = app.state.repo.as_ref() else {
        return vec![];
    };
    let Some(head) = threads
        .backend
        .as_local()
        .map(|local| local.head().to_owned())
        .or_else(|| pr::local::current_branch(repo).ok())
    else {
        return vec![];
    };
    let base = if threads.backend.as_workspace().is_some() {
        Some(head.as_str())
    } else {
        threads.backend.as_local().map(|local| local.base())
    };
    let mut names: Vec<String> = pr::local::active_listeners(repo.commondir(), &head, base)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|l| l.agent)
        .collect();
    names.sort();
    names.dedup();
    names
}

/// If the cursor in `value` (at char index `cursor`) is at the end of an `@<prefix>` token
/// (where `@` is at the start of `value` or preceded by whitespace), return `(at_byte, cursor_byte,
/// prefix)`.
fn mention_prefix_at_cursor(value: &str, cursor: usize) -> Option<(usize, usize, &str)> {
    let cursor_byte = value
        .char_indices()
        .nth(cursor)
        .map_or(value.len(), |(b, _)| b);
    let before = &value[..cursor_byte];
    let at_byte = before.rfind('@')?;
    if at_byte > 0 && !before.as_bytes()[at_byte - 1].is_ascii_whitespace() {
        return None;
    }
    let prefix = &before[at_byte + 1..];
    if !prefix
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return None;
    }
    Some((at_byte, cursor_byte, prefix))
}

/// Update `app.state.prompt.data.completions` for any `@<prefix>` at the cursor.
fn update_mention_completions(app: &mut App, agents: &[String]) {
    let matches = mention_prefix_at_cursor(
        &app.state.prompt.state.value,
        app.state.prompt.state.position(),
    )
    .map(|(_, _, prefix)| {
        let lower = prefix.to_ascii_lowercase();
        agents
            .iter()
            .filter(|name| name.to_ascii_lowercase().starts_with(&lower))
            .map(|name| format!("@{name}"))
            .collect::<Vec<_>>()
    })
    .unwrap_or_default();
    if let Some(data) = app.state.prompt.data.as_mut() {
        data.completions = matches;
        data.completion_index = 0;
    }
}

/// Confirmation text after sending an agent message, naming recipients when directed.
fn sent_confirmation(body: &str) -> String {
    let mentions = crate::threads::store::parse_mentions(body);
    if mentions.is_empty() {
        "Message sent".to_owned()
    } else {
        let recipients = mentions
            .iter()
            .map(|m| format!("@{m}"))
            .collect::<Vec<_>>()
            .join(", ");
        format!("Message sent to {recipients}")
    }
}

/// Active Tab-cycling state for `@agent` completion in the message prompt.
struct CompletionCycle {
    start: usize,
    end: usize,
    matches: Vec<String>,
    index: usize,
}

/// Send an agent a message about the thread under the cursor, or else the whole PR/workspace:
/// with `send-message-command`, or else by leaving it for `delta tui threads listen`. Typing `/`
/// on an empty prompt (`@/`) opens the canned prompt picker; typing `@<prefix>` completes active
/// listening agent names on `Tab`.
pub(crate) struct MessageAgent;
impl OpTrait for MessageAgent {
    fn get_action(&self, target: &ItemData) -> Option<Action> {
        let thread = comment_of(target).map(|(thread_id, _)| thread_id);
        let on_walkthrough_header = matches!(
            target,
            ItemData::Header(crate::item_data::SectionHeader::Walkthrough(_))
        );
        // On the rows `i` comments from: a comment, the PR's summary, walkthrough headers, or a diff.
        if thread.is_none()
            && !matches!(target, ItemData::PrSummary)
            && !on_walkthrough_header
            && file_of(target).is_none()
        {
            return None;
        }
        Some(Rc::new(move |app, term| {
            let Some(threads) = app.screen().threads.clone() else {
                app.display_error(NO_REVIEW);
                return Ok(());
            };
            if threads.backend.as_workspace().is_none() && threads.backend.as_local().is_none() {
                app.display_error("Only a local PR or file view can message an agent");
                return Ok(());
            }
            if let Some(pr_state) = threads.pr()
                && pr_state.version.get().is_none()
            {
                app.display_error(
                    "Couldn't send: the diff is not the PR's, as its command was changed with :",
                );
                return Ok(());
            }
            let default = match thread {
                Some(_) => "Please respond to this thread",
                None => "Please respond to the comments",
            };
            let agents = Rc::new(listening_agent_names(app, &threads));
            let agents_for_key = Rc::clone(&agents);
            let agents_for_edit = Rc::clone(&agents);
            let cycle: Rc<std::cell::RefCell<Option<CompletionCycle>>> =
                Rc::new(std::cell::RefCell::new(None));
            let cycle_for_key = Rc::clone(&cycle);
            let cycle_for_edit = Rc::clone(&cycle);
            let just_completed = Rc::new(std::cell::Cell::new(false));
            let just_completed_for_key = Rc::clone(&just_completed);
            let just_completed_for_edit = Rc::clone(&just_completed);
            let open_picker = Rc::new(std::cell::Cell::new(false));
            let picker_flag = Rc::clone(&open_picker);
            let body = match app.prompt(
                term,
                &PromptParams {
                    prompt: "Send message".into(),
                    create_default_value: Box::new(move |_| Some(default.to_owned())),
                    history: Some(HistoryKind::AgentMessage),
                    on_key: Some(Box::new(move |app, key| {
                        if app.state.prompt.state.value.is_empty()
                            && key.code == crossterm::event::KeyCode::Char('/')
                            && matches!(
                                key.modifiers,
                                crossterm::event::KeyModifiers::NONE
                                    | crossterm::event::KeyModifiers::SHIFT
                            )
                        {
                            picker_flag.set(true);
                            app.state.prompt.state.status = crate::text_input::Status::Aborted;
                            return KeyUse::Taken;
                        }
                        if matches!(
                            key.code,
                            crossterm::event::KeyCode::Tab | crossterm::event::KeyCode::BackTab
                        ) && !agents_for_key.is_empty()
                        {
                            let backward = key.code == crossterm::event::KeyCode::BackTab;
                            let cur_pos = app.state.prompt.state.position();
                            let cur_byte = app
                                .state
                                .prompt
                                .state
                                .value
                                .char_indices()
                                .nth(cur_pos)
                                .map_or(app.state.prompt.state.value.len(), |(b, _)| b);
                            let mut cycle_ref = cycle_for_key.borrow_mut();
                            if let Some(ref mut state) = *cycle_ref
                                && cur_byte == state.end
                                && !state.matches.is_empty()
                            {
                                state.index = if backward {
                                    (state.index + state.matches.len() - 1) % state.matches.len()
                                } else {
                                    (state.index + 1) % state.matches.len()
                                };
                                let replacement = format!("{} ", state.matches[state.index]);
                                app.state
                                    .prompt
                                    .state
                                    .value
                                    .replace_range(state.start..state.end, &replacement);
                                state.end = state.start + replacement.len();
                                let new_char_pos =
                                    app.state.prompt.state.value[..state.end].chars().count();
                                app.state.prompt.state.move_to(new_char_pos);
                                if let Some(data) = app.state.prompt.data.as_mut() {
                                    data.completion_index = state.index;
                                }
                                just_completed_for_key.set(true);
                                return KeyUse::Taken;
                            }
                            if let Some((at_byte, cursor_byte, prefix)) =
                                mention_prefix_at_cursor(&app.state.prompt.state.value, cur_pos)
                            {
                                let lower = prefix.to_ascii_lowercase();
                                let matches: Vec<String> = agents_for_key
                                    .iter()
                                    .filter(|name| name.to_ascii_lowercase().starts_with(&lower))
                                    .map(|name| format!("@{name}"))
                                    .collect();
                                if !matches.is_empty() {
                                    let index = if backward { matches.len() - 1 } else { 0 };
                                    let replacement = format!("{} ", matches[index]);
                                    app.state
                                        .prompt
                                        .state
                                        .value
                                        .replace_range(at_byte..cursor_byte, &replacement);
                                    let new_end = at_byte + replacement.len();
                                    let new_char_pos =
                                        app.state.prompt.state.value[..new_end].chars().count();
                                    app.state.prompt.state.move_to(new_char_pos);
                                    if matches.len() > 1 {
                                        if let Some(data) = app.state.prompt.data.as_mut() {
                                            data.completions = matches.clone();
                                            data.completion_index = index;
                                        }
                                        *cycle_ref = Some(CompletionCycle {
                                            start: at_byte,
                                            end: new_end,
                                            matches,
                                            index,
                                        });
                                    } else {
                                        if let Some(data) = app.state.prompt.data.as_mut() {
                                            data.completions.clear();
                                            data.completion_index = 0;
                                        }
                                        *cycle_ref = None;
                                    }
                                    just_completed_for_key.set(true);
                                    return KeyUse::Taken;
                                }
                            }
                        }
                        *cycle_for_key.borrow_mut() = None;
                        KeyUse::Typed
                    })),
                    on_edit: Some(Box::new(move |app, _| {
                        if just_completed_for_edit.replace(false) {
                            return;
                        }
                        *cycle_for_edit.borrow_mut() = None;
                        update_mention_completions(app, &agents_for_edit);
                    })),
                    ..Default::default()
                },
            ) {
                Ok(body) => body,
                Err(Error::PromptAborted) if open_picker.get() => {
                    return pick_and_send_prompt(app, term);
                }
                Err(Error::PromptAborted) => return Ok(()),
                Err(e) => return Err(e),
            };
            send_message_for(
                &threads,
                &body,
                thread.as_deref(),
                app.state.config.general.send_message_command.as_deref(),
            )?;
            app.display_info(sent_confirmation(&body));
            Ok(())
        }))
    }

    fn is_target_op(&self) -> bool {
        true
    }

    fn display(&self, _state: &State) -> String {
        "Send message".into()
    }
}

pub(crate) struct ShowOnGithub;
impl OpTrait for ShowOnGithub {
    fn get_action(&self, target: &ItemData) -> Option<Action> {
        if let ItemData::PrSummary = target {
            return Some(Rc::new(|app, _term| {
                let Some(threads) = app.screen().threads.clone() else {
                    app.display_error(NO_REVIEW);
                    return Ok(());
                };
                let Some(pr) = threads.pr() else {
                    app.display_error(NO_REVIEW);
                    return Ok(());
                };
                match pr.backend.url() {
                    Some(url) => app.state.github.open(&url),
                    None => {
                        app.display_error(PR_NOT_ON_GITHUB);
                        Ok(())
                    }
                }
            }));
        }
        if let ItemData::ReviewThread { url, .. } | ItemData::ReviewComment { url, .. } = target {
            let url = url.clone();
            return Some(Rc::new(move |app, _term| match &url {
                Some(url) => app.state.github.open(url),
                None => {
                    app.display_error(NOT_ON_GITHUB);
                    Ok(())
                }
            }));
        }
        let (diff, file_i) = file_of(target)?;
        let path = pr::file_path(diff, file_i);
        let line = line_of(target);
        Some(Rc::new(move |app, _term| {
            let Some(threads) = app.screen().threads.clone() else {
                app.display_error(NO_REVIEW);
                return Ok(());
            };
            let Some(pr) = threads.pr() else {
                app.display_error(NO_REVIEW);
                return Ok(());
            };
            match pr.backend.file_url(&path, line) {
                Some(url) => app.state.github.open(&url),
                None => {
                    app.display_error(NOT_ON_GITHUB);
                    Ok(())
                }
            }
        }))
    }

    fn is_target_op(&self) -> bool {
        true
    }

    fn display(&self, _state: &State) -> String {
        "Open in GitHub".into()
    }
}

/// The diff and file a file, hunk or line is in.
fn file_of(target: &ItemData) -> Option<(&Rc<Diff>, usize)> {
    match target {
        ItemData::Delta { diff, file_i, .. }
        | ItemData::Hunk { diff, file_i, .. }
        | ItemData::HunkLine { diff, file_i, .. } => Some((diff, *file_i)),
        _ => None,
    }
}

/// The line of a hunk or line to open on GitHub: a hunk's first change, or the
/// line itself.
fn line_of(target: &ItemData) -> Option<(Side, u32)> {
    let (diff, file_i, hunk_i, line_i) = match target {
        ItemData::Hunk {
            diff,
            file_i,
            hunk_i,
        } => {
            let line_i = diff
                .hunk_content(*file_i, *hunk_i)
                .lines()
                .position(|line| line.starts_with('+') || line.starts_with('-'))?;
            (diff, *file_i, *hunk_i, line_i)
        }
        ItemData::HunkLine {
            diff,
            file_i,
            hunk_i,
            line_i,
            line_indices,
            ..
        } => {
            // A side-by-side row of a removed line and an added line is the added line's.
            let content = diff.hunk_content(*file_i, *hunk_i);
            let added = line_indices.iter().copied().find(|&i| {
                content
                    .lines()
                    .nth(i)
                    .is_some_and(|line| line.starts_with('+'))
            });
            (diff, *file_i, *hunk_i, added.unwrap_or(*line_i))
        }
        _ => return None,
    };
    let removed = diff
        .hunk_content(file_i, hunk_i)
        .lines()
        .nth(line_i)
        .is_some_and(|line| line.starts_with('-'));
    Some(if removed {
        (
            Side::Old,
            diff.hunk_line_old_file_num(file_i, hunk_i, line_i),
        )
    } else {
        (
            Side::New,
            diff.hunk_line_new_file_num(file_i, hunk_i, line_i),
        )
    })
}

/// Write a comment in a box in the diff: on a thread, a reply in it, whoever wrote its comments;
/// on a diff line, a new comment on it. On the box, or anywhere while it holds text, go back to it,
/// rather than lose what was written. `e` edits a comment (see [`EditComment`]).
pub(crate) struct WriteComment;
impl OpTrait for WriteComment {
    fn get_action(&self, target: &ItemData) -> Option<Action> {
        let new_target = match target {
            ItemData::ReviewThread { thread_id, .. }
            | ItemData::ReviewComment { thread_id, .. } => Some(EditorTarget::Reply {
                thread_id: thread_id.clone(),
            }),
            ItemData::CommentEditor { .. } => None,
            // The PR's summary has no line to comment on, but from it `i` goes back to a box
            // being written, as from a file's row.
            ItemData::PrSummary => Some(EditorTarget::Review),
            ItemData::Delta { diff, file_i, .. } => Some(EditorTarget::File {
                path: pr::file_path(diff, *file_i),
            }),
            _ => {
                let (diff, file_i) = file_of(target)?;
                line_of(target).map(|line| EditorTarget::Line {
                    path: pr::file_path(diff, file_i),
                    line,
                })
            }
        };
        Some(Rc::new(move |app, term| {
            let Some(pr) = app.screen().threads.clone() else {
                app.display_error(NO_REVIEW);
                return Ok(());
            };
            let Some(target) = new_target.clone() else {
                app.display_error(
                    "Nothing to comment on here: i comments on a diff line, or replies to a thread",
                );
                return Ok(());
            };
            confirm_finished_pr(app, term, &pr)?;
            *pr.editor.borrow_mut() = Some(CommentEditor {
                target,
                text: TextArea::default(),
                original: String::new(),
                width: 0,
            });
            show_editor(app);
            Ok(())
        }))
    }

    fn is_target_op(&self) -> bool {
        true
    }

    fn display(&self, _state: &State) -> String {
        "Write a comment".into()
    }
}

/// Edit, in a box in the diff, the comment under the cursor, if it is one the user can change:
/// theirs in a draft review, or their own on GitHub.
pub(crate) struct EditComment;
impl OpTrait for EditComment {
    fn get_action(&self, target: &ItemData) -> Option<Action> {
        let (thread_id, comment_id) = comment_of(target)?;
        Some(Rc::new(move |app, term| {
            let Some(pr) = app.screen().threads.clone() else {
                app.display_error(NO_REVIEW);
                return Ok(());
            };
            let Some(comment) = pr.comment(&thread_id, &comment_id) else {
                app.display_error("The comment has been deleted");
                return Ok(());
            };
            if !comment.editable {
                app.display_error("Only your own comments can be edited");
                return Ok(());
            }
            confirm_finished_pr(app, term, &pr)?;
            let mut text = TextArea::default();
            text.insert_str(&comment.body);
            *pr.editor.borrow_mut() = Some(CommentEditor {
                target: EditorTarget::Edit {
                    thread_id: thread_id.clone(),
                    comment_id: comment_id.clone(),
                },
                text,
                original: comment.body.clone(),
                width: 0,
            });
            show_editor(app);
            Ok(())
        }))
    }

    fn is_target_op(&self) -> bool {
        true
    }

    fn display(&self, _state: &State) -> String {
        "Edit your comment".into()
    }
}

/// Unless the user has said so already while delta runs, ask before they start writing on a PR
/// that is merged or closed, as comments there are seldom read. The PR's state is as GitHub last
/// said, which opening the PR asks; with none known, nothing is asked.
fn confirm_finished_pr(app: &mut App, term: &mut Term, pr: &OpenThreads) -> Res<()> {
    let Some((number, state)) = finished(pr) else {
        return Ok(());
    };
    if app.state.commenting_on_finished_prs.contains(&number) {
        return Ok(());
    }
    app.confirm(
        term,
        format!("#{number} is {state}: comment on it anyway? [y/n]"),
    )?;
    app.state.commenting_on_finished_prs.insert(number);
    Ok(())
}

/// Say that the PR is merged or closed, if it is, as GitHub last said, unless a message has said
/// so already while delta runs.
fn tell_finished_pr(app: &mut App, pr: &OpenThreads) {
    if let Some((number, state)) = finished(pr)
        && app.state.told_finished_prs.insert(number)
    {
        app.display_info(format!("#{number} is {state}."));
    }
}

/// The PR's number on GitHub, and whether it is "merged" or "closed", if it is either, as GitHub
/// last said.
fn finished(pr: &OpenThreads) -> Option<(u64, &'static str)> {
    let github_pr = pr.pr()?.backend.github_pr()?;
    match github_pr.state {
        GitHubPrState::Open => None,
        GitHubPrState::Merged => Some((github_pr.number, "merged")),
        GitHubPrState::Closed => Some((github_pr.number, "closed")),
    }
}

/// What to ask before changing a comment others can see.
const PUBLIC_EDIT: &str = "This comment is public on GitHub: change it there? [y/n]";
const PUBLIC_DELETE: &str = "This comment is public on GitHub: delete it there? [y/n]";

/// Delete a comment, once the user confirms: one in a submitted review, which others can see, as
/// such.
pub(crate) fn delete_comment(thread_id: String, comment_id: String) -> Action {
    Rc::new(move |app, term| {
        app.take_github_answer(true)?;
        let Some(pr) = app.screen().threads.clone() else {
            app.display_error(NO_REVIEW);
            return Ok(());
        };
        if !pr
            .comment(&thread_id, &comment_id)
            .is_some_and(|c| c.deletable)
        {
            app.display_error(NOT_DRAFT);
            return Ok(());
        }
        let public = pr
            .comment(&thread_id, &comment_id)
            .is_some_and(|c| c.submitted);
        let consent = if public {
            app.confirm(term, PUBLIC_DELETE)?;
            Consent::Publish
        } else {
            app.confirm(term, "Really delete the comment? [y/n]")?;
            Consent::Private
        };
        let message = pr
            .backend
            .delete_comment(&thread_id, &comment_id, consent)?;
        pr.reread_threads()?;
        app.screen_mut().redecorate();
        app.display_info(message);
        Ok(())
    })
}

/// The thread and comment a comment's row is of.
pub(crate) fn comment_of(target: &ItemData) -> Option<(String, String)> {
    match target {
        ItemData::ReviewThread {
            thread_id,
            comment_id,
            ..
        }
        | ItemData::ReviewComment {
            thread_id,
            comment_id,
            ..
        } => Some((thread_id.clone(), comment_id.clone())),
        _ => None,
    }
}

/// Whether keys go to a comment box on the screen.
pub(crate) fn editor_has_focus(app: &App) -> bool {
    app.screen()
        .threads
        .as_ref()
        .is_some_and(|t| t.editor.borrow().is_some())
}

/// Placeholder ops for `comment_editor.*` bindings, handled directly by [`handle_editor_key`]
/// while the comment box has focus.
pub(crate) struct CommentSubmit;
impl OpTrait for CommentSubmit {
    fn get_action(&self, _target: &ItemData) -> Option<Action> {
        None
    }

    fn display(&self, _state: &State) -> String {
        "Save comment".into()
    }
}

pub(crate) struct CommentNewline;
impl OpTrait for CommentNewline {
    fn get_action(&self, _target: &ItemData) -> Option<Action> {
        None
    }

    fn display(&self, _state: &State) -> String {
        "Insert newline".into()
    }
}

pub(crate) struct CommentSubmitAndMessage;
impl OpTrait for CommentSubmitAndMessage {
    fn get_action(&self, _target: &ItemData) -> Option<Action> {
        None
    }

    fn display(&self, _state: &State) -> String {
        "Save comment and message agent".into()
    }
}

/// Edit the comment box that has focus as `key` says, or leave it: a box with nothing written in
/// it goes when left.
pub(crate) fn handle_editor_key(app: &mut App, term: &mut Term, key: KeyEvent) -> Res<()> {
    let Some(pr) = app.screen().threads.clone() else {
        return Ok(());
    };
    let bound_op = app
        .state
        .config
        .bindings
        .match_bindings(
            &crate::menu::Menu::CommentEditor,
            &[(key.modifiers, key.code)],
        )
        .map(|b| b.op.clone())
        .next();
    match bound_op {
        Some(crate::ops::Op::CommentSubmitAndMessage) => return post_comment(app, term, true),
        Some(crate::ops::Op::CommentSubmit) => return post_comment(app, term, false),
        Some(crate::ops::Op::CommentNewline) => {
            if let Some(editor) = pr.editor.borrow_mut().as_mut() {
                editor.text.insert_str("\n");
            }
            show_editor(app);
            return Ok(());
        }
        _ => {}
    }
    let (outcome, modified) = {
        let mut slot = pr.editor.borrow_mut();
        let Some(editor) = slot.as_mut() else {
            return Ok(());
        };
        let width = editor.width;
        let outcome = editor.text.handle_key(key, width);
        let modified = editor.text.value() != editor.original;
        (outcome, modified)
    };
    match outcome {
        Outcome::Edited | Outcome::Moved => show_editor(app),
        Outcome::Leave => {
            if modified {
                match app.confirm(term, "Discard unsaved comment? [y/n]") {
                    Ok(()) => {}
                    Err(Error::PromptAborted) => return Ok(()),
                    Err(e) => return Err(e),
                }
            }
            *pr.editor.borrow_mut() = None;
            app.screen_mut().redecorate();
        }
        Outcome::Submit => post_comment(app, term, false)?,
        Outcome::Ignored => {}
    }
    Ok(())
}

/// Post the comment being written, as a reply to its thread or on its line, and read the threads
/// again to show it, with the box gone. When `and_message` is true, also send the default agent
/// message for the thread. What was written is kept if it is not posted.
fn post_comment(app: &mut App, term: &mut Term, and_message: bool) -> Res<()> {
    app.take_github_answer(true)?;
    let Some(pr) = app.screen().threads.clone() else {
        return Ok(());
    };
    let Some((target, body)) = pr
        .editor
        .borrow()
        .as_ref()
        .map(|editor| (editor.target.clone(), editor.text.value().to_owned()))
    else {
        return Ok(());
    };
    if body.trim().is_empty() {
        app.display_error("Nothing to post");
        return Ok(());
    }
    let message = match &target {
        EditorTarget::Reply { thread_id } => pr.backend.reply(thread_id, &body)?.to_owned(),
        EditorTarget::Line { path, line } => pr.backend.comment(path, *line, &body)?,
        EditorTarget::File { path } => pr.backend.comment_file(path, &body)?,
        EditorTarget::Review => pr.backend.comment_review(&body)?,
        EditorTarget::Edit {
            thread_id,
            comment_id,
        } => {
            // A comment in a submitted review is public: changing it is asked first.
            let consent = if pr
                .comment(thread_id, comment_id)
                .is_some_and(|c| c.submitted)
            {
                app.confirm(term, PUBLIC_EDIT)?;
                Consent::Publish
            } else {
                Consent::Private
            };
            pr.backend
                .edit_comment(thread_id, comment_id, &body, consent)?
                .to_owned()
        }
    };
    *pr.editor.borrow_mut() = None;
    pr.reread_threads()?;
    if and_message {
        let thread_id = match &target {
            EditorTarget::Reply { thread_id } | EditorTarget::Edit { thread_id, .. } => {
                Some(thread_id.clone())
            }
            EditorTarget::Line { path, line } => pr
                .threads
                .borrow()
                .iter()
                .rev()
                .find(|t| {
                    t.path == *path
                        && t.line == Some(*line)
                        && t.comments.last().is_some_and(|c| c.body == body)
                })
                .map(|t| t.id.clone()),
            EditorTarget::File { path } => pr
                .threads
                .borrow()
                .iter()
                .rev()
                .find(|t| {
                    t.path == *path
                        && t.subject == pr::Subject::File
                        && t.comments.last().is_some_and(|c| c.body == body)
                })
                .map(|t| t.id.clone()),
            EditorTarget::Review => pr
                .threads
                .borrow()
                .iter()
                .rev()
                .find(|t| {
                    t.subject == pr::Subject::Review
                        && t.comments.last().is_some_and(|c| c.body == body)
                })
                .map(|t| t.id.clone()),
        };
        if pr.backend.as_workspace().is_some()
            || (pr.backend.as_local().is_some() && pr.pr().and_then(|p| p.version.get()).is_some())
        {
            let mentions = crate::threads::store::parse_mentions(&body);
            let msg_body = if mentions.is_empty() {
                "Please respond to this thread".to_owned()
            } else {
                let prefix = mentions
                    .iter()
                    .map(|m| format!("@{m}"))
                    .collect::<Vec<_>>()
                    .join(" ");
                format!("{prefix} Please respond to this thread")
            };
            send_message_for(
                &pr,
                &msg_body,
                thread_id.as_deref(),
                app.state.config.general.send_message_command.as_deref(),
            )?;
            app.screen_mut().redecorate();
            app.display_info(format!("{message}; message sent"));
            return Ok(());
        }
    }
    app.screen_mut().redecorate();
    app.display_info(message);
    Ok(())
}

/// Insert a paste into the comment box that has focus.
pub(crate) fn paste_into_editor(app: &mut App, text: &str) {
    if let Some(pr) = app.screen().threads.clone()
        && let Some(editor) = pr.editor.borrow_mut().as_mut()
    {
        editor.text.insert_str(text);
    }
    show_editor(app);
}

/// Draw the comment box again, with the screen's cursor on the row its text cursor is in while
/// it has focus, so that it stays in view as it grows.
fn show_editor(app: &mut App) {
    let screen = app.screen_mut();
    screen.redecorate();
    let Some(pr) = screen.threads.clone() else {
        return;
    };
    let row = match pr.editor.borrow().as_ref() {
        Some(editor) => editor.text.cursor_at(editor.width).0,
        None => return,
    };
    screen.select_revealing_in_view(
        |data| matches!(data, ItemData::CommentEditor { row: r } if *r == row),
    );
}
