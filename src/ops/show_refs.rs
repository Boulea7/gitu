use super::{Action, OpTrait};
use crate::{
    app::{App, State},
    item_data::ItemData,
    screen,
    term::Term,
};
use std::{rc::Rc, sync::Arc};

pub(crate) struct ShowRefs;
impl OpTrait for ShowRefs {
    fn get_action(&self, _target: &ItemData) -> Option<Action> {
        Some(Rc::new(|app: &mut App, _term: &mut Term| {
            goto_refs_screen(app)
        }))
    }

    fn display(&self, _state: &State) -> String {
        "Show Refs".into()
    }
}

fn goto_refs_screen(app: &mut App) -> crate::Res<()> {
    let repo = app.state.repo()?;
    app.state.screens.drain(1..);
    let params = app.render_params(app.state.screens.last().unwrap().size);
    app.state.screens.push(
        screen::show_refs::create(Arc::clone(&app.state.config), repo, params)
            .expect("Couldn't create screen"),
    );
    Ok(())
}
