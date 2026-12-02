//! What delta requires of the branch here against what GitHub has of it, and what it says when
//! the branch falls short.
//!
//! delta requires the branch here to contain every commit GitHub has of it, and, to post to
//! GitHub, nothing more. What GitHub has of the branch is its PR's head, or else the branch on
//! GitHub.
//!
//! delta never pushes or pulls. When the branch falls short, it says what it requires and how the
//! branch stands, and suggests a command only where git refuses to do harm if the command is not
//! what the user wants: a fetch, a push that isn't forced, or a pull that only fast-forwards.

use super::github::PrState;
use std::fmt;

/// Why delta compares the branch with GitHub, which says what it requires.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Purpose {
    /// To review the PR: the branch may have commits GitHub doesn't, as while they are being
    /// written, but must have GitHub's.
    Review,
    /// To post to the PR on GitHub, or create it: the branch must be where GitHub has it.
    Post,
}

/// What GitHub has of the branch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Theirs {
    /// The branch's PR, by its number and state.
    Pr(u64, PrState),
    /// The branch itself, which has no PR.
    Branch,
}

/// How two diverged branches' bases compare, when a base branch is known.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BaseRelation {
    /// The local branch is based on a newer commit of `base` than the other branch.
    OursNewer,
    /// The other branch is based on a newer commit of `base` than the local branch.
    TheirsNewer,
    /// Both branches share the same base commit, or no base branch applies.
    Same,
}

/// How two diverged branches stand relative to each other and their base branch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Divergence {
    /// Where the two branches last had a commit in common.
    pub since: String,
    /// How the two branches' bases compare.
    pub base_relation: BaseRelation,
    /// Commits on the local branch (since its base when `base_relation` is
    /// `OursNewer` or `TheirsNewer`, else since `since`).
    pub ours: usize,
    /// Commits on the other branch (same range rule as `ours`).
    pub theirs: usize,
    /// How many of `theirs` make the same changes (by patch id) as one of `ours`.
    pub same: usize,
}

impl Divergence {
    /// Compare two diverged tips `ours` and `theirs`, relative to `base` if one applies.
    /// Returns `Ok(None)` when `ours` and `theirs` have no commit in common.
    pub(crate) fn between(
        repo: &git2::Repository,
        ours: git2::Oid,
        theirs: git2::Oid,
        base: Option<git2::Oid>,
    ) -> Result<Option<Self>, git2::Error> {
        let since = match repo.merge_base(ours, theirs) {
            Ok(since) => since,
            Err(e) if e.code() == git2::ErrorCode::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        let (base_relation, ours_from, theirs_from) = match base {
            Some(base_tip) if ours != base_tip && theirs != base_tip => {
                match (
                    repo.merge_base(ours, base_tip),
                    repo.merge_base(theirs, base_tip),
                ) {
                    (Ok(ob), Ok(tb)) if ob != ours && tb != theirs && ob != tb => {
                        if repo.graph_descendant_of(ob, tb)? {
                            (BaseRelation::OursNewer, ob, tb)
                        } else if repo.graph_descendant_of(tb, ob)? {
                            (BaseRelation::TheirsNewer, ob, tb)
                        } else {
                            (BaseRelation::Same, since, since)
                        }
                    }
                    _ => (BaseRelation::Same, since, since),
                }
            }
            _ => (BaseRelation::Same, since, since),
        };
        let ours_count = count_commits(repo, ours, ours_from)?;
        let theirs_count = count_commits(repo, theirs, theirs_from)?;
        let same = same_changes(repo, ours_from, ours, theirs_from, theirs)?;
        Ok(Some(Self {
            since: since.to_string(),
            base_relation,
            ours: ours_count,
            theirs: theirs_count,
            same,
        }))
    }

    /// Plain description of the divergence, using `ours_name` (lowercase, e.g. `"your branch"`),
    /// `theirs_name` (e.g. `"GitHub's merged PR #7"` or `"origin/feature"`), and `theirs_short`
    /// (e.g. `"GitHub's PR"` or `"origin/feature"`).
    pub(crate) fn describe(
        &self,
        ours_name: &str,
        theirs_name: &str,
        theirs_short: &str,
        base_name: Option<&str>,
    ) -> String {
        let ours_cap = capitalize_first(ours_name);
        let (ours, theirs, same) = (self.ours, self.theirs, self.same);
        match (self.base_relation, base_name) {
            (BaseRelation::OursNewer, Some(base)) => {
                if same == theirs && theirs > 0 {
                    let commits = if ours == theirs {
                        format!("same {}", count(ours))
                    } else if theirs == 1 {
                        format!("{} here, including the 1 from {theirs_short}", count(ours))
                    } else {
                        format!(
                            "{} here, including all {theirs} from {theirs_short}",
                            count(ours)
                        )
                    };
                    format!(
                        "{ours_cap} is on a newer {base} than {theirs_name} ({commits}) — likely \
                         rebased locally and not yet pushed"
                    )
                } else if same > 0 {
                    format!(
                        "{ours_cap} is on a newer {base} than {theirs_name} ({} here vs {theirs} \
                         there; {same} match)",
                        count(ours)
                    )
                } else {
                    format!(
                        "{ours_cap} is on a newer {base} than {theirs_name} ({} here vs {theirs} \
                         there)",
                        count(ours)
                    )
                }
            }
            (BaseRelation::TheirsNewer, Some(base)) => {
                if same == theirs && theirs > 0 {
                    let commits = if ours == theirs {
                        format!("same {}", count(theirs))
                    } else if theirs == 1 {
                        format!("1 commit there, matching a change in your {ours}")
                    } else {
                        format!(
                            "{} there, all matching changes in your {ours}",
                            count(theirs)
                        )
                    };
                    format!(
                        "{theirs_name} is on a newer {base} than {ours_name} ({commits}) — \
                         {theirs_short} was likely rebased onto {base}"
                    )
                } else if same > 0 {
                    format!(
                        "{theirs_name} is on a newer {base} than {ours_name} ({} there vs {ours} \
                         here; {same} match)",
                        count(theirs)
                    )
                } else {
                    format!(
                        "{theirs_name} is on a newer {base} than {ours_name} ({} there vs {ours} \
                         here)",
                        count(theirs)
                    )
                }
            }
            _ => {
                let tail = if same > 0 {
                    let verb = if same == 1 { "makes" } else { "make" };
                    format!(
                        "{} here vs {theirs} there; {same} {verb} the same changes, as after \
                         amending or rebasing",
                        count(ours)
                    )
                } else {
                    format!("{} here vs {theirs} there", count(ours))
                };
                format!(
                    "{ours_cap} and {theirs_name} diverged after {} ({tail})",
                    short(&self.since)
                )
            }
        }
    }
}

/// Each way the branch here can fall short of what delta requires.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Shortfall {
    /// GitHub's, as `what` says, is at `commit`, which this repository doesn't have, so how the
    /// branch stands can't be told.
    NotHere { what: String, commit: String },
    /// To post: the branch has `commits` that GitHub's doesn't.
    Ahead { commits: usize },
    /// GitHub's has `commits` that the branch doesn't.
    Behind { commits: usize },
    /// Each has commits the other doesn't.
    Diverged(Divergence),
    /// To post: GitHub has no branch of this name.
    NotOnGitHub,
    /// To create a PR: the branch has commits of its base, `commits`, that GitHub's base branch
    /// doesn't, which GitHub would show as the PR's.
    BaseNotOnGitHub { commits: Vec<String> },
    /// To create a PR: GitHub's base branch has commits that the base here doesn't.
    BaseBehind,
}

/// A shortfall of the branch `branch`, with what it is said in terms of.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OutOfStep {
    pub shortfall: Shortfall,
    pub purpose: Purpose,
    pub theirs: Theirs,
    pub branch: String,
    /// The branch's base branch, as the PR is into it.
    pub base: String,
    /// The remote that commands push to and fetch from.
    pub remote: String,
}

impl OutOfStep {
    /// What is wrong with the local branch.
    pub fn problem(&self) -> String {
        let (branch, base) = (&self.branch, &self.base);
        let theirs = self.theirs();
        match &self.shortfall {
            Shortfall::NotHere { what, commit } => format!(
                "Your local repository doesn't have commit {}, which {what} is on",
                short(commit)
            ),
            Shortfall::Ahead { commits } => format!(
                "Your local branch {branch} has {} that {theirs} doesn't",
                count(*commits)
            ),
            Shortfall::Behind { commits } => format!(
                "Your local branch {branch} is {} behind {theirs}",
                count(*commits)
            ),
            Shortfall::Diverged(divergence) => divergence.describe(
                &format!("your local branch {branch}"),
                &theirs,
                self.theirs_short(),
                Some(base),
            ),
            Shortfall::NotOnGitHub => format!("Your local branch {branch} is not on GitHub"),
            Shortfall::BaseNotOnGitHub { commits } => format!(
                "Your local branch {branch} has {} from {base} that GitHub's {base} doesn't: {}",
                count(commits.len()),
                commits.join(", ")
            ),
            Shortfall::BaseBehind => {
                format!("Your local {base} is missing commits that GitHub's {base} has")
            }
        }
    }

    /// What delta requires of the local branch, for what is being done.
    pub fn requirement(&self) -> String {
        let base = &self.base;
        match (&self.shortfall, self.purpose) {
            (Shortfall::BaseNotOnGitHub { .. }, _) => format!(
                "To create a PR on GitHub, the commits your branch has from {base} must be on \
                 GitHub's {base}, or GitHub would show them in the PR"
            ),
            (Shortfall::BaseBehind, _) => format!(
                "To create a PR on GitHub, your local {base} must contain every commit of \
                 GitHub's {base}"
            ),
            (_, Purpose::Post) => "To sync a PR to GitHub, your local branch must be on exactly \
                                  the same commit as the remote branch"
                .to_owned(),
            (_, Purpose::Review) => "To review a PR, your local branch must contain every \
                                     commit of the remote branch"
                .to_owned(),
        }
    }

    /// A command that meets the requirement, where one can do no harm if it is not what the user
    /// wants: git refuses a push that isn't a fast-forward, and a pull that only fast-forwards,
    /// rather than overwrite anything. Where the user has to judge what to do, as with a branch
    /// rewritten or a base branch with commits GitHub's doesn't have, there is none.
    pub fn command(&self) -> Option<String> {
        let (branch, remote) = (&self.branch, &self.remote);
        match &self.shortfall {
            Shortfall::NotHere { .. } | Shortfall::BaseBehind => {
                Some(format!("git fetch {remote}"))
            }
            Shortfall::Ahead { .. } => Some(format!("git push {remote} {branch}")),
            Shortfall::Behind { .. } => Some(match self.theirs {
                Theirs::Pr(number, _) => format!("gh pr checkout {number}"),
                Theirs::Branch => format!("git pull --ff-only {remote} {branch}"),
            }),
            Shortfall::NotOnGitHub => Some(format!("git push -u {remote} {branch}")),
            Shortfall::Diverged(_) | Shortfall::BaseNotOnGitHub { .. } => None,
        }
    }

    fn theirs(&self) -> String {
        match self.theirs {
            Theirs::Pr(number, PrState::Open) => format!("GitHub's PR #{number}"),
            Theirs::Pr(number, PrState::Merged) => format!("GitHub's merged PR #{number}"),
            Theirs::Pr(number, PrState::Closed) => format!("GitHub's closed PR #{number}"),
            Theirs::Branch => format!("GitHub's {}", self.branch),
        }
    }

    fn theirs_short(&self) -> &'static str {
        match self.theirs {
            Theirs::Pr(..) => "GitHub's PR",
            Theirs::Branch => "GitHub's branch",
        }
    }
}

impl fmt::Display for OutOfStep {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (self.purpose, self.theirs, &self.shortfall) {
            (
                Purpose::Review,
                Theirs::Pr(number, PrState::Merged),
                Shortfall::Behind { .. } | Shortfall::Diverged(_),
            ) => {
                write!(
                    f,
                    "PR #{number} is already merged; your local branch {} hasn't been updated.",
                    self.branch
                )?;
            }
            (
                Purpose::Review,
                Theirs::Pr(number, PrState::Closed),
                Shortfall::Behind { .. } | Shortfall::Diverged(_),
            ) => {
                write!(
                    f,
                    "PR #{number} is closed; your local branch {} hasn't been updated.",
                    self.branch
                )?;
            }
            // Reviewing a branch behind GitHub's is the user's call: delta only says so, and how
            // to bring GitHub's commits in.
            (Purpose::Review, _, Shortfall::Behind { commits }) => {
                write!(f, "{}.", self.problem())?;
                if let Some(command) = self.command() {
                    let them = if *commits == 1 { "it" } else { "them" };
                    write!(f, " To bring {them} in: {command}.")?;
                }
            }
            (Purpose::Review, _, Shortfall::Diverged(_)) => write!(f, "{}.", self.problem())?,
            _ => {
                write!(f, "{}. {}.", self.problem(), self.requirement())?;
                if let Some(command) = self.command() {
                    write!(f, " To get there: {command}")?;
                }
            }
        }
        Ok(())
    }
}

impl OutOfStep {
    /// Whether the user can go on despite it, having been told: reviewing a branch behind
    /// GitHub's, or diverged from it.
    pub fn can_go_on(&self) -> bool {
        self.purpose == Purpose::Review
            && matches!(
                self.shortfall,
                Shortfall::Behind { .. } | Shortfall::Diverged(_)
            )
    }
}

/// How many commits `from` has that `since` doesn't.
fn count_commits(
    repo: &git2::Repository,
    from: git2::Oid,
    since: git2::Oid,
) -> Result<usize, git2::Error> {
    let mut walk = repo.revwalk()?;
    walk.push(from)?;
    walk.hide(since)?;
    walk.try_fold(0, |n, oid| oid.map(|_| n + 1))
}

/// How many of the commits in `theirs_from..theirs` make the same changes as one of those in
/// `ours_from..ours`, by their patch ids, as `git cherry` compares them. A merge has none.
fn same_changes(
    repo: &git2::Repository,
    ours_from: git2::Oid,
    ours: git2::Oid,
    theirs_from: git2::Oid,
    theirs: git2::Oid,
) -> Result<usize, git2::Error> {
    let patch_ids = |from: git2::Oid, tip: git2::Oid| -> Result<Vec<git2::Oid>, git2::Error> {
        let mut walk = repo.revwalk()?;
        walk.push(tip)?;
        walk.hide(from)?;
        let mut ids = vec![];
        for oid in walk {
            let commit = repo.find_commit(oid?)?;
            if commit.parent_count() != 1 {
                continue;
            }
            let parent = commit.parent(0)?.tree()?;
            let diff = repo.diff_tree_to_tree(Some(&parent), Some(&commit.tree()?), None)?;
            ids.push(diff.patchid(None)?);
        }
        Ok(ids)
    };
    let ours: std::collections::HashSet<git2::Oid> =
        patch_ids(ours_from, ours)?.into_iter().collect();
    Ok(patch_ids(theirs_from, theirs)?
        .iter()
        .filter(|id| ours.contains(id))
        .count())
}

fn capitalize_first(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

/// `n` commits, in words.
fn count(n: usize) -> String {
    match n {
        1 => "1 commit".to_owned(),
        n => format!("{n} commits"),
    }
}

fn short(oid: &str) -> &str {
    &oid[..oid.len().min(7)]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn out_of_step(shortfall: Shortfall, theirs: Theirs) -> OutOfStep {
        OutOfStep {
            shortfall,
            purpose: Purpose::Post,
            theirs,
            branch: "feature".to_owned(),
            base: "main".to_owned(),
            remote: "origin".to_owned(),
        }
    }

    /// Which shortfalls a command is suggested for: only those where git refuses to do harm.
    #[test]
    fn a_command_is_suggested_only_where_it_can_do_no_harm() {
        let pr = Theirs::Pr(7, PrState::Open);
        let cases = [
            (
                Shortfall::NotHere {
                    what: "GitHub's PR #7".to_owned(),
                    commit: "1234567890".to_owned(),
                },
                pr,
                Some("git fetch origin"),
            ),
            (
                Shortfall::Ahead { commits: 1 },
                pr,
                Some("git push origin feature"),
            ),
            (
                Shortfall::Behind { commits: 1 },
                pr,
                Some("gh pr checkout 7"),
            ),
            (
                Shortfall::Behind { commits: 1 },
                Theirs::Branch,
                Some("git pull --ff-only origin feature"),
            ),
            (
                Shortfall::Diverged(Divergence {
                    since: "abc1234".to_owned(),
                    base_relation: BaseRelation::Same,
                    ours: 1,
                    theirs: 1,
                    same: 0,
                }),
                pr,
                None,
            ),
            (
                Shortfall::NotOnGitHub,
                Theirs::Branch,
                Some("git push -u origin feature"),
            ),
            (
                Shortfall::BaseNotOnGitHub {
                    commits: vec!["d576095".to_owned()],
                },
                Theirs::Branch,
                None,
            ),
            (
                Shortfall::BaseBehind,
                Theirs::Branch,
                Some("git fetch origin"),
            ),
        ];
        for (shortfall, theirs, command) in cases {
            let out_of_step = out_of_step(shortfall, theirs);
            assert_eq!(out_of_step.command().as_deref(), command, "{out_of_step}");
        }
    }

    #[test]
    fn divergence_messages_distinguish_rebase_direction_and_pr_state() {
        let review = |divergence, state| {
            OutOfStep {
                shortfall: Shortfall::Diverged(divergence),
                purpose: Purpose::Review,
                theirs: Theirs::Pr(2377, state),
                branch: "shrink".to_owned(),
                base: "main".to_owned(),
                remote: "origin".to_owned(),
            }
            .to_string()
        };

        assert_eq!(
            review(
                Divergence {
                    since: "f3befc7".to_owned(),
                    base_relation: BaseRelation::TheirsNewer,
                    ours: 5,
                    theirs: 2,
                    same: 2,
                },
                PrState::Open,
            ),
            "GitHub's PR #2377 is on a newer main than your local branch shrink (2 commits there, \
             all matching changes in your 5) — GitHub's PR was likely rebased onto main."
        );

        assert_eq!(
            review(
                Divergence {
                    since: "f3befc7".to_owned(),
                    base_relation: BaseRelation::TheirsNewer,
                    ours: 5,
                    theirs: 2,
                    same: 2,
                },
                PrState::Merged,
            ),
            "PR #2377 is already merged; your local branch shrink hasn't been updated."
        );

        assert_eq!(
            review(
                Divergence {
                    since: "f3befc7".to_owned(),
                    base_relation: BaseRelation::OursNewer,
                    ours: 2,
                    theirs: 2,
                    same: 2,
                },
                PrState::Open,
            ),
            "Your local branch shrink is on a newer main than GitHub's PR #2377 (same 2 commits) \
             — likely rebased locally and not yet pushed."
        );

        assert_eq!(
            review(
                Divergence {
                    since: "f3befc7".to_owned(),
                    base_relation: BaseRelation::Same,
                    ours: 1,
                    theirs: 1,
                    same: 1,
                },
                PrState::Closed,
            ),
            "PR #2377 is closed; your local branch shrink hasn't been updated."
        );
    }
}
