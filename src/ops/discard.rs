use super::{Action, OpTrait, confirm};
use crate::{
    Res,
    app::{App, State},
    config::ConfirmDiscardOption,
    git::{
        self,
        diff::{DiffType, PatchMode},
    },
    item_data::{ItemData, Ref},
    term::Term,
};
use std::{path::PathBuf, process::Command, rc::Rc};

pub(crate) struct Discard;
impl OpTrait for Discard {
    fn get_action(&self, target: &ItemData) -> Option<Action> {
        let action = match target {
            ItemData::Reference {
                kind: Ref::Head(branch),
                ..
            } => discard_branch(branch.clone()),
            target if super::is_patch_of_merge_conflict(target, true) => {
                super::refuse_patch_of_merge_conflict()
            }
            ItemData::Untracked(file) => clean_file(file.clone()),
            ItemData::CommentEditor { .. } => super::pr::discard_editor(),
            ItemData::ReviewThread { .. } | ItemData::ReviewComment { .. } => {
                let (thread_id, comment_id) = super::pr::comment_of(target)?;
                super::pr::delete_comment(thread_id, comment_id)
            }
            ItemData::Delta { diff, file_i, .. } => {
                let patch = diff.format_file_patch(*file_i);
                match diff.diff_type {
                    DiffType::WorkdirToIndex => reverse_worktree(patch),
                    DiffType::IndexToTree => reverse_index_and_worktree(patch),
                    DiffType::TreeToTree => reverse_index_and_worktree(patch),
                }
            }
            ItemData::Hunk {
                diff,
                file_i,
                hunk_i,
            } => {
                let patch = diff.format_hunk_patch(*file_i, *hunk_i);
                match diff.diff_type {
                    DiffType::WorkdirToIndex => reverse_worktree(patch),
                    DiffType::IndexToTree => reverse_index_and_worktree(patch),
                    DiffType::TreeToTree => reverse_index_and_worktree(patch),
                }
            }
            ItemData::HunkLine {
                diff,
                file_i,
                hunk_i,
                line_indices,
                ..
            } => {
                let patch =
                    diff.format_lines_patch(*file_i, *hunk_i, line_indices, PatchMode::Reverse);

                match diff.diff_type {
                    DiffType::WorkdirToIndex => reverse_worktree(patch),
                    DiffType::IndexToTree => reverse_index_and_worktree(patch),
                    DiffType::TreeToTree => reverse_index_and_worktree(patch),
                }
            }
            _ => return None,
        };

        Some(action)
    }

    fn is_target_op(&self) -> bool {
        true
    }

    fn display(&self, _state: &State) -> String {
        "Discard".into()
    }
}

fn discard_branch(branch: String) -> Action {
    Rc::new(move |app, term| {
        confirm(app, term, "Really discard? [y/n]")?;
        super::branch::delete(app, term, &branch)
    })
}

fn clean_file(file: PathBuf) -> Action {
    Rc::new(move |app, term| {
        confirm_discard(app, term)?;

        let mut cmd = git::with_literal_paths();
        cmd.args(["clean", "--force", "--"]);
        cmd.arg(&file);

        app.run_cmd(term, &[], cmd)
    })
}

fn reverse_worktree(patch: String) -> Action {
    let patch_bytes = patch.into_bytes();

    Rc::new(move |app, term| {
        confirm_discard(app, term)?;

        let mut cmd = Command::new("git");
        cmd.args(["apply", "--reverse", "--recount"]);
        app.run_cmd(term, &patch_bytes, cmd)
    })
}

fn reverse_index_and_worktree(patch: String) -> Action {
    let patch_bytes = patch.into_bytes();

    Rc::new(move |app, term| {
        confirm_discard(app, term)?;

        let mut cmd = Command::new("git");
        cmd.args(["apply", "--reverse", "--index", "--recount"]);
        app.run_cmd(term, &patch_bytes, cmd)
    })
}

fn confirm_discard(app: &mut App, term: &mut Term) -> Res<()> {
    if app.state.config.general.confirm_discard <= ConfirmDiscardOption::File {
        confirm(app, term, "Really discard? [y/n]")?;
    }
    Ok(())
}
