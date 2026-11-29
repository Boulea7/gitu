//! difftastic's view of a diff, shown in place of git's.
//!
//! For each file whose two versions gitu can read, gitu runs difftastic on them and draws what
//! difftastic found changed, inside git's own hunks. A line is drawn once, as it is now, unless
//! something on it was removed: a line whose only change is an addition is drawn as an unchanged
//! line with the additions marked, and a line whose only change is to its layout (reindented,
//! rewrapped) is drawn once, as it is now, in its own style. Old lines that difftastic finds joined
//! into another line, with nothing on them changed, are not drawn.
//!
//! That is in unified layout. Side by side, where the renderer draws an unchanged line on both
//! sides, each side shows its own version's lines: a line changed only by an addition or in its
//! layout is drawn as the old line beside the new one, and old lines joined into another line are
//! drawn, as removed lines with nothing marked ([`Layout`]).
//!
//! What gitu draws is not a patch, and gitu does not stage from it: it stages from git's patch.
//! Each drawn line is a line of git's hunks, or stands for a line git's hunks remove and one they
//! add ([`Shown::stands_for`]), and staging it stages those lines.
//!
//! gitu draws difftastic's view only where it marks no more lines changed than git's does, region
//! by region between lines that both show as unchanged: difftastic pairs a function with the wrong
//! one when another is added before it, for instance, and then shows a rewritten function as new
//! throughout. Elsewhere, git's lines are drawn as git has them.
//!
//! The text given to the renderer marks how each changed line, and each changed token, is to be
//! drawn with colors that git does not use ([`Paint`]). [`map_styles`] tells delta which of its own
//! styles to draw each color in.

use crate::config::Config;
use crate::gitu_diff::FileDiff;
use crate::items::{ItemId, RenderParams};
use git2::{ObjectType, Oid, Repository};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex, mpsc};
use std::thread;

/// How a changed line, or part of one, is to be drawn. Each is marked in [`Shown::text`] by a
/// color that git does not use, which delta, not taking the line as git's own colored output,
/// draws in the style [`map_styles`] maps it to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Paint {
    /// A token difftastic found removed.
    MinusEmph,
    /// The rest of a removed line that something was removed from.
    MinusNonEmph,
    /// A removed line changed throughout.
    Minus,
    /// A token difftastic found added.
    PlusEmph,
    /// The rest of a line that something was added to.
    PlusNonEmph,
    /// An added line changed throughout.
    Plus,
    /// A line whose only change is to its layout.
    Reformatted,
}

const PAINTS: [Paint; 7] = [
    Paint::MinusEmph,
    Paint::MinusNonEmph,
    Paint::Minus,
    Paint::PlusEmph,
    Paint::PlusNonEmph,
    Paint::Plus,
    Paint::Reformatted,
];

impl Paint {
    /// The 24-bit color marking this paint: near black, and so unlike any color git colors a diff
    /// with.
    fn rgb(self) -> (u8, u8, u8) {
        match self {
            Paint::MinusEmph => (1, 1, 1),
            Paint::MinusNonEmph => (1, 1, 2),
            Paint::Minus => (1, 1, 3),
            Paint::PlusEmph => (1, 2, 1),
            Paint::PlusNonEmph => (1, 2, 2),
            Paint::Plus => (1, 2, 3),
            Paint::Reformatted => (1, 3, 1),
        }
    }

    /// The delta style the color is drawn in. The unmarked parts of a changed line are drawn as
    /// unchanged text is, in zero-style: delta's non-emph styles are for the lines it pairs itself,
    /// where they keep a background so that a removed line with nothing marked still looks
    /// removed. A line whose only change is to its layout is drawn in italics, which delta's own
    /// styles do not use, so that a change to whitespace is seen.
    fn delta_style(self) -> &'static str {
        match self {
            Paint::MinusEmph => "minus-emph-style",
            Paint::MinusNonEmph => "zero-style",
            Paint::Minus => "minus-style",
            Paint::PlusEmph => "plus-emph-style",
            Paint::PlusNonEmph => "zero-style",
            Paint::Plus => "plus-style",
            Paint::Reformatted => "syntax italic",
        }
    }

    /// The escape sequence that sets the color.
    fn sgr(self) -> String {
        let (r, g, b) = self.rgb();
        format!("\x1b[38;2;{r};{g};{b}m")
    }
}

/// delta's `map-styles` for the colors in [`Shown::text`]: each to the delta style it is drawn in.
pub(crate) fn map_styles() -> String {
    PAINTS
        .iter()
        .map(|paint| {
            let (r, g, b) = paint.rgb();
            format!("#{r:02x}{g:02x}{b:02x} => {}", paint.delta_style())
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// A file's hunks as difftastic sees the change, for the renderer to draw.
#[derive(Debug, PartialEq)]
pub(crate) struct Shown {
    /// git's hunks, with difftastic's view of their lines.
    pub text: String,
    /// The lines drawn as unchanged that stand for a line git's hunks remove and one they add: by
    /// new-version line number, the old version's. Numbers count from 1.
    pub stands_for: HashMap<usize, usize>,
}

/// Lines drawn as unchanged that stand for a removed and an added line:
/// `(file_i, new_line) -> old_line`.
pub(crate) type StandsFor = HashMap<(usize, u32), u32>;

/// Configuration for running difftastic on a background thread.
#[derive(Clone)]
pub(crate) struct Options {
    pub repo_path: PathBuf,
    pub command: Vec<String>,
    pub layout: Layout,
}

/// The per-file slice of a git diff needed to run difftastic and the diff renderer on one file
/// on a background thread.
pub(crate) struct FileInput {
    file_i: usize,
    header: String,
    git_hunks: String,
    new_file_path: String,
}

impl FileInput {
    /// Returns `None` when the file has no hunks or is added/deleted (no two blob versions to
    /// compare).
    pub(crate) fn of(text: &str, file_diff: &FileDiff, file_i: usize) -> Option<Self> {
        let (first, last) = (file_diff.hunks.first()?, file_diff.hunks.last()?);
        let header = &text[file_diff.header.range.clone()];
        index_blob_ids(header)?;
        Some(Self {
            file_i,
            header: header.to_owned(),
            git_hunks: text[first.range.start..last.range.end].to_owned(),
            new_file_path: file_diff.header.new_file.fmt(text).into_owned(),
        })
    }
}

/// What the renderer draws for one file of `text`, `file_diff` at index `file_i`:
/// the file's header followed by difftastic's view of its hunks, and the `stands_for`
/// map for that file. Returns `None` if difftastic does not apply or fails (in which case
/// git's hunks are already what should be drawn).
pub(crate) fn display_file(
    repo: &Repository,
    text: &str,
    file_diff: &FileDiff,
    file_i: usize,
    command: &[String],
    layout: Layout,
) -> Option<(String, StandsFor)> {
    let input = FileInput::of(text, file_diff, file_i)?;
    display_file_input(repo, &input, command, layout)
}

fn display_file_input(
    repo: &Repository,
    input: &FileInput,
    command: &[String],
    layout: Layout,
) -> Option<(String, StandsFor)> {
    let job = Job::from_header(repo, &input.header, &input.new_file_path)?;
    let json = output(command, &job)?;
    let shown = view(&job.old, &job.new, &json, &input.git_hunks, layout)?;
    let mut single = String::with_capacity(input.header.len() + shown.text.len());
    single.push_str(&input.header);
    single.push_str(&shown.text);
    let stands_for = shown
        .stands_for
        .into_iter()
        .map(|(new, old)| ((input.file_i, new as u32), old as u32))
        .collect();
    Some((single, stands_for))
}

fn render_file_input(
    repo: &Repository,
    input: &FileInput,
    options: &Options,
    renderer: &crate::diff_renderer::RendererSpec,
) -> Option<(StandsFor, String)> {
    let (single_text, stands_for) =
        display_file_input(repo, input, &options.command, options.layout)?;
    let rendered = renderer.run(&single_text).ok()??;
    Some((stands_for, rendered))
}

/// Background worker pool that pre-renders folded files with difftastic + the diff renderer so
/// unfolding is instantaneous when ready, and blocks on (or prioritizes) a file unfolded before
/// its background job finishes.
pub(crate) struct Prefetch {
    options: Arc<Options>,
    renderer: Arc<crate::diff_renderer::RendererSpec>,
    shared: Arc<PrefetchShared>,
}

struct PrefetchShared {
    state: Mutex<PrefetchState>,
    cv: Condvar,
}

#[derive(Default)]
struct PrefetchState {
    abandoned: bool,
    active_workers: usize,
    queue: VecDeque<ItemId>,
    pending: HashMap<ItemId, FileInput>,
    in_flight: HashSet<ItemId>,
    done: HashMap<ItemId, Option<(StandsFor, String)>>,
}

impl Prefetch {
    pub(crate) fn new(options: Options, renderer: crate::diff_renderer::RendererSpec) -> Self {
        Self {
            options: Arc::new(options),
            renderer: Arc::new(renderer),
            shared: Arc::new(PrefetchShared {
                state: Mutex::new(PrefetchState::default()),
                cv: Condvar::new(),
            }),
        }
    }

    pub(crate) fn enqueue(&self, files: Vec<(ItemId, Option<FileInput>)>) {
        let spawn = {
            let mut state = self.shared.state.lock().unwrap();
            if state.abandoned {
                return;
            }
            for (id, input) in files {
                if state.pending.contains_key(&id)
                    || state.in_flight.contains(&id)
                    || state.done.contains_key(&id)
                {
                    continue;
                }
                match input {
                    Some(input) => {
                        state.queue.push_back(id);
                        state.pending.insert(id, input);
                    }
                    None => {
                        state.done.insert(id, None);
                    }
                }
            }
            let max_workers = thread::available_parallelism().map_or(4, |n| n.get());
            let needed = state
                .pending
                .len()
                .min(max_workers)
                .saturating_sub(state.active_workers);
            state.active_workers += needed;
            needed
        };

        for _ in 0..spawn {
            let options = Arc::clone(&self.options);
            let renderer = Arc::clone(&self.renderer);
            let shared = Arc::clone(&self.shared);
            thread::spawn(move || prefetch_worker(options, renderer, shared));
        }
    }

    /// Returns `Some(result)` if `id` is tracked by this prefetch (waiting if in flight, or
    /// claiming and running it immediately if still queued), or `None` if `id` was never queued.
    pub(crate) fn take_or_wait(
        &self,
        id: ItemId,
        repo: &Repository,
    ) -> Option<Option<(StandsFor, String)>> {
        enum Action {
            Ready(Option<(StandsFor, String)>),
            RunNow(FileInput),
            Wait,
            Unknown,
        }

        let action = {
            let mut state = self.shared.state.lock().unwrap();
            if let Some(result) = state.done.remove(&id) {
                Action::Ready(result)
            } else if let Some(input) = state.pending.remove(&id) {
                state.in_flight.insert(id);
                Action::RunNow(input)
            } else if state.in_flight.contains(&id) {
                Action::Wait
            } else {
                Action::Unknown
            }
        };

        match action {
            Action::Ready(result) => Some(result),
            Action::RunNow(input) => {
                let result = render_file_input(repo, &input, &self.options, &self.renderer);
                let mut state = self.shared.state.lock().unwrap();
                state.in_flight.remove(&id);
                self.shared.cv.notify_all();
                Some(result)
            }
            Action::Wait => {
                let mut state = self.shared.state.lock().unwrap();
                while state.in_flight.contains(&id)
                    && !state.done.contains_key(&id)
                    && !state.abandoned
                {
                    state = self.shared.cv.wait(state).unwrap();
                }
                Some(state.done.remove(&id).flatten())
            }
            Action::Unknown => None,
        }
    }
}

impl Drop for Prefetch {
    fn drop(&mut self) {
        let mut state = self.shared.state.lock().unwrap();
        state.abandoned = true;
        state.queue.clear();
        state.pending.clear();
        self.shared.cv.notify_all();
    }
}

fn prefetch_worker(
    options: Arc<Options>,
    renderer: Arc<crate::diff_renderer::RendererSpec>,
    shared: Arc<PrefetchShared>,
) {
    let repo = Repository::open(&options.repo_path).ok();
    loop {
        let next = {
            let mut state = shared.state.lock().unwrap();
            if state.abandoned {
                state.active_workers -= 1;
                shared.cv.notify_all();
                return;
            }
            let mut claimed = None;
            while let Some(id) = state.queue.pop_front() {
                if let Some(input) = state.pending.remove(&id) {
                    state.in_flight.insert(id);
                    claimed = Some((id, input));
                    break;
                }
            }
            let Some(claimed) = claimed else {
                state.active_workers -= 1;
                shared.cv.notify_all();
                return;
            };
            claimed
        };

        let (id, input) = next;
        let result = repo
            .as_ref()
            .and_then(|repo| render_file_input(repo, &input, &options, &renderer));

        let mut state = shared.state.lock().unwrap();
        state.in_flight.remove(&id);
        if !state.abandoned {
            state.done.insert(id, result);
        }
        shared.cv.notify_all();
    }
}

/// Runs difftastic in parallel on the modified files of `plain` (already ANSI-stripped)
/// and feeds each file's renderer input to `emit` in file order as soon as it is ready.
/// `emit` receives `(chunk, fed_bytes_in_plain, new_stands_for)` and returns `false` if
/// the stream was abandoned or the renderer stopped reading.
pub(crate) fn stream_display(
    options: &Options,
    plain: &str,
    file_diffs: &[FileDiff],
    is_abandoned: impl Fn() -> bool + Sync,
    mut emit: impl FnMut(&[u8], usize, HashMap<(usize, u32), u32>) -> bool,
) {
    let Ok(repo) = Repository::open(&options.repo_path) else {
        let _ = emit(plain.as_bytes(), plain.len(), HashMap::new());
        return;
    };
    let jobs: Vec<Option<Job>> = file_diffs
        .iter()
        .map(|file_diff| Job::of(&repo, plain, file_diff))
        .collect();
    let job_indices: Vec<usize> = jobs
        .iter()
        .enumerate()
        .filter_map(|(i, job)| job.is_some().then_some(i))
        .collect();

    let mut senders: Vec<Option<mpsc::SyncSender<Option<String>>>> =
        (0..file_diffs.len()).map(|_| None).collect();
    let mut receivers: Vec<Option<mpsc::Receiver<Option<String>>>> =
        (0..file_diffs.len()).map(|_| None).collect();
    for &i in &job_indices {
        let (tx, rx) = mpsc::sync_channel(1);
        senders[i] = Some(tx);
        receivers[i] = Some(rx);
    }
    let senders: Vec<Mutex<Option<mpsc::SyncSender<Option<String>>>>> =
        senders.into_iter().map(Mutex::new).collect();

    let next = AtomicUsize::new(0);
    let threads = thread::available_parallelism()
        .map_or(4, |n| n.get())
        .min(job_indices.len());

    thread::scope(|scope| {
        for _ in 0..threads {
            let jobs = &jobs;
            let job_indices = &job_indices;
            let senders = &senders;
            let next = &next;
            let is_abandoned = &is_abandoned;
            let command = &options.command;
            scope.spawn(move || {
                loop {
                    if is_abandoned() {
                        break;
                    }
                    let slot = next.fetch_add(1, Ordering::Relaxed);
                    let Some(&file_i) = job_indices.get(slot) else {
                        break;
                    };
                    let Some(job) = jobs[file_i].as_ref() else {
                        continue;
                    };
                    let json = output(command, job);
                    if let Some(tx) = senders[file_i].lock().unwrap().take() {
                        let _ = tx.send(json);
                    }
                }
            });
        }

        let mut copied = 0;
        if let Some(first_file) = file_diffs.first()
            && first_file.header.range.start > 0
        {
            let end = first_file.header.range.start;
            if !emit(&plain.as_bytes()[..end], end, HashMap::new()) {
                return;
            }
            copied = end;
        }

        for (file_i, file_diff) in file_diffs.iter().enumerate() {
            if is_abandoned() {
                return;
            }
            if let (Some(job), Some(rx)) = (jobs[file_i].as_ref(), receivers[file_i].take())
                && let Ok(Some(json)) = rx.recv()
                && let (Some(first), Some(last)) = (file_diff.hunks.first(), file_diff.hunks.last())
            {
                let git_hunks = &plain[first.range.start..last.range.end];
                if let Some(shown) = view(&job.old, &job.new, &json, git_hunks, options.layout) {
                    let stands_for = shown
                        .stands_for
                        .into_iter()
                        .map(|(new, old)| ((file_i, new as u32), old as u32))
                        .collect();
                    let mut chunk =
                        String::with_capacity((first.range.start - copied) + shown.text.len());
                    chunk.push_str(&plain[copied..first.range.start]);
                    chunk.push_str(&shown.text);
                    copied = last.range.end;
                    if !emit(chunk.as_bytes(), copied, stands_for) {
                        return;
                    }
                    continue;
                }
            }
            let end = file_diff.range.end;
            if !emit(&plain.as_bytes()[copied..end], end, HashMap::new()) {
                return;
            }
            copied = end;
        }

        if copied < plain.len() {
            let _ = emit(&plain.as_bytes()[copied..], plain.len(), HashMap::new());
        }
    });
}

/// Whether difftastic runs as `command` says: if not, what to tell the user.
pub(crate) fn check(command: &[String]) -> Result<(), String> {
    let Some((program, args)) = command.split_first() else {
        return Err("No command runs difftastic: set general.difftastic.command".to_owned());
    };
    match Command::new(program).args(args).arg("--version").output() {
        Ok(output) if output.status.success() => Ok(()),
        Ok(output) => Err(format!("{program} --version exited with {}", output.status)),
        // The OS's own message for a missing program differs between platforms.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(format!(
            "difftastic could not be started as {program}: program not found"
        )),
        Err(e) => Err(format!("difftastic could not be started as {program}: {e}")),
    }
}

/// The two versions of a file to run difftastic on.
struct Job {
    /// The file's name, by which difftastic tells its language.
    name: String,
    old: String,
    new: String,
    /// The versions' blob ids, by which difftastic's output for them is cached.
    ids: (Oid, Oid),
}

/// The two non-zero blob id prefixes from a file header's `index old..new` line.
fn index_blob_ids(header: &str) -> Option<(&str, &str)> {
    let ids = header
        .lines()
        .find_map(|line| line.strip_prefix("index "))?;
    let (old_id, new_id) = ids.split(' ').next()?.split_once("..")?;
    // An id of zeros says the version does not exist: the file is added or deleted.
    if [old_id, new_id]
        .iter()
        .any(|id| id.bytes().all(|byte| byte == b'0'))
    {
        return None;
    }
    Some((old_id, new_id))
}

impl Job {
    /// The versions of the file `file_diff` of `text` is a diff of, as its `index` line gives
    /// them: `None` if either does not exist, cannot be read, or is not UTF-8.
    fn of(repo: &Repository, text: &str, file_diff: &FileDiff) -> Option<Self> {
        let header = &text[file_diff.header.range.clone()];
        let path = file_diff.header.new_file.fmt(text);
        Self::from_header(repo, header, &path)
    }

    fn from_header(repo: &Repository, header: &str, path: &str) -> Option<Self> {
        let (old_id, new_id) = index_blob_ids(header)?;
        let (old_oid, old) = blob(repo, old_id)?;
        let (new_oid, new) = blob(repo, new_id).or_else(|| work_tree_file(repo, path, new_id))?;
        Some(Self {
            name: Path::new(path).file_name()?.to_string_lossy().into_owned(),
            old,
            new,
            ids: (old_oid, new_oid),
        })
    }
}

/// The blob `id`, perhaps abbreviated, names in `repo`.
fn blob(repo: &Repository, id: &str) -> Option<(Oid, String)> {
    let blob = repo
        .find_object_by_prefix(id, Some(ObjectType::Blob))
        .ok()?
        .peel_to_blob()
        .ok()?;
    Some((blob.id(), String::from_utf8(blob.content().to_vec()).ok()?))
}

/// The work tree's version of the file at `path`, if it is the blob `id`, as the new version of an
/// unstaged change is: git names it without writing it to the repository.
fn work_tree_file(repo: &Repository, path: &str, id: &str) -> Option<(Oid, String)> {
    let bytes = fs::read(repo.workdir()?.join(path)).ok()?;
    let oid = Oid::hash_object(ObjectType::Blob, &bytes).ok()?;
    if !oid.to_string().starts_with(id) {
        return None;
    }
    Some((oid, String::from_utf8(bytes).ok()?))
}

/// difftastic's output for `job`. A file's versions are run once a session: the outputs are kept,
/// all of them, until gitu exits.
fn output(command: &[String], job: &Job) -> Option<String> {
    type Cache = HashMap<(Vec<String>, String, Oid, Oid), String>;
    static CACHE: LazyLock<Mutex<Cache>> = LazyLock::new(Default::default);
    let key = (command.to_vec(), job.name.clone(), job.ids.0, job.ids.1);
    if let Some(json) = CACHE.lock().unwrap().get(&key) {
        return Some(json.clone());
    }
    let json = run(command, job)?;
    CACHE.lock().unwrap().insert(key, json.clone());
    Some(json)
}

/// Run difftastic on `job`'s versions, written to files named as the file is.
fn run(command: &[String], job: &Job) -> Option<String> {
    static RUNS: AtomicUsize = AtomicUsize::new(0);
    let (program, args) = command.split_first()?;
    let dir = std::env::temp_dir().join(format!(
        "gitu-difftastic-{}-{}",
        std::process::id(),
        RUNS.fetch_add(1, Ordering::Relaxed)
    ));
    let paths = ["old", "new"].map(|version| dir.join(version).join(&job.name));
    let written = paths
        .iter()
        .zip([&job.old, &job.new])
        .try_for_each(|(path, text)| {
            fs::create_dir_all(path.parent().expect("a file in a directory"))?;
            fs::write(path, text)
        });
    let output = written.and_then(|()| {
        Command::new(program)
            .args(args)
            .arg("--display=json")
            .args(&paths)
            .env("DFT_UNSTABLE", "yes")
            .output()
    });
    let _ = fs::remove_dir_all(&dir);
    let output = output
        .inspect_err(|e| log::warn!("difftastic could not be run: {e}"))
        .ok()?;
    if !output.status.success() {
        log::warn!(
            "difftastic exited with {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
        return None;
    }
    String::from_utf8(output.stdout).ok()
}

/// How the renderer lays out a diff.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Layout {
    /// A line to a row.
    Unified,
    /// The old version's lines on the left and the new version's on the right.
    SideBySide,
}

impl Layout {
    /// The layout the renderer draws in at the screen's width with the features in force, as
    /// the renderer says when it has said how to ask; otherwise side by side if its
    /// `side-by-side` feature is enabled, in the session or by the user's configuration. The
    /// renderer may still lay out some hunks a line to a row, as delta does with
    /// `side-by-side = hunk` for a hunk that only adds or only removes lines.
    pub(crate) fn of(params: &RenderParams, config: &Config, repo: &Repository) -> Self {
        let dir = repo.workdir().unwrap_or(repo.path());
        let renderer = &config.general.diff_renderer;
        let features = crate::diff_renderer::drawing_env(params)
            .into_iter()
            .find_map(|(name, value)| {
                (name == crate::diff_renderer::FEATURES_VAR).then_some(value)
            });
        let side_by_side = renderer
            .side_by_side
            .get(dir, features.as_deref(), params.width())
            .unwrap_or_else(|| {
                let enabled = renderer.enabled_features.get(dir);
                crate::ops::editor::is_enabled_in(&params.features, "side-by-side", &enabled)
            });
        if side_by_side {
            Layout::SideBySide
        } else {
            Layout::Unified
        }
    }
}

/// difftastic's view of the change from `old` to `new`, from its `json` output for them, drawn
/// inside `git_hunks`, git's hunks for the change: `None` if the output is not what gitu
/// understands, or difftastic pairs lines that are not in the same one of git's hunks, in which
/// case git's hunks are drawn as they are.
pub(crate) fn view(
    old: &str,
    new: &str,
    json: &str,
    git_hunks: &str,
    layout: Layout,
) -> Option<Shown> {
    let file: json::File = serde_json::from_str(json)
        .inspect_err(|e| log::warn!("difftastic's output is not what gitu expects: {e}"))
        .ok()?;
    let versions = [Version::of(old), Version::of(new)];
    let (git, git_hunks) = git(git_hunks, &versions)?;
    let (rows, changes) = match file.status {
        // A change only to layout: each line git's hunks change is drawn as such.
        json::Status::Unchanged => {
            let rows = git
                .into_iter()
                .map(|taken| Taken {
                    from_difftastic: true,
                    ..taken
                })
                .collect();
            (rows, Changes::new())
        }
        json::Status::Changed => {
            let changes = changes(&file.chunks, &versions)?;
            let difftastic: Vec<Taken> = rows(&file.aligned_lines, &versions)?
                .into_iter()
                .map(|row| Taken {
                    row,
                    changed: row.is_changed(&versions, &changes),
                    from_difftastic: true,
                })
                .collect();
            (fewer_changed(&difftastic, &git), changes)
        }
        // One version is empty: every line is added or removed, as git shows it.
        json::Status::Created | json::Status::Deleted => return None,
    };
    let drawn: Vec<Drawn> = rows
        .iter()
        .map(|taken| Drawn::of(taken, &versions, &changes))
        .collect();
    shown(&drawn, &versions, &git_hunks, layout)
}

/// A line's paint, and the ranges of the tokens on it in the emph paint of its version.
type Painted = (Paint, Vec<Range<usize>>);

/// How a row of the view is drawn.
enum Drawn {
    /// An old line difftastic finds joined into another line, with nothing on it changed: not
    /// drawn in unified layout, and drawn as removed with nothing marked side by side.
    Hidden { old: usize },
    /// An unchanged line, or a line drawn as unchanged with `paint`: one whose only change is an
    /// addition, or to its layout.
    Unchanged {
        old: usize,
        new: usize,
        paint: Option<Painted>,
    },
    /// A removed line, an added line, or both, each with its paint, if any: git's own lines have
    /// none, delta finding what changed on them itself.
    Changed {
        old: Option<(usize, Option<Painted>)>,
        new: Option<(usize, Option<Painted>)>,
    },
}

impl Drawn {
    fn of(taken: &Taken, versions: &[Version; 2], changes: &Changes) -> Self {
        let Row([old, new]) = taken.row;
        if !taken.changed {
            return Drawn::Unchanged {
                old: old.expect("an unchanged row has a line of each version"),
                new: new.expect("an unchanged row has a line of each version"),
                paint: None,
            };
        }
        if !taken.from_difftastic {
            return Drawn::Changed {
                old: old.map(|old| (old, None)),
                new: new.map(|new| (new, None)),
            };
        }
        let ranges = |version: usize, line: usize| {
            changes.get(&(version, line)).cloned().unwrap_or_default()
        };
        match (old, new) {
            (Some(old), Some(new)) => {
                let same_text = versions[OLD].lines[old] == versions[NEW].lines[new]
                    && versions[OLD].lacks_newline(old) == versions[NEW].lacks_newline(new);
                let (removed, added) = (ranges(OLD, old), ranges(NEW, new));
                if same_text {
                    Drawn::Unchanged {
                        old,
                        new,
                        paint: None,
                    }
                } else if !removed.is_empty()
                    || versions[OLD].lacks_newline(old) != versions[NEW].lacks_newline(new)
                {
                    Drawn::Changed {
                        old: Some((old, Some(painted(OLD, versions[OLD].lines[old], removed)))),
                        new: Some((new, Some(painted(NEW, versions[NEW].lines[new], added)))),
                    }
                } else if !added.is_empty() {
                    Drawn::Unchanged {
                        old,
                        new,
                        paint: Some(painted(NEW, versions[NEW].lines[new], added)),
                    }
                } else {
                    Drawn::Unchanged {
                        old,
                        new,
                        paint: Some((Paint::Reformatted, vec![])),
                    }
                }
            }
            (Some(old), None) => {
                let removed = ranges(OLD, old);
                if removed.is_empty() {
                    Drawn::Hidden { old }
                } else {
                    Drawn::Changed {
                        old: Some((old, Some(painted(OLD, versions[OLD].lines[old], removed)))),
                        new: None,
                    }
                }
            }
            (None, Some(new)) => {
                let added = ranges(NEW, new);
                let paint = if added.is_empty() {
                    (Paint::Reformatted, vec![])
                } else {
                    painted(NEW, versions[NEW].lines[new], added)
                };
                Drawn::Changed {
                    old: None,
                    new: Some((new, Some(paint))),
                }
            }
            (None, None) => unreachable!("a row has a line of one version or both"),
        }
    }

    /// The lines of each version the row is of.
    fn lines(&self) -> [Option<usize>; 2] {
        match self {
            Drawn::Hidden { old } => [Some(*old), None],
            Drawn::Unchanged { old, new, .. } => [Some(*old), Some(*new)],
            Drawn::Changed { old, new } => [old.as_ref().map(|o| o.0), new.as_ref().map(|n| n.0)],
        }
    }
}

/// The paint of a line of `version` with `text`, and the ranges of the tokens on it that changed:
/// changed throughout, or with changes on it.
fn painted(version: usize, text: &str, ranges: Vec<Range<usize>>) -> Painted {
    let changed_throughout = !ranges.is_empty()
        && text
            .char_indices()
            .all(|(i, c)| c.is_whitespace() || ranges.iter().any(|range| range.contains(&i)));
    match (version, changed_throughout) {
        (OLD, true) => (Paint::Minus, vec![]),
        (OLD, false) => (Paint::MinusNonEmph, ranges),
        (_, true) => (Paint::Plus, vec![]),
        (_, false) => (Paint::PlusNonEmph, ranges),
    }
}

/// `drawn`, rows covering every line of both `versions`, drawn inside `git_hunks`: `None` if a row
/// drawn as changed is not inside one of them, or a row's lines are in two.
///
/// In side by side, each side shows its own version's lines. A row drawn as unchanged with paint is
/// drawn as the old line, removed, and the new line, added, which the renderer draws beside each
/// other: as an unchanged row, the renderer would draw the new line on both sides. An old line
/// joined into another line is drawn, as a removed line with nothing marked.
///
/// In unified layout, an old line joined into another line is not drawn. The next line that counts
/// an old line then starts a new hunk, as a unified diff can skip old lines only by starting one.
fn shown(
    drawn: &[Drawn],
    versions: &[Version; 2],
    git_hunks: &[GitHunk],
    layout: Layout,
) -> Option<Shown> {
    let mut shown = Shown {
        text: String::new(),
        stands_for: HashMap::new(),
    };
    let mut rows = drawn.iter().peekable();
    for git_hunk in git_hunks {
        let inside = |row: &Drawn| {
            row.lines()
                .iter()
                .zip(&git_hunk.lines)
                .any(|(line, range)| line.is_some_and(|line| range.contains(&line)))
        };
        // Rows before the hunk are unchanged lines between hunks, which are not drawn.
        while let Some(row) = rows.next_if(|row| !inside(row)) {
            if !matches!(row, Drawn::Unchanged { paint: None, .. }) {
                return None;
            }
        }
        shown.text.push_str(&git_hunk.header);
        shown.text.push('\n');
        let mut next = git_hunk.lines.clone().map(|range| range.start);
        // Whether an old line has not been drawn since the last header: the next line that counts
        // an old line then needs one, or the renderer numbers it as the line not drawn.
        let mut hidden = false;
        // The header the view's current hunk needs, if it starts after a line not drawn: where in
        // the text it goes, the lines of each version it starts at, and how many of each are
        // drawn under it.
        let mut header: Option<(usize, [usize; 2], [usize; 2])> = None;
        while let Some(row) = rows.next_if(|row| inside(row)) {
            let lines = row.lines();
            if lines
                .iter()
                .zip(&git_hunk.lines)
                .any(|(line, range)| line.is_some_and(|line| !range.contains(&line)))
                || lines
                    .iter()
                    .zip(next)
                    .any(|(line, next)| line.is_some_and(|line| line != next))
            {
                return None;
            }
            let counts_old_line =
                !matches!(row, Drawn::Hidden { .. } | Drawn::Changed { old: None, .. });
            if hidden && counts_old_line {
                insert_header(&mut shown.text, header.take());
                header = Some((shown.text.len(), next, [0, 0]));
                hidden = false;
            }
            for version in [OLD, NEW] {
                next[version] += usize::from(lines[version].is_some());
                if let Some((_, _, counts)) = &mut header
                    && !matches!(row, Drawn::Hidden { .. })
                {
                    counts[version] += usize::from(lines[version].is_some());
                }
            }
            match row {
                Drawn::Hidden { old } if layout == Layout::SideBySide => {
                    let text = versions[OLD].lines[*old];
                    let paint = (Paint::MinusNonEmph, vec![]);
                    shown.text.push_str(&line('-', text, Some(&paint)));
                    no_newline_marker(&mut shown.text, versions[OLD].lacks_newline(*old));
                }
                Drawn::Hidden { .. } => hidden = true,
                Drawn::Unchanged {
                    old,
                    new,
                    paint: Some(paint),
                } if layout == Layout::SideBySide => {
                    let old_paint = match paint.0 {
                        Paint::Reformatted => (Paint::Reformatted, vec![]),
                        _ => (Paint::MinusNonEmph, vec![]),
                    };
                    for (version, marker, number, paint) in
                        [(OLD, '-', old, &old_paint), (NEW, '+', new, paint)]
                    {
                        let text = versions[version].lines[*number];
                        shown.text.push_str(&line(marker, text, Some(paint)));
                        no_newline_marker(
                            &mut shown.text,
                            versions[version].lacks_newline(*number),
                        );
                    }
                }
                Drawn::Unchanged { old, new, paint } => {
                    let text = versions[NEW].lines[*new];
                    shown.text.push_str(&line(' ', text, paint.as_ref()));
                    if paint.is_some() {
                        shown.stands_for.insert(new + 1, old + 1);
                    }
                    no_newline_marker(&mut shown.text, versions[NEW].lacks_newline(*new));
                }
                Drawn::Changed { old, new } => {
                    for (version, marker, line_and_paint) in [(OLD, '-', old), (NEW, '+', new)] {
                        let Some((number, paint)) = line_and_paint else {
                            continue;
                        };
                        let text = versions[version].lines[*number];
                        shown.text.push_str(&line(marker, text, paint.as_ref()));
                        no_newline_marker(
                            &mut shown.text,
                            versions[version].lacks_newline(*number),
                        );
                    }
                }
            }
        }
        insert_header(&mut shown.text, header);
    }
    if rows.any(|row| !matches!(row, Drawn::Unchanged { paint: None, .. })) {
        return None;
    }
    Some(shown)
}

/// Insert into `text` the hunk header `header` says: at its position, for the lines starting at
/// its 0-based line numbers, as many of each version as it counts, written as git writes them.
fn insert_header(text: &mut String, header: Option<(usize, [usize; 2], [usize; 2])>) {
    let Some((at, first, counts)) = header else {
        return;
    };
    let [old, new] = [OLD, NEW].map(|version| match counts[version] {
        // git numbers an empty range by the line before it.
        0 => format!("{},0", first[version]),
        1 => format!("{}", first[version] + 1),
        count => format!("{},{count}", first[version] + 1),
    });
    text.insert_str(at, &format!("@@ -{old} +{new} @@\n"));
}

fn no_newline_marker(text: &mut String, lacks_newline: bool) {
    if lacks_newline {
        text.push_str("\\ No newline at end of file\n");
    }
}

/// A line of the text for the renderer: `text` after `marker`, in `paint`, with the tokens at its
/// ranges in the emph paint of the same version, or as it is if it has no paint.
fn line(marker: char, text: &str, paint: Option<&Painted>) -> String {
    let Some((paint, ranges)) = paint else {
        return format!("{marker}{text}\n");
    };
    let emph = match paint {
        Paint::MinusNonEmph => Paint::MinusEmph,
        _ => Paint::PlusEmph,
    };
    let mut line = format!("{}{marker}", paint.sgr());
    let mut pos = 0;
    for range in ranges {
        line.push_str(&text[pos..range.start]);
        line.push_str(&emph.sgr());
        line.push_str(&text[range.clone()]);
        line.push_str(&paint.sgr());
        pos = range.end;
    }
    line.push_str(&text[pos..]);
    line.push_str("\x1b[0m\n");
    line
}

/// difftastic's JSON output for a file, as `--display=json` writes it with `DFT_UNSTABLE=yes`.
/// Line numbers count from 0, and a change's `start` and `end` are byte offsets into its line.
mod json {
    use serde::Deserialize;

    #[derive(Deserialize)]
    pub(super) struct File {
        /// Every line of both versions, each paired with a line of the other version or not, in
        /// order. Absent when one version is empty or nothing changed.
        #[serde(default)]
        pub aligned_lines: Vec<(Option<usize>, Option<usize>)>,
        /// The lines with changed tokens on them, grouped by where they are together.
        #[serde(default)]
        pub chunks: Vec<Vec<Line>>,
        pub status: Status,
    }

    #[derive(Deserialize, PartialEq)]
    #[serde(rename_all = "lowercase")]
    pub(super) enum Status {
        Unchanged,
        Changed,
        Created,
        Deleted,
    }

    #[derive(Deserialize)]
    pub(super) struct Line {
        pub lhs: Option<Side>,
        pub rhs: Option<Side>,
    }

    #[derive(Deserialize)]
    pub(super) struct Side {
        pub line_number: usize,
        pub changes: Vec<Change>,
    }

    #[derive(Deserialize)]
    pub(super) struct Change {
        pub start: usize,
        pub end: usize,
        /// The token's text.
        pub content: String,
    }
}

/// The old version of a file, or the new: `OLD` and `NEW` index the pair.
const OLD: usize = 0;
const NEW: usize = 1;

/// A version of a file, by line.
struct Version<'a> {
    /// The lines, without their newlines.
    lines: Vec<&'a str>,
    /// Whether the last line ends with a newline.
    ends_with_newline: bool,
}

impl<'a> Version<'a> {
    fn of(text: &'a str) -> Self {
        let ends_with_newline = text.is_empty() || text.ends_with('\n');
        let lines = match text.strip_suffix('\n') {
            _ if text.is_empty() => vec![],
            Some(body) => body.split('\n').collect(),
            None => text.split('\n').collect(),
        };
        Self {
            lines,
            ends_with_newline,
        }
    }

    /// Whether line `i` is the last, with no newline after it.
    fn lacks_newline(&self, i: usize) -> bool {
        !self.ends_with_newline && i + 1 == self.lines.len()
    }
}

/// A row of difftastic's pairing of the two versions' lines: a line of each, or of one.
#[derive(Clone, Copy)]
struct Row([Option<usize>; 2]);

/// The byte ranges of the tokens difftastic found changed, by version and line.
type Changes = HashMap<(usize, usize), Vec<Range<usize>>>;

impl Row {
    /// Whether the row is to be shown as removed and added lines rather than as a context line:
    /// it is not one line, the same in both versions, with nothing changed on it.
    fn is_changed(self, versions: &[Version; 2], changes: &Changes) -> bool {
        let Row([Some(old), Some(new)]) = self else {
            return true;
        };
        versions[OLD].lines[old] != versions[NEW].lines[new]
            || versions[OLD].lacks_newline(old) != versions[NEW].lacks_newline(new)
            || changes.contains_key(&(OLD, old))
            || changes.contains_key(&(NEW, new))
    }
}

/// difftastic's `aligned_lines` as rows: `None` unless every line of each version is in exactly
/// one row, in order, as a patch needs them to be.
fn rows(
    aligned_lines: &[(Option<usize>, Option<usize>)],
    versions: &[Version; 2],
) -> Option<Vec<Row>> {
    // difftastic numbers a line after the last newline, which is not a line of the patch.
    let rows: Vec<Row> = aligned_lines
        .iter()
        .map(|&(old, new)| {
            Row([
                old.filter(|&i| i < versions[OLD].lines.len()),
                new.filter(|&i| i < versions[NEW].lines.len()),
            ])
        })
        .filter(|Row(lines)| lines.iter().any(Option::is_some))
        .collect();
    let covers = |version: usize| {
        rows.iter()
            .filter_map(|Row(lines)| lines[version])
            .eq(0..versions[version].lines.len())
    };
    if !(covers(OLD) && covers(NEW)) {
        log::warn!("difftastic's pairing of lines does not cover both versions in order");
        return None;
    }
    Some(rows)
}

/// A row of the view, taken from difftastic's pairing of the lines or from git's hunks, and whether it
/// is shown as changed rather than as an unchanged line.
#[derive(Clone, Copy)]
struct Taken {
    row: Row,
    changed: bool,
    from_difftastic: bool,
}

/// One of git's hunks: the lines of each version it covers, by index, and its header.
struct GitHunk {
    lines: [Range<usize>; 2],
    /// The header line, without its newline.
    header: String,
}

/// git's `hunks` for the change between `versions`, as rows covering every line of both: the
/// hunks' lines, with the lines between hunks as context. `None` unless the hunks cover both
/// versions and each context line is the same in both, which it is not when git was asked to
/// ignore some changes, such as to whitespace.
fn git(hunks: &str, versions: &[Version; 2]) -> Option<(Vec<Taken>, Vec<GitHunk>)> {
    let mut rows = Vec::new();
    let mut git_hunks = Vec::new();
    // The next line of each version.
    let mut next = [0, 0];
    let context_to = |rows: &mut Vec<Taken>, next: &mut [usize; 2], old_end: usize| {
        while next[OLD] < old_end {
            rows.push(Taken {
                row: Row([Some(next[OLD]), Some(next[NEW])]),
                changed: false,
                from_difftastic: false,
            });
            next[OLD] += 1;
            next[NEW] += 1;
        }
    };
    for line in hunks.lines() {
        if let Some(header) = line.strip_prefix("@@ -") {
            let (ranges, _) = header.split_once(" @@")?;
            let (old, new) = ranges.split_once(" +")?;
            let lines = [old, new].map(|range| {
                let (start, count) = range.split_once(',').unwrap_or((range, "1"));
                let (start, count): (usize, usize) = (start.parse().ok()?, count.parse().ok()?);
                // An empty range starts at the line before it.
                let first = if count == 0 {
                    start
                } else {
                    start.checked_sub(1)?
                };
                Some(first..first + count)
            });
            let [Some(old), Some(new)] = lines else {
                return None;
            };
            // Between hunks, the lines are the same in both versions.
            if old.start < next[OLD]
                || new.start < next[NEW]
                || old.start - next[OLD] != new.start - next[NEW]
            {
                return None;
            }
            context_to(&mut rows, &mut next, old.start);
            git_hunks.push(GitHunk {
                lines: [old, new],
                header: line.to_owned(),
            });
            continue;
        }
        let (row, changed) = match line.chars().next() {
            Some(' ') => (Row([Some(next[OLD]), Some(next[NEW])]), false),
            Some('-') => (Row([Some(next[OLD]), None]), true),
            Some('+') => (Row([None, Some(next[NEW])]), true),
            // "\ No newline at end of file".
            _ => continue,
        };
        for version in [OLD, NEW] {
            next[version] += usize::from(row.0[version].is_some());
        }
        rows.push(Taken {
            row,
            changed,
            from_difftastic: false,
        });
    }
    let ends = [versions[OLD].lines.len(), versions[NEW].lines.len()];
    if next[OLD] > ends[OLD]
        || next[NEW] > ends[NEW]
        || ends[OLD] - next[OLD] != ends[NEW] - next[NEW]
    {
        return None;
    }
    context_to(&mut rows, &mut next, ends[OLD]);
    let fits = rows.iter().all(|shown| match shown.row {
        Row([Some(old), Some(new)]) => {
            versions[OLD].lines.get(old) == versions[NEW].lines.get(new)
                && versions[OLD].lacks_newline(old) == versions[NEW].lacks_newline(new)
        }
        Row([Some(old), None]) => old < versions[OLD].lines.len(),
        Row([None, Some(new)]) => new < versions[NEW].lines.len(),
        Row([None, None]) => false,
    });
    fits.then_some((rows, git_hunks))
}

/// The rows of `difftastic` and `git`, two pairings of the same versions' lines, taken from
/// whichever marks fewer lines changed, region by region: the regions are separated by the
/// lines both show as the same unchanged line. Where they mark as many, difftastic's are taken.
fn fewer_changed(difftastic: &[Taken], git: &[Taken]) -> Vec<Taken> {
    let unchanged = |rows: &[Taken]| -> HashMap<(usize, usize), usize> {
        rows.iter()
            .enumerate()
            .filter(|(_, shown)| !shown.changed)
            .filter_map(|(i, shown)| match shown.row {
                Row([Some(old), Some(new)]) => Some(((old, new), i)),
                _ => None,
            })
            .collect()
    };
    let in_difftastic = unchanged(difftastic);
    let mut both: Vec<[usize; 2]> = git
        .iter()
        .enumerate()
        .filter(|(_, shown)| !shown.changed)
        .filter_map(|(i, shown)| match shown.row {
            Row([Some(old), Some(new)]) => Some([*in_difftastic.get(&(old, new))?, i]),
            _ => None,
        })
        .collect();
    both.push([difftastic.len(), git.len()]);

    let changed_lines = |rows: &[Taken]| -> usize {
        rows.iter()
            .filter(|shown| shown.changed)
            .map(|shown| shown.row.0.iter().flatten().count())
            .sum()
    };
    let mut rows = Vec::new();
    let mut from = [0, 0];
    for [d, g] in both {
        let (in_difftastic, in_git) = (&difftastic[from[0]..d], &git[from[1]..g]);
        rows.extend(if changed_lines(in_difftastic) <= changed_lines(in_git) {
            in_difftastic
        } else {
            in_git
        });
        rows.extend(difftastic.get(d));
        from = [d + 1, g + 1];
    }
    rows
}

/// The tokens difftastic found changed, as byte ranges of their lines, with a run of changed
/// tokens separated only by whitespace made one range. A range that is not within its line is
/// left out, as difftastic gives for some tokens that span lines. `None` if a token is not at
/// its range, as when the output is for other versions of the file.
fn changes(chunks: &[Vec<json::Line>], versions: &[Version; 2]) -> Option<Changes> {
    let mut changes = Changes::new();
    for line in chunks.iter().flatten() {
        for (version, side) in [(OLD, &line.lhs), (NEW, &line.rhs)] {
            let Some(side) = side else { continue };
            let text = versions[version].lines.get(side.line_number)?;
            let ranges = changes.entry((version, side.line_number)).or_default();
            for change in &side.changes {
                let range = change.start..change.end;
                if range.is_empty() {
                    continue;
                }
                match text.get(range.clone()) {
                    Some(token) if token == change.content => ranges.push(range),
                    Some(_) => {
                        log::warn!("difftastic's output is not for the versions gitu has");
                        return None;
                    }
                    None => {}
                }
            }
        }
    }
    for ((version, line), ranges) in &mut changes {
        let text = versions[*version].lines[*line];
        ranges.sort_by_key(|range| range.start);
        let mut merged: Vec<Range<usize>> = Vec::new();
        for range in ranges.drain(..) {
            match merged.last_mut() {
                Some(last)
                    if range.start <= last.end || text[last.end..range.start].trim().is_empty() =>
                {
                    last.end = last.end.max(range.end);
                }
                _ => merged.push(range),
            }
        }
        *ranges = merged;
    }
    changes.retain(|_, ranges| !ranges.is_empty());
    Some(changes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    struct Fixture {
        old: &'static str,
        new: &'static str,
        json: &'static str,
        /// git's hunks for the change, as `git diff --no-index` gives them.
        git: &'static str,
    }

    macro_rules! fixture {
        ($name:literal) => {
            Fixture {
                old: include_str!(concat!("tests/fixtures/difftastic/", $name, "/old.rs")),
                new: include_str!(concat!("tests/fixtures/difftastic/", $name, "/new.rs")),
                json: include_str!(concat!("tests/fixtures/difftastic/", $name, "/difft.json")),
                git: include_str!(concat!("tests/fixtures/difftastic/", $name, "/git.diff")),
            }
        };
    }

    const FIXTURES: [(&str, Fixture); 7] = [
        ("rename", fixture!("rename")),
        ("match", fixture!("match")),
        ("no-newline", fixture!("no-newline")),
        ("insert", fixture!("insert")),
        ("reformat", fixture!("reformat")),
        ("wrong-function", fixture!("wrong-function")),
        ("join", fixture!("join")),
    ];

    /// Changes a view could misrepresent, beside those above.
    const MORE_FIXTURES: [(&str, Fixture); 12] = [
        ("optional-field", fixture!("optional-field")),
        ("remove-from-line", fixture!("remove-from-line")),
        ("delete-line", fixture!("delete-line")),
        ("swap-statements", fixture!("swap-statements")),
        ("replace-function", fixture!("replace-function")),
        ("change-and-blank-lines", fixture!("change-and-blank-lines")),
        ("newline-added", fixture!("newline-added")),
        ("comment-changed", fixture!("comment-changed")),
        ("multibyte", fixture!("multibyte")),
        ("tabs", fixture!("tabs")),
        ("crlf", fixture!("crlf")),
        ("join-then-change", fixture!("join-then-change")),
    ];

    /// Each fixture's `difft.json` is what the difftastic on `PATH` prints for it, so that the
    /// tests notice when a difftastic release changes its output. `make
    /// record-difftastic-fixtures` records them again. Without difftastic installed the test
    /// checks nothing, unless `GITU_REQUIRE_DIFFTASTIC` is set, as it is in CI.
    #[test]
    fn fixtures_are_difftastics_output() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/tests/fixtures/difftastic");
        let required = std::env::var_os("GITU_REQUIRE_DIFFTASTIC").is_some();
        let mut stale = vec![];
        for (name, fixture) in FIXTURES.iter().chain(&MORE_FIXTURES) {
            let output = Command::new("difft")
                .args(["--display=json", "old.rs", "new.rs"])
                .current_dir(dir.join(name))
                .env("DFT_UNSTABLE", "yes")
                .output();
            let output = match output {
                Ok(output) => output,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound && !required => return,
                Err(e) => panic!("difftastic could not be run: {e}"),
            };
            assert!(
                output.status.success(),
                "{name}: difft exited with {}",
                output.status
            );
            if String::from_utf8(output.stdout).unwrap() != fixture.json {
                stale.push(*name);
            }
        }
        assert!(
            stale.is_empty(),
            "difftastic's output differs from difft.json for {stale:?}: \
             run make record-difftastic-fixtures"
        );
    }

    fn shown(fixture: &Fixture) -> Shown {
        shown_in(fixture, Layout::Unified)
    }

    fn shown_in(fixture: &Fixture, layout: Layout) -> Shown {
        view(fixture.old, fixture.new, fixture.json, fixture.git, layout)
            .unwrap_or_else(|| panic!("expected difftastic's view"))
    }

    const LAYOUTS: [Layout; 2] = [Layout::Unified, Layout::SideBySide];

    /// `colored` with each changed line's colors written out: after its `-`, `+` or ` `, `!` for
    /// a line changed throughout, `.` for one with changes on it, which are in `⟦⟧`, and `~` for
    /// one whose only change is to its layout.
    fn legible(colored: &str) -> String {
        colored.split_inclusive('\n').map(legible_line).collect()
    }

    fn legible_line(line: &str) -> String {
        legible_painted_line(line)
    }

    fn legible_painted_line(line: &str) -> String {
        let paint_of = |code: &str| {
            PAINTS
                .into_iter()
                .find(|paint| paint.sgr() == format!("\x1b[{code}m"))
        };
        let Some(rest) = line.strip_prefix("\x1b[") else {
            return line.to_owned();
        };
        let (code, rest) = rest.split_once('m').unwrap();
        let tag = match paint_of(code) {
            Some(Paint::Minus | Paint::Plus) => '!',
            Some(Paint::MinusNonEmph | Paint::PlusNonEmph) => '.',
            Some(Paint::Reformatted) => '~',
            other => panic!("unexpected color for a whole line: {other:?}"),
        };
        let (marker, mut rest) = rest.split_at(1);
        let mut out = format!("{marker}{tag}");
        let mut in_emph = false;
        while let Some(start) = rest.find("\x1b[") {
            out.push_str(&rest[..start]);
            let (code, after) = rest[start + 2..].split_once('m').unwrap();
            let emph = matches!(paint_of(code), Some(Paint::MinusEmph | Paint::PlusEmph));
            match (in_emph, emph) {
                (false, true) => out.push('⟦'),
                (true, false) => out.push('⟧'),
                _ => {}
            }
            in_emph = emph;
            rest = after;
        }
        out.push_str(rest);
        out
    }

    /// The line numbers of git's hunks' removed, added and context lines.
    fn git_lines(git: &str) -> [Vec<usize>; 3] {
        let mut lines = [vec![], vec![], vec![]];
        let mut next = [0, 0];
        for line in git.lines() {
            if let Some(header) = line.strip_prefix("@@ -") {
                let (ranges, _) = header.split_once(" @@").unwrap();
                let (old, new) = ranges.split_once(" +").unwrap();
                for (version, range) in [old, new].into_iter().enumerate() {
                    let (start, count) = range.split_once(',').unwrap_or((range, "1"));
                    let (start, count): (usize, usize) =
                        (start.parse().unwrap(), count.parse().unwrap());
                    next[version] = if count == 0 { start + 1 } else { start };
                }
                continue;
            }
            match line.chars().next() {
                Some('-') => lines[0].push(next[0]),
                Some('+') => lines[1].push(next[1]),
                Some(' ') => lines[2].push(next[1]),
                _ => continue,
            }
            for (version, marker) in [(0, '+'), (1, '-')] {
                if !line.starts_with(marker) {
                    next[version] += 1;
                }
            }
        }
        lines
    }

    /// `text` without its color codes, and otherwise as it is.
    fn uncolored(text: &str) -> String {
        let mut out = String::new();
        let mut rest = text;
        while let Some(start) = rest.find("\x1b[") {
            out.push_str(&rest[..start]);
            rest = &rest[start..];
            rest = &rest[rest.find('m').unwrap() + 1..];
        }
        out.push_str(rest);
        out
    }

    /// The tokens of `text`: runs of word characters, and each other character but whitespace.
    fn tokens(text: &str) -> Vec<String> {
        let mut tokens = Vec::new();
        let mut word = String::new();
        for c in text.chars() {
            if c.is_alphanumeric() || c == '_' {
                word.push(c);
                continue;
            }
            if !word.is_empty() {
                tokens.push(std::mem::take(&mut word));
            }
            if !c.is_whitespace() {
                tokens.push(c.to_string());
            }
        }
        if !word.is_empty() {
            tokens.push(word);
        }
        tokens
    }

    /// What difftastic's view of a change tells the reader is true of the change, whatever
    /// difftastic found:
    /// - In each hunk, the lines drawn as unchanged or added, in order, are the new version's
    ///   lines, each once.
    /// - A line drawn as unchanged, with no paint, is unchanged: the old version has it at the
    ///   same place.
    /// - The tokens of an old line that is not drawn as removed are among the tokens of the new
    ///   version's lines in the hunk: nothing that was removed is drawn as kept.
    /// - Every line git's hunks remove is drawn as removed, drawn as unchanged in a line that stands
    ///   for it, or not drawn because its tokens are kept.
    /// - In unified layout, a line drawn as removed shows what was removed: it is removed
    ///   throughout, or a token on it is marked removed. Drawn with nothing marked, a removed line
    ///   looks unchanged, as if it were still there. In side by side, where the new version's lines
    ///   are drawn beside it, such a line has nothing removed from it: its tokens are among the new
    ///   version's lines in the hunk.
    #[test]
    fn what_the_view_shows_is_true() {
        let cases = FIXTURES
            .iter()
            .chain(&MORE_FIXTURES)
            .flat_map(|fixture| LAYOUTS.map(|layout| (fixture, layout)));
        for ((name, fixture), layout) in cases {
            let Some(shown) = view(fixture.old, fixture.new, fixture.json, fixture.git, layout)
            else {
                continue;
            };
            let versions = [Version::of(fixture.old), Version::of(fixture.new)];
            let [removed, _, _] = git_lines(fixture.git);
            let mut hunks: Vec<(std::ops::Range<usize>, std::ops::Range<usize>)> = vec![];
            for line in fixture.git.lines() {
                if let Some(header) = line.strip_prefix("@@ -") {
                    let (old, new) = header
                        .split_once(" @@")
                        .unwrap()
                        .0
                        .split_once(" +")
                        .unwrap();
                    let range = |range: &str| {
                        let (start, count) = range.split_once(',').unwrap_or((range, "1"));
                        let (start, count): (usize, usize) =
                            (start.parse().unwrap(), count.parse().unwrap());
                        let first = if count == 0 { start + 1 } else { start };
                        first..first + count
                    };
                    hunks.push((range(old), range(new)));
                }
            }
            let mut drawn_new: Vec<usize> = vec![];
            let mut drawn_removed: Vec<usize> = vec![];
            let mut next = [0, 0];
            // Old lines drawn as removed with nothing marked.
            let mut kept: Vec<usize> = vec![];
            for colored in shown.text.split_terminator('\n') {
                let line = uncolored(colored);
                let line = line.trim_end_matches('\n');
                if let Some(header) = line.strip_prefix("@@ -") {
                    let (old, new) = header
                        .split_once(" @@")
                        .unwrap()
                        .0
                        .split_once(" +")
                        .unwrap();
                    for (version, range) in [old, new].into_iter().enumerate() {
                        next[version] = range.split(',').next().unwrap().parse().unwrap();
                    }
                    continue;
                }
                if line.starts_with('\\') {
                    continue;
                }
                let (marker, content) = line.split_at(1);
                match marker {
                    "-" => {
                        let marked = !colored.starts_with('\x1b')
                            || colored.starts_with(&Paint::Minus.sgr())
                            || colored.contains(&Paint::MinusEmph.sgr());
                        assert!(
                            marked || layout == Layout::SideBySide,
                            "{name}, {layout:?}: {line:?} is drawn as removed with nothing on it \
                             marked"
                        );
                        if !marked {
                            kept.push(next[OLD]);
                        }
                        drawn_removed.push(next[OLD]);
                        next[OLD] += 1;
                    }
                    "+" => {
                        drawn_new.push(next[NEW]);
                        next[NEW] += 1;
                    }
                    _ => {
                        if !colored.starts_with('\x1b') {
                            assert_eq!(
                                versions[OLD].lines[next[OLD] - 1],
                                content,
                                "{name}: {line:?} is drawn as unchanged but line {} of the old \
                                 version is not the same",
                                next[OLD]
                            );
                        }
                        drawn_new.push(next[NEW]);
                        next[OLD] += 1;
                        next[NEW] += 1;
                    }
                }
            }
            for (old, new) in &hunks {
                let in_hunk: Vec<usize> = drawn_new
                    .iter()
                    .copied()
                    .filter(|n| new.contains(n))
                    .collect();
                assert_eq!(
                    in_hunk,
                    new.clone().collect::<Vec<_>>(),
                    "{name}: the new version's lines are not each drawn once"
                );
                let new_tokens: Vec<String> = new
                    .clone()
                    .flat_map(|n| tokens(versions[NEW].lines[n - 1]))
                    .collect();
                for line in old.clone().filter(|o| {
                    removed.contains(o) && (!drawn_removed.contains(o) || kept.contains(o))
                }) {
                    for token in tokens(versions[OLD].lines[line - 1]) {
                        assert!(
                            new_tokens.contains(&token),
                            "{name}: old line {line} is not drawn as removed, but its {token:?} \
                             is not in the new version"
                        );
                    }
                }
            }
        }
    }

    /// Each row of difftastic's view is what it claims to be: a removed row is the old version's
    /// line, removed in git's hunks; an added row is the new version's line, added in git's hunks;
    /// and an unchanged row is the new version's line, unchanged in git's hunks or standing for a
    /// line git's hunks remove and one they add.
    ///
    /// In side by side, where the renderer draws an unchanged row on both sides, an unchanged row is
    /// the line of each version at its place: each side shows its own version.
    #[test]
    fn every_row_is_the_line_it_is_shown_as() {
        let cases = FIXTURES
            .iter()
            .chain(&MORE_FIXTURES)
            .flat_map(|fixture| LAYOUTS.map(|layout| (fixture, layout)));
        for ((name, fixture), layout) in cases {
            let Some(shown) = view(fixture.old, fixture.new, fixture.json, fixture.git, layout)
            else {
                continue;
            };
            let [removed, added, context] = git_lines(fixture.git);
            let versions = [Version::of(fixture.old), Version::of(fixture.new)];
            let text = uncolored(&shown.text);
            let mut next = [0, 0];
            for line in text.split_terminator('\n') {
                if let Some(header) = line.strip_prefix("@@ -") {
                    let (old, new) = header
                        .split_once(" @@")
                        .unwrap()
                        .0
                        .split_once(" +")
                        .unwrap();
                    for (version, range) in [old, new].into_iter().enumerate() {
                        next[version] = range.split(',').next().unwrap().parse().unwrap();
                    }
                    continue;
                }
                if line.starts_with('\\') {
                    continue;
                }
                let (marker, content) = line.split_at(1);
                let (version, number) = match marker {
                    "-" => (OLD, next[OLD]),
                    _ => (NEW, next[NEW]),
                };
                assert_eq!(
                    versions[version].lines[number - 1],
                    content,
                    "{name}, {layout:?}: {line:?} is not line {number} of its version"
                );
                if marker == " " && layout == Layout::SideBySide {
                    assert_eq!(
                        versions[OLD].lines[next[OLD] - 1],
                        content,
                        "{name}: {line:?} is drawn on the old side, but is not line {} of the old \
                         version",
                        next[OLD]
                    );
                }
                let in_git = match marker {
                    "-" => removed.contains(&number),
                    "+" => added.contains(&number),
                    _ => {
                        context.contains(&number)
                            || shown
                                .stands_for
                                .get(&number)
                                .is_some_and(|old| removed.contains(old) && added.contains(&number))
                    }
                };
                assert!(
                    in_git,
                    "{name}, {layout:?}: {line:?} is not a line of git's hunks"
                );
                for (version, other) in [(OLD, "+"), (NEW, "-")] {
                    if marker != other {
                        next[version] += 1;
                    }
                }
            }
        }
    }

    #[test]
    fn a_renamed_variable_in_rewrapped_and_reindented_code() {
        let shown = shown(&FIXTURES[0].1);
        assert_eq!(
            legible(&shown.text),
            r#"@@ -1,6 +1,12 @@
 .fn load(p: &Path⟦, v: bool⟧) -> Cfg {
-!    // parse the file
+!    // parse the TOML file
-.    let ⟦c⟧ = parse(&read(p), Strict, None);
+.    let ⟦cfg⟧ = parse(
+~        &read(p),
+~        Strict,
+~        None,
+~    );
+!    if v {
-.    check(&⟦c⟧);
+.        check(&⟦cfg⟧);
-!    c
+!    }
+!    cfg
 }
"#
        );
        assert_eq!(shown.stands_for, HashMap::from([(1, 1)]));
    }

    /// In side by side, a line whose only change is an addition, or to its layout, is drawn as the
    /// old line beside the new one, so that each side shows its own version.
    #[test]
    fn side_by_side_shows_each_version_on_its_own_side() {
        let shown = shown_in(&FIXTURES[0].1, Layout::SideBySide);
        assert_eq!(
            legible(&shown.text),
            r#"@@ -1,6 +1,12 @@
-.fn load(p: &Path) -> Cfg {
+.fn load(p: &Path⟦, v: bool⟧) -> Cfg {
-!    // parse the file
+!    // parse the TOML file
-.    let ⟦c⟧ = parse(&read(p), Strict, None);
+.    let ⟦cfg⟧ = parse(
+~        &read(p),
+~        Strict,
+~        None,
+~    );
+!    if v {
-.    check(&⟦c⟧);
+.        check(&⟦cfg⟧);
-!    c
+!    }
+!    cfg
 }
"#
        );
        assert_eq!(shown.stands_for, HashMap::new());
    }

    #[test]
    fn a_boolean_expression_rewritten_as_a_match() {
        let shown = shown(&FIXTURES[1].1);
        assert_eq!(
            legible(&shown.text),
            r#"@@ -1,8 +1,12 @@
 impl StateMachine {
     fn test_submodule_short_line(&self) -> bool {
+!        match self.state {
-.        ⟦matches!(self.state,⟧ State::HunkHeader(_, _, _, _)⟦)⟧
+.            State::HunkHeader(_, _, _, _) ⟦=> {⟧
-.            ⟦&&⟧ self.line.starts_with("-Subproject commit ")
+.                self.line.starts_with("-Subproject commit ")
+!                    || self.line.starts_with("+Subproject commit ")
+!            }
-.            ⟦|| matches!(self.state,⟧ State::SubmoduleShort(_)⟦)⟧
+.            State::SubmoduleShort(_) ⟦=>⟧ self.line.starts_with("+Subproject commit ")⟦,⟧
-.                ⟦&&⟧ self.line.starts_with("+Subproject commit ")
+!            _ => false,
+!        }
     }
 }
"#
        );
    }

    #[test]
    fn a_last_line_without_a_newline() {
        let shown = shown(&FIXTURES[2].1);
        assert_eq!(
            legible(&shown.text),
            "@@ -1,3 +1,3 @@
 fn f() {
-.    ⟦a⟧();
+.    ⟦b⟧();
 }
\\ No newline at end of file
"
        );
    }

    #[test]
    fn an_added_line() {
        let shown = shown(&FIXTURES[3].1);
        assert_eq!(
            legible(&shown.text),
            "@@ -1,2 +1,3 @@
 fn f() {}
+!fn g() {}
 fn h() {}
"
        );
    }

    /// A change only to layout is shown as the new version's lines, marked as such, and not as
    /// the old version's lines as well.
    #[test]
    fn a_change_only_to_layout() {
        let shown = shown(&FIXTURES[4].1);
        assert_eq!(
            legible(&shown.text),
            "@@ -1 +1,3 @@
+~fn f() {
+~    g();
+~}
"
        );
    }

    /// Old lines joined into a new line, with nothing changed on them, are not shown: the new
    /// line is.
    #[test]
    fn lines_joined_into_one() {
        let shown = shown(&FIXTURES[6].1);
        assert_eq!(
            legible(&shown.text),
            "@@ -1,6 +1,3 @@
 fn f() {
-.    let ⟦x⟧ = add(
+.    let ⟦y⟧ = add(a, b);
@@ -6 +3 @@
 }
"
        );
    }

    /// A hunk header after a line that is not drawn counts the lines of each version under it, as
    /// delta, drawing a hunk side by side only if it removes and adds lines, reads that many.
    #[test]
    fn a_hunk_after_a_line_not_drawn_counts_its_lines() {
        let shown = shown(&MORE_FIXTURES[11].1);
        assert_eq!(
            legible(&shown.text),
            "@@ -1,7 +1,4 @@
 fn f() {
-.    let ⟦x⟧ = add(
+.    let ⟦y⟧ = add(a, b);
@@ -6,2 +3,2 @@
-.    g(⟦x⟧);
+.    g(⟦y⟧);
 }
"
        );
    }

    /// In side by side, old lines joined into another line are drawn, as removed lines with
    /// nothing marked, beside the line they were joined into: git's hunk stays one hunk, which
    /// delta draws side by side.
    #[test]
    fn side_by_side_draws_lines_joined_into_one() {
        let shown = shown_in(&MORE_FIXTURES[11].1, Layout::SideBySide);
        assert_eq!(
            legible(&shown.text),
            "@@ -1,7 +1,4 @@
 fn f() {
-.    let ⟦x⟧ = add(
+.    let ⟦y⟧ = add(a, b);
-.        a,
-.        b,
-.    );
-.    g(⟦x⟧);
+.    g(⟦y⟧);
 }
"
        );
    }

    #[test]
    fn git_where_difftastic_marks_more_lines_changed() {
        let text = uncolored(&shown(&FIXTURES[5].1).text);
        assert!(
            text.contains(
                "\n     pub fn handle_submodule_short_line(&mut self) -> std::io::Result<bool> {\n"
            ),
            "{text}"
        );
        assert!(
            text.contains(
                "+        match self.state {\n-        matches!(self.state, State::HunkHeader(_, _, _, _))\n"
            ),
            "{text}"
        );
    }

    /// The view's hunks are git's, headed as git heads them.
    #[test]
    fn hunks_are_headed_as_git_heads_them() {
        let text = uncolored(&shown(&FIXTURES[5].1).text);
        let header = text.lines().next().unwrap();
        assert_eq!(
            header,
            "@@ -35,63 +35,89 @@ fn submodule_log_osc(&self) -> String {"
        );
    }

    /// The unmarked parts of a line difftastic finds changed are drawn as unchanged text is, in
    /// delta's zero-style, whatever delta's styles for the lines it pairs itself are.
    #[test]
    fn unmarked_parts_of_changed_lines_are_drawn_as_unchanged_text() {
        let map_styles = map_styles();
        for paint in [Paint::MinusNonEmph, Paint::PlusNonEmph] {
            let (r, g, b) = paint.rgb();
            assert!(
                map_styles.contains(&format!("#{r:02x}{g:02x}{b:02x} => zero-style")),
                "{paint:?}: {map_styles}"
            );
        }
    }

    /// Output for other versions, whose changed tokens are not at the lines and columns it says,
    /// is not used, even where the lines it pairs exist.
    #[test]
    fn output_for_other_versions_is_not_used() {
        let fixture = &FIXTURES[1].1;
        let new = fixture.new.replace("match self.state", "mutch self.state");
        assert!(
            view(
                fixture.old,
                &new,
                fixture.json,
                fixture.git,
                Layout::Unified
            )
            .is_none()
        );
    }
}
