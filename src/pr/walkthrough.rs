//! Guided walkthroughs of a commit range (`from_oid..to_oid`): narrative-ordered steps that
//! partition every `+`/`-` line of the diff exactly once, with per-step context and attention
//! levels.

use super::Side;
use crate::{Res, error::Error};
use git2::{Delta, DiffOptions, Oid, Repository};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};

/// A walkthrough chapter attached to a local PR, covering the diff `from_oid..to_oid`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Walkthrough {
    pub id: String,
    pub from_oid: String,
    pub to_oid: String,
    pub summary: String,
    pub steps: Vec<Step>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    pub created_at: chrono::DateTime<chrono::FixedOffset>,
}

/// The JSON manifest an agent or user passes to `delta tui review walkthrough set`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Manifest {
    pub summary: String,
    pub steps: Vec<Step>,
}

/// One conceptual step in a walkthrough.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Step {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub comment: String,
    #[serde(default)]
    pub attention: Attention,
    pub spans: Vec<Span>,
}

/// How much human attention a step needs: `high` is flagged, `low` starts folded.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Attention {
    High,
    #[default]
    Normal,
    Low,
}

fn default_context() -> usize {
    3
}

/// A slice of one file's diff claimed by a walkthrough step.
///
/// `old_lines` selects `-` lines (1-indexed inclusive in `from_oid`), `new_lines` selects `+`
/// lines (1-indexed inclusive in `to_oid`). Omitting both selects every `+` and `-` line in `path`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Span {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_lines: Option<[u32; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_lines: Option<[u32; 2]>,
    #[serde(default = "default_context")]
    pub context_before: usize,
    #[serde(default = "default_context")]
    pub context_after: usize,
}

#[derive(Clone, Debug)]
enum AlignedLine {
    Context { old: u32, new: u32, text: String },
    Delete { old: u32, text: String },
    Add { new: u32, text: String },
}

#[derive(Clone, Debug)]
struct FilePatch {
    old_path: Option<String>,
    new_path: Option<String>,
    path: String,
    lines: Vec<AlignedLine>,
}

/// Extract the full-context aligned diff between `from_oid` and `to_oid`.
fn extract_diff(repo: &Repository, from_oid: Oid, to_oid: Oid) -> Res<BTreeMap<String, FilePatch>> {
    let from_tree = repo
        .find_commit(from_oid)
        .and_then(|c| c.tree())
        .map_err(|e| Error::LocalPr(format!("Couldn't read commit {from_oid}: {e}")))?;
    let to_tree = repo
        .find_commit(to_oid)
        .and_then(|c| c.tree())
        .map_err(|e| Error::LocalPr(format!("Couldn't read commit {to_oid}: {e}")))?;

    let mut opts = DiffOptions::new();
    // Large enough to cover the whole file without overflowing libgit2's u32 arithmetic.
    opts.context_lines(1_000_000);
    let diff = repo
        .diff_tree_to_tree(Some(&from_tree), Some(&to_tree), Some(&mut opts))
        .map_err(|e| Error::LocalPr(format!("Couldn't diff {from_oid}..{to_oid}: {e}")))?;

    let mut files: BTreeMap<String, FilePatch> = BTreeMap::new();
    for delta in diff.deltas() {
        let old_path = (delta.status() != Delta::Added)
            .then(|| delta.old_file().path().map(path_str))
            .flatten();
        let new_path = (delta.status() != Delta::Deleted)
            .then(|| delta.new_file().path().map(path_str))
            .flatten();
        let path = new_path
            .clone()
            .or_else(|| old_path.clone())
            .unwrap_or_default();
        files.entry(path.clone()).or_insert_with(|| FilePatch {
            old_path,
            new_path,
            path,
            lines: Vec::new(),
        });
    }
    diff.foreach(
        &mut |_, _| true,
        None,
        None,
        Some(&mut |delta, _hunk, line| {
            let path = delta
                .new_file()
                .path()
                .or_else(|| delta.old_file().path())
                .map(path_str)
                .unwrap_or_default();
            let Some(file) = files.get_mut(&path) else {
                return true;
            };
            let text = String::from_utf8_lossy(line.content())
                .trim_end_matches('\n')
                .to_owned();
            match line.origin() {
                ' ' => {
                    if let (Some(old), Some(new)) = (line.old_lineno(), line.new_lineno()) {
                        file.lines.push(AlignedLine::Context { old, new, text });
                    }
                }
                '-' => {
                    if let Some(old) = line.old_lineno() {
                        file.lines.push(AlignedLine::Delete { old, text });
                    }
                }
                '+' => {
                    if let Some(new) = line.new_lineno() {
                        file.lines.push(AlignedLine::Add { new, text });
                    }
                }
                _ => {}
            }
            true
        }),
    )
    .map_err(|e| Error::LocalPr(format!("Couldn't inspect diff {from_oid}..{to_oid}: {e}")))?;

    Ok(files)
}

fn path_str(path: &std::path::Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

fn span_matches_line(span: &Span, line: &AlignedLine) -> Option<(Side, u32)> {
    let whole_file = span.old_lines.is_none() && span.new_lines.is_none();
    match line {
        AlignedLine::Context { .. } => None,
        AlignedLine::Delete { old, .. } => {
            if whole_file
                || span
                    .old_lines
                    .is_some_and(|[start, end]| *old >= start && *old <= end)
            {
                Some((Side::Old, *old))
            } else {
                None
            }
        }
        AlignedLine::Add { new, .. } => {
            if whole_file
                || span
                    .new_lines
                    .is_some_and(|[start, end]| *new >= start && *new <= end)
            {
                Some((Side::New, *new))
            } else {
                None
            }
        }
    }
}

/// Validate `manifest` against `from_oid..to_oid`: every `+`/`-` line in the diff must be covered
/// by exactly one span across `manifest.steps`.
pub(crate) fn validate(
    repo: &Repository,
    from_oid: Oid,
    to_oid: Oid,
    manifest: &Manifest,
) -> Res<()> {
    if from_oid == to_oid {
        return Err(Error::LocalPr(format!(
            "No changes between {} and {}",
            short_oid(from_oid),
            short_oid(to_oid)
        )));
    }
    if manifest.summary.trim().is_empty() {
        return Err(Error::LocalPr("Walkthrough summary cannot be empty".into()));
    }
    if manifest.steps.is_empty() {
        return Err(Error::LocalPr(
            "Walkthrough must contain at least one step".into(),
        ));
    }

    let files = extract_diff(repo, from_oid, to_oid)?;
    if files.is_empty() {
        return Err(Error::LocalPr(format!(
            "No changes between {} and {}",
            short_oid(from_oid),
            short_oid(to_oid)
        )));
    }

    let mut claimed: HashMap<(String, Side, u32), usize> = HashMap::new();
    let mut claimed_empty_files: HashMap<String, usize> = HashMap::new();
    let mut overlaps: Vec<String> = Vec::new();

    for (step_idx, step) in manifest.steps.iter().enumerate() {
        let step_num = step_idx + 1;
        if step.comment.trim().is_empty() {
            return Err(Error::LocalPr(format!(
                "Step {step_num}: comment cannot be empty"
            )));
        }
        if step.spans.is_empty() {
            return Err(Error::LocalPr(format!(
                "Step {step_num}: must contain at least one span"
            )));
        }
        for span in &step.spans {
            if let Some([start, end]) = span.old_lines
                && (start == 0 || start > end)
            {
                return Err(Error::LocalPr(format!(
                    "Step {step_num}: invalid old_lines [{start}, {end}] in {}",
                    span.path
                )));
            }
            if let Some([start, end]) = span.new_lines
                && (start == 0 || start > end)
            {
                return Err(Error::LocalPr(format!(
                    "Step {step_num}: invalid new_lines [{start}, {end}] in {}",
                    span.path
                )));
            }
            let Some(file) = files.get(&span.path) else {
                return Err(Error::LocalPr(format!(
                    "Step {step_num}: path \"{}\" is not in the diff",
                    span.path
                )));
            };
            let file_has_line_changes = file
                .lines
                .iter()
                .any(|l| !matches!(l, AlignedLine::Context { .. }));
            let mut matched_any = false;
            for line in &file.lines {
                if let Some((side, lineno)) = span_matches_line(span, line) {
                    matched_any = true;
                    let key = (span.path.clone(), side, lineno);
                    if let Some(&prev_step) = claimed.get(&key) {
                        let side_name = match side {
                            Side::Old => "old",
                            Side::New => "new",
                        };
                        overlaps.push(format!(
                            "  {}: {side_name} {lineno} (claimed by step {prev_step} and step {step_num})",
                            span.path
                        ));
                    } else {
                        claimed.insert(key, step_num);
                    }
                }
            }
            if !matched_any {
                if !file_has_line_changes && span.old_lines.is_none() && span.new_lines.is_none() {
                    if let Some(&prev_step) = claimed_empty_files.get(&span.path) {
                        overlaps.push(format!(
                            "  {}: file claimed by step {prev_step} and step {step_num}",
                            span.path
                        ));
                    } else {
                        claimed_empty_files.insert(span.path.clone(), step_num);
                    }
                } else {
                    return Err(Error::LocalPr(format!(
                        "Step {step_num}: span in \"{}\" matched no changed lines",
                        span.path
                    )));
                }
            }
        }
    }

    if !overlaps.is_empty() {
        return Err(Error::LocalPr(format!(
            "Walkthrough claims some changed lines more than once:\n{}",
            overlaps.join("\n")
        )));
    }

    let mut uncovered: Vec<String> = Vec::new();
    for (path, file) in &files {
        let mut missing_old = Vec::new();
        let mut missing_new = Vec::new();
        let mut has_changes = false;
        for line in &file.lines {
            match line {
                AlignedLine::Delete { old, .. } => {
                    has_changes = true;
                    if !claimed.contains_key(&(path.clone(), Side::Old, *old)) {
                        missing_old.push(*old);
                    }
                }
                AlignedLine::Add { new, .. } => {
                    has_changes = true;
                    if !claimed.contains_key(&(path.clone(), Side::New, *new)) {
                        missing_new.push(*new);
                    }
                }
                AlignedLine::Context { .. } => {}
            }
        }
        if !has_changes {
            if !claimed_empty_files.contains_key(path) {
                uncovered.push(format!("  {path}: file change not covered"));
            }
            continue;
        }
        let mut parts = Vec::new();
        if !missing_old.is_empty() {
            parts.push(format!("old {}", format_ranges(&missing_old)));
        }
        if !missing_new.is_empty() {
            parts.push(format!("new {}", format_ranges(&missing_new)));
        }
        if !parts.is_empty() {
            uncovered.push(format!("  {path}: {}", parts.join(", ")));
        }
    }

    if !uncovered.is_empty() {
        return Err(Error::LocalPr(format!(
            "Walkthrough does not cover all changed lines:\n{}",
            uncovered.join("\n")
        )));
    }

    Ok(())
}

fn format_ranges(lines: &[u32]) -> String {
    let mut ranges = Vec::new();
    let mut iter = lines.iter().copied();
    let Some(mut start) = iter.next() else {
        return String::new();
    };
    let mut end = start;
    for n in iter {
        if n == end + 1 {
            end = n;
        } else {
            ranges.push(format_range(start, end));
            start = n;
            end = n;
        }
    }
    ranges.push(format_range(start, end));
    ranges.join(", ")
}

fn format_range(start: u32, end: u32) -> String {
    if start == end {
        start.to_string()
    } else {
        format!("{start}..={end}")
    }
}

pub(crate) fn short_oid(oid: Oid) -> String {
    let s = oid.to_string();
    s[..s.len().min(7)].to_owned()
}

/// Which chapter, step, and span produced each `file_i` in a synthesized walkthrough diff.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct EmittedSpan {
    pub chapter_i: usize,
    pub step_i: usize,
    pub span_i: usize,
}

/// Synthesize one unified diff containing all spans across `chapters` in chapter/step order,
/// returning the diff text and a mapping from each emitted `diff --git` file index (`file_i`)
/// back to its `(chapter_i, step_i, span_i)`.
///
/// Chapters whose commits are no longer in the repository are skipped cleanly (their steps will
/// still render their prose with a note).
pub(crate) fn build_combined_diff(
    repo: &Repository,
    chapters: &[Walkthrough],
) -> (String, Vec<EmittedSpan>) {
    let mut patch = String::new();
    let mut emitted = Vec::new();
    // Cache extracted diffs by `(from_oid, to_oid)` so we don't recompute if needed.
    let mut cache: HashMap<(String, String), Option<BTreeMap<String, FilePatch>>> = HashMap::new();

    for (chapter_i, chapter) in chapters.iter().enumerate() {
        let key = (chapter.from_oid.clone(), chapter.to_oid.clone());
        let files = cache.entry(key).or_insert_with(|| {
            let from_oid = Oid::from_str(&chapter.from_oid).ok()?;
            let to_oid = Oid::from_str(&chapter.to_oid).ok()?;
            extract_diff(repo, from_oid, to_oid).ok()
        });
        let Some(files) = files else {
            continue;
        };
        for (step_i, step) in chapter.steps.iter().enumerate() {
            for (span_i, span) in step.spans.iter().enumerate() {
                let Some(file) = files.get(&span.path) else {
                    continue;
                };
                if let Some(section) = build_span_section(file, span) {
                    patch.push_str(&section);
                    emitted.push(EmittedSpan {
                        chapter_i,
                        step_i,
                        span_i,
                    });
                }
            }
        }
    }

    (patch, emitted)
}

/// Build one `diff --git ...` unified-diff section for `span` within `file`.
fn build_span_section(file: &FilePatch, span: &Span) -> Option<String> {
    let selected: Vec<bool> = file
        .lines
        .iter()
        .map(|l| span_matches_line(span, l).is_some())
        .collect();
    if !selected.iter().any(|&s| s) {
        return None;
    }

    // Partition `file.lines` into segments that do not cross unselected `+`/`-` lines so every
    // emitted hunk has exact, consistent old/new line counts and line numbers.
    let mut hunk_ranges: Vec<(usize, usize)> = Vec::new();
    let n = file.lines.len();
    let mut seg_start = 0;
    while seg_start < n {
        if is_unselected_change(&file.lines[seg_start], selected[seg_start]) {
            seg_start += 1;
            continue;
        }
        let mut seg_end = seg_start;
        while seg_end < n && !is_unselected_change(&file.lines[seg_end], selected[seg_end]) {
            seg_end += 1;
        }
        // Within `seg_start..seg_end`, find expanded ranges around selected lines and merge them.
        let mut expanded: Vec<(usize, usize)> = Vec::new();
        for (i, &is_selected) in selected.iter().enumerate().take(seg_end).skip(seg_start) {
            if is_selected {
                let lo = i.saturating_sub(span.context_before).max(seg_start);
                let hi = (i + span.context_after).min(seg_end - 1);
                if let Some(last) = expanded.last_mut()
                    && lo <= last.1 + 1
                {
                    last.1 = last.1.max(hi);
                } else {
                    expanded.push((lo, hi));
                }
            }
        }
        hunk_ranges.extend(expanded);
        seg_start = seg_end;
    }

    if hunk_ranges.is_empty() {
        return None;
    }

    let mut out = String::new();
    let a_path = file.old_path.as_deref().unwrap_or(&file.path);
    let b_path = file.new_path.as_deref().unwrap_or(&file.path);
    out.push_str(&format!("diff --git a/{a_path} b/{b_path}\n"));
    if file.old_path.is_none() {
        out.push_str("new file mode 100644\n");
        out.push_str("--- /dev/null\n");
        out.push_str(&format!("+++ b/{b_path}\n"));
    } else if file.new_path.is_none() {
        out.push_str("deleted file mode 100644\n");
        out.push_str(&format!("--- a/{a_path}\n"));
        out.push_str("+++ /dev/null\n");
    } else {
        out.push_str(&format!("--- a/{a_path}\n"));
        out.push_str(&format!("+++ b/{b_path}\n"));
    }

    for (lo, hi) in hunk_ranges {
        let slice = &file.lines[lo..=hi];
        let old_count = slice
            .iter()
            .filter(|l| matches!(l, AlignedLine::Context { .. } | AlignedLine::Delete { .. }))
            .count();
        let new_count = slice
            .iter()
            .filter(|l| matches!(l, AlignedLine::Context { .. } | AlignedLine::Add { .. }))
            .count();
        let old_start = slice
            .iter()
            .find_map(|l| match l {
                AlignedLine::Context { old, .. } | AlignedLine::Delete { old, .. } => Some(*old),
                AlignedLine::Add { .. } => None,
            })
            .unwrap_or_else(|| {
                if file.old_path.is_none() {
                    0
                } else {
                    prev_old_lineno(&file.lines, lo)
                }
            });
        let new_start = slice
            .iter()
            .find_map(|l| match l {
                AlignedLine::Context { new, .. } | AlignedLine::Add { new, .. } => Some(*new),
                AlignedLine::Delete { .. } => None,
            })
            .unwrap_or_else(|| {
                if file.new_path.is_none() {
                    0
                } else {
                    prev_new_lineno(&file.lines, lo)
                }
            });

        out.push_str(&format!(
            "@@ -{old_start},{old_count} +{new_start},{new_count} @@\n"
        ));
        for line in slice {
            match line {
                AlignedLine::Context { text, .. } => {
                    out.push(' ');
                    out.push_str(text);
                    out.push('\n');
                }
                AlignedLine::Delete { text, .. } => {
                    out.push('-');
                    out.push_str(text);
                    out.push('\n');
                }
                AlignedLine::Add { text, .. } => {
                    out.push('+');
                    out.push_str(text);
                    out.push('\n');
                }
            }
        }
    }

    Some(out)
}

fn is_unselected_change(line: &AlignedLine, selected: bool) -> bool {
    !selected && !matches!(line, AlignedLine::Context { .. })
}

fn prev_old_lineno(lines: &[AlignedLine], before: usize) -> u32 {
    lines[..before]
        .iter()
        .rev()
        .find_map(|l| match l {
            AlignedLine::Context { old, .. } | AlignedLine::Delete { old, .. } => Some(*old),
            AlignedLine::Add { .. } => None,
        })
        .unwrap_or(0)
}

fn prev_new_lineno(lines: &[AlignedLine], before: usize) -> u32 {
    lines[..before]
        .iter()
        .rev()
        .find_map(|l| match l {
            AlignedLine::Context { new, .. } | AlignedLine::Add { new, .. } => Some(*new),
            AlignedLine::Delete { .. } => None,
        })
        .unwrap_or(0)
}

/// Format walkthrough chapters as readable markdown for `delta tui review walkthrough show`.
pub(crate) fn format_markdown(chapters: &[Walkthrough]) -> String {
    if chapters.is_empty() {
        return "No walkthroughs.\n".into();
    }
    let mut out = String::new();
    for (i, chapter) in chapters.iter().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        let from = &chapter.from_oid[..chapter.from_oid.len().min(7)];
        let to = &chapter.to_oid[..chapter.to_oid.len().min(7)];
        let by = chapter
            .agent
            .as_deref()
            .map(|a| format!(" by {a}"))
            .unwrap_or_default();
        out.push_str(&format!(
            "# Chapter {} ({from}..{to}{by}, id: {})\n\n{}\n",
            i + 1,
            chapter.id,
            chapter.summary.trim()
        ));
        let total = chapter.steps.len();
        for (s, step) in chapter.steps.iter().enumerate() {
            let flag = match step.attention {
                Attention::High => " [HIGH]",
                Attention::Normal => "",
                Attention::Low => " [low]",
            };
            let title = step
                .title
                .as_deref()
                .map(|t| format!(" {t}"))
                .unwrap_or_default();
            out.push_str(&format!("\n## [{}/{}]{title}{flag}\n\n", s + 1, total));
            out.push_str(step.comment.trim());
            out.push('\n');
            let paths: HashSet<&str> = step.spans.iter().map(|sp| sp.path.as_str()).collect();
            let mut sorted: Vec<&str> = paths.into_iter().collect();
            sorted.sort_unstable();
            out.push_str(&format!("\nFiles: {}\n", sorted.join(", ")));
        }
    }
    out
}
