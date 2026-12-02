//! Pull requests: PR-specific state (Viewed checkboxes, draft vs. local-only visibility, GitHub
//! sync, branch standing, checkpoints, and walkthroughs) layered on top of [`crate::threads`].

/// Instructions for an AI agent on reviewing code with a person, which
/// `delta tui --agent-instructions` prints.
pub(crate) const AGENT_INSTRUCTIONS: &str = include_str!("agent_instructions.md");

pub(crate) mod diagram;
pub(crate) mod github;
#[cfg(test)]
pub(crate) mod lifecycle;
pub(crate) mod local;
pub(crate) mod post;
pub(crate) mod remote;
pub(crate) mod standing;
pub(crate) mod walkthrough;

pub(crate) use crate::threads::{
    Comment, CommentEditor, EditorTarget, FILE_PREFIX_WIDTH, OpenThreads, Place, Reaction, Reactor,
    Side, Subject, Thread, ThreadsBackend, Working, file_path, workspace,
};

use crate::Res;
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    rc::Rc,
};

/// What to tell the user when the PR's `which` commit (`base` or `head`), `oid` of the branch
/// `branch` on GitHub, isn't in the repository.
pub(crate) fn missing_commit(which: &str, oid: &str, branch: &str) -> String {
    format!(
        "The PR's {which} commit {} is not in the repository: fetch {branch} from the PR's \
         repository, and try again",
        &oid[..oid.len().min(7)]
    )
}

/// What to tell the user once a comment is added to their draft review.
pub(crate) const ADDED_TO_DRAFT: &str = "Comment added to your draft review";

/// PR-specific operations on top of [`ThreadsBackend`]: diff range, Viewed checkboxes, GitHub
/// link, summary, and URLs.
pub(crate) trait PrBackend: ThreadsBackend {
    /// What to give `git diff` for the PR's diff: from where its head branched from its base,
    /// `<base>...<head>`.
    fn diff_range(&self) -> Res<String>;
    /// The checkbox state of each file of the PR, by path.
    fn viewed(&self) -> Res<HashMap<String, ViewedState>>;
    /// Tick or untick the checkbox of the file at `path`.
    fn set_viewed(&self, path: &str, viewed: bool) -> Res<()>;
    /// The PR on GitHub, as GitHub last said it is, if it has one.
    fn github_pr(&self) -> Option<github::GitHubPr>;
    /// The user's pending review on GitHub, as last fetched, if they have one.
    fn pending_review(&self) -> Res<Option<PendingReview>> {
        Ok(None)
    }
    /// The PR in one line, as the top of its screen shows it, if the backend can say.
    fn summary(&self) -> Res<Option<local::PrSummary>> {
        Ok(None)
    }
    /// The page showing the file at `path` in the PR's diff, at `line` when given, or `None`
    /// when the backend has no pages.
    fn file_url(&self, path: &str, line: Option<(Side, u32)>) -> Option<String>;
    /// The PR's page, or `None` when the backend has no pages.
    fn url(&self) -> Option<String>;
}

/// The Viewed checkbox on each file of a PR. Each reviewer has their own.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum ViewedState {
    Viewed,
    Unviewed,
    /// Marked viewed, but the file has changed since.
    Dismissed,
}

/// The user's pending review on GitHub: only they can see its comments until they submit it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PendingReview {
    pub comments: usize,
}

/// Which view of a PR is shown on screen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum PrView {
    /// Standard full PR diff (`base...head`).
    #[default]
    Full,
    /// Inter-iteration diff since the explicit review checkpoint (`last_reviewed..head`).
    SinceReviewed,
    /// Guided walkthrough view (latest chapter open, past chapters folded above it).
    Walkthrough,
}

/// PR-specific state on a screen showing a PR (as opposed to workspace files).
pub(crate) struct PrState {
    pub backend: Rc<dyn PrBackend>,
    pub viewed: RefCell<HashMap<String, ViewedState>>,
    pub pending_review: RefCell<Option<PendingReview>>,
    /// How the branch stands against GitHub's PR, when it isn't where GitHub has it, and what to
    /// do about it, as the row above the diff says it.
    pub out_of_step: RefCell<Option<String>>,
    /// The ids of the threads on lines GitHub can't take a comment on.
    pub unpushable: RefCell<HashSet<String>>,
    /// The PR in one line (see [`PrBackend::summary`]).
    pub summary: RefCell<Option<local::PrSummary>>,
    /// Whether GitHub is being asked for the PR, whose answer is drawn when it arrives.
    pub asking: std::cell::Cell<bool>,
    /// For a local PR, the commits its diff on screen is of, as last read, which its threads are
    /// placed in; none once the diff's range is changed with `:`, as it is then not the PR's.
    pub version: std::cell::Cell<Option<local::Version>>,
    /// The git command the PR's screen shows its diff with, whose range [`OpenThreads::repin`]
    /// keeps at `version`.
    pub git: RefCell<Option<Rc<RefCell<crate::calling_process::GitCommand>>>>,
    /// Which view of the PR is currently active.
    pub view: std::cell::Cell<PrView>,
    /// The explicit review checkpoint commit OID, if set on a local PR.
    pub last_reviewed: RefCell<Option<git2::Oid>>,
    /// Guided walkthrough chapters attached to this PR, oldest first.
    pub walkthroughs: RefCell<Vec<walkthrough::Walkthrough>>,
}

/// The ids of `threads` on lines GitHub can't take a comment on, for a local PR.
fn unpushable(backend: &dyn PrBackend, threads: &[Thread]) -> Res<HashSet<String>> {
    match backend.as_local() {
        Some(local) => local.unpushable(threads),
        None => Ok(HashSet::new()),
    }
}

/// How the branch of `backend`'s PR stands against GitHub's PR, when it isn't where GitHub has it:
/// what is wrong, that links to GitHub may be on the wrong lines, and a command to fix it where
/// one can do no harm.
fn out_of_step(backend: &dyn PrBackend) -> Res<Option<String>> {
    let Some(out_of_step) = backend
        .as_local()
        .map(local::LocalBackend::out_of_step)
        .transpose()?
        .flatten()
    else {
        return Ok(None);
    };
    let mut row = format!(
        "{}, so links to GitHub may be on the wrong lines",
        out_of_step.problem()
    );
    if let Some(command) = out_of_step.command() {
        row += &format!(". To fix this: {command}");
    }
    Ok(Some(row))
}

impl PrState {
    pub(crate) fn new(
        backend: Rc<dyn PrBackend>,
        version: Option<local::Version>,
        threads: &[Thread],
    ) -> Res<Self> {
        let last_reviewed = backend
            .as_local()
            .map(local::LocalBackend::last_reviewed)
            .transpose()?
            .flatten();
        let walkthroughs = backend
            .as_local()
            .map(local::LocalBackend::walkthroughs)
            .transpose()?
            .unwrap_or_default();
        let has_fresh_walkthrough = version.is_some_and(|v| {
            walkthroughs
                .last()
                .is_some_and(|w| w.to_oid == v.head.to_string())
        });
        let has_unreviewed_since_checkpoint = last_reviewed
            .zip(version)
            .is_some_and(|(last, v)| last != v.head);
        let initial_view = if has_fresh_walkthrough {
            PrView::Walkthrough
        } else if has_unreviewed_since_checkpoint {
            PrView::SinceReviewed
        } else {
            PrView::Full
        };
        Ok(Self {
            unpushable: RefCell::new(unpushable(backend.as_ref(), threads)?),
            viewed: RefCell::new(backend.viewed()?),
            version: std::cell::Cell::new(version),
            git: RefCell::new(None),
            pending_review: RefCell::new(backend.pending_review()?),
            out_of_step: RefCell::new(out_of_step(backend.as_ref())?),
            summary: RefCell::new(backend.summary()?),
            asking: std::cell::Cell::new(false),
            view: std::cell::Cell::new(initial_view),
            last_reviewed: RefCell::new(last_reviewed),
            walkthroughs: RefCell::new(walkthroughs),
            backend,
        })
    }

    pub(crate) fn reread(&self, threads: &[Thread]) -> Res<()> {
        *self.unpushable.borrow_mut() = unpushable(self.backend.as_ref(), threads)?;
        *self.pending_review.borrow_mut() = self.backend.pending_review()?;
        *self.out_of_step.borrow_mut() = out_of_step(self.backend.as_ref())?;
        *self.summary.borrow_mut() = self.backend.summary()?;
        if let Some(local) = self.backend.as_local() {
            *self.last_reviewed.borrow_mut() = local.last_reviewed()?;
            *self.walkthroughs.borrow_mut() = local.walkthroughs()?;
        }
        Ok(())
    }

    /// The `last_reviewed..head` git diff range when a checkpoint is set and differs from HEAD.
    pub fn since_reviewed_range(&self) -> Option<String> {
        let last = (*self.last_reviewed.borrow())?;
        let head = self.version.get()?.head;
        (last != head).then(|| format!("{last}..{head}"))
    }

    /// What to give `git diff` for the PR's diff: a local PR's in the commits it was last read in.
    pub fn diff_range(&self) -> Res<String> {
        match self.version.get() {
            Some(version) => Ok(version.range()),
            None => self.backend.diff_range(),
        }
    }

    /// The checkbox drawn before the file at `path`: blank for a file the backend does not have
    /// in the PR, such as one changed by a commit not pushed.
    pub fn checkbox(&self, path: &str) -> &'static str {
        match self.viewed.borrow().get(path) {
            Some(ViewedState::Viewed) => "[x] ",
            Some(ViewedState::Unviewed) => "[ ] ",
            Some(ViewedState::Dismissed) => "[~] ",
            None => "    ",
        }
    }
}

/// `delta tui threads` and `delta tui pr`, which read and write threads and PRs without starting
/// the TUI.
pub(crate) mod cli {
    use super::{
        Side, ThreadsBackend,
        github::{GitHub, GitHubBackend},
        local::{ListenTarget, LocalBackend},
        workspace::WorkspaceThreads,
    };
    use crate::{
        Res,
        cli::{ReviewCommand, ReviewSide, ShowFormat, ThreadsCommand},
        error::Error,
    };
    use git2::Repository;
    use std::{
        io::{Read, Write},
        path::PathBuf,
        rc::Rc,
        sync::Arc,
    };

    enum CliTarget {
        Workspace(WorkspaceThreads),
        Pr(Box<LocalBackend>),
    }

    fn require_repo(repo: Option<Repository>) -> Res<Repository> {
        repo.ok_or_else(|| {
            Error::LocalPr(
                "Not in a git repository: pass --root <dir> to target a directory's threads"
                    .to_owned(),
            )
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn resolve_target(
        repo: Option<Repository>,
        github: Arc<dyn GitHub>,
        workspace: bool,
        root: &Option<PathBuf>,
        head: &Option<String>,
        base: &Option<String>,
        agent: &Option<String>,
        session: &Option<String>,
        default_workspace: bool,
    ) -> Res<CliTarget> {
        if let Some(dir) = root {
            let ws = WorkspaceThreads::new(dir.clone(), repo.as_ref())?
                .with_agent(agent.clone(), session.clone());
            return Ok(CliTarget::Workspace(ws));
        }
        if workspace {
            let repo = require_repo(repo)?;
            let ws = WorkspaceThreads::for_repo(&repo)?.with_agent(agent.clone(), session.clone());
            return Ok(CliTarget::Workspace(ws));
        }
        if head.is_some() || base.is_some() || !default_workspace {
            let repo = require_repo(repo)?;
            return Ok(CliTarget::Pr(Box::new(pr_by(
                repo, github, head, base, agent, session,
            )?)));
        }
        let repo = require_repo(repo)?;
        let ws = WorkspaceThreads::for_repo(&repo)?.with_agent(agent.clone(), session.clone());
        Ok(CliTarget::Workspace(ws))
    }

    /// Run `delta tui threads <command>`. Works outside a git repository when `--root <dir>` is
    /// given.
    pub(crate) fn run_threads(
        command: &ThreadsCommand,
        repo: Option<Repository>,
        github: Arc<dyn GitHub>,
        input: &mut impl Read,
        out: &mut impl Write,
    ) -> Res<()> {
        match command {
            ThreadsCommand::Comment {
                path,
                line,
                side,
                agent,
                agent_session,
                local,
                draft,
                workspace,
                root,
                head,
                base,
            } => {
                let body = read_body(input, "comment")?;
                if path.is_none() && line.is_some() {
                    return Err(Error::LocalPr(
                        "Couldn't comment: --line requires --path".to_owned(),
                    ));
                }
                match resolve_target(
                    repo,
                    github,
                    *workspace,
                    root,
                    head,
                    base,
                    agent,
                    agent_session,
                    false,
                )? {
                    CliTarget::Workspace(ws) => {
                        if *draft {
                            return Err(Error::LocalPr(
                                "A comment on a workspace file is always local-only: there is no PR to post it to"
                                    .to_owned(),
                            ));
                        }
                        if matches!(side, ReviewSide::Old) {
                            return Err(Error::LocalPr(
                                "Workspace files have no old side".to_owned(),
                            ));
                        }
                        match (path.as_deref(), line) {
                            (Some(path), Some(line)) => {
                                if !ws.has_line(path, *line)? {
                                    return Err(Error::LocalPr(format!(
                                        "Couldn't comment: {path}:{line} is not a line of {path}"
                                    )));
                                }
                                ws.add_comment(path, *line, &body)?;
                            }
                            (Some(path), None) => {
                                ws.add_file_comment(path, &body)?;
                            }
                            (None, _) => {
                                ws.add_review_comment(&body)?;
                            }
                        }
                        Ok(())
                    }
                    CliTarget::Pr(pr) => {
                        let pr = with_bucket(*pr, *local, *draft);
                        match (path.as_deref(), line) {
                            (Some(path), Some(line)) => {
                                let (side, old) = match side {
                                    ReviewSide::New => (Side::New, ""),
                                    ReviewSide::Old => (Side::Old, " (old side)"),
                                };
                                if !pr.in_diff(path, (side, *line))? {
                                    return Err(Error::LocalPr(format!(
                                        "Couldn't comment: {path}:{line}{old} is not in the review's diff"
                                    )));
                                }
                                pr.comment(path, (side, *line), &body)?;
                            }
                            (Some(path), None) => {
                                pr.comment_file(path, &body)?;
                            }
                            (None, _) => {
                                if *draft {
                                    return Err(Error::LocalPr(
                                        "Whole-review comments are local-only: GitHub has no threaded PR-level review comments"
                                            .to_owned(),
                                    ));
                                }
                                pr.comment_review(&body)?;
                            }
                        }
                        Ok(())
                    }
                }
            }
            ThreadsCommand::Reply {
                thread,
                agent,
                agent_session,
                local,
                draft,
                workspace,
                root,
                head,
                base,
            } => {
                let body = read_body(input, "reply")?;
                let id = match resolve_target(
                    repo,
                    github,
                    *workspace,
                    root,
                    head,
                    base,
                    agent,
                    agent_session,
                    false,
                )? {
                    CliTarget::Workspace(ws) => {
                        if *draft {
                            return Err(Error::LocalPr(
                                "A comment on a workspace file is always local-only: there is no PR to post it to"
                                    .to_owned(),
                            ));
                        }
                        ws.add_reply(thread, &body)?
                    }
                    CliTarget::Pr(pr) => {
                        let pr = with_bucket(*pr, *local, *draft);
                        pr.add_reply(thread, &body)?
                    }
                };
                writeln!(out, "{id}")
                    .map_err(|e| Error::LocalPr(format!("Couldn't print the reply's id: {e}")))
            }
            ThreadsCommand::Progress {
                thread,
                agent,
                agent_session,
                workspace,
                root,
                head,
                base,
            } => {
                let body = read_body(input, "progress")?;
                match resolve_target(
                    repo,
                    github,
                    *workspace,
                    root,
                    head,
                    base,
                    agent,
                    agent_session,
                    false,
                )? {
                    CliTarget::Workspace(ws) => ws.progress(thread, &body),
                    CliTarget::Pr(pr) => pr.progress(thread, &body),
                }
            }
            ThreadsCommand::Edit {
                comment,
                publish,
                workspace,
                root,
                head,
                base,
            } => {
                let body = read_body(input, "comment")?;
                match resolve_target(
                    repo, github, *workspace, root, head, base, &None, &None, false,
                )? {
                    CliTarget::Workspace(ws) => ws.edit(comment, &body),
                    CliTarget::Pr(pr) => pr.edit(comment, &body, consent(*publish)),
                }
            }
            ThreadsCommand::Delete {
                comment,
                publish,
                workspace,
                root,
                head,
                base,
            } => match resolve_target(
                repo, github, *workspace, root, head, base, &None, &None, false,
            )? {
                CliTarget::Workspace(ws) => ws.delete(comment),
                CliTarget::Pr(pr) => pr.delete(comment, consent(*publish)),
            },
            ThreadsCommand::Show {
                format: ShowFormat::Json,
                workspace,
                root,
                head,
                base,
            } => {
                let value = match resolve_target(
                    repo, github, *workspace, root, head, base, &None, &None, false,
                )? {
                    CliTarget::Workspace(ws) => ws.json()?,
                    CliTarget::Pr(pr) => pr.json()?,
                };
                let json = serde_json::to_string_pretty(&value).expect("JSON");
                writeln!(out, "{json}")
                    .map_err(|e| Error::LocalPr(format!("Couldn't print threads: {e}")))
            }
            ThreadsCommand::Show {
                format: ShowFormat::Markdown,
                workspace,
                root,
                head,
                base,
            } => {
                let markdown = match resolve_target(
                    repo, github, *workspace, root, head, base, &None, &None, false,
                )? {
                    CliTarget::Workspace(ws) => ws.markdown()?,
                    CliTarget::Pr(pr) => pr.markdown()?,
                };
                out.write_all(markdown.as_bytes())
                    .map_err(|e| Error::LocalPr(format!("Couldn't print threads: {e}")))
            }
            ThreadsCommand::Import {
                path,
                workspace,
                root,
                head,
                base,
            } => {
                let mut raw = String::new();
                input
                    .read_to_string(&mut raw)
                    .map_err(|e| Error::LocalPr(format!("Couldn't read import JSON: {e}")))?;
                let payload: crate::threads::store::ImportPayload = serde_json::from_str(&raw)
                    .map_err(|e| Error::LocalPr(format!("Invalid import JSON: {e}")))?;
                match resolve_target(
                    repo, github, *workspace, root, head, base, &None, &None, true,
                )? {
                    CliTarget::Workspace(ws) => {
                        ws.import(payload, path.as_deref())?;
                    }
                    CliTarget::Pr(pr) => {
                        pr.import(payload, path.as_deref())?;
                    }
                }
                Ok(())
            }
            ThreadsCommand::Listen {
                agent,
                agent_session,
                workspace,
                root,
                head,
                base,
            } => {
                let mut _listener = None;
                let targets: Vec<ListenTarget> = if let Some(dir) = root {
                    vec![ListenTarget::Workspace(WorkspaceThreads::new(
                        dir.clone(),
                        repo.as_ref(),
                    )?)]
                } else if *workspace {
                    let repo = require_repo(repo)?;
                    if let Ok(head_branch) = super::local::current_branch(&repo) {
                        _listener = Some(super::local::ListenerGuard::register(
                            repo.commondir(),
                            &head_branch,
                            Some(head_branch.clone()),
                            agent.clone(),
                            agent_session.clone(),
                        )?);
                    }
                    vec![ListenTarget::Workspace(WorkspaceThreads::for_repo(&repo)?)]
                } else {
                    let repo = Rc::new(require_repo(repo)?);
                    let pr_target = || {
                        LocalBackend::for_messages(
                            Rc::clone(&repo),
                            Arc::clone(&github),
                            head.clone(),
                            base.clone(),
                        )
                    };
                    if let Ok(head_branch) = head
                        .clone()
                        .map(Ok)
                        .unwrap_or_else(|| super::local::current_branch(&repo))
                    {
                        _listener = Some(super::local::ListenerGuard::register(
                            repo.commondir(),
                            &head_branch,
                            base.clone(),
                            agent.clone(),
                            agent_session.clone(),
                        )?);
                    }
                    if head.is_some() || base.is_some() {
                        vec![ListenTarget::Pr(Box::new(pr_target()?))]
                    } else {
                        let ws = ListenTarget::Workspace(WorkspaceThreads::for_repo(&repo)?);
                        match pr_target() {
                            Ok(pr) => vec![ws, ListenTarget::Pr(Box::new(pr))],
                            Err(Error::NoPrToReview(_)) => vec![ws],
                            Err(e) => return Err(e),
                        }
                    }
                };
                let messages = super::local::wait_for_messages(&targets, agent.as_deref())?;
                // Made waiting again if they can't be printed, so that none is lost.
                let printed = messages
                    .iter()
                    .map(|(i, message)| targets[*i].message_markdown(message))
                    .collect::<Res<String>>()
                    .and_then(|printed| {
                        out.write_all(printed.as_bytes()).map_err(|e| {
                            Error::LocalPr(format!("Couldn't print the messages: {e}"))
                        })
                    });
                if let Err(e) = printed {
                    for (i, target) in targets.iter().enumerate() {
                        let taken: Vec<_> = messages
                            .iter()
                            .filter(|(at, _)| *at == i)
                            .map(|(_, message)| message.clone())
                            .collect();
                        target.undeliver(&taken)?;
                    }
                    return Err(e);
                }
                Ok(())
            }
        }
    }

    /// Run `delta tui pr <command>` on the repository `repo`.
    pub(crate) fn run_pr(
        command: &ReviewCommand,
        repo: Repository,
        github: Arc<dyn GitHub>,
        input: &mut impl Read,
        out: &mut impl Write,
    ) -> Res<()> {
        match command {
            ReviewCommand::Sync {
                create_pr,
                head,
                base,
            } => {
                // Sync compares the branch with GitHub itself.
                let pr = local_pr(repo, Arc::clone(&github), head, base)?;
                if !create_pr
                    && github.pr_for_branch(pr.head())?.is_none()
                    && !pr.to_post()?.is_empty()
                {
                    return Err(Error::Gh(format!(
                        "Couldn't post: {} has no GitHub PR. Give --create-pr to create a draft \
                         PR, which everyone who can see the repository can see",
                        pr.head()
                    )));
                }
                let new_pr = if *create_pr && github.pr_for_branch(pr.head())?.is_none() {
                    Some(super::post::CreatePr {
                        title: pr.default_pr_title()?,
                        body: String::new(),
                    })
                } else {
                    None
                };
                let synced = super::post::sync(&pr, github, new_pr.as_ref())?;
                writeln!(out, "{}", synced.summary())
                    .map_err(|e| Error::LocalPr(format!("Couldn't print what was synced: {e}")))
            }
            ReviewCommand::Move {
                comment,
                local,
                head,
                base,
                ..
            } => pr_by(repo, Arc::clone(&github), head, base, &None, &None)?
                .move_comment(comment, *local),
            ReviewCommand::Fetch { head, base } => {
                let pr = pr_by(repo, Arc::clone(&github), head, base, &None, &None)?;
                pr.fetch(&github_backend(&pr, github)?)
            }
            ReviewCommand::Checkpoint {
                rev,
                clear,
                head,
                base,
            } => {
                let pr = pr_by(repo, Arc::clone(&github), head, base, &None, &None)?;
                if *clear {
                    pr.clear_checkpoint()?;
                    writeln!(out, "Checkpoint cleared")
                        .map_err(|e| Error::LocalPr(format!("Couldn't print the result: {e}")))
                } else {
                    let oid = pr.set_checkpoint_at(rev.as_deref())?;
                    writeln!(
                        out,
                        "Checkpoint set at {}",
                        super::walkthrough::short_oid(oid)
                    )
                    .map_err(|e| Error::LocalPr(format!("Couldn't print the result: {e}")))
                }
            }
            ReviewCommand::Walkthrough { command } => match command {
                crate::cli::WalkthroughCommand::Set {
                    since_reviewed,
                    from,
                    file,
                    agent,
                    head,
                    base,
                } => {
                    let raw = match file {
                        Some(path) => std::fs::read_to_string(path).map_err(|e| {
                            Error::LocalPr(format!("Couldn't read walkthrough file {path}: {e}"))
                        })?,
                        None => {
                            let mut buf = String::new();
                            input.read_to_string(&mut buf).map_err(|e| {
                                Error::LocalPr(format!("Couldn't read walkthrough manifest: {e}"))
                            })?;
                            buf
                        }
                    };
                    let manifest: super::walkthrough::Manifest = serde_json::from_str(&raw)
                        .map_err(|e| {
                            Error::LocalPr(format!("Invalid walkthrough manifest JSON: {e}"))
                        })?;
                    let pr = pr_by(repo, Arc::clone(&github), head, base, &None, &None)?;
                    let (chapter_num, chapter) = pr.set_walkthrough(
                        from.as_deref(),
                        *since_reviewed,
                        manifest,
                        agent.clone(),
                    )?;
                    let from_short = &chapter.from_oid[..chapter.from_oid.len().min(7)];
                    let to_short = &chapter.to_oid[..chapter.to_oid.len().min(7)];
                    writeln!(
                        out,
                        "Walkthrough chapter {chapter_num} saved ({} steps, {from_short}..{to_short})",
                        chapter.steps.len()
                    )
                    .map_err(|e| Error::LocalPr(format!("Couldn't print the result: {e}")))
                }
                crate::cli::WalkthroughCommand::Show {
                    format: ShowFormat::Json,
                    head,
                    base,
                } => {
                    let pr = pr_by(repo, Arc::clone(&github), head, base, &None, &None)?;
                    let json = serde_json::to_string_pretty(&pr.walkthroughs()?).expect("JSON");
                    writeln!(out, "{json}")
                        .map_err(|e| Error::LocalPr(format!("Couldn't print walkthroughs: {e}")))
                }
                crate::cli::WalkthroughCommand::Show { head, base, .. } => {
                    let pr = pr_by(repo, Arc::clone(&github), head, base, &None, &None)?;
                    let md = super::walkthrough::format_markdown(&pr.walkthroughs()?);
                    out.write_all(md.as_bytes())
                        .map_err(|e| Error::LocalPr(format!("Couldn't print walkthroughs: {e}")))
                }
                crate::cli::WalkthroughCommand::Clear { id, head, base } => {
                    let pr = pr_by(repo, Arc::clone(&github), head, base, &None, &None)?;
                    let removed = pr.clear_walkthroughs(id.as_deref())?;
                    writeln!(out, "Cleared {removed} walkthrough chapter(s)")
                        .map_err(|e| Error::LocalPr(format!("Couldn't print the result: {e}")))
                }
            },
        }
    }

    /// The GitHub PR of `local`'s branch.
    fn github_backend(local: &LocalBackend, github: Arc<dyn GitHub>) -> Res<GitHubBackend> {
        let pr = github
            .pr_for_branch(local.head())?
            .ok_or_else(|| Error::Gh(format!("{} has no open GitHub PR", local.head())))?;
        Ok(GitHubBackend { github, pr })
    }

    /// The local PR `head` into `base`, whose comments are labelled with `agent`'s name, and carry
    /// its `session`, if given.
    /// It isn't compared with GitHub, as opening the PR and sync compare it: what an agent writes
    /// is about the branch as it is here.
    fn pr_by(
        repo: Repository,
        github: Arc<dyn GitHub>,
        head: &Option<String>,
        base: &Option<String>,
        agent: &Option<String>,
        session: &Option<String>,
    ) -> Res<LocalBackend> {
        let pr = local_pr(repo, github, head, base)?;
        Ok(match agent {
            Some(agent) => pr.with_agent(agent.clone(), session.clone()),
            None => pr,
        })
    }

    /// `pr`, writing local-only comments if `local`, and draft comments if `draft`; by default,
    /// as [`LocalBackend::with_bucket`] says.
    fn with_bucket(pr: LocalBackend, local: bool, draft: bool) -> LocalBackend {
        match (local, draft) {
            (true, _) => pr.with_bucket(true),
            (_, true) => pr.with_bucket(false),
            _ => pr,
        }
    }

    /// The local PR `head` into `base`, saying on stderr if it wasn't checked against GitHub.
    fn local_pr(
        repo: Repository,
        github: Arc<dyn GitHub>,
        head: &Option<String>,
        base: &Option<String>,
    ) -> Res<LocalBackend> {
        let pr = LocalBackend::new(Rc::new(repo), github, head.clone(), base.clone())?;
        // On stderr, which is not what a command prints, such as JSON.
        if let Some(unchecked) = pr.unchecked() {
            eprintln!("{unchecked}");
        }
        Ok(pr)
    }

    /// The consent `--publish` gives.
    fn consent(publish: bool) -> super::remote::Consent {
        if publish {
            super::remote::Consent::Publish
        } else {
            super::remote::Consent::Private
        }
    }

    /// A comment or reply, `what`, read from `input`, without the newline it ends with.
    fn read_body(input: &mut impl Read, what: &str) -> Res<String> {
        let mut body = String::new();
        input
            .read_to_string(&mut body)
            .map_err(|e| Error::LocalPr(format!("Couldn't read the {what}: {e}")))?;
        if body.trim().is_empty() {
            return Err(Error::LocalPr(format!(
                "Nothing to {what}: the {what} on stdin is empty"
            )));
        }
        Ok(body.trim_end().to_owned())
    }
}
