use crate::Res;
use crate::config::{Config, FileHeader};
use crate::error::Error;
use crate::git::diff::{Diff, DiffType};
use crate::gitu_diff;
use crate::item_data::ItemData;
use crate::item_data::Ref;
use crate::rebase_todo::{RebaseTodo, TodoAction, TodoEntry};
use crate::style::{Color, Style};
use git2::Oid;
use git2::Repository;
use regex::Regex;
use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::hash::DefaultHasher;
use std::hash::Hash;
use std::hash::Hasher;
use std::iter;
use std::ops::Range;
use std::process::Command;
use std::rc::Rc;
use std::sync::Arc;
use std::time::SystemTime;

pub type ItemId = u64;

/// A pre-rendered line as owned styled spans (e.g. one row of a renderer's output).
pub(crate) type RenderedRow = Vec<(String, Style)>;

/// Everything a screen's rows depend on besides the repository: the viewport
/// they must fit, and the renderer features in force.
#[derive(Default, Clone)]
pub(crate) struct RenderParams {
    pub size: (u16, u16),
    /// Named renderer features overlaying the user's own configuration, chosen
    /// in-session. Empty means their configuration alone.
    pub features: Rc<[String]>,
    /// How much of a file to ask git for around each change (`-U8`, `-W`),
    /// chosen in-session. `None` is git's own default.
    pub context: Option<Rc<str>>,
    /// Whether to show changes as difftastic sees them ([`crate::difftastic`]) rather than as
    /// git does.
    pub difftastic: bool,
    /// When `difftastic` is on and files start folded, whether all files have been unfolded
    /// (so difftastic should stream across the whole diff instead of running lazily on unfold).
    pub difftastic_all: bool,
    /// Whether to render newly added markdown files in diffs with `markdown_renderer.command`.
    pub markdown: bool,
    /// Whether rows may be shown before they are all drawn, the rest following
    /// when they are. Off in tests, which want a screen all there at once.
    pub streaming: bool,
    /// The config in force, which follows the features in force, since delta's config can set
    /// the TUI's settings in a feature.
    pub config: Arc<Config>,
}

impl RenderParams {
    /// Columns to render a row into: the viewport width less the 1-char gutter,
    /// and one more so a renderer that pads rows to full width (delta
    /// side-by-side) doesn't reach the edge, where the overflow guard would clip
    /// it.
    pub(crate) fn width(&self) -> usize {
        (self.size.0 as usize).saturating_sub(2)
    }
}

#[derive(Default, Clone, Debug)]
pub(crate) struct Item {
    pub(crate) id: ItemId,
    pub(crate) default_collapsed: bool,
    pub(crate) depth: usize,
    pub(crate) unselectable: bool,
    pub(crate) data: ItemData,
    /// Pre-rendered styled spans (e.g. a diff row from an external renderer),
    /// used verbatim by [`crate::ui::item::layout_item`] in place of `data`.
    pub(crate) rendered: Option<Rc<RenderedRow>>,
    /// The row shown in place of the item and everything under it while it is
    /// folded (e.g. a file's line of a diffstat).
    pub(crate) folded: Option<Rc<RenderedRow>>,
    /// The row shown in place of the item's own while it is unfolded, as a
    /// file's line of a diffstat heads it, unless the screen is showing the
    /// renderer's headers.
    pub(crate) header: Option<Rc<RenderedRow>>,
    /// Whether this is decoration drawn above the next item that is not, and so
    /// hidden while that item shows a row in place of its own.
    pub(crate) decorates_next: bool,
    /// Whether this is decoration drawn below the previous item that is not, and
    /// so hidden while that item shows a row in place of its own.
    pub(crate) decorates_previous: bool,
    /// The item whose fold this one takes when it is new to the screen, if
    /// the screen has had that item.
    pub(crate) folds_like: Option<ItemId>,
}

/// Build the items for a diff drawn by the configured renderer.
pub(crate) fn create_diff_items(
    config: &Config,
    params: &RenderParams,
    diff: &Rc<Diff>,
    depth: usize,
    default_collapsed: bool,
    commit: Option<String>,
) -> Vec<Item> {
    let (rendered, failed) = match (!config.general.diff_renderer.command.is_empty()
        && !diff.text.is_empty())
    .then(|| {
        crate::diff_renderer::run(
            &config.general.diff_renderer.command,
            Some(diff.renderer_input()),
            params,
            None,
        )
    }) {
        Some(Ok(rendered)) => (rendered, None),
        Some(Err(failed)) => (None, Some(failed)),
        None => (None, None),
    };
    let items = drawn_diff_items(
        config,
        params,
        diff,
        rendered.as_deref(),
        false,
        depth,
        default_collapsed,
        commit,
    );
    failed
        .map(|failed| error_row(config, failed))
        .into_iter()
        .chain(headed_as_configured(config, params, items))
        .collect()
}

/// A diff's items with each file headed as `general.file_header` says.
pub(crate) fn headed_as_configured(
    config: &Config,
    params: &RenderParams,
    items: Vec<Item>,
) -> Vec<Item> {
    match config.general.file_header {
        FileHeader::Delta => items,
        FileHeader::Stat => headed_by_counted_stat(items, params.width(), false),
    }
}

/// The items for a diff the renderer has drawn as `rendered` (`None` if it
/// failed). `cut_unreached` leaves out the files a renderer still drawing has
/// not reached; a file folded to a row gitu draws needs nothing from it.
#[allow(clippy::too_many_arguments)]
pub(crate) fn drawn_diff_items(
    config: &Config,
    params: &RenderParams,
    diff: &Rc<Diff>,
    rendered: Option<&str>,
    cut_unreached: bool,
    depth: usize,
    default_collapsed: bool,
    commit: Option<String>,
) -> Vec<Item> {
    let parsed = crate::diff_renderer::parse_ansi_lines(rendered.unwrap_or_default());
    let (markdown_files, markdown_failed) = render_added_markdown_files(config, params, diff);
    let items = rendered_diff_items_with_markdown(
        diff,
        &parsed.lines,
        &markdown_files,
        depth,
        default_collapsed,
        commit,
        config.general.visit_context_lines,
    );
    let mut items = if cut_unreached {
        // Drawn in part, the rows may be ahead of the diff they are cut back to.
        reached_files(items)
    } else {
        with_unplaced_rows_reported(config, diff, &parsed.lines, items)
    };
    if let Some(failed) = markdown_failed {
        items.insert(0, error_row(config, failed));
    }
    items
}

/// Extract the raw file content from a newly added file's unified diff hunk by stripping `+`.
fn added_file_content(hunk_content: &str) -> String {
    let mut raw = String::with_capacity(hunk_content.len());
    for line in hunk_content.split_inclusive('\n') {
        if let Some(rest) = line.strip_prefix('+') {
            raw.push_str(rest);
        }
    }
    raw
}

/// When the `markdown` feature is enabled, render each newly added markdown file in `diff` with
/// `config.general.markdown_renderer.command`, remapping its `Context` OSC 1717 records to
/// `Added` so they resolve against the added file's hunk.
fn render_added_markdown_files(
    config: &Config,
    params: &RenderParams,
    diff: &Diff,
) -> (
    HashMap<usize, Vec<crate::diff_renderer::ParsedLine>>,
    Option<String>,
) {
    use crate::diff_renderer::LineKind;

    let mut markdown_files = HashMap::new();
    let mut failed = None;
    if !params.markdown || config.general.markdown_renderer.command.is_empty() {
        return (markdown_files, failed);
    }
    for (file_i, file_diff) in diff.file_diffs.iter().enumerate() {
        if file_diff.header.status != gitu_diff::Status::Added || file_diff.hunks.len() != 1 {
            continue;
        }
        let path = file_diff.header.new_file.fmt(&diff.text);
        if !crate::diff_renderer::is_markdown_path(&path) {
            continue;
        }
        let raw = added_file_content(diff.hunk_content(file_i, 0));
        match crate::diff_renderer::run_markdown(
            &config.general.markdown_renderer.command,
            &raw,
            params,
            &path,
        ) {
            Ok(Some(rendered)) => {
                let mut parsed = crate::diff_renderer::parse_ansi_lines(&rendered);
                for line in &mut parsed.lines {
                    for record in &mut line.records {
                        if record.kind == LineKind::Context {
                            record.kind = LineKind::Added;
                        }
                    }
                }
                markdown_files.insert(file_i, parsed.lines);
            }
            Ok(None) => {}
            Err(err) => {
                failed.get_or_insert(err);
            }
        }
    }
    (markdown_files, failed)
}

/// `items` under a row saying so if the renderer drew rows of a file the diff
/// does not have, which leave that file's lines out of `items`.
fn with_unplaced_rows_reported(
    config: &Config,
    diff: &Diff,
    lines: &[crate::diff_renderer::ParsedLine],
    items: Vec<Item>,
) -> Vec<Item> {
    crate::diff_renderer::unplaced_rows_message(&config.general.diff_renderer.command, diff, lines)
        .map(|message| error_row(config, message))
        .into_iter()
        .chain(items)
        .collect()
}

/// Each file headed by its line of a diffstat counted from the patch, folded or
/// not, in place of the renderer's header, and the diff followed by the
/// diffstat's summary if `summarised`. The lines are laid out as git lays out
/// `--stat` in `width` columns.
/// Lay out again the files' lines of the diffstat that [`headed_by_counted_stat`] gave `items`,
/// each file's name with `label` of it, if any, at the end of the names' column. Items without
/// them are left as they are.
pub(crate) fn label_stat_rows(
    items: &mut [Item],
    width: usize,
    label: impl Fn(&Diff, usize) -> Option<(String, Style)>,
) {
    let headed_by_stat = items
        .iter()
        .any(|item| matches!(item.data, ItemData::Delta { .. }) && item.header.is_some());
    if headed_by_stat {
        set_stat_rows(items, width, label);
    }
}

/// Give each file of `items` its line of the diffstat, as its header and its folded row, its
/// name with `label` of it, if any, at the end of the names' column. Returns the files' stats, or `None` if there are no
/// files.
fn set_stat_rows(
    items: &mut [Item],
    width: usize,
    label: impl Fn(&Diff, usize) -> Option<(String, Style)>,
) -> Option<Vec<(usize, FileStat)>> {
    let stats: Vec<(usize, FileStat)> = items
        .iter()
        .enumerate()
        .filter_map(|(item_i, item)| match &item.data {
            ItemData::Delta { diff, file_i, .. } => Some((
                item_i,
                FileStat {
                    label: label(diff, *file_i),
                    ..FileStat::of(diff, *file_i)
                },
            )),
            _ => None,
        })
        .collect();
    let layout = StatLayout::of(stats.iter().map(|(_, stat)| stat), width)?;
    for (item_i, stat) in &stats {
        let row = Some(Rc::new(layout.row(stat)));
        items[*item_i].header = row.clone();
        items[*item_i].folded = row;
    }
    Some(stats)
}

pub(crate) fn headed_by_counted_stat(
    mut items: Vec<Item>,
    width: usize,
    summarised: bool,
) -> Vec<Item> {
    let Some(stats) = set_stat_rows(&mut items, width, |_, _| None) else {
        return items;
    };
    if summarised {
        let summary = stat_summary(stats.iter().map(|(_, stat)| stat));
        // At the files' depth, so that it folds away with what they are under.
        let depth = items[stats[0].0].depth;
        items.push(Item {
            depth,
            unselectable: true,
            rendered: Some(Rc::new(vec![(summary, Style::new())])),
            ..Default::default()
        });
    }
    items
}

struct FileStat {
    name: String,
    /// What is drawn at the end of the name's column, after a space.
    label: Option<(String, Style)>,
    added: usize,
    removed: usize,
}

impl FileStat {
    fn of(diff: &Diff, file_i: usize) -> Self {
        let header = &diff.file_diffs[file_i].header;
        let old = header.old_file.fmt(&diff.text);
        let new = header.new_file.fmt(&diff.text);
        let name = match header.status {
            gitu_diff::Status::Renamed | gitu_diff::Status::Copied => format!("{old} => {new}"),
            gitu_diff::Status::Deleted => old.into_owned(),
            _ => new.into_owned(),
        };
        let lines = || {
            (0..diff.file_diffs[file_i].hunks.len())
                .flat_map(move |hunk_i| diff.hunk_content(file_i, hunk_i).lines())
        };
        Self {
            name,
            label: None,
            added: lines().filter(|line| line.starts_with('+')).count(),
            removed: lines().filter(|line| line.starts_with('-')).count(),
        }
    }

    fn changed(&self) -> usize {
        self.added + self.removed
    }

    /// The columns the label takes after the name, with the space before it.
    fn label_width(&self) -> usize {
        self.label
            .as_ref()
            .map_or(0, |(label, _)| 1 + label.chars().count())
    }
}

/// The columns of a diffstat's lines, worked out as git's `show_stats` works
/// them out: the name and the bar each as wide as the widest needs, and when
/// that is too wide for `width`, the bar limited to about 3/8 of it and the
/// name given the rest.
struct StatLayout {
    name_width: usize,
    count_width: usize,
    bar_width: usize,
    largest: usize,
}

impl StatLayout {
    fn of<'a>(stats: impl Iterator<Item = &'a FileStat> + Clone, width: usize) -> Option<Self> {
        let largest = stats.clone().map(FileStat::changed).max()?;
        let longest = stats
            .map(|stat| stat.name.chars().count() + stat.label_width())
            .max()?;
        let count_width = largest.to_string().len();
        let (width, fixed) = (width as isize, count_width as isize + 6);
        let (mut name_width, mut bar_width) = (longest as isize, largest as isize);
        if name_width + fixed + bar_width > width {
            bar_width = bar_width.min((width * 3 / 8 - fixed).max(6));
            if name_width > width - fixed - bar_width {
                name_width = width - fixed - bar_width;
            } else {
                bar_width = width - fixed - name_width;
            }
        }
        Some(Self {
            name_width: name_width.max(0) as usize,
            count_width,
            bar_width: bar_width.max(0) as usize,
            largest,
        })
    }

    fn row(&self, stat: &FileStat) -> RenderedRow {
        let (added, removed) = self.marks(stat);
        let changed = stat.changed();
        let mark = |symbol: &str, count: usize, color: Color| {
            let mut style = Style::new();
            style.fg = Some(color);
            (symbol.repeat(count), style)
        };
        let label_width = stat.label_width();
        let name = shortened(&stat.name, self.name_width.saturating_sub(label_width));
        let padding = self
            .name_width
            .saturating_sub(name.chars().count() + label_width);
        // The label is right-aligned in the names' column, against the `|`.
        let mut row = vec![(format!(" {name}{}", " ".repeat(padding)), Style::new())];
        if let Some((label, style)) = &stat.label {
            row.push((" ".to_owned(), Style::new()));
            row.push((label.clone(), *style));
        }
        row.extend([
            (
                format!(
                    " | {changed:>count_width$}{}",
                    if changed > 0 { " " } else { "" },
                    count_width = self.count_width,
                ),
                Style::new(),
            ),
            mark("+", added, Color::Green),
            mark("-", removed, Color::Red),
        ]);
        row
    }

    /// How many `+` and `-` marks a file's bar has: one per changed line, or
    /// scaled as git scales them when the largest change does not fit.
    fn marks(&self, stat: &FileStat) -> (usize, usize) {
        let (added, removed) = (stat.added, stat.removed);
        if self.bar_width > self.largest {
            return (added, removed);
        }
        let scaled = |count: usize| {
            if count == 0 {
                0
            } else {
                1 + count * (self.bar_width.saturating_sub(1)) / self.largest
            }
        };
        let mut total = scaled(added + removed);
        if total < 2 && added > 0 && removed > 0 {
            total = 2;
        }
        if added < removed {
            let added = scaled(added);
            (added, total - added)
        } else {
            let removed = scaled(removed);
            (total - removed, removed)
        }
    }
}

/// `name` in at most `width` columns, as git shortens it: its end, after
/// `...`, from the first `/` that leaves it short enough.
fn shortened(name: &str, width: usize) -> String {
    let length = name.chars().count();
    if length <= width {
        return name.to_owned();
    }
    let tail: String = name.chars().skip(length - width + 3).collect();
    match tail.find('/') {
        Some(slash) => format!("...{}", &tail[slash..]),
        None => format!("...{tail}"),
    }
}

/// The last line of git's diffstat: how many files changed, and how many lines
/// were inserted and deleted, leaving out a count of none unless both are.
fn stat_summary<'a>(stats: impl Iterator<Item = &'a FileStat>) -> String {
    let (files, added, removed) = stats.fold((0, 0, 0), |(files, added, removed), stat| {
        (files + 1, added + stat.added, removed + stat.removed)
    });
    let plural = |count: usize| if count == 1 { "" } else { "s" };
    let mut summary = format!(" {files} file{} changed", plural(files));
    if added > 0 || removed == 0 {
        summary += &format!(", {added} insertion{}(+)", plural(added));
    }
    if removed > 0 || added == 0 {
        summary += &format!(", {removed} deletion{}(-)", plural(removed));
    }
    summary
}

/// The items of the files a renderer part way through its drawing has reached.
/// It draws the files in order, so a file it has not drawn a row of, and every
/// file after it, is left out rather than shown undrawn until it is.
fn reached_files(mut items: Vec<Item>) -> Vec<Item> {
    let reached: HashSet<usize> = items
        .iter()
        .filter_map(|item| match &item.data {
            ItemData::HunkLine { file_i, .. } => Some(*file_i),
            ItemData::Delta { file_i, .. } if item.rendered.is_some() => Some(*file_i),
            _ => None,
        })
        .collect();
    if let Some(unreached) = items.iter().position(
        |item| matches!(&item.data, ItemData::Delta { file_i, .. } if !reached.contains(file_i)),
    ) {
        items.truncate(unreached);
    }
    items
}

/// Build the hunk and content-line items for a single file `file_i` of `diff` from
/// renderer output drawn for just that file, using `stands_for` from difftastic.
pub(crate) fn rendered_file_hunk_items(
    diff: &Rc<Diff>,
    file_i: usize,
    stands_for: HashMap<(usize, u32), u32>,
    rendered: &str,
    depth: usize,
    visit_context_lines: bool,
) -> Vec<Item> {
    use crate::diff_renderer::LineKind;

    let parsed = crate::diff_renderer::parse_ansi_lines(rendered);
    let index = crate::diff_renderer::DiffIndex::of_file(diff, file_i, stands_for);
    let mut headers_by_hunk: HashMap<(usize, usize), Vec<RenderedRow>> = HashMap::new();
    let mut content_by_hunk: HashMap<(usize, usize), Vec<Item>> = HashMap::new();
    let mut hunk_lines = HashMap::new();
    let mut last_content: Option<(usize, usize, usize)> = None;
    let mut last_hunk: Option<(usize, usize)> = None;
    let mut decoration: Vec<RenderedRow> = Vec::new();

    for line in &parsed.lines {
        let Some(first) = line.records.first() else {
            last_content = None;
            if last_hunk.is_some() && !line.text.trim().is_empty() {
                decoration.push(rendered_spans(line));
            }
            continue;
        };
        if !matches!(
            first.kind,
            LineKind::Context | LineKind::Added | LineKind::Deleted
        ) {
            last_hunk = None;
            decoration.clear();
        }
        match first.kind {
            LineKind::Commit | LineKind::FileHeader => last_content = None,
            LineKind::HunkHeader => {
                last_content = None;
                if line.text.trim().is_empty() {
                    continue;
                }
                last_hunk = index.hunk(first);
                if let Some(key) = last_hunk {
                    headers_by_hunk
                        .entry(key)
                        .or_default()
                        .push(rendered_spans(line));
                }
            }
            LineKind::Context | LineKind::Added | LineKind::Deleted => {
                let Some((f, hunk_i, line_i)) = index.line(first) else {
                    continue;
                };
                if f != file_i {
                    continue;
                }
                let line_indices = line
                    .records
                    .iter()
                    .flat_map(|meta| index.lines(meta))
                    .filter(|(fi, h, _)| (*fi, *h) == (file_i, hunk_i))
                    .map(|(_, _, li)| li)
                    .collect();
                let (hunk_hash, line_ranges) =
                    hunk_lines.entry((file_i, hunk_i)).or_insert_with(|| {
                        let lines = line_range_iterator(diff.hunk_content(file_i, hunk_i))
                            .map(|(range, _)| range)
                            .collect::<Vec<_>>();
                        (
                            hash([diff.file_diff_header(file_i), diff.hunk(file_i, hunk_i)]),
                            lines,
                        )
                    });
                let hunk_hash = *hunk_hash;
                let line_range = line_ranges.get(line_i).cloned().unwrap_or_default();
                let rows = content_by_hunk.entry((file_i, hunk_i)).or_default();

                if last_hunk.replace((file_i, hunk_i)) == Some((file_i, hunk_i)) {
                    rows.extend(decoration.drain(..).map(|row| Item {
                        id: hunk_hash,
                        depth: depth + 2,
                        unselectable: true,
                        rendered: Some(Rc::new(row)),
                        ..Default::default()
                    }));
                } else {
                    decoration.clear();
                }

                let continues_previous = last_content
                    .replace((file_i, hunk_i, line_i))
                    .is_some_and(|previous| previous == (file_i, hunk_i, line_i));
                if continues_previous {
                    rows.push(Item {
                        id: hunk_hash,
                        depth: depth + 3,
                        unselectable: true,
                        rendered: Some(Rc::new(rendered_spans(line))),
                        ..Default::default()
                    });
                    continue;
                }

                rows.push(Item {
                    id: hunk_hash,
                    depth: depth + 2,
                    unselectable: !visit_context_lines && !index.is_change(first),
                    data: ItemData::HunkLine {
                        diff: Rc::clone(diff),
                        file_i,
                        hunk_i,
                        line_i,
                        line_range,
                        line_indices,
                        record_columns: line.record_columns.clone(),
                    },
                    rendered: Some(Rc::new(rendered_spans(line))),
                    ..Default::default()
                });
            }
        }
    }

    let mut items = Vec::new();
    let file_diff = &diff.file_diffs[file_i];
    for hunk_i in 0..file_diff.hunks.len() {
        let hunk_hash = hash([diff.file_diff_header(file_i), diff.hunk(file_i, hunk_i)]);
        let hunk = ItemData::Hunk {
            diff: Rc::clone(diff),
            file_i,
            hunk_i,
        };
        let mut header_rows = headers_by_hunk
            .remove(&(file_i, hunk_i))
            .unwrap_or_default()
            .into_iter();
        items.push(Item {
            id: hunk_hash,
            depth: depth + 1,
            data: hunk,
            rendered: header_rows.next().map(Rc::new),
            ..Default::default()
        });
        for extra in header_rows {
            items.push(Item {
                id: hunk_hash,
                depth: depth + 2,
                unselectable: true,
                rendered: Some(Rc::new(extra)),
                ..Default::default()
            });
        }
        if let Some(rows) = content_by_hunk.remove(&(file_i, hunk_i)) {
            items.extend(rows);
        }
    }
    items
}

/// Lay the renderer's rows out under gitu's file/hunk structure. Split from
/// [`drawn_diff_items`] so the mapping can be exercised on rows without running
/// a renderer.
#[cfg(test)]
fn rendered_diff_items(
    diff: &Rc<Diff>,
    lines: &[crate::diff_renderer::ParsedLine],
    depth: usize,
    default_collapsed: bool,
    commit: Option<String>,
    visit_context_lines: bool,
) -> Vec<Item> {
    rendered_diff_items_with_markdown(
        diff,
        lines,
        &HashMap::new(),
        depth,
        default_collapsed,
        commit,
        visit_context_lines,
    )
}

fn rendered_diff_items_with_markdown(
    diff: &Rc<Diff>,
    lines: &[crate::diff_renderer::ParsedLine],
    markdown_files: &HashMap<usize, Vec<crate::diff_renderer::ParsedLine>>,
    depth: usize,
    default_collapsed: bool,
    commit: Option<String>,
    visit_context_lines: bool,
) -> Vec<Item> {
    use crate::diff_renderer::LineKind;

    let index = crate::diff_renderer::DiffIndex::of(diff);
    // Per file and per hunk: the renderer's own header rows (`f`, `h`) to display
    // in place of gitu's, and per hunk the content-line items. The blank row with
    // no record just above a hunk's header (delta's spacing) is kept above that
    // header; other blank rows, including those above a file's header, are
    // dropped.
    //
    // Rows with no record between two rows of a hunk are the renderer's
    // decoration of the hunk's lines, such as delta's naming each side of a merge
    // conflict, and are kept as rows of the hunk; elsewhere they are dropped.
    let mut headers_by_file: HashMap<usize, Vec<RenderedRow>> = HashMap::new();
    let mut headers_by_hunk: HashMap<(usize, usize), Vec<RenderedRow>> = HashMap::new();
    // The file a run of `f` rows belongs to. A path can recur in a log of
    // patches, so a new run is the next file of its path after the last.
    let mut file_header: Option<(usize, &str)> = None;
    let mut next_file = 0;
    let mut content_by_hunk: HashMap<(usize, usize), Vec<Item>> = HashMap::new();
    // Per hunk: its id and where each of its content lines is, worked out once
    // rather than for each of its rows.
    let mut hunk_lines = HashMap::new();
    // The content line the previous row belonged to; a row repeating it is a
    // wrapped continuation of it. Cleared by every other kind of row, so only a
    // consecutive run counts as one line.
    let mut last_content: Option<(usize, usize, usize)> = None;
    // The hunk of the last row placed in a hunk, and the rows with no record
    // since, which are kept if the next row is of the same hunk.
    let mut last_hunk: Option<(usize, usize)> = None;
    let mut decoration: Vec<RenderedRow> = Vec::new();
    // The previous row, if it was blank with no record, and the one kept above
    // each hunk's header.
    let mut blank: Option<RenderedRow> = None;
    let mut blank_by_hunk: HashMap<(usize, usize), RenderedRow> = HashMap::new();

    for line in lines {
        let previous_file_header = file_header.take();
        let Some(first) = line.records.first() else {
            last_content = None;
            let is_blank = line.text.trim().is_empty();
            blank = is_blank.then(|| rendered_spans(line));
            if last_hunk.is_some() {
                decoration.push(rendered_spans(line));
            }
            continue;
        };
        let blank_above = blank.take();
        if !matches!(
            first.kind,
            LineKind::Context | LineKind::Added | LineKind::Deleted
        ) {
            last_hunk = None;
            decoration.clear();
        }
        match first.kind {
            LineKind::Commit => last_content = None,
            LineKind::FileHeader => {
                last_content = None;
                let file_i = match previous_file_header {
                    Some((file_i, path)) if path == first.file => Some(file_i),
                    _ => crate::diff_renderer::resolve_file(diff, first, next_file),
                };
                let Some(file_i) = file_i else {
                    continue;
                };
                next_file = file_i + 1;
                file_header = Some((file_i, &first.file));
                if !line.text.trim().is_empty() {
                    headers_by_file
                        .entry(file_i)
                        .or_default()
                        .push(rendered_spans(line));
                }
            }
            LineKind::HunkHeader => {
                last_content = None;
                if line.text.trim().is_empty() {
                    continue;
                }
                let current_file = next_file.checked_sub(1);
                last_hunk = index
                    .hunk_in(current_file, first)
                    .or_else(|| index.hunk(first));
                if let Some(key) = last_hunk {
                    if let Some(row) = blank_above {
                        blank_by_hunk.entry(key).or_insert(row);
                    }
                    headers_by_hunk
                        .entry(key)
                        .or_default()
                        .push(rendered_spans(line));
                }
            }
            LineKind::Context | LineKind::Added | LineKind::Deleted => {
                let current_file = next_file.checked_sub(1);
                let Some((file_i, hunk_i, line_i)) = index
                    .line_in(current_file, first)
                    .or_else(|| index.line(first))
                else {
                    continue;
                };
                // A fused side-by-side change row also carries its replacement, so
                // stage every record in the same hunk.
                let line_indices = line
                    .records
                    .iter()
                    .flat_map(|meta| index.lines_in(Some(file_i), meta))
                    .filter(|(f, h, _)| (*f, *h) == (file_i, hunk_i))
                    .map(|(_, _, li)| li)
                    .collect();
                let (hunk_hash, line_ranges) =
                    hunk_lines.entry((file_i, hunk_i)).or_insert_with(|| {
                        let lines = line_range_iterator(diff.hunk_content(file_i, hunk_i))
                            .map(|(range, _)| range)
                            .collect::<Vec<_>>();
                        (
                            hash([diff.file_diff_header(file_i), diff.hunk(file_i, hunk_i)]),
                            lines,
                        )
                    });
                let hunk_hash = *hunk_hash;
                let line_range = line_ranges.get(line_i).cloned().unwrap_or_default();
                let rows = content_by_hunk.entry((file_i, hunk_i)).or_default();

                if last_hunk.replace((file_i, hunk_i)) == Some((file_i, hunk_i)) {
                    rows.extend(decoration.drain(..).map(|row| Item {
                        id: hunk_hash,
                        depth: depth + 2,
                        unselectable: true,
                        rendered: Some(Rc::new(row)),
                        ..Default::default()
                    }));
                } else {
                    decoration.clear();
                }

                // A renderer that wraps a long line emits a row per screen line,
                // re-emitting the same record on each. They are one diff line, so
                // the first takes the cursor and the rest nest under it.
                let continues_previous = last_content
                    .replace((file_i, hunk_i, line_i))
                    .is_some_and(|previous| previous == (file_i, hunk_i, line_i));
                if continues_previous {
                    rows.push(Item {
                        id: hunk_hash,
                        depth: depth + 3,
                        unselectable: true,
                        rendered: Some(Rc::new(rendered_spans(line))),
                        ..Default::default()
                    });
                    continue;
                }

                rows.push(Item {
                    id: hunk_hash,
                    depth: depth + 2,
                    unselectable: !visit_context_lines && !index.is_change(first),
                    data: ItemData::HunkLine {
                        diff: Rc::clone(diff),
                        file_i,
                        hunk_i,
                        line_i,
                        line_range,
                        line_indices,
                        record_columns: line.record_columns.clone(),
                    },
                    rendered: Some(Rc::new(rendered_spans(line))),
                    ..Default::default()
                });
            }
        }
    }

    for (&file_i, md_lines) in markdown_files {
        content_by_hunk.remove(&(file_i, 0));
        let mut last_content: Option<(usize, usize, usize)> = None;
        let mut last_hunk: Option<(usize, usize)> = None;
        let mut decoration: Vec<RenderedRow> = Vec::new();
        for line in md_lines {
            let Some(first) = line.records.first() else {
                last_content = None;
                if last_hunk.is_some() {
                    decoration.push(rendered_spans(line));
                }
                continue;
            };
            if !matches!(
                first.kind,
                LineKind::Context | LineKind::Added | LineKind::Deleted
            ) {
                last_hunk = None;
                decoration.clear();
                continue;
            }
            let Some((resolved_file_i, hunk_i, line_i)) = index.line_in(Some(file_i), first) else {
                continue;
            };
            let line_indices = line
                .records
                .iter()
                .flat_map(|meta| index.lines_in(Some(resolved_file_i), meta))
                .filter(|(f, h, _)| (*f, *h) == (resolved_file_i, hunk_i))
                .map(|(_, _, li)| li)
                .collect();
            let (hunk_hash, line_ranges) = hunk_lines
                .entry((resolved_file_i, hunk_i))
                .or_insert_with(|| {
                    let lines = line_range_iterator(diff.hunk_content(resolved_file_i, hunk_i))
                        .map(|(range, _)| range)
                        .collect::<Vec<_>>();
                    (
                        hash([
                            diff.file_diff_header(resolved_file_i),
                            diff.hunk(resolved_file_i, hunk_i),
                        ]),
                        lines,
                    )
                });
            let hunk_hash = *hunk_hash;
            let line_range = line_ranges.get(line_i).cloned().unwrap_or_default();
            let rows = content_by_hunk
                .entry((resolved_file_i, hunk_i))
                .or_default();

            if last_hunk.replace((resolved_file_i, hunk_i)) == Some((resolved_file_i, hunk_i)) {
                rows.extend(decoration.drain(..).map(|row| Item {
                    id: hunk_hash,
                    depth: depth + 2,
                    unselectable: true,
                    rendered: Some(Rc::new(row)),
                    ..Default::default()
                }));
            } else {
                decoration.clear();
            }

            let continues_previous = last_content
                .replace((resolved_file_i, hunk_i, line_i))
                .is_some_and(|previous| previous == (resolved_file_i, hunk_i, line_i));
            if continues_previous {
                rows.push(Item {
                    id: hunk_hash,
                    depth: depth + 3,
                    unselectable: true,
                    rendered: Some(Rc::new(rendered_spans(line))),
                    ..Default::default()
                });
                continue;
            }

            rows.push(Item {
                id: hunk_hash,
                depth: depth + 2,
                unselectable: !visit_context_lines && !index.is_change(first),
                data: ItemData::HunkLine {
                    diff: Rc::clone(diff),
                    file_i: resolved_file_i,
                    hunk_i,
                    line_i,
                    line_range,
                    line_indices,
                    record_columns: line.record_columns.clone(),
                },
                rendered: Some(Rc::new(rendered_spans(line))),
                ..Default::default()
            });
        }
    }

    let mut items = Vec::new();
    for (file_i, file_diff) in diff.file_diffs.iter().enumerate() {
        let file_hash = file_id(diff, file_i);
        // The renderer's file header, if it drew one: the row naming the file
        // is the selectable, collapsible File anchor. Decoration above it (a
        // box's top, an overline) stays above it, and the rest nests under it,
        // so a collapsed file shows its name. Without one, gitu draws its own.
        let (above, anchor, below) = split_at_name(headers_by_file.remove(&file_i));
        for row in above {
            items.push(Item {
                id: file_hash,
                depth,
                unselectable: true,
                decorates_next: true,
                rendered: Some(Rc::new(row)),
                ..Default::default()
            });
        }
        items.push(Item {
            id: file_hash,
            default_collapsed,
            depth,
            data: ItemData::Delta {
                diff: Rc::clone(diff),
                file_i,
                commit: commit.clone(),
            },
            rendered: anchor.map(Rc::new),
            ..Default::default()
        });
        for row in below {
            items.push(Item {
                id: file_hash,
                depth: depth + 1,
                unselectable: true,
                decorates_previous: true,
                rendered: Some(Rc::new(row)),
                ..Default::default()
            });
        }
        for hunk_i in 0..file_diff.hunks.len() {
            if !markdown_files.contains_key(&file_i) {
                let hunk_hash = hash([diff.file_diff_header(file_i), diff.hunk(file_i, hunk_i)]);
                let hunk = ItemData::Hunk {
                    diff: Rc::clone(diff),
                    file_i,
                    hunk_i,
                };
                // Render the renderer's own hunk header: its first row is the
                // selectable/collapsible Hunk anchor; the rest nest under it (so a
                // collapsed hunk shows just the anchor). Fall back to gitu's `@@` when
                // the renderer emitted no header for this hunk.
                let mut header_rows = headers_by_hunk
                    .remove(&(file_i, hunk_i))
                    .unwrap_or_default()
                    .into_iter();
                if let Some(row) = blank_by_hunk.remove(&(file_i, hunk_i)) {
                    items.push(Item {
                        id: hunk_hash,
                        depth: depth + 1,
                        unselectable: true,
                        decorates_next: true,
                        rendered: Some(Rc::new(row)),
                        ..Default::default()
                    });
                }
                items.push(Item {
                    id: hunk_hash,
                    depth: depth + 1,
                    data: hunk,
                    rendered: header_rows.next().map(Rc::new),
                    ..Default::default()
                });
                for extra in header_rows {
                    items.push(Item {
                        id: hunk_hash,
                        depth: depth + 2,
                        unselectable: true,
                        rendered: Some(Rc::new(extra)),
                        ..Default::default()
                    });
                }
            }
            if let Some(rows) = content_by_hunk.remove(&(file_i, hunk_i)) {
                items.extend(rows);
            }
        }
    }
    items
}

/// Construct a newline inclusive iterator over each line in a chunk of text.
fn line_range_iterator(content: &str) -> impl Iterator<Item = (Range<usize>, &str)> {
    content
        .split_inclusive('\n')
        .scan(0usize, |prev_line_end, current_line| {
            let line_start = *prev_line_end;

            let actual_line_length = current_line.len();

            let visual_line_length = if current_line.ends_with("\r\n") {
                actual_line_length - 2
            } else {
                actual_line_length - 1
            };

            let actual_line_end = line_start + actual_line_length;

            let visual_line_end = line_start + visual_line_length;

            *prev_line_end = actual_line_end;

            Some((line_start..visual_line_end, current_line))
        })
}

/// A header's rows split around the first that says something, rather than
/// being decoration drawn with box and line characters.
fn split_at_name(
    rows: Option<Vec<RenderedRow>>,
) -> (Vec<RenderedRow>, Option<RenderedRow>, Vec<RenderedRow>) {
    let mut rows = rows.unwrap_or_default();
    let names = |row: &RenderedRow| {
        row.iter()
            .any(|(text, _)| text.chars().any(char::is_alphanumeric))
    };
    let Some(at) = rows.iter().position(names) else {
        let mut rows = rows.into_iter();
        return (Vec::new(), rows.next(), rows.collect());
    };
    let below = rows.split_off(at + 1);
    let anchor = rows.pop();
    (rows, anchor, below)
}

/// Colored text as one row per line, keeping the colors it arrived with. For
/// output that offers no structure to navigate — a grep, a blame, a plain
/// `diff -u`, anything that isn't a git patch — this is all there is to show.
pub(crate) fn plain_rows(text: &str) -> Vec<Item> {
    rows_of(crate::diff_renderer::parse_ansi_lines(text).lines.iter())
}

fn rows_of<'a>(lines: impl Iterator<Item = &'a crate::diff_renderer::ParsedLine>) -> Vec<Item> {
    lines
        .map(|line| Item {
            depth: 0,
            rendered: Some(Rc::new(rendered_spans(line))),
            ..Default::default()
        })
        .collect()
}

/// The renderer's styled runs for a line, as owned `(text, style)` spans with
/// tabs expanded (matching the built-in hunk-line rendering).
fn rendered_spans(line: &crate::diff_renderer::ParsedLine) -> RenderedRow {
    line.runs
        .iter()
        .map(|(range, style)| {
            let text = line.text[range.clone()].replace('\t', "    ");
            let text = if let Some(link) = line
                .hyperlinks
                .iter()
                .find(|link| link.range.contains(&range.start))
            {
                crate::ui::osc8_hyperlink(&text, &link.uri)
            } else {
                text
            };
            (text, *style)
        })
        .collect()
}

pub(crate) fn stash_list(repo: &Repository, limit: usize) -> Res<Vec<Item>> {
    Ok(repo
        .reflog("refs/stash")
        .map_err(Error::StashList)?
        .iter()
        .enumerate()
        .map(|(i, stash)| -> Res<Item> {
            let stash_id = stash.id_new();
            let stash_ref = format!("stash@{{{}}}", i);
            Ok(Item {
                id: hash(stash_id),
                depth: 1,
                data: ItemData::Stash {
                    message: stash.message().unwrap_or("").to_string(),
                    stash_ref,
                    id: i,
                },
                ..Default::default()
            })
        })
        .map(|result| match result {
            Ok(item) => item,
            Err(err) => {
                let err = err.to_string();
                Item {
                    id: hash(&err),
                    data: ItemData::Error(err),
                    ..Default::default()
                }
            }
        })
        .take(limit)
        .collect::<Vec<_>>())
}

fn short_age(time: git2::Time) -> String {
    const MINUTE: i64 = 60;
    const HOUR: i64 = 60 * MINUTE;
    const DAY: i64 = 24 * HOUR;
    const WEEK: i64 = 7 * DAY;
    const MONTH: i64 = 30 * DAY;
    const YEAR: i64 = 365 * DAY;

    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |since_epoch| since_epoch.as_secs() as i64);

    // A commit dated in the future reads as brand new, rather than as a negative age.
    let age = (now - time.seconds()).max(0);

    if age < HOUR {
        format!("{}m", age / MINUTE)
    } else if age < DAY {
        format!("{}h", age / HOUR)
    } else if age < WEEK {
        format!("{}d", age / DAY)
    } else if age < MONTH {
        format!("{}w", age / WEEK)
    } else if age < YEAR {
        format!("{}M", age / MONTH)
    } else {
        format!("{}y", age / YEAR)
    }
}

pub(crate) fn log(
    repo: &Repository,
    limit: usize,
    rev: Option<Oid>,
    msg_regex: Option<Regex>,
) -> Res<Vec<Item>> {
    let mut revwalk = repo.revwalk().map_err(Error::ReadLog)?;
    if let Some(r) = rev {
        revwalk.push(r).map_err(Error::ReadLog)?;
    } else if revwalk.push_head().is_err() {
        return Ok(vec![]);
    }

    let references = commit_refs(repo)?;

    let items: Vec<Item> = revwalk
        .map(|oid_result| -> Res<Option<Item>> {
            let oid = oid_result.map_err(Error::ReadLog)?;
            let commit = repo.find_commit(oid).map_err(Error::ReadLog)?;

            let short_id = commit.as_object().short_id().map_err(Error::ReadOid)?;
            let short_id = String::from_utf8_lossy(&short_id).to_string();

            if let Some(re) = &msg_regex
                && !re.is_match(commit.message().unwrap_or(""))
            {
                return Ok(None);
            }

            let associated_references: Vec<_> = references
                .iter()
                .filter(|(commit, _)| commit.id() == oid)
                .map(|(_, reference)| reference.clone())
                .collect();

            let data = ItemData::Commit {
                oid: oid.to_string(),
                short_id,
                associated_references,
                summary: commit.summary().unwrap_or("").to_string(),
                author: commit.author().name().unwrap_or("").to_string(),
                age: short_age(commit.author().when()),
            };

            Ok(Some(Item {
                id: hash(oid),
                depth: 1,
                data,
                ..Default::default()
            }))
        })
        .filter_map(|result| match result {
            Ok(item) => item,
            Err(err) => {
                let err = err.to_string();
                Some(Item {
                    id: hash(&err),
                    data: ItemData::Error(err),
                    ..Default::default()
                })
            }
        })
        .take(limit)
        .collect();

    if items.is_empty() {
        Ok(vec![Item {
            data: ItemData::Raw("No commits found".to_string()),
            ..Default::default()
        }])
    } else {
        Ok(items)
    }
}

/// The refs pointing at commits, as the log view annotates them with.
fn commit_refs(repo: &Repository) -> Res<Vec<(git2::Commit<'_>, Ref)>> {
    Ok(repo
        .references()
        .map_err(Error::ReadLog)?
        .filter_map(Result::ok)
        .filter_map(
            |reference| match (reference.peel_to_commit(), reference.shorthand()) {
                (Ok(target), Some(name)) => {
                    if name.ends_with("/HEAD") || name.starts_with("prefetch/remotes/") {
                        return None;
                    }

                    let name = name.to_owned();

                    let ref_kind = if reference.is_remote() {
                        Ref::Remote(name)
                    } else if reference.is_tag() {
                        Ref::Tag(name)
                    } else {
                        Ref::Head(name)
                    };

                    Some((target, ref_kind))
                }
                _ => None,
            },
        )
        .collect())
}

/// Log items from rendered rows that gitu did not run the command for: as git's
/// pager it is handed the renderer's output, and the commit records in it say
/// where each commit begins just as well.
pub(crate) fn rendered_log_items(repo: &Repository, rendered: &str) -> Option<Vec<Item>> {
    Some(log_items(repo, &commits_in(rendered)?))
}

/// The items of a log of patches (`git log -p`) whose renderer marks commits
/// and annotates diff lines: each commit's rows, then its diff nested under
/// it. `patches` are the commits' patches (see [`patches_of`]); each is a diff
/// of its own, so that a path the log changes in several commits is placed in
/// the right one. A `stat` log (`git log --stat`) heads each commit's files
/// with their stat rows and follows them with the diffstat's summary, as git
/// prints a diffstat per commit. `None` if the renderer does not say which rows
/// are which, or says of fewer commits' diffs than there are patches.
#[allow(clippy::too_many_arguments)]
pub(crate) fn log_of_patches_items(
    config: &Config,
    params: &RenderParams,
    repo: &Repository,
    patches: Vec<String>,
    rendered: &str,
    drawn_whole: bool,
    diff_type: &DiffType,
    stat: bool,
    default_collapsed: bool,
) -> Option<Vec<Item>> {
    use crate::diff_renderer::LineKind;

    let parsed = crate::diff_renderer::parse_ansi_lines(rendered);
    parsed.protocol_version?;
    let blocks = crate::diff_renderer::commit_blocks(&parsed.lines);
    // A renderer that leaves git's file header as git wrote it, unannotated,
    // starts the diff at git's first line of it.
    let is_diff_row = |line: &crate::diff_renderer::ParsedLine| {
        line.text.starts_with("diff --git ")
            || line
                .records
                .iter()
                .any(|record| record.kind != LineKind::Commit)
    };
    let with_diffs = blocks
        .iter()
        .filter(|block| block.rows.iter().any(is_diff_row))
        .count();
    if blocks.iter().all(|block| block.commit.is_none())
        || with_diffs == 0
        || with_diffs > patches.len()
        || (drawn_whole && with_diffs < patches.len())
    {
        return None;
    }

    let references = commit_refs(repo).unwrap_or_default();
    let mut patches = patches.into_iter();
    let mut items = Vec::new();
    for block in &blocks {
        let header_end = block
            .rows
            .iter()
            .position(is_diff_row)
            .unwrap_or(block.rows.len());
        let (header, diff_rows) = block.rows.split_at(header_end);
        let commit = RenderedCommit {
            oid: block.commit.map(String::from),
            rows: header
                .iter()
                .map(|row| Rc::new(rendered_spans(row)))
                .collect(),
        };
        items.extend(commit_block_items(repo, &references, &commit));
        if diff_rows.is_empty() {
            continue;
        }

        let patch = patches.next()?;
        let diff = Rc::new(Diff {
            file_diffs: gitu_diff::Parser::new(&patch).parse_diff().ok()?,
            diff_type: diff_type.clone(),
            commit: commit.oid.clone(),
            display: None,
            text: patch,
        });
        let (markdown_files, markdown_failed) = render_added_markdown_files(config, params, &diff);
        let diff_items = rendered_diff_items_with_markdown(
            &diff,
            diff_rows,
            &markdown_files,
            2,
            default_collapsed,
            commit.oid,
            config.general.visit_context_lines,
        );
        if let Some(failed) = markdown_failed {
            items.insert(0, error_row(config, failed));
        }
        let diff_items = if stat {
            headed_by_counted_stat(diff_items, params.width(), true)
        } else {
            headed_as_configured(config, params, diff_items)
        };
        items.extend(if drawn_whole {
            with_unplaced_rows_reported(config, &diff, diff_rows, diff_items)
        } else {
            reached_files(diff_items)
        });
    }
    Some(items)
}

/// The patch of each commit of a log of patches: the runs of `text`'s file
/// diffs that the commits' messages separate. A patch of one commit is one.
pub(crate) fn patches_of(text: &str, file_diffs: &[gitu_diff::FileDiff]) -> Vec<String> {
    let mut runs: Vec<std::ops::Range<usize>> = Vec::new();
    for file_diff in file_diffs {
        match runs.last_mut() {
            Some(run) if run.end == file_diff.range.start => run.end = file_diff.range.end,
            _ => runs.push(file_diff.range.clone()),
        }
    }
    runs.into_iter().map(|run| text[run].to_owned()).collect()
}

/// Refs a commit carries only decorate it, so failing to list them costs the
/// decorations rather than the log.
fn log_items(repo: &Repository, blocks: &[RenderedCommit]) -> Vec<Item> {
    let references = commit_refs(repo).unwrap_or_default();
    blocks
        .iter()
        .flat_map(|block| commit_block_items(repo, &references, block))
        .collect()
}

/// A run of rendered log rows belonging to one commit.
pub(crate) struct RenderedCommit {
    /// `None` for rows preceding the first commit the command printed.
    oid: Option<String>,
    rows: Vec<Rc<RenderedRow>>,
}

/// `git log` of the commits `revs`, through the renderer, grouped per commit.
/// `None` if git fails or the renderer marks no commits, and what to tell the
/// user if the renderer fails.
fn rendered_commits(
    config: &Config,
    repo: &Repository,
    params: &RenderParams,
    revs: &[String],
) -> Result<Option<Vec<RenderedCommit>>, String> {
    let dir = repo.workdir().unwrap_or_else(|| repo.path());
    let Some(log) = Command::new("git")
        .current_dir(dir)
        .args(["-c", "color.ui=always", "log", "--no-walk=unsorted"])
        .args(&config.general.log_args)
        .args(revs)
        .output()
        .ok()
        .filter(|output| output.status.success())
    else {
        return Ok(None);
    };
    let output = crate::diff_renderer::run(
        &config.general.diff_renderer.command,
        Some(&String::from_utf8_lossy(&log.stdout)),
        params,
        Some(dir),
    )?;
    Ok(output.as_deref().and_then(commits_in))
}

/// Group rendered rows per commit, as the commit records in them say. `None`
/// when there are no such records, which is how "these rows are not a log" is
/// said.
fn commits_in(rendered: &str) -> Option<Vec<RenderedCommit>> {
    let parsed = crate::diff_renderer::parse_ansi_lines(rendered);
    let blocks = crate::diff_renderer::commit_blocks(&parsed.lines);

    if blocks.iter().all(|block| block.commit.is_none()) {
        return None;
    }

    Some(
        blocks
            .iter()
            .map(|block| RenderedCommit {
                oid: block.commit.map(String::from),
                rows: block
                    .rows
                    .iter()
                    .map(|row| Rc::new(rendered_spans(row)))
                    .collect(),
            })
            .collect(),
    )
}

/// The rendered log's rows for each commit in `revs`, keyed by oid, for views
/// that lay the commits out themselves (the interactive rebase todo). Empty when
/// there is no renderer or it fails, and the caller renders those commits; what
/// to tell the user if it fails.
pub(crate) fn rendered_commit_rows(
    config: &Config,
    repo: &Repository,
    params: &RenderParams,
    revs: &[String],
) -> Result<HashMap<String, Vec<Rc<RenderedRow>>>, String> {
    if config.general.diff_renderer.command.is_empty() || revs.is_empty() {
        return Ok(HashMap::new());
    }

    // A renderer states the commit as git printed it, which is abbreviated in
    // most log formats, so it is resolved to the full id the todo uses.
    Ok(rendered_commits(config, repo, params, revs)?
        .unwrap_or_default()
        .into_iter()
        .filter_map(|block| {
            let commit = repo
                .revparse_single(&block.oid?)
                .ok()?
                .peel_to_commit()
                .ok()?;
            Some((commit.id().to_string(), block.rows))
        })
        .collect())
}

/// Recent commits for the status screen: rendered through `git log` and the
/// diff renderer when `status_log_args` is set, otherwise using the built-in
/// compact layout.
pub(crate) fn status_log(
    config: &Config,
    repo: &Repository,
    params: &RenderParams,
    limit: usize,
) -> Vec<Item> {
    if limit == 0 {
        return vec![];
    }
    let fallback = || log(repo, limit, None, None).unwrap_or_default();
    if config.general.status_log_args.is_empty() || config.general.diff_renderer.command.is_empty()
    {
        return fallback();
    }
    let dir = repo.workdir().unwrap_or_else(|| repo.path());
    let Some(output) = Command::new("git")
        .current_dir(dir)
        .args(["-c", "color.ui=always", "log", "-n", &limit.to_string()])
        .args(&config.general.status_log_args)
        .output()
        .ok()
        .filter(|output| output.status.success())
    else {
        return vec![];
    };
    let mut status_params = params.clone();
    let mut features = status_params.features.to_vec();
    features.push("tui-status-log".to_owned());
    status_params.features = Rc::from(features);
    let rendered = match crate::diff_renderer::run(
        &config.general.diff_renderer.command,
        Some(&String::from_utf8_lossy(&output.stdout)),
        &status_params,
        Some(dir),
    ) {
        Ok(Some(rendered)) => rendered,
        Ok(None) => return fallback(),
        Err(err) => {
            let mut items = vec![error_row(config, err)];
            items.extend(fallback());
            return items;
        }
    };
    let Some(blocks) = commits_in(&rendered) else {
        return fallback();
    };
    let references = commit_refs(repo).unwrap_or_default();
    blocks
        .iter()
        .flat_map(|block| commit_block_items(repo, &references, block))
        .collect()
}

/// One commit's rendered rows as items: blank rows leading the block stay
/// separators, the first non-blank row is the commit itself, and the remaining
/// rows nest under it (so folding the commit hides them).
fn commit_block_items(
    repo: &Repository,
    references: &[(git2::Commit, Ref)],
    block: &RenderedCommit,
) -> Vec<Item> {
    // A renderer states the commit as git printed it, which is abbreviated in
    // most log formats, so it is resolved rather than parsed.
    let commit = block
        .oid
        .as_ref()
        .and_then(|oid| repo.revparse_single(oid).ok())
        .and_then(|object| object.peel_to_commit().ok());

    let Some(commit) = commit else {
        return block.rows.iter().map(|row| row_item(0, 1, row)).collect();
    };

    block_items(hash(commit.id()), &block.rows, |row| Item {
        data: commit_data(&commit, references),
        unselectable: false,
        ..row_item(hash(commit.id()), 1, row)
    })
}

/// Lay a block of rendered rows out under a selectable anchor row (the first
/// one that isn't blank or a divider, built by `anchor`): rows before it are
/// separators at the same depth, so a rule the renderer drew above the commit
/// keeps separating commits rather than becoming one's cursor line. Rows after
/// it nest one deeper, so folding the anchor hides them.
fn block_items(
    id: ItemId,
    rows: &[Rc<RenderedRow>],
    anchor: impl Fn(&Rc<RenderedRow>) -> Item,
) -> Vec<Item> {
    let Some(anchor_i) = rows.iter().position(|row| !is_decoration(row)) else {
        return rows.iter().map(|row| row_item(id, 1, row)).collect();
    };

    rows.iter()
        .enumerate()
        .map(|(i, row)| match i.cmp(&anchor_i) {
            Ordering::Less => row_item(id, 1, row),
            Ordering::Greater => row_item(id, 2, row),
            Ordering::Equal => anchor(row),
        })
        .collect()
}

/// Whether a row has nothing to put a cursor on: blank, or a rule the renderer
/// drew between commits (delta's `ol`/`ul`/`box` commit decorations).
fn is_decoration(row: &RenderedRow) -> bool {
    row.iter()
        .flat_map(|(text, _)| text.chars())
        .all(|c| c.is_whitespace() || BOX_DRAWING.contains(&c))
}

const BOX_DRAWING: std::ops::RangeInclusive<char> = '\u{2500}'..='\u{257f}';

fn row_item(id: ItemId, depth: usize, row: &Rc<RenderedRow>) -> Item {
    Item {
        id,
        depth,
        unselectable: true,
        rendered: Some(Rc::clone(row)),
        ..Default::default()
    }
}

/// Build the interactive rebase todo view: each entry's commit is drawn with the
/// rows the log command gave it (so it looks like the log view), prefixed with
/// the action git will take. Entries that aren't commits (`exec`, `break`, …)
/// show their instruction verbatim.
pub(crate) fn rebase_todo_items(
    config: &Config,
    repo: &Repository,
    todo: &Rc<RefCell<RebaseTodo>>,
    rows_by_commit: &HashMap<String, Vec<Rc<RenderedRow>>>,
) -> Vec<Item> {
    let mut items = Vec::new();

    for (index, entry) in todo.borrow().entries.iter().enumerate() {
        let data = ItemData::RebaseTodo {
            todo: Rc::clone(todo),
            index,
        };
        let (id, keyword, rows) = match entry {
            TodoEntry::Commit { action, oid } => (
                hash(oid),
                Some(*action),
                rows_by_commit
                    .get(oid)
                    .cloned()
                    .unwrap_or_else(|| vec![Rc::new(commit_row(config, repo, oid))]),
            ),
            TodoEntry::Other(instruction) => (
                hash(instruction),
                None,
                vec![Rc::new(vec![(instruction.clone(), Style::new())])],
            ),
        };

        items.extend(block_items(id, &rows, |row| Item {
            data: data.clone(),
            unselectable: false,
            ..row_item(id, 1, &Rc::new(action_prefixed(config, keyword, row)))
        }));
    }

    items
}

/// The anchor row with the entry's action in front of it, so the instruction
/// reads as part of the commit's own line.
fn action_prefixed(
    config: &Config,
    action: Option<TodoAction>,
    row: &Rc<RenderedRow>,
) -> RenderedRow {
    let Some(action) = action else {
        return row.as_ref().clone();
    };

    // `pick` is what a rebase does with a commit anyway, so only the departures
    // from that are named — in a column, so the commits still line up.
    let styles = &config.style.rebase_todo;
    let style = Style::from(match action {
        TodoAction::Pick => return blank_prefixed(row),
        TodoAction::Reword => &styles.reword,
        TodoAction::Edit => &styles.edit,
        TodoAction::Squash => &styles.squash,
        TodoAction::Fixup => &styles.fixup,
        TodoAction::Drop => &styles.drop,
    });

    iter::once((format!("{:<7}", action.keyword()), style))
        .chain(row.iter().cloned())
        .collect()
}

fn blank_prefixed(row: &Rc<RenderedRow>) -> RenderedRow {
    iter::once((" ".repeat(7), Style::new()))
        .chain(row.iter().cloned())
        .collect()
}

/// A commit as gitu would show it in the built-in log, for when no log command
/// rendered it.
fn commit_row(config: &Config, repo: &Repository, oid: &str) -> RenderedRow {
    let commit = Oid::from_str(oid)
        .ok()
        .and_then(|oid| repo.find_commit(oid).ok());
    let Some(commit) = commit else {
        return vec![(oid.to_string(), Style::new())];
    };

    let short_id = commit
        .as_object()
        .short_id()
        .map(|id| String::from_utf8_lossy(&id).to_string())
        .unwrap_or_default();

    vec![
        (format!("{short_id} "), Style::from(&config.style.hash)),
        (commit.summary().unwrap_or("").to_string(), Style::new()),
    ]
}

fn commit_data(commit: &git2::Commit, references: &[(git2::Commit, Ref)]) -> ItemData {
    let short_id = commit
        .as_object()
        .short_id()
        .map(|id| String::from_utf8_lossy(&id).to_string())
        .unwrap_or_default();

    ItemData::Commit {
        oid: commit.id().to_string(),
        short_id,
        associated_references: references
            .iter()
            .filter(|(target, _)| target.id() == commit.id())
            .map(|(_, reference)| reference.clone())
            .collect(),
        summary: commit.summary().unwrap_or("").to_string(),
        author: commit.author().name().unwrap_or("").to_string(),
        age: short_age(commit.author().when()),
    }
}

/// A row of gitu's own at the top of a view, saying what went wrong in making
/// it.
pub(crate) fn error_row(config: &Config, message: String) -> Item {
    Item {
        unselectable: true,
        rendered: Some(Rc::new(vec![(
            message,
            Style::from(&config.style.error_msg),
        )])),
        ..Default::default()
    }
}

pub(crate) fn blank_line() -> Item {
    Item {
        depth: 0,
        unselectable: true,
        ..Default::default()
    }
}

/// A file identified as the same file in a rebuild of the diff: by its paths
/// and which of the files with those paths it is, not by its whole header,
/// whose `index` line changes as the file is edited or parts of it are staged.
fn file_id(diff: &Diff, file_i: usize) -> ItemId {
    file_id_as(diff, file_i, &diff.diff_type)
}

/// The id [`file_id`] gives the file in a diff of `diff_type`.
pub(crate) fn file_id_as(diff: &Diff, file_i: usize, diff_type: &DiffType) -> ItemId {
    let paths = |file_i| diff.file_diff_header(file_i).lines().next().unwrap_or("");
    let earlier = (0..file_i).filter(|&i| paths(i) == paths(file_i)).count();
    hash((
        "file",
        format!("{diff_type:?}"),
        &diff.commit,
        paths(file_i),
        earlier,
    ))
}

pub(crate) fn hash<T: Hash>(x: T) -> ItemId {
    let mut hasher = DefaultHasher::new();
    x.hash(&mut hasher);
    hasher.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diff_renderer::parse_ansi_lines;
    use crate::git::diff::{Diff, DiffType};

    const DIFF: &str = "diff --git a/f.rs b/f.rs\n\
                        index 1..2 100644\n\
                        --- a/f.rs\n\
                        +++ b/f.rs\n\
                        @@ -1,2 +1,2 @@\n\
                        \x20keep\n\
                        +added\n";

    fn diff_from(text: &str) -> Rc<Diff> {
        Rc::new(Diff {
            text: text.to_string(),
            diff_type: DiffType::WorkdirToIndex,
            file_diffs: crate::gitu_diff::Parser::new(text).parse_diff().unwrap(),
            commit: None,
            display: None,
        })
    }

    fn hunk_line_rows(items: &[Item]) -> Vec<(usize, bool)> {
        items
            .iter()
            .skip_while(|item| !matches!(item.data, ItemData::HunkLine { .. }))
            .map(|item| (item.depth, item.unselectable))
            .collect()
    }

    #[test]
    fn rendered_spans_keep_hyperlinks() {
        let line = &parse_ansi_lines(
            "plain \x1b]8;;file:///tmp/a.rs:12\x1b\\linked\x1b]8;;\x1b\\ plain\n",
        )
        .lines[0];

        assert_eq!(
            rendered_spans(line)[1].0,
            "\x1b]8;;file:///tmp/a.rs:12\x1b\\linked\x1b]8;;\x1b\\"
        );
    }

    /// The rows before the first hunk, as (depth, selectable, is the file,
    /// text): the file's header as the renderer drew it, or as gitu draws it.
    fn file_header_rows(items: &[Item]) -> Vec<(usize, bool, bool, String)> {
        items
            .iter()
            .take_while(|item| !matches!(item.data, ItemData::Hunk { .. }))
            .map(|item| {
                let text = item
                    .rendered
                    .iter()
                    .flat_map(|row| row.iter())
                    .map(|(text, _)| text.as_str())
                    .collect();
                (
                    item.depth,
                    !item.unselectable,
                    matches!(item.data, ItemData::Delta { .. }),
                    text,
                )
            })
            .collect()
    }

    const ADDED: &str = "\x1b]1717;1;a;2;;f.rs\x1b\\+added\n";

    /// The renderer's file header is shown in place of gitu's: the file is the
    /// row naming it, and decoration below that folds away with the file.
    #[test]
    fn the_renderers_file_header_heads_the_file() {
        let diff = diff_from(DIFF);
        let lines = parse_ansi_lines(&format!(
            "\x1b]1717;1\x1b\\\n\
             \x1b]1717;1;f;;;f.rs\x1b\\• f.rs\n\
             \x1b]1717;1;f;;;f.rs\x1b\\──────\n\
             {ADDED}"
        ))
        .lines;

        let items = rendered_diff_items(&diff, &lines, 0, false, None, false);

        assert_eq!(
            file_header_rows(&items),
            [
                (0, true, true, "• f.rs".into()),
                (1, false, false, "──────".into()),
            ]
        );
    }

    /// Decoration drawn above the file's name stays above it, rather than
    /// becoming the row the file is selected and folded by.
    #[test]
    fn decoration_above_the_file_name_stays_above_it() {
        let diff = diff_from(DIFF);
        let lines = parse_ansi_lines(&format!(
            "\x1b]1717;1\x1b\\\n\
             \x1b]1717;1;f;;;f.rs\x1b\\─────┐\n\
             \x1b]1717;1;f;;;f.rs\x1b\\• f.rs │\n\
             \x1b]1717;1;f;;;f.rs\x1b\\─────┘\n\
             {ADDED}"
        ))
        .lines;

        let items = rendered_diff_items(&diff, &lines, 0, false, None, false);

        assert_eq!(
            file_header_rows(&items),
            [
                (0, false, false, "─────┐".into()),
                (0, true, true, "• f.rs │".into()),
                (1, false, false, "─────┘".into()),
            ]
        );
    }

    /// The blank row delta draws above each hunk header is kept above it, as in
    /// delta's own output, and folds with the file. The one above each file
    /// header is dropped, so that file headers are not spaced apart.
    #[test]
    fn blank_rows_above_headers_stay_above_them() {
        let diff = diff_from(
            "diff --git a/f.rs b/f.rs\n\
             index 1..2 100644\n\
             --- a/f.rs\n\
             +++ b/f.rs\n\
             @@ -1 +1,2 @@\n\
             \x20keep\n\
             +added\n\
             @@ -10 +11,2 @@\n\
             \x20keep\n\
             +again\n\
             diff --git a/g.rs b/g.rs\n\
             index 1..2 100644\n\
             --- a/g.rs\n\
             +++ b/g.rs\n\
             @@ -1 +1,2 @@\n\
             \x20keep\n\
             +added\n",
        );
        let lines = parse_ansi_lines(
            "\x1b]1717;1\x1b\\\n\
             \x1b]1717;1;f;;;f.rs\x1b\\f.rs\n\
             \n\
             \x1b]1717;1;h;1;;f.rs\x1b\\@@ 1\n\
             \x1b]1717;1;c;1;;f.rs\x1b\\ keep\n\
             \x1b]1717;1;a;2;;f.rs\x1b\\+added\n\
             \n\
             \x1b]1717;1;h;11;;f.rs\x1b\\@@ 11\n\
             \x1b]1717;1;c;11;;f.rs\x1b\\ keep\n\
             \x1b]1717;1;a;12;;f.rs\x1b\\+again\n\
             \n\
             \x1b]1717;1;f;;;g.rs\x1b\\g.rs\n\
             \n\
             \x1b]1717;1;h;1;;g.rs\x1b\\@@ 1\n\
             \x1b]1717;1;c;1;;g.rs\x1b\\ keep\n\
             \x1b]1717;1;a;2;;g.rs\x1b\\+added\n",
        )
        .lines;

        let items = rendered_diff_items(&diff, &lines, 0, false, None, false);

        let rows: Vec<(usize, bool, String)> = items
            .iter()
            .map(|item| {
                let text = item
                    .rendered
                    .iter()
                    .flat_map(|row| row.iter())
                    .map(|(text, _)| text.as_str())
                    .collect();
                (item.depth, !item.unselectable, text)
            })
            .collect();
        let row = |depth, selectable, text: &str| (depth, selectable, text.to_string());
        assert_eq!(
            rows,
            [
                row(0, true, "f.rs"),
                row(1, false, ""),
                row(1, true, "@@ 1"),
                row(2, false, " keep"),
                row(2, true, "+added"),
                row(1, false, ""),
                row(1, true, "@@ 11"),
                row(2, false, " keep"),
                row(2, true, "+again"),
                row(0, true, "g.rs"),
                row(1, false, ""),
                row(1, true, "@@ 1"),
                row(2, false, " keep"),
                row(2, true, "+added"),
            ]
        );
    }

    /// A renderer told to draw no file header (delta's `file-style = omit`)
    /// leaves gitu's.
    #[test]
    fn without_the_renderers_file_header_gitu_draws_its_own() {
        let diff = diff_from(DIFF);
        let lines = parse_ansi_lines(&format!("\x1b]1717;1\x1b\\\n{ADDED}")).lines;

        let items = rendered_diff_items(&diff, &lines, 0, false, None, false);

        assert_eq!(file_header_rows(&items), [(0, true, true, String::new())]);
    }

    /// A log of patches can change the same file in several commits, so a
    /// header belongs to the next file of its path, not the first.
    #[test]
    fn each_file_of_a_path_seen_twice_has_its_own_header() {
        let diff = diff_from(&DIFF.repeat(2));
        let lines = parse_ansi_lines(&format!(
            "\x1b]1717;1\x1b\\\n\
             \x1b]1717;1;f;;;f.rs\x1b\\• first\n\
             {ADDED}\
             \x1b]1717;1;f;;;f.rs\x1b\\• second\n\
             {ADDED}"
        ))
        .lines;

        let items = rendered_diff_items(&diff, &lines, 0, false, None, false);

        let file_rows: Vec<String> = items
            .iter()
            .filter(|item| matches!(item.data, ItemData::Delta { .. }))
            .map(|item| item.rendered.as_ref().unwrap()[0].0.clone())
            .collect();
        assert_eq!(file_rows, ["• first", "• second"]);
    }

    /// A renderer that wraps a long line emits several rows for it, re-emitting
    /// the same record on each (OSC-1717 §6.3). Those continuation rows are one
    /// diff line, so only the first takes the cursor; the rest nest under it, as
    /// a hunk's extra header rows do.
    #[test]
    fn wrapped_row_continuations_nest_under_their_line() {
        let diff = diff_from(DIFF);
        let lines = parse_ansi_lines(
            "\x1b]1717;1\x1b\\\n\
             \x1b]1717;1;a;2;;f.rs\x1b\\+added the first part of a long line\n\
             \x1b]1717;1;a;2;;f.rs\x1b\\ and its wrapped remainder\n",
        )
        .lines;

        let items = rendered_diff_items(&diff, &lines, 0, false, None, false);

        assert_eq!(
            hunk_line_rows(&items),
            vec![(2, false), (3, true)],
            "the wrapped remainder is not a second selectable diff line"
        );
    }

    /// Every diff line is drawn by the renderer: a renderer that annotates no
    /// row leaves the diff's files and hunks with no lines, rather than gitu
    /// drawing them itself.
    #[test]
    fn a_render_carrying_no_content_records_has_no_lines() {
        let diff = diff_from(DIFF);
        let mut config = crate::config::init_test_config().unwrap();
        config.general.diff_renderer.command = ["sh", "-c", r"printf '\033]1717;1\033\134\n'"]
            .map(String::from)
            .to_vec();

        let items = create_diff_items(&config, &Default::default(), &diff, 0, false, None);

        assert!(
            !items
                .iter()
                .any(|item| matches!(item.data, ItemData::HunkLine { .. }))
        );
    }

    /// A clean worktree has empty staged and unstaged diffs; running the
    /// renderer on them costs a process start each and draws nothing.
    #[test]
    fn an_empty_diff_does_not_run_the_renderer() {
        let dir = temp_dir::TempDir::new().unwrap();
        let ran = dir.child("ran");
        let mut config = crate::config::init_test_config().unwrap();
        config.general.diff_renderer.command = vec![
            "sh".into(),
            "-c".into(),
            r#"touch "$0""#.into(),
            ran.to_string_lossy().into_owned(),
        ];

        let items = create_diff_items(&config, &Default::default(), &diff_from(""), 0, false, None);

        assert!(items.is_empty());
        assert!(!ran.exists(), "the renderer ran");
    }

    /// However many rows a line wraps to, they are still one line: each is a
    /// continuation of the line, not of the row above it.
    #[test]
    fn a_line_wrapping_to_several_rows_stays_one_line() {
        let diff = diff_from(DIFF);
        let row = "\x1b]1717;1;a;2;;f.rs\x1b\\part\n";
        let lines = parse_ansi_lines(&format!("\x1b]1717;1\x1b\\\n{}", row.repeat(3))).lines;

        let items = rendered_diff_items(&diff, &lines, 0, false, None, false);

        assert_eq!(
            hunk_line_rows(&items),
            vec![(2, false), (3, true), (3, true)]
        );
    }

    /// Distinct lines that happen to be adjacent are not continuations.
    #[test]
    fn consecutive_rows_for_different_lines_are_both_selectable() {
        let diff = diff_from(DIFF);
        let lines = parse_ansi_lines(
            "\x1b]1717;1\x1b\\\n\
             \x1b]1717;1;a;2;;f.rs\x1b\\+added\n\
             \x1b]1717;1;c;1;;f.rs\x1b\\ keep\n",
        )
        .lines;

        let items = rendered_diff_items(&diff, &lines, 0, false, None, false);

        // The context row is unselectable for its own reason, but sits at the
        // same depth: it is a diff line, not a continuation.
        assert_eq!(hunk_line_rows(&items), vec![(2, false), (2, true)]);
    }
}
