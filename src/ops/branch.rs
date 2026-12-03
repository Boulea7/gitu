use super::{Action, OpTrait};
use crate::{
    Res,
    app::{App, PromptParams, State},
    error::Error,
    git::{
        self, does_branch_exist, get_current_branch, get_current_branch_name, is_branch_merged,
        remote::get_branch_upstream,
    },
    item_data::{ItemData, Ref},
    menu::arg::Arg,
    picker::{PickerParams, PickerState},
    term::Term,
};
use std::{process::Command, rc::Rc};

pub(crate) fn init_args() -> Vec<Arg> {
    vec![]
}

pub(crate) struct Checkout;
impl OpTrait for Checkout {
    fn get_action(&self, _target: &ItemData) -> Option<Action> {
        Some(Rc::new(move |app: &mut App, term: &mut Term| {
            let result = app.pick(
                term,
                PickerState::with_refs(PickerParams {
                    prompt: "Checkout".into(),
                    refs: &git::branches_tags(&*app.state.repo()?)?,
                    exclude_ref: git::head_ref(&*app.state.repo()?)?,
                    default: app.selected_rev(),
                    allow_custom_input: true,
                }),
            )?;

            if let Some(data) = result {
                let rev = data.display();
                checkout(app, term, rev)?;
            }

            Ok(())
        }))
    }

    fn display(&self, _state: &State) -> String {
        "Checkout branch/revision".into()
    }
}

fn checkout(app: &mut App, term: &mut Term, rev: &str) -> Res<()> {
    if let Some(selector) = pr_selector(rev) {
        return checkout_github_pr(app, term, selector);
    }
    let mut cmd = Command::new("git");
    cmd.args(["checkout", rev]);

    app.run_cmd(term, &[], cmd)?;
    Ok(())
}

/// If `rev` is a `#<number>` PR reference or a GitHub PR URL (`https://.../pull/<number>`),
/// return the selector to pass to `GitHub::pr`. Bare numbers are NOT treated as PRs because they
/// can collide with short commit hashes or branch names.
fn pr_selector(rev: &str) -> Option<&str> {
    let trimmed = rev.trim();
    if let Some(num) = trimmed.strip_prefix('#')
        && !num.is_empty()
        && num.bytes().all(|b| b.is_ascii_digit())
    {
        return Some(num);
    }
    if (trimmed.starts_with("https://") || trimmed.starts_with("http://"))
        && trimmed.contains("/pull/")
    {
        return Some(trimmed);
    }
    None
}

fn checkout_github_pr(app: &mut App, term: &mut Term, selector: &str) -> Res<()> {
    let repo = app.state.repo()?;
    let workdir = repo.workdir().ok_or(Error::NoRepoWorkdir)?;
    let uncommitted = git::status(workdir)?
        .files
        .iter()
        .any(|file| file.status_code != ['?', '?']);
    if uncommitted {
        return Err(Error::PrCheckoutDirty);
    }
    let github = std::sync::Arc::clone(&app.state.github);
    let pr = github.pr(Some(selector))?;
    app.run_cmd(term, &[], github.checkout(&pr))?;
    app.display_info(format!("Checked out PR #{}", pr.number));
    Ok(())
}

pub(crate) struct CheckoutNewBranch;
impl OpTrait for CheckoutNewBranch {
    fn get_action(&self, _target: &ItemData) -> Option<Action> {
        Some(Rc::new(|app: &mut App, term: &mut Term| {
            let branch_name = app.prompt(
                term,
                &PromptParams {
                    prompt: "Create and checkout branch".into(),
                    ..Default::default()
                },
            )?;

            checkout_new_branch_prompt_update(app, term, &branch_name)?;
            Ok(())
        }))
    }

    fn display(&self, _state: &State) -> String {
        "Checkout new branch".into()
    }
}

fn checkout_new_branch_prompt_update(app: &mut App, term: &mut Term, branch_name: &str) -> Res<()> {
    let mut cmd = Command::new("git");
    cmd.args(["checkout", "-b", branch_name]);
    app.run_cmd(term, &[], cmd)?;
    Ok(())
}

pub(crate) struct Delete;
impl OpTrait for Delete {
    fn get_action(&self, target: &ItemData) -> Option<Action> {
        let default = target.rev();

        Some(Rc::new(move |app: &mut App, term: &mut Term| {
            let result = app.pick(
                term,
                PickerState::with_branches(PickerParams {
                    prompt: "Delete".into(),
                    refs: &git::branches(&*app.state.repo()?, None)?,
                    exclude_ref: git::head_ref(&*app.state.repo()?)?,
                    default: default.clone(),
                    allow_custom_input: false,
                }),
            )?;

            if let Some(data) = result {
                let branch_name = data.display();
                delete(app, term, branch_name)?;
            }

            Ok(())
        }))
    }

    fn display(&self, _state: &State) -> String {
        "Delete branch".into()
    }
}

pub fn delete(app: &mut App, term: &mut Term, branch_name: &str) -> Res<()> {
    if branch_name.is_empty() {
        return Err(Error::BranchNameRequired);
    }

    let repo = app.state.repo()?;
    if get_current_branch_name(&repo).unwrap() == branch_name {
        return Err(Error::CannotDeleteCurrentBranch);
    }

    let mut cmd = Command::new("git");
    cmd.args(["branch", "-d"]);

    if !is_branch_merged(&repo, branch_name).unwrap_or(false) {
        app.confirm(term, "Branch is not fully merged. Really delete? [y/n]")?;
        cmd.arg("-f");
    }

    cmd.arg(branch_name);

    app.run_cmd(term, &[], cmd)?;
    Ok(())
}

pub(crate) struct Rename;
impl OpTrait for Rename {
    fn get_action(&self, target: &ItemData) -> Option<Action> {
        let default = target.rev();

        Some(Rc::new(move |app: &mut App, term: &mut Term| {
            let result = app.pick(
                term,
                PickerState::with_branches(PickerParams {
                    prompt: "Rename branch".into(),
                    refs: &git::branches(&*app.state.repo()?, None)?,
                    exclude_ref: None,
                    default: default.clone(),
                    allow_custom_input: false,
                }),
            )?;

            if let Some(data) = result {
                let old_name = data.display().to_string();

                let new_name = app.prompt(
                    term,
                    &PromptParams {
                        prompt: "Rename branch to".into(),
                        ..Default::default()
                    },
                )?;

                if new_name.is_empty() {
                    return Err(Error::BranchNameRequired);
                }

                rename(app, term, &old_name, &new_name)?;
            }

            Ok(())
        }))
    }

    fn display(&self, _state: &State) -> String {
        "Rename branch".into()
    }
}

pub fn rename(app: &mut App, term: &mut Term, old_name: &str, new_name: &str) -> Res<()> {
    let mut cmd = Command::new("git");
    cmd.args(["branch", "-m", old_name, new_name]);

    app.run_cmd(term, &[], cmd)?;
    Ok(())
}

pub(crate) struct Spinoff;
impl OpTrait for Spinoff {
    fn get_action(&self, target: &ItemData) -> Option<Action> {
        let default = match target {
            ItemData::Reference {
                kind: Ref::Head(branch),
                ..
            } => Some(branch.clone()),
            _ => None,
        };

        Some(Rc::new(move |app: &mut App, term: &mut Term| {
            let default = default.clone();

            let new_branch_name = app.prompt(
                term,
                &PromptParams {
                    prompt: "Name for new branch".into(),
                    create_default_value: Box::new(move |_| default.clone()),
                    ..Default::default()
                },
            )?;

            if new_branch_name.is_empty() {
                return Err(Error::BranchNameRequired);
            }

            let repo = app.state.repo()?;
            if does_branch_exist(&repo, &new_branch_name)? {
                return Err(Error::SpinoffBranchExists(new_branch_name.to_string()));
            }

            let current_branch = get_current_branch(&repo)?;
            let current_branch_name = get_current_branch_name(&repo)?;

            if current_branch_name == new_branch_name {
                return Err(Error::CannotSpinoffCurrentBranch);
            }

            let base_commit_oid = repo.head().map_err(Error::GetHead)?.target();

            let upstream_branch_commit_oid = get_branch_upstream(&current_branch)?
                .map(|branch| branch.into_reference())
                .map(|x| x.target());

            drop(current_branch);

            // Checkout new branch
            let mut cmd = Command::new("git");
            cmd.args(["checkout", "-b", &new_branch_name]);
            app.run_cmd(term, &[], cmd)?;

            let Some(upstream_branch_commit_oid) = upstream_branch_commit_oid else {
                app.display_info(format!("Branch {current_branch_name} not changed"));
                return Ok(());
            };

            if base_commit_oid == upstream_branch_commit_oid {
                app.display_info(format!("Branch {current_branch_name} not changed"));
                return Ok(());
            }

            let base_oid = base_commit_oid.ok_or(Error::BaseCommitOid)?;
            let upstream_oid = upstream_branch_commit_oid.ok_or(Error::UpstreamCommitOid)?;
            let merge_base = &repo.merge_base(base_oid, upstream_oid).unwrap();

            let mut cmd = Command::new("git");
            cmd.args([
                "update-ref",
                "-m",
                &format!(r##""reset: moving to {merge_base}""##),
                &format!("refs/heads/{current_branch_name}"),
                &merge_base.to_string(),
            ]);
            app.run_cmd(term, &[], cmd)?;

            app.display_info(format!(
                "Branch {current_branch_name} was reset to {merge_base}"
            ));

            Ok(())
        }))
    }

    fn display(&self, _state: &State) -> String {
        "Spinoff branch".into()
    }
}
