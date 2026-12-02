//! Render diffs with an external command (e.g. `delta`).
//!
//! The command is fed git's output on stdin and emits ANSI-colored output that
//! we parse back into per-line styled runs. In a log, its commit records say
//! which commit each row belongs to.
//!
//! The renderer speaks the OSC-1717 diff-line-metadata protocol: it may
//! restructure the diff freely (drop `+`/`-` markers, side-by-side, gutters) and
//! annotates each rendered line with its patch-space identity `(file, kind,
//! new/old line)`. We advertise the protocol via the `OSC1717` env var and
//! attach each record to the line that follows it.
//!
//! The protocol, and the section numbers ("spec §N") cited in gitu, are those
//! of <https://github.com/stefanhaller/diff-line-metadata-spec/blob/main/diff-line-metadata-osc-1717.md>.

use crate::Res;
use crate::config::ColorMode;
use crate::error::Error;
use crate::git::diff::Diff;
use crate::gitu_diff::ContentLine;
use crate::style::{Color, Modifier, Style};
use anstyle_parse::{DefaultCharAccumulator, Params, Parser, Perform};
use regex::Regex;
use std::collections::HashMap;
use std::ffi::OsStr;
use std::io::Write;
use std::mem;
use std::ops::Range;
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use unicode_width::UnicodeWidthStr;

/// Protocol versions of the OSC-1717 diff-line-metadata spec we understand,
/// advertised to the renderer via `OSC1717` (a version set, `V`-prefixed).
const OSC1717_ADVERTISED: &str = "V1";

/// Where delta reads named features from. A leading `+` means "in addition to
/// the features already in git config", so what the user configured stays the
/// base and gitu's selection is only an overlay on top of it.
pub(crate) const FEATURES_VAR: &str = "DELTA_FEATURES";

/// What a rendered row is, per its OSC-1717 `type`. `Context`/`Added`/`Deleted`
/// are content lines; `HunkHeader`/`FileHeader` are the renderer's own header rows
/// (spec §12), which the host may display in place of drawing its own. `Commit`
/// (`C`) marks the first row of a commit in rendered log output; it carries the
/// commit id in the record's last field, where a diff row carries its file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum LineKind {
    Context,
    Added,
    Deleted,
    HunkHeader,
    FileHeader,
    Commit,
}

/// A run of rendered log rows belonging to one commit, as split by the `C`
/// records: a record starts a new block and the rows that follow it, up to the
/// next record, are that commit's.
#[derive(Debug, PartialEq)]
pub(crate) struct CommitBlock<'a> {
    /// The commit id, or `None` for rows preceding the first record.
    pub commit: Option<&'a str>,
    pub rows: &'a [ParsedLine],
}

/// Split rendered log rows into per-commit blocks.
pub(crate) fn commit_blocks(lines: &[ParsedLine]) -> Vec<CommitBlock<'_>> {
    let mut starts: Vec<(usize, Option<&str>)> = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        if let Some(record) = line
            .records
            .iter()
            .find(|record| record.kind == LineKind::Commit)
        {
            let commit = record.file.as_str();
            let already_open = starts
                .last()
                .and_then(|&(_, open)| open)
                .is_some_and(|open| names_same_commit(open, commit));

            if !already_open {
                starts.push((i, Some(commit)));
            }
        } else if starts.is_empty() {
            starts.push((0, None));
        }
    }

    starts
        .iter()
        .enumerate()
        .map(|(n, &(start, commit))| CommitBlock {
            commit,
            rows: &lines[start..starts.get(n + 1).map_or(lines.len(), |&(next, _)| next)],
        })
        .collect()
}

/// Whether two ids name the same commit. The host names it as git gave it and
/// a renderer names it as git printed it, which is usually abbreviated, so one
/// being a prefix of the other is what "the same" means here.
fn names_same_commit(one: &str, other: &str) -> bool {
    !one.is_empty() && (one.starts_with(other) || other.starts_with(one))
}

/// The patch-space identity of a rendered line, recovered from its OSC-1717
/// record. `old_line` is present only for deletions (see spec §4.2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LineMetadata {
    pub kind: LineKind,
    pub new_line: u32,
    pub old_line: Option<u32>,
    pub file: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Hyperlink {
    pub range: Range<usize>,
    pub uri: String,
}

/// A single line of renderer output: its plain text (ANSI stripped, newline
/// excluded), the contiguous `(byte-range, style)` runs that tile it, and the
/// OSC-1717 records emitted for it. A row usually has one record; a side-by-side
/// row that fuses a change carries two (left = deletion, right = addition), and
/// decoration rows carry none. The first record is the row-granular identity;
/// all of them are the lines a row-granular action operates on.
#[derive(Debug, Default, Clone, PartialEq)]
pub(crate) struct ParsedLine {
    pub text: String,
    pub runs: Vec<(Range<usize>, Style)>,
    pub hyperlinks: Vec<Hyperlink>,
    pub records: Vec<LineMetadata>,
    /// The column each of `records` starts at: the width of the row's text before it. The
    /// renderer puts a record before the first cell of what it is drawn as (spec §6.1), so a
    /// side-by-side row's right column starts at its second record's column (spec §6.2).
    pub record_columns: Vec<usize>,
}

/// The result of parsing a renderer's output.
#[derive(Debug, Default)]
pub(crate) struct ParsedOutput {
    pub lines: Vec<ParsedLine>,
    /// The OSC-1717 protocol version the renderer negotiated, if it spoke the
    /// protocol at all (from the handshake record, spec §4.4). Consumed by the
    /// rendering integration to select metadata mode.
    pub protocol_version: Option<u32>,
}

/// Where each content line and hunk of a diff is, by what an OSC-1717 record
/// says of it, so that each rendered row is placed without searching the diff
/// for it. This is the bridge that lets staging operate on a freely
/// restructured render: the parsed diff stays the source of truth, and the
/// metadata only says which content line a row is.
pub(crate) struct DiffIndex {
    /// The first file of each path, old or new. A record names its file by
    /// path, and a path that a log of patches repeats is taken to be the first.
    files: HashMap<String, usize>,
    /// `(hunk_index, line_index)` by file, kind and line number, where
    /// `line_index` indexes the hunk's content lines (as [`crate::items`]
    /// does).
    lines: HashMap<(usize, LineKind, u32), (usize, usize)>,
    /// `hunk_index` by file and the hunk's first new-file line.
    hunks: HashMap<(usize, u32), usize>,
    /// For a diff the renderer draws as difftastic sees it, the lines drawn as unchanged that
    /// stand for a line the hunks remove and one they add (see [`Display::stands_for`]).
    stands_for: HashMap<(usize, u32), u32>,
}

impl DiffIndex {
    pub(crate) fn of(diff: &Diff) -> Self {
        let mut index = Self {
            files: HashMap::new(),
            lines: HashMap::new(),
            hunks: HashMap::new(),
            stands_for: diff
                .display
                .as_ref()
                .map(|display| display.stands_for.clone())
                .unwrap_or_default(),
        };

        for (file_index, file_diff) in diff.file_diffs.iter().enumerate() {
            index.index_file(diff, file_index, file_diff);
        }

        index
    }

    /// Index a single file of `diff`, with its own `stands_for` mapping.
    pub(crate) fn of_file(
        diff: &Diff,
        file_index: usize,
        stands_for: HashMap<(usize, u32), u32>,
    ) -> Self {
        let mut index = Self {
            files: HashMap::new(),
            lines: HashMap::new(),
            hunks: HashMap::new(),
            stands_for,
        };
        index.index_file(diff, file_index, &diff.file_diffs[file_index]);
        index
    }

    fn index_file(
        &mut self,
        diff: &Diff,
        file_index: usize,
        file_diff: &crate::gitu_diff::FileDiff,
    ) {
        for path in [&file_diff.header.new_file, &file_diff.header.old_file] {
            for label in path.labels(&diff.text) {
                self.files.entry(label.into_owned()).or_insert(file_index);
            }
        }

        for (hunk_index, hunk) in file_diff.hunks.iter().enumerate() {
            self.hunks
                .entry((file_index, hunk.header.new_line_start))
                .or_insert(hunk_index);

            // A line is placed by its new-file line, or if it is not in the new
            // file, by its line in the first parent that had it. In a combined
            // diff, two parents can lose different lines with the same number;
            // the first takes the place.
            let content = &diff.text[hunk.content.range.clone()];
            let mut new_num = hunk.header.new_line_start;
            let mut old_nums = hunk.header.old_line_starts.clone();
            for (line_index, line) in content.split_inclusive('\n').enumerate() {
                let Some(content_line) = hunk.header.content_line(line) else {
                    continue;
                };
                let key = match content_line {
                    ContentLine::Added => (LineKind::Added, new_num),
                    ContentLine::Removed { parent } => (LineKind::Deleted, old_nums[parent]),
                    ContentLine::Unchanged => (LineKind::Context, new_num),
                };
                self.lines
                    .entry((file_index, key.0, key.1))
                    .or_insert((hunk_index, line_index));

                for (parent, num) in old_nums.iter_mut().enumerate() {
                    if content_line.in_parent(parent, line) {
                        *num += 1;
                    }
                }
                if content_line.in_new() {
                    new_num += 1;
                }
            }
        }
    }

    /// A content line's position: `(file_index, hunk_index, line_index)`.
    /// Additions and context match on the new-file line number; deletions match
    /// on the old-file line number (two consecutive deletions share a new-file
    /// number, so only the old-file number distinguishes them — spec §5.3).
    pub(crate) fn line(&self, meta: &LineMetadata) -> Option<(usize, usize, usize)> {
        self.line_in(None, meta)
    }

    pub(crate) fn line_in(
        &self,
        current_file: Option<usize>,
        meta: &LineMetadata,
    ) -> Option<(usize, usize, usize)> {
        self.lines_in(current_file, meta).into_iter().next()
    }

    /// The content lines a rendered row is, as [`Self::line`]: one, or for a row drawn as
    /// unchanged that stands for a removed and an added line, those two.
    pub(crate) fn lines(&self, meta: &LineMetadata) -> Vec<(usize, usize, usize)> {
        self.lines_in(None, meta)
    }

    pub(crate) fn lines_in(
        &self,
        current_file: Option<usize>,
        meta: &LineMetadata,
    ) -> Vec<(usize, usize, usize)> {
        let Some(file) = current_file.or_else(|| self.files.get(&meta.file).copied()) else {
            return vec![];
        };
        if meta.kind == LineKind::Context
            && let Some(&old) = self.stands_for.get(&(file, meta.new_line))
        {
            return [(LineKind::Deleted, old), (LineKind::Added, meta.new_line)]
                .into_iter()
                .filter_map(|(kind, num)| self.lines.get(&(file, kind, num)))
                .map(|&(hunk, line)| (file, hunk, line))
                .collect();
        }
        self.line_of(file, meta).into_iter().collect()
    }

    /// Whether a rendered row is a removed or added line, or stands for them, rather than an
    /// unchanged one.
    pub(crate) fn is_change(&self, meta: &LineMetadata) -> bool {
        meta.kind != LineKind::Context
            || self
                .files
                .get(&meta.file)
                .is_some_and(|&file| self.stands_for.contains_key(&(file, meta.new_line)))
    }

    fn line_of(&self, file: usize, meta: &LineMetadata) -> Option<(usize, usize, usize)> {
        let num = match meta.kind {
            LineKind::Deleted => meta.old_line?,
            LineKind::Added | LineKind::Context => meta.new_line,
            _ => return None,
        };
        let &(hunk, line) = self.lines.get(&(file, meta.kind, num))?;
        Some((file, hunk, line))
    }

    /// An `h` (hunk-header) record's hunk: `(file_index, hunk_index)`, by its
    /// `new_line`, the hunk's first new-file line. Lets the host render the
    /// renderer's hunk header as the anchor for that hunk (collapse, whole-hunk
    /// staging) instead of drawing `@@`.
    pub(crate) fn hunk(&self, meta: &LineMetadata) -> Option<(usize, usize)> {
        self.hunk_in(None, meta)
    }

    pub(crate) fn hunk_in(
        &self,
        current_file: Option<usize>,
        meta: &LineMetadata,
    ) -> Option<(usize, usize)> {
        let file = current_file.or_else(|| self.files.get(&meta.file).copied())?;
        let &hunk = self.hunks.get(&(file, meta.new_line))?;
        Some((file, hunk))
    }
}

/// The first file at or after `from` that the file-header record `meta` names.
pub(crate) fn resolve_file(diff: &Diff, meta: &LineMetadata, from: usize) -> Option<usize> {
    (from..diff.file_diffs.len()).find(|&file_index| {
        let header = &diff.file_diffs[file_index].header;
        [&header.new_file, &header.old_file]
            .into_iter()
            .flat_map(|path| path.labels(&diff.text))
            .any(|label| meta.file == label)
    })
}

/// `GIT_CONFIG_PARAMETERS` for the renderer: those git was given, then delta's
/// relative-paths turned off. With relative-paths, from a subdirectory, delta
/// labels rows with paths relative to the subdirectory, which are not the
/// diff's paths, so gitu cannot place them.
pub(crate) fn config_parameters() -> String {
    let ours = "'delta.relative-paths=false'";
    match std::env::var("GIT_CONFIG_PARAMETERS") {
        Ok(given) if !given.is_empty() => format!("{given} {ours}"),
        _ => ours.to_owned(),
    }
}

/// [`config_parameters`], and, while changes are shown as difftastic sees them, delta's
/// `map-styles` for the colors gitu marks them with ([`crate::difftastic::map_styles`]), after
/// those the user's git config in `dir` gives. A `map-styles` in `GIT_CONFIG_PARAMETERS` as gitu
/// was given it is replaced.
fn renderer_config_parameters(params: &crate::items::RenderParams, dir: Option<&Path>) -> String {
    let given = config_parameters();
    if !params.difftastic {
        return given;
    }
    let map_styles = user_map_styles(dir)
        .into_iter()
        .chain([crate::difftastic::map_styles()])
        .collect::<Vec<_>>()
        .join(", ");
    format!("{given} 'delta.map-styles={map_styles}'")
}

/// The `map-styles` the user's git config gives delta, as read in the repository at `dir`.
fn user_map_styles(dir: Option<&Path>) -> Option<String> {
    let config = git2::Repository::discover(dir.unwrap_or(Path::new(".")))
        .and_then(|repo| repo.config())
        .or_else(|_| git2::Config::open_default())
        .ok()?;
    config.get_string("delta.map-styles").ok()
}

/// `command` as a process to start in `dir`, with the environment that tells it
/// the width, the protocol, the features in force, and the settings in
/// [`config_parameters`].
pub(crate) fn renderer_command(
    command: &[String],
    params: &crate::items::RenderParams,
    dir: Option<&Path>,
) -> Option<Command> {
    let (program, args) = command.split_first()?;

    let mut command = Command::new(program);
    command
        .args(args)
        .env("OSC1717", OSC1717_ADVERTISED)
        .env(
            "GIT_CONFIG_PARAMETERS",
            renderer_config_parameters(params, dir),
        )
        .envs(drawing_env(params));

    if let Some(dir) = dir {
        command.current_dir(dir);
    }

    Some(command)
}

/// Whether `path` has a markdown file extension.
pub(crate) fn is_markdown_path(path: &str) -> bool {
    std::path::Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| {
            matches!(
                e.to_ascii_lowercase().as_str(),
                "md" | "markdown" | "mdown" | "mkd"
            )
        })
}

/// Check that the configured markdown renderer command can be started.
pub(crate) fn check_markdown(command: &[String]) -> Result<(), String> {
    let Some((program, args)) = command.split_first() else {
        return Err(
            "No command runs the markdown renderer: set general.markdown_renderer.command"
                .to_owned(),
        );
    };
    match Command::new(program)
        .args(args)
        .arg("--version")
        .env("OSC1717", OSC1717_ADVERTISED)
        .output()
    {
        Ok(output) if output.status.success() => Ok(()),
        Ok(output) => Err(format!("{program} --version exited with {}", output.status)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(format!(
            "markdown renderer could not be started as {program}: program not found"
        )),
        Err(e) => Err(format!(
            "markdown renderer could not be started as {program}: {e}"
        )),
    }
}

/// Run the markdown renderer command on raw markdown `input` for `file_path` at `params`'s width.
pub(crate) fn run_markdown(
    command: &[String],
    input: &str,
    params: &crate::items::RenderParams,
    file_path: &str,
) -> Result<Option<String>, String> {
    let Some(program) = command.first() else {
        return Ok(None);
    };
    let Some(command) = markdown_renderer_command(command, params, file_path) else {
        return Ok(None);
    };
    run_command(program, command, Some(input))
}

/// `command` as a markdown renderer process for `file_path` at `params`'s width, speaking OSC 1717.
pub(crate) fn markdown_renderer_command(
    command: &[String],
    params: &crate::items::RenderParams,
    file_path: &str,
) -> Option<Command> {
    let (program, args) = command.split_first()?;
    let width = params.width().to_string();

    let mut command = Command::new(program);
    command
        .args(args)
        .args(["--columns", &width, "--file-name", file_path])
        .env("OSC1717", OSC1717_ADVERTISED)
        .env("COLUMNS", width);

    Some(command)
}

/// The width and the features in force, as delta takes them from its
/// environment: what makes a delta draw as gitu's screen is drawn.
pub(crate) fn drawing_env(params: &crate::items::RenderParams) -> Vec<(&'static str, String)> {
    let mut env = vec![("COLUMNS", params.width().to_string())];
    // In difftastic's view a line drawn as unchanged can stand for a removed and an added line,
    // and an added line can have only been rewrapped, so `+` and `-` markers could say the
    // opposite of the colors: they are turned off, after anything that turns them on.
    let features: Vec<String> = params
        .features
        .iter()
        .cloned()
        .chain(params.difftastic.then(|| "-plus-minus-markers".to_owned()))
        .collect();
    if let Some(features) = feature_overlay(&features) {
        env.push((FEATURES_VAR, features));
    }
    env
}

/// Run `command` in `dir`, feeding it `input` on stdin (a diff to render; the
/// log command takes none) and returning its stdout: `None` if there is no
/// command, and what to tell the user if it can't be started or exits
/// non-zero.
///
/// `params` supplies the width gitu will render the output into. A renderer that
/// reflows (delta side-by-side/wrapping) can't detect this over a pipe and
/// defaults too narrow, so it is exported as `COLUMNS`.
///
/// `params.features` are named renderer features chosen in-session, passed as
/// `DELTA_FEATURES` (see [`FEATURES_VAR`]).
pub(crate) fn run(
    command: &[String],
    input: Option<&str>,
    params: &crate::items::RenderParams,
    dir: Option<&Path>,
) -> Result<Option<String>, String> {
    run_with_env(command, input, params, dir, &[])
}

/// A renderer invocation prepared on the main thread so worker threads can run it without
/// touching non-`Send` screen state.
#[derive(Clone)]
pub(crate) struct RendererSpec {
    command: Vec<String>,
    config_parameters: String,
    drawing_env: Vec<(&'static str, String)>,
    dir: Option<std::path::PathBuf>,
}

impl RendererSpec {
    pub(crate) fn new(
        command: &[String],
        params: &crate::items::RenderParams,
        dir: Option<&Path>,
    ) -> Option<Self> {
        if command.is_empty() {
            return None;
        }
        Some(Self {
            command: command.to_vec(),
            config_parameters: renderer_config_parameters(params, dir),
            drawing_env: drawing_env(params),
            dir: dir.map(Path::to_path_buf),
        })
    }

    pub(crate) fn run(&self, input: &str) -> Result<Option<String>, String> {
        let Some((program, args)) = self.command.split_first() else {
            return Ok(None);
        };
        let mut command = Command::new(program);
        command
            .args(args)
            .env("OSC1717", OSC1717_ADVERTISED)
            .env("GIT_CONFIG_PARAMETERS", &self.config_parameters)
            .envs(self.drawing_env.iter().map(|(k, v)| (*k, v.as_str())));
        if let Some(dir) = &self.dir {
            command.current_dir(dir);
        }
        run_command(program, command, Some(input))
    }
}

/// [`run`], with `env` set for the renderer besides.
pub(crate) fn run_with_env(
    command: &[String],
    input: Option<&str>,
    params: &crate::items::RenderParams,
    dir: Option<&Path>,
    env: &[(&str, String)],
) -> Result<Option<String>, String> {
    let Some(program) = command.first() else {
        return Ok(None);
    };
    let Some(mut command) = renderer_command(command, params, dir) else {
        return Ok(None);
    };
    command.envs(env.iter().map(|(name, value)| (name, value)));
    run_command(program, command, input)
}

fn run_command(
    program: &str,
    mut command: Command,
    input: Option<&str>,
) -> Result<Option<String>, String> {
    command
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = command
        .spawn()
        .inspect_err(|e| log::warn!("renderer '{program}' failed to spawn: {e}"))
        .map_err(|e| not_started_message(program.as_ref(), &e))?;

    // Write stdin on a separate thread so a full stdout pipe can't deadlock us.
    let writer = input.map(|input| {
        let mut stdin = child.stdin.take().expect("stdin was piped");
        let input = input.to_owned();
        thread::spawn(move || stdin.write_all(input.as_bytes()))
    });

    let output = child.wait_with_output();
    if let Some(writer) = writer {
        let _ = writer.join();
    }
    let Ok(output) = output else {
        return Ok(None);
    };

    if !output.status.success() {
        log::warn!("renderer '{program}' exited with {}", output.status);
        return Err(failure_message(
            program.as_ref(),
            &String::from_utf8_lossy(&output.stderr),
            output.status,
        ));
    }

    Ok(Some(String::from_utf8_lossy(&output.stdout).into_owned()))
}

/// The renderer `program`'s name, as messages to the user call it.
fn name_of(program: &OsStr) -> std::borrow::Cow<'_, str> {
    Path::new(program)
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
}

/// What to tell the user when the renderer `program` could not be started.
pub(crate) fn not_started_message(program: &OsStr, error: &std::io::Error) -> String {
    let name = name_of(program);
    format!("{name} could not be started: {error}")
}

/// What to tell the user when the renderer `command` drew rows of a file that
/// `diff` does not have, whose rows gitu cannot place: the first such file.
pub(crate) fn unplaced_rows_message(
    command: &[String],
    diff: &Diff,
    lines: &[ParsedLine],
) -> Option<String> {
    let paths: std::collections::HashSet<std::borrow::Cow<'_, str>> = diff
        .file_diffs
        .iter()
        .flat_map(|file_diff| [&file_diff.header.old_file, &file_diff.header.new_file])
        .flat_map(|path| path.labels(&diff.text))
        .collect();
    let file = lines
        .iter()
        .flat_map(|line| &line.records)
        .find(|record| record.kind != LineKind::Commit && !paths.contains(record.file.as_str()))
        .map(|record| &record.file)?;
    let name = name_of(OsStr::new(command.first()?));
    Some(format!(
        "{name} drew rows for {file}, which is not a file in this diff. These rows are not shown."
    ))
}

/// What to tell the user when the renderer `program` exited unsuccessfully
/// with `status`, having said `said`: the first thing it said, else its status.
pub(crate) fn failure_message(
    program: &OsStr,
    said: &str,
    status: impl std::fmt::Display,
) -> String {
    let name = name_of(program);
    let reason = said
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map_or_else(|| format!("it exited with {status}"), str::to_owned);
    format!("{name} could not draw this view: {reason}. Check your {name} config.")
}

/// The value to give [`FEATURES_VAR`] for `features`, or `None` to leave the
/// variable unset so the user's configuration applies untouched. Feature names
/// are space-separated and may not themselves contain whitespace.
pub(crate) fn feature_overlay(features: &[String]) -> Option<String> {
    if features.is_empty() {
        return None;
    }
    let names: Vec<String> = features
        .iter()
        .map(|feature| deltas_name(feature))
        .collect();
    Some(format!("+{}", names.join(" ")))
}

/// delta's name for a feature gitu offers, or for its removal, `-name`.
pub(crate) fn deltas_name(feature: &str) -> String {
    match feature.strip_prefix('-') {
        Some(feature) => format!("-{}", deltas_name(feature)),
        None if feature == "plus-minus-markers" => "keep-plus-minus-markers".to_owned(),
        None => feature.to_owned(),
    }
}

/// The renderer features to offer: those gitu is configured with, in order. An
/// entry with `*` or `?` in it is a pattern, and stands for the features defined
/// in git config as `[delta "name"]` that it matches. Themes are left out:
/// they are chosen one at a time, by `renderer_themes`.
pub(crate) fn offered_features(
    configured: &[String],
    git_config: &git2::Config,
) -> Res<Vec<String>> {
    let defined = defined_features(git_config)?;
    let themes: Vec<String> = themes(git_config, &[])?
        .into_iter()
        .map(|theme| theme.name)
        .collect();
    let mut offered = Vec::new();
    for entry in configured {
        let names = match glob(entry) {
            Some(pattern) => defined
                .iter()
                .filter(|name| pattern.is_match(name))
                .cloned()
                .collect(),
            None => vec![entry.clone()],
        };
        for name in names {
            if !offered.contains(&name) && !themes.contains(&name) {
                offered.push(name);
            }
        }
    }

    Ok(offered)
}

/// Every feature defined in git config as `[delta "name"]`, sorted.
fn defined_features(git_config: &git2::Config) -> Res<Vec<String>> {
    let mut defined = features_with_key(git_config, |_| true)?;
    defined.sort();
    Ok(defined)
}

/// The themes defined in git config: as delta defines a theme, a feature that
/// sets `dark` or `light`. Sorted as `delta --show-themes` sorts them, ignoring
/// case, and followed by `builtin`, delta's own features, which set neither.
pub(crate) fn themes(git_config: &git2::Config, builtin: &[String]) -> Res<Vec<Theme>> {
    let names = features_with_key(git_config, |key| matches!(key, "dark" | "light"))?;
    let mut themes: Vec<Theme> = names
        .into_iter()
        .map(|name| {
            let set = |key: &str| {
                git_config
                    .get_bool(&format!("delta.{name}.{key}"))
                    .unwrap_or(false)
            };
            let mode = match (set("dark"), set("light")) {
                (true, false) => Some(ColorMode::Dark),
                (false, true) => Some(ColorMode::Light),
                _ => None,
            };
            Theme { name, mode }
        })
        .collect();
    themes.sort_by_key(|theme| theme.name.to_lowercase());
    for name in builtin {
        if !themes.iter().any(|theme| &theme.name == name) {
            themes.push(Theme {
                name: name.clone(),
                mode: None,
            });
        }
    }
    Ok(themes)
}

/// A theme, and the mode it is for if it says: `dark = false` or both set
/// says nothing.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Theme {
    pub(crate) name: String,
    pub(crate) mode: Option<ColorMode>,
}

/// The features defined in git config with a key that `key` accepts, each once.
fn features_with_key(git_config: &git2::Config, key: impl Fn(&str) -> bool) -> Res<Vec<String>> {
    let mut features = Vec::new();
    let mut entries = git_config.entries(None).map_err(Error::ReadGitConfig)?;
    while let Some(entry) = entries.next() {
        let entry = entry.map_err(Error::ReadGitConfig)?;
        if let Some((name, _)) = entry
            .name()
            .and_then(feature_and_key)
            .filter(|(_, held)| key(held))
            && !features.contains(&name)
        {
            features.push(name);
        }
    }
    Ok(features)
}

/// `entry` as a regex, if it is a pattern: `*` matches any run of characters
/// and `?` any one.
fn glob(entry: &str) -> Option<Regex> {
    if !entry.contains(['*', '?']) {
        return None;
    }

    let mut pattern = String::from("^");
    for c in entry.chars() {
        match c {
            '*' => pattern.push_str(".*"),
            '?' => pattern.push('.'),
            c => pattern.push_str(&regex::escape(c.encode_utf8(&mut [0; 4]))),
        }
    }
    pattern.push('$');
    Some(Regex::new(&pattern).expect("an escaped glob is a valid regex"))
}

/// The feature a `delta.<name>.<key>` config entry belongs to, and the key. A
/// subsection name may itself contain dots, so it is everything between the
/// section and the key.
fn feature_and_key(entry: &str) -> Option<(String, &str)> {
    let subsection_and_key = entry.strip_prefix("delta.")?;
    let (name, key) = subsection_and_key.rsplit_once('.')?;
    Some((name.to_owned(), key))
}

/// `text` with its escape sequences removed, as the plain text a parser needs.
/// git colours what it writes to a pager, and a diff parser reads nothing
/// through the escapes.
pub(crate) fn strip_ansi(text: &str) -> String {
    parse_ansi_lines(text)
        .lines
        .iter()
        .flat_map(|line| [line.text.as_str(), "\n"])
        .collect()
}

/// Parse ANSI-colored text into per-line styled runs, capturing any OSC-1717
/// diff-line-metadata records the renderer emitted.
pub(crate) fn parse_ansi_lines(output: &str) -> ParsedOutput {
    let mut performer = Performer::default();
    let mut parser = Parser::<DefaultCharAccumulator>::new();
    for &byte in output.as_bytes() {
        parser.advance(&mut performer, byte);
    }
    performer.finish()
}

#[derive(Default)]
struct Performer {
    lines: Vec<ParsedLine>,
    style: Style,
    text: String,
    runs: Vec<(Range<usize>, Style)>,
    /// Start offset and style of the run currently being accumulated.
    open: Option<(usize, Style)>,
    hyperlink: Option<(usize, String)>,
    hyperlinks: Vec<Hyperlink>,
    /// The OSC-1717 records seen on the current line, in emission order.
    records: Vec<LineMetadata>,
    /// The column each of `records` starts at.
    record_columns: Vec<usize>,
    /// Set when the current line carries the version-only handshake record. Its
    /// line is dropped, unless the renderer put content or another record on it.
    handshake_line: bool,
    protocol_version: Option<u32>,
}

impl Performer {
    fn end_line(&mut self) {
        self.finish_hyperlink();
        if let Some((start, style)) = self.open.take() {
            self.runs.push((start..self.text.len(), style));
        }
        let handshake_only =
            mem::take(&mut self.handshake_line) && self.text.is_empty() && self.records.is_empty();
        let line = ParsedLine {
            text: mem::take(&mut self.text),
            runs: mem::take(&mut self.runs),
            hyperlinks: mem::take(&mut self.hyperlinks),
            records: mem::take(&mut self.records),
            record_columns: mem::take(&mut self.record_columns),
        };
        if let Some((start, _)) = &mut self.hyperlink {
            *start = 0;
        }
        if !handshake_only {
            self.lines.push(line);
        }
    }

    fn finish(mut self) -> ParsedOutput {
        if !self.text.is_empty() || self.open.is_some() || !self.records.is_empty() {
            self.end_line();
        }
        ParsedOutput {
            lines: self.lines,
            protocol_version: self.protocol_version,
        }
    }

    fn set_hyperlink(&mut self, parts: &[&[u8]]) {
        self.finish_hyperlink();
        if let Some((start, style)) = self.open.take()
            && start < self.text.len()
        {
            self.runs.push((start..self.text.len(), style));
        }
        let uri = parts
            .iter()
            .map(|part| String::from_utf8_lossy(part))
            .collect::<Vec<_>>()
            .join(";");
        self.hyperlink = (!uri.is_empty()).then_some((self.text.len(), uri));
    }

    fn finish_hyperlink(&mut self) {
        if let Some((start, uri)) = &self.hyperlink
            && *start < self.text.len()
        {
            self.hyperlinks.push(Hyperlink {
                range: *start..self.text.len(),
                uri: uri.clone(),
            });
        }
    }
}

impl Perform for Performer {
    fn print(&mut self, c: char) {
        match self.open {
            Some((_, style)) if style == self.style => {}
            Some((start, style)) => {
                self.runs.push((start..self.text.len(), style));
                self.open = Some((self.text.len(), self.style));
            }
            None => self.open = Some((self.text.len(), self.style)),
        }
        self.text.push(c);
    }

    fn execute(&mut self, byte: u8) {
        // Tabs arrive as a C0 control but are content in a diff; keep them. `\r`
        // and other controls are dropped (the visual line excludes them too).
        match byte {
            b'\n' => self.end_line(),
            b'\t' => self.print('\t'),
            _ => {}
        }
    }

    fn csi_dispatch(&mut self, params: &Params, _intermediates: &[u8], _ignore: bool, action: u8) {
        if action == b'm' {
            let codes: Vec<u16> = params
                .iter()
                .flat_map(|group| group.iter().copied())
                .collect();
            apply_sgr(&mut self.style, &codes);
        }
    }

    fn osc_dispatch(&mut self, params: &[&[u8]], _bell_terminated: bool) {
        if let [b"8", _, uri @ ..] = params {
            self.set_hyperlink(uri);
            return;
        }
        if params.first() != Some(&b"1717".as_slice()) {
            return;
        }
        match params {
            // Handshake (spec §4.4): version only, no further fields.
            [_, version] => {
                self.protocol_version = parse_u32(version);
                self.handshake_line = true;
            }
            // Per-line record: version, type, new-line, old-line, file… (the file
            // is last and may itself contain ';', so rejoin the tail — spec §4.1).
            [_, version, kind, new_line, old_line, file_head @ ..] if !file_head.is_empty() => {
                self.protocol_version = self.protocol_version.or_else(|| parse_u32(version));
                if let Some(kind) = line_kind(kind) {
                    self.record_columns.push(self.text.width());
                    self.records.push(LineMetadata {
                        kind,
                        new_line: parse_u32(new_line).unwrap_or(0),
                        old_line: parse_u32(old_line),
                        file: file_head
                            .iter()
                            .map(|part| String::from_utf8_lossy(part))
                            .collect::<Vec<_>>()
                            .join(";"),
                    });
                }
            }
            _ => {}
        }
    }
}

fn parse_u32(bytes: &[u8]) -> Option<u32> {
    std::str::from_utf8(bytes).ok()?.parse().ok()
}

fn line_kind(bytes: &[u8]) -> Option<LineKind> {
    match bytes {
        b"c" => Some(LineKind::Context),
        b"a" => Some(LineKind::Added),
        b"d" => Some(LineKind::Deleted),
        b"h" => Some(LineKind::HunkHeader),
        b"f" => Some(LineKind::FileHeader),
        b"C" => Some(LineKind::Commit),
        _ => None, // Unknown type: treat the row as non-actionable (spec §5.1).
    }
}

/// Apply an SGR (Select Graphic Rendition) parameter list to `style`.
fn apply_sgr(style: &mut Style, codes: &[u16]) {
    if codes.is_empty() {
        *style = Style::new();
        return;
    }

    let mut i = 0;
    while i < codes.len() {
        match codes[i] {
            0 => *style = Style::new(),
            1 => style.add_modifier |= Modifier::BOLD,
            2 => style.add_modifier |= Modifier::DIM,
            3 => style.add_modifier |= Modifier::ITALIC,
            4 => style.add_modifier |= Modifier::UNDERLINED,
            7 => style.add_modifier |= Modifier::REVERSED,
            9 => style.add_modifier |= Modifier::CROSSED_OUT,
            22 => style.add_modifier.remove(Modifier::BOLD | Modifier::DIM),
            23 => style.add_modifier.remove(Modifier::ITALIC),
            24 => style.add_modifier.remove(Modifier::UNDERLINED),
            27 => style.add_modifier.remove(Modifier::REVERSED),
            29 => style.add_modifier.remove(Modifier::CROSSED_OUT),
            c @ 30..=37 => style.fg = Some(Color::Indexed((c - 30) as u8)),
            38 => match parse_extended_color(&codes[i + 1..]) {
                Some((color, advance)) => {
                    style.fg = Some(color);
                    i += advance;
                }
                None => break,
            },
            39 => style.fg = None,
            c @ 40..=47 => style.bg = Some(Color::Indexed((c - 40) as u8)),
            48 => match parse_extended_color(&codes[i + 1..]) {
                Some((color, advance)) => {
                    style.bg = Some(color);
                    i += advance;
                }
                None => break,
            },
            49 => style.bg = None,
            c @ 90..=97 => style.fg = Some(Color::Indexed((c - 90 + 8) as u8)),
            c @ 100..=107 => style.bg = Some(Color::Indexed((c - 100 + 8) as u8)),
            _ => {}
        }
        i += 1;
    }
}

/// Parse the tail of a `38`/`48` extended-color sequence, returning the color and
/// how many parameters after the `38`/`48` it consumed.
fn parse_extended_color(rest: &[u16]) -> Option<(Color, usize)> {
    match rest.first()? {
        2 => Some((
            Color::Rgb(
                *rest.get(1)? as u8,
                *rest.get(2)? as u8,
                *rest.get(3)? as u8,
            ),
            4,
        )),
        5 => Some((Color::Indexed(*rest.get(1)? as u8), 2)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::items::RenderParams;
    use crate::style::Color;

    /// delta is told not to draw `+` and `-` markers in difftastic's view, after any features that
    /// turn them on, since a line there can stand for a removed and an added line, or have only
    /// been rewrapped.
    #[test]
    fn plus_minus_markers_are_not_drawn_in_difftastics_view() {
        let params = crate::items::RenderParams {
            difftastic: true,
            ..params_with(&["plus-minus-markers"])
        };
        assert_eq!(
            run(&echo_features(), None, &params, None),
            Ok(Some(
                "+keep-plus-minus-markers -keep-plus-minus-markers".to_string()
            ))
        );
    }

    /// A renderer standing in for delta, reporting the features it was handed.
    fn echo_features() -> Vec<String> {
        ["sh", "-c", "printf '%s' \"$DELTA_FEATURES\""]
            .map(String::from)
            .to_vec()
    }

    /// With delta's relative-paths, from a subdirectory, delta labelled rows
    /// with paths relative to the subdirectory, which are not the diff's paths,
    /// and gitu showed each hunk with no lines. The renderer is told to turn it
    /// off, after any settings git was given.
    #[test]
    fn the_renderer_is_told_to_turn_off_relative_paths() {
        let echo_parameters = ["sh", "-c", "printf '%s' \"$GIT_CONFIG_PARAMETERS\""]
            .map(String::from)
            .to_vec();
        let parameters = |given: Option<&str>| {
            temp_env::with_var("GIT_CONFIG_PARAMETERS", given, || {
                run(&echo_parameters, None, &RenderParams::default(), None)
                    .unwrap()
                    .unwrap()
            })
        };
        assert_eq!(parameters(None), "'delta.relative-paths=false'");
        assert_eq!(
            parameters(Some("'user.name=x'")),
            "'user.name=x' 'delta.relative-paths=false'"
        );
    }

    fn params_with(features: &[&str]) -> RenderParams {
        RenderParams {
            features: features.iter().copied().map(String::from).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn selected_features_reach_the_renderer_as_an_overlay() {
        // The leading '+' is what makes it an overlay: delta adds these to the
        // features already in the user's git config rather than replacing them.
        assert_eq!(
            run(
                &echo_features(),
                None,
                &params_with(&["side-by-side"]),
                None
            ),
            Ok(Some("+side-by-side".to_string()))
        );
        assert_eq!(
            run(&echo_features(), None, &params_with(&["a", "b"]), None),
            Ok(Some("+a b".to_string()))
        );
    }

    /// A feature turned off reaches delta as `-name`, which removes it.
    #[test]
    fn a_feature_turned_off_reaches_delta_as_its_removal() {
        assert_eq!(
            run(
                &echo_features(),
                None,
                &params_with(&["-side-by-side", "-plus-minus-markers"]),
                None
            ),
            Ok(Some("+-side-by-side -keep-plus-minus-markers".to_string()))
        );
    }

    /// delta's `keep-plus-minus-markers` is `plus-minus-markers` in gitu.
    #[test]
    fn the_plus_minus_markers_reach_delta_by_deltas_name() {
        assert_eq!(
            run(
                &echo_features(),
                None,
                &params_with(&["plus-minus-markers", "side-by-side"]),
                None
            ),
            Ok(Some("+keep-plus-minus-markers side-by-side".to_string()))
        );
    }

    /// A renderer that cannot be started says why, as one that fails does.
    #[test]
    fn a_renderer_that_cannot_be_started_says_why() {
        let failed = run(
            &["/no/such/renderer".to_string()],
            Some("a\n"),
            &params_with(&[]),
            None,
        )
        .unwrap_err();
        assert!(
            failed.starts_with("renderer could not be started: "),
            "{failed}"
        );
    }

    #[test]
    fn selecting_no_features_leaves_the_variable_unset() {
        // Not "+": the user's configuration must apply entirely untouched.
        assert_eq!(
            run(&echo_features(), None, &params_with(&[]), None),
            Ok(Some(String::new()))
        );
    }

    fn git_config_of(text: &str) -> (temp_dir::TempDir, git2::Config) {
        let dir = temp_dir::TempDir::new().unwrap();
        let path = dir.path().join("config");
        std::fs::write(&path, text).unwrap();
        let config = git2::Config::open(&path).unwrap();
        (dir, config)
    }

    fn features_config() -> (temp_dir::TempDir, git2::Config) {
        git_config_of(
            "[delta]\n\
             \tnavigate = true\n\
             [delta \"my-theme\"]\n\
             \tline-numbers = true\n\
             \tsyntax-theme = Nord\n\
             [delta \"boxed\"]\n\
             \thunk-header-style = box\n",
        )
    }

    fn offered(configured: &[&str], git_config: &git2::Config) -> Vec<String> {
        let configured: Vec<String> = configured.iter().copied().map(String::from).collect();
        offered_features(&configured, git_config).unwrap()
    }

    /// A theme collection included into git config defines dozens of features,
    /// so the ones offered are the ones named.
    #[test]
    fn features_defined_in_git_config_are_offered_only_when_named() {
        let (_dir, git_config) = features_config();

        assert_eq!(offered(&["side-by-side"], &git_config), ["side-by-side"]);
    }

    /// A pattern names the features defined in git config that it matches.
    #[test]
    fn a_pattern_offers_the_features_in_git_config_it_matches() {
        let (_dir, git_config) = features_config();

        assert_eq!(
            offered(&["side-by-side", "*"], &git_config),
            ["side-by-side", "boxed", "my-theme"]
        );
        assert_eq!(offered(&["my-*"], &git_config), ["my-theme"]);
        assert_eq!(offered(&["?oxed"], &git_config), ["boxed"]);
    }

    /// A feature named in both places is one feature, kept where it was first
    /// named.
    #[test]
    fn a_feature_named_twice_is_offered_once() {
        let (_dir, git_config) = git_config_of("[delta \"side-by-side\"]\n\twidth = 100\n");

        assert_eq!(
            offered(&["side-by-side", "line-numbers", "*"], &git_config),
            ["side-by-side", "line-numbers"]
        );
    }

    #[test]
    fn parses_lines_tiling_text_with_colors() {
        // Red "fn", default " main"; then a plain line.
        let output = "\x1b[38;2;255;0;0mfn\x1b[0m main\nplain line\n";
        let lines = parse_ansi_lines(output).lines;

        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].text, "fn main");
        assert_eq!(lines[1].text, "plain line");

        // Runs must tile the whole line contiguously from 0.
        for line in &lines {
            let mut next = 0;
            for (range, _) in &line.runs {
                assert_eq!(range.start, next, "runs must be contiguous with no gaps");
                next = range.end;
            }
            assert_eq!(next, line.text.len(), "runs must cover the whole line");
        }

        let fg = lines[0]
            .runs
            .iter()
            .find(|(r, _)| lines[0].text[r.clone()] == *"fn")
            .map(|(_, s)| s.fg);
        assert_eq!(fg, Some(Some(Color::Rgb(255, 0, 0))));
    }

    #[test]
    fn preserves_tabs_and_markers() {
        let lines = parse_ansi_lines("\x1b[32m+\tlet x = 1;\x1b[0m\n").lines;
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].text, "+\tlet x = 1;");
    }

    #[test]
    fn parses_osc8_hyperlinks() {
        let line = &parse_ansi_lines(
            "plain \x1b]8;;file:///tmp/a.rs:12\x1b\\linked\x1b]8;;\x1b\\ plain\n",
        )
        .lines[0];

        assert_eq!(line.text, "plain linked plain");
        assert_eq!(
            line.hyperlinks,
            [Hyperlink {
                range: 6..12,
                uri: "file:///tmp/a.rs:12".into(),
            }]
        );
    }

    #[test]
    fn captures_osc1717_handshake_and_drops_its_line() {
        // Handshake record (version only) precedes the content, on its own line.
        let out = parse_ansi_lines("\x1b]1717;1\x1b\\\ncontent\n");
        assert_eq!(out.protocol_version, Some(1));
        // The empty handshake line is dropped; only real content remains.
        assert_eq!(out.lines.len(), 1);
        assert_eq!(out.lines[0].text, "content");
        assert_eq!(out.lines[0].records, vec![]);
    }

    #[test]
    fn attaches_per_line_records_to_following_line() {
        let out = parse_ansi_lines(
            "\x1b]1717;1\x1b\\\n\
             \x1b]1717;1;c;8;;src/foo.rs\x1b\\fn a() {}\n\
             \x1b]1717;1;d;10;11;src/foo.rs\x1b\\    let old = 1;\n\
             \x1b]1717;1;a;10;;src/foo.rs\x1b\\    let new = 1;\n",
        )
        .lines;

        assert_eq!(out.len(), 3);
        assert_eq!(out[0].text, "fn a() {}");
        assert_eq!(
            out[0].records,
            vec![LineMetadata {
                kind: LineKind::Context,
                new_line: 8,
                old_line: None,
                file: "src/foo.rs".into(),
            }]
        );
        assert_eq!(
            out[1].records,
            vec![LineMetadata {
                kind: LineKind::Deleted,
                new_line: 10,
                old_line: Some(11),
                file: "src/foo.rs".into(),
            }]
        );
        assert_eq!(out[2].records[0].kind, LineKind::Added);
    }

    #[test]
    fn side_by_side_row_keeps_both_records_in_order() {
        // A side-by-side row that fuses a change carries two records (left =
        // deletion, right = addition); both are kept, first is the identity.
        let out = parse_ansi_lines(
            "\x1b]1717;1;d;10;10;f.rs\x1b\\ old \x1b]1717;1;a;10;;f.rs\x1b\\ new \n",
        )
        .lines;
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].text, " old  new ");
        assert_eq!(out[0].records.len(), 2);
        assert_eq!(out[0].records[0].kind, LineKind::Deleted);
        assert_eq!(out[0].records[0].old_line, Some(10));
        assert_eq!(out[0].records[1].kind, LineKind::Added);
    }

    #[test]
    fn file_field_may_contain_semicolons() {
        let out = parse_ansi_lines("\x1b]1717;1;a;1;;weird;name.txt\x1b\\x\n").lines;
        assert_eq!(out[0].records[0].file, "weird;name.txt");
    }

    /// A commit record as the renderer emits it.
    fn commit_record(oid: &str) -> String {
        format!("\x1b]1717;1;C;;;{oid}\x1b\\")
    }

    #[test]
    fn keeps_a_handshake_line_that_also_carries_a_record() {
        // delta emits the handshake as its first output, so the first commit's
        // record shares that line; the commit it identifies must survive.
        let out = parse_ansi_lines(&format!(
            "\x1b]1717;1\x1b\\{}\n──\n▸ abc1234 summary\n",
            commit_record("abc1234def")
        ));
        assert_eq!(out.protocol_version, Some(1));
        assert_eq!(commit_blocks(&out.lines)[0].commit, Some("abc1234def"));
    }

    #[test]
    fn parses_commit_records() {
        let out = parse_ansi_lines(&format!(
            "{}▸ abc1234 summary\n",
            commit_record("abc1234def")
        ));
        assert_eq!(
            out.lines[0].records,
            vec![LineMetadata {
                kind: LineKind::Commit,
                new_line: 0,
                old_line: None,
                file: "abc1234def".into(),
            }]
        );
    }

    #[test]
    fn commit_blocks_start_at_each_commit_record() {
        // A commit's rows run from its record up to the next one; here each
        // commit's format emits the record on its own (blank) leading row.
        let out = parse_ansi_lines(&format!(
            "preamble\n\
             {}\n▸ aaa summary\n    body\n\
             {}\n▸ bbb summary\n",
            commit_record("aaa"),
            commit_record("bbb"),
        ));
        let blocks = commit_blocks(&out.lines);

        assert_eq!(blocks.len(), 3);
        assert_eq!(blocks[0].commit, None);
        assert_eq!(rows(&blocks[0]), vec!["preamble"]);
        assert_eq!(blocks[1].commit, Some("aaa"));
        assert_eq!(rows(&blocks[1]), vec!["", "▸ aaa summary", "    body"]);
        assert_eq!(blocks[2].commit, Some("bbb"));
        assert_eq!(rows(&blocks[2]), vec!["", "▸ bbb summary"]);
    }

    /// The host names the commit of each row it asked git to mark, and the
    /// renderer may name it again — abbreviated, as git prints it. Two names
    /// for one commit are one commit, not two, or its rows are split between
    /// them and whoever looks the commit up finds only part of it.
    #[test]
    fn a_commit_named_again_by_the_renderer_is_the_same_commit() {
        let out = parse_ansi_lines(&format!(
            "{}\n{}▸ aaa123 summary\n    body\n{}\n▸ bbb456 summary\n",
            commit_record("aaa123def"),
            commit_record("aaa123"),
            commit_record("bbb456789"),
        ));
        let blocks = commit_blocks(&out.lines);

        assert_eq!(blocks.len(), 2, "{blocks:?}");
        assert_eq!(blocks[0].commit, Some("aaa123def"));
        assert_eq!(rows(&blocks[0]), vec!["", "▸ aaa123 summary", "    body"]);
        assert_eq!(blocks[1].commit, Some("bbb456789"));
    }

    #[test]
    fn commit_blocks_of_unmarked_output_is_a_single_headless_block() {
        let out = parse_ansi_lines("no markers here\nat all\n");
        let blocks = commit_blocks(&out.lines);
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].commit, None);
        assert_eq!(rows(&blocks[0]), vec!["no markers here", "at all"]);
    }

    fn rows<'a>(block: &'a CommitBlock) -> Vec<&'a str> {
        block.rows.iter().map(|row| row.text.as_str()).collect()
    }

    fn diff_from(text: &str) -> crate::git::diff::Diff {
        crate::git::diff::Diff {
            text: text.to_string(),
            diff_type: crate::git::diff::DiffType::WorkdirToIndex,
            file_diffs: crate::gitu_diff::Parser::new(text).parse_diff().unwrap(),
            commit: None,
            display: None,
        }
    }

    #[test]
    fn the_index_places_a_content_line_by_its_identity() {
        let text = "diff --git a/src/foo.rs b/src/foo.rs\n\
                    index 1a2b3c4..5d6e7f8 100644\n\
                    --- a/src/foo.rs\n\
                    +++ b/src/foo.rs\n\
                    @@ -8,4 +8,4 @@ use std::io;\n\
                    \x20fn a() {}\n\
                    -    let old = 1;\n\
                    -    let old2 = 2;\n\
                    +    let new = 1;\n\
                    \x20ctx();\n";
        let index = DiffIndex::of(&diff_from(text));
        let m = |kind, new_line, old_line| LineMetadata {
            kind,
            new_line,
            old_line,
            file: "src/foo.rs".into(),
        };

        // Content lines, in order: 0=context fn a, 1=del old, 2=del old2, 3=add new, 4=context ctx.
        assert_eq!(index.line(&m(LineKind::Context, 8, None)), Some((0, 0, 0)));
        // Consecutive deletions share new-line 9; only old-line tells them apart.
        assert_eq!(
            index.line(&m(LineKind::Deleted, 9, Some(9))),
            Some((0, 0, 1))
        );
        assert_eq!(
            index.line(&m(LineKind::Deleted, 9, Some(10))),
            Some((0, 0, 2))
        );
        assert_eq!(index.line(&m(LineKind::Added, 9, None)), Some((0, 0, 3)));
        assert_eq!(index.line(&m(LineKind::Context, 10, None)), Some((0, 0, 4)));
        // Unknown file / missing line resolve to None.
        assert_eq!(index.line(&m(LineKind::Added, 999, None)), None);
    }

    #[test]
    fn parses_hunk_and_file_header_records() {
        let out = parse_ansi_lines(
            "\x1b]1717;1;f;;;src/foo.rs\x1b\\file header\n\
             \x1b]1717;1;h;8;;src/foo.rs\x1b\\hunk header\n",
        )
        .lines;
        assert_eq!(out[0].records[0].kind, LineKind::FileHeader);
        assert_eq!(out[0].records[0].old_line, None);
        assert_eq!(out[1].records[0].kind, LineKind::HunkHeader);
        assert_eq!(out[1].records[0].new_line, 8);
    }

    #[test]
    fn the_index_places_a_hunk_by_its_first_new_line() {
        let text = "diff --git a/f.rs b/f.rs\n\
                    index 1..2 100644\n\
                    --- a/f.rs\n\
                    +++ b/f.rs\n\
                    @@ -8,2 +8,2 @@\n\
                    -a\n\
                    +b\n\
                    @@ -40,2 +40,2 @@\n\
                    -c\n\
                    +d\n";
        let index = DiffIndex::of(&diff_from(text));
        let h = |new_line| LineMetadata {
            kind: LineKind::HunkHeader,
            new_line,
            old_line: None,
            file: "f.rs".into(),
        };
        assert_eq!(index.hunk(&h(8)), Some((0, 0)));
        assert_eq!(index.hunk(&h(40)), Some((0, 1)));
        assert_eq!(index.hunk(&h(999)), None);
    }

    #[test]
    fn format_lines_patch_stages_a_fused_change_both_sides() {
        // A side-by-side row fusing a modified line maps to the deletion (index 1)
        // and its non-adjacent replacement (index 3). Staging that set must keep
        // both, leaving the other deletion (index 2) as context.
        let text = "diff --git a/src/foo.rs b/src/foo.rs\n\
                    index 1a2b3c4..5d6e7f8 100644\n\
                    --- a/src/foo.rs\n\
                    +++ b/src/foo.rs\n\
                    @@ -8,4 +8,3 @@ use std::io;\n\
                    \x20fn a() {}\n\
                    -    let old = 1;\n\
                    -    let old2 = 2;\n\
                    +    let new = 1;\n\
                    \x20ctx();\n";
        let diff = diff_from(text);

        let patch = diff.format_lines_patch(0, 0, &[1, 3], crate::git::diff::PatchMode::Normal);

        assert!(patch.contains("-    let old = 1;"), "keeps the deletion");
        assert!(patch.contains("+    let new = 1;"), "keeps the replacement");
        // The unselected deletion becomes context (leading space, no '-').
        assert!(
            patch.contains("     let old2 = 2;"),
            "other deletion -> context"
        );
        assert!(!patch.contains("-    let old2 = 2;"));
    }
}
