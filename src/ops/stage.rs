use super::OpTrait;
use crate::{
    Action,
    app::{App, State},
    git::{
        self,
        diff::{Diff, DiffType, PatchMode},
    },
    gitu_diff::Status,
    item_data::ItemData,
    term::Term,
};
use std::{ffi::OsString, process::Command, rc::Rc};

pub(crate) struct Stage;
impl OpTrait for Stage {
    fn get_action(&self, target: &ItemData) -> Option<Action> {
        let action = match target {
            // Staging part of a patch git never took from the working tree is
            // either a no-op or a cherry-pick, so it is not on offer.
            ItemData::Delta { diff, .. }
            | ItemData::Hunk { diff, .. }
            | ItemData::HunkLine { diff, .. }
                if !matches!(diff.diff_type, DiffType::WorkdirToIndex) =>
            {
                return None;
            }
            // Staging the file marks the conflict resolved.
            target if super::is_patch_of_merge_conflict(target, false) => {
                super::refuse_patch_of_merge_conflict()
            }
            ItemData::AllUnstaged(_) => stage_unstaged(),
            ItemData::AllUntracked(untracked) => stage_untracked(untracked.clone()),
            ItemData::Untracked(u) => stage_file(u.into()),
            ItemData::Delta { diff, file_i, .. } => {
                let diff_header = &diff.file_diffs[*file_i].header;
                let file_path = match diff_header.status {
                    Status::Deleted => &diff_header.old_file,
                    _ => &diff_header.new_file,
                };
                stage_file(file_path.fmt(&diff.text).into_owned().into())
            }
            ItemData::Hunk {
                diff,
                file_i,
                hunk_i,
            } => stage_patch(Rc::clone(diff), *file_i, *hunk_i),
            ItemData::HunkLine {
                diff,
                file_i,
                hunk_i,
                line_indices,
                ..
            } => stage_line(Rc::clone(diff), *file_i, *hunk_i, line_indices.clone()),
            _ => return None,
        };

        Some(action)
    }

    fn is_target_op(&self) -> bool {
        true
    }

    fn display(&self, _state: &State) -> String {
        "Stage".into()
    }
}

pub(crate) struct ToggleStage;
impl OpTrait for ToggleStage {
    fn get_action(&self, target: &ItemData) -> Option<Action> {
        Stage
            .get_action(target)
            .or_else(|| super::unstage::Unstage.get_action(target))
    }

    fn is_target_op(&self) -> bool {
        true
    }

    fn display(&self, _state: &State) -> String {
        "Toggle stage".into()
    }
}

fn stage_unstaged() -> Action {
    Rc::new(move |app: &mut App, term: &mut Term| {
        let mut cmd = Command::new("git");
        cmd.args(["add", "-u", "."]);

        app.run_cmd(term, &[], cmd)
    })
}

fn stage_untracked(untracked: Vec<std::path::PathBuf>) -> Action {
    Rc::new(move |app: &mut App, term: &mut Term| {
        let mut cmd = git::with_literal_paths();
        cmd.args(["add", "--"]);
        cmd.args(untracked.clone());

        app.run_cmd(term, &[], cmd)
    })
}

fn stage_file(file: OsString) -> Action {
    Rc::new(move |app, term| {
        let mut cmd = git::with_literal_paths();
        cmd.args(["add", "--"]);
        cmd.arg(&file);

        app.run_cmd(term, &[], cmd)
    })
}

fn stage_patch(diff: Rc<Diff>, file_i: usize, hunk_i: usize) -> Action {
    Rc::new(move |app, term| {
        let mut cmd = Command::new("git");
        cmd.args(["apply", "--cached"]);
        app.run_cmd(
            term,
            &diff.format_hunk_patch(file_i, hunk_i).into_bytes(),
            cmd,
        )
    })
}

fn stage_line(diff: Rc<Diff>, file_i: usize, hunk_i: usize, line_indices: Vec<usize>) -> Action {
    Rc::new(move |app, term| {
        let mut cmd = Command::new("git");
        cmd.args(["apply", "--cached", "--recount"]);

        let input = diff
            .format_lines_patch(file_i, hunk_i, &line_indices, PatchMode::Normal)
            .into_bytes();

        app.run_cmd(term, &input, cmd)
    })
}
