//! Line-anchored comment threads on workspace files and PRs: threads under the lines they are on,
//! an inline comment editor, `@` messaging to agents, and optional PR state layered on top.

pub(crate) mod store;
pub(crate) mod workspace;

use crate::pr::{PrBackend, PrState, PrView, local, remote};
use crate::screen::threads::CommentOptions;
use crate::text_area::TextArea;
use crate::{Res, git::diff::Diff, gitu_diff::Status};
use std::{cell::RefCell, rc::Rc};

/// Where line-anchored comment threads are read from and written to, whether on workspace files or
/// on a PR.
pub(crate) trait ThreadsBackend {
    /// All threads on this target.
    fn threads(&self) -> Res<Vec<Thread>>;
    /// Add `body` as a reply to the thread `thread_id`, returning what to tell the user.
    fn reply(&self, thread_id: &str, body: &str) -> Res<&'static str>;
    /// Add `body` as a new comment on `line` of the file at `path`, returning what to tell the
    /// user.
    fn comment(&self, path: &str, line: (Side, u32), body: &str) -> Res<String>;
    /// Add `body` as a new file-scoped comment on the file at `path`, returning what to tell the
    /// user.
    fn comment_file(&self, path: &str, body: &str) -> Res<String>;
    /// Add `body` as a new whole-review (or whole-workspace) local-only comment, returning what
    /// to tell the user.
    fn comment_review(&self, body: &str) -> Res<String>;
    /// Add `body` as a new local-only comment anchored to a walkthrough chapter overview
    /// (`step: None`) or step (`step: Some(step_i)`), returning what to tell the user.
    fn comment_walkthrough(
        &self,
        _chapter_id: &str,
        _step: Option<usize>,
        _body: &str,
    ) -> Res<String> {
        Err(crate::error::Error::LocalPr(
            "Walkthrough comments are only supported on local PRs".to_owned(),
        ))
    }
    /// Change what the comment `comment_id`, in the thread `thread_id`, says to `body`,
    /// returning what to tell the user.
    fn edit_comment(
        &self,
        thread_id: &str,
        comment_id: &str,
        body: &str,
        consent: remote::Consent,
    ) -> Res<&'static str>;
    /// Delete the comment `comment_id`, in the thread `thread_id`, and the thread with it if it
    /// was the thread's only comment, returning what to tell the user.
    fn delete_comment(
        &self,
        thread_id: &str,
        comment_id: &str,
        consent: remote::Consent,
    ) -> Res<&'static str>;
    /// The messages agents are working on: printed by `delta tui threads listen`, and the agent
    /// not yet listening for the next.
    fn working(&self) -> Res<Vec<Working>> {
        Ok(vec![])
    }
    /// The backend, if it is a workspace's threads.
    fn as_workspace(&self) -> Option<&workspace::WorkspaceThreads> {
        None
    }
    /// The backend, if it is a local PR's.
    fn as_local(&self) -> Option<&local::LocalBackend> {
        None
    }
}

/// The side of a diff a line is on: the old file's (for a removed line) or the new file's.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Side {
    Old,
    New,
}

/// What a thread is on: a line, a whole file, the whole review/workspace, or a walkthrough
/// chapter/step.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Subject {
    #[default]
    Line,
    File,
    Review,
    Walkthrough,
}

/// Canonical `Thread::path` key for a walkthrough chapter overview (`step: None`) or step.
pub(crate) fn walkthrough_thread_path(chapter_id: &str, step: Option<usize>) -> String {
    match step {
        Some(i) => format!("{chapter_id}:step:{i}"),
        None => chapter_id.to_owned(),
    }
}

/// Where a new thread goes on GitHub: on a line of a side, or on its whole file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Place {
    Line(Side, u32),
    File,
}

/// A line-anchored comment thread: its first comment and its replies.
#[derive(Clone, Debug)]
pub(crate) struct Thread {
    /// The id the backend knows the thread by.
    pub id: String,
    pub path: String,
    /// The line the thread is on, or `None` for a file-level or outdated thread.
    pub line: Option<(Side, u32)>,
    /// For a thread on several lines, the first, numbered as `line` is; `line` is the last.
    pub start_line: Option<u32>,
    pub subject: Subject,
    pub resolved: bool,
    /// Whether the thread was on GitHub and has been deleted there, leaving only draft replies.
    pub deleted_on_github: bool,
    pub comments: Vec<Comment>,
}

#[derive(Clone, Debug)]
pub(crate) struct Comment {
    /// The id the backend knows the comment by.
    pub id: String,
    /// The author's login: "ghost" for a GitHub account since deleted, as GitHub shows it.
    pub author: String,
    /// The name of the agent that wrote it as its author, if one did.
    pub agent: Option<String>,
    /// Where the agent that wrote it runs, as it said, for a command's `{agent-session}`.
    pub session: Option<String>,
    pub body: String,
    /// The comment's page, when the backend has pages.
    pub url: Option<String>,
    pub created_at: chrono::DateTime<chrono::FixedOffset>,
    /// Whether the comment is in a PR draft review.
    pub draft: bool,
    /// Whether the comment is local-only (never synced to GitHub; always true for workspace files).
    pub local_only: bool,
    /// Whether it is an agent's unfinished progress comment, which its reply replaces.
    pub unfinished: bool,
    /// The reactions to it on GitHub, one for each emoji.
    pub reactions: Vec<Reaction>,
    /// Whether the comment is in the user's pending review on GitHub.
    pub pending: bool,
    /// Whether the comment is in a submitted review on GitHub.
    pub submitted: bool,
    /// Whether the user can edit this comment.
    pub editable: bool,
    /// Whether the user can delete this comment.
    pub deletable: bool,
}

/// The people who reacted to a comment on GitHub with one emoji.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Reaction {
    pub emoji: String,
    /// Who reacted, as many as GitHub gave.
    pub people: Vec<Reactor>,
    /// How many reacted, which may be more than `people` has.
    pub count: usize,
}

/// Someone who reacted to a comment, and their page on GitHub.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Reactor {
    pub login: String,
    pub url: String,
}

/// A message an agent is working on (or queued waiting for an agent to pick up).
#[derive(Clone, Debug)]
pub(crate) struct Working {
    /// The thread the message is about, or none for the whole workspace/PR.
    pub thread: Option<String>,
    /// When the agent started (`delivered_at`), or when it was queued (`created_at`) if not yet
    /// delivered.
    pub since: chrono::DateTime<chrono::FixedOffset>,
    /// Whether an agent has picked up the message (`listen` printed it or `send-message-command`
    /// delivered it).
    pub delivered: bool,
    /// Short label for the task (e.g. `"walkthrough"`), if sent from a named prompt or progress
    /// command.
    pub label: Option<String>,
    /// Latest progress line reported by the agent for this task.
    pub progress: Option<String>,
}

/// A comment being written, in a box in the file or diff.
pub(crate) struct CommentEditor {
    pub target: EditorTarget,
    pub text: TextArea,
    /// The text the box started with, so `esc` can close without asking when nothing changed.
    pub original: String,
    /// The columns its text was last wrapped to, which moving up and down goes by.
    pub width: usize,
}

/// What a comment being written is: a reply to a thread, a new comment on a line or file, or an
/// edit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum EditorTarget {
    Reply {
        thread_id: String,
    },
    Line {
        path: String,
        line: (Side, u32),
    },
    File {
        path: String,
    },
    Review,
    Walkthrough {
        chapter_id: String,
        step: Option<usize>,
        label: String,
    },
    Edit {
        thread_id: String,
        comment_id: String,
    },
}

/// How many columns a PR file's Viewed checkbox takes before the file's row.
pub(crate) const FILE_PREFIX_WIDTH: u16 = 4;

/// `backend`'s threads: a local PR's placed in `version`, its commits as the screen shows them.
fn threads_in(backend: &dyn ThreadsBackend, version: Option<local::Version>) -> Res<Vec<Thread>> {
    match (backend.as_local(), version) {
        (Some(local), Some(version)) => local.threads_at(&version),
        _ => backend.threads(),
    }
}

/// Line-anchored threads open on a screen (either on workspace files or on a PR), with the
/// comment editor, agent pulsing state, and optional [`PrState`] when the screen is a PR.
pub(crate) struct OpenThreads {
    pub backend: Rc<dyn ThreadsBackend>,
    pub threads: RefCell<Vec<Thread>>,
    /// The messages agents are working on.
    pub working: RefCell<Vec<Working>>,
    /// The options comments were last drawn with, and the features in force they were asked
    /// with, as `DELTA_FEATURES` gives them; `None` until they are first asked for, and once the
    /// threads are read again, so that a change to delta's config counts.
    pub options: RefCell<Option<(Option<String>, Rc<CommentOptions>)>>,
    /// The comment being written, if one is.
    pub editor: RefCell<Option<CommentEditor>>,
    /// The time to draw at, when a test sets it: otherwise, the current time.
    pub now: std::cell::Cell<Option<chrono::DateTime<chrono::FixedOffset>>>,
    /// Whether a thread was pulsing when last drawn, so that it is drawn again on each tick until
    /// none is.
    pub pulsing: std::cell::Cell<bool>,
    /// Present only when this screen is a PR.
    pub pr: Option<PrState>,
}

impl OpenThreads {
    /// Open workspace file threads (not a PR).
    pub fn for_workspace(backend: Rc<workspace::WorkspaceThreads>) -> Res<Self> {
        let threads = backend.threads()?;
        let working = backend.working()?;
        Ok(Self {
            backend,
            threads: RefCell::new(threads),
            working: RefCell::new(working),
            options: RefCell::new(None),
            editor: RefCell::new(None),
            now: std::cell::Cell::new(None),
            pulsing: std::cell::Cell::new(false),
            pr: None,
        })
    }

    /// Open a review, reading its checkboxes, threads, and review metadata (optionally pinned to a
    /// specific commit range `version_override`, e.g. when opening `R R` on a commit row).
    pub fn for_pr_at(
        backend: Rc<dyn PrBackend>,
        version_override: Option<local::Version>,
    ) -> Res<Self> {
        let threads_backend: Rc<dyn ThreadsBackend> = Rc::clone(&backend) as Rc<dyn ThreadsBackend>;
        let version = match version_override {
            Some(v) => Some(v),
            None => backend
                .as_local()
                .map(local::LocalBackend::version)
                .transpose()?,
        };
        let threads = threads_in(threads_backend.as_ref(), version)?;
        let pr = PrState::new(backend, version, &threads)?;
        Ok(Self {
            threads: RefCell::new(threads),
            working: RefCell::new(threads_backend.working()?),
            options: RefCell::new(None),
            editor: RefCell::new(None),
            now: std::cell::Cell::new(None),
            pulsing: std::cell::Cell::new(false),
            backend: threads_backend,
            pr: Some(pr),
        })
    }

    /// The PR state, if this screen is a PR (none for workspace files).
    pub(crate) fn pr(&self) -> Option<&PrState> {
        self.pr.as_ref()
    }

    /// Read the threads, the messages agents are working on, and (for a PR) the PR's summary and
    /// metadata from the backend again.
    pub fn reread_threads(&self) -> Res<()> {
        let version = self.pr.as_ref().and_then(|pr| pr.version.get());
        *self.threads.borrow_mut() = threads_in(self.backend.as_ref(), version)?;
        *self.working.borrow_mut() = self.backend.working()?;
        if let Some(pr) = &self.pr {
            pr.reread(&self.threads.borrow())?;
            if pr.view.get() == PrView::Walkthrough && pr.walkthroughs.borrow().is_empty() {
                pr.view.set(PrView::Full);
            }
        }
        Ok(())
    }

    /// Read a local PR's commits again, as its branch may have moved, have its screen's diff show
    /// them, and read its threads in them, as [`OpenThreads::reread_threads`] does.
    pub fn repin(&self) -> Res<()> {
        if let Some(pr) = &self.pr
            && let (Some(local), Some(old)) = (pr.backend.as_local(), pr.version.get())
        {
            let new = local.version()?;
            if new != old {
                let replaced = match &*pr.git.borrow() {
                    Some(git) => git.borrow_mut().replace_arg(&old.range(), &new.range()),
                    None => true,
                };
                pr.version.set(replaced.then_some(new));
            }
        }
        self.reread_threads()
    }

    /// The checkbox drawn before the file at `path`: blank when not a PR.
    pub fn checkbox(&self, path: &str) -> &'static str {
        match &self.pr {
            Some(pr) => pr.checkbox(path),
            None => "    ",
        }
    }

    /// The comment `comment_id` in the thread `thread_id`, as last read.
    pub fn comment(&self, thread_id: &str, comment_id: &str) -> Option<Comment> {
        self.threads
            .borrow()
            .iter()
            .find(|thread| thread.id == thread_id)?
            .comments
            .iter()
            .find(|comment| comment.id == comment_id)
            .cloned()
    }

    /// The last session an agent left in the thread `thread_id`, as last read.
    pub fn session(&self, thread_id: &str) -> Option<String> {
        self.threads
            .borrow()
            .iter()
            .find(|thread| thread.id == thread_id)?
            .comments
            .iter()
            .rev()
            .find_map(|comment| comment.session.clone())
    }

    /// What is drawn after the name of the file at `path`: how many comments its unresolved
    /// threads have, as `[3 comments]`, or `None` when it has none.
    pub fn comment_count(&self, path: &str) -> Option<String> {
        let count: usize = self
            .threads
            .borrow()
            .iter()
            .filter(|thread| thread.path == path && !thread.resolved)
            .map(|thread| thread.comments.len())
            .sum();
        match count {
            0 => None,
            1 => Some("[1 comment]".to_owned()),
            n => Some(format!("[{n} comments]")),
        }
    }
}

/// The path a file of `diff` is known by: its new path, or for a deleted file its old one.
pub(crate) fn file_path(diff: &Diff, file_i: usize) -> String {
    let header = &diff.file_diffs[file_i].header;
    let path = match header.status {
        Status::Deleted => &header.old_file,
        _ => &header.new_file,
    };
    path.fmt(&diff.text).into_owned()
}
