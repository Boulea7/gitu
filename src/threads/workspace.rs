//! Workspace threads: line-anchored comment threads on working-tree files under a project root
//! (a git worktree or an explicit directory). Built on [`crate::threads::store`]; always
//! local-only, with no git or GitHub dependency.

use super::{
    Comment, Side, Subject, Thread, ThreadsBackend, Working,
    store::{
        ADDED_LOCAL, Anchor, HAS_REPLIES, ImportPayload, Lock, MarkdownThread, StoredComment,
        StoredMessage, StoredThread, VERSION, build_anchor, locate, merge_imported,
        message_matches_listener, message_recipients, new_id, prepare_import, quote_from_lines,
        read_json, replace_unfinished, run_send_message_command_in, threads_markdown,
        undeliver_messages, working_messages, write_json_locked,
    },
};
use crate::{Res, error::Error, pr::remote::Consent};
use git2::Repository;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    env, fs, io,
    path::{Path, PathBuf},
};

/// Threads on working-tree files under a project root directory.
pub(crate) struct WorkspaceThreads {
    root: PathBuf,
    /// Whether `root` is a git worktree (so CLI hints use `--workspace`).
    in_git_repo: bool,
    /// Current git branch if `root` is in a git repo on a branch, for `{branch}` in
    /// `send-message-command`.
    branch: Option<String>,
    reviewer: String,
    agent: Option<String>,
    session: Option<String>,
    store_path: PathBuf,
}

/// A message from the user to an agent in a workspace.
#[derive(Clone)]
pub(crate) struct WorkspaceMessage {
    pub id: String,
    pub from: String,
    pub body: String,
    pub thread: Option<String>,
    pub to: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct WorkspaceFile {
    version: u32,
    root: String,
    threads: Vec<StoredThread>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    messages: Vec<StoredMessage>,
}

/// The directory holding workspace thread stores.
pub(crate) fn threads_dir() -> PathBuf {
    if let Some(dir) = env::var_os("DELTA_THREADS_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(dir);
    }
    if let Some(xdg) = env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(xdg).join("delta").join("threads");
    }
    if let Some(home) = env::var_os("HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(home)
            .join(".local")
            .join("share")
            .join("delta")
            .join("threads");
    }
    env::temp_dir().join("delta-threads")
}

/// The JSON file storing workspace threads for `root`.
pub(crate) fn store_path_for_root(root: &Path) -> PathBuf {
    let canonical = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let hash = Sha256::digest(canonical.to_string_lossy().as_bytes());
    let hex: String = hash[..8].iter().map(|b| format!("{b:02x}")).collect();
    let name: String = canonical
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("workspace")
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let prefix = if name.is_empty() { "workspace" } else { &name };
    threads_dir().join(format!("{prefix}-{hex}.json"))
}

/// Author name for workspace comments: git `user.name` if available, else `$USER` / `"user"`.
fn workspace_reviewer(repo: Option<&Repository>) -> String {
    if let Some(repo) = repo
        && let Ok(name) = crate::pr::local::reviewer(repo)
    {
        return name;
    }
    if let Ok(config) = git2::Config::open_default()
        && let Ok(name) = config.get_string("user.name")
    {
        let trimmed = name.trim();
        if !trimmed.is_empty() {
            return trimmed.to_owned();
        }
    }
    env::var("USER")
        .or_else(|_| env::var("USERNAME"))
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "user".to_owned())
}

impl WorkspaceThreads {
    /// Open workspace threads for `root`. When `repo` is given, `root` is treated as a git
    /// worktree so CLI hints use `--workspace` and git `user.name` / branch are used.
    pub fn new(root: PathBuf, repo: Option<&Repository>) -> Res<Self> {
        let root = root.canonicalize().unwrap_or(root);
        let store_path = store_path_for_root(&root);
        let reviewer = workspace_reviewer(repo);
        let branch = repo.and_then(|r| crate::pr::local::current_branch(r).ok());
        Ok(Self {
            root,
            in_git_repo: repo.is_some(),
            branch,
            reviewer,
            agent: None,
            session: None,
            store_path,
        })
    }

    /// Open workspace threads for the working tree of `repo`.
    pub fn for_repo(repo: &Repository) -> Res<Self> {
        let workdir = repo.workdir().ok_or(Error::NoRepoWorkdir)?;
        Self::new(workdir.to_path_buf(), Some(repo))
    }

    pub fn with_agent(mut self, agent: Option<String>, session: Option<String>) -> Self {
        self.agent = agent;
        self.session = session;
        self
    }

    pub fn store_path(&self) -> &Path {
        &self.store_path
    }

    fn read_file(&self) -> Res<WorkspaceFile> {
        let file = read_json(&self.store_path, || WorkspaceFile {
            version: VERSION,
            root: self.root.to_string_lossy().into_owned(),
            threads: vec![],
            messages: vec![],
        })?;
        if file.version > VERSION {
            return Err(Error::Threads(format!(
                "Couldn't read {}: it was written by a newer delta",
                self.store_path.display()
            )));
        }
        Ok(file)
    }

    fn update_file(&self, change: impl FnOnce(&mut WorkspaceFile)) -> Res<()> {
        let dir = self
            .store_path
            .parent()
            .expect("workspace store is in a directory");
        fs::create_dir_all(dir).map_err(|e| {
            Error::Threads(format!("Couldn't write {}: {e}", self.store_path.display()))
        })?;
        let _lock = Lock::acquire(&self.store_path.with_extension("json.lock"))?;
        let mut file = self.read_file()?;
        change(&mut file);
        file.version = VERSION;
        write_json_locked(&self.store_path, &file)
    }

    fn file_lines(&self, path: &str) -> Res<Vec<String>> {
        match fs::read(self.root.join(path)) {
            Ok(bytes) => Ok(String::from_utf8_lossy(&bytes)
                .lines()
                .map(str::to_owned)
                .collect()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(vec![]),
            Err(e) => Err(Error::Threads(format!("Couldn't read {path}: {e}"))),
        }
    }

    fn new_comment(&self, body: &str, unfinished: bool) -> StoredComment {
        StoredComment {
            id: new_id(),
            review: None,
            author: self.reviewer.clone(),
            agent: self.agent.clone(),
            session: self.session.clone(),
            body: body.to_owned(),
            created_at: chrono::Local::now().fixed_offset(),
            github: None,
            url: None,
            posting_since: None,
            reactions: vec![],
            unfinished,
        }
    }

    /// Whether `line` exists in `path` under `self.root`.
    pub fn has_line(&self, path: &str, line: u32) -> Res<bool> {
        let lines = self.file_lines(path)?;
        Ok(line >= 1 && line as usize <= lines.len())
    }

    /// Add a new thread on `line` of `path`.
    pub fn add_comment(&self, path: &str, line: u32, body: &str) -> Res<String> {
        let lines = self.file_lines(path)?;
        let anchor = build_anchor(&lines, path, Side::New, line, String::new());
        let thread = StoredThread {
            id: new_id(),
            anchor,
            subject: Subject::Line,
            resolved: false,
            github: None,
            comments: vec![self.new_comment(body, false)],
        };
        self.update_file(|file| file.threads.push(thread))?;
        Ok(ADDED_LOCAL.to_owned())
    }

    /// Add a new file-scoped thread on `path`.
    pub fn add_file_comment(&self, path: &str, body: &str) -> Res<String> {
        let anchor = Anchor {
            path: path.to_owned(),
            side: Side::New,
            line: 0,
            start_line: None,
            commit: String::new(),
            text: vec![],
            before: vec![],
            after: vec![],
        };
        let thread = StoredThread {
            id: new_id(),
            anchor,
            subject: Subject::File,
            resolved: false,
            github: None,
            comments: vec![self.new_comment(body, false)],
        };
        self.update_file(|file| file.threads.push(thread))?;
        Ok(ADDED_LOCAL.to_owned())
    }

    /// Add a new whole-workspace thread (not tied to a file).
    pub fn add_review_comment(&self, body: &str) -> Res<String> {
        let anchor = Anchor {
            path: String::new(),
            side: Side::New,
            line: 0,
            start_line: None,
            commit: String::new(),
            text: vec![],
            before: vec![],
            after: vec![],
        };
        let thread = StoredThread {
            id: new_id(),
            anchor,
            subject: Subject::Review,
            resolved: false,
            github: None,
            comments: vec![self.new_comment(body, false)],
        };
        self.update_file(|file| file.threads.push(thread))?;
        Ok(ADDED_LOCAL.to_owned())
    }

    /// Add a reply to `thread_id`, returning the new comment's id.
    pub fn add_reply(&self, thread_id: &str, body: &str) -> Res<String> {
        let comment = self.new_comment(body, false);
        let mut final_id = comment.id.clone();
        let mut found = false;
        self.update_file(|file| {
            if let Some(thread) = file.threads.iter_mut().find(|t| t.id == thread_id) {
                found = true;
                replace_unfinished(thread, comment);
                if let Some(last) = thread.comments.last() {
                    final_id = last.id.clone();
                }
            }
        })?;
        if !found {
            return Err(Error::Threads(format!(
                "Couldn't reply: no thread {thread_id}"
            )));
        }
        Ok(final_id)
    }

    /// Record an agent's unfinished progress comment on `thread_id`.
    pub fn progress(&self, thread_id: &str, body: &str) -> Res<()> {
        let comment = self.new_comment(body, true);
        let mut found = false;
        self.update_file(|file| {
            if let Some(thread) = file.threads.iter_mut().find(|t| t.id == thread_id) {
                found = true;
                replace_unfinished(thread, comment);
            }
        })?;
        if !found {
            return Err(Error::Threads(format!(
                "Couldn't show progress: no thread {thread_id}"
            )));
        }
        Ok(())
    }

    /// Edit `comment_id` in place.
    pub fn edit(&self, comment_id: &str, body: &str) -> Res<()> {
        let mut found = false;
        self.update_file(|file| {
            for thread in &mut file.threads {
                if let Some(comment) = thread.comments.iter_mut().find(|c| c.id == comment_id) {
                    comment.body = body.to_owned();
                    found = true;
                    break;
                }
            }
        })?;
        if !found {
            return Err(Error::Threads(format!(
                "Couldn't edit: no comment {comment_id}"
            )));
        }
        Ok(())
    }

    /// Delete `comment_id` (and its thread if it was the only comment).
    pub fn delete(&self, comment_id: &str) -> Res<()> {
        let mut found = false;
        let mut has_replies = false;
        self.update_file(|file| {
            for i in 0..file.threads.len() {
                if let Some(ci) = file.threads[i]
                    .comments
                    .iter()
                    .position(|c| c.id == comment_id)
                {
                    found = true;
                    if ci == 0 && file.threads[i].comments.len() > 1 {
                        has_replies = true;
                    } else if file.threads[i].comments.len() == 1 {
                        file.threads.remove(i);
                    } else {
                        file.threads[i].comments.remove(ci);
                    }
                    break;
                }
            }
        })?;
        if has_replies {
            return Err(Error::Threads(HAS_REPLIES.to_owned()));
        }
        if !found {
            return Err(Error::Threads(format!(
                "Couldn't delete: no comment {comment_id}"
            )));
        }
        Ok(())
    }

    /// Import structured threads from JSON into this workspace. Idempotent by id.
    pub fn import(&self, payload: ImportPayload, default_path: Option<&str>) -> Res<usize> {
        let prepared = prepare_import(payload, default_path, "", |path| self.file_lines(path))?;
        let count = prepared.len();
        self.update_file(|file| merge_imported(&mut file.threads, prepared))?;
        Ok(count)
    }

    /// Send `body` to an agent about `thread` (or the whole workspace), tagged with `label`.
    pub fn send_message_with_label(
        &self,
        body: &str,
        thread: Option<&str>,
        command: Option<&str>,
        label: Option<&str>,
    ) -> Res<()> {
        if let Some(thread) = thread
            && !self.read_file()?.threads.iter().any(|t| t.id == thread)
        {
            return Err(Error::Threads(format!(
                "Couldn't send the message: no thread {thread}"
            )));
        }
        let now = chrono::Local::now().fixed_offset();
        let mut to_store = Vec::new();
        for to in message_recipients(body)? {
            let id = new_id();
            let delivered_at = match command {
                Some(command) => {
                    let message = WorkspaceMessage {
                        id: id.clone(),
                        from: self.reviewer.clone(),
                        body: body.to_owned(),
                        thread: thread.map(str::to_owned),
                        to: to.clone(),
                    };
                    run_send_message_command_in(
                        &self.root,
                        self.branch.as_deref(),
                        to.as_deref(),
                        command,
                        &self.message_markdown(&message)?,
                    )?;
                    Some(now)
                }
                None => None,
            };
            to_store.push(StoredMessage {
                id,
                body: body.to_owned(),
                thread: thread.map(str::to_owned),
                to,
                commit: String::new(),
                merge_base: String::new(),
                created_at: now,
                delivered_at,
                done_at: None,
                label: label.map(str::to_owned),
                progress: None,
            });
        }
        self.update_file(|file| {
            file.messages.extend(to_store);
        })
    }

    /// Take undelivered messages matching `agent`, marking them delivered, and mark earlier
    /// delivered messages matching `agent` done.
    pub(crate) fn take_messages(&self, agent: Option<&str>) -> Res<Vec<WorkspaceMessage>> {
        if self.read_file()?.messages.iter().all(|m| {
            !message_matches_listener(m.to.as_deref(), agent)
                || (m.delivered_at.is_some() && m.done_at.is_some())
        }) {
            return Ok(vec![]);
        }
        let now = chrono::Local::now().fixed_offset();
        let mut taken = vec![];
        self.update_file(|file| {
            for message in &mut file.messages {
                if !message_matches_listener(message.to.as_deref(), agent) {
                    continue;
                }
                if message.delivered_at.is_some() && message.done_at.is_none() {
                    message.done_at = Some(now);
                } else if message.delivered_at.is_none() {
                    message.delivered_at = Some(now);
                    taken.push(WorkspaceMessage {
                        id: message.id.clone(),
                        from: self.reviewer.clone(),
                        body: message.body.clone(),
                        thread: message.thread.clone(),
                        to: message.to.clone(),
                    });
                }
            }
        })?;
        Ok(taken)
    }

    /// Put `messages` back as undelivered if printing failed.
    pub fn undeliver(&self, messages: &[WorkspaceMessage]) -> Res<()> {
        let ids: Vec<&str> = messages.iter().map(|m| m.id.as_str()).collect();
        self.update_file(|file| undeliver_messages(&mut file.messages, &ids))
    }

    fn target_flag(&self) -> String {
        if self.in_git_repo {
            "--workspace".to_owned()
        } else {
            format!(
                "--root {}",
                shell_words::quote(&self.root.to_string_lossy())
            )
        }
    }

    /// All threads in this workspace formatted as markdown.
    pub fn markdown(&self) -> Res<String> {
        let title = self
            .root
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("workspace");
        Ok(format!(
            "# Threads in {title}\n{}",
            self.markdown_only(None)?
        ))
    }

    fn markdown_only(&self, only: Option<&str>) -> Res<String> {
        let file = self.read_file()?;
        let threads = self.threads()?;
        let entries = threads
            .iter()
            .filter(|thread| only.is_none_or(|id| thread.id == id))
            .map(|thread| {
                let anchor = &file
                    .threads
                    .iter()
                    .find(|t| t.id == thread.id)
                    .ok_or_else(|| {
                        Error::Threads(format!(
                            "Thread {} changed while threads were printed: print again",
                            thread.id
                        ))
                    })?
                    .anchor;
                let quote = if thread.subject == Subject::Review {
                    super::store::Quote {
                        before: vec![],
                        text: vec![],
                        after: vec![],
                    }
                } else {
                    let lines = self.file_lines(&thread.path)?;
                    quote_from_lines(thread, anchor, &lines)
                };
                Ok(MarkdownThread {
                    thread,
                    old_side: false,
                    recorded_line: Some(anchor.line),
                    quote,
                })
            })
            .collect::<Res<Vec<_>>>()?;
        Ok(threads_markdown(entries))
    }

    /// Format `message` as `delta tui threads listen` prints it.
    pub fn message_markdown(&self, message: &WorkspaceMessage) -> Res<String> {
        let about = match &message.thread {
            Some(thread) => format!(", about thread {thread}"),
            None => String::new(),
        };
        let target = self.target_flag();
        let workspace_name = self
            .root
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("workspace");
        let mut out = format!(
            "# Message from {} on workspace {workspace_name} ({target}){about}\n\n{}\n",
            message.from, message.body
        );
        let threads = self.markdown_only(message.thread.as_deref())?;
        let deleted = threads.is_empty() && message.thread.is_some();
        if deleted {
            out += "\nThe thread has been deleted since.\n";
        }
        out += &threads;
        if !deleted {
            let (what, thread) = match message.thread.as_deref() {
                Some(thread) => ("reply in the thread", thread),
                None => (
                    "reply in the thread of each comment you answer",
                    "<thread-id>",
                ),
            };
            let agent_name = message.to.as_deref().unwrap_or("<your-name>");
            out += &format!(
                "\nWhile you work, show your progress in the thread at each step, not only at the start, \
                 with what you have done so far, and what you are doing now, on stdin. Each progress \
                 replaces the last, and your reply replaces it:\n\n\
                 ```sh\n\
                 delta tui threads progress {thread} {target} --agent {agent_name} <<'EOF'\n\
                 🤖 <your progress>\n\
                 EOF\n\
                 ```\n\
                 \nTo answer, {what}, with the reply on stdin:\n\n\
                 ```sh\n\
                 delta tui threads reply {thread} {target} --agent {agent_name} <<'EOF'\n\
                 🤖 <your reply>\n\
                 EOF\n\
                 ```\n"
            );
        }
        Ok(out)
    }

    /// All threads as JSON, for `delta tui threads show --format json`.
    pub fn json(&self) -> Res<serde_json::Value> {
        let file = self.read_file()?;
        let threads = self.threads()?;
        type Place = (Option<(Side, u32)>, Option<u32>);
        let places: HashMap<String, Place> = threads
            .iter()
            .map(|t| (t.id.clone(), (t.line, t.start_line)))
            .collect();
        let threads: Vec<serde_json::Value> = file
            .threads
            .iter()
            .map(|t| {
                let (line, start_line) = places.get(&t.id).copied().unwrap_or_default();
                serde_json::json!({
                    "id": t.id,
                    "path": t.anchor.path,
                    "subject": t.subject,
                    "side": t.anchor.side,
                    "line": line.map(|(_, n)| n),
                    "start_line": start_line,
                    "resolved": t.resolved,
                    "comments": t.comments.iter().map(|c| serde_json::json!({
                        "id": c.id,
                        "local_only": true,
                        "unfinished": c.unfinished,
                        "author": c.author,
                        "agent": c.agent,
                        "session": c.session,
                        "body": c.body,
                        "created_at": c.created_at,
                    })).collect::<Vec<_>>(),
                })
            })
            .collect();
        Ok(serde_json::json!({
            "root": file.root,
            "threads": threads,
        }))
    }
}

impl ThreadsBackend for WorkspaceThreads {
    fn threads(&self) -> Res<Vec<Thread>> {
        let file = self.read_file()?;
        let mut files: HashMap<String, Vec<String>> = HashMap::new();
        let mut threads = Vec::with_capacity(file.threads.len());
        for thread in file.threads {
            let anchor = &thread.anchor;
            let line = if matches!(
                thread.subject,
                Subject::File | Subject::Review | Subject::Walkthrough
            ) || anchor.text.is_empty()
            {
                None
            } else {
                if !files.contains_key(&anchor.path) {
                    files.insert(anchor.path.clone(), self.file_lines(&anchor.path)?);
                }
                locate(anchor, &files[&anchor.path]).map(|n| (Side::New, n))
            };
            let start_line = anchor
                .start_line
                .zip(line)
                .map(|(start, (_, end))| end.saturating_sub(anchor.line.saturating_sub(start)));
            let comments = thread
                .comments
                .into_iter()
                .map(|c| Comment {
                    id: c.id,
                    author: c.author,
                    agent: c.agent.clone(),
                    session: c.session,
                    body: c.body,
                    url: None,
                    created_at: c.created_at,
                    draft: false,
                    local_only: true,
                    unfinished: c.unfinished,
                    reactions: vec![],
                    pending: false,
                    submitted: false,
                    editable: c.agent.is_none(),
                    deletable: true,
                })
                .collect();
            threads.push(Thread {
                id: thread.id,
                path: thread.anchor.path,
                line,
                start_line,
                subject: thread.subject,
                resolved: thread.resolved,
                deleted_on_github: false,
                comments,
            });
        }
        Ok(threads)
    }

    fn reply(&self, thread_id: &str, body: &str) -> Res<&'static str> {
        self.add_reply(thread_id, body)?;
        Ok(ADDED_LOCAL)
    }

    fn comment(&self, path: &str, (_side, line): (Side, u32), body: &str) -> Res<String> {
        self.add_comment(path, line, body)
    }

    fn comment_file(&self, path: &str, body: &str) -> Res<String> {
        self.add_file_comment(path, body)
    }

    fn comment_review(&self, body: &str) -> Res<String> {
        self.add_review_comment(body)
    }

    fn edit_comment(
        &self,
        _thread_id: &str,
        comment_id: &str,
        body: &str,
        _consent: Consent,
    ) -> Res<&'static str> {
        self.edit(comment_id, body)?;
        Ok("Comment updated")
    }

    fn delete_comment(
        &self,
        _thread_id: &str,
        comment_id: &str,
        _consent: Consent,
    ) -> Res<&'static str> {
        self.delete(comment_id)?;
        Ok("Comment deleted")
    }

    fn working(&self) -> Res<Vec<Working>> {
        Ok(working_messages(&self.read_file()?.messages))
    }

    fn as_workspace(&self) -> Option<&WorkspaceThreads> {
        Some(self)
    }
}
