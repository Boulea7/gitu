//! The git command whose output gitu is paging.
//!
//! Set as git's pager, gitu is handed a patch and told nothing about the
//! question it answers — not the subcommand, not the revs, not the options. The
//! command is in the process tree, though: git spawns its pager as a child, and
//! a shell pipeline puts the two side by side. Finding it there is what lets
//! gitu ask git the same question again — for more of the file around each
//! change — and know what the patch is a diff *of*, which is what decides
//! whether staging part of it means anything.

use crate::Res;
use crate::error::Error;
use crate::git::DEFAULT_PREFIXES;
use crate::git::diff::DiffType;
use std::iter;
use std::path::Path;
use std::process::Command;
use sysinfo::{Pid, Process, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

/// The subcommands whose output gitu structures.
const SUBCOMMANDS: [&str; 3] = ["diff", "show", "log"];

/// The subcommands an edited command may ask for. gitu re-runs the command it
/// holds on every rebuild — staging a hunk re-asks it — so a command that
/// changed anything would run repeatedly and unbidden.
const READ_ONLY: [&str; 10] = [
    "diff", "show", "log", "blame", "grep", "shortlog", "reflog", "ls-files", "describe", "status",
];

/// git's own options that take the next word as their value.
const VALUED: [&str; 6] = [
    "-C",
    "-c",
    "--git-dir",
    "--work-tree",
    "--namespace",
    "--config-env",
];

/// How many aliases deep to look for the command an alias stands for. git
/// itself stops only at a loop.
const ALIAS_DEPTH: usize = 16;

/// How far above gitu to look for the git process: git may spawn its pager
/// through a shell, and that shell through another.
const ANCESTORS: usize = 3;

/// The diffstat a command asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Stat {
    No,
    /// git's own and no patch, as `git log --stat` asks for: shown as git
    /// prints it. With no patch there is no context to ask for.
    Git,
    /// A diffstat and the patch, as `git log -p --stat` asks for: gitu counts
    /// it from the patch, and heads each file with its stat row.
    WithPatch,
    /// `git diff --stat`: gitu asks for the patch, counts the stat from it,
    /// and starts each file folded to its stat row.
    Folded,
}

impl Stat {
    /// Whether gitu counts it from the patch.
    pub(crate) fn is_counted(self) -> bool {
        matches!(self, Self::WithPatch | Self::Folded)
    }
}

/// Whether `arg` is git's `--stat` option.
fn is_stat_option(arg: &str) -> bool {
    arg == "--stat" || arg.starts_with("--stat=")
}

/// A git invocation gitu can put again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GitCommand {
    argv: Vec<String>,
    /// Where the subcommand sits in `argv`. What precedes it is git's own
    /// (`-c k=v`, `--git-dir=…`) and has to stay in front of it.
    subcommand: usize,
    /// Where git ran it, relative to the repository's root, as git's
    /// `GIT_PREFIX` says: empty at the root, else ending in `/`. Its paths are
    /// relative to there.
    prefix: String,
    from_git_pager: bool,
}

impl GitCommand {
    /// The invocation `argv` is, if it is one whose output gitu structures.
    pub(crate) fn of(argv: Vec<String>) -> Option<Self> {
        let subcommand = subcommand_at(&argv)?;
        SUBCOMMANDS
            .contains(&argv[subcommand].as_str())
            .then_some(Self {
                argv,
                subcommand,
                prefix: String::new(),
                from_git_pager: false,
            })
    }

    /// Replace the argument `from`, after the subcommand, with `to`, returning whether there was
    /// one.
    pub(crate) fn replace_arg(&mut self, from: &str, to: &str) -> bool {
        match self.argv[self.subcommand + 1..]
            .iter_mut()
            .find(|arg| *arg == from)
        {
            Some(arg) => {
                *arg = to.to_owned();
                true
            }
            None => false,
        }
    }

    /// The same command run in `prefix` (see [`Self::prefix`]).
    pub(crate) fn run_in(self, prefix: String) -> Self {
        Self { prefix, ..self }
    }

    pub(crate) fn prefix(&self) -> &str {
        &self.prefix
    }

    /// What the patch is a diff of, which is what decides whether staging or
    /// unstaging part of it means anything (see [`DiffType`]). Only a `git diff`
    /// of the working tree or of the index is either of those; naming a rev
    /// makes it a comparison of two trees, as `git show` and `git log -p`
    /// always are.
    pub(crate) fn diff_type(&self) -> DiffType {
        if self.subcommand() != "diff" {
            return DiffType::TreeToTree;
        }

        let args: Vec<&str> = self.arguments().take_while(|arg| *arg != "--").collect();
        if args.contains(&"--cached") || args.contains(&"--staged") {
            DiffType::IndexToTree
        } else if args.iter().any(|arg| !arg.starts_with('-')) {
            // The value of a separated option (`-U 8`) reads as a rev here, so
            // such a diff is taken for a comparison of two trees. Nothing reads
            // the other way round, so the mistake only ever narrows the ops.
            DiffType::TreeToTree
        } else {
            DiffType::WorkdirToIndex
        }
    }

    /// The diffstat the command asks for. git takes `-U` as asking for the
    /// patch too; here it is the context of the patches a stat's files unfold
    /// to, which is how gitu writes the context it is asked for into the
    /// command.
    pub(crate) fn stat(&self) -> Stat {
        let args: Vec<&str> = self.arguments().take_while(|arg| *arg != "--").collect();
        let stat = args
            .iter()
            .any(|arg| is_stat_option(arg) || *arg == "--patch-with-stat");
        let patch = args
            .iter()
            .any(|arg| matches!(*arg, "-p" | "-u" | "--patch" | "--patch-with-stat"));
        match (stat, patch) {
            (false, _) => Stat::No,
            (true, true) => Stat::WithPatch,
            (true, false) if self.subcommand() == "diff" => Stat::Folded,
            (true, false) => Stat::Git,
        }
    }

    /// The same command asking for the patch alone in place of any diffstat,
    /// which gitu counts from the patch itself rather than have git work it
    /// out before writing anything else.
    pub(crate) fn as_patch(&self) -> Self {
        let end = self
            .argv
            .iter()
            .position(|arg| arg == "--")
            .unwrap_or(self.argv.len());
        let argv = self
            .argv
            .iter()
            .enumerate()
            .filter(|&(i, arg)| i >= end || !(is_stat_option(arg) || arg == "--patch-with-stat"))
            .map(|(_, arg)| arg.clone());
        let mut argv: Vec<String> = argv.collect();
        argv.insert(self.subcommand + 1, "--patch".to_owned());
        Self {
            argv,
            subcommand: self.subcommand,
            prefix: self.prefix.clone(),
            from_git_pager: self.from_git_pager,
        }
    }

    /// The command again, asking for `context` around each change (`-U8`,
    /// `-W`) in place of whatever it originally asked for. `None` puts the
    /// question exactly as git put it.
    pub(crate) fn command(&self, context: Option<&str>) -> Command {
        let words = self.words(context);
        let mut command = Command::new(words[0]);
        // The replay writes to a pipe even when git originally started us as
        // its pager. Keep Git's terminal behavior for auto log decorations.
        if self.from_git_pager && self.subcommand() == "log" {
            command.env("GIT_PAGER_IN_USE", "true");
        }
        // git colours what it writes to a pager, and colours a format asks for
        // (`%C(blue)`) are the user's: they reach the renderer as they would
        // in a terminal, and gitu strips them before parsing what comes back.
        command.args(["-c", "color.ui=always"]);
        command.args(&words[1..self.subcommand]);
        // After the user's own `-c`, so that gitu's win.
        command.args(DEFAULT_PREFIXES);
        command.arg(words[self.subcommand]);
        // An external differ must not stand in for the patch gitu parses.
        command.arg("--no-ext-diff");
        let arguments = &words[self.subcommand + 1..];
        if SUBCOMMANDS.contains(&words[self.subcommand]) {
            command.args(["--src-prefix=a/", "--dst-prefix=b/"]);
            command.args(without_prefixes(arguments.iter().copied()));
        } else {
            command.args(arguments);
        }
        command
    }

    /// The command as gitu is putting it, for the user to edit. The flags gitu
    /// forces are left out: they are not the question, and not the user's to
    /// change.
    pub(crate) fn line(&self, context: Option<&str>) -> String {
        let words = self.words(context);
        iter::once("git")
            .chain(words[1..].iter().copied())
            .map(quoted)
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// The command an edit of [`Self::line`] asks for. git's program and its own
    /// options are fixed — gitu's ops act on the repository gitu opened, and an
    /// edit pointing git elsewhere would make the view and the ops disagree —
    /// and the subcommand must be one that only reports.
    pub(crate) fn edited(&self, line: &str) -> Res<Self> {
        let words = shell_words::split(line).map_err(|_| Error::EditedCommandQuotes)?;
        let own = &self.argv[1..self.subcommand];

        let [program, rest @ ..] = words.as_slice() else {
            return Err(Error::EditedCommandFixed);
        };
        if program != "git" || !rest.starts_with(own) {
            return Err(Error::EditedCommandFixed);
        }

        match rest.get(own.len()) {
            None => return Err(Error::EditedCommandFixed),
            Some(subcommand) if !READ_ONLY.contains(&subcommand.as_str()) => {
                return Err(Error::EditedCommandWrites(subcommand.clone()));
            }
            Some(_) => (),
        }

        Ok(Self {
            argv: iter::once(self.argv[0].clone())
                .chain(rest.iter().cloned())
                .collect(),
            subcommand: self.subcommand,
            prefix: self.prefix.clone(),
            from_git_pager: self.from_git_pager,
        })
    }

    /// The paths the command limits itself to, as the user writes them (see
    /// [`pattern_of`]). What follows `--` is pathspecs; a command that names
    /// none limits nothing.
    pub(crate) fn file_patterns(&self) -> Vec<String> {
        self.pathspecs()
            .map(|pathspec| pattern_of(pathspec, &self.prefix))
            .collect()
    }

    /// The same command asking for these paths in place of whatever it asked
    /// for before.
    pub(crate) fn asking_for(&self, patterns: &[String]) -> Self {
        let mut argv: Vec<String> = self.argv[..=self.subcommand].to_vec();
        argv.extend(
            self.arguments()
                .take_while(|arg| *arg != "--")
                .map(str::to_owned),
        );
        if !patterns.is_empty() {
            argv.push("--".to_owned());
            argv.extend(patterns.iter().map(|pattern| pathspec_of(pattern)));
        }

        Self {
            argv,
            subcommand: self.subcommand,
            prefix: self.prefix.clone(),
            from_git_pager: self.from_git_pager,
        }
    }

    /// The command asking for the names of the files it covers, each followed by a NUL, whatever
    /// paths it limits itself to. A log names a file once for each commit that changes it.
    pub(crate) fn listing_files(&self) -> Command {
        let all = self.asking_for(&[]);
        let mut command = Command::new(&all.argv[0]);
        command.args(&all.argv[1..=all.subcommand]);
        command.arg("--no-ext-diff");
        command.args(["--name-only", "--format=", "-z"]);
        command.args(without_format(all.arguments()));
        command
    }

    fn pathspecs(&self) -> impl Iterator<Item = &str> {
        self.arguments().skip_while(|arg| *arg != "--").skip(1)
    }

    /// git's own options and the subcommand, then what is asked of it with
    /// `context` in place of whatever it said.
    fn words<'a>(&'a self, context: Option<&'a str>) -> Vec<&'a str> {
        let mut words: Vec<&str> = self.argv[..=self.subcommand]
            .iter()
            .map(String::as_str)
            .collect();
        words.extend(context);
        match context {
            Some(_) => words.extend(without_context(self.arguments())),
            None => words.extend(self.arguments()),
        }
        words
    }

    /// The git subcommand, such as `log`.
    pub(crate) fn subcommand(&self) -> &str {
        &self.argv[self.subcommand]
    }

    /// What was asked of the subcommand.
    fn arguments(&self) -> impl Iterator<Item = &str> + Clone {
        self.argv[self.subcommand + 1..].iter().map(String::as_str)
    }
}

/// The pathspec a file pattern asks for. The language is git's own, less the
/// magic: a bare pattern limits the diff to what it matches, `!` excludes what
/// it matches, and a pattern that is already a pathspec is passed on as it is.
/// The wildcards are git's, so `*_test.go` matches at any depth and a directory
/// matches its subtree.
///
/// `:(top)` is not decoration: a pathspec is relative to git's working
/// directory and gitu asks from the root of the repository, where the paths a
/// diff names are also rooted.
fn pathspec_of(pattern: &str) -> String {
    match pattern {
        _ if pattern.starts_with(':') => pattern.to_owned(),
        _ if let Some(glob) = pattern.strip_prefix('!') => format!(":(top,exclude){glob}"),
        _ => format!(":(top){pattern}"),
    }
}

/// The pattern a pathspec came from, so that a command's paths can be offered
/// back for editing. A pathspec of git's own is relative to `prefix`, where git
/// ran, and a pattern to the root, where the diff's paths are; one with magic
/// gitu does not write is shown as it is.
fn pattern_of(pathspec: &str, prefix: &str) -> String {
    if let Some(glob) = pathspec.strip_prefix(":(top,exclude)") {
        return format!("!{glob}");
    }
    if let Some(glob) = pathspec.strip_prefix(":(top)") {
        return glob.to_owned();
    }
    if pathspec.starts_with(':') {
        return pathspec.to_owned();
    }

    format!("{prefix}{pathspec}")
}

/// The pattern that excludes one file and nothing else. A path holding
/// wildcards has to say it means them literally; anything else reads better,
/// and round-trips through [`pattern_of`], as a glob.
pub(crate) fn excluding(path: &str) -> String {
    if path.contains(['*', '?', '[', '\\']) {
        return format!(":(top,exclude,literal){path}");
    }

    format!("!{path}")
}

/// The pattern that matches one file and nothing else. A path that would read as a wildcard,
/// an exclusion or a pathspec has to say it is meant literally.
pub(crate) fn including(path: &str) -> String {
    if path.contains(['*', '?', '[', '\\']) || path.starts_with(['!', ':']) {
        return format!(":(top,literal){path}");
    }

    path.to_owned()
}

/// `word` as it has to be written to survive being read back, and to mean the
/// same thing if it is pasted into a shell. Revisions (`HEAD~2`, `x^!`) and
/// git's own `k=v` options are left bare; a pathspec's parentheses and
/// wildcards are not.
fn quoted(word: &str) -> String {
    const BARE: &str = "_@%+=:,./-~^";

    if !word.is_empty()
        && word
            .chars()
            .all(|c| c.is_alphanumeric() || BARE.contains(c))
    {
        return word.to_owned();
    }

    format!("'{}'", word.replace('\'', r"'\''"))
}

/// `args` with whatever they said about context dropped, so that what gitu asks
/// for is what git is asked for.
fn without_context<'a>(args: impl Iterator<Item = &'a str>) -> Vec<&'a str> {
    let mut kept = Vec::new();
    let mut value_follows = false;

    for arg in args {
        if std::mem::take(&mut value_follows) {
            continue;
        }
        match arg {
            "-U" | "--unified" => value_follows = true,
            "-W" | "--function-context" | "--no-function-context" => {}
            _ if arg.starts_with("-U") || arg.starts_with("--unified=") => {}
            _ => kept.push(arg),
        }
    }

    kept
}

/// `args` with whatever they said about diff prefixes dropped before `--`, so
/// that `--src-prefix=a/` and `--dst-prefix=b/` can be passed before any
/// non-option arguments.
fn without_prefixes<'a>(args: impl Iterator<Item = &'a str>) -> Vec<&'a str> {
    let mut kept = Vec::new();
    let mut value_follows = false;
    let mut after_separator = false;

    for arg in args {
        if after_separator {
            kept.push(arg);
            continue;
        }
        if std::mem::take(&mut value_follows) {
            continue;
        }
        match arg {
            "--" => {
                after_separator = true;
                kept.push(arg);
            }
            "--src-prefix" | "--dst-prefix" => value_follows = true,
            "--no-prefix" | "--default-prefix" => {}
            _ if arg.starts_with("--src-prefix=") || arg.starts_with("--dst-prefix=") => {}
            _ => kept.push(arg),
        }
    }

    kept
}

/// `args` with commit-format options dropped, so `--format=` can be passed
/// before any non-option arguments without being overridden.
fn without_format<'a>(args: impl Iterator<Item = &'a str>) -> Vec<&'a str> {
    args.filter(|arg| {
        !matches!(*arg, "--oneline" | "--pretty")
            && !arg.starts_with("--pretty=")
            && !arg.starts_with("--format=")
            && !arg.starts_with("--tformat=")
    })
    .collect()
}

/// The git command gitu is paging the output of, looked for in the
/// two places it can be: above gitu, which is where git puts its pager, and
/// beside it, which is where a shell pipeline puts it.
///
/// As delta finds its calling process: each ancestor is read on its own, and
/// for a sibling the process numbered just below gitu is tried first, since a
/// shell starting a pipeline usually numbers its commands in order. Reading
/// every process on the machine, which takes most of the time, is the last
/// resort.
pub(crate) fn paging_for() -> Option<GitCommand> {
    let mut system = System::new();
    let me = Pid::from_u32(std::process::id());

    let mut descendant = me;
    refresh(&mut system, &[me]);
    for _ in 0..ANCESTORS {
        let Some(ancestor) = system.process(descendant).and_then(Process::parent) else {
            break;
        };
        refresh(&mut system, &[ancestor]);
        if let Some(argv) = git_argv(&system, ancestor) {
            return GitCommand::of(argv).map(|mut command| {
                command.from_git_pager = true;
                command
            });
        }
        descendant = ancestor;
    }

    // `git diff | gitu`: the shell created both, so git is the sibling
    // of gitu rather than its ancestor.
    let shell = system.process(me)?.parent()?;
    let is_sibling = |system: &System, pid: Pid| {
        pid != me && system.process(pid).and_then(Process::parent) == Some(shell)
    };

    let previous = Pid::from_u32(std::process::id().checked_sub(1)?);
    refresh(&mut system, &[previous]);
    if is_sibling(&system, previous)
        && let Some(argv) = git_argv(&system, previous)
    {
        return GitCommand::of(argv);
    }

    // Two of them and there is no telling which produced the input.
    system.refresh_processes_specifics(ProcessesToUpdate::All, true, command_lines());
    let mut siblings = system
        .processes()
        .keys()
        .filter(|&&pid| is_sibling(&system, pid))
        .filter_map(|&pid| git_argv(&system, pid));

    siblings
        .next()
        .filter(|_| siblings.next().is_none())
        .and_then(GitCommand::of)
}

fn refresh(system: &mut System, pids: &[Pid]) {
    system.refresh_processes_specifics(ProcessesToUpdate::Some(pids), true, command_lines());
}

fn command_lines() -> ProcessRefreshKind {
    ProcessRefreshKind::nothing().with_cmd(UpdateKind::Always)
}

/// The argv of `pid`, if it is a git command gitu can put again.
fn git_argv(system: &System, pid: Pid) -> Option<Vec<String>> {
    let argv: Vec<String> = system
        .process(pid)?
        .cmd()
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();

    GitCommand::of(expanded(argv)).map(|git| git.argv)
}

/// `argv` with the alias it runs, if it runs one, replaced by what it stands
/// for, as git expands it: an alias may stand for another. One that does not
/// come to a command, or comes back to itself, is left as it is.
///
/// git runs a command of its own, or a `git-<name>` on its path, in preference
/// to an alias of the same name. gitu looks only at its own few subcommands,
/// so an alias with the name of another command is wrongly expanded.
fn expanded(argv: Vec<String>) -> Vec<String> {
    let mut expanding = argv.clone();
    for _ in 0..ALIAS_DEPTH {
        let Some(at) = subcommand_at(&expanding) else {
            return argv;
        };
        if SUBCOMMANDS.contains(&expanding[at].as_str()) {
            return expanding;
        }
        let Some(words) = alias(&expanding[..at], &expanding[at]) else {
            return expanding;
        };
        expanding.splice(at..=at, words);
    }
    argv
}

/// Where the subcommand of a git invocation is: the first word that is not one
/// of git's own options or an option's value.
fn subcommand_at(argv: &[String]) -> Option<usize> {
    let program = Path::new(argv.first()?).file_stem()?.to_str()?;
    if !program.eq_ignore_ascii_case("git") {
        return None;
    }

    let mut value_follows = false;
    argv.iter().enumerate().skip(1).find_map(|(i, arg)| {
        if std::mem::take(&mut value_follows) {
            return None;
        }
        value_follows = VALUED.contains(&arg.as_str());
        (!arg.starts_with('-')).then_some(i)
    })
}

/// The words alias `name` stands for, read as git reads it with `own`, git and
/// its own options. A shell alias (`!…`) runs a command of its own and stands
/// for none.
fn alias(own: &[String], name: &str) -> Option<Vec<String>> {
    let output = Command::new(&own[0])
        .args(&own[1..])
        .args(["config", "--get", &format!("alias.{name}")])
        .output()
        .ok()?;
    let value = String::from_utf8(output.stdout).ok()?;
    let value = value.trim_end_matches('\n');
    if !output.status.success() || value.starts_with('!') {
        return None;
    }
    shell_words::split(value)
        .ok()
        .filter(|words| !words.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(args: &[&str]) -> GitCommand {
        GitCommand::of(args.iter().map(|arg| (*arg).to_owned()).collect()).unwrap()
    }

    fn argv(command: &Command) -> Vec<String> {
        std::iter::once(command.get_program())
            .chain(command.get_args())
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect()
    }

    /// The command gitu runs, less the options forcing `a/` and `b/` prefixes.
    fn rerun(args: &[&str], context: Option<&str>) -> Vec<String> {
        let mut argv = argv(&git(args).command(context));
        let at = argv
            .windows(DEFAULT_PREFIXES.len())
            .position(|w| w.iter().map(String::as_str).eq(DEFAULT_PREFIXES))
            .unwrap();
        argv.drain(at..at + DEFAULT_PREFIXES.len());
        argv.retain(|arg| arg != "--src-prefix=a/" && arg != "--dst-prefix=b/");
        argv
    }

    /// gitu's prefixes come before any non-option arguments and strip prefix
    /// options from the user's command (before `--`).
    #[test]
    fn asking_again_forces_a_and_b_prefixes() {
        let diff_argv = argv(
            &git(&[
                "git",
                "-c",
                "diff.noprefix=true",
                "diff",
                "--no-prefix",
                "--src-prefix=x/",
                "--dst-prefix",
                "y/",
                "main",
                "--",
                "--no-prefix",
            ])
            .command(None),
        );
        assert_eq!(
            diff_argv,
            [
                "git",
                "-c",
                "color.ui=always",
                "-c",
                "diff.noprefix=true",
                "-c",
                "diff.noprefix=false",
                "-c",
                "diff.mnemonicPrefix=false",
                "-c",
                "diff.srcPrefix=a/",
                "-c",
                "diff.dstPrefix=b/",
                "diff",
                "--no-ext-diff",
                "--src-prefix=a/",
                "--dst-prefix=b/",
                "main",
                "--",
                "--no-prefix"
            ]
        );

        let log_argv = argv(&git(&["git", "log", "README.md"]).command(None));
        assert_eq!(
            log_argv,
            [
                "git",
                "-c",
                "color.ui=always",
                "-c",
                "diff.noprefix=false",
                "-c",
                "diff.mnemonicPrefix=false",
                "-c",
                "diff.srcPrefix=a/",
                "-c",
                "diff.dstPrefix=b/",
                "log",
                "--no-ext-diff",
                "--src-prefix=a/",
                "--dst-prefix=b/",
                "README.md"
            ]
        );
    }

    #[test]
    fn listing_files_puts_options_before_bare_paths_and_drops_format_options() {
        let log_argv =
            argv(&git(&["git", "log", "--oneline", "--format=%H", "README.md"]).listing_files());
        assert_eq!(
            log_argv,
            [
                "git",
                "log",
                "--no-ext-diff",
                "--name-only",
                "--format=",
                "-z",
                "README.md"
            ]
        );
    }

    #[test]
    fn a_git_command_is_recognised_behind_its_own_options() {
        assert_eq!(
            git(&["/usr/bin/git", "-c", "color.diff=always", "diff"]).subcommand(),
            "diff"
        );
        assert_eq!(git(&["git.exe", "show", "HEAD"]).subcommand(), "show");
        assert_eq!(GitCommand::of(vec!["ls".to_owned()]), None);
        assert_eq!(GitCommand::of(vec!["git".to_owned()]), None);
        assert_eq!(
            GitCommand::of(["git", "status"].map(String::from).to_vec()),
            None
        );
    }

    /// Whether a patch is of the working tree, of the index, or of two trees is
    /// what the command says it is.
    #[test]
    fn the_command_says_what_the_patch_is_a_diff_of() {
        assert_eq!(git(&["git", "diff"]).diff_type(), DiffType::WorkdirToIndex);
        assert_eq!(
            git(&["git", "diff", "-U8", "--", "src/lib.rs"]).diff_type(),
            DiffType::WorkdirToIndex
        );
        assert_eq!(
            git(&["git", "diff", "--cached"]).diff_type(),
            DiffType::IndexToTree
        );
        assert_eq!(
            git(&["git", "diff", "main"]).diff_type(),
            DiffType::TreeToTree
        );
        assert_eq!(
            git(&["git", "show", "HEAD"]).diff_type(),
            DiffType::TreeToTree
        );
    }

    /// What the user is given to edit is the question as gitu is putting it,
    /// less the flags gitu forces on every ask.
    #[test]
    fn the_line_offered_for_editing_is_the_effective_command() {
        assert_eq!(git(&["git", "diff", "main"]).line(None), "git diff main");
        assert_eq!(
            git(&["/usr/bin/git", "-c", "color.ui=always", "diff"]).line(None),
            "git -c color.ui=always diff"
        );
        assert_eq!(
            git(&["git", "diff", "-U10", "main"]).line(Some("-U2")),
            "git diff -U2 main"
        );
        assert_eq!(
            git(&["git", "log", "-p", "--", "a file"]).line(None),
            "git log -p -- 'a file'"
        );
    }

    #[test]
    fn an_edit_may_ask_git_anything_that_only_reports() {
        let edited = |line: &str| {
            git(&["/usr/bin/git", "diff", "main"])
                .edited(line)
                .map(|git| git.line(None))
        };

        assert_eq!(edited("git show HEAD~2").unwrap(), "git show HEAD~2");
        assert_eq!(edited("git log -p -- src").unwrap(), "git log -p -- src");
        assert_eq!(
            edited("git diff main -- ':(top,exclude)*_test.go'").unwrap(),
            "git diff main -- ':(top,exclude)*_test.go'"
        );
    }

    /// The program gitu found is the program gitu runs, whatever the edit says.
    #[test]
    fn an_edit_leaves_the_program_and_gits_own_options_alone() {
        let git = git(&["/usr/bin/git", "-c", "color.ui=always", "diff"]);
        let program = |line: &str| Ok::<_, Error>(git.edited(line)?.argv[0].clone());

        assert_eq!(
            program("git -c color.ui=always show").unwrap(),
            "/usr/bin/git"
        );
        assert!(matches!(
            program("/usr/bin/git -c color.ui=always show"),
            Err(Error::EditedCommandFixed)
        ));
        assert!(matches!(
            program("git show"),
            Err(Error::EditedCommandFixed)
        ));
        assert!(matches!(
            program("git -c color.ui=always --git-dir=/elsewhere show"),
            Err(Error::EditedCommandWrites(_))
        ));
    }

    /// The held command is re-run on every rebuild, so nothing that writes may
    /// be held.
    #[test]
    fn an_edit_that_would_change_the_repository_is_refused() {
        let git = git(&["git", "diff"]);

        assert!(matches!(
            git.edited("git commit --amend"),
            Err(Error::EditedCommandWrites(subcommand)) if subcommand == "commit"
        ));
        assert!(matches!(
            git.edited("git reset --hard"),
            Err(Error::EditedCommandWrites(_))
        ));
        assert!(matches!(git.edited("git"), Err(Error::EditedCommandFixed)));
        assert!(matches!(
            git.edited("git diff 'unbalanced"),
            Err(Error::EditedCommandQuotes)
        ));
    }

    /// The paths a command asks for are what the user wrote, so they can be
    /// offered back and asked again unchanged.
    #[test]
    fn the_paths_asked_for_round_trip_through_their_patterns() {
        let patterns = ["src", "!*_test.go", ":(top,exclude,literal)a[1].go"].map(String::from);
        let asked = git(&["git", "diff", "main"]).asking_for(&patterns);

        assert_eq!(
            asked.line(None),
            "git diff main -- ':(top)src' ':(top,exclude)*_test.go' ':(top,exclude,literal)a[1].go'"
        );
        assert_eq!(asked.file_patterns(), patterns);
        assert_eq!(asked.asking_for(&asked.file_patterns()), asked);
    }

    /// Asking for other paths replaces the ones asked for before, and asking
    /// for none leaves no `--` behind.
    #[test]
    fn the_paths_asked_for_are_replaced_wholesale() {
        let git = git(&["git", "diff", "-U8", "main", "--", "src"]);

        assert_eq!(
            git.asking_for(&["lib".to_owned()]).line(None),
            "git diff -U8 main -- ':(top)lib'"
        );
        assert_eq!(git.asking_for(&[]).line(None), "git diff -U8 main");
    }

    /// A file is hidden by name, and a name that holds wildcards has to say it
    /// means them literally.
    #[test]
    fn one_file_is_excluded_by_its_own_name() {
        assert_eq!(excluding("src/gen/a.pb.go"), "!src/gen/a.pb.go");
        assert_eq!(
            excluding("src/a[1].go"),
            ":(top,exclude,literal)src/a[1].go"
        );
    }

    #[test]
    fn asking_again_keeps_the_question_and_replaces_the_context() {
        assert_eq!(
            rerun(&["git", "-c", "color.ui=always", "diff", "main"], None),
            [
                "git",
                "-c",
                "color.ui=always",
                "-c",
                "color.ui=always",
                "diff",
                "--no-ext-diff",
                "main"
            ]
        );
        assert_eq!(
            rerun(&["git", "diff", "-U10", "main", "--", "src"], Some("-U2")),
            [
                "git",
                "-c",
                "color.ui=always",
                "diff",
                "--no-ext-diff",
                "-U2",
                "main",
                "--",
                "src"
            ]
        );
        assert_eq!(
            rerun(&["git", "diff", "--unified", "10"], Some("-W")),
            [
                "git",
                "-c",
                "color.ui=always",
                "diff",
                "--no-ext-diff",
                "-W"
            ]
        );
        assert_eq!(
            rerun(&["git", "diff", "--function-context"], Some("-U3")),
            [
                "git",
                "-c",
                "color.ui=always",
                "diff",
                "--no-ext-diff",
                "-U3"
            ]
        );
    }

    #[test]
    fn git_log_replay_keeps_automatic_decoration_only_for_git_pagers() {
        let repo = repo_with_aliases(&[]);
        let setup = Command::new("git")
            .current_dir(repo.path())
            .args([
                "-c",
                "user.name=Test User",
                "-c",
                "user.email=test@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "--allow-empty",
                "-qm",
                "First commit",
            ])
            .status()
            .unwrap();
        assert!(setup.success());
        let setup = Command::new("git")
            .current_dir(repo.path())
            .args(["branch", "pager-decoration-test"])
            .status()
            .unwrap();
        assert!(setup.success());

        for (from_git_pager, flag, expected) in [
            (false, "--decorate=auto", None),
            (true, "--decorate=auto", Some("pager-decoration-test")),
            (true, "--no-decorate", None),
            (
                true,
                "--decorate=full",
                Some("refs/heads/pager-decoration-test"),
            ),
        ] {
            let mut git = git(&["git", "log", "--oneline", flag]);
            git.from_git_pager = from_git_pager;
            let mut command = git.asking_for(&[]).command(None);
            if !from_git_pager {
                command.env_remove("GIT_PAGER_IN_USE");
            }
            let log = command.current_dir(repo.path()).output().unwrap();
            assert!(log.status.success());
            let log = std::str::from_utf8(&log.stdout).unwrap();
            assert!(log.contains("First commit"));
            match expected {
                Some(reference) => assert!(log.contains(reference), "{log}"),
                None => assert!(!log.contains("pager-decoration-test"), "{log}"),
            }
        }
    }

    fn repo_with_aliases(aliases: &[(&str, &str)]) -> temp_dir::TempDir {
        let dir = temp_dir::TempDir::new().unwrap();
        let git = |args: &[&str]| {
            let status = Command::new("git")
                .arg("-C")
                .arg(dir.path())
                .args(args)
                .status()
                .unwrap();
            assert!(status.success());
        };
        git(&["init", "-q"]);
        for (name, value) in aliases {
            git(&["config", &format!("alias.{name}"), value]);
        }
        dir
    }

    fn expanded_in(dir: &temp_dir::TempDir, args: &[&str]) -> Vec<String> {
        let dir = dir.path().to_string_lossy();
        let argv = ["git", "-C", &dir]
            .iter()
            .chain(args)
            .map(|arg| (*arg).to_owned())
            .collect();
        expanded(argv)[3..].to_vec()
    }

    /// git expands an alias in its own process, so the command line gitu finds
    /// is the alias.
    #[test]
    fn an_alias_is_expanded_to_the_command_it_stands_for() {
        let dir = repo_with_aliases(&[("lg", "log --oneline --format='%h %s'")]);
        assert_eq!(
            expanded_in(&dir, &["lg", "-p"]),
            ["log", "--oneline", "--format=%h %s", "-p"]
        );
    }

    #[test]
    fn an_alias_of_an_alias_is_expanded_to_the_command() {
        let dir = repo_with_aliases(&[("l", "lg -p"), ("lg", "log --oneline")]);
        assert_eq!(expanded_in(&dir, &["l"]), ["log", "--oneline", "-p"]);
    }

    #[test]
    fn an_alias_given_on_the_command_line_is_expanded() {
        let dir = repo_with_aliases(&[]);
        assert_eq!(
            expanded_in(&dir, &["-c", "alias.d=diff --cached", "d"]),
            ["-c", "alias.d=diff --cached", "diff", "--cached"]
        );
    }

    /// A shell alias runs a command of its own, which is not git's.
    #[test]
    fn a_shell_alias_is_left_as_it_is() {
        let dir = repo_with_aliases(&[("sh", "!git log")]);
        assert_eq!(expanded_in(&dir, &["sh"]), ["sh"]);
    }

    #[test]
    fn a_subcommand_is_not_looked_up_as_an_alias() {
        let dir = repo_with_aliases(&[("log", "diff")]);
        assert_eq!(expanded_in(&dir, &["log"]), ["log"]);
    }

    #[test]
    fn aliases_that_expand_to_each_other_are_left_as_they_are() {
        let dir = repo_with_aliases(&[("a", "b"), ("b", "a")]);
        assert_eq!(expanded_in(&dir, &["a"]), ["a"]);
    }
}
