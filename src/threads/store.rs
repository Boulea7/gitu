//! Shared persistence, anchoring, CRUD, import, quoting, messaging, and markdown rendering for
//! line-anchored threads — used by both workspace threads and local PRs.

use super::{Reaction, Side, Subject, Thread, Working};
use crate::{Res, error::Error};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    collections::{HashMap, HashSet},
    fs, io,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

/// The on-disk JSON schema version.
pub(crate) const VERSION: u32 = 1;

/// How many lines before and after a comment's line an anchor records.
pub(crate) const CONTEXT: usize = 3;

/// How many lines before and after a comment's line to quote in markdown (`threads show` and
/// agent messages).
pub(crate) const QUOTE_CONTEXT: usize = 5;

/// Status message when a comment or reply is saved as local-only.
pub(crate) const ADDED_LOCAL: &str = "Comment added, local-only";

/// Why a thread's first comment can't be deleted while it has replies.
pub(crate) const HAS_REPLIES: &str =
    "Couldn't delete the comment: it starts a thread with replies. Delete the replies first";

/// How long to wait for another delta tui to finish writing.
const LOCK_TIMEOUT: Duration = Duration::from_secs(5);

/// Comments on a line (or whole file): the first and its replies.
#[derive(Serialize, Deserialize)]
pub(crate) struct StoredThread {
    pub id: String,
    pub anchor: Anchor,
    /// What the thread is on: its anchor's line, or its whole file.
    pub subject: Subject,
    pub resolved: bool,
    /// The GitHub id of the thread's first comment, once it is on GitHub (PRs only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github: Option<String>,
    pub comments: Vec<StoredComment>,
}

/// One stored comment inside a [`StoredThread`].
#[derive(Serialize, Deserialize)]
pub(crate) struct StoredComment {
    pub id: String,
    /// The id of the PR review the comment is in: none for a local-only comment (always none for
    /// workspace threads).
    pub review: Option<String>,
    pub author: String,
    /// The name of the agent that wrote the comment as the reviewer, if one did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// Where that agent runs, as it said.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    pub body: String,
    pub created_at: chrono::DateTime<chrono::FixedOffset>,
    /// The comment's id on GitHub, once it has been posted there (PRs only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github: Option<String>,
    /// The comment's page on GitHub, for a copy of a comment there (PRs only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// For a draft comment, when an attempt to post it began that may not have finished (PRs only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub posting_since: Option<chrono::DateTime<chrono::FixedOffset>>,
    /// For a copy of a comment on GitHub, the reactions to it there (PRs only).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reactions: Vec<Reaction>,
    /// For an agent's local-only comment, whether it is the progress `threads progress` writes,
    /// which the agent's reply replaces.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unfinished: bool,
}

/// Where a thread is anchored: a line of a file, with its text and surrounding lines so it can be
/// found again after edits or new commits.
#[derive(Serialize, Deserialize)]
pub(crate) struct Anchor {
    pub path: String,
    pub side: Side,
    pub line: u32,
    /// For a thread on several lines, the first: `line` is the last.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_line: Option<u32>,
    /// Commit oid for a PR thread, or empty for a workspace thread.
    pub commit: String,
    /// The line, or empty if the file was shorter than `line`.
    pub text: Vec<String>,
    /// Up to [`CONTEXT`] lines before the line, and after it.
    pub before: Vec<String>,
    pub after: Vec<String>,
}

/// A message from the user to an agent, recorded on disk until `delta tui threads listen` prints
/// it and the agent listens again.
#[derive(Serialize, Deserialize)]
pub(crate) struct StoredMessage {
    pub id: String,
    pub body: String,
    /// The thread the message is about, if it is about one rather than the whole target.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread: Option<String>,
    /// The specific agent this message is directed to (from `@name` in `body`), or none if any
    /// listener may claim it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
    /// For a PR message, the commits the PR's diff was of when sent (empty for workspace messages).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub commit: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub merge_base: String,
    pub created_at: chrono::DateTime<chrono::FixedOffset>,
    /// When `listen` printed it to an agent (or `send-message-command` delivered it); none until
    /// then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivered_at: Option<chrono::DateTime<chrono::FixedOffset>>,
    /// When the agent listened for the next message, having done what this one asked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub done_at: Option<chrono::DateTime<chrono::FixedOffset>>,
    /// Short label for the task (e.g. `"walkthrough"`), when sent from a named prompt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Latest progress line posted by an agent working on this message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<String>,
}

/// JSON input for `delta tui threads import`.
#[derive(Deserialize)]
pub struct ImportPayload {
    pub threads: Vec<ImportThread>,
}

/// One thread in [`ImportPayload`].
#[derive(Deserialize)]
pub struct ImportThread {
    pub id: Option<String>,
    pub path: Option<String>,
    pub line: Option<u32>,
    pub quote: Option<String>,
    pub context: Option<String>,
    #[serde(default)]
    pub resolved: bool,
    pub comments: Vec<ImportComment>,
}

/// One comment in [`ImportThread`].
#[derive(Deserialize)]
pub struct ImportComment {
    pub id: Option<String>,
    pub author: String,
    pub body: String,
    pub created_at: Option<chrono::DateTime<chrono::FixedOffset>>,
}

/// Lines around a thread's line, for markdown display.
pub(crate) struct Quote {
    pub before: Vec<String>,
    pub text: Vec<String>,
    pub after: Vec<String>,
}

/// A thread as [`threads_markdown`] prints it.
pub(crate) struct MarkdownThread<'a> {
    pub thread: &'a Thread,
    pub old_side: bool,
    /// The line it was started on, if known, for a thread whose line has gone.
    pub recorded_line: Option<u32>,
    pub quote: Quote,
}

/// An id for a new thread, comment, message, or review.
pub(crate) fn new_id() -> String {
    use sha2::{Digest, Sha256};
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNT: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_nanos());
    let seed = format!(
        "{nanos} {} {}",
        std::process::id(),
        COUNT.fetch_add(1, Ordering::Relaxed)
    );
    Sha256::digest(seed.as_bytes())[..6]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Build an [`Anchor`] at 1-based `line` in `lines`.
pub(crate) fn build_anchor(
    lines: &[String],
    path: &str,
    side: Side,
    line: u32,
    commit: String,
) -> Anchor {
    let i = line.saturating_sub(1) as usize;
    let text = lines.get(i).cloned().into_iter().collect();
    let before = lines[i.saturating_sub(CONTEXT)..i.min(lines.len())].to_vec();
    let after = if i + 1 < lines.len() {
        lines[i + 1..(i + 1 + CONTEXT).min(lines.len())].to_vec()
    } else {
        vec![]
    };
    Anchor {
        path: path.to_owned(),
        side,
        line,
        start_line: None,
        commit,
        text,
        before,
        after,
    }
}

/// The 1-based line number that `anchor`'s line is in `lines`: of the lines matching its text,
/// the one with the most matching surrounding lines, and of those the nearest to `anchor.line`.
pub(crate) fn locate(anchor: &Anchor, lines: &[String]) -> Option<u32> {
    let [text] = anchor.text.as_slice() else {
        return None;
    };
    let surrounding = |i: usize| {
        let before = anchor
            .before
            .iter()
            .rev()
            .enumerate()
            .filter(|(k, line)| i.checked_sub(k + 1).and_then(|j| lines.get(j)) == Some(line))
            .count();
        let after = anchor
            .after
            .iter()
            .enumerate()
            .filter(|(k, line)| lines.get(i + k + 1) == Some(line))
            .count();
        before + after
    };
    let line = (0..lines.len())
        .filter(|&i| lines[i] == *text)
        .max_by_key(|&i| {
            let distance = (i + 1).abs_diff(anchor.line as usize);
            (surrounding(i), std::cmp::Reverse(distance))
        })?;
    u32::try_from(line + 1).ok()
}

/// Normalize text for matching plain-text quotes against markdown lines: strip common inline
/// markdown delimiters and collapse whitespace.
fn normalize_for_match(s: &str) -> String {
    let stripped: String = s
        .chars()
        .filter(|&c| !matches!(c, '*' | '_' | '`' | '~'))
        .collect();
    stripped.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Find the 1-based line number in `lines` matching `quote` (preferring a line that also matches
/// `context`), or falling back to `context`.
pub(crate) fn find_line_for_quote(
    lines: &[String],
    quote: Option<&str>,
    context: Option<&str>,
) -> Option<u32> {
    let quote = quote.map(str::trim).filter(|s| !s.is_empty());
    let context = context.map(str::trim).filter(|s| !s.is_empty());
    let normalized_lines: Vec<String> = lines.iter().map(|l| normalize_for_match(l)).collect();
    let find_matches = |needle: &str| -> Vec<usize> {
        let exact: Vec<usize> = lines
            .iter()
            .enumerate()
            .filter_map(|(i, l)| l.contains(needle).then_some(i))
            .collect();
        if !exact.is_empty() {
            return exact;
        }
        let norm = normalize_for_match(needle);
        if norm.is_empty() {
            return vec![];
        }
        normalized_lines
            .iter()
            .enumerate()
            .filter_map(|(i, l)| l.contains(&norm).then_some(i))
            .collect()
    };

    if let Some(q) = quote {
        let hits = find_matches(q);
        if hits.len() == 1 {
            return Some(hits[0] as u32 + 1);
        }
        if !hits.is_empty() {
            if let Some(ctx) = context {
                let norm_ctx = normalize_for_match(ctx);
                if let Some(&hit) = hits.iter().find(|&&i| {
                    lines[i].contains(ctx)
                        || (!norm_ctx.is_empty() && normalized_lines[i].contains(&norm_ctx))
                }) {
                    return Some(hit as u32 + 1);
                }
            }
            return Some(hits[0] as u32 + 1);
        }
    }
    if let Some(ctx) = context
        && let Some(&hit) = find_matches(ctx).first()
    {
        return Some(hit as u32 + 1);
    }
    None
}

/// Put `comment` after `thread`'s comments, in place of its agent's unfinished comment there, if
/// it has one, keeping that comment's id: it goes after the comments written since.
pub(crate) fn replace_unfinished(thread: &mut StoredThread, mut comment: StoredComment) {
    let unfinished = thread
        .comments
        .iter()
        .position(|c| c.unfinished && comment.agent.is_some() && c.agent == comment.agent);
    if let Some(i) = unfinished {
        comment.id = thread.comments.remove(i).id;
    }
    thread.comments.push(comment);
}

/// Prepare imported threads from `payload`, anchoring each against `read_lines(path)`, then merge
/// them idempotently into `target` (updating resolved state and appending any new comment ids).
pub(crate) fn prepare_import(
    payload: ImportPayload,
    default_path: Option<&str>,
    commit: &str,
    mut read_lines: impl FnMut(&str) -> Res<Vec<String>>,
) -> Res<Vec<StoredThread>> {
    let now = chrono::Local::now().fixed_offset();
    let mut cached: HashMap<String, Vec<String>> = HashMap::new();
    let mut prepared = Vec::with_capacity(payload.threads.len());
    for thread in payload.threads {
        if thread.comments.is_empty() {
            continue;
        }
        let path = thread
            .path
            .or_else(|| default_path.map(str::to_owned))
            .ok_or_else(|| {
                Error::Threads("Imported thread has no `path` and no `--path` was given".to_owned())
            })?;
        if !cached.contains_key(&path) {
            cached.insert(path.clone(), read_lines(&path)?);
        }
        let lines = &cached[&path];
        let matched_line = thread
            .line
            .filter(|&l| l >= 1 && l as usize <= lines.len())
            .or_else(|| {
                find_line_for_quote(lines, thread.quote.as_deref(), thread.context.as_deref())
            });
        let (subject, anchor) = match matched_line {
            Some(line) => (
                Subject::Line,
                build_anchor(lines, &path, Side::New, line, commit.to_owned()),
            ),
            None => (
                Subject::File,
                Anchor {
                    path,
                    side: Side::New,
                    line: 1,
                    start_line: None,
                    commit: commit.to_owned(),
                    text: thread.quote.into_iter().collect(),
                    before: vec![],
                    after: vec![],
                },
            ),
        };
        let comments = thread
            .comments
            .into_iter()
            .map(|c| StoredComment {
                id: c.id.unwrap_or_else(new_id),
                review: None,
                author: c.author,
                agent: None,
                session: None,
                body: c.body,
                created_at: c.created_at.unwrap_or(now),
                github: None,
                url: None,
                posting_since: None,
                reactions: vec![],
                unfinished: false,
            })
            .collect();
        prepared.push(StoredThread {
            id: thread.id.unwrap_or_else(new_id),
            anchor,
            subject,
            resolved: thread.resolved,
            github: None,
            comments,
        });
    }
    Ok(prepared)
}

/// Merge `prepared` threads (from [`prepare_import`]) into `existing` idempotently by id.
pub(crate) fn merge_imported(existing: &mut Vec<StoredThread>, prepared: Vec<StoredThread>) {
    for thread in prepared {
        if let Some(slot) = existing.iter_mut().find(|t| t.id == thread.id) {
            slot.resolved = thread.resolved;
            let known: HashSet<String> = slot.comments.iter().map(|c| c.id.clone()).collect();
            for comment in thread.comments {
                if !known.contains(&comment.id) {
                    slot.comments.push(comment);
                }
            }
        } else {
            existing.push(thread);
        }
    }
}

/// Extract a [`Quote`] for `thread` from `lines` (falling back to `anchor` when `thread.line` is
/// outdated or out of bounds).
pub(crate) fn quote_from_lines(thread: &Thread, anchor: &Anchor, lines: &[String]) -> Quote {
    let Some((_, line)) = thread.line else {
        return Quote {
            before: anchor.before.clone(),
            text: anchor.text.clone(),
            after: anchor.after.clone(),
        };
    };
    let (start, end) = (thread.start_line.unwrap_or(line) as usize, line as usize);
    if start == 0 || start > end || end > lines.len() {
        return Quote {
            before: anchor.before.clone(),
            text: anchor.text.clone(),
            after: anchor.after.clone(),
        };
    }
    Quote {
        before: lines[(start - 1).saturating_sub(QUOTE_CONTEXT)..start - 1].to_vec(),
        text: lines[start - 1..end].to_vec(),
        after: lines[end..(end + QUOTE_CONTEXT).min(lines.len())].to_vec(),
    }
}

/// Format `threads` as markdown: by file and line, each under a heading with its id, quoted
/// context lines (with the target line marked `>`), and its comments.
pub(crate) fn threads_markdown(mut threads: Vec<MarkdownThread>) -> String {
    threads.sort_by_key(|entry| {
        let line = entry.thread.line.map(|(side, n)| (n, side == Side::Old));
        (entry.thread.path.clone(), line)
    });
    let mut out = String::new();
    for MarkdownThread {
        thread,
        old_side,
        recorded_line,
        quote,
    } in &threads
    {
        let old = if *old_side { " (old side)" } else { "" };
        let place = match (thread.line, recorded_line) {
            _ if thread.subject == Subject::Review => "Review".to_owned(),
            _ if thread.subject == Subject::Walkthrough => "Walkthrough".to_owned(),
            _ if thread.subject == Subject::File => format!("{} (file)", thread.path),
            (Some((_, n)), _) => match thread.start_line {
                Some(start) => format!("{}:{start}-{n}{old}", thread.path),
                None => format!("{}:{n}{old}", thread.path),
            },
            (None, Some(n)) => format!("{} (outdated: was line {n}{old})", thread.path),
            (None, None) => format!("{} (outdated)", thread.path),
        };
        let resolved = match (thread.resolved, thread.deleted_on_github) {
            (_, true) => ", deleted on GitHub",
            (true, false) => ", resolved",
            (false, false) => "",
        };
        out += &format!("\n## {place}\n\nThread id: {}{resolved}\n", thread.id);
        if !quote.text.is_empty() {
            out += "\n````\n";
            for line in &quote.before {
                out += &format!("  {line}\n");
            }
            for line in &quote.text {
                out += &format!("> {line}\n");
            }
            for line in &quote.after {
                out += &format!("  {line}\n");
            }
            out += "````\n";
        }
        for comment in &thread.comments {
            let bucket = match (comment.draft, comment.local_only) {
                (true, _) => "draft, ",
                (_, true) => "local-only, ",
                _ => "",
            };
            let unfinished = if comment.unfinished {
                "unfinished, "
            } else {
                ""
            };
            let time = comment.created_at.format("%Y-%m-%d %H:%M");
            out += &format!(
                "\n**{}** ({bucket}{unfinished}{time})\n\n{}\n",
                comment.agent.as_ref().unwrap_or(&comment.author),
                comment.body.trim_end()
            );
        }
    }
    out
}

/// Active messages agents are working on or queued waiting for an agent.
pub(crate) fn working_messages(messages: &[StoredMessage]) -> Vec<Working> {
    messages
        .iter()
        .filter(|message| message.done_at.is_none())
        .map(|message| Working {
            thread: message.thread.clone(),
            since: message.delivered_at.unwrap_or(message.created_at),
            delivered: message.delivered_at.is_some(),
            label: message.label.clone(),
            progress: message.progress.clone(),
        })
        .collect()
}

/// Record a live progress line for the latest active PR-wide message, or insert one if the agent
/// was invoked out-of-band (without `@`/`@@`).
pub(crate) fn set_pr_progress(
    messages: &mut Vec<StoredMessage>,
    label: &str,
    progress: &str,
    agent: Option<&str>,
) {
    let now = chrono::Local::now().fixed_offset();
    let trimmed = progress.trim();
    if let Some(msg) = messages
        .iter_mut()
        .rev()
        .find(|m| m.thread.is_none() && m.done_at.is_none())
    {
        msg.delivered_at.get_or_insert(now);
        msg.label.get_or_insert_with(|| label.to_owned());
        msg.progress = Some(trimmed.to_owned());
        return;
    }
    messages.push(StoredMessage {
        id: new_id(),
        body: String::new(),
        thread: None,
        to: agent.map(str::to_owned),
        commit: String::new(),
        merge_base: String::new(),
        created_at: now,
        delivered_at: Some(now),
        done_at: None,
        label: Some(label.to_owned()),
        progress: Some(trimmed.to_owned()),
    });
}

/// Mark all active PR-wide messages done (e.g. when a walkthrough chapter is saved).
pub(crate) fn finish_pr_messages(messages: &mut [StoredMessage]) {
    let now = chrono::Local::now().fixed_offset();
    for msg in messages
        .iter_mut()
        .filter(|m| m.thread.is_none() && m.done_at.is_none())
    {
        msg.done_at = Some(now);
    }
}

/// Mark `message_ids` as undelivered again (used if printing failed).
pub(crate) fn undeliver_messages(messages: &mut [StoredMessage], message_ids: &[&str]) {
    for message in messages {
        if message_ids.iter().any(|id| *id == message.id) {
            message.delivered_at = None;
        }
    }
}

/// Extract unique `@<name>` agent mentions from `text`, preserving order.
/// A mention starts with `@` at the beginning of `text` or after whitespace, followed by one or
/// more ASCII alphanumeric, `_`, or `-` characters.
pub(crate) fn parse_mentions(text: &str) -> Vec<String> {
    let mut mentions = Vec::new();
    for (_, _, name) in mention_spans(text) {
        if !mentions.iter().any(|m: &String| m == name) {
            mentions.push(name.to_owned());
        }
    }
    mentions
}

fn mention_spans(text: &str) -> Vec<(usize, usize, &str)> {
    let mut spans = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let at_word_start = i == 0 || bytes[i - 1].is_ascii_whitespace();
        if at_word_start && bytes[i] == b'@' {
            let start = i + 1;
            let mut end = start;
            while end < bytes.len()
                && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_' || bytes[end] == b'-')
            {
                end += 1;
            }
            if end > start {
                spans.push((i, end, &text[start..end]));
            }
            i = end;
        } else {
            i += 1;
        }
    }
    spans
}

/// Recipients for a message `body`: `vec![None]` when untargeted, a single `Some(name)` when one
/// agent is mentioned anywhere, or one `Some(name)` per unique mention when multiple agents are
/// mentioned — which is permitted only if every mention is at the beginning of `body`.
pub(crate) fn message_recipients(body: &str) -> Res<Vec<Option<String>>> {
    let spans = mention_spans(body);
    let mut unique = Vec::new();
    for (_, _, name) in &spans {
        if !unique.iter().any(|m: &String| m == name) {
            unique.push((*name).to_owned());
        }
    }
    if unique.is_empty() {
        return Ok(vec![None]);
    }
    if unique.len() > 1 {
        let bytes = body.as_bytes();
        let mut cursor = 0;
        for (start, end, _) in &spans {
            while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
                cursor += 1;
            }
            if *start != cursor {
                return Err(Error::Threads(
                    "Couldn't send the message: delta sends a copy of the whole message to every \
                     mentioned agent; to send to multiple agents, mention them all at the \
                     beginning of the message"
                        .to_owned(),
                ));
            }
            cursor = *end;
        }
    }
    Ok(unique.into_iter().map(Some).collect())
}

/// Whether a stored message directed to `to` should be claimed/completed by a listener with
/// `--agent` `agent`.
pub(crate) fn message_matches_listener(to: Option<&str>, agent: Option<&str>) -> bool {
    match to {
        None => true,
        Some(target) => agent == Some(target),
    }
}

/// Run `command`, `send-message-command`, in `dir`, with `{branch}` and `{agent}` filled in
/// (empty if none) and `message` on its stdin.
pub(crate) fn run_send_message_command_in(
    dir: &Path,
    branch: Option<&str>,
    agent: Option<&str>,
    command: &str,
    message: &str,
) -> Res<()> {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let failed = |why: String| {
        Error::Threads(format!(
            "Couldn't send the message: send-message-command {why}"
        ))
    };
    let branch_quoted = branch
        .map(|b| shell_words::quote(b).into_owned())
        .unwrap_or_default();
    let agent_quoted = agent
        .map(|a| shell_words::quote(a).into_owned())
        .unwrap_or_default();
    let command = command
        .replace("{branch}", &branch_quoted)
        .replace("{agent}", &agent_quoted);
    let mut child = Command::new("sh")
        .arg("-c")
        .arg(&command)
        .current_dir(dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| failed(format!("couldn't be run: {e}")))?;
    let mut stdin = child.stdin.take().expect("stdin is piped");
    // A command that doesn't read its stdin closes it.
    match stdin.write_all(message.as_bytes()) {
        Err(e) if e.kind() != io::ErrorKind::BrokenPipe => {
            return Err(failed(format!("couldn't be given the message: {e}")));
        }
        _ => drop(stdin),
    }
    let output = child
        .wait_with_output()
        .map_err(|e| failed(format!("couldn't be run: {e}")))?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    Err(failed(match stderr.trim() {
        "" => format!("failed ({})", output.status),
        stderr => format!("failed: {stderr}"),
    }))
}

/// Read JSON from `path`, returning `default()` when `path` does not exist.
pub(crate) fn read_json<T: DeserializeOwned>(path: &Path, default: impl FnOnce() -> T) -> Res<T> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(default()),
        Err(e) => {
            return Err(Error::Threads(format!(
                "Couldn't read {}: {e}",
                path.display()
            )));
        }
    };
    serde_json::from_str(&text)
        .map_err(|e| Error::Threads(format!("Couldn't read {}: {e}", path.display())))
}

/// Write `value` atomically to `path` via a temporary file beside it (caller must hold [`Lock`]).
pub(crate) fn write_json_locked<T: Serialize>(path: &Path, value: &T) -> Res<()> {
    let text = serde_json::to_string_pretty(value).expect("store value is JSON");
    let temporary = path.with_extension(format!("json.{}.tmp", std::process::id()));
    fs::write(&temporary, text + "\n")
        .map_err(|e| Error::Threads(format!("Couldn't write {}: {e}", path.display())))?;
    fs::rename(&temporary, path)
        .map_err(|e| Error::Threads(format!("Couldn't write {}: {e}", path.display())))
}

/// A lock file, held until dropped.
pub(crate) struct Lock(PathBuf);

impl Lock {
    pub(crate) fn acquire(path: &Path) -> Res<Self> {
        let start = Instant::now();
        loop {
            match fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(path)
            {
                Ok(_) => return Ok(Self(path.to_owned())),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists || being_removed(&e) => {
                    if start.elapsed() > LOCK_TIMEOUT {
                        return Err(Error::Threads(format!(
                            "Couldn't write threads: {} has been there for over {}s. \
                             Remove it if no delta tui is writing",
                            path.display(),
                            LOCK_TIMEOUT.as_secs()
                        )));
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(e) => {
                    return Err(Error::Threads(format!(
                        "Couldn't lock {}: {e}",
                        path.display()
                    )));
                }
            }
        }
    }
}

/// Whether `e`, from creating a lock file, is Windows refusing to create it while another writer
/// is still removing it, which it says is access denied: the lock is held until it is removed.
fn being_removed(e: &io::Error) -> bool {
    cfg!(windows) && e.kind() == io::ErrorKind::PermissionDenied
}

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}
