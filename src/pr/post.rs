//! Syncing a local PR with GitHub: its draft comments are posted into the user's pending review
//! there, so that a review written locally, by the user or by an agent, can be revised and then
//! shared, and GitHub's reviews are copied into the local PR.

use super::{
    Place, Subject,
    github::{GitHub, GitHubBackend, GitHubPr, PrState},
    local::{LocalBackend, Purpose, UNPUSHABLE},
    remote::{self, Change, Consent},
};
use crate::{Res, error::Error};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

/// The title and body of a draft PR to create when the branch has none on GitHub.
pub(crate) struct CreatePr {
    pub title: String,
    pub body: String,
}

/// What [`sync`] did.
pub(crate) enum Synced {
    /// It posted draft comments into the user's pending review on the PR at `url`, and fetched.
    Posted {
        url: String,
        state: PrState,
        threads: usize,
        replies: usize,
        moved: Moved,
        /// How many draft threads it made local-only, as GitHub can't take them.
        kept_local: usize,
    },
    /// There were no draft comments to post, so it only fetched from the PR at `url`.
    Fetched {
        url: String,
        state: PrState,
        kept_local: usize,
    },
    /// It created a draft PR at `url`, with no draft comments to post.
    Created { url: String, kept_local: usize },
}

/// The draft threads sync moved with their lines, as they were written before the PR changed.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Moved {
    pub threads: usize,
    /// How many of them were moved onto their files, as their lines had gone.
    pub to_file: usize,
}

/// What to say of `kept` draft threads made local-only, as GitHub can't take them.
fn kept_note(kept: usize) -> String {
    match kept {
        0 => String::new(),
        1 => format!(" 1 thread kept local-only: {UNPUSHABLE}."),
        n => format!(" {n} threads kept local-only: {UNPUSHABLE}."),
    }
}

/// What to say of the PR being `state`: nothing while it is open. Drafts may have been written
/// before it was merged or closed.
fn state_note(state: PrState) -> &'static str {
    match state {
        PrState::Open => "",
        PrState::Merged => " The PR is merged.",
        PrState::Closed => " The PR is closed.",
    }
}

/// `n` of `one`, or of `many` when `n` isn't 1.
fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

impl Synced {
    /// What to tell the user.
    pub fn summary(&self) -> String {
        match self {
            Synced::Posted {
                url,
                state,
                threads,
                replies,
                moved,
                kept_local,
            } => {
                let posted: Vec<String> = [
                    (*threads, plural(*threads, "thread", "threads")),
                    (*replies, plural(*replies, "reply", "replies")),
                ]
                .into_iter()
                .filter(|(n, _)| *n > 0)
                .map(|(_, said)| said)
                .collect();
                let mut summary = format!(
                    "Posted {} to your pending review on {url}.",
                    posted.join(" and ")
                );
                if moved.threads > 0 {
                    let lines = if moved.threads == 1 {
                        "its line"
                    } else {
                        "their lines"
                    };
                    summary += &format!(
                        " {} moved with {lines} after the PR changed",
                        plural(moved.threads, "thread", "threads")
                    );
                    if moved.to_file > 0 {
                        let file = if moved.to_file == 1 {
                            "its file"
                        } else {
                            "their files"
                        };
                        summary += &format!(", {} onto {file}", moved.to_file);
                    }
                    summary += ".";
                }
                summary + state_note(*state) + &kept_note(*kept_local)
            }
            Synced::Fetched {
                url,
                state,
                kept_local,
            } => {
                format!("No draft comments to post. Fetched reviews from {url}.")
                    + state_note(*state)
                    + &kept_note(*kept_local)
            }
            Synced::Created { url, kept_local } => {
                format!("Created draft PR {url}.") + &kept_note(*kept_local)
            }
        }
    }
}

/// Refuse to post while a draft reply is in a thread whose first comment is local-only, since a
/// reply can't reach GitHub before its thread.
fn refuse_blocked_replies(local: &LocalBackend) -> Res<()> {
    let blocked = local.blocked_replies()?;
    if blocked.is_empty() {
        return Ok(());
    }
    Err(Error::Gh(format!(
        "Couldn't post: these draft replies are in threads whose first comment is local-only: \
         \"{}\". Move each thread's first comment to the draft review, or the reply to local-only",
        blocked.join("\", \"")
    )))
}

/// Sync `local`'s PR with GitHub. Its draft comments, an agent's included, are posted into the
/// user's pending review on GitHub, which is started if they have none, and then the PR's reviews
/// are fetched; with no draft comments, they are only fetched.
///
/// Sync never pushes or pulls: the branch must be where GitHub has it, and otherwise sync says
/// which command makes them agree (see [`LocalBackend::compare_with_github`]). Draft threads
/// written before the PR changed are not posted: they are moved with their lines, for the user to
/// check, and posted at the next sync. A branch with no PR on GitHub gets a draft PR only if
/// `create_pr`.
/// Local-only comments are never posted. Nothing is posted while a draft reply's thread has been
/// deleted on GitHub, or starts with a local-only comment. If posting stops part way, as when the
/// network fails, each comment posted is recorded as it is, so that syncing again posts the rest
/// into the same pending review, the only one the user can have; one GitHub added but whose reply
/// was lost is found among the user's comments, even once they have submitted it, and not posted
/// again. Each thread's first comment is posted before its replies.
pub(crate) fn sync(
    local: &LocalBackend,
    github: Arc<dyn GitHub>,
    create_pr: Option<&CreatePr>,
) -> Res<Synced> {
    let Some(pr) = github.pr_for_branch(local.head())? else {
        refuse_blocked_replies(local)?;
        let kept_local = keep_unpushable_local(local, github.as_ref(), None, &local.to_post()?)?;
        let to_post = local.to_post()?;
        let Some(new_pr) = create_pr else {
            if to_post.is_empty() {
                return Err(Error::Gh(format!(
                    "Nothing to sync: there are no draft comments{}, and {} has no PR on GitHub",
                    kept_note(kept_local),
                    local.head()
                )));
            }
            return Err(Error::Gh(format!(
                "Couldn't post: {} has no GitHub PR, and creating one wasn't asked for",
                local.head()
            )));
        };
        let title = new_pr.title.trim();
        if title.is_empty() {
            return Err(Error::Gh(
                "Couldn't create a PR: title can't be empty".to_owned(),
            ));
        }
        local
            .compare_with_github(None, Purpose::Post)
            .map_err(couldnt_sync)?;
        // The user asked for it, as create_pr says.
        let change = Change::CreatePr {
            head: local.head(),
            base: local.base(),
            title,
            body: &new_pr.body,
        };
        let pr = remote::write(github.as_ref(), change, Consent::Publish)?.pr()?;
        // A PR linked is one fetched from, whose Viewed checkboxes are known, even if posting
        // stops part way.
        local.record_link(&pr)?;
        local.fetch(&GitHubBackend {
            github: Arc::clone(&github),
            pr: pr.clone(),
        })?;
        if to_post.is_empty() {
            return Ok(Synced::Created {
                url: pr.url,
                kept_local,
            });
        }
        return post(local, github, pr, to_post, Moved::default(), kept_local);
    };
    local
        .compare_with_github(Some(&pr), Purpose::Post)
        .map_err(couldnt_sync)?;
    local.record_link(&pr)?;
    local.fetch(&GitHubBackend {
        github: Arc::clone(&github),
        pr: pr.clone(),
    })?;
    let orphans = local.orphaned_replies()?;
    if !orphans.is_empty() {
        return Err(Error::Gh(format!(
            "Couldn't post: the threads of these draft replies were deleted on GitHub: \"{}\". \
             Delete them, or write them as new comments",
            orphans.join("\", \"")
        )));
    }
    refuse_blocked_replies(local)?;
    // Drafts written before the PR changed are moved with their lines, as the PR's screen shows
    // them, and posted there: one whose line has gone is posted on its file, quoting the line.
    let stale = local.stale_drafts()?;
    let moved = Moved {
        threads: stale.len(),
        to_file: match stale.is_empty() {
            true => 0,
            false => local.move_drafts(&stale)?,
        },
    };
    let kept_local = keep_unpushable_local(local, github.as_ref(), Some(&pr), &local.to_post()?)?;
    let to_post = local.to_post()?;
    if to_post.is_empty() {
        return Ok(Synced::Fetched {
            url: pr.url,
            state: pr.state,
            kept_local,
        });
    }
    post(local, github, pr, to_post, moved, kept_local)
}

/// Post `to_post` into the user's pending review on `pr`, which is started if they have none and
/// a comment is to be added, and then fetch the PR's reviews.
fn post(
    local: &LocalBackend,
    github: Arc<dyn GitHub>,
    pr: GitHubPr,
    to_post: Vec<super::local::PostComment>,
    moved: Moved,
    kept_local: usize,
) -> Res<Synced> {
    local.record_link(&pr)?;
    // Started only when a comment is to be added to it, as every one may be on GitHub already.
    let mut review = github.pending_review(&pr)?;
    // What an earlier attempt that didn't finish may have added, though gitu never heard back.
    let mut added = if to_post.iter().any(|c| c.posting_since.is_some()) {
        my_comments(github.as_ref(), &pr)?
    } else {
        vec![]
    };
    let (mut threads, mut replies) = (0, 0);
    let mut started: HashMap<String, String> = HashMap::new();
    for comment in to_post {
        let found = |at: &At, added: &mut Vec<Added>| {
            comment
                .posting_since
                .and_then(|since| take_added(added, at, &comment.body, since))
        };
        if let Some(place) = comment.starts {
            let at = At::Thread {
                path: comment.path.clone(),
                place,
            };
            let first = match found(&at, &mut added) {
                Some(added) => added,
                None => {
                    local.mark_posting(&comment.id)?;
                    let change = Change::AddThread {
                        review: &pending_review(github.as_ref(), &pr, &mut review)?,
                        path: &comment.path,
                        place,
                        body: &comment.body,
                    };
                    remote::write(github.as_ref(), change, Consent::Private)?.id()?
                }
            };
            local.mark_posted(&comment.id, Some(&first))?;
            started.insert(comment.thread.clone(), first);
            threads += 1;
        } else {
            let first = started
                .get(&comment.thread)
                .or(comment.reply_to.as_ref())
                .ok_or_else(|| {
                    Error::Gh("Couldn't post a reply: its thread is not on GitHub".to_owned())
                })?
                .clone();
            let at = At::Reply { to: first.clone() };
            if found(&at, &mut added).is_none() {
                local.mark_posting(&comment.id)?;
                let change = Change::AddReply {
                    review: &pending_review(github.as_ref(), &pr, &mut review)?,
                    to: &first,
                    body: &comment.body,
                };
                remote::write(github.as_ref(), change, Consent::Private)?;
            }
            local.mark_posted(&comment.id, None)?;
            replies += 1;
        }
    }
    let (url, state) = (pr.url.clone(), pr.state);
    local.fetch(&GitHubBackend { github, pr })?;
    Ok(Synced::Posted {
        url,
        state,
        threads,
        replies,
        moved,
        kept_local,
    })
}

/// How much earlier than the attempt that posted it GitHub may say a comment was made, as this
/// machine's clock and GitHub's differ.
const CLOCK_SKEW: chrono::TimeDelta = chrono::TimeDelta::minutes(5);

/// The id of the user's pending review on `pr`: `review`, or one started if they have none.
fn pending_review(github: &dyn GitHub, pr: &GitHubPr, review: &mut Option<String>) -> Res<String> {
    if let Some(id) = review {
        return Ok(id.clone());
    }
    let id = remote::write(github, Change::StartReview { pr }, Consent::Private)?.id()?;
    *review = Some(id.clone());
    Ok(id)
}

/// A comment of the user's on GitHub, as an attempt to post a draft comment that didn't finish
/// may have added it.
struct Added {
    id: String,
    at: At,
    body: String,
    created_at: chrono::DateTime<chrono::FixedOffset>,
}

/// Where a comment is on GitHub: starting a thread at a place on a file, or replying to a
/// thread's first comment.
#[derive(PartialEq)]
enum At {
    Thread { path: String, place: Place },
    Reply { to: String },
}

/// The user's comments on `pr`, in their pending review or in one they have submitted since an
/// attempt added them.
fn my_comments(github: &dyn GitHub, pr: &GitHubPr) -> Res<Vec<Added>> {
    let mine: HashSet<String> = github
        .reviews(pr)?
        .into_iter()
        .filter(|review| review.mine)
        .flat_map(|review| review.comments)
        .collect();
    let mut added = vec![];
    for thread in github.threads(pr)? {
        let place = match (thread.subject, thread.line) {
            (Subject::File, _) => Some(Place::File),
            (Subject::Review | Subject::Walkthrough, _) => None,
            (Subject::Line, Some((side, line))) => Some(Place::Line(side, line)),
            // Outdated: not one just added, which is on a line of the PR's head.
            (Subject::Line, None) => None,
        };
        let Some(first) = thread.comments.first().map(|c| c.id.clone()) else {
            continue;
        };
        for (i, comment) in thread.comments.into_iter().enumerate() {
            if !mine.contains(&comment.id) {
                continue;
            }
            let at = match (i, place) {
                (0, Some(place)) => At::Thread {
                    path: thread.path.clone(),
                    place,
                },
                (0, None) => continue,
                _ => At::Reply { to: first.clone() },
            };
            added.push(Added {
                id: comment.id,
                at,
                body: comment.body,
                created_at: comment.created_at,
            });
        }
    }
    Ok(added)
}

/// The id of the comment in `added` that an attempt begun at `since` added at `at` saying
/// `body`, if there is one, taken from `added` so that each is found once.
fn take_added(
    added: &mut Vec<Added>,
    at: &At,
    body: &str,
    since: chrono::DateTime<chrono::FixedOffset>,
) -> Option<String> {
    let i = find_added(added, at, body, since)?;
    Some(added.remove(i).id)
}

/// Where in `added` the comment `body`, which an attempt began posting at `since` at `at`, is.
fn find_added(
    added: &[Added],
    at: &At,
    body: &str,
    since: chrono::DateTime<chrono::FixedOffset>,
) -> Option<usize> {
    added.iter().position(|a| {
        a.at == *at && a.body.trim_end() == body.trim_end() && a.created_at >= since - CLOCK_SKEW
    })
}

/// Make the draft comments of `to_post` whose threads GitHub can't take, as their lines aren't in
/// its diff of the PR, local-only, and say how many threads they are in. A thread a sync stopped
/// while starting on GitHub that `pr` has is left to be found there as the rest are posted (see
/// [`post`]); one `pr` doesn't have, or with no PR, is not on GitHub, and is no longer taken to be
/// being posted.
fn keep_unpushable_local(
    local: &LocalBackend,
    github: &dyn GitHub,
    pr: Option<&GitHubPr>,
    to_post: &[super::local::PostComment],
) -> Res<usize> {
    let mut threads = HashSet::new();
    let mut added: Option<Vec<Added>> = None;
    for comment in to_post {
        let Some(Place::Line(side, line)) = comment.starts else {
            continue;
        };
        if local.in_diff(&comment.path, (side, line))? {
            continue;
        }
        if let (Some(since), Some(pr)) = (comment.posting_since, pr) {
            let added = match &mut added {
                Some(added) => added,
                None => added.insert(my_comments(github, pr)?),
            };
            let at = At::Thread {
                path: comment.path.clone(),
                place: Place::Line(side, line),
            };
            if find_added(added, &at, &comment.body, since).is_some() {
                continue;
            }
        }
        threads.insert(comment.thread.clone());
    }
    for comment in to_post.iter().filter(|c| threads.contains(&c.thread)) {
        if comment.posting_since.is_some() {
            local.unmark_posting(&comment.id)?;
        }
        local.move_comment(&comment.id, true)?;
    }
    Ok(threads.len())
}

fn couldnt_sync(e: Error) -> Error {
    Error::Gh(format!("Couldn't sync: {e}"))
}
