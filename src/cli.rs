use std::{ffi::OsString, path::PathBuf};

use clap::{FromArgMatches, Parser, Subcommand, error::ErrorKind};

#[derive(Default, Debug, Parser)]
#[command(name = "gitu")]
#[command(flatten_help = true)]
pub struct Args {
    #[command(subcommand)]
    pub command: Option<Commands>,

    /// Open a file directly in the file view.
    pub file: Option<PathBuf>,

    /// Project root directory for workspace threads when opening a file outside a git repository.
    #[clap(long)]
    pub root: Option<PathBuf>,

    /// Send keys on startup (eg: `gitu -k ll`).
    ///     It is possible to send:
    ///     - single char-keys: a, b, c, ...
    ///     - special keys: <backspace>, <enter>, <up>, <tab>, <delete>, <esc>, ...
    ///     - modifiers: <ctrl+a>, <ctrl+shift+alt+a>, <shift+delete>
    #[clap(short, long, verbatim_doc_comment)]
    pub keys: Option<String>,

    /// Print one frame and exit. Useful for debugging.
    #[clap(long, action)]
    pub print: bool,

    /// Paging a patch piped to gitu, as git's pager, print it and exit if it
    /// fits on one screen, as less's --quit-if-one-screen.
    #[clap(long, action)]
    pub quit_if_one_screen: bool,

    /// Enable logging to 'delta-tui.log'
    #[clap(long, action)]
    pub log: bool,

    /// Show external command output in the message area.
    #[clap(long, action)]
    pub debug: bool,

    #[clap(long, action)]
    /// Print version
    pub version: bool,

    /// Print instructions for an AI agent on using delta to review code with a person, as a
    /// skill: markdown with YAML front matter, which can be saved as a SKILL.md.
    #[clap(long, action, hide = true)]
    pub agent_instructions: bool,

    /// Print a diagram of the states a PR's reviews go through, locally and on GitHub, in the
    /// format given: d2, to be laid out by d2's TALA engine.
    #[clap(long, value_enum, value_name = "FORMAT", hide = true)]
    pub pr_state_machine_diagram: Option<DiagramFormat>,

    /// Print every setting the TUI takes from git config's [delta] section, with what it does
    /// and its value here, as git config (the default), or as JSON with `--show-config=json`.
    #[clap(
        long,
        value_enum,
        value_name = "FORMAT",
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = "text"
    )]
    pub show_config: Option<ConfigFormat>,

    /// Config file to use
    #[clap(short, long)]
    pub config: Option<PathBuf>,

    /// Print the settings in git config's old [delta-tui] sections as they go in [delta], and
    /// exit. This option is temporary and will be removed.
    #[clap(long, action)]
    pub migrate_old_config: bool,
}

/// `args` parsed by `command`, which is [`Args::command`](clap::CommandFactory::command), changed
/// as the caller likes, with `-h` and `--help` listing the settings the TUI takes from git config
/// after the options. Making the list takes milliseconds, so it is made only when help is printed.
pub fn try_parse_with(
    command: clap::Command,
    args: impl IntoIterator<Item = impl Into<OsString> + Clone>,
) -> Result<Args, clap::Error> {
    let args: Vec<OsString> = args.into_iter().map(Into::into).collect();
    // Parsing builds a command, and a built command has decided whether `--help` says more than
    // `-h`, so the list is added to a copy not yet built.
    match command.clone().try_get_matches_from(&args) {
        Ok(matches) => Args::from_arg_matches(&matches),
        Err(error) if error.kind() == ErrorKind::DisplayHelp => Err(command
            .after_help(crate::show_config::short_help())
            .after_long_help(crate::show_config::long_help())
            .try_get_matches_from(args)
            .expect_err("help is asked for")),
        Err(error) => Err(error),
    }
}

#[derive(Debug, Subcommand)]
pub enum Commands {
    Show {
        reference: String,
    },
    /// Interactively rebase onto <upstream>, editing the instruction list in Gitu.
    Rebase {
        upstream: String,
    },
    /// Edit a `git rebase -i` instruction list, for use as GIT_SEQUENCE_EDITOR:
    ///     GIT_SEQUENCE_EDITOR='gitu sequence-editor' git rebase -i <upstream>
    #[clap(verbatim_doc_comment)]
    SequenceEditor {
        file: PathBuf,
    },
    Blame {
        file: String,
        #[clap(short, long)]
        rev: Option<String>,
    },
    /// Read and write line-anchored comment threads on workspace files or a PR, for scripts and
    /// agents. Pass --workspace or --root <dir> to target workspace files, or --head/--base (or
    /// neither, inside a git repo) to target the current branch's PR.
    #[command(hide = true)]
    Threads {
        #[command(subcommand)]
        command: ThreadsCommand,
    },
    /// Review operations (checkpoints, walkthroughs, and syncing with a GitHub PR).
    #[command(hide = true)]
    Review {
        #[command(subcommand)]
        command: ReviewCommand,
    },
}

/// The side of a PR's diff a line is on: the new file's, or the old file's, for a removed line.
#[derive(Clone, Copy, Debug, clap::ValueEnum)]
pub enum ReviewSide {
    New,
    Old,
}

/// The formats `--show-config` can print.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum ConfigFormat {
    Text,
    Json,
}

/// The formats `--pr-state-machine-diagram` can print.
#[derive(Clone, Copy, Debug, clap::ValueEnum)]
pub enum DiagramFormat {
    D2,
}

/// How `delta tui review show` prints a review.
#[derive(Clone, Copy, Debug, clap::ValueEnum)]
pub enum ShowFormat {
    Markdown,
    Json,
}

#[derive(Debug, Subcommand)]
pub enum ThreadsCommand {
    /// Edit a comment, with its new text read from stdin: a local comment, or your own comment in
    /// a review on GitHub, which is edited there and fetched again.
    Edit {
        /// The comment's id, as `delta tui threads show --format json` prints it.
        comment: String,
        /// Change it although it is in a submitted review on GitHub, which others see.
        #[clap(long)]
        publish: bool,
        /// Target the current git worktree's workspace threads.
        #[clap(long, conflicts_with_all = ["root", "head", "base"])]
        workspace: bool,
        /// Target workspace threads for the given project root directory (works outside git).
        #[clap(long, conflicts_with_all = ["head", "base"])]
        root: Option<PathBuf>,
        #[clap(long)]
        head: Option<String>,
        #[clap(long)]
        base: Option<String>,
    },
    /// Delete a local comment, or your own reply in a review on GitHub. A thread's first comment
    /// can't be deleted while the thread has replies.
    Delete {
        /// The comment's id, as `delta tui threads show --format json` prints it.
        comment: String,
        /// Delete it although it is in a submitted review on GitHub, which others see.
        #[clap(long)]
        publish: bool,
        /// Target the current git worktree's workspace threads.
        #[clap(long, conflicts_with_all = ["root", "head", "base"])]
        workspace: bool,
        /// Target workspace threads for the given project root directory (works outside git).
        #[clap(long, conflicts_with_all = ["head", "base"])]
        root: Option<PathBuf>,
        #[clap(long)]
        head: Option<String>,
        #[clap(long)]
        base: Option<String>,
    },
    /// Print threads as markdown (or JSON): each thread's file and line, the lines it is on, and
    /// its comments.
    Show {
        #[clap(long, value_enum, default_value_t = ShowFormat::Markdown)]
        format: ShowFormat,
        /// Target the current git worktree's workspace threads.
        #[clap(long, conflicts_with_all = ["root", "head", "base"])]
        workspace: bool,
        /// Target workspace threads for the given project root directory (works outside git).
        #[clap(long, conflicts_with_all = ["head", "base"])]
        root: Option<PathBuf>,
        #[clap(long)]
        head: Option<String>,
        #[clap(long)]
        base: Option<String>,
    },
    /// Comment on a line, a file, or the whole review/workspace, with the comment read from stdin.
    Comment {
        /// The file's path, relative to the project root / repository root. Omit to create a
        /// whole-review (or whole-workspace) local-only thread.
        #[clap(long)]
        path: Option<String>,
        /// The line number (1-based). Omit to create a file-scoped thread.
        #[clap(long)]
        line: Option<u32>,
        #[clap(long, value_enum, default_value_t = ReviewSide::New)]
        side: ReviewSide,
        /// The name of the agent writing the comment, shown with it.
        #[clap(long)]
        agent: Option<String>,
        /// Where the agent runs, such as its tmux pane, for `{agent-session}`.
        #[clap(long, requires = "agent")]
        agent_session: Option<String>,
        /// Make the comment local-only: sync never posts it to GitHub.
        #[clap(long, conflicts_with = "draft")]
        local: bool,
        /// Put the comment in your PR draft review, which sync posts to GitHub.
        #[clap(long)]
        draft: bool,
        /// Target the current git worktree's workspace threads.
        #[clap(long, conflicts_with_all = ["root", "head", "base"])]
        workspace: bool,
        /// Target workspace threads for the given project root directory (works outside git).
        #[clap(long, conflicts_with_all = ["head", "base"])]
        root: Option<PathBuf>,
        #[clap(long)]
        head: Option<String>,
        #[clap(long)]
        base: Option<String>,
    },
    /// Import threads as JSON from stdin into workspace threads (default) or a PR (when
    /// --head/--base is given). Re-importing with the same ids updates without duplicating.
    Import {
        /// Default file path (relative to the project root) for threads that omit `path`.
        #[clap(long)]
        path: Option<String>,
        /// Target the current git worktree's workspace threads.
        #[clap(long, conflicts_with_all = ["root", "head", "base"])]
        workspace: bool,
        /// Target workspace threads for the given project root directory (works outside git).
        #[clap(long, conflicts_with_all = ["head", "base"])]
        root: Option<PathBuf>,
        #[clap(long)]
        head: Option<String>,
        #[clap(long)]
        base: Option<String>,
    },
    /// Reply to a thread, with the reply read from stdin.
    Reply {
        /// The thread's id, as `delta tui threads show` prints it.
        thread: String,
        /// The name of the agent writing the reply, shown with it.
        #[clap(long)]
        agent: Option<String>,
        /// Where the agent runs, such as its tmux pane, for `{agent-session}`.
        #[clap(long, requires = "agent")]
        agent_session: Option<String>,
        /// Make the reply local-only: sync never posts it to GitHub.
        #[clap(long, conflicts_with = "draft")]
        local: bool,
        /// Put the reply in your PR draft review, which sync posts to GitHub.
        #[clap(long)]
        draft: bool,
        /// Target the current git worktree's workspace threads.
        #[clap(long, conflicts_with_all = ["root", "head", "base"])]
        workspace: bool,
        /// Target workspace threads for the given project root directory (works outside git).
        #[clap(long, conflicts_with_all = ["head", "base"])]
        root: Option<PathBuf>,
        #[clap(long)]
        head: Option<String>,
        #[clap(long)]
        base: Option<String>,
    },
    /// Show an agent's progress on a thread, with the progress read from stdin, as its unfinished
    /// comment there. Each progress replaces the last, and the agent's reply replaces it.
    Progress {
        /// The thread's id, as `delta tui threads show` prints it.
        thread: String,
        /// The name of the agent writing the progress, shown with it.
        #[clap(long)]
        agent: Option<String>,
        /// Where the agent runs, such as its tmux pane, for `{agent-session}`.
        #[clap(long, requires = "agent")]
        agent_session: Option<String>,
        /// Target the current git worktree's workspace threads.
        #[clap(long, conflicts_with_all = ["root", "head", "base"])]
        workspace: bool,
        /// Target workspace threads for the given project root directory (works outside git).
        #[clap(long, conflicts_with_all = ["head", "base"])]
        root: Option<PathBuf>,
        #[clap(long)]
        head: Option<String>,
        #[clap(long)]
        base: Option<String>,
    },
    /// Wait for messages to agents, which the person sends in delta tui with `@`, print them, and
    /// exit. Each message is printed once, by the first listen after it is sent.
    Listen {
        /// The name of the agent listening, shown in the PR summary while it waits.
        #[clap(long)]
        agent: Option<String>,
        /// Where the agent runs, such as its tmux pane.
        #[clap(long, requires = "agent")]
        agent_session: Option<String>,
        /// Listen only to the current git worktree's workspace threads.
        #[clap(long, conflicts_with_all = ["root", "head", "base"])]
        workspace: bool,
        /// Listen only to workspace threads for the given project root directory (works outside git).
        #[clap(long, conflicts_with_all = ["head", "base"])]
        root: Option<PathBuf>,
        #[clap(long)]
        head: Option<String>,
        #[clap(long)]
        base: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum ReviewCommand {
    /// Copy the reviews of the branch's GitHub PR, as you see them, into the local PR, replacing
    /// the copy fetched before. Local comments, draft or local-only, are not changed.
    Fetch {
        #[clap(long)]
        head: Option<String>,
        #[clap(long)]
        base: Option<String>,
    },
    /// Sync reviews with GitHub: copy GitHub's reviews into the local PR, and add every draft
    /// comment to your pending review there. With no draft comments, it only copies GitHub's
    /// reviews. Local-only comments are never posted. It never pushes or pulls: the branch must be
    /// where GitHub has it, and otherwise it says which command makes them agree.
    Sync {
        /// Create a draft PR on GitHub if the branch has none. A PR makes the branch visible to
        /// everyone who can see the repository.
        #[clap(long)]
        create_pr: bool,
        #[clap(long)]
        head: Option<String>,
        #[clap(long)]
        base: Option<String>,
    },
    /// Move a local comment to local-only, which sync never posts, or to your draft review, which
    /// sync posts to GitHub.
    Move {
        /// The comment's id, as `delta tui threads show --format json` prints it.
        comment: String,
        /// Move it to local-only.
        #[clap(long, conflicts_with = "draft", required_unless_present = "draft")]
        local: bool,
        /// Move it to your draft review, which is started if you have none.
        #[clap(long)]
        draft: bool,
        #[clap(long)]
        head: Option<String>,
        #[clap(long)]
        base: Option<String>,
    },
    /// Record a commit (by default the review's current head) as the last-reviewed checkpoint, or
    /// clear it.
    Checkpoint {
        /// Commit or revision to mark as reviewed (defaults to the review's head commit).
        rev: Option<String>,
        /// Clear the checkpoint instead of setting it.
        #[clap(long, conflicts_with = "rev")]
        clear: bool,
        #[clap(long)]
        head: Option<String>,
        #[clap(long)]
        base: Option<String>,
    },
    /// Manage guided walkthrough chapters on the PR.
    Walkthrough {
        #[clap(subcommand)]
        command: WalkthroughCommand,
    },
}

#[derive(Debug, Subcommand)]
pub enum WalkthroughCommand {
    /// Validate a walkthrough JSON manifest (from stdin or --file) and attach it as a chapter.
    /// Every +/- line in the commit range must be covered exactly once.
    Set {
        /// Cover changes since the review checkpoint (`last_reviewed..HEAD`).
        #[clap(long, conflicts_with = "from")]
        since_reviewed: bool,
        /// Cover changes since this revision (`<rev>..HEAD`).
        #[clap(long)]
        from: Option<String>,
        /// Read the manifest JSON from this file instead of stdin.
        #[clap(long)]
        file: Option<String>,
        /// The name of the agent that wrote this walkthrough.
        #[clap(long)]
        agent: Option<String>,
        #[clap(long)]
        head: Option<String>,
        #[clap(long)]
        base: Option<String>,
    },
    /// Print the PR's walkthrough chapters.
    Show {
        #[clap(long, value_enum, default_value_t = ShowFormat::Markdown)]
        format: ShowFormat,
        #[clap(long)]
        head: Option<String>,
        #[clap(long)]
        base: Option<String>,
    },
    /// Remove all walkthrough chapters, or one chapter by --id.
    Clear {
        /// Remove only the chapter with this id.
        #[clap(long)]
        id: Option<String>,
        #[clap(long)]
        head: Option<String>,
        #[clap(long)]
        base: Option<String>,
    },
}

#[cfg(test)]
mod tests {
    use super::Args;
    use clap::Parser;

    /// `--log` writes to `delta-tui.log`, and `--help` says so.
    #[test]
    fn the_log_is_delta_tui_log() {
        assert_eq!(crate::LOG_FILE_NAME, "delta-tui.log");
        let help = Args::try_parse_from(["gitu", "--help"])
            .unwrap_err()
            .to_string();
        assert!(help.contains("'delta-tui.log'"), "{help}");
    }
}
